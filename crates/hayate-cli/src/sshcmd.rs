//! Guest control over SSH: shell, app launching, clipboard and screenshots.

use anyhow::{anyhow, bail, Context, Result};
use hayate_proto::config::Config;
use hayate_proto::state;
use hayate_proto::{paths, validate_vm_name};
use serde_json::json;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use super::{memcmd, util, vm, ClipboardAction, Ctx};

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

struct Target {
    name: String,
    qemu_pid: i64,
    ssh: PathBuf,
    port: u16,
    user: String,
    identity: PathBuf,
    known_hosts: PathBuf,
    connect_timeout: u64,
}

fn ssh_client(cfg: &Config) -> Result<PathBuf> {
    if !cfg.ssh.identity.is_empty() && !Path::new(&cfg.ssh.identity).is_file() {
        bail!("SSH identity not found: {}", cfg.ssh.identity);
    }
    hayate_setup::find_tool("ssh").context("ssh not found — install OpenSSH to control guest apps")
}

fn ensure_identity(cfg: &Config, assets: &Path) -> Result<PathBuf> {
    if !cfg.ssh.identity.is_empty() {
        return Ok(PathBuf::from(&cfg.ssh.identity));
    }
    let dir = assets.join("ssh");
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let key = dir.join("id_ed25519");
    if key.is_file() {
        return Ok(key);
    }
    let keygen = hayate_setup::find_tool("ssh-keygen").ok_or_else(|| {
        anyhow!("ssh-keygen not found — install openssh, or set ssh.identity in config.toml")
    })?;
    let out = Command::new(&keygen)
        .env_remove("WSM_OSK")
        .arg("-q")
        .arg("-t")
        .arg("ed25519")
        .arg("-N")
        .arg("")
        .arg("-C")
        .arg("hayate")
        .arg("-f")
        .arg(&key)
        .output()
        .with_context(|| format!("cannot run {}", keygen.display()))?;
    if !out.status.success() {
        bail!(
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let _ = fs::set_permissions(&key, fs::Permissions::from_mode(0o600));
    eprintln!(
        "hayate: generated SSH key {} — authorize it in the guest (~/.ssh/authorized_keys) to enable guest control",
        key.display()
    );
    Ok(key)
}

fn resolve_target(cfg: &Config, name: &str) -> Result<Target> {
    validate_vm_name(name).map_err(|e| anyhow!(e))?;
    let dir = paths::vm_dir(name);
    let st = state::read_state(&dir).map_err(|e| anyhow!(e))?;
    let Some(st) = st else {
        bail!("VM '{name}' has no state yet — start it with `wsm-linux up {name}` (or `wsm-linux start {name}` with a saved plan)");
    };
    if !st.qemu_alive(&dir) {
        bail!(
            "VM '{name}' is not running (stored status: {}) — start it with `wsm-linux up {name}` or `wsm-linux start {name}`",
            st.status
        );
    }
    let port = if st.ssh_port > 0 && st.ssh_port <= u16::MAX as i64 {
        st.ssh_port as u16
    } else {
        cfg.ssh_port
    };
    let ssh = ssh_client(cfg)?;
    let identity = ensure_identity(cfg, &paths::assets_dir())?;
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let known_hosts = dir.join("known_hosts");
    Ok(Target {
        name: name.to_string(),
        qemu_pid: st.qemu_pid,
        ssh,
        port,
        user: cfg.ssh.user.clone(),
        identity,
        known_hosts,
        connect_timeout: cfg.ssh.connect_timeout_s.max(1),
    })
}

impl Target {
    fn command(&self, remote: Option<&str>, batch: bool) -> Command {
        let mut c = Command::new(&self.ssh);
        let hosts = self
            .known_hosts
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%");
        c.env_remove("WSM_OSK")
            .arg("-i")
            .arg(&self.identity)
            .arg("-o")
            .arg("IdentitiesOnly=yes")
            .arg("-o")
            .arg("StrictHostKeyChecking=accept-new")
            .arg("-o")
            .arg(format!("UserKnownHostsFile=\"{hosts}\""))
            .arg("-o")
            .arg(format!("ConnectTimeout={}", self.connect_timeout))
            .arg("-o")
            .arg("LogLevel=ERROR")
            .arg("-o")
            .arg("ServerAliveInterval=5")
            .arg("-o")
            .arg("ServerAliveCountMax=3");
        if batch {
            c.arg("-T").arg("-o").arg("BatchMode=yes");
        }
        c.arg("-p")
            .arg(self.port.to_string())
            .arg("-l")
            .arg(&self.user)
            .arg("127.0.0.1");
        if let Some(r) = remote {
            c.arg(r);
        }
        c
    }

    fn run(&self, remote: &str, stdin_data: Option<&[u8]>) -> Result<Output> {
        let seconds = self.connect_timeout.clamp(30, 1800);
        capture_ssh(
            self.command(Some(remote), true),
            stdin_data,
            Duration::from_secs(seconds),
        )?
        .with_context(|| {
            format!(
                "SSH command timed out after {seconds}s on '{}'\n{}",
                self.name,
                ssh_hint(self)
            )
        })
    }
}

fn capture_ssh(command: Command, data: Option<&[u8]>, timeout: Duration) -> Result<Option<Output>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const MAX_OUTPUT: u64 = 128 * 1024 * 1024;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            let mut child = tokio::process::Command::from(command)
                .kill_on_drop(true)
                .stdin(if data.is_some() {
                    Stdio::piped()
                } else {
                    Stdio::null()
                })
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .context("cannot start ssh")?;
            let input = child.stdin.take();
            let output = child.stdout.take().context("SSH stdout unavailable")?;
            let mut errors = child.stderr.take().context("SSH stderr unavailable")?;
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            let send = async move {
                if let (Some(mut input), Some(data)) = (input, data) {
                    input.write_all(data).await?;
                }
                std::io::Result::Ok(())
            };
            let receive = async { output.take(MAX_OUTPUT + 1).read_to_end(&mut stdout).await };
            let diagnostics = async {
                (&mut errors).take(16384).read_to_end(&mut stderr).await?;
                tokio::io::copy(&mut errors, &mut tokio::io::sink()).await
            };
            let Ok((status, written, received, drained)) = tokio::time::timeout(timeout, async {
                tokio::join!(child.wait(), send, receive, diagnostics)
            })
            .await
            else {
                let _ = child.kill().await;
                return Ok(None);
            };
            let status = status?;
            if received? as u64 > MAX_OUTPUT {
                bail!("SSH response exceeds 128 MiB");
            }
            drained?;
            if status.success() {
                written.context("cannot write to ssh stdin")?;
            }
            Ok(Some(Output {
                status,
                stdout,
                stderr,
            }))
        })
}

fn ssh_hint(t: &Target) -> String {
    format!(
        "  hint: is '{}' running, finished booting, and is Remote Login enabled?\n        macOS: System Settings > General > Sharing > Remote Login\n        authorize the key inside the guest: {}.pub",
        t.name,
        t.identity.display()
    )
}

fn check_ok(t: &Target, out: &Output, action: &str) -> Result<()> {
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let err = err.trim();
    let mut msg = format!(
        "{action} failed on '{}' (ssh exit {})",
        t.name,
        out.status.code().unwrap_or(-1)
    );
    if !err.is_empty() {
        msg.push_str(&format!(": {err}"));
    }
    if out.status.code() == Some(255) {
        msg.push('\n');
        msg.push_str(&ssh_hint(t));
    }
    bail!("{msg}")
}

/// Build a hardened non-interactive SSH command targeting a running VM.
/// Reuses the same key, known_hosts, timeout and keepalive policy as `wsm-linux ssh`.
pub fn batch_ssh_command(cfg: &Config, name: &str, remote: &str) -> Result<Command> {
    let t = resolve_target(cfg, name)?;
    Ok(t.command(Some(remote), true))
}

pub fn cmd_ssh(ctx: &Ctx, cfg: &Config, name: &str, command: &[String]) -> Result<i32> {
    let t = resolve_target(cfg, name)?;
    if command.is_empty() {
        let mut cmd = t.command(None, false);
        let status = cmd.status().context("cannot start ssh")?;
        let code = status.code().unwrap_or(255);
        if code == 255 {
            eprintln!("hayate: ssh to '{name}' failed");
            eprintln!("{}", ssh_hint(&t));
        }
        return Ok(code);
    }
    let remote = command
        .iter()
        .map(|a| util::shell_quote(a))
        .collect::<Vec<_>>()
        .join(" ");
    let mut cmd = t.command(Some(&remote), true);
    let status = cmd.status().context("cannot start ssh")?;
    let code = status.code().unwrap_or(255);
    if code == 255 {
        eprintln!("hayate: remote command on '{name}' failed");
        eprintln!("{}", ssh_hint(&t));
    }
    if ctx.json {
        util::print_json(&json!({ "name": name, "exit": code }))?;
    }
    Ok(code)
}

pub fn list_guest_apps(cfg: &Config, name: &str, user_only: bool) -> Result<Vec<String>> {
    let target = resolve_target(cfg, name)?;
    let extra = if user_only {
        ""
    } else {
        " /System/Applications /System/Applications/Utilities"
    };
    let remote = format!(
        r#"for dir in /Applications "$HOME/Applications"{extra}; do [ -d "$dir" ] || continue; find "$dir" -maxdepth 1 -name '*.app' -print0 || exit 1; done"#
    );
    let out = target.run(&remote, None)?;
    check_ok(&target, &out, "listing applications")?;
    Ok(parse_apps(&out.stdout))
}

fn parse_apps(output: &[u8]) -> Vec<String> {
    let mut apps: Vec<_> = output
        .split(|byte| *byte == 0)
        .filter_map(|path| {
            std::str::from_utf8(path)
                .ok()?
                .rsplit('/')
                .next()?
                .strip_suffix(".app")
        })
        .filter(|name| !name.trim().is_empty() && !name.chars().any(char::is_control))
        .map(str::to_owned)
        .collect();
    apps.sort_unstable();
    apps.dedup();
    apps
}

pub fn cmd_apps(
    ctx: &Ctx,
    cfg: &Config,
    name: &str,
    user_only: bool,
    search: Option<&str>,
) -> Result<i32> {
    let mut apps = list_guest_apps(cfg, name, user_only)?;
    if let Some(query) = search {
        let query = query.trim().to_lowercase();
        apps.retain(|app| app.to_lowercase().contains(&query));
    }
    if ctx.json {
        util::print_json(&json!({ "name": name, "apps": apps }))?;
    } else if apps.is_empty() {
        println!("no matching applications on '{name}'");
    } else {
        for app in apps {
            println!("{app}");
        }
    }
    Ok(0)
}

fn wait_for_login(target: &Target, seconds: u64) -> Result<()> {
    let dir = paths::vm_dir(&target.name);
    let check_guest = || -> Result<()> {
        let current = state::read_state(&dir).map_err(anyhow::Error::msg)?;
        if !current.is_some_and(|guest| {
            guest.qemu_pid == target.qemu_pid
                && guest.qemu_alive(&dir)
                && (guest.ssh_port == 0 || guest.ssh_port == i64::from(target.port))
        }) {
            bail!(
                "VM '{}' stopped or changed while waiting for SSH",
                target.name
            );
        }
        Ok(())
    };
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        check_guest()?;
        let mut probe = target.command(Some("true"), true);
        probe.env("LC_ALL", "C");
        let Some(out) = capture_ssh(
            probe,
            None,
            deadline.saturating_duration_since(Instant::now()),
        )?
        else {
            break;
        };
        if out.status.success() {
            return check_guest();
        }
        let reason = String::from_utf8_lossy(&out.stderr);
        if out.status.code() != Some(255)
            || reason.contains("Permission denied")
            || reason.contains("Host key verification failed")
            || reason.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
        {
            check_ok(target, &out, "checking SSH access")?;
        }
        std::thread::sleep(
            Duration::from_secs(1).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    bail!(
        "SSH did not become ready in {seconds}s\n{}",
        ssh_hint(target)
    )
}

pub fn cmd_open(
    ctx: &Ctx,
    cfg: &Config,
    name: &str,
    app: &[String],
    wait: Option<u64>,
    view: bool,
) -> Result<i32> {
    let app_name = app.join(" ");
    let app_name = app_name.trim();
    if app_name.is_empty() || app_name.chars().any(char::is_control) {
        bail!("application name must not be empty or contain control characters");
    }
    if wait.is_some() || view {
        ssh_client(cfg)?;
    }
    if view {
        memcmd::cmd_view(ctx, name, wait.is_some(), None)?;
    } else if wait.is_some() {
        vm::ensure_started(name)?;
    }
    let t = resolve_target(cfg, name)?;
    if let Some(seconds) = wait {
        wait_for_login(&t, seconds)?;
    }
    let remote = format!("open -a {}", util::shell_quote(app_name));
    let out = t.run(&remote, None)?;
    check_ok(&t, &out, &format!("opening '{app_name}'"))?;
    if ctx.json {
        util::print_json(&json!({ "name": name, "opened": app_name }))?;
    } else {
        println!("opened '{app_name}' on '{name}'");
        let stdout = String::from_utf8_lossy(&out.stdout);
        if !stdout.trim().is_empty() {
            println!("{}", stdout.trim());
        }
    }
    Ok(0)
}

pub fn cmd_clipboard(
    ctx: &Ctx,
    cfg: &Config,
    name: &str,
    action: ClipboardAction,
    text: Option<&str>,
) -> Result<i32> {
    let t = resolve_target(cfg, name)?;
    match action {
        ClipboardAction::Get => {
            let out = t.run("pbpaste", None)?;
            check_ok(&t, &out, "reading the guest clipboard")?;
            if ctx.json {
                util::print_json(&json!({
                    "name": name,
                    "text": String::from_utf8_lossy(&out.stdout),
                }))?;
            } else {
                let mut so = std::io::stdout();
                so.write_all(&out.stdout)
                    .context("cannot write clipboard to stdout")?;
                so.flush().ok();
            }
        }
        ClipboardAction::Set => {
            let data: Vec<u8> = match text {
                Some(t) => t.as_bytes().to_vec(),
                None => {
                    let mut buf = Vec::new();
                    std::io::stdin()
                        .read_to_end(&mut buf)
                        .context("cannot read clipboard data from stdin")?;
                    buf
                }
            };
            let out = t.run("pbcopy", Some(&data))?;
            check_ok(&t, &out, "setting the guest clipboard")?;
            if ctx.json {
                util::print_json(&json!({ "name": name, "copied_bytes": data.len() }))?;
            } else {
                println!("copied {} bytes to the clipboard of '{name}'", data.len());
            }
        }
        ClipboardAction::Pull => {
            let out = t.run("pbpaste", None)?;
            check_ok(&t, &out, "reading the guest clipboard")?;
            let wl_copy = hayate_setup::find_tool("wl-copy").ok_or_else(|| {
                anyhow!("wl-copy not found — install wl-clipboard for Wayland clipboard sync")
            })?;
            let mut child = Command::new(&wl_copy)
                .stdin(Stdio::piped())
                .spawn()
                .with_context(|| format!("cannot start {}", wl_copy.display()))?;
            if let Some(mut sin) = child.stdin.take() {
                sin.write_all(&out.stdout)
                    .context("cannot write guest clipboard to wl-copy")?;
            }
            let status = child.wait().context("failed waiting for wl-copy")?;
            if !status.success() {
                bail!("wl-copy failed (exit {})", status.code().unwrap_or(-1));
            }
            if ctx.json {
                util::print_json(&json!({ "name": name, "pulled_bytes": out.stdout.len() }))?;
            } else {
                println!(
                    "pulled {} bytes from '{name}' clipboard into Wayland clipboard",
                    out.stdout.len()
                );
            }
        }
        ClipboardAction::Push => {
            let wl_paste = hayate_setup::find_tool("wl-paste").ok_or_else(|| {
                anyhow!("wl-paste not found — install wl-clipboard for Wayland clipboard sync")
            })?;
            let paste_out = Command::new(&wl_paste)
                .arg("--no-newline")
                .output()
                .with_context(|| format!("cannot run {}", wl_paste.display()))?;
            if !paste_out.status.success() {
                bail!(
                    "wl-paste failed (exit {}): {}",
                    paste_out.status.code().unwrap_or(-1),
                    String::from_utf8_lossy(&paste_out.stderr).trim()
                );
            }
            let out = t.run("pbcopy", Some(&paste_out.stdout))?;
            check_ok(&t, &out, "setting the guest clipboard")?;
            if ctx.json {
                util::print_json(&json!({ "name": name, "pushed_bytes": paste_out.stdout.len() }))?;
            } else {
                println!(
                    "pushed {} bytes from Wayland clipboard into '{name}'",
                    paste_out.stdout.len()
                );
            }
        }
    }
    Ok(0)
}

pub fn cmd_screenshot(ctx: &Ctx, cfg: &Config, name: &str, out_path: &Path) -> Result<i32> {
    let t = resolve_target(cfg, name)?;
    let remote = "umask 077; f=/tmp/hayate-shot-$$.png; rm -f \"$f\"; screencapture -x -t png \"$f\" >/dev/null 2>&1; rc=$?; if [ \"$rc\" -eq 0 ] && [ -s \"$f\" ]; then cat \"$f\"; fi; rm -f \"$f\"; exit \"$rc\"";
    let out = t.run(remote, None)?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!(
            "screencapture failed on '{}' (exit {}): {}\n  ensure the VM is awake and sshd has Screen Recording permission (System Settings > Privacy & Security > Screen Recording / Full Disk Access)",
            t.name,
            out.status.code().unwrap_or(-1),
            err.trim()
        );
    }
    if out.stdout.len() < PNG_MAGIC.len() || out.stdout[..PNG_MAGIC.len()] != PNG_MAGIC {
        bail!(
            "screencapture on '{}' returned {} bytes that are not a PNG (screen may be locked, or sshd lacks Screen Recording permission)",
            t.name,
            out.stdout.len()
        );
    }
    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
    }
    util::publish_file(out_path, true, |tmp| Ok(fs::write(tmp, &out.stdout)?))
        .with_context(|| format!("cannot write {}", out_path.display()))?;
    let abs = fs::canonicalize(out_path).unwrap_or_else(|_| out_path.to_path_buf());
    if ctx.json {
        util::print_json(&json!({
            "name": name,
            "path": abs,
            "bytes": out.stdout.len(),
            "width": png_dimensions(&out.stdout).map(|d| d.0),
            "height": png_dimensions(&out.stdout).map(|d| d.1),
        }))?;
    } else {
        println!(
            "screenshot of '{name}' saved to {} ({})",
            abs.display(),
            util::human_bytes(out.stdout.len() as u64)
        );
    }
    Ok(0)
}

/// Read PNG width/height from the IHDR chunk, if present.
fn png_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    if data.len() < 24 || data[..8] != PNG_MAGIC || &data[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([data[16], data[17], data[18], data[19]]);
    let h = u32::from_be_bytes([data[20], data[21], data[22], data[23]]);
    Some((w, h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_deadline_covers_blocked_io_and_inherited_pipes() {
        for remote in ["exec sleep 2", "sleep 2 &"] {
            let mut command = Command::new("sh");
            command.args(["-c", remote]);
            let result = capture_ssh(
                command,
                Some(&vec![0; 2_000_000]),
                Duration::from_millis(100),
            );
            assert!(result.unwrap().is_none());
        }
    }

    #[test]
    fn ssh_drains_large_diagnostics_while_sending_input() {
        let mut command = Command::new("sh");
        command.args(["-c", "head -c 2000000 /dev/zero >&2; cat"]);
        let input = vec![17; 2_000_000];
        let out = capture_ssh(command, Some(&input), Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(out.stderr.len(), 16384);
        assert_eq!(out.stdout, input);
    }

    #[test]
    fn application_list_keeps_unicode_and_rejects_control_characters() {
        let apps = parse_apps("/Applications/Карты.app\0/System/Applications/Utilities/Terminal.app\0/X/Карты.app\0/X/a\nName=b.app\0".as_bytes());
        assert_eq!(apps, ["Terminal", "Карты"]);
    }

    #[test]
    fn png_dimensions_reads_ihdr() {
        let mut png = Vec::new();
        png.extend_from_slice(&PNG_MAGIC);
        png.extend_from_slice(&[0, 0, 0, 13]);
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&1920u32.to_be_bytes());
        png.extend_from_slice(&1080u32.to_be_bytes());
        assert_eq!(png_dimensions(&png), Some((1920, 1080)));
        assert_eq!(png_dimensions(b"not a png"), None);
    }
}
