//! macOS installation progress tracker & post-install checklist (`wsm-linux install`).
//!
//! Because macOS Recovery's on-screen ETA fluctuates wildly over VPN tunnels,
//! `wsm-linux install status <vm>` measures actual `disk.qcow2` growth across two
//! samples (or recorded history), estimates real remaining time, detects stalls,
//! and prints the exact post-install checklist once the disk stops growing.

use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use hayate_proto::{config::Config, paths, state};
use hayate_share::protocol::{estimate_eta_secs, format_bytes, format_eta, format_rate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{util, Ctx};

/// Typical allocated `disk.qcow2` size for a completed macOS Sonoma base install.
pub const SONOMA_TARGET_BYTES: u64 = 13_500_000_000;

/// Typical allocated `disk.qcow2` size for a completed macOS Ventura base install.
pub const VENTURA_TARGET_BYTES: u64 = 12_500_000_000;

/// Typical allocated `disk.qcow2` size for a completed macOS Sequoia base install.
pub const SEQUOIA_TARGET_BYTES: u64 = 14_500_000_000;

/// Heuristic target disk size for a named macOS release.
pub fn target_bytes_for_macos(release: &str) -> u64 {
    match release.trim().to_ascii_lowercase().as_str() {
        "ventura" | "13" => VENTURA_TARGET_BYTES,
        "sequoia" | "15" => SEQUOIA_TARGET_BYTES,
        "monterey" | "12" => 11_500_000_000,
        _ => SONOMA_TARGET_BYTES,
    }
}

/// High-level phase inferred from disk size and live growth rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InstallPhase {
    NotStarted,
    Formatting,
    DownloadingAndExtracting,
    StalledOrPaused,
    LikelyComplete,
}

impl InstallPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            InstallPhase::NotStarted => "not-started",
            InstallPhase::Formatting => "formatting",
            InstallPhase::DownloadingAndExtracting => "installing",
            InstallPhase::StalledOrPaused => "stalled",
            InstallPhase::LikelyComplete => "likely-complete",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            InstallPhase::NotStarted => "Disk is empty (not formatted yet)",
            InstallPhase::Formatting => "Disk formatted — preparing installer",
            InstallPhase::DownloadingAndExtracting => "Downloading & extracting macOS",
            InstallPhase::StalledOrPaused => "No disk growth detected during sample window",
            InstallPhase::LikelyComplete => "Base install size reached (ready to verify boot)",
        }
    }
}

/// One recorded disk-size sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiskSample {
    pub unix_ms: u64,
    pub bytes: u64,
}

/// Computed progress report for a macOS VM installation.
#[derive(Debug, Clone, PartialEq)]
pub struct InstallProgress {
    pub vm: String,
    pub release: String,
    pub running: bool,
    pub disk_bytes: u64,
    pub target_bytes: u64,
    pub percent: f64,
    pub bytes_per_sec: f64,
    pub eta_secs: Option<u64>,
    pub phase: InstallPhase,
}

impl InstallProgress {
    pub fn from_samples(
        vm: &str,
        release: &str,
        running: bool,
        first: DiskSample,
        second: DiskSample,
    ) -> Self {
        let target_bytes = target_bytes_for_macos(release);
        let disk_bytes = second.bytes;
        let dt_s = (second.unix_ms.saturating_sub(first.unix_ms) as f64 / 1000.0).max(0.001);
        let delta_bytes = second.bytes.saturating_sub(first.bytes);
        let bytes_per_sec = delta_bytes as f64 / dt_s;
        let percent = if target_bytes > 0 {
            ((disk_bytes as f64 / target_bytes as f64) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let remaining = target_bytes.saturating_sub(disk_bytes);
        let eta_secs = if disk_bytes >= target_bytes {
            Some(0)
        } else {
            estimate_eta_secs(remaining, bytes_per_sec)
        };
        let phase = classify_phase(disk_bytes, target_bytes, bytes_per_sec, running);

        Self {
            vm: vm.to_string(),
            release: release.to_string(),
            running,
            disk_bytes,
            target_bytes,
            percent,
            bytes_per_sec,
            eta_secs,
            phase,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "vm": self.vm,
            "release": self.release,
            "running": self.running,
            "phase": self.phase.as_str(),
            "phase_label": self.phase.label(),
            "disk_bytes": self.disk_bytes,
            "target_bytes": self.target_bytes,
            "percent": (self.percent * 10.0).round() / 10.0,
            "bytes_per_sec": self.bytes_per_sec.round() as u64,
            "eta_secs": self.eta_secs,
            "eta_human": self.eta_secs.map(format_eta),
        })
    }
}

/// Infer the current installation phase from disk size and write throughput.
pub fn classify_phase(
    disk_bytes: u64,
    target_bytes: u64,
    bytes_per_sec: f64,
    running: bool,
) -> InstallPhase {
    if disk_bytes < 512 * 1024 {
        InstallPhase::NotStarted
    } else if disk_bytes >= target_bytes {
        InstallPhase::LikelyComplete
    } else if disk_bytes < 50 * 1024 * 1024 && bytes_per_sec < 1024.0 {
        InstallPhase::Formatting
    } else if bytes_per_sec > 0.0 || !running {
        InstallPhase::DownloadingAndExtracting
    } else {
        InstallPhase::StalledOrPaused
    }
}

/// Render a simple fixed-width ASCII progress bar.
pub fn progress_bar(percent: f64, width: usize) -> String {
    let w = width.max(4);
    let clamped = percent.clamp(0.0, 100.0);
    let filled = ((clamped / 100.0) * w as f64).round() as usize;
    let empty = w.saturating_sub(filled);
    format!(
        "[{}{}] {:>5.1}%",
        "#".repeat(filled),
        "-".repeat(empty),
        clamped
    )
}

/// One step in the post-install readiness checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecklistItem {
    pub id: &'static str,
    pub title: &'static str,
    pub command: String,
    pub note: String,
}

/// Build the ordered post-install checklist tailored to a VM and config.
pub fn post_install_checklist(vm_name: &str, cfg: &Config) -> Vec<ChecklistItem> {
    let xfer_port = cfg.share.transfer_port;
    let dav_port = cfg.share.port;
    vec![
        ChecklistItem {
            id: "boot_normal",
            title: "Boot without installer media",
            command: format!("wsm-linux up {vm_name}"),
            note: "After Setup Assistant finishes, reboot without --install to use normal macOS mode.".into(),
        },
        ChecklistItem {
            id: "view_1080p",
            title: "Open VM at 1920x1080 on secondary monitor",
            command: format!(
                "wsm-linux view {vm_name} --monitor DP-1 --workspace 12 --size 1920x1080"
            ),
            note: "Set Display resolution to 1920x1080 inside macOS System Settings > Displays.".into(),
        },
        ChecklistItem {
            id: "enable_ssh",
            title: "Enable Remote Login (SSH) in macOS",
            command: format!("wsm-linux ssh {vm_name}"),
            note: "System Settings > General > Sharing > Remote Login; authorize assets/ssh/id_ed25519.pub.".into(),
        },
        ChecklistItem {
            id: "transfer_port",
            title: "Use dedicated program transfer port",
            command: format!("wsm-linux transfer serve --port {xfer_port}"),
            note: format!(
                "From macOS Safari open http://10.0.2.2:{xfer_port}/ or run `wsm-linux transfer pull {vm_name} AppName --desktop`."
            ),
        },
        ChecklistItem {
            id: "voice_audio",
            title: "Verify audio & voice input (microphone)",
            command: format!("wsm-linux up {vm_name} --audio-on --audio-device usb-audio"),
            note: "macOS System Settings > Sound > Output/Input > QEMU USB Audio (works natively without kexts, supports Dictation/Siri).".into(),
        },
        ChecklistItem {
            id: "input_clipboard",
            title: "Sync keyboard, display & Wayland clipboard",
            command: format!("wsm-linux clipboard {vm_name} pull  # or push"),
            note: "Use --display gtk for a native Wayland window or --keymap en-us/ru with VNC; --mouse tablet gives seamless cursor.".into(),
        },
        ChecklistItem {
            id: "webdav",
            title: "Optional Finder WebDAV mount",
            command: format!("wsm-linux share --port {dav_port}"),
            note: format!("Finder > Go > Connect to Server > http://10.0.2.2:{dav_port}/"),
        },
        ChecklistItem {
            id: "hugepages",
            title: "Unlock 2 MiB hugepages pool",
            command: "sudo chown root:kvm /dev/hugepages && sudo chmod 1775 /dev/hugepages".into(),
            note: "Allows QEMU to use reserved 2 MiB hugepages instead of duplicating anonymous RAM.".into(),
        },
    ]
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn disk_bytes_at(path: &Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// CLI handler for `wsm-linux install status <name> [--release sonoma] [--sample-s 5]`.
pub fn cmd_status(ctx: &Ctx, name: &str, release: &str, sample_s: u64) -> Result<i32> {
    let vm_dir = paths::vm_dir(name);
    let disk_path = vm_dir.join("disk.qcow2");
    if !disk_path.exists() {
        return Err(anyhow!(
            "disk image not found for VM '{name}': {}",
            disk_path.display()
        ));
    }
    let running = state::read_state(&vm_dir)
        .ok()
        .flatten()
        .map(|s| state::pid_alive(s.qemu_pid) || state::pid_alive(s.pid))
        .unwrap_or(false);

    let first = DiskSample {
        unix_ms: now_unix_ms(),
        bytes: disk_bytes_at(&disk_path),
    };
    if running && sample_s > 0 {
        thread::sleep(Duration::from_secs(sample_s.min(30)));
    }
    let second = DiskSample {
        unix_ms: now_unix_ms(),
        bytes: disk_bytes_at(&disk_path),
    };

    let progress = InstallProgress::from_samples(name, release, running, first, second);
    if ctx.json {
        util::print_json(&progress.to_json())?;
        return Ok(0);
    }
    println!("wsm-linux install status  vm={name}  release={release}  running={running}");
    println!("  phase     {}", progress.phase.label());
    println!(
        "  progress  {} ({} / {})",
        progress_bar(progress.percent, 28),
        format_bytes(progress.disk_bytes),
        format_bytes(progress.target_bytes)
    );
    println!("  speed     {}", format_rate(progress.bytes_per_sec));
    if let Some(eta) = progress.eta_secs {
        println!("  eta       ~{}", format_eta(eta));
    } else {
        println!("  eta       waiting for disk growth");
    }
    Ok(0)
}

/// CLI handler for `wsm-linux install guide <name>`.
pub fn cmd_guide(ctx: &Ctx, cfg: &Config, name: &str) -> Result<i32> {
    let items = post_install_checklist(name, cfg);
    if ctx.json {
        let arr: Vec<Value> = items
            .iter()
            .map(|it| {
                json!({
                    "id": it.id,
                    "title": it.title,
                    "command": it.command,
                    "note": it.note,
                })
            })
            .collect();
        util::print_json(&json!({ "vm": name, "checklist": arr }))?;
        return Ok(0);
    }
    println!("wsm-linux install guide — post-install checklist for '{name}'\n");
    for (idx, it) in items.iter().enumerate() {
        println!("  {}. {}", idx + 1, it.title);
        println!("     $ {}", it.command);
        println!("     {}", it.note);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_classification_covers_all_states() {
        assert_eq!(
            classify_phase(197_632, SONOMA_TARGET_BYTES, 0.0, true),
            InstallPhase::NotStarted
        );
        assert_eq!(
            classify_phase(15_000_000, SONOMA_TARGET_BYTES, 0.0, true),
            InstallPhase::Formatting
        );
        assert_eq!(
            classify_phase(2_000_000_000, SONOMA_TARGET_BYTES, 4_000_000.0, true),
            InstallPhase::DownloadingAndExtracting
        );
        assert_eq!(
            classify_phase(2_000_000_000, SONOMA_TARGET_BYTES, 0.0, true),
            InstallPhase::StalledOrPaused
        );
        assert_eq!(
            classify_phase(SONOMA_TARGET_BYTES + 1, SONOMA_TARGET_BYTES, 0.0, false),
            InstallPhase::LikelyComplete
        );
    }

    #[test]
    fn progress_and_eta_calculation() {
        let first = DiskSample {
            unix_ms: 1_000,
            bytes: 3_500_000_000,
        };
        let second = DiskSample {
            unix_ms: 6_000,
            bytes: 3_520_000_000,
        };
        let p = InstallProgress::from_samples("macos", "sonoma", true, first, second);
        assert_eq!(p.phase, InstallPhase::DownloadingAndExtracting);
        assert!((p.bytes_per_sec - 4_000_000.0).abs() < 1.0);
        assert!(p.eta_secs.unwrap() > 2000);
        assert!(p.percent > 25.0 && p.percent < 27.0);

        let bar = progress_bar(50.0, 10);
        assert_eq!(bar, "[#####-----]  50.0%");
    }

    #[test]
    fn target_sizes_and_checklist() {
        assert!(target_bytes_for_macos("sequoia") > target_bytes_for_macos("sonoma"));
        assert!(target_bytes_for_macos("sonoma") > target_bytes_for_macos("ventura"));
        let cfg = Config::default();
        let list = post_install_checklist("macos", &cfg);
        assert!(list.len() >= 5);
        assert!(list.iter().any(|i| i.id == "transfer_port"));
        assert!(list.iter().any(|i| i.id == "hugepages"));
    }
}
