//! `wsm-linux doctor`: host readiness checks for running macOS on KVM.

use anyhow::{Context, Result};
use hayate_proto::engine;
use hayate_proto::paths;
use serde_json::{json, Value};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use super::util;
use super::Ctx;

#[derive(Debug, Clone)]
struct Check {
    id: &'static str,
    title: &'static str,
    status: &'static str,
    detail: String,
    fix: Option<String>,
}

impl Check {
    fn to_json(&self) -> Value {
        let mut v = json!({
            "id": self.id,
            "title": self.title,
            "status": self.status,
            "detail": self.detail,
        });
        if let Some(fix) = &self.fix {
            v["fix"] = json!(fix);
        }
        v
    }
}

fn push(
    checks: &mut Vec<Check>,
    id: &'static str,
    title: &'static str,
    status: &'static str,
    detail: impl Into<String>,
    fix: Option<&str>,
) {
    checks.push(Check {
        id,
        title,
        status,
        detail: detail.into(),
        fix: fix.map(str::to_string),
    });
}

fn parse_version(s: &str) -> Option<(u32, u32, u32)> {
    for tok in s.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
        if tok.is_empty() || !tok.starts_with(|c: char| c.is_ascii_digit()) || !tok.contains('.') {
            continue;
        }
        let parts: Vec<u32> = tok.split('.').filter_map(|p| p.parse().ok()).collect();
        if parts.len() >= 2 {
            return Some((parts[0], parts[1], parts.get(2).copied().unwrap_or(0)));
        }
    }
    None
}

fn tool_present(probe: &Value, name: &str) -> bool {
    probe
        .get("tools")
        .and_then(|t| t.get(name))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn vm_available_bytes(path: &Path) -> io::Result<u64> {
    for dir in path.ancestors() {
        let directory = match std::fs::File::options()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(dir)
        {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound && !dir.is_symlink() => continue,
            Err(err) => return Err(err),
        };
        let mut stats = std::mem::MaybeUninit::uninit();
        if unsafe { libc::fstatvfs(directory.as_raw_fd(), stats.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let stats = unsafe { stats.assume_init() };
        return Ok(stats.f_bavail.saturating_mul(stats.f_frsize));
    }
    Err(io::ErrorKind::NotFound.into())
}

pub fn run(ctx: &Ctx) -> Result<i32> {
    let probe = engine::probe().context("cannot run hayate-engine probe")?;
    let assets = paths::assets_dir();
    let mut checks: Vec<Check> = Vec::new();

    // --- Host identity ---
    let os = probe.get("os").and_then(Value::as_str).unwrap_or("Linux");
    let kernel = probe.get("kernel").and_then(Value::as_str).unwrap_or("?");
    let arch = probe.get("arch").and_then(Value::as_str).unwrap_or("?");
    push(
        &mut checks,
        "host",
        "Linux host",
        if arch == "x86_64" { "ok" } else { "fail" },
        format!("{os} (kernel {kernel}, {arch})"),
        if arch == "x86_64" {
            None
        } else {
            Some("wsm-linux requires an x86_64 Linux host")
        },
    );

    let osk_configured =
        std::env::var("WSM_OSK").is_ok_and(|value| value.len() == 64 && !value.contains(','));
    if !osk_configured {
        push(
            &mut checks,
            "osk",
            "Apple SMC configuration",
            "warn",
            "WSM_OSK missing or invalid",
            Some("provide your own 64-byte WSM_OSK to the launcher or daemon before boot"),
        );
    }

    // --- CPU ---
    let cpu = probe.get("cpu").cloned().unwrap_or(Value::Null);
    let vendor = probe
        .get("cpu_vendor")
        .and_then(Value::as_str)
        .unwrap_or("");
    let model = probe
        .get("cpu_model")
        .and_then(Value::as_str)
        .unwrap_or("unknown CPU");
    let cores = cpu.get("cores").and_then(Value::as_i64).unwrap_or(0);
    let logical = cpu.get("logical").and_then(Value::as_i64).unwrap_or(0);
    let is_amd =
        vendor.contains("AMD") || cpu.pointer("/flags/svm").and_then(Value::as_bool) == Some(true);
    let virt_ok = cpu.pointer("/flags/svm").and_then(Value::as_bool) == Some(true)
        || cpu.pointer("/flags/vmx").and_then(Value::as_bool) == Some(true);
    let avx2 = cpu.pointer("/flags/avx2").and_then(Value::as_bool) == Some(true);
    let fma = cpu.pointer("/flags/fma").and_then(Value::as_bool) == Some(true);
    let bmi2 = cpu.pointer("/flags/bmi2").and_then(Value::as_bool) == Some(true);
    let nonstop_tsc = cpu.pointer("/flags/nonstop_tsc").and_then(Value::as_bool) == Some(true);
    let avic = cpu.pointer("/flags/avic").and_then(Value::as_bool) == Some(true);
    let sse42 = cpu.pointer("/flags/sse4_2").and_then(Value::as_bool) == Some(true);

    let cpu_status = if cores < 2 || !virt_ok || !sse42 {
        "fail"
    } else if cores < 4 || !avx2 {
        "warn"
    } else {
        "ok"
    };
    let mut cpu_detail = format!("{model} — {cores} cores / {logical} threads, {vendor}");
    let mut bonus = Vec::new();
    if avx2 && fma && bmi2 {
        bonus.push("AVX2/FMA/BMI2");
    }
    if nonstop_tsc {
        bonus.push("nonstop_tsc");
    }
    if avic {
        bonus.push("AVIC");
    }
    if !bonus.is_empty() {
        cpu_detail.push_str(&format!(" [{}]", bonus.join(", ")));
    }
    if !virt_ok {
        cpu_detail.push_str("; hardware virtualization (SVM/VTX) is disabled");
    }
    if !avx2 {
        cpu_detail.push_str("; AVX2 missing (macOS Ventura and newer require AVX2)");
    }
    if !sse42 {
        cpu_detail.push_str("; SSE4.2 missing");
    }
    push(
        &mut checks,
        "cpu",
        "CPU and hardware virtualization",
        cpu_status,
        cpu_detail,
        if cores < 2 {
            Some("KVM needs at least 2 physical cores")
        } else if !virt_ok {
            Some("enable SVM/VT-x in firmware and load the KVM module")
        } else if !avx2 {
            Some("use macOS Monterey (12) or older on this CPU")
        } else {
            None
        },
    );

    // --- KVM ---
    let kvm_device = probe
        .pointer("/kvm/device")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let kvm_loaded = probe
        .pointer("/kvm/loaded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let kvm_nested = probe
        .pointer("/kvm/nested")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ignore_msrs = probe
        .pointer("/kvm/ignore_msrs")
        .and_then(Value::as_str)
        .unwrap_or("N");
    if kvm_device && kvm_loaded {
        push(
            &mut checks,
            "kvm",
            "KVM acceleration",
            "ok",
            format!(
                "{} loaded, /dev/kvm available{}",
                "kvm",
                if kvm_nested { " (nested enabled)" } else { "" }
            ),
            None,
        );
    } else {
        push(
            &mut checks,
            "kvm",
            "KVM acceleration",
            "fail",
            format!("kvm loaded={kvm_loaded}, /dev/kvm={kvm_device}"),
            Some(if is_amd {
                "sudo modprobe kvm_amd && sudo usermod -aG kvm $USER (re-login); check SVM in firmware"
            } else {
                "sudo modprobe kvm_intel && sudo usermod -aG kvm $USER (re-login); check VT-x in firmware"
            }),
        );
    }

    // --- ignore_msrs (required for macOS on AMD hosts) ---
    if ignore_msrs.eq_ignore_ascii_case("Y") || ignore_msrs == "1" {
        push(
            &mut checks,
            "ignore_msrs",
            "KVM ignore_msrs",
            "ok",
            "ignore_msrs=Y (unknown MSRs are ignored; required for macOS)",
            None,
        );
    } else if is_amd {
        push(
            &mut checks,
            "ignore_msrs",
            "KVM ignore_msrs",
            "fail",
            format!("ignore_msrs={ignore_msrs}; macOS on AMD hosts crashes or boots looped without ignore_msrs=1"),
            Some("sudo wsm-linux tune --apply (writes /etc/modprobe.d/hayate-kvm.conf and sets ignore_msrs=1; reboot if needed)"),
        );
    } else {
        push(
            &mut checks,
            "ignore_msrs",
            "KVM ignore_msrs",
            "warn",
            format!("ignore_msrs={ignore_msrs}; not strictly required on Intel, but recommended for macOS"),
            Some("sudo wsm-linux tune --apply"),
        );
    }

    // --- QEMU ---
    let qemu_path = probe.get("qemu_path").and_then(Value::as_str).unwrap_or("");
    let qemu_version = probe
        .get("qemu_version")
        .and_then(Value::as_str)
        .unwrap_or("");
    let parsed = parse_version(qemu_version);
    if qemu_path.is_empty() {
        push(
            &mut checks,
            "qemu",
            "QEMU",
            "fail",
            "qemu-system-x86_64 not found in PATH",
            Some("sudo pacman -S qemu-full (or qemu-system-x86 plus qemu-audio-* / qemu-ui-*); macOS guests need QEMU >= 8.2.2"),
        );
    } else if let Some(v) = parsed {
        let good = v >= (8, 2, 2);
        push(
            &mut checks,
            "qemu",
            "QEMU",
            if good { "ok" } else { "fail" },
            format!("{qemu_version} at {qemu_path}"),
            if good {
                None
            } else {
                Some("macOS guests need QEMU >= 8.2.2; upgrade with `sudo pacman -Syu qemu-full`")
            },
        );
    } else {
        push(
            &mut checks,
            "qemu",
            "QEMU",
            "warn",
            format!("{qemu_version} at {qemu_path} (could not parse version)"),
            Some("macOS guests need QEMU >= 8.2.2"),
        );
    }
    if !tool_present(&probe, "qemu-img") {
        push(
            &mut checks,
            "qemu_img",
            "qemu-img",
            "warn",
            "qemu-img not found in PATH (needed to create and resize disks)",
            Some("sudo pacman -S qemu-img"),
        );
    }
    if !tool_present(&probe, "dmg2img") {
        push(
            &mut checks,
            "dmg2img",
            "dmg2img",
            "warn",
            "dmg2img not found (needed to convert the Apple recovery DMG to BaseSystem.img)",
            Some("sudo pacman -S dmg2img (or use `wsm-linux setup recovery --no-convert` and convert elsewhere)"),
        );
    }
    if !(tool_present(&probe, "ssh")
        && tool_present(&probe, "scp")
        && tool_present(&probe, "ssh-keygen"))
    {
        push(
            &mut checks,
            "openssh",
            "OpenSSH client",
            "warn",
            "ssh/scp/ssh-keygen not all found (needed for guest control: apps, clipboard, screenshots)",
            Some("sudo pacman -S openssh"),
        );
    }
    if !tool_present(&probe, "curl") {
        push(
            &mut checks,
            "curl",
            "curl",
            "warn",
            "curl not found (needed to download OpenCore/OVMF/recovery assets)",
            Some("sudo pacman -S curl"),
        );
    }

    // --- Firmware and boot assets ---
    let ovmf = hayate_setup::find_ovmf(&assets);
    match &ovmf {
        Some(o) => push(
            &mut checks,
            "ovmf",
            "OVMF firmware",
            "ok",
            format!("{} / {}", o.code.display(), o.vars.display()),
            None,
        ),
        None => push(
            &mut checks,
            "ovmf",
            "OVMF firmware",
            "warn",
            format!(
                "no OVMF_CODE_4M.fd / OVMF_VARS pair found under {} or system paths",
                assets.display()
            ),
            Some("wsm-linux setup ovmf (downloads pinned OVMF from OSX-KVM) or install edk2-ovmf"),
        ),
    }
    let oc = hayate_setup::opencore_asset_path(&assets);
    let oc_size = hayate_setup::assets::asset_size(&oc);
    let opencore_present = oc_size >= hayate_setup::assets::OPENCORE_MIN_BYTES;
    if opencore_present {
        push(
            &mut checks,
            "opencore",
            "OpenCore boot image",
            "ok",
            format!("{} ({})", oc.display(), util::human_bytes(oc_size)),
            None,
        );
    } else {
        push(
            &mut checks,
            "opencore",
            "OpenCore boot image",
            "warn",
            format!("missing or too small: {}", oc.display()),
            Some("wsm-linux setup opencore (downloads OpenCore.qcow2 from OSX-KVM; needs network)"),
        );
    }
    let rec_dir = hayate_setup::recovery_dir(&assets);
    let base = rec_dir.join("BaseSystem.img");
    let dmg = rec_dir.join("RecoveryImage.dmg");
    let media_size = hayate_setup::assets::asset_size(&base);
    if media_size > 0 {
        push(
            &mut checks,
            "recovery",
            "macOS installation media",
            "ok",
            format!("{} ({})", base.display(), util::human_bytes(media_size)),
            None,
        );
    } else if dmg.is_file() {
        push(
            &mut checks,
            "recovery",
            "macOS installation media",
            "info",
            format!("{} found but BaseSystem.img is missing", dmg.display()),
            Some("convert with dmg2img (or re-run `wsm-linux setup recovery --product sonoma`)"),
        );
    } else {
        push(
            &mut checks,
            "recovery",
            "macOS installation media",
            "info",
            "not downloaded (only needed to install macOS)",
            Some("wsm-linux setup recovery --product sonoma"),
        );
    }

    // --- Memory and hugepages ---
    let mem_avail = probe
        .pointer("/memory/available_mib")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mem_total = probe
        .pointer("/memory/total_mib")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let mem_status = if mem_avail < 4096 {
        "fail"
    } else if mem_avail < 8192 {
        "warn"
    } else {
        "ok"
    };
    push(
        &mut checks,
        "memory",
        "Available memory",
        mem_status,
        format!("{mem_avail} MiB available of {mem_total} MiB"),
        if mem_status == "ok" {
            None
        } else {
            Some("close memory-hungry applications; a default 8 GiB guest needs ~10 GiB free (wsm-linux auto-clamps to available memory)")
        },
    );
    let hp_total = probe
        .pointer("/hugepages/total")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let hp_free = probe
        .pointer("/hugepages/free")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let hp_size = probe
        .pointer("/hugepages/size_kib")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let hp_free_mib = if hp_size > 0 {
        hp_free * hp_size / 1024
    } else {
        0
    };
    if hp_size == 2048 && hp_free_mib >= 4096 {
        let hp_writable = unsafe {
            let path = std::ffi::CString::new("/dev/hugepages").unwrap();
            libc::access(path.as_ptr(), libc::R_OK | libc::W_OK | libc::X_OK) == 0
        };
        if hp_writable {
            push(
                &mut checks,
                "hugepages",
                "Hugepages pool",
                "ok",
                format!("{hp_free} free 2 MiB pages ({hp_free_mib} MiB) — /dev/hugepages writable, guest RAM can use hugepages"),
                None,
            );
        } else {
            push(
                &mut checks,
                "hugepages",
                "Hugepages pool",
                "warn",
                format!("{hp_free} free 2 MiB pages ({hp_free_mib} MiB) allocated, but /dev/hugepages is NOT writable by this user (QEMU falls back to anonymous RAM and wastes the pool)"),
                Some("sudo chown root:kvm /dev/hugepages && sudo chmod 1775 /dev/hugepages"),
            );
        }
    } else {
        push(
            &mut checks,
            "hugepages",
            "Hugepages pool",
            "warn",
            format!(
                "{} total / {} free 2 MiB pages — guest RAM falls back to anonymous memory",
                hp_total, hp_free
            ),
            Some("sudo wsm-linux tune --apply --hugepages 8192 (allocates an 8 GiB pool; later, `wsm-linux plan` will switch to memory-backend-file automatically)"),
        );
    }

    // --- Disk space ---
    let storage = paths::vms_dir();
    let (status, detail, fix) = match vm_available_bytes(&storage) {
        Ok(bytes) => {
            let gib = bytes / (1024 * 1024 * 1024);
            let status = match gib {
                0..=31 => "fail",
                32..=63 => "warn",
                _ => "ok",
            };
            (
                status,
                format!("{gib} GiB available for {}", storage.display()),
                (gib < 64).then_some("free disk space: macOS disk image + recovery DMG + snapshots need roughly 50 GiB"),
            )
        }
        Err(err) => (
            "fail",
            format!("cannot check {}: {err}", storage.display()),
            Some("check --data-dir and the VM directory permissions"),
        ),
    };
    push(
        &mut checks,
        "disk",
        "Free space for VM disks",
        status,
        detail,
        fix,
    );

    // --- GPU and audio ---
    let nvidia = probe
        .pointer("/gpu/nvidia")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let drm = probe
        .pointer("/gpu/drm_card")
        .and_then(Value::as_str)
        .unwrap_or("");
    if nvidia {
        push(
            &mut checks,
            "gpu",
            "Host GPU acceleration",
            "warn",
            "NVIDIA GPU detected; macOS has no modern NVIDIA driver, so the VM uses vmware-svga + VNC (software rendering). The host GPU stays available to Linux.",
            None,
        );
    } else {
        push(
            &mut checks,
            "gpu",
            "Host GPU acceleration",
            "info",
            if drm.is_empty() {
                "no discrete GPU detected (VM uses vmware-svga + VNC)".to_string()
            } else {
                format!(
                    "DRM card {drm}; VM uses vmware-svga + VNC (GPU passthrough is not part of v1)"
                )
            },
            None,
        );
    }
    let audio = probe
        .pointer("/audio/present")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let audio_hint = probe
        .pointer("/audio/hint")
        .and_then(Value::as_str)
        .unwrap_or("");
    let default_source = if audio {
        std::process::Command::new("pactl")
            .args(["get-default-source"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
    } else {
        None
    };
    push(
        &mut checks,
        "audio",
        "Host audio & voice input",
        if audio { "ok" } else { "info" },
        if audio {
            match &default_source {
                Some(src) => format!("backend={audio_hint}, mic={src} (usb-audio duplex ready)"),
                None => format!("audio device available ({audio_hint}); no default mic source reported by pactl"),
            }
        } else {
            "no audio device; guest audio and voice input are disabled".to_string()
        },
        None,
    );

    // --- Input / Display / Clipboard ---
    let has_vnc = super::memcmd::find_vnc_viewer().is_some();
    let has_wl_clip = hayate_setup::find_tool("wl-copy").is_some()
        && hayate_setup::find_tool("wl-paste").is_some();
    let input_status = if has_vnc { "ok" } else { "warn" };
    let input_detail = format!(
        "viewer={}, wayland-clipboard={}",
        if has_vnc { "ok" } else { "missing" },
        if has_wl_clip { "ok" } else { "missing" }
    );
    push(
        &mut checks,
        "input",
        "Display, input & clipboard",
        input_status,
        input_detail,
        if has_vnc {
            None
        } else {
            Some("install tigervnc (vncviewer) or use --display gtk")
        },
    );

    // --- Summary ---
    let mut counts = [0i64; 4];
    for c in &checks {
        match c.status {
            "ok" => counts[0] += 1,
            "warn" => counts[1] += 1,
            "fail" => counts[2] += 1,
            _ => counts[3] += 1,
        }
    }
    let summary = json!({ "ok": counts[0], "warn": counts[1], "fail": counts[2], "info": counts[3], "total": checks.len() });
    let ready = counts[2] == 0;
    let boot_prerequisites_met = ready && osk_configured && ovmf.is_some() && opencore_present;

    if ctx.json {
        util::print_json(&json!({
            "ready": ready,
            "boot_prerequisites_met": boot_prerequisites_met,
            "install_media_present": media_size > 0,
            "summary": summary,
            "checks": checks.iter().map(Check::to_json).collect::<Vec<_>>(),
        }))?;
    } else {
        println!("wsm-linux doctor — host readiness");
        for c in &checks {
            let tag = match c.status {
                "ok" => "[ OK ]",
                "warn" => "[WARN]",
                "fail" => "[FAIL]",
                _ => "[INFO]",
            };
            println!("{tag} {:<28} {}", c.title, c.detail);
            if let Some(fix) = &c.fix {
                println!("       fix: {fix}");
            }
        }
        println!();
        println!(
            "summary: {} ok, {} warn, {} fail, {} info — {}",
            counts[0],
            counts[1],
            counts[2],
            counts[3],
            if boot_prerequisites_met {
                "host checks passed; verify your VM disk and settings with wsm-linux plan <vm>"
            } else if ready {
                "host checks passed; missing boot prerequisites (check OSK, OVMF and OpenCore)"
            } else {
                "fix the failed checks before booting"
            }
        );
    }
    Ok(if ready { 0 } else { 1 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_space_uses_existing_parent_but_rejects_files() {
        let dir = std::env::temp_dir().join(format!("wsm-storage-{}", std::process::id()));
        assert!(vm_available_bytes(&dir.join("vms")).is_ok());
        assert!(!dir.exists());
        let file = std::env::current_exe().unwrap();
        assert!(vm_available_bytes(&file).is_err());
        assert!(vm_available_bytes(&file.join("vms")).is_err());
    }

    #[test]
    fn version_parsing() {
        assert_eq!(
            parse_version("QEMU emulator version 8.2.2 (Debian 1:8.2.2)"),
            Some((8, 2, 2))
        );
        assert_eq!(
            parse_version("qemu-system-x86_64 version 10.0.2"),
            Some((10, 0, 2))
        );
        assert_eq!(parse_version("QEMU emulator version 9.1"), Some((9, 1, 0)));
        assert_eq!(parse_version("no version here"), None);
        assert!(parse_version("QEMU emulator version 8.2.2") >= Some((8, 2, 2)));
        assert!(parse_version("QEMU emulator version 7.2.22") < Some((8, 2, 2)));
    }
}
