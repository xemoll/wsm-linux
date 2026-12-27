//! Typed wrappers around the C++ `hayate-engine` executable.

use serde_json::Value;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

#[derive(Debug)]
pub enum EngineError {
    NotFound,
    Io(std::io::Error),
    Failed { code: i32, stderr: String },
    Json(String),
    Missing(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::NotFound => write!(
                f,
                "hayate-engine was not found (set HAYATE_ENGINE or install it next to hayate)"
            ),
            EngineError::Io(e) => write!(f, "failed to run hayate-engine: {e}"),
            EngineError::Failed { code, stderr } => {
                write!(f, "hayate-engine failed (exit {code}): {}", stderr.trim())
            }
            EngineError::Json(e) => write!(f, "invalid JSON from hayate-engine: {e}"),
            EngineError::Missing(e) => write!(f, "unexpected hayate-engine output: {e}"),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<std::io::Error> for EngineError {
    fn from(e: std::io::Error) -> Self {
        EngineError::Io(e)
    }
}

pub fn engine_bin_or_err() -> Result<PathBuf, EngineError> {
    crate::paths::engine_bin().ok_or(EngineError::NotFound)
}

pub fn run_engine(args: &[String]) -> Result<Output, EngineError> {
    let bin = engine_bin_or_err()?;
    Command::new(bin)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(EngineError::Io)
}

fn run_json(args: &[String]) -> Result<Value, EngineError> {
    let out = run_engine(args)?;
    if !out.status.success() {
        return Err(EngineError::Failed {
            code: out.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        });
    }
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&text).map_err(|e| {
        EngineError::Json(format!(
            "{e}: {}",
            text.chars().take(200).collect::<String>()
        ))
    })
}

pub fn probe() -> Result<Value, EngineError> {
    run_json(&["probe".into()])
}

pub fn bench(iterations: Option<u32>) -> Result<Value, EngineError> {
    let mut args = vec!["bench".to_string()];
    if let Some(n) = iterations {
        args.push("--iterations".into());
        args.push(n.to_string());
    }
    run_json(&args)
}

#[derive(Debug, Clone, Default)]
pub struct PlanOptions {
    pub name: String,
    pub profile: Option<String>,
    pub cpus: Option<i64>,
    pub memory_mib: Option<i64>,
    pub install: bool,
    pub vm_dir: PathBuf,
    pub disk: PathBuf,
    pub opencore: PathBuf,
    pub ovmf_code: PathBuf,
    pub ovmf_vars: PathBuf,
    pub base_system: Option<PathBuf>,
    pub qemu_bin: Option<String>,
    pub gpu: Option<String>,
    pub resolution: Option<String>,
    pub vnc: Option<String>,
    pub ssh_port: Option<u16>,
    /// None = engine default (auto); Some(0) off; Some(1) on.
    pub audio: Option<i64>,
    pub audio_backend: Option<String>,
    pub audio_device: Option<String>,
    pub display: Option<String>,
    pub keymap: Option<String>,
    pub mouse: Option<String>,
    /// None = engine default (auto); Some(0) off; Some(1) force.
    pub hugepages: Option<i64>,
    pub cache: Option<String>,
    pub aio: Option<String>,
    pub disk_bus: Option<String>,
    pub cpu_model: Option<String>,
    pub osk: Option<String>,
    pub extra_args: Vec<String>,
}

impl PlanOptions {
    fn push_path(args: &mut Vec<String>, flag: &str, p: &Path) {
        if !p.as_os_str().is_empty() {
            args.push(flag.into());
            args.push(p.to_string_lossy().into_owned());
        }
    }

    fn push_str(args: &mut Vec<String>, flag: &str, v: &Option<String>) {
        if let Some(v) = v {
            args.push(flag.into());
            args.push(v.clone());
        }
    }

    pub fn to_args(&self) -> Vec<String> {
        let mut a: Vec<String> = vec!["plan".into()];
        a.push("--name".into());
        a.push(self.name.clone());
        Self::push_str(&mut a, "--profile", &self.profile);
        if let Some(c) = self.cpus {
            if c > 0 {
                a.push("--cpus".into());
                a.push(c.to_string());
            }
        }
        if let Some(m) = self.memory_mib {
            if m > 0 {
                a.push("--memory".into());
                a.push(m.to_string());
            }
        }
        if self.install {
            a.push("--install".into());
        }
        Self::push_path(&mut a, "--vm-dir", &self.vm_dir);
        Self::push_path(&mut a, "--disk", &self.disk);
        Self::push_path(&mut a, "--opencore", &self.opencore);
        Self::push_path(&mut a, "--ovmf-code", &self.ovmf_code);
        Self::push_path(&mut a, "--ovmf-vars", &self.ovmf_vars);
        if let Some(b) = &self.base_system {
            Self::push_path(&mut a, "--base-system", b);
        }
        Self::push_str(&mut a, "--qemu-bin", &self.qemu_bin);
        Self::push_str(&mut a, "--gpu", &self.gpu);
        Self::push_str(&mut a, "--resolution", &self.resolution);
        Self::push_str(&mut a, "--vnc", &self.vnc);
        if let Some(p) = self.ssh_port {
            a.push("--ssh-port".into());
            a.push(p.to_string());
        }
        match self.audio {
            Some(0) => a.push("--audio-off".into()),
            Some(1) => a.push("--audio-on".into()),
            _ => {}
        }
        Self::push_str(&mut a, "--audio-backend", &self.audio_backend);
        Self::push_str(&mut a, "--audio-device", &self.audio_device);
        Self::push_str(&mut a, "--display", &self.display);
        if let Some(k) = &self.keymap {
            if !k.is_empty() {
                a.push("--keymap".into());
                a.push(k.clone());
            }
        }
        Self::push_str(&mut a, "--mouse", &self.mouse);
        match self.hugepages {
            Some(0) => a.push("--no-hugepages".into()),
            Some(1) => a.push("--hugepages".into()),
            _ => {}
        }
        Self::push_str(&mut a, "--cache", &self.cache);
        Self::push_str(&mut a, "--aio", &self.aio);
        Self::push_str(&mut a, "--disk-bus", &self.disk_bus);
        Self::push_str(&mut a, "--cpu-model", &self.cpu_model);
        Self::push_str(&mut a, "--osk", &self.osk);
        for e in &self.extra_args {
            a.push("--extra-arg".into());
            a.push(e.clone());
        }
        a
    }
}

pub fn plan(opts: &PlanOptions) -> Result<Value, EngineError> {
    run_json(&opts.to_args())
}

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    pub plan_file: PathBuf,
    pub state_file: Option<PathBuf>,
    pub events_file: Option<PathBuf>,
    pub affinity: Option<String>,
    pub qemu_log: Option<PathBuf>,
    /// When set, stdout/stderr are redirected to this file instead of inherited.
    pub output_log: Option<PathBuf>,
}

pub fn run_engine_foreground(opts: &RunOptions) -> Result<std::process::ExitStatus, EngineError> {
    let bin = engine_bin_or_err()?;
    let mut cmd = Command::new(bin);
    cmd.arg("run").arg("--plan").arg(&opts.plan_file);
    if let Some(s) = &opts.state_file {
        cmd.arg("--state").arg(s);
    }
    if let Some(e) = &opts.events_file {
        cmd.arg("--events").arg(e);
    }
    if let Some(a) = &opts.affinity {
        cmd.arg("--affinity").arg(a);
    }
    if let Some(q) = &opts.qemu_log {
        cmd.arg("--qemu-log").arg(q);
    }
    if let Some(log) = &opts.output_log {
        if let Some(parent) = log.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)?;
        let err = file.try_clone()?;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::from(file))
            .stderr(Stdio::from(err));
    }
    cmd.status().map_err(EngineError::Io)
}

pub fn qmp(socket: &Path, command: &str, timeout_ms: Option<u64>) -> Result<Value, EngineError> {
    qmp_with_args(socket, command, &[], timeout_ms)
}

pub fn qmp_with_args(
    socket: &Path,
    command: &str,
    extra: &[&str],
    timeout_ms: Option<u64>,
) -> Result<Value, EngineError> {
    let mut args: Vec<String> = vec![
        "qmp".into(),
        "--socket".into(),
        socket.to_string_lossy().into_owned(),
    ];
    if let Some(t) = timeout_ms {
        args.push("--timeout".into());
        args.push(t.to_string());
    }
    args.push(command.into());
    for e in extra {
        args.push((*e).to_string());
    }
    run_json(&args)
}

pub fn memopt(pid: Option<u32>) -> Result<Value, EngineError> {
    let mut args: Vec<String> = vec!["memopt".into()];
    if let Some(p) = pid {
        args.push("--pid".into());
        args.push(p.to_string());
    }
    run_json(&args)
}

pub fn latency() -> Result<Value, EngineError> {
    run_json(&["latency".into()])
}

/// Host probe and latency analysis collected in a single engine invocation.
#[derive(Debug, Clone)]
pub struct HostSnapshot {
    pub host: Value,
    pub latency: Value,
}

/// Split the JSON object returned by `hayate-engine snapshot`.
///
/// Returns `None` for malformed documents so callers can fall back to the
/// separate `probe` and `latency` commands (older engines, partial output).
pub fn split_snapshot(value: &Value) -> Option<HostSnapshot> {
    let obj = value.as_object()?;
    let host = obj.get("host")?;
    let latency = obj.get("latency")?;
    if !host.is_object() || !latency.is_object() {
        return None;
    }
    Some(HostSnapshot {
        host: host.clone(),
        latency: latency.clone(),
    })
}

/// Query host details and latency analysis with one process spawn.
///
/// The engine's `snapshot` command runs `probe_host()` once and feeds the
/// result to `analyze_latency_with_host()`. If the engine does not support it
/// we transparently fall back to the two legacy commands.
pub fn snapshot() -> Result<HostSnapshot, EngineError> {
    if let Ok(value) = run_json(&["snapshot".into()]) {
        if let Some(snap) = split_snapshot(&value) {
            return Ok(snap);
        }
    }
    Ok(HostSnapshot {
        host: probe()?,
        latency: latency()?,
    })
}

/// Extract the `errors` array from a plan document as plain strings.
pub fn plan_errors(plan: &Value) -> Vec<String> {
    plan.get("errors")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|x| {
                    x.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| x.to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn plan_warnings(plan: &Value) -> Vec<String> {
    plan.get("warnings")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|x| {
                    x.as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| x.to_string())
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Convert a possibly non-UTF8 string into a lossy String (helper for callers
/// passing arbitrary arguments).
pub fn lossy(s: OsString) -> String {
    s.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_args_cover_all_fields() {
        let o = PlanOptions {
            name: "demo".into(),
            profile: Some("hayate".into()),
            cpus: Some(4),
            memory_mib: Some(6144),
            install: true,
            vm_dir: "/v".into(),
            disk: "/d.qcow2".into(),
            opencore: "/oc.qcow2".into(),
            ovmf_code: "/code.fd".into(),
            ovmf_vars: "/vars.fd".into(),
            base_system: Some("/base.img".into()),
            qemu_bin: Some("/usr/bin/qemu-system-x86_64".into()),
            gpu: Some("vmware-svga".into()),
            resolution: Some("1920x1080".into()),
            vnc: Some(String::new()),
            ssh_port: Some(2223),
            audio: Some(1),
            audio_backend: Some("pipewire".into()),
            audio_device: Some("usb-audio".into()),
            display: Some("gtk".into()),
            keymap: Some("en-us".into()),
            mouse: Some("both".into()),
            hugepages: Some(0),
            cache: Some("none".into()),
            aio: Some("io_uring".into()),
            disk_bus: Some("virtio".into()),
            cpu_model: Some("macos".into()),
            osk: None,
            extra_args: vec!["-device".into(), "virtio-rng-pci".into()],
        };
        let a = o.to_args();
        assert_eq!(a[0], "plan");
        for (flag, val) in [
            ("--name", "demo"),
            ("--profile", "hayate"),
            ("--cpus", "4"),
            ("--memory", "6144"),
            ("--vm-dir", "/v"),
            ("--disk", "/d.qcow2"),
            ("--opencore", "/oc.qcow2"),
            ("--ovmf-code", "/code.fd"),
            ("--ovmf-vars", "/vars.fd"),
            ("--base-system", "/base.img"),
            ("--qemu-bin", "/usr/bin/qemu-system-x86_64"),
            ("--gpu", "vmware-svga"),
            ("--vnc", ""),
            ("--ssh-port", "2223"),
            ("--cache", "none"),
            ("--aio", "io_uring"),
            ("--disk-bus", "virtio"),
            ("--cpu-model", "macos"),
        ] {
            let i = a
                .iter()
                .position(|x| x == flag)
                .unwrap_or_else(|| panic!("missing {flag}"));
            assert_eq!(a[i + 1], val, "{flag}");
        }
        assert!(a.contains(&"--install".to_string()));
        assert!(a.contains(&"--audio-on".to_string()));
        assert!(a.contains(&"--no-hugepages".to_string()));
        let n = a.iter().filter(|x| *x == "--extra-arg").count();
        assert_eq!(n, 2);
        assert!(!a.contains(&"--osk".to_string()));
    }

    #[test]
    fn auto_values_are_omitted() {
        let o = PlanOptions {
            name: "x".into(),
            cpus: Some(0),
            memory_mib: Some(0),
            audio: Some(-1),
            hugepages: Some(-1),
            ..Default::default()
        };
        let a = o.to_args();
        assert!(!a.contains(&"--cpus".to_string()));
        assert!(!a.contains(&"--memory".to_string()));
        assert!(!a.contains(&"--audio-off".to_string()));
        assert!(!a.contains(&"--hugepages".to_string()));
        // Explicit empty VNC string is preserved: it disables the console.
        let o2 = PlanOptions {
            vnc: Some(String::new()),
            ..o
        };
        assert!(o2.to_args().iter().any(|x| x == "--vnc"));
    }

    #[test]
    fn split_snapshot_accepts_valid_and_rejects_malformed() {
        let good = serde_json::json!({
            "host": {"cpu_model": "Test CPU", "cpu": {"cores": 8}},
            "latency": {"jitter_score": 93, "grade": "A"},
        });
        let snap = split_snapshot(&good).expect("valid snapshot");
        assert_eq!(snap.host["cpu_model"], "Test CPU");
        assert_eq!(snap.latency["jitter_score"], 93);

        for bad in [
            serde_json::json!(null),
            serde_json::json!([]),
            serde_json::json!({"host": {}}),
            serde_json::json!({"latency": {}}),
            serde_json::json!({"host": {}, "latency": "nope"}),
            serde_json::json!({"host": 1, "latency": {}}),
        ] {
            assert!(split_snapshot(&bad).is_none(), "accepted {bad}");
        }
    }
}
