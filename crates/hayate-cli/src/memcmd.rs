//! `wsm-linux memory`, `wsm-linux qmp`, and `hayate snapshot`: live memory/KSM/zram
//! introspection, direct QMP VM control, and safe qcow2 snapshot management.

use anyhow::{anyhow, bail, Context, Result};
use hayate_proto::engine;
use hayate_proto::paths;
use hayate_proto::state::{self, parse_vnc_endpoint};
use hayate_proto::validate_vm_name;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use super::vm::run_qemu_img;
use super::{util, Ctx, QmpCmd, SnapshotCmd};

fn ensure_name(name: &str) -> Result<()> {
    validate_vm_name(name).map_err(|e| anyhow!(e))
}

fn format_kib(kib: u64) -> String {
    util::human_bytes(kib.saturating_mul(1024))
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
            if !st.qemu_alive(&paths::vm_dir(name)) {
                bail!("VM '{name}' is not running");
            }
            Some(st.qemu_pid as u32)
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
    if !state::read_state(&vm_dir)
        .map_err(anyhow::Error::msg)?
        .is_some_and(|vm| vm.qemu_alive(&vm_dir))
    {
        bail!("VM '{name}' is not running");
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
        QmpCmd::Pause => engine::qmp(&sock, "pause", Some(timeout_ms))?,
        QmpCmd::Resume => engine::qmp(&sock, "resume", Some(timeout_ms))?,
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
        QmpCmd::Raw { request } => {
            engine::qmp_with_args(&sock, "execute", &["--json", request], Some(timeout_ms))?
        }
    };
    if ctx.json {
        util::print_json(&val)?;
    } else if matches!(cmd, QmpCmd::Powerdown) {
        println!("Shutdown requested for '{name}'. Check `wsm-linux status {name}`; the guest may require confirmation.");
    } else if matches!(cmd, QmpCmd::Pause | QmpCmd::Resume) {
        println!(
            "'{name}' is {}",
            val["status"]["status"].as_str().unwrap_or("unknown")
        );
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

pub fn cmd_snapshot(ctx: &Ctx, name: &str, cmd: &SnapshotCmd) -> Result<i32> {
    match cmd {
        SnapshotCmd::List => {
            ensure_name(name)?;
            let disk = super::vm::existing_disk(&paths::vm_dir(name))?;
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
            let (disk, _lock) = super::vm::stopped_disk(name)?;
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
            let (disk, _lock) = super::vm::stopped_disk(name)?;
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
            let (disk, _lock) = super::vm::stopped_disk(name)?;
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

fn placement_name(name: &str) -> Result<&str> {
    if name.is_empty()
        || !name
            .chars()
            .all(|ch| ch.is_alphanumeric() || "._-:+".contains(ch))
    {
        bail!("invalid Hyprland monitor or workspace name");
    }
    Ok(name)
}

fn local_viewer(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

pub(crate) fn find_vnc_viewer() -> Option<(&'static str, PathBuf)> {
    ["vncviewer", "wlvncc", "gvncviewer", "remmina", "krdc"]
        .into_iter()
        .find_map(|name| hayate_setup::find_tool(name).map(|path| (name, path)))
}

/// `wsm-linux view <name>` — open the VM's VNC display in an installed viewer.
/// When `--monitor` is given on Hyprland, places the window directly on that monitor
/// without stealing focus from the currently active monitor/game.
pub fn cmd_view(
    ctx: &Ctx,
    name: &str,
    start: bool,
    viewer: Option<&super::ViewerCli>,
) -> Result<i32> {
    ensure_name(name)?;
    let vm_dir = paths::vm_dir(name);
    let running = state::read_state(&vm_dir)
        .map_err(anyhow::Error::msg)?
        .filter(|vm| vm.qemu_alive(&vm_dir));
    let (vnc, argv) = match running {
        Some(vm) => (vm.vnc, vm.argv),
        None if start => {
            let plan = super::plan_audit::load_plan(&vm_dir.join("plan.json"))
                .with_context(|| format!("prepare a saved plan with `wsm-linux up {name}`"))?;
            let vnc = plan["vnc"].as_str().unwrap_or_default();
            (vnc.to_owned(), hayate_proto::plan_report::argv_strings(&plan))
        }
        None => bail!("VM '{name}' is not running — use `wsm-linux view {name} --start` with a saved plan or `wsm-linux up {name}`"),
    };
    if !argv.iter().any(|arg| arg == "-vnc") {
        if viewer.is_some() {
            bail!("VM '{name}' has no VNC display in its launch arguments");
        }
        if start {
            super::vm::ensure_started(name)?;
        }
        return Ok(0);
    }
    if !argv
        .windows(2)
        .any(|args| args[0] == "-vnc" && args[1] == vnc)
    {
        bail!("VM '{name}' has inconsistent VNC settings in its launch arguments");
    }
    let Some((host, port)) = parse_vnc_endpoint(&vnc) else {
        bail!("VM '{name}' has no VNC display configured (vnc='{vnc}')");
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
            "no VNC viewer found for '{name}' ({endpoint}) — install TigerVNC (vncviewer) and try again"
        );
    };

    let size = viewer.map_or(super::DEFAULT_VIEW_SIZE, |opts| opts.size.as_str());
    let fullscreen = viewer.is_some_and(|opts| opts.fullscreen);
    let monitor = viewer.and_then(|opts| opts.monitor.as_deref());
    let workspace = viewer.and_then(|opts| opts.workspace.as_deref());
    let valid_size = size.split_once('x').is_some_and(|(width, height)| {
        [width, height]
            .iter()
            .all(|value| value.parse::<u16>().is_ok_and(|n| n > 0))
    });
    if !valid_size {
        bail!("invalid viewer size: expected WIDTHxHEIGHT, e.g. 1280x720");
    }
    let placement = if let Some(mon) = monitor {
        placement_name(mon)?;
        workspace.map(placement_name).transpose()?;
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none() {
            bail!("--monitor requires Hyprland; omit --monitor to open the viewer here");
        }
        let hyprctl = hayate_setup::find_tool("hyprctl")
            .context("--monitor requires hyprctl; omit --monitor to open the viewer here")?;
        Some((mon, hyprctl))
    } else {
        None
    };
    if start {
        super::vm::ensure_started(name)?;
        if !state::read_state(&vm_dir)
            .map_err(anyhow::Error::msg)?
            .is_some_and(|vm| vm.vnc == vnc && vm.qemu_alive(&vm_dir))
        {
            bail!("VM '{name}' stopped or its display changed while starting");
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
            if local_viewer(&host) {
                cmd.arg("-PreferredEncoding=Raw")
                    .arg("-PointerEventInterval=4");
            }
            cmd.arg("-Shared")
                .arg(format!("-geometry={size}"))
                .arg(format!("-DesktopSize={size}"))
                .arg("-RemoteResize=1");
            if fullscreen {
                cmd.arg("-FullScreen=1");
            }
            cmd.arg(format!("{host}::{port}"));
        }
        _ => {
            cmd.arg(&endpoint);
        }
    }
    if let Some((mon, hyprctl_bin)) = placement {
        let mut rules = vec![format!("monitor {mon}"), "noinitialfocus".to_string()];
        if let Some(ws) = workspace {
            rules.push(format!("workspace {ws} silent"));
        }
        let viewer_cmd = std::iter::once(cmd.get_program())
            .chain(cmd.get_args())
            .map(|arg| {
                arg.to_str()
                    .map(util::shell_quote)
                    .context("Hyprland requires UTF-8 viewer arguments")
            })
            .collect::<Result<Vec<_>>>()?
            .join(" ");
        let exec_arg = format!("[{}] {}", rules.join("; "), viewer_cmd);
        let lua_arg = format!(
            "hl.dispatch(hl.dsp.exec_cmd({}))",
            serde_json::to_string(&exec_arg)?
        );
        let mut hyprctl = Command::new(&hyprctl_bin);
        hyprctl.env_remove("WSM_OSK");
        let output = hyprctl
            .args(["eval", &lua_arg])
            .output()
            .context("cannot run hyprctl")?;
        if !output.status.success() {
            let fallback = Command::new(hyprctl_bin)
                .env_remove("WSM_OSK")
                .args(["dispatch", "exec", &exec_arg])
                .output()
                .context("cannot run hyprctl dispatch")?;
            if !fallback.status.success() {
                bail!(
                    "failed to place {viewer_name} on monitor '{mon}' via hyprctl: {} {}",
                    String::from_utf8_lossy(&fallback.stdout).trim(),
                    String::from_utf8_lossy(&fallback.stderr).trim()
                );
            }
        }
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
            println!(
                "opened '{name}' ({endpoint}) in {viewer_name} on monitor {mon} (no focus steal)"
            );
        }
        return Ok(0);
    }
    let child = cmd
        .env_remove("WSM_OSK")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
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
        for host in ["127.0.0.1", "127.1.2.3", "localhost", "[::1]"] {
            assert!(local_viewer(host));
        }
        for host in ["127.0.0.1.example", "192.168.0.4", "[2001:db8::1]"] {
            assert!(!local_viewer(host));
        }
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
        assert_eq!(parse_vnc_endpoint("-bad:0"), None);
        assert_eq!(parse_vnc_endpoint("localhost:65535"), None);
        assert_eq!(
            parse_vnc_endpoint("[::1]:3,share=force-shared"),
            Some(("[::1]".into(), 5903))
        );
        assert!(placement_name("DP-1").is_ok());
        assert!(placement_name("name:guest").is_ok());
        assert!(placement_name("1] other").is_err());
    }

    #[test]
    fn snapshot_tag_validation() {
        assert!(validate_tag("clean-boot_v1.0").is_ok());
        assert!(validate_tag("").is_err());
        assert!(validate_tag("bad/tag").is_err());
    }
}
