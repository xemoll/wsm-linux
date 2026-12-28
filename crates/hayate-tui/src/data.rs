//! Read-only data collection for the dashboard.
//!
//! All filesystem and engine queries live here, while parsing/formatting is
//! split into pure helpers that the unit tests exercise directly.

use crate::charts::HostSample;
use crate::model::{compare_names, EventScope, LogKind};
use hayate_proto::engine;
use hayate_proto::state::{self, VmSummary};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Maximum lines shown for logs/events by default.
pub const DEFAULT_TAIL_LINES: usize = 400;
/// Files larger than this are tailed instead of read in full.
const TAIL_READ_LIMIT: u64 = 512 * 1024;

/// Host-wide summary shown in the header.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostSnapshot {
    pub jitter_score: Option<i64>,
    pub grade: Option<String>,
    pub available_kib: Option<u64>,
    pub total_kib: Option<u64>,
    pub ksm_running: bool,
    pub hugepages_free: Option<u64>,
    pub hugepages_total: Option<u64>,
    pub xfer_files: usize,
    pub load_avg: Option<f64>,
}

impl HostSnapshot {
    /// Build the snapshot from the JSON returned by `hayate-engine latency`
    /// and `hayate-engine memopt`, plus a transfer file count.
    pub fn from_values(latency: Option<&Value>, memopt: Option<&Value>, xfer_files: usize) -> Self {
        let mut snap = HostSnapshot {
            xfer_files,
            ..HostSnapshot::default()
        };
        if let Some(lat) = latency {
            snap.jitter_score = lat.get("jitter_score").and_then(|v| v.as_i64());
            snap.grade = lat
                .get("grade")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            snap.load_avg = lat.get("load_avg").and_then(|v| v.as_f64());
        }
        if let Some(mem) = memopt {
            snap.available_kib = mem
                .pointer("/memory/available_kib")
                .and_then(|v| v.as_u64());
            snap.total_kib = mem.pointer("/memory/total_kib").and_then(|v| v.as_u64());
            snap.ksm_running = mem
                .pointer("/ksm/running")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            snap.hugepages_free = mem
                .pointer("/hugepages/2m_free")
                .or_else(|| mem.pointer("/memory/hugepages_2m_free"))
                .and_then(Value::as_u64);
            snap.hugepages_total = mem
                .pointer("/hugepages/2m_total")
                .or_else(|| mem.pointer("/memory/hugepages_2m_total"))
                .and_then(Value::as_u64);
        }
        snap
    }

    /// Compact one-line header text.
    pub fn summary_line(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if let Some(score) = self.jitter_score {
            let grade = self.grade.as_deref().unwrap_or("?");
            parts.push(format!("jitter {score}/100 ({grade})"));
        }
        if let (Some(avail), Some(total)) = (self.available_kib, self.total_kib) {
            let hp = match (self.hugepages_free, self.hugepages_total) {
                (Some(free), Some(tot)) => format!(" · HP {free}/{tot}"),
                _ => String::new(),
            };
            parts.push(format!(
                "RAM {}/{} GiB · KSM {}{hp}",
                avail / (1024 * 1024),
                total / (1024 * 1024),
                if self.ksm_running { "on" } else { "off" }
            ));
        }
        parts.push(format!("Transfer: {} files", self.xfer_files));
        parts.join(" · ")
    }

    /// Convert to a chart sample when memory numbers are known.
    pub fn to_sample(&self) -> Option<HostSample> {
        let avail = self.available_kib? as f64 / (1024.0 * 1024.0);
        let total = self.total_kib? as f64 / (1024.0 * 1024.0);
        if total <= 0.0 {
            return None;
        }
        Some(HostSample {
            available_gib: avail,
            total_gib: total,
            jitter_score: self.jitter_score.unwrap_or(0) as f64,
            ksm: self.ksm_running,
        })
    }
}

/// Isolated overrides so the dashboard can be pointed at a custom data
/// directory (used by tests and `HAYATE_DATA_DIR`).
#[derive(Debug, Clone)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub vms_dir: PathBuf,
}

impl Paths {
    /// Default paths from the environment (`HAYATE_DATA_DIR`, XDG).
    pub fn from_env() -> Self {
        let data_dir = hayate_proto::paths::data_dir();
        let vms_dir = hayate_proto::paths::vms_dir();
        Self { data_dir, vms_dir }
    }

    /// Explicit paths rooted at a single data directory.
    pub fn rooted(data_dir: impl Into<PathBuf>) -> Self {
        let data_dir = data_dir.into();
        let vms_dir = data_dir.join("vms");
        Self { data_dir, vms_dir }
    }

    /// Directory of a named VM.
    pub fn vm_dir(&self, name: &str) -> PathBuf {
        self.vms_dir.join(name)
    }
}

/// Count regular files in the transfer folder.
pub fn count_transfer_files(data_dir: &Path) -> usize {
    fs::read_dir(data_dir.join("transfer"))
        .map(|rd| {
            rd.flatten()
                .filter(|entry| {
                    !entry
                        .file_name()
                        .as_encoded_bytes()
                        .starts_with(b".wsm.part-")
                        && entry.file_type().is_ok_and(|kind| kind.is_file())
                })
                .count()
        })
        .unwrap_or(0)
}

/// Collect the current host snapshot.
pub fn host_snapshot(data_dir: &Path) -> HostSnapshot {
    host_snapshot_with_count(count_transfer_files(data_dir))
}

pub(crate) fn host_snapshot_with_count(files: usize) -> HostSnapshot {
    let latency = engine::dashboard().ok();
    if let Some(snapshot) = latency
        .as_ref()
        .filter(|report| report["memory"].is_object())
    {
        return HostSnapshot::from_values(Some(snapshot), Some(snapshot), files);
    }
    let memopt = engine::memopt(None).ok();
    HostSnapshot::from_values(latency.as_ref(), memopt.as_ref(), files)
}

/// One parsed line from a VM's `events.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRecord {
    pub vm: String,
    pub ts: i64,
    pub event: String,
    pub detail: String,
    pub raw: String,
}

/// Format a unix timestamp as local `HH:MM:SS`.
pub fn format_clock(ts: i64) -> String {
    if ts <= 0 {
        return "--:--:--".to_string();
    }
    let t = ts as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::localtime_r(&t, &mut tm) };
    if ok.is_null() {
        return format!("@{ts}");
    }
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// Summarise the scalar fields of an event payload for the event list.
pub fn summarize_event(value: &Value) -> String {
    let Some(obj) = value.as_object() else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    for key in [
        "pid",
        "code",
        "signal",
        "reason",
        "pinned_vcpu_threads",
        "qmp_ready",
        "tid",
        "cpu",
        "thread",
        "errno",
        "message",
    ] {
        if let Some(v) = obj.get(key) {
            let text = match v {
                Value::String(s) => s.clone(),
                Value::Bool(b) => b.to_string(),
                Value::Number(n) => n.to_string(),
                _ => continue,
            };
            parts.push(format!("{key}={text}"));
        }
    }
    if let Some(argv) = obj.get("argv").and_then(|v| v.as_array()) {
        parts.push(format!("argv={} args", argv.len()));
    }
    parts.join(" ")
}

/// Parse one line of `events.jsonl`; malformed lines become `None`.
pub fn parse_event_line(vm: &str, line: &str) -> Option<EventRecord> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let value: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(_) => {
            return Some(EventRecord {
                vm: vm.to_string(),
                ts: 0,
                event: "raw".to_string(),
                detail: line.chars().take(120).collect(),
                raw: line.to_string(),
            })
        }
    };
    let ts = value.get("ts").and_then(|v| v.as_i64()).unwrap_or(0);
    let event = value
        .get("event")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_string();
    let detail = summarize_event(&value);
    Some(EventRecord {
        vm: vm.to_string(),
        ts,
        event,
        detail,
        raw: line.to_string(),
    })
}

/// Read the last `max_lines` lines of a text file.
///
/// Large files are read from a bounded window at the end so the TUI never
/// loads multi-megabyte serial logs into memory. A missing file yields an
/// empty vector.
pub fn read_tail(path: &Path, max_lines: usize) -> Result<Vec<String>, String> {
    if max_lines == 0 {
        return Ok(Vec::new());
    }
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("cannot open {}: {e}", path.display())),
    };
    hayate_proto::events::read_tail(file, path, max_lines, TAIL_READ_LIMIT)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct FileStamp {
    device: u64,
    inode: u64,
    size: u64,
    changed: (i64, i64),
}

pub(crate) fn file_stamp(path: &Path) -> Option<FileStamp> {
    let meta = path.metadata().ok()?;
    meta.is_file().then(|| FileStamp {
        device: meta.dev(),
        inode: meta.ino(),
        size: meta.len(),
        changed: (meta.ctime(), meta.ctime_nsec()),
    })
}

#[derive(Default)]
pub(crate) struct VmCache {
    entries: BTreeMap<PathBuf, ([Option<FileStamp>; 2], VmSummary)>,
    initialized: bool,
}

impl VmCache {
    pub fn scan(&mut self, root: &Path) -> Option<Vec<VmSummary>> {
        let mut previous = std::mem::take(&mut self.entries);
        let mut changed = !self.initialized;
        self.initialized = true;
        for dir in state::vm_dirs(root) {
            let stamps = [
                file_stamp(&dir.join("vm-state.json")),
                file_stamp(&dir.join("plan.json")),
            ];
            let old = previous.remove(&dir);
            let was_present = old.is_some();
            if let Some(entry) = old.filter(|(saved, vm)| {
                *saved == stamps
                    && vm.state_present == stamps[0].is_some()
                    && matches!(
                        vm.stored_status.as_str(),
                        "stopped" | "unstarted" | "crashed"
                    )
            }) {
                self.entries.insert(dir, entry);
            } else if let Some(vm) = state::summarize_vm(&dir) {
                changed = true;
                self.entries.insert(dir, (stamps, vm));
            } else {
                changed |= was_present;
            }
        }
        (changed || !previous.is_empty())
            .then(|| self.entries.values().map(|(_, vm)| vm.clone()).collect())
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct EventFiles(BTreeMap<String, FileStamp>);

impl EventFiles {
    pub fn scan(paths: &Paths) -> Self {
        let mut files = BTreeMap::new();
        for dir in state::vm_dirs(&paths.vms_dir) {
            if let Some(stamp) = file_stamp(&dir.join("events.jsonl")) {
                files.insert(
                    dir.file_name().unwrap().to_string_lossy().into_owned(),
                    stamp,
                );
            }
        }
        Self(files)
    }

    pub fn read(
        &mut self,
        paths: &Paths,
        limit: usize,
        previous: Option<(&Self, &[EventRecord])>,
    ) -> Vec<EventRecord> {
        fn order(event: &EventRecord) -> (i64, &str) {
            (event.ts, &event.vm)
        }
        let mut out = Vec::new();
        if let Some((old, rows)) = previous {
            out.extend(
                rows.iter()
                    .filter(|row| self.0.get(&row.vm) == old.0.get(&row.vm))
                    .cloned(),
            );
        }
        self.0.retain(|name, stamp| {
            if previous.is_some_and(|(old, _)| old.0.get(name) == Some(stamp)) {
                return true;
            }
            let file = paths.vm_dir(name).join("events.jsonl");
            let Ok(lines) = read_tail(&file, limit.max(50)) else {
                return false;
            };
            out.extend(lines.iter().filter_map(|line| parse_event_line(name, line)));
            out.sort_by(|left, right| order(left).cmp(&order(right)));
            out.drain(..out.len().saturating_sub(limit));
            true
        });
        if let Some((_, rows)) = previous {
            if rows.len() == limit
                && (out.len() < limit || out.first().map(order) < rows.first().map(order))
            {
                return self.read(paths, limit, None);
            }
        }
        out
    }
}

/// Load parsed events for one VM, or for every VM sorted by timestamp.
pub fn load_events(
    paths: &Paths,
    scope: EventScope,
    selected: Option<&str>,
    max_lines: usize,
) -> Vec<EventRecord> {
    let mut out: Vec<EventRecord> = Vec::new();
    match scope {
        EventScope::Selected => {
            let Some(name) = selected else {
                return out;
            };
            let file = paths.vm_dir(name).join("events.jsonl");
            if let Ok(lines) = read_tail(&file, max_lines) {
                for line in lines {
                    if let Some(ev) = parse_event_line(name, &line) {
                        out.push(ev);
                    }
                }
            }
        }
        EventScope::All => return EventFiles::scan(paths).read(paths, max_lines, None),
    }
    out
}

/// Loaded log pane contents.
#[derive(Debug, Clone, Default)]
pub struct LogView {
    pub lines: Vec<String>,
    pub error: Option<String>,
    pub path: PathBuf,
}

/// Load one log kind for a VM.
pub fn load_log(paths: &Paths, vm: &str, kind: LogKind, max_lines: usize) -> LogView {
    let path = paths.vm_dir(vm).join(kind.file_name());
    match read_tail(&path, max_lines) {
        Ok(lines) => LogView {
            lines,
            error: None,
            path,
        },
        Err(e) => LogView {
            lines: Vec::new(),
            error: Some(e),
            path,
        },
    }
}

/// A file in the shared transfer folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareFile {
    pub name: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

pub(crate) struct ShareWatch {
    events: fs::File,
    started: Instant,
}

impl ShareWatch {
    pub fn new(data_dir: &Path) -> Option<Self> {
        let dir = data_dir.join("transfer");
        let path = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).ok()?;
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        let events = unsafe { fs::File::from_raw_fd(fd) };
        let mask = libc::IN_ONLYDIR
            | libc::IN_ONESHOT
            | libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVE
            | libc::IN_CLOSE_WRITE
            | libc::IN_ATTRIB
            | libc::IN_DELETE_SELF
            | libc::IN_MOVE_SELF;
        let watch = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) };
        (watch >= 0).then(|| Self {
            events,
            started: Instant::now(),
        })
    }

    pub fn unchanged(&mut self) -> bool {
        self.started.elapsed() < Duration::from_secs(30)
            && matches!(self.events.read(&mut [0; 512]), Err(err) if err.kind() == std::io::ErrorKind::WouldBlock)
    }
}

/// List regular files in `<data_dir>/transfer`, sorted by name.
pub fn list_share_files(data_dir: &Path) -> Vec<ShareFile> {
    let mut files: Vec<ShareFile> = Vec::new();
    let Ok(rd) = fs::read_dir(data_dir.join("transfer")) else {
        return files;
    };
    for entry in rd.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with(".wsm.part-") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        files.push(ShareFile {
            name,
            size: meta.len(),
            modified: meta.modified().ok(),
        });
    }
    files.sort_unstable_by(|left, right| compare_names(&left.name, &right.name));
    files
}

/// Format a modification time relative to now (`just now`, `5m ago`, `2h ago`).
pub fn format_age(modified: Option<SystemTime>, now: SystemTime) -> String {
    let Some(mtime) = modified else {
        return "-".to_string();
    };
    let age = now
        .duration_since(mtime)
        .unwrap_or_else(|_| UNIX_EPOCH.elapsed().unwrap_or_default());
    let secs = age.as_secs();
    if secs < 60 {
        "just now".to_string()
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86400)
    }
}

/// Subset of `plan.json` shown in the Details pane.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlanDetails {
    pub profile: String,
    pub disk_bus: String,
    pub cache: String,
    pub aio: String,
    pub gpu: String,
    pub display: String,
    pub keymap: String,
    pub mouse: String,
    pub audio: bool,
    pub audio_backend: String,
    pub audio_device: String,
    pub cpu_arg: String,
    pub qemu_bin: String,
    pub warnings: usize,
    pub errors: usize,
}

impl PlanDetails {
    /// Extract details from a parsed plan document.
    pub fn from_plan(plan: &Value) -> Option<Self> {
        if !plan.is_object() {
            return None;
        }
        let s = |key: &str| {
            plan.get(key)
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let count = |key: &str| {
            plan.get(key)
                .and_then(|v| v.as_array())
                .map(|a| a.len())
                .unwrap_or(0)
        };
        Some(PlanDetails {
            profile: s("profile"),
            disk_bus: s("disk_bus"),
            cache: s("cache"),
            aio: s("aio"),
            gpu: s("gpu"),
            display: s("display"),
            keymap: s("keymap"),
            mouse: s("mouse"),
            audio: plan.get("audio").and_then(|v| v.as_bool()).unwrap_or(false),
            audio_backend: s("audio_backend"),
            audio_device: s("audio_device"),
            cpu_arg: s("cpu_arg"),
            qemu_bin: s("qemu_bin"),
            warnings: count("warnings"),
            errors: count("errors"),
        })
    }
}

/// Load `plan.json` for a VM.
pub fn load_plan_details(paths: &Paths, vm: &str) -> Option<PlanDetails> {
    let text = fs::read_to_string(paths.vm_dir(vm).join("plan.json")).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    PlanDetails::from_plan(&value)
}

/// Summarise the engine metrics for a VM into a one-line string.
pub fn metrics_line(metrics: Option<&state::VmMetrics>, vcpus: i64) -> String {
    let Some(m) = metrics else {
        return "no live metrics".to_string();
    };
    let rss = m.rss_kib as f64 / 1024.0;
    let _ = vcpus;
    format!(
        "RSS {:.0} MiB · {} threads · CPU {:.2}s · up {:.0}s",
        rss, m.threads, m.cpu_seconds, m.uptime_s
    )
}

/// Return the selected VM name helper for callers.
pub fn selected_name(vms: &[VmSummary], index: Option<usize>) -> Option<String> {
    index.and_then(|i| vms.get(i)).map(|v| v.name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hayate-tui-test-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn host_snapshot_from_values() {
        let lat = json!({"jitter_score": 91, "grade": "A", "load_avg": 0.4});
        let mem = json!({
            "memory": {"available_kib": 8u64 * 1024 * 1024, "total_kib": 16u64 * 1024 * 1024},
            "ksm": {"running": true},
            "hugepages": {"2m_free": 10, "2m_total": 100}
        });
        let snap = HostSnapshot::from_values(Some(&lat), Some(&mem), 3);
        assert_eq!(snap.jitter_score, Some(91));
        assert_eq!(snap.grade.as_deref(), Some("A"));
        assert_eq!(snap.available_kib, Some(8 * 1024 * 1024));
        assert!(snap.ksm_running);
        let line = snap.summary_line();
        assert!(line.contains("jitter 91/100 (A)"));
        assert!(line.contains("RAM 8/16 GiB"));
        assert!(line.contains("HP 10/100"));
        assert!(line.contains("Transfer: 3 files"));
        let sample = snap.to_sample().unwrap();
        assert!((sample.used_ratio() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn host_snapshot_empty_is_safe() {
        let snap = HostSnapshot::from_values(None, None, 0);
        assert_eq!(snap.summary_line(), "Transfer: 0 files");
        assert!(snap.to_sample().is_none());
    }

    #[test]
    fn event_line_parsing() {
        let line = r#"{"ts":1700000000,"event":"started","pid":42,"argv":["qemu","-m","8G"]}"#;
        let ev = parse_event_line("macos", line).unwrap();
        assert_eq!(ev.vm, "macos");
        assert_eq!(ev.ts, 1700000000);
        assert_eq!(ev.event, "started");
        assert!(ev.detail.contains("pid=42"));
        assert!(ev.detail.contains("argv=3 args"));
        assert_eq!(summarize_event(&json!({"event":"x","nested":{"a":1}})), "");
        assert!(parse_event_line("macos", "   ").is_none());
        let raw = parse_event_line("macos", "not json").unwrap();
        assert_eq!(raw.event, "raw");
    }

    #[test]
    fn event_exit_summary() {
        let line = r#"{"ts":5,"event":"exited","code":0,"signal":15,"reason":"term"}"#;
        let ev = parse_event_line("vm1", line).unwrap();
        assert!(ev.detail.contains("code=0"));
        assert!(ev.detail.contains("signal=15"));
        assert!(ev.detail.contains("reason=term"));
    }

    #[test]
    fn read_tail_small_and_missing() {
        let dir = temp_dir("tail");
        let file = dir.join("a.log");
        fs::write(&file, "one\ntwo\nthree\nfour\n").unwrap();
        assert_eq!(read_tail(&file, 2).unwrap(), vec!["three", "four"]);
        assert_eq!(read_tail(&file, 10).unwrap().len(), 4);
        assert!(read_tail(&file, 0).unwrap().is_empty());
        assert!(read_tail(&dir.join("missing.log"), 5).unwrap().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tail_handles_binary_serial_data_and_long_lines() {
        let dir = temp_dir("serial-tail");
        let file = dir.join("serial.log");
        let mut bytes = vec![b'x'; 40000];
        bytes.extend_from_slice(b"\r\n\nend\xff");
        fs::write(&file, bytes).unwrap();
        let lines = read_tail(&file, 3).unwrap();
        assert_eq!(lines, ["x".repeat(40000), String::new(), "end�".to_owned()]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn read_tail_large_file_window() {
        let dir = temp_dir("tail-large");
        let file = dir.join("big.log");
        let mut content = String::new();
        for i in 0..40000 {
            content.push_str(&format!("line-{i:06}-padding-padding\n"));
        }
        fs::write(&file, &content).unwrap();
        let tail = read_tail(&file, 5).unwrap();
        assert_eq!(tail.len(), 5);
        assert!(tail[4].starts_with("line-039999"));
        assert!(tail[0].starts_with("line-039995"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_events_scopes_and_sorting() {
        let root = temp_dir("events");
        let paths = Paths::rooted(&root);
        fs::create_dir_all(paths.vm_dir("alpha")).unwrap();
        fs::create_dir_all(paths.vm_dir("beta")).unwrap();
        fs::write(
            paths.vm_dir("alpha").join("events.jsonl"),
            "{\"ts\":20,\"event\":\"running\",\"pid\":2}\n{\"ts\":10,\"event\":\"started\",\"pid\":1}\n",
        )
        .unwrap();
        fs::write(
            paths.vm_dir("beta").join("events.jsonl"),
            "{\"ts\":15,\"event\":\"started\",\"pid\":3}\n",
        )
        .unwrap();
        let selected = load_events(&paths, EventScope::Selected, Some("alpha"), 10);
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].event, "running");
        let all = load_events(&paths, EventScope::All, Some("alpha"), 10);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].vm, "alpha");
        assert_eq!(all[1].vm, "beta");
        assert_eq!(all[2].ts, 20);
        assert!(load_events(&paths, EventScope::Selected, None, 10).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn incremental_events_match_a_fresh_merge_after_append_rotation_and_removal() {
        let root = temp_dir("event-cache");
        let paths = Paths::rooted(&root);
        let mut cache = EventFiles::default();
        let mut rows = Vec::new();
        for (name, timestamps) in [
            ("alpha", &[1, 4, 8, 9][..]),
            ("beta", &[3, 5, 9]),
            ("beta", &[3, 5, 9, 10]),
            ("alpha", &[2, 2, 2]),
            ("beta", &[]),
        ] {
            fs::create_dir_all(paths.vm_dir(name)).unwrap();
            let file = paths.vm_dir(name).join("events.jsonl");
            if timestamps.is_empty() {
                fs::remove_file(file).unwrap();
            } else {
                let lines: String = timestamps
                    .iter()
                    .map(|ts| format!("{{\"ts\":{ts}}}\n"))
                    .collect();
                fs::write(root.join("replacement"), lines).unwrap();
                fs::rename(root.join("replacement"), file).unwrap();
            }
            let mut files = EventFiles::scan(&paths);
            rows = files.read(&paths, 3, Some((&cache, &rows)));
            assert_eq!(rows, load_events(&paths, EventScope::All, None, 3));
            cache = files;
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn vm_cache_skips_static_plans_but_rechecks_processes() {
        let root = temp_dir("vm-cache");
        let dir = root.join("alpha");
        fs::create_dir_all(&dir).unwrap();
        let mut cache = VmCache::default();
        for profile in ["kaze", "test"] {
            fs::write(dir.join("new"), json!({"profile": profile}).to_string()).unwrap();
            fs::rename(dir.join("new"), dir.join("plan.json")).unwrap();
            assert_eq!(cache.scan(&root).unwrap()[0].profile, profile);
            assert!(cache.scan(&root).is_none());
        }
        fs::write(dir.join("vm-state.json"), r#"{"status":"starting"}"#).unwrap();
        for _ in 0..2 {
            let vms = cache.scan(&root).unwrap();
            assert_eq!(vms, state::list_vms(&root));
            assert_eq!(vms[0].stored_status, "starting");
        }
        fs::remove_dir_all(&dir).unwrap();
        assert!(cache.scan(&root).unwrap().is_empty());
        assert!(cache.scan(&root).is_none());
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn load_log_kinds() {
        let root = temp_dir("logs");
        let paths = Paths::rooted(&root);
        fs::create_dir_all(paths.vm_dir("macos")).unwrap();
        fs::write(paths.vm_dir("macos").join("serial.log"), "boot line\n").unwrap();
        let view = load_log(&paths, "macos", LogKind::Serial, 10);
        assert_eq!(view.lines, vec!["boot line"]);
        assert!(view.error.is_none());
        let missing = load_log(&paths, "macos", LogKind::Qemu, 10);
        assert!(missing.lines.is_empty());
        assert!(missing.error.is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn share_files_listing_and_count() {
        let root = temp_dir("share");
        fs::create_dir_all(root.join("transfer/subdir")).unwrap();
        fs::write(root.join("transfer/b.txt"), b"12345").unwrap();
        fs::write(root.join("transfer/a.txt"), b"12").unwrap();
        let staging = root.join("transfer/.wsm.part-0123456789abcdef0123456789abcdef");
        let mut upload = fs::File::create(&staging).unwrap();
        let files = list_share_files(&root);
        assert_eq!(files.len(), 2);
        assert_eq!(files[0].name, "a.txt");
        assert_eq!(files[0].size, 2);
        assert_eq!(files[1].name, "b.txt");
        assert_eq!(count_transfer_files(&root), 2);
        if let Some(mut watch) = ShareWatch::new(&root) {
            std::io::Write::write_all(&mut upload, b"partial").unwrap();
            assert!(watch.unchanged());
            drop(upload);
            fs::rename(staging, root.join("transfer/app.zip")).unwrap();
            assert!(!watch.unchanged());
            assert_eq!(count_transfer_files(&root), 3);
            let mut watch = ShareWatch::new(&root).unwrap();
            fs::rename(root.join("transfer"), root.join("previous")).unwrap();
            assert!(!watch.unchanged());
            assert!(ShareWatch::new(&root).is_none());
            fs::create_dir(root.join("transfer")).unwrap();
            let mut watch = ShareWatch::new(&root).unwrap();
            fs::write(root.join("transfer/new"), b"123").unwrap();
            assert!(!watch.unchanged());
            assert_eq!(count_transfer_files(&root), 1);
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ages_format() {
        let now = UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        assert_eq!(format_age(None, now), "-");
        assert_eq!(
            format_age(Some(now - std::time::Duration::from_secs(5)), now),
            "just now"
        );
        assert_eq!(
            format_age(Some(now - std::time::Duration::from_secs(90)), now),
            "1m ago"
        );
        assert_eq!(
            format_age(Some(now - std::time::Duration::from_secs(7300)), now),
            "2h ago"
        );
        assert_eq!(
            format_age(Some(now - std::time::Duration::from_secs(200000)), now),
            "2d ago"
        );
    }

    #[test]
    fn plan_details_extraction() {
        let plan = json!({
            "profile": "kaze",
            "disk_bus": "nvme",
            "cache": "none",
            "aio": "io_uring",
            "gpu": "vmware-svga",
            "display": "vnc",
            "keymap": "ru",
            "mouse": "tablet",
            "audio": true,
            "audio_backend": "pipewire",
            "audio_device": "usb-audio",
            "cpu_arg": "Skylake-Client",
            "qemu_bin": "/usr/bin/qemu-system-x86_64",
            "warnings": ["w1", "w2"],
            "errors": []
        });
        let d = PlanDetails::from_plan(&plan).unwrap();
        assert_eq!(d.profile, "kaze");
        assert_eq!(d.keymap, "ru");
        assert!(d.audio);
        assert_eq!(d.warnings, 2);
        assert_eq!(d.errors, 0);
        assert!(PlanDetails::from_plan(&json!([])).is_none());
    }

    #[test]
    fn plan_details_from_disk() {
        let root = temp_dir("plan");
        let paths = Paths::rooted(&root);
        fs::create_dir_all(paths.vm_dir("macos")).unwrap();
        fs::write(
            paths.vm_dir("macos").join("plan.json"),
            r#"{"profile":"hayate","keymap":"de","mouse":"tablet"}"#,
        )
        .unwrap();
        let d = load_plan_details(&paths, "macos").unwrap();
        assert_eq!(d.profile, "hayate");
        assert_eq!(d.keymap, "de");
        assert!(load_plan_details(&paths, "missing").is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clock_formatting() {
        assert_eq!(format_clock(0), "--:--:--");
        let s = format_clock(1_700_000_000);
        assert_eq!(s.len(), 8);
        assert_eq!(s.chars().filter(|c| *c == ':').count(), 2);
    }

    #[test]
    fn metrics_line_formats() {
        let m = state::VmMetrics {
            pid: 1,
            rss_kib: 512 * 1024,
            vsz_kib: 0,
            threads: 12,
            cpu_seconds: 1.25,
            uptime_s: 61.0,
        };
        let line = metrics_line(Some(&m), 4);
        assert!(line.contains("RSS 512 MiB"));
        assert!(line.contains("12 threads"));
        assert_eq!(metrics_line(None, 4), "no live metrics");
    }

    #[test]
    fn host_snapshot_handles_partial_and_complete_payloads() {
        let latency = json!({"jitter_score": 87, "grade": "A", "load_avg": 0.75});
        let memopt = json!({
            "memory": {"available_kib": 8 * 1024 * 1024, "total_kib": 16 * 1024 * 1024},
            "ksm": {"running": true},
            "hugepages": {"2m_free": 512, "2m_total": 1024}
        });
        let snap = HostSnapshot::from_values(Some(&latency), Some(&memopt), 3);
        assert_eq!(snap.jitter_score, Some(87));
        assert_eq!(snap.grade.as_deref(), Some("A"));
        assert_eq!(snap.available_kib, Some(8 * 1024 * 1024));
        assert!(snap.ksm_running);
        let line = snap.summary_line();
        assert!(line.contains("jitter 87/100 (A)"));
        assert!(line.contains("RAM 8/16 GiB"));
        assert!(line.contains("KSM on"));
        assert!(line.contains("HP 512/1024"));
        let legacy = json!({"memory": {"hugepages_2m_free": 125, "hugepages_2m_total": 250}});
        let old = HostSnapshot::from_values(None, Some(&legacy), 0);
        assert_eq!(
            (old.hugepages_free, old.hugepages_total),
            (Some(125), Some(250))
        );
        assert!(line.contains("3 files"));
        let sample = snap.to_sample().expect("sample with memory numbers");
        assert_eq!(sample.available_gib, 8.0);
        assert_eq!(sample.total_gib, 16.0);
        assert!(sample.ksm);

        let empty = HostSnapshot::from_values(None, Some(&json!({})), 0);
        assert_eq!(empty.jitter_score, None);
        assert!(!empty.ksm_running);
        assert!(empty.to_sample().is_none());
        assert!(empty.summary_line().contains("0 files"));
        let zero_total = HostSnapshot::from_values(
            None,
            Some(&json!({"memory": {"available_kib": 10, "total_kib": 0}})),
            0,
        );
        assert!(zero_total.to_sample().is_none());
    }

    #[test]
    fn format_age_covers_every_bucket() {
        let now = std::time::SystemTime::now();
        assert_eq!(format_age(None, now), "-");
        assert_eq!(
            format_age(Some(now - std::time::Duration::from_secs(5)), now),
            "just now"
        );
        assert_eq!(
            format_age(Some(now - std::time::Duration::from_secs(125)), now),
            "2m ago"
        );
        assert_eq!(
            format_age(Some(now - std::time::Duration::from_secs(7300)), now),
            "2h ago"
        );
        assert_eq!(
            format_age(Some(now - std::time::Duration::from_secs(172800)), now),
            "2d ago"
        );
    }
}
