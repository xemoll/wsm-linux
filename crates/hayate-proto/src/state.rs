//! VM state written by `hayate-engine run` (`vm-state.json`), discovery across
//! all VMs, liveness probing and /proc based metrics.

use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub fn parse_vnc_endpoint(vnc: &str) -> Option<(String, u16)> {
    let (host, display) = vnc.split(',').next()?.trim().rsplit_once(':')?;
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    if host.starts_with('-')
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-:[]".contains(&byte))
    {
        return None;
    }
    Some((host.to_owned(), 5900u16.checked_add(display.parse().ok()?)?))
}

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
        Ok(text) => serde_json::from_str::<VmState>(&text)
            .map(|mut state| {
                if state.qemu_pid == 0 {
                    state.qemu_pid = state.pid;
                }
                Some(state)
            })
            .map_err(|e| format!("invalid state file {}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

fn has_arg(pid: i64, option: &[u8], value: &[u8]) -> bool {
    if !(2..=i32::MAX as i64).contains(&pid) {
        return false;
    }
    let Ok(cmdline) = fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    let mut args = cmdline.split(|byte| *byte == 0).skip(1);
    if option == b"--plan" && args.next() != Some(b"run".as_slice()) {
        return false;
    }
    args.clone()
        .zip(args.skip(1))
        .any(|pair| pair == (option, value))
}

fn qemu_matches(pid: i64, dir: &Path) -> bool {
    has_arg(
        pid,
        b"-qmp",
        format!("unix:{}/qmp.sock,server=on,wait=off", dir.display()).as_bytes(),
    )
}

impl VmState {
    fn active(&self) -> bool {
        matches!(
            self.status.as_str(),
            "starting" | "running" | "stopping" | "paused"
        )
    }

    pub fn engine_alive(&self, dir: &Path) -> bool {
        self.active()
            && has_arg(
                self.engine_pid,
                b"--plan",
                dir.join("plan.json").as_os_str().as_encoded_bytes(),
            )
    }

    pub fn qemu_alive(&self, dir: &Path) -> bool {
        self.active() && qemu_matches(self.qemu_pid, dir)
    }

    pub fn alive(&self, dir: &Path) -> bool {
        self.qemu_alive(dir) || self.engine_alive(dir)
    }

    pub fn launch_ready(&self, dir: &Path, runner: u32) -> bool {
        self.engine_pid == i64::from(runner)
            && self.status == "running"
            && self.qemu_alive(dir)
            && self.engine_alive(dir)
    }

    pub fn signal(&self, dir: &Path, signal: i32) -> Result<bool, String> {
        let mut sent = false;
        for (pid, is_vm) in [
            (self.qemu_pid, Self::qemu_alive as fn(&Self, &Path) -> bool),
            (self.engine_pid, Self::engine_alive),
        ] {
            if !is_vm(self, dir) {
                continue;
            }
            let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as i32, 0) };
            if fd < 0 {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::ESRCH) {
                    continue;
                }
                return Err(format!("cannot open process {pid}: {error}"));
            }
            let handle = unsafe { OwnedFd::from_raw_fd(fd as i32) };
            if !is_vm(self, dir) {
                continue;
            }
            if unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    handle.as_raw_fd(),
                    signal,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                )
            } < 0
            {
                let error = std::io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::ESRCH) {
                    return Err(format!("cannot signal process {pid}: {error}"));
                }
            } else {
                sent = true;
            }
        }
        Ok(sent)
    }
}

pub fn stop(dir: &Path, timeout: Duration) -> Result<(bool, bool, u64), String> {
    let vm = read_state(dir)?.ok_or_else(|| format!("no VM state in {}", dir.display()))?;
    let began = Instant::now();
    if !vm.signal(dir, libc::SIGTERM)? {
        return Ok((true, false, 0));
    }
    let mut forced = false;
    while vm.alive(dir) {
        if began.elapsed() >= timeout {
            if forced {
                if began.elapsed().saturating_sub(timeout) >= Duration::from_secs(3) {
                    return Err(format!("VM still alive after SIGKILL: {}", dir.display()));
                }
            } else {
                vm.signal(dir, libc::SIGKILL)?;
                forced = true;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok((false, forced, began.elapsed().as_millis() as u64))
}

pub fn lock_stopped(dir: &Path) -> Result<File, String> {
    if dir.is_symlink() {
        return Err(format!("refusing linked VM directory: {}", dir.display()));
    }
    let lock = File::options()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join("vm-state.json.lock"))
        .map_err(|err| format!("cannot open VM lock at {}: {err}", dir.display()))?;
    lock.try_lock().map_err(|err| {
        format!(
            "VM is already starting or running, or being modified ({}): {err}",
            dir.display()
        )
    })?;
    if read_state(dir)?.is_some_and(|state| state.alive(dir)) {
        return Err(format!(
            "VM is already starting or running: {}",
            dir.display()
        ));
    }
    Ok(lock)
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
    if pid <= 1 {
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
    if matches!(fields.first().copied(), Some("Z" | "X" | "x")) {
        return None;
    }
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
impl VmSummary {
    pub fn metrics(&self, dir: &Path) -> Option<VmMetrics> {
        if self.alive && qemu_matches(self.qemu_pid, dir) {
            vm_metrics(self.qemu_pid)
        } else {
            None
        }
    }
}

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
    let alive = s.alive(dir);
    let status = match s.status.as_str() {
        "running" | "paused" | "stopping" => {
            if alive {
                s.status.clone()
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
        name,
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

pub fn vm_dirs(vms_dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(vms_dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_dir())
                && entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| crate::validate_vm_name(name).is_ok())
        })
        .map(|entry| entry.path())
}

/// Discover all VMs under `vms_dir`, sorted by name.
pub fn list_vms(vms_dir: &Path) -> Vec<VmSummary> {
    let mut out: Vec<_> = vm_dirs(vms_dir)
        .filter_map(|dir| summarize_vm(&dir))
        .collect();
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
        assert!(!pid_alive(1));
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
        assert!(!s.launch_ready(&vmdir, std::process::id()));
        assert!(!s.signal(&vmdir, 0).unwrap());
        assert_eq!(s.vcpus, 4);
        let sum = summarize_vm(&vmdir).unwrap();
        assert_eq!(sum.name, "demo");
        assert_eq!(sum.status, "stale");
        assert!(!sum.alive);
        let lock = lock_stopped(&vmdir).unwrap();
        assert!(lock_stopped(&vmdir).is_err());
        drop(lock);
        assert!(lock_stopped(&vmdir).is_ok());
        let mut stopped = s;
        stopped.status = "stopped".into();
        assert!(!stopped.alive(&vmdir));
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
