//! `wsm-linux latency` and `wsm-linux optimize`: hardware-aware tuning for smooth,
//! low-jitter macOS virtualization on Linux/KVM.

use anyhow::{Context, Result};
use hayate_proto::config::Config;
use hayate_proto::engine;
use hayate_proto::paths;
use serde_json::{json, Value};
use std::fs;

use super::{util, Ctx};

fn recommend_config(mut cfg: Config, host: &Value, profile: &str) -> (Config, Vec<String>) {
    let cores = host["cpu"]["cores"].as_i64().unwrap_or(1).max(1);
    let headroom = match cores {
        8.. => 2,
        4.. => 1,
        _ => 0,
    };
    let mut recommended = host["cpu"]["recommended_vcpus"]
        .as_i64()
        .unwrap_or(cores - headroom)
        .clamp(1, cores);
    let small = profile == "shizuku";
    if profile == "hayate" && cores > 1 && host["cpu"]["threads_per_core"] == 1 {
        recommended = recommended.min(cores - 1);
    }
    if small {
        recommended = recommended.min(2);
    }
    cfg.profile = profile.into();
    cfg.cpus = cfg.cpus.min(recommended);
    cfg.memory_mib = cfg.memory_mib.min(if small { 4096 } else { 8192 });
    let cpu = if cfg.cpus == 0 {
        format!("auto (currently {recommended} of {cores} cores)")
    } else {
        format!("{} of {cores} cores", cfg.cpus)
    };
    let memory = if cfg.memory_mib == 0 {
        format!(
            "auto (reserve {} MiB for Linux unless using a separate hugepage pool)",
            host["memory"]["reserve_mib"].as_i64().unwrap_or(2048)
        )
    } else {
        format!("up to {} MiB", cfg.memory_mib)
    };
    let rationale = vec![
        format!("vCPUs: {cpu}; memory: {memory}"),
        format!(
            "disk: {}, cache={}, aio={}; automatic I/O is chosen per image at plan time",
            cfg.disk_bus, cfg.cache, cfg.aio
        ),
    ];
    (cfg, rationale)
}

pub(crate) fn existing_config(ctx: &Ctx, path: &std::path::Path) -> Result<Config> {
    if path.is_symlink() {
        anyhow::bail!("configuration is a symlink; use --config with the target path");
    }
    if path.try_exists()? {
        super::load_config(ctx)
    } else {
        Ok(Config::default())
    }
}

pub(crate) fn save_config(path: &std::path::Path, config: &Config) -> Result<()> {
    config
        .validate()
        .map_err(|errors| anyhow::anyhow!("{}", errors.join("; ")))?;
    let content = config.to_toml();
    anyhow::ensure!(!content.is_empty(), "cannot serialize configuration");
    if path.try_exists()? {
        let previous = fs::read_to_string(path)?;
        if previous == content {
            return Ok(());
        }
        super::vm::write_atomic(&path.with_extension("toml.bak"), &previous)
            .context("cannot back up configuration; original left unchanged")?;
    }
    super::vm::write_atomic(path, &content)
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
    let config_path = ctx.config_path.clone().unwrap_or_else(paths::config_path);
    let current = existing_config(ctx, &config_path)?;
    let snapshot = engine::snapshot().context("cannot run hayate-engine snapshot")?;
    let latency = snapshot.latency;
    let (cfg, rationale) = recommend_config(current, &snapshot.host, profile);
    cfg.validate()
        .map_err(|errors| anyhow::anyhow!("{}", errors.join("; ")))?;
    if apply {
        save_config(&config_path, &cfg)?;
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
            println!("{}", cfg.to_toml());
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommendations_keep_auto_dynamic_and_honor_user_limits() {
        let host =
            json!({"cpu": {"cores": 6, "recommended_vcpus": 3}, "memory": {"reserve_mib": 3840}});
        let (auto, notes) = recommend_config(Config::default(), &host, "hayate");
        assert_eq!((auto.cpus, auto.memory_mib), (0, 0));
        assert!(notes[0].contains("3 of 6") && notes[0].contains("3840"));
        assert_eq!(auto.disk_bus, "sata");
        assert_eq!(auto.cache, "auto");
        assert_eq!(auto.aio, "auto");
        let manual = Config {
            cpus: 6,
            memory_mib: 3072,
            gpu: "std".into(),
            disk_bus: "virtio".into(),
            aio: "threads".into(),
            qemu_bin: "/custom/qemu".into(),
            ssh_port: 2345,
            extra_args: vec!["-S".into()],
            ..Config::default()
        };
        let (tuned, _) = recommend_config(manual.clone(), &host, "kaze");
        assert_eq!(tuned, Config { cpus: 3, ..manual });
        let (small, _) = recommend_config(tuned, &host, "shizuku");
        assert_eq!((small.cpus, small.memory_mib), (2, 3072));
        assert!(small.validate().is_ok());
    }
}
