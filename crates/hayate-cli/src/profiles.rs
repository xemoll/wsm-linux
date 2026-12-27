//! `wsm-linux latency` and `wsm-linux optimize`: hardware-aware tuning for smooth,
//! low-jitter macOS virtualization on Linux/KVM.

use anyhow::{Context, Result};
use hayate_proto::config::Config;
use hayate_proto::engine;
use hayate_proto::paths;
use serde_json::{json, Value};
use std::fs;

use super::{util, Ctx};

#[derive(Debug, Clone)]
pub struct HostSpec {
    pub cores: i64,
    pub total_mem_mib: i64,
    pub is_amd: bool,
    pub has_nvidia: bool,
    pub io_uring_ready: bool,
    pub hugepages_free_mib: i64,
}

impl HostSpec {
    pub fn from_probe(probe: &Value, latency: &Value) -> Self {
        let cores = probe
            .pointer("/cpu/cores")
            .and_then(Value::as_i64)
            .unwrap_or(2)
            .max(1);
        let total_mem_mib = probe
            .pointer("/memory/total_mib")
            .and_then(Value::as_i64)
            .unwrap_or(4096)
            .max(1024);
        let vendor = probe
            .get("cpu_vendor")
            .and_then(Value::as_str)
            .unwrap_or("");
        let is_amd = vendor.contains("AMD")
            || probe.pointer("/cpu/flags/svm").and_then(Value::as_bool) == Some(true);
        let has_nvidia = probe
            .pointer("/gpu/nvidia")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let io_uring_ready = latency
            .get("io_uring_ready")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let hugepages_free_mib = probe
            .pointer("/hugepages/available_mib")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        Self {
            cores,
            total_mem_mib,
            is_amd,
            has_nvidia,
            io_uring_ready,
            hugepages_free_mib,
        }
    }
}

/// Compute an optimal `Config` for the given host and profile.
pub fn recommend_config(host: &HostSpec, profile: &str) -> (Config, Vec<String>) {
    let mut cfg = Config::default();
    let mut rationale = Vec::new();
    let prof = match profile {
        "hayate" | "shizuku" | "kaze" => profile,
        _ => "kaze",
    };
    cfg.profile = prof.to_string();

    // Reserve physical cores for the Linux host so the desktop never stutters.
    cfg.cpus = match prof {
        "shizuku" => host.cores.min(2),
        "hayate" => {
            if host.cores >= 8 {
                host.cores - 2
            } else if host.cores >= 4 {
                host.cores - 1
            } else {
                host.cores
            }
        }
        _ => host.cores.max(1),
    };
    rationale.push(format!(
        "profile={prof}: {} vCPU(s) out of {} physical core(s) (leaves host headroom to prevent desktop lag)",
        cfg.cpus, host.cores
    ));

    // Memory allocation aligned to 256 MiB, reserving ample host RAM.
    let raw_mem = match prof {
        "shizuku" => (host.total_mem_mib / 4).clamp(2048, 4096),
        "hayate" => {
            if host.total_mem_mib >= 28_000 {
                12_288
            } else if host.total_mem_mib >= 15_000 {
                8_192
            } else {
                (host.total_mem_mib - 3072).max(2048)
            }
        }
        _ => {
            if host.total_mem_mib >= 28_000 {
                8_192
            } else if host.total_mem_mib >= 15_000 {
                6_144
            } else {
                (host.total_mem_mib - 3072).max(2048)
            }
        }
    };
    cfg.memory_mib = (raw_mem / 256) * 256;
    rationale.push(format!(
        "memory_mib={} ({:.1} GiB host RAM -> keeps {:.1} GiB free for Linux host)",
        cfg.memory_mib,
        host.total_mem_mib as f64 / 1024.0,
        (host.total_mem_mib - cfg.memory_mib) as f64 / 1024.0
    ));

    // Native macOS IONVMeFamily is significantly faster than emulated SATA AHCI.
    cfg.disk_bus = "nvme".into();
    cfg.cache = if prof == "shizuku" {
        "writeback".into()
    } else {
        "none".into()
    };
    cfg.aio = if prof != "shizuku" && host.io_uring_ready {
        "io_uring".into()
    } else {
        "threads".into()
    };
    rationale.push(format!(
        "storage: disk_bus=nvme, cache={}, aio={} (native macOS IONVMeFamily)",
        cfg.cache, cfg.aio
    ));

    cfg.cpu_model = "macos".into();
    if host.is_amd {
        rationale.push("AMD host detected: cpu_model=macos exposes GenuineIntel + host-supported AVX2/FMA/BMI1/BMI2/TSC".into());
    }
    cfg.gpu = "vmware-svga".into();
    if host.has_nvidia {
        rationale.push(
            "NVIDIA host GPU detected: using vmware-svga (macOS has no modern NVIDIA driver)"
                .into(),
        );
    }
    cfg.hugepages = if prof == "shizuku" {
        0
    } else if host.hugepages_free_mib >= cfg.memory_mib {
        1
    } else {
        -1
    };
    cfg.audio = if prof == "shizuku" { 0 } else { 1 };
    cfg.audio_backend = "auto".into();
    cfg.audio_device = "usb-audio".into();
    cfg.mouse = "tablet".into();
    if prof != "shizuku" {
        rationale.push(
            "audio/voice input: usb-audio duplex (auto PipeWire/PA) works natively in macOS without kexts"
                .into(),
        );
    }

    (cfg, rationale)
}

fn fmt_cpu_list(v: &Value) -> String {
    match v.as_array() {
        Some(arr) if !arr.is_empty() => arr
            .iter()
            .filter_map(Value::as_i64)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", "),
        _ => "none".into(),
    }
}

pub fn cmd_latency(ctx: &Ctx) -> Result<i32> {
    let report = engine::latency().context("cannot run hayate-engine latency")?;
    if ctx.json {
        util::print_json(&report)?;
        return Ok(0);
    }
    println!("wsm-linux latency — jitter & scheduling analysis");
    println!(
        "  CPU           {} ({}C/{}T, {})",
        report["cpu_model"].as_str().unwrap_or("?"),
        report["physical_cores"].as_i64().unwrap_or(0),
        report["logical_cpus"].as_i64().unwrap_or(0),
        report["cpu_vendor"].as_str().unwrap_or("?")
    );
    println!(
        "  Jitter score  {}/100 (grade {})",
        report["jitter_score"].as_i64().unwrap_or(0),
        report["grade"].as_str().unwrap_or("?")
    );
    println!(
        "  L3 topology   {} group(s) (unified={})",
        report["l3_groups"].as_array().map(|a| a.len()).unwrap_or(0),
        report["unified_l3"].as_bool().unwrap_or(false)
    );
    if report["cpufreq"]["available"].as_bool().unwrap_or(false) {
        println!(
            "  cpufreq       driver={} governor={} epp={}",
            report["cpufreq"]["driver"].as_str().unwrap_or("?"),
            report["cpufreq"]["current_governor"]
                .as_str()
                .unwrap_or("?"),
            report["cpufreq"]["epp"].as_str().unwrap_or("?")
        );
    }
    println!(
        "  KVM/IO        ignore_msrs={} report_ignored_msrs={} io_uring_ready={} thp={}",
        report["kvm_ignore_msrs"].as_str().unwrap_or("?"),
        report["kvm_report_ignored_msrs"].as_str().unwrap_or("?"),
        report["io_uring_ready"].as_bool().unwrap_or(false),
        report["thp_enabled"].as_str().unwrap_or("?")
    );
    println!(
        "  Core split    vCPU=[{}]  host/emu=[{}]",
        fmt_cpu_list(&report["recommended_vcpu_cpus"]),
        fmt_cpu_list(&report["recommended_host_cpus"])
    );
    if let Some(findings) = report["findings"].as_array() {
        if !findings.is_empty() {
            println!("\nfindings:");
            for f in findings {
                if let Some(s) = f.as_str() {
                    println!("  + {s}");
                }
            }
        }
    }
    if let Some(actions) = report["actions"].as_array() {
        if !actions.is_empty() {
            println!("\nrecommended actions:");
            for a in actions {
                if let Some(s) = a.as_str() {
                    println!("  - {s}");
                }
            }
        }
    }
    Ok(0)
}

pub fn cmd_optimize(ctx: &Ctx, profile: &str, apply: bool) -> Result<i32> {
    let snapshot = engine::snapshot().context("cannot run hayate-engine snapshot")?;
    let latency = snapshot.latency;
    let spec = HostSpec::from_probe(&snapshot.host, &latency);
    let (cfg, rationale) = recommend_config(&spec, profile);
    let config_path = ctx.config_path.clone().unwrap_or_else(paths::config_path);
    let toml_out = format!(
        "# Generated by `wsm-linux optimize --profile {} --apply`\n{}",
        cfg.profile,
        cfg.to_toml()
    );

    if apply {
        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        if config_path.is_file() {
            let backup = config_path.with_extension("toml.bak");
            let _ = fs::copy(&config_path, &backup);
        }
        fs::write(&config_path, &toml_out)
            .with_context(|| format!("cannot write {}", config_path.display()))?;
    }

    if ctx.json {
        util::print_json(&json!({
            "applied": apply,
            "path": config_path,
            "profile": cfg.profile,
            "config": cfg,
            "rationale": rationale,
            "jitter_score": latency["jitter_score"],
            "grade": latency["grade"],
        }))?;
    } else {
        println!(
            "wsm-linux optimize — profile '{}' (host jitter score: {}/100 grade {})",
            cfg.profile,
            latency["jitter_score"].as_i64().unwrap_or(0),
            latency["grade"].as_str().unwrap_or("?")
        );
        for line in &rationale {
            println!("  * {line}");
        }
        println!();
        if apply {
            println!("wrote optimized config to {}", config_path.display());
        } else {
            println!("preview (pass --apply to write {}):", config_path.display());
            println!("{toml_out}");
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zen3_6c_31g_hayate_profile() {
        let host = HostSpec {
            cores: 6,
            total_mem_mib: 32004,
            is_amd: true,
            has_nvidia: true,
            io_uring_ready: true,
            hugepages_free_mib: 0,
        };
        let (cfg, notes) = recommend_config(&host, "hayate");
        assert_eq!(cfg.cpus, 5);
        assert_eq!(cfg.memory_mib, 12_288);
        assert_eq!(cfg.disk_bus, "nvme");
        assert_eq!(cfg.cache, "none");
        assert_eq!(cfg.aio, "io_uring");
        assert_eq!(cfg.gpu, "vmware-svga");
        assert!(cfg.validate().is_ok());
        assert!(!notes.is_empty());
    }

    #[test]
    fn low_ram_shizuku_profile() {
        let host = HostSpec {
            cores: 4,
            total_mem_mib: 8192,
            is_amd: false,
            has_nvidia: false,
            io_uring_ready: false,
            hugepages_free_mib: 0,
        };
        let (cfg, _) = recommend_config(&host, "shizuku");
        assert_eq!(cfg.cpus, 2);
        assert_eq!(cfg.memory_mib, 2048);
        assert_eq!(cfg.cache, "writeback");
        assert_eq!(cfg.aio, "threads");
        assert_eq!(cfg.hugepages, 0);
        assert!(cfg.validate().is_ok());
    }
}
