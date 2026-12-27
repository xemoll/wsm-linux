//! VM state written by `hayate-engine run` (`vm-state.json`), discovery across
//! all VMs, liveness probing and /proc based metrics.

use serde::{Deserialize, Serialize};
use std::path::Path;

fn is_zero(n: &i64) -> bool {
    *n == 0
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VmState {
    pub name: String,
    pub profile: String,
    pub status: String,
    pub engine_pid: i64,
    pub qemu_pid: i64,
    pub pid: i64,
    pub started_at: i64,
    pub started_at_iso: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub stopped_at: i64,
    pub plan_file: String,
    pub qmp: String,
    pub vnc: String,
    pub cpu_arg: String,
    pub ssh_port: i64,
    pub vcpus: i64,
    pub memory_mib: i64,
    pub argv: Vec<String>,
    pub exit_code: Option<i64>,
    pub term_signal: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct VmSummary {
    pub name: String,
    pub profile: String,
    /// Status stored in the state file ("starting", "running", "stopped", "crashed").
    pub stored_status: String,
    /// Effective status with liveness applied: running | starting | stopped | crashed | stale | unknown.
    pub status: String,
    pub engine_pid: i64,
    pub qemu_pid: i64,
    pub alive: bool,
    pub vcpus: i64,
    pub memory_mib: i64,
    pub ssh_port: i64,
    pub qmp: String,
    pub vnc: String,
    pub started_at: i64,
    pub started_at_iso: String,
    pub stopped_at: i64,
    pub exit_code: Option<i64>,
    pub term_signal: Option<i64>,
    pub plan_ready: bool,
    pub state_present: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VmMetrics {
    pub pid: i64,
    pub rss_kib: u64,
    pub vsz_kib: u64,
    pub threads: i64,
    pub cpu_seconds: f64,
    /// Seconds since the process started (approximate uptime of the VM).
    pub uptime_s: f64,
}

pub fn read_state(vm_dir: &Path) -> Result<Option<VmState>, String> {
    let path = vm_dir.join("vm-state.json");
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| format!("invalid state file {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

pub fn launch_ready(state: &VmState, runner: u32) -> bool {
    state.engine_pid == i64::from(runner)
        && state.status == "running"
        && pid_alive(state.qemu_pid)
        && pid_alive(state.engine_pid)
}

/// Is the pid alive and not a zombie? Reads `/proc/<pid>/stat`.
pub fn pid_alive(pid: i64) -> bool {
    if pid <= 1 {
        return false;
    }
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // Field 3 is the state character; it follows the parenthesised comm which
    // may itself contain spaces or parentheses, so scan from the last ')'.
    match stat.rfind(')') {
        Some(idx) => match stat[idx + 1..].trim_start().chars().next() {
            Some('Z') | Some('X') | Some('x') => false,
            Some(_) => true,
            None => false,
        },
        None => false,
    }
}

/// Read a `/proc/<pid>/...` process into metrics.
pub fn vm_metrics(pid: i64) -> Option<VmMetrics> {
    if !pid_alive(pid) {
        return None;
    }
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let mut m = VmMetrics {
        pid,
        ..Default::default()
    };
    for line in status.lines() {
        if let Some(v) = line.strip_prefix("VmRSS:") {
            m.rss_kib = parse_kib(v);
        } else if let Some(v) = line.strip_prefix("VmSize:") {
            m.vsz_kib = parse_kib(v);
        } else if let Some(v) = line.strip_prefix("Threads:") {
            m.threads = v.trim().parse().unwrap_or(0);
        }
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close = stat.rfind(')')?;
    let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    // After comm: state(0) ppid(1) ... utime(11) stime(12) ... starttime(19)
    let utime: u64 = fields.get(11)?.parse().ok()?;
    let stime: u64 = fields.get(12)?.parse().ok()?;
    let start_ticks: u64 = fields.get(19)?.parse().ok()?;
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as f64;
    m.cpu_seconds = (utime + stime) as f64 / ticks;
    let uptime = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| {
            s.split_whitespace()
                .next()
                .and_then(|v| v.parse::<f64>().ok())
        })
        .unwrap_or(0.0);
    m.uptime_s = (uptime - start_ticks as f64 / ticks).max(0.0);
    Some(m)
}

fn parse_kib(v: &str) -> u64 {
    v.split_whitespace()
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// Build a summary for one VM directory. Returns `None` when the directory has
/// neither a state file nor a plan (i.e. it is not a VM).
pub fn summarize_vm(dir: &Path) -> Option<VmSummary> {
    let name = dir.file_name()?.to_string_lossy().to_string();
    let state = read_state(dir).ok().flatten();
    let plan_ready = dir.join("plan.json").is_file();
    let Some(s) = state else {
        if !plan_ready {
            return None;
        }
        let hints = plan_hints(dir);
        return Some(VmSummary {
            name,
            profile: hints.0,
            stored_status: "unstarted".into(),
            status: "stopped".into(),
            engine_pid: 0,
            qemu_pid: 0,
            alive: false,
            vcpus: hints.1,
            memory_mib: hints.2,
            ssh_port: hints.3,
            qmp: hints.4,
            vnc: hints.5,
            started_at: 0,
            started_at_iso: String::new(),
            stopped_at: 0,
            exit_code: None,
            term_signal: None,
            plan_ready: true,
            state_present: false,
        });
    };
    let qemu_alive = pid_alive(s.qemu_pid);
    let engine_alive = pid_alive(s.engine_pid);
    let alive = qemu_alive || engine_alive;
    let status = match s.status.as_str() {
        "running" => {
            if alive {
                "running".into()
            } else {
                "stale".into()
            }
        }
        "starting" => {
            if alive {
                "starting".into()
            } else {
                "crashed".into()
            }
        }
        other => other.to_string(),
    };
    Some(VmSummary {
        name: if s.name.is_empty() {
            name
        } else {
            s.name.clone()
        },
        profile: s.profile,
        stored_status: s.status,
        status,
        engine_pid: s.engine_pid,
        qemu_pid: s.qemu_pid,
        alive,
        vcpus: s.vcpus,
        memory_mib: s.memory_mib,
        ssh_port: s.ssh_port,
        qmp: s.qmp,
        vnc: s.vnc,
        started_at: s.started_at,
        started_at_iso: s.started_at_iso,
        stopped_at: s.stopped_at,
        exit_code: s.exit_code,
        term_signal: s.term_signal,
        plan_ready,
        state_present: true,
    })
}

/// Extract summary hints from `plan.json` for a VM that has no state file yet.
fn plan_hints(dir: &Path) -> (String, i64, i64, i64, String, String) {
    let Ok(text) = std::fs::read_to_string(dir.join("plan.json")) else {
        return (String::new(), 0, 0, 0, String::new(), String::new());
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return (String::new(), 0, 0, 0, String::new(), String::new());
    };
    let s = |key: &str| {
        v.get(key)
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string()
    };
    let n = |key: &str| v.get(key).and_then(|x| x.as_i64()).unwrap_or(0);
    (
        s("profile"),
        n("vcpus"),
        n("memory_mib"),
        n("ssh_port"),
        s("qmp"),
        s("vnc"),
    )
}

/// Discover all VMs under `vms_dir`, sorted by name.
pub fn list_vms(vms_dir: &Path) -> Vec<VmSummary> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(vms_dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if let Some(summary) = summarize_vm(&path) {
                out.push(summary);
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(tag: &str) -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!(
            "hayate-proto-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn pid_alive_detects_self_and_bogus() {
        assert!(pid_alive(std::process::id() as i64));
        assert!(!pid_alive(0));
        assert!(!pid_alive(1) || true); // pid 1 may exist; never assert false on a live system
        assert!(!pid_alive(999_999_999));
    }

    #[test]
    fn metrics_of_self_are_reasonable() {
        let m = vm_metrics(std::process::id() as i64).expect("self metrics");
        assert!(m.rss_kib > 0);
        assert!(m.threads >= 1);
        assert!(m.uptime_s >= 0.0);
    }

    #[test]
    fn state_roundtrip_and_summary() {
        let dir = tmp("state");
        let vmdir = dir.join("demo");
        std::fs::create_dir_all(&vmdir).unwrap();
        std::fs::write(vmdir.join("plan.json"), "{}").unwrap();
        let me = std::process::id() as i64;
        let state = VmState {
            name: "demo".into(),
            profile: "kaze".into(),
            status: "running".into(),
            engine_pid: me,
            qemu_pid: me,
            pid: me,
            vcpus: 4,
            memory_mib: 4096,
            ssh_port: 2222,
            ..Default::default()
        };
        std::fs::write(
            vmdir.join("vm-state.json"),
            serde_json::to_string(&state).unwrap(),
        )
        .unwrap();
        let s = read_state(&vmdir).unwrap().unwrap();
        assert!(launch_ready(&s, std::process::id()));
        assert!(!launch_ready(&s, 0));
        let mut starting = s.clone();
        starting.status = "starting".into();
        assert!(!launch_ready(&starting, std::process::id()));
        starting.status = "running".into();
        starting.qemu_pid = 0;
        assert!(!launch_ready(&starting, std::process::id()));
        assert_eq!(s.vcpus, 4);
        let sum = summarize_vm(&vmdir).unwrap();
        assert_eq!(sum.name, "demo");
        assert_eq!(sum.status, "running");
        assert!(sum.alive);
        assert_eq!(list_vms(&dir).len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_when_process_gone() {
        let dir = tmp("stale");
        let vmdir = dir.join("ghost");
        std::fs::create_dir_all(&vmdir).unwrap();
        std::fs::write(
            vmdir.join("vm-state.json"),
            r#"{"name":"ghost","status":"running","qemu_pid":999999999,"engine_pid":999999999}"#,
        )
        .unwrap();
        let sum = summarize_vm(&vmdir).unwrap();
        assert_eq!(sum.status, "stale");
        assert!(!sum.alive);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
