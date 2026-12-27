//! Deep host & live VM bottleneck diagnostics (`wsm-linux diag`).
//!
//! Checks CPU topology, SMT sibling overlap, per-core governor/EPP settings,
//! `/dev/hugepages` writability, active VPN/TUN tunnels that can throttle Apple
//! CDN recovery downloads, memory headroom, and QEMU thread affinity conflicts.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use hayate_proto::{paths, state};
use serde_json::{json, Value};

use super::{util, Ctx};

/// Severity level for a diagnostic finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Ok,
    Info,
    Warn,
    Fail,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Ok => "ok",
            Severity::Info => "info",
            Severity::Warn => "warn",
            Severity::Fail => "fail",
        }
    }

    pub fn badge(self) -> &'static str {
        match self {
            Severity::Ok => "[ OK ]",
            Severity::Info => "[INFO]",
            Severity::Warn => "[WARN]",
            Severity::Fail => "[FAIL]",
        }
    }
}

/// One structured diagnostic check item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagFinding {
    pub id: String,
    pub category: String,
    pub severity: Severity,
    pub title: String,
    pub detail: String,
    pub fix: Option<String>,
}

impl DiagFinding {
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "category": self.category,
            "severity": self.severity.as_str(),
            "title": self.title,
            "detail": self.detail,
            "fix": self.fix,
        })
    }
}

/// Parsed snapshot of one thread under `/proc/<pid>/task/<tid>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadAffinity {
    pub tid: u32,
    pub comm: String,
    pub allowed_cpus: Vec<u32>,
    pub is_vcpu: bool,
    pub vcpu_index: Option<u32>,
}

/// Parse a Linux CPU list string such as `"0,2-4,7"` into a sorted, deduplicated vector.
pub fn parse_cpu_list(raw: &str) -> Vec<u32> {
    let mut out = BTreeSet::new();
    for part in raw.trim().split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        if let Some((a, b)) = p.split_once('-') {
            if let (Ok(start), Ok(end)) = (a.trim().parse::<u32>(), b.trim().parse::<u32>()) {
                let (lo, hi) = if start <= end {
                    (start, end)
                } else {
                    (end, start)
                };
                for c in lo..=hi {
                    out.insert(c);
                }
            }
        } else if let Ok(single) = p.parse::<u32>() {
            out.insert(single);
        }
    }
    out.into_iter().collect()
}

/// Format a CPU list back into a compact readable string.
pub fn format_cpu_list(cpus: &[u32]) -> String {
    if cpus.is_empty() {
        return "none".into();
    }
    let mut sorted = cpus.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts = Vec::new();
    let mut start = sorted[0];
    let mut prev = sorted[0];
    for &c in &sorted[1..] {
        if c == prev + 1 {
            prev = c;
        } else {
            if start == prev {
                parts.push(start.to_string());
            } else {
                parts.push(format!("{start}-{prev}"));
            }
            start = c;
            prev = c;
        }
    }
    if start == prev {
        parts.push(start.to_string());
    } else {
        parts.push(format!("{start}-{prev}"));
    }
    parts.join(",")
}

/// Detect whether a thread name belongs to a QEMU KVM vCPU (`CPU 0/KVM`).
pub fn parse_vcpu_comm(comm: &str) -> Option<u32> {
    let rest = comm.strip_prefix("CPU ")?;
    let idx_str = rest.strip_suffix("/KVM")?;
    idx_str.trim().parse::<u32>().ok()
}

/// Parse the `Cpus_allowed_list:` line from `/proc/<pid>/status`.
pub fn parse_status_affinity(status_text: &str) -> Vec<u32> {
    for line in status_text.lines() {
        if let Some(rest) = line.strip_prefix("Cpus_allowed_list:") {
            return parse_cpu_list(rest);
        }
    }
    Vec::new()
}

/// Inspect all threads of a live process and return their affinity masks.
pub fn scan_process_threads(pid: u32) -> Vec<ThreadAffinity> {
    let task_dir = Path::new("/proc").join(pid.to_string()).join("task");
    let Ok(rd) = fs::read_dir(&task_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in rd.flatten() {
        let Ok(tid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let path = entry.path();
        let comm = fs::read_to_string(path.join("comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let status = fs::read_to_string(path.join("status")).unwrap_or_default();
        let allowed_cpus = parse_status_affinity(&status);
        let vcpu_index = parse_vcpu_comm(&comm);
        out.push(ThreadAffinity {
            tid,
            comm,
            allowed_cpus,
            is_vcpu: vcpu_index.is_some(),
            vcpu_index,
        });
    }
    out.sort_by_key(|t| {
        (
            if t.is_vcpu { 0 } else { 1 },
            t.vcpu_index.unwrap_or(999),
            t.tid,
        )
    });
    out
}

/// Read SMT sibling map from `/sys/devices/system/cpu/cpu*/topology/thread_siblings_list`.
pub fn read_smt_siblings() -> BTreeMap<u32, Vec<u32>> {
    let mut map = BTreeMap::new();
    let cpu_root = Path::new("/sys/devices/system/cpu");
    let Ok(rd) = fs::read_dir(cpu_root) else {
        return map;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(num_str) = name.strip_prefix("cpu") else {
            continue;
        };
        if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(cpu) = num_str.parse::<u32>() else {
            continue;
        };
        let sib_path = entry.path().join("topology/thread_siblings_list");
        if let Ok(text) = fs::read_to_string(sib_path) {
            map.insert(cpu, parse_cpu_list(&text));
        }
    }
    map
}

/// Report any housekeeping thread whose allowed CPU set overlaps a vCPU's physical core.
pub fn detect_smt_contention(
    threads: &[ThreadAffinity],
    siblings: &BTreeMap<u32, Vec<u32>>,
) -> Vec<(ThreadAffinity, Vec<u32>)> {
    let mut vcpu_cores = BTreeSet::new();
    for t in threads {
        if t.is_vcpu {
            for &c in &t.allowed_cpus {
                vcpu_cores.insert(c);
                if let Some(sibs) = siblings.get(&c) {
                    for &s in sibs {
                        vcpu_cores.insert(s);
                    }
                }
            }
        }
    }
    if vcpu_cores.is_empty() {
        return Vec::new();
    }
    let mut conflicts = Vec::new();
    for t in threads {
        if t.is_vcpu {
            continue;
        }
        let overlap: Vec<u32> = t
            .allowed_cpus
            .iter()
            .copied()
            .filter(|c| vcpu_cores.contains(c))
            .collect();
        if !overlap.is_empty() {
            conflicts.push((t.clone(), overlap));
        }
    }
    conflicts
}

/// Parse the network interface name from `ip route get 1.1.1.1` output.
pub fn parse_route_device(route_output: &str) -> Option<String> {
    let tokens: Vec<&str> = route_output.split_whitespace().collect();
    for pair in tokens.windows(2) {
        if pair[0] == "dev" && !pair[1].is_empty() {
            return Some(pair[1].to_string());
        }
    }
    None
}

/// Heuristic check for VPN / proxy tunnel interfaces that commonly throttle Apple CDN downloads.
pub fn is_tunnel_interface(iface: &str) -> bool {
    let lower = iface.to_ascii_lowercase();
    lower.contains("tun")
        || lower.contains("tap")
        || lower.contains("wg")
        || lower.contains("xray")
        || lower.contains("happ")
        || lower.contains("clash")
        || lower.contains("mihomo")
        || lower.contains("sing")
        || lower.contains("v2ray")
        || lower.contains("tailscale")
        || lower.contains("nordlynx")
        || lower.contains("ppp")
}

/// Inspect per-core cpufreq governors under `/sys/devices/system/cpu/cpu*/cpufreq`.
pub fn read_core_governors() -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    let cpu_root = Path::new("/sys/devices/system/cpu");
    let Ok(rd) = fs::read_dir(cpu_root) else {
        return counts;
    };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("cpu")
            || name.len() == 3
            || !name[3..].bytes().all(|b| b.is_ascii_digit())
        {
            continue;
        }
        let gov_path = entry.path().join("cpufreq/scaling_governor");
        if let Ok(text) = fs::read_to_string(gov_path) {
            let gov = text.trim().to_string();
            if !gov.is_empty() {
                *counts.entry(gov).or_insert(0) += 1;
            }
        }
    }
    counts
}

/// Read `/proc/meminfo` numeric KiB fields into a map.
pub fn parse_meminfo_kib(text: &str) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let Some((k, rest)) = line.split_once(':') else {
            continue;
        };
        if let Some(num) = rest.split_whitespace().next() {
            if let Ok(val) = num.parse::<u64>() {
                out.insert(k.trim().to_string(), val);
            }
        }
    }
    out
}

/// Read `/proc/loadavg` first three load numbers.
pub fn parse_loadavg(text: &str) -> Option<(f64, f64, f64)> {
    let mut it = text.split_whitespace();
    let l1 = it.next()?.parse::<f64>().ok()?;
    let l5 = it.next()?.parse::<f64>().ok()?;
    let l15 = it.next()?.parse::<f64>().ok()?;
    Some((l1, l5, l15))
}

/// Run the full diagnostic suite for the host and optional VM name.
pub fn collect_diagnostics(vm_name: Option<&str>) -> Vec<DiagFinding> {
    let mut findings = Vec::new();

    // 1. CPU governors
    let govs = read_core_governors();
    if !govs.is_empty() {
        let summary: Vec<String> = govs.iter().map(|(g, n)| format!("{g}×{n}")).collect();
        let all_perf = govs.len() == 1 && govs.contains_key("performance");
        findings.push(DiagFinding {
            id: "cpufreq".into(),
            category: "cpu".into(),
            severity: if all_perf {
                Severity::Ok
            } else {
                Severity::Info
            },
            title: "CPU governor".into(),
            detail: summary.join(", "),
            fix: if all_perf {
                None
            } else {
                Some("sudo cpupower frequency-set -g performance".into())
            },
        });
    }

    // 2. Host load average
    if let Ok(load_text) = fs::read_to_string("/proc/loadavg") {
        if let Some((l1, l5, l15)) = parse_loadavg(&load_text) {
            let sev = if l1 > 10.0 {
                Severity::Warn
            } else {
                Severity::Ok
            };
            findings.push(DiagFinding {
                id: "loadavg".into(),
                category: "cpu".into(),
                severity: sev,
                title: "Host load average".into(),
                detail: format!("{l1:.2} / {l5:.2} / {l15:.2}"),
                fix: if sev == Severity::Warn {
                    Some("close heavy background CPU tasks or lower guest vCPUs".into())
                } else {
                    None
                },
            });
        }
    }

    // 3. Memory & hugepages writability
    if let Ok(mem_text) = fs::read_to_string("/proc/meminfo") {
        let mem = parse_meminfo_kib(&mem_text);
        let avail_mib = mem.get("MemAvailable").copied().unwrap_or(0) / 1024;
        let total_mib = mem.get("MemTotal").copied().unwrap_or(0) / 1024;
        let hp_total = mem.get("HugePages_Total").copied().unwrap_or(0);
        let hp_free = mem.get("HugePages_Free").copied().unwrap_or(0);
        let hp_size_kib = mem.get("Hugepagesize").copied().unwrap_or(0);
        let hp_free_mib = hp_free.saturating_mul(hp_size_kib) / 1024;

        let mem_sev = if avail_mib < 2048 {
            Severity::Fail
        } else if avail_mib < 5120 {
            Severity::Warn
        } else {
            Severity::Ok
        };
        findings.push(DiagFinding {
            id: "memory".into(),
            category: "memory".into(),
            severity: mem_sev,
            title: "Host memory headroom".into(),
            detail: format!("{avail_mib} MiB available of {total_mib} MiB"),
            fix: if mem_sev == Severity::Ok {
                None
            } else {
                Some("close unused desktop apps or lower guest memory_mib".into())
            },
        });

        if hp_total > 0 {
            let writable = unsafe {
                let c = std::ffi::CString::new("/dev/hugepages").unwrap();
                libc::access(c.as_ptr(), libc::R_OK | libc::W_OK | libc::X_OK) == 0
            };
            if writable {
                findings.push(DiagFinding {
                    id: "hugepages_perms".into(),
                    category: "memory".into(),
                    severity: Severity::Ok,
                    title: "Hugepages access".into(),
                    detail: format!("{hp_free}/{hp_total} pages free ({hp_free_mib} MiB) and /dev/hugepages is writable"),
                    fix: None,
                });
            } else {
                findings.push(DiagFinding {
                    id: "hugepages_perms".into(),
                    category: "memory".into(),
                    severity: Severity::Warn,
                    title: "Hugepages blocked by permissions".into(),
                    detail: format!("{hp_free}/{hp_total} pages free ({hp_free_mib} MiB), but /dev/hugepages is not writable"),
                    fix: Some("sudo chown root:kvm /dev/hugepages && sudo chmod 1775 /dev/hugepages".into()),
                });
            }
        }
    }

    // 4. Default route / VPN tunnel check
    if let Ok(out) = Command::new("ip")
        .args(["route", "get", "1.1.1.1"])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(dev) = parse_route_device(&text) {
                if is_tunnel_interface(&dev) {
                    findings.push(DiagFinding {
                        id: "network_vpn".into(),
                        category: "network".into(),
                        severity: Severity::Warn,
                        title: "VPN/tunnel route active".into(),
                        detail: format!("default route uses '{dev}', which can throttle macOS Recovery downloads from Apple CDN"),
                        fix: Some("add *.apple.com and swcdn.apple.com to VPN bypass/direct rules".into()),
                    });
                } else {
                    findings.push(DiagFinding {
                        id: "network_vpn".into(),
                        category: "network".into(),
                        severity: Severity::Ok,
                        title: "Direct default route".into(),
                        detail: format!("default route uses '{dev}'"),
                        fix: None,
                    });
                }
            }
        }
    }

    // 5. Optional live VM thread contention analysis
    if let Some(name) = vm_name {
        let vm_dir = paths::vm_dir(name);
        if let Ok(Some(st)) = state::read_state(&vm_dir) {
            let pid = if st.qemu_pid > 0 { st.qemu_pid } else { st.pid };
            if pid > 0 && state::pid_alive(pid) {
                let threads = scan_process_threads(pid as u32);
                let sibs = read_smt_siblings();
                let conflicts = detect_smt_contention(&threads, &sibs);
                if conflicts.is_empty() {
                    findings.push(DiagFinding {
                        id: "vm_smt".into(),
                        category: "vm".into(),
                        severity: Severity::Ok,
                        title: format!("VM '{name}' SMT isolation"),
                        detail: format!("{} thread(s) scanned on pid {pid}; zero housekeeping/vCPU core overlap", threads.len()),
                        fix: None,
                    });
                } else {
                    let names: Vec<String> = conflicts
                        .iter()
                        .take(5)
                        .map(|(t, ov)| format!("{}({})->[{}]", t.comm, t.tid, format_cpu_list(ov)))
                        .collect();
                    findings.push(DiagFinding {
                        id: "vm_smt".into(),
                        category: "vm".into(),
                        severity: Severity::Warn,
                        title: format!("VM '{name}' SMT contention"),
                        detail: format!(
                            "{} housekeeping thread(s) overlap vCPU physical cores: {}",
                            conflicts.len(),
                            names.join(", ")
                        ),
                        fix: Some(
                            "pin housekeeping threads to an unused physical core with taskset -cp"
                                .into(),
                        ),
                    });
                }
            }
        }
    }

    findings
}

/// CLI handler for `wsm-linux diag [vm]`.
pub fn cmd_diag(ctx: &Ctx, vm_name: Option<&str>) -> Result<i32> {
    let findings = collect_diagnostics(vm_name);
    let warns = findings
        .iter()
        .filter(|f| f.severity == Severity::Warn)
        .count();
    let fails = findings
        .iter()
        .filter(|f| f.severity == Severity::Fail)
        .count();
    if ctx.json {
        let items: Vec<Value> = findings.iter().map(DiagFinding::to_json).collect();
        util::print_json(&json!({
            "findings": items,
            "summary": {
                "total": findings.len(),
                "warn": warns,
                "fail": fails,
            },
        }))?;
        return Ok(if fails > 0 { 1 } else { 0 });
    }
    println!("wsm-linux diag — deep host & VM bottleneck diagnostics");
    for f in &findings {
        println!("  {} {:<30} {}", f.severity.badge(), f.title, f.detail);
        if let Some(fix) = &f.fix {
            println!("         fix: {fix}");
        }
    }
    println!(
        "\nsummary: {} finding(s), {} warn, {} fail",
        findings.len(),
        warns,
        fails
    );
    Ok(if fails > 0 { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_list_parse_and_format() {
        assert_eq!(parse_cpu_list("0,2-4,4,7"), vec![0, 2, 3, 4, 7]);
        assert_eq!(parse_cpu_list(""), Vec::<u32>::new());
        assert_eq!(format_cpu_list(&[0, 1, 2, 5, 7, 8, 9]), "0-2,5,7-9");
        assert_eq!(format_cpu_list(&[]), "none");
    }

    #[test]
    fn vcpu_comm_parsing() {
        assert_eq!(parse_vcpu_comm("CPU 0/KVM"), Some(0));
        assert_eq!(parse_vcpu_comm("CPU 11/KVM"), Some(11));
        assert_eq!(parse_vcpu_comm("vnc_worker"), None);
        assert_eq!(parse_vcpu_comm("IO mon_iothread"), None);
    }

    #[test]
    fn smt_contention_detection() {
        let mut sibs = BTreeMap::new();
        sibs.insert(0, vec![0, 6]);
        sibs.insert(1, vec![1, 7]);
        sibs.insert(5, vec![5, 11]);

        let threads = vec![
            ThreadAffinity {
                tid: 1,
                comm: "CPU 0/KVM".into(),
                allowed_cpus: vec![0],
                is_vcpu: true,
                vcpu_index: Some(0),
            },
            ThreadAffinity {
                tid: 2,
                comm: "vnc_worker".into(),
                allowed_cpus: vec![5, 6, 11],
                is_vcpu: false,
                vcpu_index: None,
            },
            ThreadAffinity {
                tid: 3,
                comm: "IO mon_iothread".into(),
                allowed_cpus: vec![5, 11],
                is_vcpu: false,
                vcpu_index: None,
            },
        ];
        let conflicts = detect_smt_contention(&threads, &sibs);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].0.comm, "vnc_worker");
        assert_eq!(conflicts[0].1, vec![6]);
    }

    #[test]
    fn route_and_tunnel_detection() {
        let dev = parse_route_device("1.1.1.1 dev happ-xray src 172.19.0.1 uid 1000");
        assert_eq!(dev.as_deref(), Some("happ-xray"));
        assert!(is_tunnel_interface("happ-xray"));
        assert!(is_tunnel_interface("wg0"));
        assert!(is_tunnel_interface("tun0"));
        assert!(!is_tunnel_interface("enp4s0"));
        assert!(!is_tunnel_interface("wlan0"));
    }

    #[test]
    fn meminfo_and_loadavg_parsing() {
        let mem = parse_meminfo_kib("MemTotal:       32772096 kB\nMemAvailable:    8123456 kB\n");
        assert_eq!(mem.get("MemTotal"), Some(&32772096));
        assert_eq!(mem.get("MemAvailable"), Some(&8123456));
        assert_eq!(
            parse_loadavg("1.81 2.66 3.00 5/1944 455566"),
            Some((1.81, 2.66, 3.00))
        );
        assert_eq!(parse_loadavg("bad"), None);
    }
}
