//! Comprehensive Markdown / JSON system & VM health report generator (`wsm-linux report`).
//!
//! Combines host probe data, latency jitter score, deep diagnostics (`diag`),
//! live VM state/disk size, and transfer folder stats into a single shareable
//! report for troubleshooting or benchmarking.

use std::fs;
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use hayate_proto::{config::Config, engine, paths, state};
use hayate_share::protocol::{format_bytes, summarize_transfer_dir};
use serde_json::{json, Value};

use super::diagnostics::{collect_diagnostics, DiagFinding, Severity};
use super::{util, Ctx};

/// Structured snapshot used to render both Markdown and JSON reports.
#[derive(Debug, Clone)]
pub struct HealthReport {
    pub cpu_model: String,
    pub cores: i64,
    pub logical_cpus: i64,
    pub kernel: String,
    pub os_name: String,
    pub jitter_score: i64,
    pub jitter_grade: String,
    pub mem_avail_mib: i64,
    pub mem_total_mib: i64,
    pub hp_free: i64,
    pub hp_total: i64,
    pub findings: Vec<DiagFinding>,
    pub vm_name: Option<String>,
    pub vm_status: Option<String>,
    pub vm_disk_bytes: u64,
    pub transfer_files: usize,
    pub transfer_bytes: u64,
    pub transfer_port: u16,
}

impl HealthReport {
    pub fn build(cfg: &Config, vm_name: Option<&str>) -> Self {
        let (probe, latency) = engine::snapshot()
            .map(|s| (s.host, s.latency))
            .unwrap_or((Value::Null, Value::Null));
        let findings = collect_diagnostics(vm_name);

        let transfer_dir = if cfg.share.transfer_dir.is_empty() {
            paths::data_dir().join("transfer")
        } else {
            Path::new(&cfg.share.transfer_dir).to_path_buf()
        };
        let xfer_stats =
            summarize_transfer_dir(&transfer_dir, Duration::from_secs(300)).unwrap_or_default();

        let (vm_status, vm_disk_bytes) = if let Some(name) = vm_name {
            let dir = paths::vm_dir(name);
            let st = state::read_state(&dir).ok().flatten();
            let status = st.map(|s| {
                let alive = state::pid_alive(s.qemu_pid) || state::pid_alive(s.pid);
                if alive {
                    "running".to_string()
                } else {
                    s.status
                }
            });
            let disk = fs::metadata(dir.join("disk.qcow2"))
                .map(|m| m.len())
                .unwrap_or(0);
            (status, disk)
        } else {
            (None, 0)
        };

        Self {
            cpu_model: probe["cpu_model"].as_str().unwrap_or("unknown").to_string(),
            cores: probe
                .pointer("/cpu/cores")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            logical_cpus: probe
                .pointer("/cpu/logical")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            kernel: probe["kernel"].as_str().unwrap_or("unknown").to_string(),
            os_name: probe["os"].as_str().unwrap_or("Linux").to_string(),
            jitter_score: latency["jitter_score"].as_i64().unwrap_or(0),
            jitter_grade: latency["grade"].as_str().unwrap_or("?").to_string(),
            mem_avail_mib: probe
                .pointer("/memory/available_mib")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            mem_total_mib: probe
                .pointer("/memory/total_mib")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            hp_free: probe
                .pointer("/hugepages/free")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            hp_total: probe
                .pointer("/hugepages/total")
                .and_then(Value::as_i64)
                .unwrap_or(0),
            findings,
            vm_name: vm_name.map(str::to_string),
            vm_status,
            vm_disk_bytes,
            transfer_files: xfer_stats.file_count,
            transfer_bytes: xfer_stats.total_bytes,
            transfer_port: cfg.share.transfer_port,
        }
    }

    pub fn warn_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == Severity::Warn)
            .count()
    }

    pub fn fail_count(&self) -> usize {
        self.findings
            .iter()
            .filter(|f| f.severity == Severity::Fail)
            .count()
    }

    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# Hayate System & VM Health Report\n\n");
        out.push_str("## Host\n");
        out.push_str(&format!(
            "- **OS:** {} (kernel `{}`)\n",
            self.os_name, self.kernel
        ));
        out.push_str(&format!(
            "- **CPU:** {} ({}C / {}T)\n",
            self.cpu_model, self.cores, self.logical_cpus
        ));
        out.push_str(&format!(
            "- **Jitter score:** {}/100 (grade `{}`)\n",
            self.jitter_score, self.jitter_grade
        ));
        out.push_str(&format!(
            "- **Memory:** {} MiB available / {} MiB total\n",
            self.mem_avail_mib, self.mem_total_mib
        ));
        out.push_str(&format!(
            "- **Hugepages (2 MiB):** {} / {} free\n",
            self.hp_free, self.hp_total
        ));
        out.push_str(&format!(
            "- **Transfer port:** `:{}` ({} files, {})\n",
            self.transfer_port,
            self.transfer_files,
            format_bytes(self.transfer_bytes)
        ));

        if let Some(name) = &self.vm_name {
            out.push_str(&format!("\n## VM `{name}`\n"));
            out.push_str(&format!(
                "- **Status:** {}\n",
                self.vm_status.as_deref().unwrap_or("unknown")
            ));
            out.push_str(&format!(
                "- **Disk size:** {}\n",
                format_bytes(self.vm_disk_bytes)
            ));
        }

        out.push_str("\n## Diagnostics\n");
        out.push_str("| Status | Check | Detail | Fix |\n");
        out.push_str("| :--- | :--- | :--- | :--- |\n");
        for f in &self.findings {
            let fix = f.fix.as_deref().unwrap_or("-");
            out.push_str(&format!(
                "| {} | {} | {} | {} |\n",
                f.severity.as_str().to_uppercase(),
                f.title,
                f.detail.replace('|', "/"),
                fix.replace('|', "/")
            ));
        }
        out.push_str(&format!(
            "\n**Summary:** {} findings, {} warn, {} fail.\n",
            self.findings.len(),
            self.warn_count(),
            self.fail_count()
        ));
        out
    }

    pub fn to_json(&self) -> Value {
        json!({
            "host": {
                "os": self.os_name,
                "kernel": self.kernel,
                "cpu_model": self.cpu_model,
                "cores": self.cores,
                "logical_cpus": self.logical_cpus,
                "jitter_score": self.jitter_score,
                "jitter_grade": self.jitter_grade,
                "mem_avail_mib": self.mem_avail_mib,
                "mem_total_mib": self.mem_total_mib,
                "hugepages_free": self.hp_free,
                "hugepages_total": self.hp_total,
            },
            "transfer": {
                "port": self.transfer_port,
                "file_count": self.transfer_files,
                "total_bytes": self.transfer_bytes,
            },
            "vm": {
                "name": self.vm_name,
                "status": self.vm_status,
                "disk_bytes": self.vm_disk_bytes,
            },
            "findings": self.findings.iter().map(DiagFinding::to_json).collect::<Vec<_>>(),
            "summary": {
                "total": self.findings.len(),
                "warn": self.warn_count(),
                "fail": self.fail_count(),
            },
        })
    }
}

/// CLI handler for `wsm-linux report [vm] [--out FILE]`.
pub fn cmd_report(
    ctx: &Ctx,
    cfg: &Config,
    vm_name: Option<&str>,
    out_path: Option<&Path>,
) -> Result<i32> {
    let report = HealthReport::build(cfg, vm_name);
    if ctx.json {
        let val = report.to_json();
        if let Some(p) = out_path {
            let text = serde_json::to_string_pretty(&val)?;
            fs::write(p, text).with_context(|| format!("cannot write {}", p.display()))?;
            println!("wrote JSON report to {}", p.display());
        } else {
            util::print_json(&val)?;
        }
        return Ok(0);
    }
    let md = report.to_markdown();
    if let Some(p) = out_path {
        fs::write(p, &md).with_context(|| format!("cannot write {}", p.display()))?;
        println!("wrote Markdown report to {}", p.display());
    } else {
        print!("{md}");
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_and_json_report_rendering() {
        let r = HealthReport {
            cpu_model: "AMD Ryzen 5 5600".into(),
            cores: 6,
            logical_cpus: 12,
            kernel: "7.3.6".into(),
            os_name: "Omarchy".into(),
            jitter_score: 92,
            jitter_grade: "A".into(),
            mem_avail_mib: 6000,
            mem_total_mib: 32004,
            hp_free: 4096,
            hp_total: 4096,
            findings: vec![DiagFinding {
                id: "test".into(),
                category: "cpu".into(),
                severity: Severity::Warn,
                title: "Test check".into(),
                detail: "some | detail".into(),
                fix: Some("do fix".into()),
            }],
            vm_name: Some("macos".into()),
            vm_status: Some("running".into()),
            vm_disk_bytes: 3_500_000_000,
            transfer_files: 2,
            transfer_bytes: 1024,
            transfer_port: 8088,
        };
        let md = r.to_markdown();
        assert!(md.contains("AMD Ryzen 5 5600"));
        assert!(md.contains("some / detail"));
        assert!(md.contains("1 warn, 0 fail"));

        let j = r.to_json();
        assert_eq!(j["summary"]["warn"], 1);
        assert_eq!(j["transfer"]["port"], 8088);
        assert_eq!(j["vm"]["name"], "macos");
    }
}
