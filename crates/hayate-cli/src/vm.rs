//! VM lifecycle commands: plan, up, start, stop, status, list, logs and disks.

use anyhow::{anyhow, bail, Context, Result};
use hayate_proto::config::Config;
use hayate_proto::engine::{self, PlanOptions, RunOptions};
use hayate_proto::paths;
use hayate_proto::plan_report::{guest_ssh_port, hints, PlanFeatures};
use hayate_proto::state;
use hayate_proto::{rpc, validate_vm_name};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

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
    if hayate_setup::assets::asset_size(&opencore) < hayate_setup::assets::OPENCORE_MIN_BYTES {
        bail!(
            "OpenCore image missing or too small: {}\n  run `wsm-linux setup opencore` (or pass --opencore PATH)",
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
    if hayate_setup::assets::asset_size(&ovmf_code) < hayate_setup::assets::OVMF_CODE_MIN_BYTES {
        bail!("OVMF code missing or too small: {}", ovmf_code.display());
    }
    if hayate_setup::assets::asset_size(&seed_vars) < hayate_setup::assets::OVMF_VARS_MIN_BYTES {
        bail!("OVMF vars missing or too small: {}", seed_vars.display());
    }

    let install = cli.install || cli.base_system.is_some();
    let base_system = if install {
        let b = cli
            .base_system
            .clone()
            .unwrap_or_else(|| hayate_setup::recovery_dir(&assets).join("BaseSystem.img"));
        if hayate_setup::assets::asset_size(&b) == 0 {
            bail!(
                "installation media missing or empty: {}\n  run `wsm-linux setup recovery --product sonoma` (or pass --base-system FILE)",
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
        disk: std::path::absolute(disk)?,
        opencore: std::path::absolute(opencore)?,
        ovmf_code: std::path::absolute(ovmf_code)?,
        ovmf_vars: std::path::absolute(ovmf_vars)?,
        base_system: base_system.map(std::path::absolute).transpose()?,
        qemu_bin: qemu_bin
            .map(|bin| {
                if bin.contains('/') {
                    std::path::absolute(&bin).map(|path| path.to_string_lossy().into_owned())
                } else {
                    Ok(bin)
                }
            })
            .transpose()?,
        gpu: Some(cli.gpu.clone().unwrap_or_else(|| cfg.gpu.clone())),
        resolution: Some(
            cli.resolution
                .clone()
                .unwrap_or_else(|| cfg.resolution.clone()),
        ),
        vnc: Some(cli.vnc.clone().unwrap_or_else(|| cfg.vnc.clone())),
        ssh_port: Some(cli.ssh_port.unwrap_or(cfg.ssh_port)),
        guest_ssh_port: Some(cfg.ssh.port),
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
    util::publish_file(path, true, |tmp| Ok(fs::write(tmp, data)?))
}

fn print_storage(storage: &Value) {
    let kind = vstr(storage, "kind").to_ascii_uppercase();
    let device = vstr(storage, "device");
    let free = if vint(storage, "total_bytes") > 0 {
        format!(
            ", {} free",
            util::human_bytes(vint(storage, "available_bytes") as u64)
        )
    } else {
        String::new()
    };
    println!("  host storage    {kind} {device}{free}");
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
    if let Some(storage) = v.get("storage") {
        print_storage(storage);
    }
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
        "  ssh             {}:{} -> guest :{}",
        vstr(v, "hostfwd_bind"),
        vint(v, "ssh_port"),
        guest_ssh_port(v)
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

pub fn cmd_up(ctx: &Ctx, name: &str, cli: &PlanCli, cfg: &Config, detach: bool) -> Result<i32> {
    ensure_name(name)?;
    let vm_dir = paths::vm_dir(name);
    fs::create_dir_all(&vm_dir).with_context(|| format!("cannot create {}", vm_dir.display()))?;
    let lock = state::lock_stopped(&vm_dir).map_err(anyhow::Error::msg)?;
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

    let plan_file = paths::plan_path(name);
    write_atomic(&plan_file, &serde_json::to_string_pretty(&plan)?)?;
    let state_file = paths::state_path(name);
    let events_file = paths::events_path(name);

    if detach {
        let s = engine::start_detached(&vm_dir, lock).map_err(anyhow::Error::msg)?;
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
            println!("  logs: wsm-linux logs {name} --kind qemu   |   stop: wsm-linux stop {name}");
        }
        return Ok(0);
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
    let status = engine::run_engine_foreground(&run, lock)?;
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

pub fn ensure_started(name: &str) -> Result<()> {
    ensure_name(name)?;
    let dir = paths::vm_dir(name);
    let current = state::read_state(&dir).map_err(anyhow::Error::msg)?;
    if current.is_some_and(|guest| guest.qemu_alive(&dir)) {
        engine::qmp(&dir.join("qmp.sock"), "resume", Some(3000))?;
    } else {
        start_saved(name)?;
    }
    Ok(())
}

fn start_saved(name: &str) -> Result<Value> {
    ensure_name(name)?;
    let dir = paths::vm_dir(name);
    match rpc::call(
        &paths::daemon_socket(),
        "start",
        json!({ "name": name, "vm_dir": dir }),
    ) {
        Ok(value) => Ok(value),
        Err(rpc::RpcError::NotRunning) => {
            let vm = engine::start_saved(&dir).map_err(anyhow::Error::msg)?;
            Ok(
                json!({"name": name, "started": true, "engine_pid": vm.engine_pid,
                "qemu_pid": vm.qemu_pid, "ssh_port": vm.ssh_port, "status": vm.status}),
            )
        }
        Err(err) => Err(err.into()),
    }
}

pub fn cmd_start(ctx: &Ctx, name: &str) -> Result<i32> {
    let result = start_saved(name)?;
    if ctx.json {
        util::print_json(&result)?;
    } else {
        println!(
            "wsm-linux: started '{name}' (engine pid {}, qemu pid {})",
            result["engine_pid"], result["qemu_pid"]
        );
    }
    Ok(0)
}

pub fn cmd_stop(ctx: &Ctx, name: &str, timeout_s: u64) -> Result<i32> {
    ensure_name(name)?;
    let (already_stopped, forced, waited_ms) =
        state::stop(&paths::vm_dir(name), Duration::from_secs(timeout_s.max(1)))
            .map_err(anyhow::Error::msg)?;
    if ctx.json {
        util::print_json(
            &json!({"name": name, "stopped": true, "already_stopped": already_stopped, "forced": forced, "waited_ms": waited_ms}),
        )?;
    } else if already_stopped {
        println!("wsm-linux: '{name}' is not running");
    } else if forced {
        println!("wsm-linux: '{name}' stopped after SIGKILL ({waited_ms} ms)");
    } else {
        println!("wsm-linux: '{name}' stopped ({waited_ms} ms)");
    }
    Ok(0)
}

pub fn cmd_status(ctx: &Ctx, name: Option<&str>, qmp: bool) -> Result<i32> {
    let Some(name) = name else {
        return cmd_list(ctx);
    };
    ensure_name(name)?;
    let vm_dir = paths::vm_dir(name);
    let Some(mut sum) = state::summarize_vm(&vm_dir) else {
        bail!(
            "VM '{name}' not found (no state or plan in {})",
            vm_dir.display()
        );
    };
    let metrics = sum.metrics(&vm_dir);
    let mut qmp_val: Option<Value> = None;
    let mut qmp_err: Option<String> = None;
    if qmp {
        let sock = paths::qmp_socket_path(name);
        if sum.alive && sock.exists() {
            match engine::qmp(&sock, "status", Some(3000)) {
                Ok(v) => {
                    if let Some(status) = v["status"]["status"].as_str() {
                        sum.status = status.to_owned();
                    }
                    qmp_val = Some(v);
                }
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
    if digits.parse::<u64>().unwrap_or_default() == 0 {
        bail!("invalid size '{input}': must start with a positive number (for example 64G)");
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

pub(crate) fn run_qemu_img(args: &[&str]) -> Result<std::process::Output> {
    let bin = qemu_img()?;
    let out = Command::new(&bin)
        .args(args)
        .env_remove("WSM_OSK")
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

pub(crate) fn disk_path(dir: &Path) -> Result<PathBuf> {
    let path = dir.join("plan.json");
    if !path.try_exists()? {
        return Ok(dir.join("disk.qcow2"));
    }
    let plan = super::plan_audit::load_plan(&path)?;
    let argv = plan["argv"]
        .as_array()
        .context("missing argv in plan.json")?;
    let mut drives = argv
        .windows(2)
        .filter(|pair| pair[0] == "-drive")
        .filter_map(|pair| pair[1].as_str())
        .filter(|drive| drive.split(',').any(|field| field == "id=MacHDD"));
    let drive = drives.next().context("no MacHDD drive in plan.json")?;
    let mut files = drive
        .split(',')
        .filter_map(|field| field.strip_prefix("file="));
    let file = files.next().context("missing MacHDD file in plan.json")?;
    if file.is_empty() || drives.next().is_some() || files.next().is_some() {
        bail!("ambiguous MacHDD drive in plan.json");
    }
    Ok(dir.join(file))
}

fn managed_disk(dir: &Path) -> Result<PathBuf> {
    let disk = disk_path(dir)?;
    if disk != dir.join("disk.qcow2") {
        bail!("saved plan uses a custom disk ({}); disk and snapshot commands only manage this VM's disk.qcow2", disk.display());
    }
    Ok(disk)
}

pub(crate) fn existing_disk(dir: &Path) -> Result<PathBuf> {
    let disk = managed_disk(dir)?;
    if !disk.is_file() || disk.is_symlink() {
        bail!("disk not found or not a regular file: {}", disk.display());
    }
    Ok(disk)
}

pub(crate) fn stopped_disk(name: &str) -> Result<(PathBuf, fs::File)> {
    ensure_name(name)?;
    let dir = paths::vm_dir(name);
    let lock = state::lock_stopped(&dir).map_err(anyhow::Error::msg)?;
    Ok((existing_disk(&dir)?, lock))
}

pub fn cmd_disk(ctx: &Ctx, cmd: &DiskCmd) -> Result<i32> {
    match cmd {
        DiskCmd::Create { name, size, force } => {
            ensure_name(name)?;
            let size = normalize_size(size, false)?;
            let vm_dir = paths::vm_dir(name);
            fs::create_dir_all(&vm_dir)
                .with_context(|| format!("cannot create {}", vm_dir.display()))?;
            let _lock = state::lock_stopped(&vm_dir).map_err(anyhow::Error::msg)?;
            let disk = managed_disk(&vm_dir)?;
            if disk.is_symlink() || (disk.exists() && !disk.is_file()) {
                bail!("refusing to replace non-regular disk: {}", disk.display());
            }
            if disk.exists() && !*force {
                bail!(
                    "disk already exists: {} (pass --force to recreate it)",
                    disk.display()
                );
            }
            util::publish_file(&disk, *force, |tmp| {
                let path = tmp.to_str().context("disk path is not UTF-8")?;
                run_qemu_img(&[
                    "create",
                    "-f",
                    "qcow2",
                    "-o",
                    "preallocation=off,lazy_refcounts=on,cluster_size=65536",
                    path,
                    &size,
                ])?;
                run_qemu_img(&["check", "-f", "qcow2", path])?;
                Ok(())
            })?;
            if ctx.json {
                util::print_json(&json!({
                    "name": name,
                    "path": disk,
                    "size": size,
                    "sparse": true,
                    "created": true
                }))?;
            } else {
                println!("created {} ({size}, sparse qcow2)", disk.display());
                println!("next: wsm-linux setup opencore && wsm-linux setup recovery && wsm-linux up {name} --install");
            }
            Ok(0)
        }
        DiskCmd::Resize { name, size } => {
            ensure_name(name)?;
            let (disk, _lock) = stopped_disk(name)?;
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
            let disk = existing_disk(&paths::vm_dir(name))?;
            let out = run_qemu_img(&["info", "--output=json", disk.to_str().unwrap_or("")])?;
            let mut val: Value = serde_json::from_slice(&out.stdout)
                .context("qemu-img info returned invalid JSON")?;
            if let Some(storage) = engine::storage(&disk) {
                val["storage"] = storage;
            }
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
                if let Some(storage) = val.get("storage") {
                    print_storage(storage);
                }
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
            let (disk, _lock) = stopped_disk(name)?;
            let source = disk.to_str().context("disk path is not UTF-8")?;
            let info = run_qemu_img(&["info", "--output=json", source])?;
            let metadata: Value = serde_json::from_slice(&info.stdout)?;
            if metadata["format"] != "qcow2"
                || metadata["encrypted"] == true
                || metadata["backing-filename"].is_string()
                || metadata["format-specific"]["data"]["data-file"].is_string()
                || metadata["format-specific"]["data"]["bitmaps"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
                || metadata["snapshots"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty())
            {
                bail!("compaction requires a standalone unencrypted qcow2 disk without internal snapshots or persistent bitmaps");
            }
            let virtual_size = metadata["virtual-size"]
                .as_u64()
                .context("missing disk virtual size")?;
            let before = fs::metadata(&disk)?.blocks() * 512;
            let opts = format!("compression_type={comp},lazy_refcounts=on,cluster_size=65536");
            let smaller = |file: &fs::File| Ok(file.metadata()?.blocks() * 512 < before);
            util::publish_file_if(&disk, true, smaller, |tmp| {
                let target = tmp.to_str().context("disk path is not UTF-8")?;
                run_qemu_img(&[
                    "convert", "-m", "2", "-f", "qcow2", "-O", "qcow2", "-c", "-o", &opts, source,
                    target,
                ])?;
                run_qemu_img(&["check", "-f", "qcow2", target])
                    .context("compacted disk failed qemu-img check")?;
                let info = run_qemu_img(&["info", "-f", "qcow2", "--output=json", target])?;
                let compacted: Value = serde_json::from_slice(&info.stdout)?;
                if compacted["virtual-size"].as_u64() != Some(virtual_size) {
                    bail!("compacted disk has a different virtual size");
                }
                run_qemu_img(&["compare", "-f", "qcow2", "-F", "qcow2", source, target])
                    .context("compacted disk failed qemu-img compare")?;
                Ok(())
            })?;
            let after = fs::metadata(&disk)?.blocks() * 512;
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
                    "compacted": after < before,
                }))?;
            } else if after >= before {
                println!("kept {}: {comp} did not save space", disk.display());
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
        assert!(normalize_size("0G", false).is_err());
        assert!(normalize_size("G", false).is_err());
        assert!(normalize_size("+10G", false).is_err());
        assert!(normalize_size("10X", false).is_err());
    }
}
