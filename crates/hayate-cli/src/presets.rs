use anyhow::{bail, Result};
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
        ..Default::default()
    };
    let dev = Config {
        memory_mib: 8192,
        ..gaming.clone()
    };
    let max_perf = Config {
        cpus: 5,
        ..dev.clone()
    };
    let minimal = Config {
        profile: "shizuku".into(),
        cpus: 2,
        memory_mib: 4096,
        hugepages: 0,
        audio: 0,
        ..Default::default()
    };
    let transfer = Config {
        cpus: 3,
        memory_mib: 4096,
        ..Default::default()
    };

    vec![
        Preset {
            id: "gaming-host",
            title: "Gaming Host (Low Jitter)",
            description: "Up to 4 vCPUs and 6 GiB RAM for a guest running alongside other apps.",
            best_for: "Running macOS alongside a fullscreen game on your primary monitor",
            config: gaming,
        },
        Preset {
            id: "dev-balanced",
            title: "Development Balanced",
            description:
                "Up to 4 vCPUs and 8 GiB RAM. Keeps the existing disk and display settings.",
            best_for: "Daily macOS app building, Xcode/Safari, and Ryzen 5 5600 class hosts",
            config: dev,
        },
        Preset {
            id: "max-throughput",
            title: "Maximum Throughput",
            description: "Up to 5 vCPUs and 8 GiB RAM for CPU-heavy work.",
            best_for: "Heavy compilation or packaging when no game is running on the host",
            config: max_perf,
        },
        Preset {
            id: "minimal-ram",
            title: "Minimal RAM (Shizuku)",
            description: "Up to 2 vCPUs and 4 GiB RAM; disable guest audio and hugepages.",
            best_for: "Tight memory budgets and background utility VMs",
            config: minimal,
        },
        Preset {
            id: "transfer-station",
            title: "App Transfer Station",
            description: "Up to 3 vCPUs and 4 GiB RAM. Keeps existing file sharing settings.",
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
            "  {:<18} {}  (profile={}, cpus={}, mem={} MiB)",
            p.id, p.title, p.config.profile, p.config.cpus, p.config.memory_mib
        );
        println!("                     {}", p.description);
    }
    Ok(0)
}

fn preview(ctx: &Ctx, id: &str) -> Result<Preset> {
    let Some(mut preset) = find_preset(id) else {
        bail!("unknown preset '{id}' — run `wsm-linux preset list` to see available presets");
    };
    let path = ctx.config_path.clone().unwrap_or_else(paths::config_path);
    let mut config = super::profiles::existing_config(ctx, &path)?;
    config.profile = preset.config.profile;
    config.cpus = preset.config.cpus;
    config.memory_mib = preset.config.memory_mib;
    if id == "minimal-ram" {
        config.hugepages = preset.config.hugepages;
        config.audio = preset.config.audio;
    }
    preset.config = config;
    Ok(preset)
}

pub fn cmd_show(ctx: &Ctx, id: &str) -> Result<i32> {
    let p = preview(ctx, id)?;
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
    let p = preview(ctx, id)?;
    let path = ctx.config_path.clone().unwrap_or_else(paths::config_path);
    let config = p.config;
    super::profiles::save_config(&path, &config)?;
    if ctx.json {
        util::print_json(&json!({
            "applied": true,
            "preset": p.id,
            "path": path,
            "config": config,
        }))?;
    } else {
        println!(
            "applied preset '{}' to {} (disk and display settings preserved)",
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
        assert_eq!(p.config.disk_bus, "sata");
        assert_eq!(p.config.aio, "auto");
        assert_eq!(p.config.share.transfer_port, 8088);
    }

    #[test]
    fn unknown_preset_returns_none() {
        assert!(find_preset("nonexistent").is_none());
    }
}
