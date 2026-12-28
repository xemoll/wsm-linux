//! Side-effecting VM operations triggered from the dashboard.
//!
//! Starting a VM spawns `hayate-engine run` in its own session, exactly like
//! the original TUI did.

use crate::data::Paths;
use hayate_proto::engine;
use hayate_proto::state;
use hayate_proto::state::{parse_vnc_endpoint, VmState};
use hayate_proto::validate_vm_name;
use serde_json::Value;
use std::collections::HashSet;
use std::ffi::CString;
use std::fs;
use std::net::TcpListener;
use std::net::{TcpStream, ToSocketAddrs};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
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

fn cli(paths: &Paths) -> Result<Command, String> {
    let mut command = Command::new(hayate_bin().ok_or("wsm-linux CLI not found in PATH")?);
    command.env("HAYATE_DATA_DIR", &paths.data_dir);
    Ok(command)
}

fn cli_output(paths: &Paths, args: &[&str]) -> Result<Vec<u8>, String> {
    let mut command = cli(paths)?;
    if !matches!(args, ["view", _, "--start"]) {
        command.env_remove("WSM_OSK");
    }
    let output = command
        .args(args)
        .output()
        .map_err(|err| format!("cannot run wsm-linux: {err}"))?;
    if !output.status.success() {
        let reason = String::from_utf8_lossy(&output.stderr);
        return Err(reason
            .lines()
            .next()
            .unwrap_or("wsm-linux failed")
            .to_string());
    }
    Ok(output.stdout)
}

pub(crate) fn list_apps(paths: &Paths, name: &str) -> Result<Vec<String>, String> {
    require_running_vm(paths, name)?;
    let bytes = cli_output(paths, &["apps", name, "--json"])?;
    let mut data: Value = serde_json::from_slice(&bytes).map_err(|err| err.to_string())?;
    serde_json::from_value(data["apps"].take()).map_err(|err| format!("invalid app list: {err}"))
}

pub(crate) fn app_action(
    paths: &Paths,
    name: &str,
    app: &str,
    shortcut: bool,
) -> Result<String, String> {
    if shortcut {
        cli_output(paths, &["desktop", "export", name, &format!("--app={app}")])?;
        Ok(format!("Exported Linux shortcut for '{app}' on '{name}'"))
    } else {
        cli_output(paths, &["open", name, "--view", "--", app])?;
        Ok(format!("Opened '{app}' on '{name}'"))
    }
}

pub(crate) fn require_running_vm(paths: &Paths, name: &str) -> Result<VmState, String> {
    validate_vm_name(name)?;
    let state = state::read_state(&paths.vm_dir(name))?
        .ok_or_else(|| format!("no state for '{name}' — press Enter to start it"))?;
    if !state.qemu_alive(&paths.vm_dir(name)) {
        return Err(format!("'{name}' is not running — press Enter to start it"));
    }
    Ok(state)
}

fn port_accepting(host: &str, port: u16) -> bool {
    let host = host
        .strip_prefix('[')
        .and_then(|addr| addr.strip_suffix(']'))
        .unwrap_or(host);
    let Ok(mut addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    addrs.any(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(300)).is_ok())
}

/// Open the selected VM's VNC display through `wsm-linux view <vm>`.
pub fn open_view(paths: &Paths, name: &str, start: bool) -> Result<(), String> {
    if start {
        validate_vm_name(name)?;
        return cli_output(paths, &["view", name, "--start"]).map(|_| ());
    }
    let state = require_running_vm(paths, name)?;
    let Some((host, port)) = parse_vnc_endpoint(&state.vnc) else {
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
    cli_output(paths, &["view", name]).map(|_| ())
}

/// Open an SSH session through `wsm-linux ssh <vm>`.
pub fn prepare_ssh(paths: &Paths, name: &str) -> Result<Command, String> {
    let state = require_running_vm(paths, name)?;
    if !(1..=65535).contains(&state.ssh_port) {
        return Err(format!("'{name}' has no SSH port configured"));
    }
    let mut cli = cli(paths)?;
    cli.args(["ssh", name]);
    Ok(cli)
}

/// Spawn `hayate-engine run` detached (new session); a helper thread reaps it.
pub fn start_vm(paths: &Paths, name: &str) -> Result<(), String> {
    validate_vm_name(name)?;
    let vm_dir = paths.vm_dir(name);
    engine::start_saved(&vm_dir).map(|_| ())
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
    let any = s.signal(&paths.vm_dir(name), sig)?;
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
    let _lock = state::lock_stopped(&dir)?;
    let freed = dir_size(&dir);
    fs::remove_dir_all(&dir).map_err(|e| format!("cannot delete {}: {e}", dir.display()))?;
    Ok(freed)
}

fn clone_ports(paths: &Paths) -> Result<(u16, u16), String> {
    let mut used = HashSet::new();
    let mut highest = 2222;
    for vm in state::list_vms(&paths.vms_dir) {
        if let Ok(port) = u16::try_from(vm.ssh_port) {
            highest = highest.max(port);
            used.insert(port);
        }
        if let Some((_, port)) = parse_vnc_endpoint(&vm.vnc) {
            used.insert(port);
        }
    }
    let available =
        |port: &u16| !used.contains(port) && TcpListener::bind(("127.0.0.1", *port)).is_ok();
    let ssh = (highest..=u16::MAX)
        .skip(1)
        .chain(2222..=highest)
        .find(available)
        .ok_or("no free SSH port")?;
    let vnc = (5900..=65535)
        .find(|port| *port != ssh && available(port))
        .ok_or("no free VNC port")?;
    Ok((ssh, vnc - 5900))
}

fn clone_mac(name: &str) -> String {
    let hash = name.bytes().fold(1469598103934665603_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(1099511628211)
    });
    format!(
        "52:54:00:{:02x}:{:02x}:{:02x}",
        (hash >> 16) & 255,
        (hash >> 8) & 255,
        hash & 255
    )
}

fn rewrite_plan_for_clone(
    mut plan: Value,
    src: &str,
    dst: &str,
    old_vm_dir: &Path,
    new_vm_dir: &Path,
) -> Result<Value, String> {
    let obj = plan.as_object_mut().ok_or("plan.json is not an object")?;
    let old_dir = format!("{}/", old_vm_dir.display());
    let new_dir = format!("{}/", new_vm_dir.display());
    let qmp = new_vm_dir.join("qmp.sock");
    std::os::unix::net::SocketAddr::from_pathname(&qmp)
        .map_err(|err| format!("invalid QMP socket path: {err}; try a shorter name"))?;
    let argv = obj
        .get_mut("argv")
        .and_then(Value::as_array_mut)
        .ok_or("missing argv in plan")?;
    let mut option = String::new();
    for arg in argv {
        let value = arg.as_str().ok_or("invalid argv in plan")?;
        let mut updated = value.replace(&old_dir, &new_dir);
        match option.as_str() {
            "-name" if value == format!("hayate-{src}") => updated = format!("hayate-{dst}"),
            "-device" if value.contains("netdev=net0") => {
                if let Some(mac) = value.split(',').find_map(|item| item.strip_prefix("mac=")) {
                    updated =
                        updated.replace(&format!("mac={mac}"), &format!("mac={}", clone_mac(dst)));
                }
            }
            "-drive" => {
                let has = |field| value.split(',').any(|item| item == field);
                let mut files = value
                    .split(',')
                    .filter_map(|item| item.strip_prefix("file="));
                let file = files.next().ok_or("unsupported drive in plan")?;
                if file.is_empty() || files.next().is_some() {
                    return Err("ambiguous drive in plan".into());
                }
                let path = Path::new(file);
                if path.starts_with(old_vm_dir)
                    && (path.parent() != Some(old_vm_dir) || !image_file(path) || !path.is_file())
                {
                    return Err(format!("missing or unsupported local image: {file}"));
                }
                if !has("readonly=on") && !has("snapshot=on") {
                    if has("id=BaseSystem") {
                        updated.push_str(",snapshot=on");
                    } else if path.parent() != Some(old_vm_dir) {
                        return Err(format!(
                            "cannot safely clone external writable drive: {file}"
                        ));
                    }
                }
            }
            "-blockdev" | "-hda" | "-hdb" | "-hdc" | "-hdd" | "-pflash" => {
                return Err(format!("cannot safely clone custom drive {option}"))
            }
            _ => {}
        }
        option.clear();
        if value.starts_with('-') {
            option.push_str(value);
        }
        *arg = Value::String(updated);
    }
    obj.insert("name".into(), Value::from(dst));
    obj.insert("qmp".into(), Value::from(qmp.to_string_lossy().as_ref()));
    Ok(plan)
}

fn assign_clone_ports(plan: &mut Value, (ssh, display): (u16, u16)) -> Result<(), String> {
    let old_port = plan["ssh_port"].as_i64().unwrap_or(2222);
    let old_fwd = format!("hostfwd=tcp:127.0.0.1:{old_port}-:");
    let new_fwd = format!("hostfwd=tcp:127.0.0.1:{ssh}-:");
    let mut vnc = String::new();
    let argv = plan["argv"].as_array_mut().ok_or("missing argv in plan")?;
    let mut args = argv.iter_mut();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            Some("-vnc") => {
                vnc = format!("127.0.0.1:{display}");
                *args.next().ok_or("missing VNC address")? = Value::from(vnc.as_str());
            }
            Some("-netdev") => {
                let network = args.next().ok_or("missing network device")?;
                let options = network.as_str().ok_or("invalid network device")?;
                *network = Value::from(options.replace(&old_fwd, &new_fwd));
            }
            _ => {}
        }
    }
    plan["ssh_port"] = Value::from(ssh);
    plan["vnc"] = Value::from(vnc);
    Ok(())
}

fn image_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "qcow2" | "img" | "raw" | "iso" | "fd"
            )
        })
}

fn publish_clone(staging: &Path, destination: &Path) -> Result<(), String> {
    let from =
        CString::new(staging.as_os_str().as_encoded_bytes()).map_err(|err| err.to_string())?;
    let to =
        CString::new(destination.as_os_str().as_encoded_bytes()).map_err(|err| err.to_string())?;
    if unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    } != 0
    {
        return Err(format!(
            "cannot publish clone {}: {}",
            destination.display(),
            std::io::Error::last_os_error()
        ));
    }
    Ok(())
}

pub fn clone_vm(paths: &Paths, src: &str, dst: &str) -> Result<PathBuf, String> {
    validate_vm_name(src)?;
    validate_vm_name(dst)?;
    let src_dir = paths.vm_dir(src);
    let dst_dir = paths.vm_dir(dst);
    if !src_dir.is_dir() {
        return Err(format!("'{src}' does not exist"));
    }
    if dst_dir.symlink_metadata().is_ok() {
        return Err(format!("'{dst}' already exists"));
    }
    let source_lock = state::lock_stopped(&src_dir)?;
    let staging = paths
        .vms_dir
        .join(format!(".clone-{dst}-{}", std::process::id()));
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&staging)
        .map_err(|err| format!("cannot stage clone: {err}"))?;
    let result = (|| {
        let plan_file = src_dir.join("plan.json");
        if plan_file.is_symlink() {
            return Err("cannot clone a linked plan".into());
        }
        let mut copy = Command::new("nice");
        copy.args(["-n", "5", "cp", "--reflink=auto", "--sparse=always", "-t"])
            .arg(&staging)
            .arg("--")
            .env_remove("WSM_OSK");
        let mut has_disk = false;
        for entry in fs::read_dir(&src_dir).map_err(|err| err.to_string())? {
            let entry = entry.map_err(|err| err.to_string())?;
            let path = entry.path();
            if !image_file(&path) {
                continue;
            }
            if !entry.file_type().map_err(|err| err.to_string())?.is_file() {
                return Err(format!("refusing non-regular image: {}", path.display()));
            }
            copy.arg(&path);
            if !path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("fd"))
            {
                has_disk = true;
            }
        }
        if !has_disk {
            return Err(format!("'{src}' has no local disk image to clone"));
        }
        let plan = if plan_file.try_exists().map_err(|err| err.to_string())? {
            let data = fs::read(&plan_file).map_err(|err| format!("cannot read plan: {err}"))?;
            let value =
                serde_json::from_slice(&data).map_err(|err| format!("invalid plan: {err}"))?;
            Some(rewrite_plan_for_clone(value, src, dst, &src_dir, &dst_dir)?)
        } else {
            None
        };
        let output = copy
            .output()
            .map_err(|err| format!("cannot run nice cp: {err}"))?;
        if !output.status.success() {
            return Err(format!(
                "cannot copy images: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let publish = fs::File::open(&paths.vms_dir).map_err(|err| err.to_string())?;
        publish.lock().map_err(|err| err.to_string())?;
        if let Some(mut plan) = plan {
            assign_clone_ports(&mut plan, clone_ports(paths)?)?;
            let data = serde_json::to_vec_pretty(&plan).map_err(|err| err.to_string())?;
            fs::write(staging.join("plan.json"), data)
                .map_err(|err| format!("cannot write cloned plan: {err}"))?;
        }
        publish_clone(&staging, &dst_dir)?;
        Ok(dst_dir)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    source_lock.unlock().map_err(|err| err.to_string())?;
    result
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
            "guest_ssh_port": 3022,
            "vnc": "127.0.0.1:3",
            "qmp": "/data/vms/macos/qmp.sock",
            "argv": [
                "/usr/bin/qemu-system-x86_64",
                "-name", "hayate-macos",
                "-vnc", "127.0.0.1:3",
                "-netdev", "user,id=net0,hostfwd=tcp:127.0.0.1:2222-:3022",
                "-serial", "file:/data/vms/macos/serial.log"
            ]
        });
        let mut out =
            rewrite_plan_for_clone(plan, "macos", "macos-copy", old_dir, new_dir).unwrap();
        assign_clone_ports(&mut out, (2223, 0)).unwrap();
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
        assert_eq!(argv[6], "user,id=net0,hostfwd=tcp:127.0.0.1:2223-:3022");
        assert_eq!(out["guest_ssh_port"], 3022);
        assert_eq!(argv[8], "file:/data/vms/macos-copy/serial.log");
        assert!(rewrite_plan_for_clone(json!([]), "a", "b", old_dir, new_dir).is_err());
    }

    #[test]
    fn next_port_skips_existing() {
        let root = temp_root("port");
        let paths = Paths::rooted(&root);
        fs::create_dir_all(paths.vm_dir("a")).unwrap();
        fs::write(paths.vm_dir("a").join("plan.json"), r#"{"ssh_port":2230}"#).unwrap();
        fs::create_dir_all(paths.vm_dir("b")).unwrap();
        fs::write(paths.vm_dir("b").join("plan.json"), r#"{"ssh_port":2225}"#).unwrap();
        assert!(clone_ports(&paths).unwrap().0 > 2230);
        fs::create_dir_all(paths.vm_dir("c")).unwrap();
        fs::write(paths.vm_dir("c").join("plan.json"), r#"{"ssh_port":65535}"#).unwrap();
        assert!(![65535, 2230, 2225].contains(&clone_ports(&paths).unwrap().0));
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
                "-drive", format!("file={}/disk.qcow2", paths.vm_dir("src").display()),
                "-device", "virtio-net-pci,netdev=net0,id=net0,mac=52:54:00:01:02:03",
                "-drive", format!("if=pflash,file={}/OVMF_VARS.fd", paths.vm_dir("src").display())
            ]
        });
        fs::write(paths.vm_dir("src").join("plan.json"), plan.to_string()).unwrap();
        fs::write(paths.vm_dir("src").join("disk.qcow2"), b"fake qcow2").unwrap();
        fs::write(paths.vm_dir("src").join("OVMF_VARS.fd"), b"vars").unwrap();
        fs::write(paths.vm_dir("src").join("serial.log"), b"not copied").unwrap();
        let new_dir = clone_vm(&paths, "src", "dst").unwrap();
        assert!(new_dir.join("plan.json").is_file());
        assert_eq!(fs::read(new_dir.join("disk.qcow2")).unwrap(), b"fake qcow2");
        assert!(!new_dir.join("serial.log").exists());
        let cloned: Value =
            serde_json::from_str(&fs::read_to_string(new_dir.join("plan.json")).unwrap()).unwrap();
        assert_eq!(cloned["name"].as_str(), Some("dst"));
        let port = cloned["ssh_port"].as_u64().unwrap();
        assert_ne!(port, 2222);
        assert_eq!(
            cloned["qmp"].as_str(),
            Some(new_dir.join("qmp.sock").to_string_lossy().as_ref())
        );
        let argv = cloned["argv"].as_array().unwrap();
        assert_eq!(argv[1].as_str(), Some("hayate-dst"));
        assert_eq!(argv[3], cloned["vnc"]);
        assert_ne!(argv[3], plan["vnc"]);
        assert_eq!(argv[5], format!("user,hostfwd=tcp:127.0.0.1:{port}-:22"));
        assert_eq!(argv[7], format!("file={}/disk.qcow2", new_dir.display()));
        assert_eq!(fs::read(new_dir.join("OVMF_VARS.fd")).unwrap(), b"vars");
        assert!(argv[9].as_str().unwrap().ends_with(&clone_mac("dst")));
        let another = clone_vm(&paths, "src", "second").unwrap();
        let second: Value =
            serde_json::from_slice(&fs::read(another.join("plan.json")).unwrap()).unwrap();
        assert_ne!(second["vnc"], cloned["vnc"]);
        assert_ne!(second["ssh_port"], cloned["ssh_port"]);
        assert_ne!(second["argv"][9], argv[9]);
        assert!(clone_vm(&paths, "src", "dst").is_err());
        assert!(clone_vm(&paths, "missing", "x").is_err());
        assert!(clone_vm(&paths, "src", "Bad Name").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_clone_does_not_expose_partial_destinations() {
        let root = temp_root("clone-error");
        let paths = Paths::rooted(&root);
        let source = paths.vm_dir("source");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("disk.qcow2"), b"test").unwrap();
        for plan in [
            "{",
            r#"{"argv":["-drive","id=MacHDD,file=/other/disk.qcow2"]}"#,
        ] {
            fs::write(source.join("plan.json"), plan).unwrap();
            assert!(clone_vm(&paths, "source", "dst").is_err());
            assert_eq!(fs::read_dir(&paths.vms_dir).unwrap().count(), 1);
        }
        let incomplete = json!({"argv":["-drive",format!("file={}/missing.fd", source.display())]});
        fs::write(source.join("plan.json"), incomplete.to_string()).unwrap();
        assert!(clone_vm(&paths, "source", "dst")
            .unwrap_err()
            .contains("missing"));
        let ambiguous = json!({"argv":["-drive",format!("file={}/disk.qcow2,file=/other/disk.qcow2", source.display())]});
        fs::write(source.join("plan.json"), ambiguous.to_string()).unwrap();
        assert!(clone_vm(&paths, "source", "dst").is_err());
        let long = "a".repeat(64);
        let nested = Paths::rooted(root.join(&long));
        let local = nested.vm_dir("src");
        fs::create_dir_all(&local).unwrap();
        fs::write(local.join("disk.qcow2"), b"test").unwrap();
        fs::write(
            local.join("plan.json"),
            r#"{"argv":["-name","hayate-src"]}"#,
        )
        .unwrap();
        assert!(clone_vm(&nested, "src", &long).unwrap_err().contains("QMP"));
        assert!(!nested.vm_dir(&long).exists());
        std::os::unix::fs::symlink(source.join("disk.qcow2"), source.join("alias.img")).unwrap();
        assert!(clone_vm(&paths, "source", "dst")
            .unwrap_err()
            .contains("non-regular"));
        assert!(!paths.vm_dir("dst").exists());
        let _ = fs::remove_dir_all(root);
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
            parse_vnc_endpoint("127.0.0.1:0"),
            Some(("127.0.0.1".into(), 5900))
        );
        assert_eq!(parse_vnc_endpoint(":2"), Some(("127.0.0.1".into(), 5902)));
        assert_eq!(parse_vnc_endpoint("bad"), None);
        assert_eq!(parse_vnc_endpoint("127.0.0.1:notaport"), None);
    }

    #[test]
    fn open_view_rejects_stopped_vm_with_clear_error() {
        let root = temp_root("view-stopped");
        let paths = Paths::rooted(&root);
        let dir = paths.vm_dir("alpha");
        fs::create_dir_all(&dir).unwrap();
        let err = open_view(&paths, "alpha", false).unwrap_err();
        assert!(open_view(&paths, "bad name", true).is_err());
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
