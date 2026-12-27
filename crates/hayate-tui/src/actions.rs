//! Side-effecting VM operations triggered from the dashboard.
//!
//! Starting a VM spawns `hayate-engine run` in its own session, exactly like
//! the original TUI did. Clone and delete operate on the VM directory and are
//! implemented without shelling out to extra tools (apart from `cp` for
//! reflink copies when available).

use crate::data::Paths;
use hayate_proto::paths;
use hayate_proto::state;
use hayate_proto::state::VmState;
use hayate_proto::validate_vm_name;
use serde_json::Value;
use std::fs::{self, OpenOptions};
use std::io;
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Which signal a stop request should deliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopSignal {
    Term,
    Kill,
}

/// Result of a stop/kill request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// At least one live process was signalled.
    Signalled,
    /// No engine or QEMU process was alive.
    NotRunning,
    /// The VM has no state file at all.
    NoState,
}

/// Find the `hayate` CLI binary: `$HAYATE_BIN`, a sibling of the TUI binary,
/// or `hayate` on `PATH`.
pub fn hayate_bin() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("HAYATE_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("wsm-linux");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join("wsm-linux");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Spawn the `hayate` CLI detached with the given arguments.
fn spawn_hayate(args: &[String]) -> Result<(), String> {
    let bin = hayate_bin().ok_or_else(|| "wsm-linux CLI not found in PATH".to_string())?;
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot spawn hayate: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Verify the VM is alive before trying to attach a viewer/terminal. Without
/// this check the spawned `hayate` helper fails silently in the background and
/// the TUI appears to do nothing when the user presses `v`/`p`.
fn require_running_vm(paths: &Paths, name: &str) -> Result<VmState, String> {
    validate_vm_name(name)?;
    let state = state::read_state(&paths.vm_dir(name))?
        .ok_or_else(|| format!("no state for '{name}' — press Enter to start it"))?;
    if !state::pid_alive(state.qemu_pid) && !state::pid_alive(state.pid) {
        return Err(format!("'{name}' is not running — press Enter to start it"));
    }
    Ok(state)
}

/// Parse a VNC endpoint like `127.0.0.1:0` into (host, port).
fn vnc_host_port(vnc: &str) -> Option<(String, u16)> {
    let trimmed = vnc.trim();
    let (host, display) = trimmed.rsplit_once(':')?;
    let port = 5900u16.checked_add(display.parse::<u16>().ok()?)?;
    let host = if host.is_empty() { "127.0.0.1" } else { host };
    Some((host.to_string(), port))
}

fn port_accepting(host: &str, port: u16) -> bool {
    let Ok(mut addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    addrs.any(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok())
}

/// Open the selected VM's VNC display through `wsm-linux view <vm>`.
pub fn open_view(paths: &Paths, name: &str) -> Result<(), String> {
    let state = require_running_vm(paths, name)?;
    let Some((host, port)) = vnc_host_port(&state.vnc) else {
        return Err(format!(
            "'{name}' has no VNC display configured (vnc='{}')",
            state.vnc
        ));
    };
    if !port_accepting(&host, port) {
        return Err(format!(
            "VNC display {host}:{port} is not accepting connections yet — wait until the VM finishes booting"
        ));
    }
    spawn_hayate(&["view".to_string(), name.to_string()])
}

/// Open an SSH session through `wsm-linux ssh <vm>`.
pub fn open_ssh(paths: &Paths, name: &str) -> Result<(), String> {
    let state = require_running_vm(paths, name)?;
    if state.ssh_port <= 0 {
        return Err(format!("'{name}' has no SSH port configured"));
    }
    if !port_accepting("127.0.0.1", state.ssh_port as u16) {
        return Err(format!(
            "SSH port 127.0.0.1:{} is not accepting connections yet — wait until the guest finishes booting",
            state.ssh_port
        ));
    }
    spawn_hayate(&["ssh".to_string(), name.to_string()])
}

/// Spawn `hayate-engine run` detached (new session); a helper thread reaps it.
pub fn start_vm(paths: &Paths, name: &str) -> Result<(), String> {
    validate_vm_name(name)?;
    let vm_dir = paths.vm_dir(name);
    let plan_file = vm_dir.join("plan.json");
    if !plan_file.is_file() {
        return Err(format!(
            "no plan.json at {} — boot it once with `wsm-linux up {name}` to create one",
            plan_file.display()
        ));
    }
    if let Some(s) = state::read_state(&vm_dir)? {
        if (s.engine_pid > 0 && state::pid_alive(s.engine_pid))
            || (s.qemu_pid > 0 && state::pid_alive(s.qemu_pid))
        {
            return Err(format!("'{name}' is already running"));
        }
    }
    if vm_dir.join("qmp.sock").exists() {
        let _ = fs::remove_file(vm_dir.join("qmp.sock"));
    }
    let engine = paths::engine_bin().ok_or_else(|| {
        "hayate-engine not found (set HAYATE_ENGINE or install it in PATH)".to_string()
    })?;
    fs::create_dir_all(&vm_dir).map_err(|e| format!("cannot create {}: {e}", vm_dir.display()))?;
    let runner_log = vm_dir.join("runner.log");
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&runner_log)
        .map_err(|e| format!("cannot open runner.log: {e}"))?;
    let log2 = log
        .try_clone()
        .map_err(|e| format!("cannot clone runner.log handle: {e}"))?;
    let mut cmd = Command::new(&engine);
    cmd.arg("run")
        .arg("--plan")
        .arg(&plan_file)
        .arg("--state")
        .arg(vm_dir.join("vm-state.json"))
        .arg("--events")
        .arg(vm_dir.join("events.jsonl"))
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2));
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot spawn {}: {e}", engine.display()))?;
    // Catch immediate failures (bad binary, duplicate start, invalid plan)
    // instead of reporting "starting…" for a process that already exited.
    for _ in 0..20 {
        match child.try_wait() {
            Ok(Some(status)) => {
                let detail = std::fs::read_to_string(&runner_log)
                    .ok()
                    .and_then(|text| {
                        text.lines()
                            .rev()
                            .find(|line| !line.trim().is_empty())
                            .map(str::trim)
                            .map(str::to_string)
                    })
                    .unwrap_or_default();
                if status.code() == Some(3) {
                    return Err(format!("'{name}' is already starting or running"));
                }
                let reason = if detail.is_empty() {
                    format!("hayate-engine exited immediately ({status})")
                } else {
                    format!("hayate-engine exited immediately ({status}): {detail}")
                };
                return Err(reason);
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
            Err(e) => return Err(format!("cannot monitor hayate-engine: {e}")),
        }
    }
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Send a signal to a PID if it is positive.
fn signal_pid(pid: i64, sig: i32) {
    if pid > 0 {
        unsafe {
            libc::kill(pid as libc::pid_t, sig);
        }
    }
}

/// Deliver SIGTERM or SIGKILL to a VM's engine and QEMU processes.
pub fn stop_vm(paths: &Paths, name: &str, which: StopSignal) -> Result<StopOutcome, String> {
    validate_vm_name(name)?;
    let Some(s) = state::read_state(&paths.vm_dir(name))? else {
        return Ok(StopOutcome::NoState);
    };
    let sig = match which {
        StopSignal::Term => libc::SIGTERM,
        StopSignal::Kill => libc::SIGKILL,
    };
    let mut any = false;
    for pid in [s.engine_pid, s.qemu_pid] {
        if pid > 0 && state::pid_alive(pid) {
            signal_pid(pid, sig);
            any = true;
        }
    }
    Ok(if any {
        StopOutcome::Signalled
    } else {
        StopOutcome::NotRunning
    })
}

/// Recursively compute the size of a directory in bytes (best effort).
pub fn dir_size(path: &Path) -> u64 {
    let Ok(rd) = fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            total = total.saturating_add(dir_size(&entry.path()));
        } else {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

/// Delete a stopped VM's directory. Returns the number of bytes reclaimed.
pub fn delete_vm(paths: &Paths, name: &str) -> Result<u64, String> {
    validate_vm_name(name)?;
    let dir = paths.vm_dir(name);
    if !dir.is_dir() {
        return Err(format!("'{name}' does not exist"));
    }
    if let Some(s) = state::read_state(&dir)? {
        if (s.engine_pid > 0 && state::pid_alive(s.engine_pid))
            || (s.qemu_pid > 0 && state::pid_alive(s.qemu_pid))
        {
            return Err(format!("'{name}' is still running — stop it first"));
        }
    }
    let freed = dir_size(&dir);
    fs::remove_dir_all(&dir).map_err(|e| format!("cannot delete {}: {e}", dir.display()))?;
    Ok(freed)
}

/// Choose the next free SSH host port above the ports referenced by plans.
pub fn next_ssh_port(paths: &Paths, base: i64) -> i64 {
    let mut max_port = base.max(2222);
    if let Ok(rd) = fs::read_dir(&paths.vms_dir) {
        for entry in rd.flatten() {
            let plan = entry.path().join("plan.json");
            if let Ok(text) = fs::read_to_string(&plan) {
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    if let Some(p) = v.get("ssh_port").and_then(|p| p.as_i64()) {
                        max_port = max_port.max(p);
                    }
                }
            }
            if let Ok(Some(s)) = state::read_state(&entry.path()) {
                let _ = s;
            }
        }
    }
    if max_port < 65535 {
        max_port + 1
    } else {
        2222
    }
}

/// Rewrite a cloned plan document for `dst` in `new_vm_dir`.
///
/// Pure so the tests can verify every rewritten field without touching disk.
pub fn rewrite_plan_for_clone(
    plan: &Value,
    src: &str,
    dst: &str,
    old_vm_dir: &Path,
    new_vm_dir: &Path,
    new_ssh_port: i64,
) -> Result<Value, String> {
    let mut plan = plan.clone();
    let obj = plan
        .as_object_mut()
        .ok_or_else(|| "plan.json is not an object".to_string())?;
    let old_dir = old_vm_dir.to_string_lossy().to_string();
    let new_dir = new_vm_dir.to_string_lossy().to_string();
    let old_port = obj.get("ssh_port").and_then(|v| v.as_i64()).unwrap_or(2222);
    obj.insert("name".to_string(), Value::String(dst.to_string()));
    obj.insert(
        "qmp".to_string(),
        Value::String(new_vm_dir.join("qmp.sock").to_string_lossy().to_string()),
    );
    obj.insert("ssh_port".to_string(), Value::from(new_ssh_port));
    obj.insert("vnc".to_string(), Value::String("127.0.0.1:0".to_string()));
    let old_hayate_name = format!("hayate-{src}");
    let new_hayate_name = format!("hayate-{dst}");
    let old_fwd = format!("tcp:127.0.0.1:{old_port}-:22");
    let new_fwd = format!("tcp:127.0.0.1:{new_ssh_port}-:22");
    if let Some(argv) = obj.get_mut("argv").and_then(|v| v.as_array_mut()) {
        let mut replace_next = false;
        let mut replace_vnc = false;
        for arg in argv.iter_mut() {
            let Some(s) = arg.as_str().map(|s| s.to_string()) else {
                replace_next = false;
                replace_vnc = false;
                continue;
            };
            if replace_next {
                if s == old_hayate_name {
                    *arg = Value::String(new_hayate_name.clone());
                }
                replace_next = false;
                continue;
            }
            if replace_vnc {
                *arg = Value::String("127.0.0.1:0".to_string());
                replace_vnc = false;
                continue;
            }
            if s == "-name" {
                replace_next = true;
                continue;
            }
            if s == "-vnc" {
                replace_vnc = true;
                continue;
            }
            if s.contains(&old_fwd) {
                *arg = Value::String(s.replace(&old_fwd, &new_fwd));
                continue;
            }
            if s.contains(&old_dir) {
                *arg = Value::String(s.replace(&old_dir, &new_dir));
            }
        }
    }
    Ok(plan)
}

/// Clone a VM directory: copy disk images (reflink when the filesystem allows
/// it) and rewrite `plan.json` for the new name and port.
pub fn clone_vm(paths: &Paths, src: &str, dst: &str) -> Result<PathBuf, String> {
    validate_vm_name(src)?;
    validate_vm_name(dst)?;
    let src_dir = paths.vm_dir(src);
    let dst_dir = paths.vm_dir(dst);
    if !src_dir.is_dir() {
        return Err(format!("'{src}' does not exist"));
    }
    if dst_dir.exists() {
        return Err(format!("'{dst}' already exists"));
    }
    if let Some(s) = state::read_state(&src_dir)? {
        if s.engine_pid > 0 && state::pid_alive(s.engine_pid) {
            return Err(format!("stop '{src}' before cloning it"));
        }
    }
    fs::create_dir_all(&dst_dir)
        .map_err(|e| format!("cannot create {}: {e}", dst_dir.display()))?;
    let plan_file = src_dir.join("plan.json");
    let mut copied_disk = false;
    if plan_file.is_file() {
        let text = fs::read_to_string(&plan_file)
            .map_err(|e| format!("cannot read {}: {e}", plan_file.display()))?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| format!("invalid {}: {e}", plan_file.display()))?;
        let port = next_ssh_port(paths, 2222);
        let rewritten = rewrite_plan_for_clone(&value, src, dst, &src_dir, &dst_dir, port)?;
        let out = serde_json::to_string_pretty(&rewritten)
            .map_err(|e| format!("cannot encode plan: {e}"))?;
        fs::write(dst_dir.join("plan.json"), format!("{out}\n"))
            .map_err(|e| format!("cannot write cloned plan: {e}"))?;
    }
    let rd =
        fs::read_dir(&src_dir).map_err(|e| format!("cannot list {}: {e}", src_dir.display()))?;
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let lower = name_str.to_ascii_lowercase();
        let is_disk = lower.ends_with(".qcow2")
            || lower.ends_with(".img")
            || lower.ends_with(".raw")
            || lower.ends_with(".iso");
        if !is_disk {
            continue;
        }
        let dest = dst_dir.join(name_str);
        copy_sparse(&path, &dest)?;
        copied_disk = true;
    }
    if !copied_disk && !dst_dir.join("plan.json").is_file() {
        let _ = fs::remove_dir_all(&dst_dir);
        return Err(format!(
            "'{src}' has neither a plan nor a disk image to clone"
        ));
    }
    Ok(dst_dir)
}

/// Copy a disk image preserving sparseness and using reflinks when supported.
fn copy_sparse(src: &Path, dst: &Path) -> Result<(), String> {
    let status = Command::new("cp")
        .arg("--reflink=auto")
        .arg("--sparse=always")
        .arg(src)
        .arg(dst)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    if let Ok(st) = status {
        if st.success() {
            return Ok(());
        }
    }
    fs::copy(src, dst).map_err(|e: io::Error| {
        format!("cannot copy {} to {}: {e}", src.display(), dst.display())
    })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hayate-tui-act-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rewrite_plan_updates_fields_and_argv() {
        let old_dir = Path::new("/data/vms/macos");
        let new_dir = Path::new("/data/vms/macos-copy");
        let plan = json!({
            "name": "macos",
            "ssh_port": 2222,
            "vnc": "127.0.0.1:3",
            "qmp": "/data/vms/macos/qmp.sock",
            "argv": [
                "/usr/bin/qemu-system-x86_64",
                "-name", "hayate-macos",
                "-vnc", "127.0.0.1:3",
                "-netdev", "user,id=net0,hostfwd=tcp:127.0.0.1:2222-:22",
                "-drive", "file=/data/vms/macos/disk.qcow2,if=none"
            ]
        });
        let out =
            rewrite_plan_for_clone(&plan, "macos", "macos-copy", old_dir, new_dir, 2223).unwrap();
        assert_eq!(out["name"], "macos-copy");
        assert_eq!(out["ssh_port"], 2223);
        assert_eq!(out["vnc"], "127.0.0.1:0");
        assert_eq!(out["qmp"], "/data/vms/macos-copy/qmp.sock");
        let argv: Vec<String> = out["argv"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(argv[2], "hayate-macos-copy");
        assert_eq!(argv[4], "127.0.0.1:0");
        assert_eq!(argv[6], "user,id=net0,hostfwd=tcp:127.0.0.1:2223-:22");
        assert_eq!(argv[8], "file=/data/vms/macos-copy/disk.qcow2,if=none");
        assert!(rewrite_plan_for_clone(&json!([]), "a", "b", old_dir, new_dir, 1).is_err());
    }

    #[test]
    fn next_port_skips_existing() {
        let root = temp_root("port");
        let paths = Paths::rooted(&root);
        fs::create_dir_all(paths.vm_dir("a")).unwrap();
        fs::write(paths.vm_dir("a").join("plan.json"), r#"{"ssh_port":2230}"#).unwrap();
        fs::create_dir_all(paths.vm_dir("b")).unwrap();
        fs::write(paths.vm_dir("b").join("plan.json"), r#"{"ssh_port":2225}"#).unwrap();
        assert_eq!(next_ssh_port(&paths, 2222), 2231);
        fs::create_dir_all(paths.vm_dir("c")).unwrap();
        fs::write(paths.vm_dir("c").join("plan.json"), r#"{"ssh_port":65535}"#).unwrap();
        assert_eq!(next_ssh_port(&paths, 2222), 2222);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clone_copies_plan_and_disk() {
        let root = temp_root("clone");
        let paths = Paths::rooted(&root);
        fs::create_dir_all(paths.vm_dir("src")).unwrap();
        let plan = json!({
            "name": "src",
            "ssh_port": 2222,
            "vnc": "127.0.0.1:1",
            "qmp": paths.vm_dir("src").join("qmp.sock").to_string_lossy(),
            "argv": [
                "-name", "hayate-src",
                "-vnc", "127.0.0.1:1",
                "-netdev", "user,hostfwd=tcp:127.0.0.1:2222-:22",
                "-drive", format!("file={}/disk.qcow2", paths.vm_dir("src").display())
            ]
        });
        fs::write(paths.vm_dir("src").join("plan.json"), plan.to_string()).unwrap();
        fs::write(paths.vm_dir("src").join("disk.qcow2"), b"fake qcow2").unwrap();
        fs::write(paths.vm_dir("src").join("serial.log"), b"not copied").unwrap();
        let new_dir = clone_vm(&paths, "src", "dst").unwrap();
        assert!(new_dir.join("plan.json").is_file());
        assert_eq!(fs::read(new_dir.join("disk.qcow2")).unwrap(), b"fake qcow2");
        assert!(!new_dir.join("serial.log").exists());
        let cloned: Value =
            serde_json::from_str(&fs::read_to_string(new_dir.join("plan.json")).unwrap()).unwrap();
        assert_eq!(cloned["name"].as_str(), Some("dst"));
        assert_eq!(cloned["ssh_port"].as_u64(), Some(2223));
        assert_eq!(
            cloned["qmp"].as_str(),
            Some(new_dir.join("qmp.sock").to_string_lossy().as_ref())
        );
        let argv = cloned["argv"].as_array().unwrap();
        assert_eq!(argv[1].as_str(), Some("hayate-dst"));
        assert_eq!(argv[3].as_str(), Some("127.0.0.1:0"));
        assert_eq!(
            argv[5].as_str(),
            Some("user,hostfwd=tcp:127.0.0.1:2223-:22")
        );
        assert_eq!(argv[7], format!("file={}/disk.qcow2", new_dir.display()));
        assert!(clone_vm(&paths, "src", "dst").is_err());
        assert!(clone_vm(&paths, "missing", "x").is_err());
        assert!(clone_vm(&paths, "src", "Bad Name").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_removes_dir_and_reports_size() {
        let root = temp_root("delete");
        let paths = Paths::rooted(&root);
        fs::create_dir_all(paths.vm_dir("victim")).unwrap();
        fs::write(paths.vm_dir("victim").join("disk.qcow2"), vec![0u8; 100]).unwrap();
        let freed = delete_vm(&paths, "victim").unwrap();
        assert!(freed >= 100);
        assert!(!paths.vm_dir("victim").exists());
        assert!(delete_vm(&paths, "victim").is_err());
        assert!(delete_vm(&paths, "../escape").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn stop_without_state_is_no_state() {
        let root = temp_root("stop");
        let paths = Paths::rooted(&root);
        assert_eq!(
            stop_vm(&paths, "ghost", StopSignal::Term).unwrap(),
            StopOutcome::NoState
        );
        fs::create_dir_all(paths.vm_dir("ghost")).unwrap();
        assert_eq!(
            stop_vm(&paths, "ghost", StopSignal::Kill).unwrap(),
            StopOutcome::NoState
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn start_requires_plan() {
        let root = temp_root("start");
        let paths = Paths::rooted(&root);
        fs::create_dir_all(paths.vm_dir("noplan")).unwrap();
        let err = start_vm(&paths, "noplan").unwrap_err();
        assert!(err.contains("no plan.json"));
        assert!(start_vm(&paths, "bad name").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn dir_size_sums_nested_files() {
        let root = temp_root("size");
        let sub = root.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(root.join("a"), vec![0u8; 10]).unwrap();
        fs::write(sub.join("b"), vec![0u8; 20]).unwrap();
        assert_eq!(dir_size(&root), 30);
        assert_eq!(dir_size(&root.join("missing")), 0);
        let _ = fs::remove_dir_all(&root);
    }
    #[test]
    fn vnc_endpoint_parsing_is_strict() {
        assert_eq!(
            vnc_host_port("127.0.0.1:0"),
            Some(("127.0.0.1".into(), 5900))
        );
        assert_eq!(vnc_host_port(":2"), Some(("127.0.0.1".into(), 5902)));
        assert_eq!(vnc_host_port("bad"), None);
        assert_eq!(vnc_host_port("127.0.0.1:notaport"), None);
    }

    #[test]
    fn open_view_rejects_stopped_vm_with_clear_error() {
        let root = temp_root("view-stopped");
        let paths = Paths::rooted(&root);
        let dir = paths.vm_dir("alpha");
        fs::create_dir_all(&dir).unwrap();
        let err = open_view(&paths, "alpha").unwrap_err();
        assert!(
            err.contains("no state") || err.contains("not running"),
            "{err}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn closed_local_port_is_not_reported_as_accepting() {
        // Bind an ephemeral port, then drop it so nothing listens there.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert!(!port_accepting("127.0.0.1", port));
    }
}
