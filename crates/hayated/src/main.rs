//! hayated — background supervisor daemon for Hayate VMs.
//!
//! Speaks newline-delimited JSON-RPC over a private Unix socket (mode 0600):
//!   request:  {"id": 1, "method": "start", "params": {"name": "macos"}}
//!   response: {"id": 1, "ok": true, "result": {...}}
//!             {"id": 1, "ok": false, "error": "..."}

use anyhow::{anyhow, bail, Context, Result};
use clap::Parser;
use hayate_proto::engine;
use hayate_proto::paths;
use hayate_proto::rpc::{Request, Response};
use hayate_proto::state;
use hayate_proto::{validate_vm_name, VERSION};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::Mutex;

const MAX_LINE: usize = 4 * 1024 * 1024;

#[derive(Parser, Debug)]
#[command(
    name = "hayated",
    version,
    about = "Hayate background VM supervisor daemon"
)]
struct Args {
    /// Unix socket path (default: $HAYATE_SOCKET or $XDG_RUNTIME_DIR/hayate/hayated.sock)
    #[arg(long)]
    socket: Option<PathBuf>,
}

struct Daemon {
    started: Instant,
    socket: PathBuf,
    ops: Mutex<()>,
}

fn tail_file_lines(path: &Path, n: usize) -> Result<Vec<String>, String> {
    let file =
        fs::File::open(path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    hayate_proto::events::read_tail(file, path, n, 4 * 1024 * 1024)
}

fn param_str(params: &Value, key: &str) -> Result<String> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| anyhow!("missing string parameter '{key}'"))
}

fn valid_name(name: &str) -> Result<()> {
    validate_vm_name(name).map_err(|e| anyhow!(e))
}

async fn start_vm(daemon: &Daemon, name: &str) -> Result<Value> {
    valid_name(name)?;
    let _guard = daemon.ops.lock().await;
    let vm_dir = paths::vm_dir(name);
    let s = tokio::task::spawn_blocking(move || engine::start_saved(&vm_dir))
        .await?
        .map_err(anyhow::Error::msg)?;
    Ok(json!({
        "name": name,
        "started": true,
        "engine_pid": s.engine_pid,
        "qemu_pid": s.qemu_pid,
        "ssh_port": s.ssh_port,
        "status": "running",
    }))
}

async fn stop_vm(daemon: &Daemon, name: &str) -> Result<Value> {
    valid_name(name)?;
    let _guard = daemon.ops.lock().await;
    let vm_dir = paths::vm_dir(name);
    let (already_stopped, forced, waited_ms) =
        tokio::task::spawn_blocking(move || state::stop(&vm_dir, Duration::from_secs(12)))
            .await?
            .map_err(anyhow::Error::msg)?;
    Ok(
        json!({ "name": name, "stopped": true, "already_stopped": already_stopped, "forced": forced, "waited_ms": waited_ms }),
    )
}

fn vm_metrics_for(name: &str) -> Result<Value> {
    valid_name(name)?;
    let vm_dir = paths::vm_dir(name);
    let Some(s) = state::read_state(&vm_dir).map_err(|e| anyhow!(e))? else {
        bail!("no VM state for '{name}'");
    };
    let running = s.qemu_alive(&vm_dir);
    let metrics = if running {
        state::vm_metrics(s.qemu_pid)
    } else {
        None
    };
    Ok(json!({"name": name, "pid": s.qemu_pid, "running": running, "metrics": metrics}))
}

fn logs_for(name: &str, kind: &str, lines: usize) -> Result<Value> {
    valid_name(name)?;
    let vm_dir = paths::vm_dir(name);
    let file = match kind {
        "serial" => paths::serial_log_path(name),
        "qemu" => paths::qemu_log_path(name),
        "events" => paths::events_path(name),
        "runner" => vm_dir.join("runner.log"),
        other => bail!("unknown log kind '{other}' (expected serial, qemu, events or runner)"),
    };
    if !file.is_file() {
        bail!("log file not found: {}", file.display());
    }
    let out = tail_file_lines(&file, lines).map_err(|e| anyhow!(e))?;
    Ok(json!({ "name": name, "file": file, "lines": out }))
}

fn qmp_for(name: &str, method: &str) -> Result<Value> {
    valid_name(name)?;
    match method {
        "status" | "ping" | "quit" => {}
        other => bail!("unsupported QMP method '{other}' (use status, ping or quit)"),
    }
    let vm_dir = paths::vm_dir(name);
    let Some(s) = state::read_state(&vm_dir).map_err(|e| anyhow!(e))? else {
        bail!("no VM state for '{name}'");
    };
    if !s.qemu_alive(&vm_dir) {
        bail!("VM '{name}' is not running");
    }
    let sock = paths::qmp_socket_path(name);
    if !sock.exists() {
        bail!("QMP socket {} does not exist", sock.display());
    }
    engine::qmp(&sock, method, Some(3000)).map_err(|e| anyhow!("{e}"))
}

async fn handle_request(daemon: &Daemon, req: Request) -> Result<Value> {
    let params = if req.params.is_null() {
        Value::Object(Default::default())
    } else {
        req.params
    };
    match req.method.as_str() {
        "ping" => Ok(json!({ "pong": true, "version": VERSION })),
        "status" => {
            let vms = state::list_vms(&paths::vms_dir());
            Ok(json!({
                "pid": std::process::id(),
                "version": VERSION,
                "uptime_s": daemon.started.elapsed().as_secs(),
                "socket": daemon.socket,
                "vms": vms,
            }))
        }
        "list_vms" => Ok(json!({ "vms": state::list_vms(&paths::vms_dir()) })),
        "start" => {
            let name = param_str(&params, "name")?;
            if let Some(dir) = params.get("vm_dir").and_then(Value::as_str) {
                if Path::new(dir) != paths::vm_dir(&name) {
                    bail!("hayated uses a different data directory — run wsm-linux up {name} --detach or restart hayated with the matching HAYATE_DATA_DIR");
                }
            }
            start_vm(daemon, &name).await
        }
        "stop" => {
            let name = param_str(&params, "name")?;
            stop_vm(daemon, &name).await
        }
        "metrics" => {
            let name = param_str(&params, "name")?;
            vm_metrics_for(&name)
        }
        "logs" => {
            let name = param_str(&params, "name")?;
            let kind = params.get("kind").and_then(Value::as_str).unwrap_or("serial");
            let lines = params.get("lines").and_then(Value::as_u64).unwrap_or(50).min(10_000) as usize;
            logs_for(&name, kind, lines)
        }
        "qmp" => {
            let name = param_str(&params, "name")?;
            let method = params.get("method").and_then(Value::as_str).unwrap_or("status");
            qmp_for(&name, method)
        }
        other => bail!("unknown method '{other}' (supported: ping, status, list_vms, start, stop, metrics, logs, qmp)"),
    }
}

async fn handle_conn(stream: UnixStream, daemon: Arc<Daemon>) {
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    loop {
        let line = match lines.next_line().await {
            Ok(Some(l)) => l,
            Ok(None) => break,
            Err(_) => break,
        };
        if line.trim().is_empty() {
            continue;
        }
        if line.len() > MAX_LINE {
            let resp = Response::err(0, "request too large".to_string());
            if let Ok(s) = serde_json::to_string(&resp) {
                let _ = write_half.write_all(s.as_bytes()).await;
                let _ = write_half.write_all(b"\n").await;
            }
            break;
        }
        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(req) => {
                let id = req.id;
                match handle_request(&daemon, req).await {
                    Ok(v) => Response::ok(id, v),
                    Err(e) => Response::err(id, format!("{e:#}")),
                }
            }
            Err(e) => Response::err(0, format!("invalid request: {e}")),
        };
        let mut out = match serde_json::to_string(&resp) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("hayated: cannot serialize response: {e}");
                break;
            }
        };
        out.push('\n');
        if write_half.write_all(out.as_bytes()).await.is_err() || write_half.flush().await.is_err()
        {
            break;
        }
    }
}

async fn run(socket: PathBuf) -> Result<()> {
    let parent = socket.parent().unwrap_or_else(|| Path::new("."));
    paths::ensure_private_dir(parent)
        .with_context(|| format!("cannot prepare {}", parent.display()))?;
    if let Ok(metadata) = socket.symlink_metadata() {
        if !metadata.file_type().is_socket() {
            bail!("refusing to replace non-socket at {}", socket.display());
        }
        if hayate_proto::rpc::ping(&socket) {
            bail!(
                "another hayated is already listening on {}",
                socket.display()
            );
        }
        let _ = fs::remove_file(&socket);
    }
    let listener =
        UnixListener::bind(&socket).with_context(|| format!("cannot bind {}", socket.display()))?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("cannot chmod {}", socket.display()))?;
    eprintln!("hayated {} listening on {}", VERSION, socket.display());
    let daemon = Arc::new(Daemon {
        started: Instant::now(),
        socket: socket.clone(),
        ops: Mutex::new(()),
    });
    let mut sigterm = signal(SignalKind::terminate()).context("cannot install SIGTERM handler")?;
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);
    let mut conns: HashMap<usize, tokio::task::JoinHandle<()>> = HashMap::new();
    let mut next_id = 0usize;
    loop {
        tokio::select! {
            _ = sigterm.recv() => break,
            _ = &mut ctrl_c => break,
            acc = listener.accept() => {
                match acc {
                    Ok((stream, _)) => {
                        let d = Arc::clone(&daemon);
                        let id = next_id;
                        next_id = next_id.wrapping_add(1);
                        // Opportunistically reap finished connection tasks.
                        conns.retain(|_, h| !h.is_finished());
                        conns.insert(id, tokio::spawn(handle_conn(stream, d)));
                    }
                    Err(e) => eprintln!("hayated: accept error: {e}"),
                }
            }
        }
    }
    let _ = fs::remove_file(&socket);
    eprintln!("hayated: shutting down");
    Ok(())
}

fn main() {
    let args = Args::parse();
    let socket = args.socket.unwrap_or_else(paths::daemon_socket);
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot build tokio runtime: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = rt.block_on(run(socket)) {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
    let _ = std::io::stdout().flush();
}
