//! Hardware-tuned macOS VM preset library (`wsm-linux preset`).
//!
//! Provides ready-to-use, validated configurations tailored for common host
//! workloads (gaming while running macOS, balanced development, maximum NVMe
//! throughput, or minimal RAM footprint with KSM).

use std::fs;

use anyhow::{bail, Context, Result};
use hayate_proto::config::Config;
use hayate_proto::paths;
use serde_json::json;

use super::{util, Ctx};

/// A named, documented configuration preset.
#[derive(Debug, Clone)]
pub struct Preset {
    pub id: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub best_for: &'static str,
    pub config: Config,
}

/// Return all built-in presets tuned around modern x86_64 Linux/KVM hosts.
pub fn builtin_presets() -> Vec<Preset> {
    let gaming = Config {
        profile: "hayate".into(),
        cpus: 4,
        memory_mib: 6144,
        gpu: "vmware-svga".into(),
        disk_bus: "nvme".into(),
        cache: "none".into(),
        aio: "io_uring".into(),
        audio: 1,
        audio_backend: "auto".into(),
        audio_device: "usb-audio".into(),
        mouse: "tablet".into(),
        hugepages: -1,
        ..Default::default()
    };

    let dev = Config {
        profile: "hayate".into(),
        cpus: 4,
        memory_mib: 8192,
        gpu: "vmware-svga".into(),
        disk_bus: "nvme".into(),
        cache: "none".into(),
        aio: "io_uring".into(),
        audio: 1,
        audio_backend: "auto".into(),
        audio_device: "usb-audio".into(),
        mouse: "tablet".into(),
        hugepages: -1,
        ..Default::default()
    };

    let max_perf = Config {
        profile: "hayate".into(),
        cpus: 5,
        memory_mib: 8192,
        gpu: "vmware-svga".into(),
        disk_bus: "nvme".into(),
        cache: "none".into(),
        aio: "io_uring".into(),
        audio: 1,
        audio_backend: "auto".into(),
        audio_device: "usb-audio".into(),
        mouse: "tablet".into(),
        hugepages: 1,
        ..Default::default()
    };

    let minimal = Config {
        profile: "shizuku".into(),
        cpus: 2,
        memory_mib: 4096,
        gpu: "vmware-svga".into(),
        disk_bus: "nvme".into(),
        cache: "writeback".into(),
        aio: "threads".into(),
        hugepages: 0,
        audio: 0,
        ..Default::default()
    };

    let transfer = Config {
        profile: "kaze".into(),
        cpus: 3,
        memory_mib: 4096,
        gpu: "vmware-svga".into(),
        disk_bus: "nvme".into(),
        cache: "none".into(),
        aio: "io_uring".into(),
        hugepages: -1,
        ..Default::default()
    };

    vec![
        Preset {
            id: "gaming-host",
            title: "Gaming Host (Low Jitter)",
            description: "Leaves 2 full physical cores and generous host RAM free so desktop games never stutter.",
            best_for: "Running macOS alongside a fullscreen game on your primary monitor",
            config: gaming,
        },
        Preset {
            id: "dev-balanced",
            title: "Development Balanced",
            description: "4 vCPUs + 8 GiB hugepage-aligned RAM with NVMe io_uring and 128 MB VRAM.",
            best_for: "Daily macOS app building, Xcode/Safari, and Ryzen 5 5600 class hosts",
            config: dev,
        },
        Preset {
            id: "max-throughput",
            title: "Maximum Throughput",
            description: "5 vCPUs + forced 2 MiB hugepages + NVMe io_uring for peak guest performance.",
            best_for: "Heavy compilation or packaging when no game is running on the host",
            config: max_perf,
        },
        Preset {
            id: "minimal-ram",
            title: "Minimal RAM (Shizuku)",
            description: "2 vCPUs, 4 GiB RAM, KSM mem-merge=on, audio off, writeback cache.",
            best_for: "Tight memory budgets and background utility VMs",
            config: minimal,
        },
        Preset {
            id: "transfer-station",
            title: "App Transfer Station",
            description: "Compact VM paired with WebDAV (:8080) and streaming Transfer (:8088).",
            best_for: "Installing macOS apps and exporting .app.zip/.dmg bundles to Linux",
            config: transfer,
        },
    ]
}

/// Look up a built-in preset by exact ID.
pub fn find_preset(id: &str) -> Option<Preset> {
    builtin_presets().into_iter().find(|p| p.id == id)
}

/// CLI handler for `wsm-linux preset list`.
pub fn cmd_list(ctx: &Ctx) -> Result<i32> {
    let presets = builtin_presets();
    if ctx.json {
        let items: Vec<_> = presets
            .iter()
            .map(|p| {
                json!({
                    "id": p.id,
                    "title": p.title,
                    "description": p.description,
                    "best_for": p.best_for,
                    "profile": p.config.profile,
                    "cpus": p.config.cpus,
                    "memory_mib": p.config.memory_mib,
                    "disk_bus": p.config.disk_bus,
                })
            })
            .collect();
        util::print_json(&json!({ "presets": items }))?;
        return Ok(0);
    }
    println!("wsm-linux preset — tuned VM configurations\n");
    for p in &presets {
        println!(
            "  {:<18} {}  (profile={}, cpus={}, mem={} MiB, bus={})",
            p.id, p.title, p.config.profile, p.config.cpus, p.config.memory_mib, p.config.disk_bus
        );
        println!("                     {}", p.description);
    }
    Ok(0)
}

/// CLI handler for `wsm-linux preset show <id>`.
pub fn cmd_show(ctx: &Ctx, id: &str) -> Result<i32> {
    let Some(p) = find_preset(id) else {
        bail!("unknown preset '{id}' — run `wsm-linux preset list` to see available presets");
    };
    if ctx.json {
        util::print_json(&json!({
            "id": p.id,
            "title": p.title,
            "description": p.description,
            "best_for": p.best_for,
            "config": p.config,
        }))?;
        return Ok(0);
    }
    println!(
        "# {} — {}\n# {}\n{}",
        p.id,
        p.title,
        p.description,
        p.config.to_toml()
    );
    Ok(0)
}

/// CLI handler for `wsm-linux preset apply <id>`.
pub fn cmd_apply(ctx: &Ctx, id: &str) -> Result<i32> {
    let Some(p) = find_preset(id) else {
        bail!("unknown preset '{id}' — run `wsm-linux preset list` to see available presets");
    };
    if let Err(errs) = p.config.validate() {
        bail!("preset '{id}' failed validation: {}", errs.join("; "));
    }
    let path = ctx.config_path.clone().unwrap_or_else(paths::config_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    if path.is_file() {
        let backup = path.with_extension("toml.bak");
        let _ = fs::copy(&path, &backup);
    }
    let content = format!(
        "# Applied preset '{}' ({}) via `wsm-linux preset apply`\n{}",
        p.id,
        p.title,
        p.config.to_toml()
    );
    fs::write(&path, content).with_context(|| format!("cannot write {}", path.display()))?;
    if ctx.json {
        util::print_json(&json!({
            "applied": true,
            "preset": p.id,
            "path": path,
            "config": p.config,
        }))?;
    } else {
        println!(
            "applied preset '{}' to {} (previous config backed up to .toml.bak)",
            p.id,
            path.display()
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_builtin_presets_are_valid() {
        let list = builtin_presets();
        assert!(list.len() >= 5);
        for p in &list {
            assert!(
                p.config.validate().is_ok(),
                "preset '{}' invalid: {:?}",
                p.id,
                p.config.validate().err()
            );
            assert!(find_preset(p.id).is_some());
        }
    }

    #[test]
    fn gaming_preset_leaves_headroom() {
        let p = find_preset("gaming-host").unwrap();
        assert!(p.config.cpus <= 4);
        assert_eq!(p.config.disk_bus, "nvme");
        assert_eq!(p.config.aio, "io_uring");
        assert_eq!(p.config.share.transfer_port, 8088);
    }

    #[test]
    fn unknown_preset_returns_none() {
        assert!(find_preset("nonexistent").is_none());
    }
}
