//! `wsm-linux memory`, `wsm-linux qmp`, and `hayate snapshot`: live memory/KSM/zram
//! introspection, direct QMP VM control, and safe qcow2 snapshot management.

use anyhow::{anyhow, bail, Context, Result};
use hayate_proto::engine;
use hayate_proto::paths;
use hayate_proto::state;
use hayate_proto::validate_vm_name;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;

use super::{util, Ctx, QmpCmd, SnapshotCmd};

fn ensure_name(name: &str) -> Result<()> {
    validate_vm_name(name).map_err(|e| anyhow!(e))
}

fn format_kib(kib: u64) -> String {
    util::human_bytes(kib.saturating_mul(1024))
}

fn run_qemu_img(args: &[&str]) -> Result<std::process::Output> {
    let bin = hayate_setup::find_qemu_img().ok_or_else(|| {
        anyhow!(
            "qemu-img not found — install qemu-img (Arch: `sudo pacman -S qemu-img` or qemu-full)"
        )
    })?;
    let out = Command::new(&bin)
        .args(args)
        .output()
        .with_context(|| format!("cannot run {}", bin.display()))?;
    if !out.status.success() {
        bail!(
            "qemu-img {} failed: {}",
            args.first().copied().unwrap_or(""),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out)
}

/// `wsm-linux memory [--pid N]` — inspect KSM, zram, zswap, THP, hugepages and optional process RSS.
pub fn cmd_memory(ctx: &Ctx, pid: Option<u32>, vm: Option<&str>) -> Result<i32> {
    let resolved_pid = match (pid, vm) {
        (Some(p), _) => Some(p),
        (None, Some(name)) => {
            ensure_name(name)?;
            let st = state::read_state(&paths::vm_dir(name))
                .map_err(|e| anyhow!(e))?
                .ok_or_else(|| anyhow!("no state for VM '{name}'"))?;
            let p = if st.qemu_pid > 0 { st.qemu_pid } else { st.pid };
            if p <= 0 {
                bail!("VM '{name}' has no recorded PID");
            }
            Some(p as u32)
        }
        (None, None) => None,
    };

    let report = engine::memopt(resolved_pid).context("cannot run hayate-engine memopt")?;
    if ctx.json {
        util::print_json(&report)?;
        return Ok(0);
    }

    let m = &report["memory"];
    let k = &report["ksm"];
    let zs = &report["zswap"];
    let thp = &report["thp"];
    println!("wsm-linux memory — host memory & compression status");
    println!(
        "  RAM           {} available / {} total ({} cached)",
        format_kib(m["available_kib"].as_u64().unwrap_or(0)),
        format_kib(m["total_kib"].as_u64().unwrap_or(0)),
        format_kib(m["cached_kib"].as_u64().unwrap_or(0))
    );
    println!(
        "  Swap          {} free / {} total",
        format_kib(m["swap_free_kib"].as_u64().unwrap_or(0)),
        format_kib(m["swap_total_kib"].as_u64().unwrap_or(0))
    );
    println!(
        "  Hugepages     2M: {}/{} free | 1G: {}/{} free",
        m["hugepages_2m_free"].as_u64().unwrap_or(0),
        m["hugepages_2m_total"].as_u64().unwrap_or(0),
        m["hugepages_1g_free"].as_u64().unwrap_or(0),
        m["hugepages_1g_total"].as_u64().unwrap_or(0)
    );
    println!(
        "  THP           enabled={} defrag={}",
        thp["enabled"].as_str().unwrap_or("?"),
        thp["defrag"].as_str().unwrap_or("?")
    );
    if k["supported"].as_bool().unwrap_or(false) {
        let saved = k["saved_bytes"].as_u64().unwrap_or(0);
        println!(
            "  KSM           running={} shared={} sharing={} saved={} scans={}",
            k["running"].as_bool().unwrap_or(false),
            k["pages_shared"].as_u64().unwrap_or(0),
            k["pages_sharing"].as_u64().unwrap_or(0),
            util::human_bytes(saved),
            k["full_scans"].as_u64().unwrap_or(0)
        );
    } else {
        println!("  KSM           not supported by kernel");
    }
    if zs["supported"].as_bool().unwrap_or(false) {
        println!(
            "  zswap         enabled={} compressor={} max_pool={}%",
            zs["enabled"].as_bool().unwrap_or(false),
            zs["compressor"].as_str().unwrap_or("?"),
            zs["max_pool_percent"].as_u64().unwrap_or(0)
        );
    }
    if let Some(arr) = report["zram"].as_array() {
        if arr.is_empty() {
            println!("  zram          none");
        } else {
            for d in arr {
                println!(
                    "  {:<13} alg={} orig={} compr={} mem={} ratio={:.2}x",
                    d["name"].as_str().unwrap_or("zram"),
                    d["comp_algorithm"].as_str().unwrap_or("?"),
                    util::human_bytes(d["orig_data_bytes"].as_u64().unwrap_or(0)),
                    util::human_bytes(d["compr_data_bytes"].as_u64().unwrap_or(0)),
                    util::human_bytes(d["mem_used_bytes"].as_u64().unwrap_or(0)),
                    d["ratio"].as_f64().unwrap_or(0.0)
                );
            }
        }
    }
    if let Some(proc_v) = report.get("process") {
        if proc_v["found"].as_bool().unwrap_or(false) {
            println!();
            println!(
                "  process       {} (pid {})",
                proc_v["comm"].as_str().unwrap_or("?"),
                proc_v["pid"].as_u64().unwrap_or(0)
            );
            println!(
                "    VmRSS       {} (anon={}, file={}, shmem={})",
                format_kib(proc_v["vm_rss_kib"].as_u64().unwrap_or(0)),
                format_kib(proc_v["rss_anon_kib"].as_u64().unwrap_or(0)),
                format_kib(proc_v["rss_file_kib"].as_u64().unwrap_or(0)),
                format_kib(proc_v["rss_shmem_kib"].as_u64().unwrap_or(0))
            );
            println!(
                "    VmSize/Peak {} / {} | Swap={} | PTE={}",
                format_kib(proc_v["vm_size_kib"].as_u64().unwrap_or(0)),
                format_kib(proc_v["vm_peak_kib"].as_u64().unwrap_or(0)),
                format_kib(proc_v["vm_swap_kib"].as_u64().unwrap_or(0)),
                format_kib(proc_v["vm_pte_kib"].as_u64().unwrap_or(0))
            );
            println!(
                "    Threads     {} | ctxt switches: vol={} nonvol={}",
                proc_v["threads"].as_u64().unwrap_or(0),
                proc_v["voluntary_ctxt_switches"].as_u64().unwrap_or(0),
                proc_v["nonvoluntary_ctxt_switches"].as_u64().unwrap_or(0)
            );
        } else {
            println!(
                "\n  process       pid {} not found",
                proc_v["pid"].as_u64().unwrap_or(0)
            );
        }
    }
    if let Some(recs) = report["recommendations"].as_array() {
        if !recs.is_empty() {
            println!("\nrecommendations:");
            for r in recs {
                if let Some(s) = r.as_str() {
                    println!("  - {s}");
                }
            }
        }
    }
    Ok(0)
}

fn qmp_socket_for_vm(name: &str) -> Result<PathBuf> {
    ensure_name(name)?;
    let vm_dir = paths::vm_dir(name);
    if let Ok(Some(st)) = state::read_state(&vm_dir) {
        if !st.qmp.is_empty() {
            return Ok(PathBuf::from(st.qmp));
        }
    }
    Ok(vm_dir.join("qmp.sock"))
}

/// `wsm-linux qmp <name> <action>` — send typed QMP commands to a running VM.
pub fn cmd_qmp(ctx: &Ctx, name: &str, timeout_ms: u64, cmd: &QmpCmd) -> Result<i32> {
    let sock = qmp_socket_for_vm(name)?;
    if !sock.exists() {
        bail!(
            "QMP socket not found for '{name}': {} (is the VM running?)",
            sock.display()
        );
    }
    let val: Value = match cmd {
        QmpCmd::Status => engine::qmp(&sock, "status", Some(timeout_ms))?,
        QmpCmd::Powerdown => engine::qmp(&sock, "powerdown", Some(timeout_ms))?,
        QmpCmd::Reset => engine::qmp(&sock, "reset", Some(timeout_ms))?,
        QmpCmd::Balloon { mib: None } => engine::qmp(&sock, "balloon", Some(timeout_ms))?,
        QmpCmd::Balloon { mib: Some(m) } => engine::qmp_with_args(
            &sock,
            "set-balloon",
            &["--mib", &m.to_string()],
            Some(timeout_ms),
        )?,
        QmpCmd::Block => engine::qmp(&sock, "block", Some(timeout_ms))?,
        QmpCmd::Cpus => engine::qmp(&sock, "cpus", Some(timeout_ms))?,
        QmpCmd::Screendump { out } => engine::qmp_with_args(
            &sock,
            "screendump",
            &["--out", out.to_str().unwrap_or("")],
            Some(timeout_ms),
        )?,
        QmpCmd::Key { keys } => {
            engine::qmp_with_args(&sock, "send-key", &["--keys", keys], Some(timeout_ms))?
        }
        QmpCmd::Hmp { command } => {
            engine::qmp_with_args(&sock, "hmp", &["--command", command], Some(timeout_ms))?
        }
        QmpCmd::Raw { json } => {
            engine::qmp_with_args(&sock, "execute", &["--json", json], Some(timeout_ms))?
        }
    };
    if ctx.json {
        util::print_json(&val)?;
    } else {
        println!("{}", serde_json::to_string_pretty(&val)?);
    }
    Ok(0)
}

fn validate_tag(tag: &str) -> Result<()> {
    if tag.is_empty()
        || tag.len() > 64
        || !tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
    {
        bail!("invalid snapshot tag '{tag}' (use 1..=64 of [a-zA-Z0-9._-])");
    }
    Ok(())
}

fn ensure_vm_stopped(name: &str) -> Result<PathBuf> {
    ensure_name(name)?;
    let vm_dir = paths::vm_dir(name);
    let disk = vm_dir.join("disk.qcow2");
    if !disk.is_file() {
        bail!("disk not found: {}", disk.display());
    }
    if let Some(st) = state::read_state(&vm_dir).map_err(|e| anyhow!(e))? {
        if state::pid_alive(st.engine_pid)
            || state::pid_alive(st.qemu_pid)
            || state::pid_alive(st.pid)
        {
            bail!(
                "'{name}' is running — stop it with `wsm-linux stop {name}` before modifying snapshots"
            );
        }
    }
    Ok(disk)
}

/// `hayate snapshot <name> <list|create|restore|delete>`.
pub fn cmd_snapshot(ctx: &Ctx, name: &str, cmd: &SnapshotCmd) -> Result<i32> {
    match cmd {
        SnapshotCmd::List => {
            ensure_name(name)?;
            let disk = paths::vm_dir(name).join("disk.qcow2");
            if !disk.is_file() {
                bail!("disk not found: {}", disk.display());
            }
            let out = run_qemu_img(&["snapshot", "-l", disk.to_str().unwrap_or("")])?;
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            if ctx.json {
                util::print_json(&json!({ "name": name, "path": disk, "raw": text }))?;
            } else if text.trim().is_empty() {
                println!("no snapshots for '{name}'");
            } else {
                print!("{text}");
            }
            Ok(0)
        }
        SnapshotCmd::Create { tag } => {
            validate_tag(tag)?;
            let disk = ensure_vm_stopped(name)?;
            run_qemu_img(&["snapshot", "-c", tag, disk.to_str().unwrap_or("")])?;
            if ctx.json {
                util::print_json(&json!({ "name": name, "tag": tag, "created": true }))?;
            } else {
                println!("created snapshot '{tag}' for '{name}'");
            }
            Ok(0)
        }
        SnapshotCmd::Restore { tag } => {
            validate_tag(tag)?;
            let disk = ensure_vm_stopped(name)?;
            run_qemu_img(&["snapshot", "-a", tag, disk.to_str().unwrap_or("")])?;
            if ctx.json {
                util::print_json(&json!({ "name": name, "tag": tag, "restored": true }))?;
            } else {
                println!("restored snapshot '{tag}' for '{name}'");
            }
            Ok(0)
        }
        SnapshotCmd::Delete { tag } => {
            validate_tag(tag)?;
            let disk = ensure_vm_stopped(name)?;
            run_qemu_img(&["snapshot", "-d", tag, disk.to_str().unwrap_or("")])?;
            if ctx.json {
                util::print_json(&json!({ "name": name, "tag": tag, "deleted": true }))?;
            } else {
                println!("deleted snapshot '{tag}' for '{name}'");
            }
            Ok(0)
        }
    }
}

/// Convert QEMU's `-vnc HOST:DISPLAY` (e.g. `127.0.0.1:0`) into `HOST:PORT` (e.g. `127.0.0.1:5900`).
pub fn parse_vnc_endpoint(vnc: &str) -> Option<(String, u16)> {
    let trimmed = vnc.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (host, disp_str) = trimmed.rsplit_once(':')?;
    let disp: u16 = disp_str.parse().ok()?;
    let port = 5900u16.checked_add(disp)?;
    let host = if host.is_empty() {
        "127.0.0.1".to_string()
    } else {
        host.to_string()
    };
    Some((host, port))
}

fn find_vnc_viewer() -> Option<(&'static str, PathBuf)> {
    let path_var = std::env::var_os("PATH")?;
    for name in ["vncviewer", "wlvncc", "gvncviewer", "remmina", "krdc"] {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Some((name, candidate));
            }
        }
    }
    None
}

/// `wsm-linux view <name>` — open the VM's VNC display in an installed viewer.
/// When `--monitor` is given on Hyprland, places the window directly on that monitor
/// without stealing focus from the currently active monitor/game.
pub fn cmd_view(
    ctx: &Ctx,
    name: &str,
    monitor: Option<&str>,
    workspace: Option<&str>,
    size: &str,
    fullscreen: bool,
) -> Result<i32> {
    ensure_name(name)?;
    let vm_dir = paths::vm_dir(name);
    let st = state::read_state(&vm_dir)
        .map_err(|e| anyhow!(e))?
        .ok_or_else(|| anyhow!("no state for VM '{name}' — start it with `wsm-linux up {name}`"))?;
    if !state::pid_alive(st.qemu_pid) && !state::pid_alive(st.pid) {
        bail!("VM '{name}' is not running — start it with `wsm-linux up {name}`");
    }
    let Some((host, port)) = parse_vnc_endpoint(&st.vnc) else {
        bail!(
            "VM '{name}' has no VNC display configured (vnc='{}')",
            st.vnc
        );
    };
    let endpoint = format!("{host}:{port}");
    let Some((viewer_name, viewer_bin)) = find_vnc_viewer() else {
        if ctx.json {
            util::print_json(&json!({
                "name": name,
                "vnc": endpoint,
                "viewer": Value::Null,
                "install_hint": "sudo pacman -S tigervnc",
            }))?;
            return Ok(1);
        }
        bail!(
            "no VNC viewer found in PATH (VM '{name}' is listening on {endpoint})\n  install one with: sudo pacman -S tigervnc\n  then run: wsm-linux view {name}"
        );
    };

    // Prefer Hyprland non-intrusive placement when --monitor is requested.
    if let Some(mon) = monitor {
        let has_hyprctl = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
            && Command::new("which")
                .arg("hyprctl")
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
        if has_hyprctl {
            let mut rules = vec![format!("monitor {mon}"), "noinitialfocus".to_string()];
            if let Some(ws) = workspace {
                rules.push(format!("workspace {ws} silent"));
            }
            let viewer_cmd = match viewer_name {
                "remmina" => format!("{} -c vnc://{endpoint}", viewer_bin.display()),
                "krdc" => format!("{} vnc://{endpoint}", viewer_bin.display()),
                "vncviewer" => format!(
                    "{} -Shared -PreferredEncoding=Raw -PointerEventInterval=4 -geometry={size} -DesktopSize={size} -RemoteResize=1{} {endpoint}",
                    viewer_bin.display(),
                    if fullscreen { " -FullScreen=1" } else { "" }
                ),
                _ => format!("{} {endpoint}", viewer_bin.display()),
            };
            let exec_arg = format!("[{}] {}", rules.join("; "), viewer_cmd);
            let lua_arg = format!(
                "hl.dispatch(hl.dsp.exec_cmd({}))",
                serde_json::to_string(&exec_arg).unwrap_or_else(|_| format!("\"{exec_arg}\""))
            );
            let out_lua = Command::new("hyprctl").arg("eval").arg(&lua_arg).output();
            let lua_ok = out_lua
                .as_ref()
                .map(|o| o.status.success())
                .unwrap_or(false);
            let ok = if lua_ok {
                true
            } else {
                Command::new("hyprctl")
                    .arg("dispatch")
                    .arg("exec")
                    .arg(&exec_arg)
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false)
            };
            if ok {
                if ctx.json {
                    util::print_json(&json!({
                        "name": name,
                        "vnc": endpoint,
                        "viewer": viewer_name,
                        "monitor": mon,
                        "workspace": workspace,
                        "no_focus_steal": true,
                    }))?;
                } else {
                    println!("opened '{name}' ({endpoint}) in {viewer_name} on monitor {mon} (no focus steal)");
                }
                return Ok(0);
            }
            let msg = out_lua
                .ok()
                .map(|o| {
                    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    if !e.is_empty() {
                        e
                    } else {
                        s
                    }
                })
                .unwrap_or_default();
            bail!("failed to place {viewer_name} on monitor '{mon}' via hyprctl ({msg}) — refusing to open on the active monitor");
        }
    }

    let mut cmd = Command::new(&viewer_bin);
    match viewer_name {
        "remmina" => {
            cmd.arg("-c").arg(format!("vnc://{endpoint}"));
        }
        "krdc" => {
            cmd.arg(format!("vnc://{endpoint}"));
        }
        "vncviewer" => {
            cmd.arg("-Shared")
                .arg("-PreferredEncoding=Raw")
                .arg("-PointerEventInterval=4")
                .arg(format!("-geometry={size}"))
                .arg(format!("-DesktopSize={size}"))
                .arg("-RemoteResize=1");
            if fullscreen {
                cmd.arg("-FullScreen=1");
            }
            cmd.arg(&endpoint);
        }
        _ => {
            cmd.arg(&endpoint);
        }
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("cannot launch {viewer_name} for {endpoint}"))?;
    if ctx.json {
        util::print_json(&json!({
            "name": name,
            "vnc": endpoint,
            "viewer": viewer_name,
            "pid": child.id(),
            "monitor": monitor,
        }))?;
    } else {
        println!(
            "opened '{name}' ({endpoint}) in {viewer_name} (pid {})",
            child.id()
        );
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vnc_endpoint_parsing() {
        assert_eq!(
            parse_vnc_endpoint("127.0.0.1:0"),
            Some(("127.0.0.1".into(), 5900))
        );
        assert_eq!(
            parse_vnc_endpoint("127.0.0.1:2"),
            Some(("127.0.0.1".into(), 5902))
        );
        assert_eq!(parse_vnc_endpoint(":1"), Some(("127.0.0.1".into(), 5901)));
        assert_eq!(parse_vnc_endpoint(""), None);
        assert_eq!(parse_vnc_endpoint("bad"), None);
    }

    #[test]
    fn snapshot_tag_validation() {
        assert!(validate_tag("clean-boot_v1.0").is_ok());
        assert!(validate_tag("").is_err());
        assert!(validate_tag("bad/tag").is_err());
    }
}
