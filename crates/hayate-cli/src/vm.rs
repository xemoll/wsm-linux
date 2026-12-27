//! VM lifecycle commands: plan, up, start, stop, status, list, logs and disks.

use anyhow::{anyhow, bail, Context, Result};
use hayate_proto::config::Config;
use hayate_proto::engine::{self, PlanOptions, RunOptions};
use hayate_proto::paths;
use hayate_proto::plan_report::{hints, PlanFeatures};
use hayate_proto::state::{self, VmMetrics, VmState};
use hayate_proto::{rpc, validate_vm_name};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{util, Ctx, DiskCmd, PlanCli};

fn vstr<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn vint(v: &Value, key: &str) -> i64 {
    v.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn vbool(v: &Value, key: &str) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn ensure_name(name: &str) -> Result<()> {
    validate_vm_name(name).map_err(|e| anyhow!(e))
}

/// Build engine `PlanOptions` from CLI flags, config.toml and on-disk assets.
pub fn resolve_plan(name: &str, cli: &PlanCli, cfg: &Config, for_run: bool) -> Result<PlanOptions> {
    ensure_name(name)?;
    let vm_dir = paths::vm_dir(name);
    let assets = paths::assets_dir();

    let disk = cli
        .disk
        .clone()
        .unwrap_or_else(|| vm_dir.join("disk.qcow2"));
    if !disk.is_file() {
        bail!(
            "disk image not found: {}\n  create one with `wsm-linux disk create {name} --size 64G` (or pass --disk PATH)",
            disk.display()
        );
    }

    let opencore = cli
        .opencore
        .clone()
        .unwrap_or_else(|| hayate_setup::opencore_asset_path(&assets));
    if !opencore.is_file() {
        bail!(
            "OpenCore image not found: {}\n  run `wsm-linux setup opencore` (or pass --opencore PATH)",
            opencore.display()
        );
    }

    let (ovmf_code, seed_vars) = match (&cli.ovmf_code, &cli.ovmf_vars) {
        (Some(c), Some(v)) => (c.clone(), v.clone()),
        (Some(_), None) | (None, Some(_)) => {
            bail!("--ovmf-code and --ovmf-vars must be given together")
        }
        (None, None) => match hayate_setup::find_ovmf(&assets) {
            Some(p) => (p.code, p.vars),
            None => bail!(
                "OVMF firmware not found\n  run `wsm-linux setup ovmf` (or install edk2-ovmf) or pass --ovmf-code/--ovmf-vars"
            ),
        },
    };
    if !ovmf_code.is_file() {
        bail!("OVMF code file not found: {}", ovmf_code.display());
    }
    if !seed_vars.is_file() {
        bail!("OVMF vars file not found: {}", seed_vars.display());
    }

    let install = cli.install || cli.base_system.is_some();
    let base_system = if install {
        let b = cli
            .base_system
            .clone()
            .unwrap_or_else(|| hayate_setup::recovery_dir(&assets).join("BaseSystem.img"));
        if !b.is_file() {
            bail!(
                "installation media not found: {}\n  run `wsm-linux setup recovery --product sonoma` (or pass --base-system FILE)",
                b.display()
            );
        }
        Some(b)
    } else {
        None
    };

    let ovmf_vars = if for_run {
        fs::create_dir_all(&vm_dir)
            .with_context(|| format!("cannot create {}", vm_dir.display()))?;
        hayate_setup::ensure_vars_copy(&seed_vars, &vm_dir)
            .with_context(|| format!("cannot prepare per-VM OVMF vars in {}", vm_dir.display()))?
    } else {
        seed_vars
    };

    let audio = if cli.audio_on {
        Some(1)
    } else if cli.audio_off {
        Some(0)
    } else {
        match cfg.audio {
            0 => Some(0),
            1 => Some(1),
            _ => None,
        }
    };
    let hugepages = if cli.hugepages {
        Some(1)
    } else if cli.no_hugepages {
        Some(0)
    } else {
        match cfg.hugepages {
            0 => Some(0),
            1 => Some(1),
            _ => None,
        }
    };

    let cpus = cli.cpus.unwrap_or(cfg.cpus);
    let memory_mib = cli.memory.unwrap_or(cfg.memory_mib);
    let qemu_bin = cli.qemu_bin.clone().or_else(|| {
        if cfg.qemu_bin.is_empty() {
            None
        } else {
            Some(cfg.qemu_bin.clone())
        }
    });
    let mut extra_args = cfg.extra_args.clone();
    extra_args.extend(cli.extra_arg.iter().cloned());

    Ok(PlanOptions {
        name: name.to_string(),
        profile: Some(cli.profile.clone().unwrap_or_else(|| cfg.profile.clone())),
        cpus: if cpus > 0 { Some(cpus) } else { None },
        memory_mib: if memory_mib > 0 {
            Some(memory_mib)
        } else {
            None
        },
        install,
        vm_dir,
        disk,
        opencore,
        ovmf_code,
        ovmf_vars,
        base_system,
        qemu_bin,
        gpu: Some(cli.gpu.clone().unwrap_or_else(|| cfg.gpu.clone())),
        resolution: Some(
            cli.resolution
                .clone()
                .unwrap_or_else(|| cfg.resolution.clone()),
        ),
        vnc: Some(cli.vnc.clone().unwrap_or_else(|| cfg.vnc.clone())),
        ssh_port: Some(cli.ssh_port.unwrap_or(cfg.ssh_port)),
        audio,
        audio_backend: Some(
            cli.audio_backend
                .clone()
                .unwrap_or_else(|| cfg.audio_backend.clone()),
        ),
        audio_device: Some(
            cli.audio_device
                .clone()
                .unwrap_or_else(|| cfg.audio_device.clone()),
        ),
        display: Some(cli.display.clone().unwrap_or_else(|| cfg.display.clone())),
        keymap: cli.keymap.clone().or_else(|| {
            if cfg.keymap.is_empty() {
                None
            } else {
                Some(cfg.keymap.clone())
            }
        }),
        mouse: Some(cli.mouse.clone().unwrap_or_else(|| cfg.mouse.clone())),
        hugepages,
        cache: Some(cli.cache.clone().unwrap_or_else(|| cfg.cache.clone())),
        aio: Some(cli.aio.clone().unwrap_or_else(|| cfg.aio.clone())),
        disk_bus: Some(cli.disk_bus.clone().unwrap_or_else(|| cfg.disk_bus.clone())),
        cpu_model: Some(
            cli.cpu_model
                .clone()
                .unwrap_or_else(|| cfg.cpu_model.clone()),
        ),
        osk: None,
        extra_args,
    })
}

pub(crate) fn write_atomic(path: &Path, data: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("cannot create {}", parent.display()))?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("out")
    ));
    fs::write(&tmp, data).with_context(|| format!("cannot write {}", tmp.display()))?;
    fs::rename(&tmp, path).with_context(|| format!("cannot replace {}", path.display()))?;
    Ok(())
}

fn print_plan_human(v: &Value) {
    let name = vstr(v, "name");
    let mb = v.get("memory_backend").cloned().unwrap_or(Value::Null);
    let aff = v.get("affinity").cloned().unwrap_or(Value::Null);
    println!("wsm-linux plan  {}", name);
    println!("  profile         {}", vstr(v, "profile"));
    println!("  qemu            {}", vstr(v, "qemu_bin"));
    println!("  vcpus           {}", vint(v, "vcpus"));
    println!("  memory          {} MiB", vint(v, "memory_mib"));
    println!(
        "  memory backend  {}{}",
        vstr(&mb, "kind"),
        if vbool(&mb, "hugepages") {
            " (2M hugepages)"
        } else {
            ""
        }
    );
    println!("  cpu model       {}", vstr(v, "cpu_arg"));
    println!(
        "  disk            cache={} aio={} bus={}",
        vstr(v, "cache"),
        vstr(v, "aio"),
        vstr(v, "disk_bus")
    );
    println!("  gpu             {}", vstr(v, "gpu"));
    println!(
        "  vnc             {}",
        if vstr(v, "vnc").is_empty() {
            "(disabled)"
        } else {
            vstr(v, "vnc")
        }
    );
    println!(
        "  ssh             {}:{} -> guest :22",
        vstr(v, "hostfwd_bind"),
        vint(v, "ssh_port")
    );
    println!("  qmp             {}", vstr(v, "qmp"));
    println!("  affinity        {}", {
        let m = vstr(&aff, "mode");
        if m.is_empty() {
            "-"
        } else {
            m
        }
    });
    if let Some(arr) = aff.get("vcpu").and_then(Value::as_array) {
        let list: Vec<String> = arr
            .iter()
            .map(|c| {
                c.as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_i64)
                            .map(|x| x.to_string())
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default()
            })
            .collect();
        println!("  vcpu affinity   {}", list.join(" | "));
    }
    let warnings = engine::plan_warnings(v);
    if !warnings.is_empty() {
        println!("  warnings:");
        for w in warnings {
            println!("    - {w}");
        }
    }
    let errors = engine::plan_errors(v);
    if !errors.is_empty() {
        println!("  errors:");
        for e in errors {
            println!("    - {e}");
        }
    }
    println!("  argv:");
    if let Some(argv) = v.get("argv").and_then(Value::as_array) {
        for a in argv.iter().filter_map(Value::as_str) {
            println!("    {a}");
        }
    }
}

pub fn cmd_plan(ctx: &Ctx, name: &str, cli: &PlanCli, cfg: &Config, explain: bool) -> Result<i32> {
    let opts = resolve_plan(name, cli, cfg, false)?;
    let plan = engine::plan(&opts)?;
    let features = if explain {
        Some(PlanFeatures::from_plan(&plan))
    } else {
        None
    };
    if ctx.json {
        if let Some(features) = features {
            let hints = hints(&features);
            util::print_json(&json!({
                "plan": plan,
                "features": features,
                "hints": hints,
            }))?;
        } else {
            util::print_json(&plan)?;
        }
    } else {
        print_plan_human(&plan);
        if let Some(features) = features {
            let findings = hints(&features);
            println!();
            println!("  analysis:");
            if findings.is_empty() {
                println!("    (none — plan looks well tuned)");
            } else {
                for hint in findings {
                    println!(
                        "    [{}] {}: {}",
                        hint.level.label(),
                        hint.code,
                        hint.message
                    );
                }
            }
        }
    }
    Ok(if engine::plan_errors(&plan).is_empty() {
        0
    } else {
        1
    })
}

fn spawn_runner(
    plan_file: &Path,
    state_file: &Path,
    events_file: &Path,
    runner_log: &Path,
) -> Result<std::process::Child> {
    let engine = paths::engine_bin().ok_or_else(|| {
        anyhow!("hayate-engine binary not found (set HAYATE_ENGINE or install it into PATH)")
    })?;
    let log = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(runner_log)
        .with_context(|| format!("cannot open {}", runner_log.display()))?;
    let log2 = log.try_clone()?;
    let mut cmd = Command::new(&engine);
    cmd.arg("run")
        .arg("--plan")
        .arg(plan_file)
        .arg("--state")
        .arg(state_file)
        .arg("--events")
        .arg(events_file)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log2));
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn()
        .with_context(|| format!("cannot spawn {}", engine.display()))
}

fn state_running(st: Option<&VmState>) -> bool {
    match st {
        Some(s) => {
            (s.engine_pid > 0 && state::pid_alive(s.engine_pid))
                || (s.qemu_pid > 0 && state::pid_alive(s.qemu_pid))
        }
        None => false,
    }
}

pub fn cmd_up(ctx: &Ctx, name: &str, cli: &PlanCli, cfg: &Config, detach: bool) -> Result<i32> {
    ensure_name(name)?;
    let previous = state::read_state(&paths::vm_dir(name)).map_err(|err| anyhow!(err))?;
    if previous.as_ref().is_some_and(|state| {
        matches!(state.status.as_str(), "running" | "starting" | "stopping")
            && state_running(Some(state))
    }) {
        bail!("VM '{name}' is already starting or running");
    }
    let opts = resolve_plan(name, cli, cfg, true)?;
    let plan = engine::plan(&opts)?;
    let errors = engine::plan_errors(&plan);
    if !errors.is_empty() {
        for e in &errors {
            eprintln!("error: {e}");
        }
        return Ok(1);
    }
    for w in engine::plan_warnings(&plan) {
        eprintln!("warning: {w}");
    }

    let vm_dir = paths::vm_dir(name);
    fs::create_dir_all(&vm_dir).with_context(|| format!("cannot create {}", vm_dir.display()))?;
    let plan_file = paths::plan_path(name);
    write_atomic(&plan_file, &serde_json::to_string_pretty(&plan)?)?;
    let state_file = paths::state_path(name);
    let events_file = paths::events_path(name);

    if detach {
        let runner_log = vm_dir.join("runner.log");
        let mut child = spawn_runner(&plan_file, &state_file, &events_file, &runner_log)?;
        let started = Instant::now();
        let mut st: Option<VmState> = None;
        let mut exited: Option<std::process::ExitStatus> = None;
        while started.elapsed() < Duration::from_secs(6) {
            st = state::read_state(&vm_dir).map_err(|e| anyhow!(e))?;
            if st
                .as_ref()
                .is_some_and(|s| state::launch_ready(s, child.id()))
            {
                break;
            }
            if let Ok(Some(status)) = child.try_wait() {
                exited = Some(status);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if let Some(s) = st.filter(|s| state::launch_ready(s, child.id())) {
            if ctx.json {
                util::print_json(&json!({
                    "name": name,
                    "profile": s.profile,
                    "status": "running",
                    "engine_pid": s.engine_pid,
                    "qemu_pid": s.qemu_pid,
                    "log": plan_file.parent().map(|p| p.join("qemu.log")),
                    "ssh_port": s.ssh_port,
                }))?;
            } else {
                println!(
                    "wsm-linux: started '{}' (engine pid {}, qemu pid {}, ssh 127.0.0.1:{})",
                    name, s.engine_pid, s.qemu_pid, s.ssh_port
                );
                println!(
                    "  logs: wsm-linux logs {name} --kind qemu   |   stop: wsm-linux stop {name}"
                );
            }
            return Ok(0);
        }
        if exited.is_none() {
            send_signal(i64::from(child.id()), libc::SIGTERM);
            let _ = child.wait();
        }
        let mut tail = util::tail_lines(&runner_log, 20).unwrap_or_default();
        tail.push(format!(
            "QEMU log: {}",
            paths::qemu_log_path(name).display()
        ));
        let detail = if let Some(status) = exited {
            format!("runner exited with {status}")
        } else {
            "runner did not report a running QEMU in time".to_string()
        };
        bail!(
            "failed to start '{name}': {detail}{}",
            if tail.is_empty() {
                String::new()
            } else {
                format!("\n--- runner.log ---\n{}", tail.join("\n"))
            }
        );
    }

    if !ctx.json {
        eprintln!(
            "hayate: booting '{}' (profile {}, {} MiB, ssh 127.0.0.1:{}) — Ctrl-C stops the VM",
            name,
            vstr(&plan, "profile"),
            vint(&plan, "memory_mib"),
            vint(&plan, "ssh_port"),
        );
    }
    let run = RunOptions {
        plan_file,
        state_file: Some(state_file),
        events_file: Some(events_file),
        affinity: None,
        qemu_log: None,
        output_log: None,
    };
    let status = engine::run_engine_foreground(&run)?;
    if ctx.json {
        let fin = state::read_state(&vm_dir).map_err(|e| anyhow!(e))?;
        util::print_json(&json!({ "name": name, "exit": status.code(), "state": fin }))?;
    } else if status.success() {
        println!("hayate: '{name}' stopped cleanly");
    } else {
        eprintln!("hayate: '{name}' exited with {status}");
    }
    Ok(status.code().unwrap_or(1))
}

pub fn cmd_start(ctx: &Ctx, name: &str) -> Result<i32> {
    ensure_name(name)?;
    let socket = paths::daemon_socket();
    match rpc::call(&socket, "start", json!({ "name": name })) {
        Ok(v) => {
            if ctx.json {
                util::print_json(&v)?;
            } else {
                println!(
                    "hayate: started '{}' via hayated (engine pid {}, qemu pid {})",
                    name,
                    v.get("engine_pid").and_then(Value::as_i64).unwrap_or(0),
                    v.get("qemu_pid").and_then(Value::as_i64).unwrap_or(0)
                );
            }
            Ok(0)
        }
        Err(rpc::RpcError::NotRunning) => bail!(
            "hayated is not running — start it with `hayated` or run `wsm-linux up {name}` in the foreground"
        ),
        Err(e) => Err(anyhow!("{e}")),
    }
}

fn send_signal(pid: i64, sig: i32) {
    if pid > 0 {
        unsafe {
            libc::kill(pid as libc::pid_t, sig);
        }
    }
}

pub fn cmd_stop(ctx: &Ctx, name: &str, timeout_s: u64) -> Result<i32> {
    ensure_name(name)?;
    let vm_dir = paths::vm_dir(name);
    let st = state::read_state(&vm_dir).map_err(|e| anyhow!(e))?;
    let Some(st) = st else {
        bail!("no VM state for '{name}' in {}", vm_dir.display());
    };
    let engine_alive = st.engine_pid > 0 && state::pid_alive(st.engine_pid);
    let qemu_alive = st.qemu_pid > 0 && state::pid_alive(st.qemu_pid);

    if !engine_alive && !qemu_alive {
        if ctx.json {
            util::print_json(
                &json!({ "name": name, "stopped": true, "already_stopped": true, "forced": false, "waited_ms": 0 }),
            )?;
        } else {
            println!("hayate: '{name}' is not running");
        }
        return Ok(0);
    }

    let began = Instant::now();
    let mut forced = false;
    if engine_alive {
        send_signal(st.engine_pid, libc::SIGTERM);
    }
    if qemu_alive {
        send_signal(st.qemu_pid, libc::SIGTERM);
    }
    let deadline = Duration::from_secs(timeout_s.max(1));
    loop {
        let ea = st.engine_pid > 0 && state::pid_alive(st.engine_pid);
        let qa = st.qemu_pid > 0 && state::pid_alive(st.qemu_pid);
        if !ea && !qa {
            break;
        }
        if began.elapsed() >= deadline {
            forced = true;
            if ea {
                send_signal(st.engine_pid, libc::SIGKILL);
            }
            if qa {
                send_signal(st.qemu_pid, libc::SIGKILL);
            }
            let kill_deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < kill_deadline {
                let ea = st.engine_pid > 0 && state::pid_alive(st.engine_pid);
                let qa = st.qemu_pid > 0 && state::pid_alive(st.qemu_pid);
                if !ea && !qa {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let ea = st.engine_pid > 0 && state::pid_alive(st.engine_pid);
    let qa = st.qemu_pid > 0 && state::pid_alive(st.qemu_pid);
    let waited_ms = began.elapsed().as_millis() as u64;
    if ea || qa {
        bail!(
            "'{name}' is still alive after {} ms (engine_alive={ea}, qemu_alive={qa})",
            waited_ms
        );
    }
    if ctx.json {
        util::print_json(&json!({
            "name": name,
            "stopped": true,
            "already_stopped": false,
            "forced": forced,
            "waited_ms": waited_ms,
        }))?;
    } else if forced {
        println!("hayate: '{name}' stopped after SIGKILL ({} ms)", waited_ms);
    } else {
        println!("hayate: '{name}' stopped cleanly ({} ms)", waited_ms);
    }
    Ok(0)
}

pub fn cmd_status(ctx: &Ctx, name: Option<&str>, qmp: bool) -> Result<i32> {
    let Some(name) = name else {
        return cmd_list(ctx);
    };
    ensure_name(name)?;
    let vm_dir = paths::vm_dir(name);
    let Some(sum) = state::summarize_vm(&vm_dir) else {
        bail!(
            "VM '{name}' not found (no state or plan in {})",
            vm_dir.display()
        );
    };
    let metrics: Option<VmMetrics> = if sum.qemu_pid > 0 && state::pid_alive(sum.qemu_pid) {
        state::vm_metrics(sum.qemu_pid)
    } else {
        None
    };
    let mut qmp_val: Option<Value> = None;
    let mut qmp_err: Option<String> = None;
    if qmp {
        let sock = if !sum.qmp.is_empty() {
            PathBuf::from(&sum.qmp)
        } else {
            paths::qmp_socket_path(name)
        };
        if sum.alive && sock.exists() {
            match engine::qmp(&sock, "status", Some(3000)) {
                Ok(v) => qmp_val = Some(v),
                Err(e) => qmp_err = Some(format!("{e}")),
            }
        } else {
            qmp_err = Some(format!(
                "QMP socket {} is not available (VM is not running)",
                sock.display()
            ));
        }
    }
    if ctx.json {
        util::print_json(&json!({
            "vm": sum,
            "metrics": metrics,
            "qmp": qmp_val,
            "qmp_error": qmp_err,
        }))?;
    } else {
        println!("name        {}", sum.name);
        println!(
            "status      {}  (stored: {})",
            sum.status, sum.stored_status
        );
        println!("profile     {}", sum.profile);
        println!("vcpus       {}", sum.vcpus);
        println!("memory      {} MiB", sum.memory_mib);
        println!("ssh         127.0.0.1:{}", sum.ssh_port);
        println!(
            "vnc         {}",
            if sum.vnc.is_empty() {
                "(disabled)"
            } else {
                &sum.vnc
            }
        );
        println!("qmp         {}", sum.qmp);
        println!("engine pid  {}", sum.engine_pid);
        println!("qemu pid    {}", sum.qemu_pid);
        if sum.started_at > 0 {
            let age = util::human_age(util::now_unix(), sum.started_at);
            println!("started     {} ({age} ago)", sum.started_at_iso);
        }
        if sum.stopped_at > 0 {
            println!(
                "stopped     {}",
                util::human_age(util::now_unix(), sum.stopped_at)
            );
        }
        if let Some(code) = sum.exit_code {
            println!("exit code   {code}");
        }
        if let Some(sig) = sum.term_signal {
            println!("signal      {sig}");
        }
        if let Some(m) = &metrics {
            println!(
                "metrics     rss {} | {} threads | cpu {:.2}s | up {}",
                util::human_bytes(m.rss_kib * 1024),
                m.threads,
                m.cpu_seconds,
                util::human_uptime(m.uptime_s as i64)
            );
        }
        if let Some(q) = &qmp_val {
            let run = q
                .get("status")
                .and_then(|s| s.get("running"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            println!("qmp          running={run}");
        }
        if let Some(e) = &qmp_err {
            println!("qmp error    {e}");
        }
    }
    if qmp && qmp_err.is_some() {
        Ok(1)
    } else {
        Ok(0)
    }
}

pub fn cmd_list(ctx: &Ctx) -> Result<i32> {
    let vms = state::list_vms(&paths::vms_dir());
    if ctx.json {
        util::print_json(&json!(vms))?;
        return Ok(0);
    }
    if vms.is_empty() {
        println!("no VMs yet — create one with `wsm-linux disk create <name> --size 64G`");
        return Ok(0);
    }
    let mut rows = vec![vec![
        "NAME".to_string(),
        "STATUS".to_string(),
        "PROFILE".to_string(),
        "VCPU".to_string(),
        "MEMORY".to_string(),
        "SSH".to_string(),
        "STARTED".to_string(),
    ]];
    for v in vms {
        rows.push(vec![
            v.name.clone(),
            v.status.clone(),
            v.profile.clone(),
            v.vcpus.to_string(),
            format!("{} MiB", v.memory_mib),
            format!("127.0.0.1:{}", v.ssh_port),
            if v.started_at_iso.is_empty() {
                "-".to_string()
            } else {
                v.started_at_iso.clone()
            },
        ]);
    }
    print!("{}", util::table(&rows));
    Ok(0)
}

pub fn cmd_logs(ctx: &Ctx, name: &str, kind: &str, lines: usize, follow: bool) -> Result<i32> {
    ensure_name(name)?;
    let vm_dir = paths::vm_dir(name);
    let file = match kind {
        "serial" => paths::serial_log_path(name),
        "qemu" => paths::qemu_log_path(name),
        "events" => paths::events_path(name),
        "runner" => vm_dir.join("runner.log"),
        other => bail!("unknown log kind '{other}' (expected serial, qemu, events or runner)"),
    };
    if !file.is_file() {
        bail!(
            "log file not found: {} (has '{name}' been started?)",
            file.display()
        );
    }
    if follow {
        let status = Command::new("tail")
            .arg("-n")
            .arg(lines.to_string())
            .arg("-F")
            .arg(&file)
            .status()
            .with_context(|| "cannot run tail")?;
        return Ok(status.code().unwrap_or(0));
    }
    let out = util::tail_lines(&file, lines)?;
    if ctx.json {
        util::print_json(&json!({ "file": file, "lines": out }))?;
    } else {
        for l in out {
            println!("{l}");
        }
    }
    Ok(0)
}

/// Normalize a size for qemu-img (`64G`, `64GiB`, `+10G`, plain bytes).
fn normalize_size(input: &str, allow_plus: bool) -> Result<String> {
    let mut s = input.trim();
    if let Some(rest) = s.strip_prefix('+') {
        if !allow_plus {
            bail!("invalid size '{input}' (leading '+' is only valid for resize)");
        }
        s = rest;
    }
    if s.is_empty() {
        bail!("size must not be empty");
    }
    let digits: String = s.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        bail!("invalid size '{input}': must start with a number (for example 64G)");
    }
    let suffix: String = s[digits.len()..]
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let low = suffix.to_ascii_lowercase();
    let unit = match low.as_str() {
        "" => "",
        "b" => "",
        "k" | "kb" | "kib" => "K",
        "m" | "mb" | "mib" => "M",
        "g" | "gb" | "gib" => "G",
        "t" | "tb" | "tib" => "T",
        "p" | "pb" | "pib" => "P",
        "e" | "eb" | "eib" => "E",
        _ => bail!("invalid size suffix in '{input}' (use K, M, G, T, P or E)"),
    };
    if allow_plus && input.trim().starts_with('+') {
        Ok(format!("+{digits}{unit}"))
    } else {
        Ok(format!("{digits}{unit}"))
    }
}

fn qemu_img() -> Result<PathBuf> {
    hayate_setup::find_qemu_img().ok_or_else(|| {
        anyhow!(
            "qemu-img not found — install qemu-img (Arch: `sudo pacman -S qemu-img` or qemu-full)"
        )
    })
}

fn run_qemu_img(args: &[&str]) -> Result<std::process::Output> {
    let bin = qemu_img()?;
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

pub fn cmd_disk(ctx: &Ctx, cmd: &DiskCmd) -> Result<i32> {
    match cmd {
        DiskCmd::Create { name, size, force } => {
            ensure_name(name)?;
            let size = normalize_size(size, false)?;
            let vm_dir = paths::vm_dir(name);
            fs::create_dir_all(&vm_dir)
                .with_context(|| format!("cannot create {}", vm_dir.display()))?;
            let disk = vm_dir.join("disk.qcow2");
            if disk.exists() {
                if *force {
                    fs::remove_file(&disk)
                        .with_context(|| format!("cannot remove {}", disk.display()))?;
                } else {
                    bail!(
                        "disk already exists: {} (pass --force to recreate it)",
                        disk.display()
                    );
                }
            }
            let out = run_qemu_img(&[
                "create",
                "-f",
                "qcow2",
                "-o",
                "preallocation=off,lazy_refcounts=on,cluster_size=65536",
                disk.to_str().unwrap_or(""),
                &size,
            ])?;
            if ctx.json {
                util::print_json(&json!({
                    "name": name,
                    "path": disk,
                    "size": size,
                    "sparse": true,
                    "created": true
                }))?;
            } else {
                print!("{}", String::from_utf8_lossy(&out.stdout));
                println!("created {} ({size}, sparse qcow2)", disk.display());
                println!("next: wsm-linux setup opencore && wsm-linux setup recovery && wsm-linux up {name} --install");
            }
            Ok(0)
        }
        DiskCmd::Resize { name, size } => {
            ensure_name(name)?;
            let disk = paths::vm_dir(name).join("disk.qcow2");
            if !disk.is_file() {
                bail!("disk not found: {}", disk.display());
            }
            if let Some(st) = state::read_state(&paths::vm_dir(name)).map_err(|e| anyhow!(e))? {
                if state_running(Some(&st)) {
                    bail!(
                        "'{name}' is running — stop it with `wsm-linux stop {name}` before resizing"
                    );
                }
            }
            let size = normalize_size(size, true)?;
            let out = run_qemu_img(&["resize", disk.to_str().unwrap_or(""), &size])?;
            if ctx.json {
                util::print_json(
                    &json!({ "name": name, "path": disk, "size": size, "resized": true }),
                )?;
            } else {
                print!("{}", String::from_utf8_lossy(&out.stdout));
                print!("{}", String::from_utf8_lossy(&out.stderr));
            }
            Ok(0)
        }
        DiskCmd::Info { name } => {
            ensure_name(name)?;
            let disk = paths::vm_dir(name).join("disk.qcow2");
            if !disk.is_file() {
                bail!("disk not found: {}", disk.display());
            }
            let out = run_qemu_img(&["info", "--output=json", disk.to_str().unwrap_or("")])?;
            let val: Value = serde_json::from_slice(&out.stdout)
                .context("qemu-img info returned invalid JSON")?;
            if ctx.json {
                util::print_json(&val)?;
            } else {
                let vsize = val.get("virtual-size").and_then(Value::as_u64).unwrap_or(0);
                let asize = val.get("actual-size").and_then(Value::as_u64).unwrap_or(0);
                let used_pct = if vsize > 0 {
                    (asize as f64 / vsize as f64) * 100.0
                } else {
                    0.0
                };
                println!("name          {name}");
                println!("path          {}", disk.display());
                println!(
                    "format        {}",
                    val.get("format").and_then(Value::as_str).unwrap_or("?")
                );
                println!("virtual-size  {} ({vsize} bytes)", util::human_bytes(vsize));
                println!(
                    "actual-size   {} ({asize} bytes, {:.1}% used)",
                    util::human_bytes(asize),
                    used_pct
                );
            }
            Ok(0)
        }
        DiskCmd::Compact { name, compression } => {
            ensure_name(name)?;
            let comp = compression.to_ascii_lowercase();
            if comp != "zstd" && comp != "zlib" {
                bail!("unsupported compression '{compression}' (expected zstd or zlib)");
            }
            let vm_dir = paths::vm_dir(name);
            let disk = vm_dir.join("disk.qcow2");
            if !disk.is_file() {
                bail!("disk not found: {}", disk.display());
            }
            if let Some(st) = state::read_state(&vm_dir).map_err(|e| anyhow!(e))? {
                if state_running(Some(&st)) {
                    bail!(
                        "'{name}' is running — stop it with `wsm-linux stop {name}` before compacting"
                    );
                }
            }
            let before = fs::metadata(&disk).map(|m| m.len()).unwrap_or(0);
            let tmp = vm_dir.join("disk.qcow2.compact.tmp");
            if tmp.exists() {
                let _ = fs::remove_file(&tmp);
            }
            let opts = format!("compression_type={comp},lazy_refcounts=on,cluster_size=65536");
            if let Err(e) = run_qemu_img(&[
                "convert",
                "-O",
                "qcow2",
                "-c",
                "-o",
                &opts,
                disk.to_str().unwrap_or(""),
                tmp.to_str().unwrap_or(""),
            ]) {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            if let Err(e) = run_qemu_img(&["check", tmp.to_str().unwrap_or("")]) {
                let _ = fs::remove_file(&tmp);
                return Err(e).context("compacted disk failed qemu-img check");
            }
            let after = fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
            fs::rename(&tmp, &disk)
                .with_context(|| format!("cannot replace {}", disk.display()))?;
            let saved = before.saturating_sub(after);
            let saved_pct = if before > 0 {
                (saved as f64 / before as f64) * 100.0
            } else {
                0.0
            };
            if ctx.json {
                util::print_json(&json!({
                    "name": name,
                    "path": disk,
                    "compression": comp,
                    "before_bytes": before,
                    "after_bytes": after,
                    "saved_bytes": saved,
                    "saved_pct": saved_pct,
                    "compacted": true,
                }))?;
            } else {
                println!(
                    "compacted {} ({comp}): {} -> {} (saved {}, {:.1}%)",
                    disk.display(),
                    util::human_bytes(before),
                    util::human_bytes(after),
                    util::human_bytes(saved),
                    saved_pct
                );
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_normalization() {
        assert_eq!(normalize_size("64G", false).unwrap(), "64G");
        assert_eq!(normalize_size("64GiB", false).unwrap(), "64G");
        assert_eq!(normalize_size("512M", false).unwrap(), "512M");
        assert_eq!(normalize_size("+10G", true).unwrap(), "+10G");
        assert_eq!(normalize_size("10g", true).unwrap(), "10G");
        assert!(normalize_size("G", false).is_err());
        assert!(normalize_size("+10G", false).is_err());
        assert!(normalize_size("10X", false).is_err());
    }
}
