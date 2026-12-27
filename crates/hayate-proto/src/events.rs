//! Typed lifecycle events read from per-VM `events.jsonl` files.
//!
//! The engine appends one JSON object per line. This module tolerates missing
//! files, truncated tail lines and unknown event kinds so dashboards and
//! reports can consume live logs safely.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

pub fn read_tail(
    mut file: std::fs::File,
    path: &Path,
    max_lines: usize,
    limit: u64,
) -> Result<Vec<String>, String> {
    use std::io::{Read, Seek, SeekFrom};
    if max_lines == 0 || limit == 0 {
        return Ok(Vec::new());
    }
    let read_error = |err| format!("cannot read {}: {err}", path.display());
    let len = file.metadata().map_err(read_error)?.len();
    let mut buf = Vec::new();
    let mut window = limit.min(32 * 1024);
    loop {
        let start = len.saturating_sub(window);
        file.seek(SeekFrom::Start(start)).map_err(read_error)?;
        buf.clear();
        file.by_ref()
            .take(len - start)
            .read_to_end(&mut buf)
            .map_err(read_error)?;
        let text = String::from_utf8_lossy(&buf);
        let complete = if start == 0 {
            &text[..]
        } else if let Some((_, rest)) = text.split_once('\n') {
            rest
        } else if window == limit {
            &text[..]
        } else {
            ""
        };
        if start == 0 || window == limit || complete.lines().rev().nth(max_lines - 1).is_some() {
            let mut lines: Vec<_> = complete
                .lines()
                .rev()
                .take(max_lines)
                .map(|line| line.trim_end_matches('\r').to_owned())
                .collect();
            lines.reverse();
            return Ok(lines);
        }
        window = (window * 4).min(limit);
    }
}

/// Known lifecycle event names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    Started,
    Running,
    Exited,
    Signal,
    Stopped,
    Crashed,
    Snapshot,
    Affinity,
    Balloon,
    Error,
    Unknown,
}

impl EventKind {
    pub const ALL: &'static [EventKind] = &[
        EventKind::Started,
        EventKind::Running,
        EventKind::Exited,
        EventKind::Signal,
        EventKind::Stopped,
        EventKind::Crashed,
        EventKind::Snapshot,
        EventKind::Affinity,
        EventKind::Balloon,
        EventKind::Error,
        EventKind::Unknown,
    ];

    /// Map a raw event name (case-insensitive) to a kind.
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "started" | "start" | "launch" | "booting" | "plan" => EventKind::Started,
            "running" | "booted" | "ready" => EventKind::Running,
            "exited" | "exit" | "guest-exited" => EventKind::Exited,
            "signal" | "killed" => EventKind::Signal,
            "stopped" | "stop" | "shutdown" => EventKind::Stopped,
            "crashed" | "crash" | "panic" => EventKind::Crashed,
            "snapshot" | "snapshot-load" | "snapshot-save" => EventKind::Snapshot,
            "affinity" | "cpu-affinity" => EventKind::Affinity,
            "balloon" | "mem-balloon" => EventKind::Balloon,
            "error" | "fail" | "failed" => EventKind::Error,
            _ => EventKind::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::Started => "started",
            EventKind::Running => "running",
            EventKind::Exited => "exited",
            EventKind::Signal => "signal",
            EventKind::Stopped => "stopped",
            EventKind::Crashed => "crashed",
            EventKind::Snapshot => "snapshot",
            EventKind::Affinity => "affinity",
            EventKind::Balloon => "balloon",
            EventKind::Error => "error",
            EventKind::Unknown => "unknown",
        }
    }

    /// True for kinds that indicate an abnormal termination.
    pub fn is_problem(self) -> bool {
        matches!(
            self,
            EventKind::Crashed | EventKind::Error | EventKind::Signal
        )
    }

    /// True for kinds that transition lifecycle state.
    pub fn is_lifecycle(self) -> bool {
        matches!(
            self,
            EventKind::Started
                | EventKind::Running
                | EventKind::Exited
                | EventKind::Stopped
                | EventKind::Crashed
        )
    }
}

/// Parsed event row with VM attribution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventRow {
    pub vm: String,
    /// Timestamp from the record (`ts` or `timestamp`, seconds or millis).
    pub ts: f64,
    pub kind: EventKind,
    pub raw_event: String,
    pub detail: String,
    /// Original JSON object when available.
    pub raw: Option<Value>,
}

impl EventRow {
    /// Parse one JSON line from a VM's event log.
    pub fn parse_line(vm: &str, line: &str) -> Option<Self> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let value: Value = serde_json::from_str(trimmed).ok()?;
        let obj = value.as_object()?;
        let raw_event = obj
            .get("event")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let ts = obj
            .get("ts")
            .or_else(|| obj.get("timestamp"))
            .and_then(|v| v.as_f64().or_else(|| v.as_i64().map(|n| n as f64)))
            .unwrap_or(0.0);
        let detail = summarize_detail(obj);
        Some(Self {
            vm: vm.to_string(),
            ts,
            kind: EventKind::parse(&raw_event),
            raw_event,
            detail,
            raw: Some(value),
        })
    }
}

/// Build a compact human-readable detail string from known event fields.
pub fn summarize_detail(obj: &serde_json::Map<String, Value>) -> String {
    if let Some(detail) = obj.get("detail").and_then(|v| v.as_str()) {
        return detail.to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    if let Some(code) = obj
        .get("code")
        .or_else(|| obj.get("exit_code"))
        .and_then(|v| v.as_i64())
    {
        parts.push(format!("code={code}"));
    }
    if let Some(sig) = obj.get("signal").and_then(|v| v.as_i64()) {
        parts.push(format!("signal={sig}"));
    }
    if let Some(pid) = obj.get("pid").and_then(|v| v.as_i64()) {
        parts.push(format!("pid={pid}"));
    }
    if let Some(msg) = obj.get("message").and_then(|v| v.as_str()) {
        parts.push(msg.to_string());
    }
    if parts.is_empty() {
        // Preserve any remaining primitive fields except the ones already read.
        for (k, v) in obj {
            if matches!(k.as_str(), "ts" | "timestamp" | "event") {
                continue;
            }
            match v {
                Value::String(s) => parts.push(format!("{k}={s}")),
                Value::Number(n) => parts.push(format!("{k}={n}")),
                Value::Bool(b) => parts.push(format!("{k}={b}")),
                _ => {}
            }
        }
    }
    parts.join(" ")
}

/// Read all valid event rows for a VM from `path` (missing file = empty).
pub fn read_vm_events(vm: &str, path: &Path) -> Result<Vec<EventRow>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(parse_events(vm, &text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("cannot read {}: {e}", path.display())),
    }
}

/// Parse a newline-delimited event log, skipping malformed lines.
pub fn parse_events(vm: &str, text: &str) -> Vec<EventRow> {
    text.lines()
        .filter_map(|line| EventRow::parse_line(vm, line))
        .collect()
}

/// Read events from every `<vms_dir>/<vm>/events.jsonl`, sorted by timestamp.
pub fn read_all_events(vms_dir: &Path) -> Vec<EventRow> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(vms_dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if let Ok(rows) = read_vm_events(name, &dir.join("events.jsonl")) {
            out.extend(rows);
        }
    }
    out.sort_by(|a, b| a.ts.total_cmp(&b.ts).then_with(|| a.vm.cmp(&b.vm)));
    out
}

/// Filter criteria for event queries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EventFilter {
    pub vm: Option<String>,
    pub kind: Option<EventKind>,
    pub problems_only: bool,
    pub since_ts: Option<f64>,
    pub until_ts: Option<f64>,
    pub text: Option<String>,
}

impl EventFilter {
    /// True when `row` satisfies every configured criterion.
    pub fn matches(&self, row: &EventRow) -> bool {
        if let Some(vm) = &self.vm {
            if &row.vm != vm {
                return false;
            }
        }
        if let Some(kind) = self.kind {
            if row.kind != kind {
                return false;
            }
        }
        if self.problems_only && !row.kind.is_problem() {
            return false;
        }
        if let Some(since) = self.since_ts {
            if row.ts < since {
                return false;
            }
        }
        if let Some(until) = self.until_ts {
            if row.ts > until {
                return false;
            }
        }
        if let Some(text) = &self.text {
            let needle = text.to_ascii_lowercase();
            let hay = format!(
                "{} {} {} {}",
                row.vm,
                row.raw_event,
                row.kind.as_str(),
                row.detail
            )
            .to_ascii_lowercase();
            if !hay.contains(&needle) {
                return false;
            }
        }
        true
    }

    /// Filter a slice into matching rows (preserving order).
    pub fn apply<'a>(&self, rows: &'a [EventRow]) -> Vec<&'a EventRow> {
        rows.iter().filter(|r| self.matches(r)).collect()
    }
}

/// Aggregate event counts used by reports and dashboards.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EventStats {
    pub total: usize,
    pub by_kind: BTreeMap<String, usize>,
    pub problems: usize,
    pub first_ts: Option<f64>,
    pub last_ts: Option<f64>,
    /// Most recent lifecycle event per VM.
    pub last_lifecycle: BTreeMap<String, String>,
}

/// Compute counts, time range and last lifecycle state across rows.
pub fn stats(rows: &[EventRow]) -> EventStats {
    let mut out = EventStats {
        total: rows.len(),
        ..Default::default()
    };
    for row in rows {
        *out.by_kind
            .entry(row.kind.as_str().to_string())
            .or_insert(0) += 1;
        if row.kind.is_problem() {
            out.problems += 1;
        }
        out.first_ts = Some(match out.first_ts {
            Some(v) => v.min(row.ts),
            None => row.ts,
        });
        out.last_ts = Some(match out.last_ts {
            Some(v) => v.max(row.ts),
            None => row.ts,
        });
        if row.kind.is_lifecycle() {
            let replace = out
                .last_lifecycle
                .get(&row.vm)
                .map(|_| true)
                .unwrap_or(true);
            if replace {
                out.last_lifecycle
                    .insert(row.vm.clone(), row.kind.as_str().to_string());
            }
        }
    }
    out
}

/// Last event for a VM by timestamp, or `None` when it has no events.
pub fn latest_for<'a>(rows: &'a [EventRow], vm: &str) -> Option<&'a EventRow> {
    rows.iter()
        .filter(|r| r.vm == vm)
        .max_by(|a, b| a.ts.total_cmp(&b.ts))
}

/// Return at most `n` most recent rows (chronological order preserved).
pub fn tail(rows: &[EventRow], n: usize) -> Vec<EventRow> {
    if n == 0 {
        return Vec::new();
    }
    let skip = rows.len().saturating_sub(n);
    rows[skip..].to_vec()
}

/// Merge two event streams sorted by timestamp.
pub fn merge(a: &[EventRow], b: &[EventRow]) -> Vec<EventRow> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].ts <= b[j].ts {
            out.push(a[i].clone());
            i += 1;
        } else {
            out.push(b[j].clone());
            j += 1;
        }
    }
    out.extend_from_slice(&a[i..]);
    out.extend_from_slice(&b[j..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(vm: &str, ts: f64, event: &str) -> EventRow {
        EventRow {
            vm: vm.to_string(),
            ts,
            kind: EventKind::parse(event),
            raw_event: event.to_string(),
            detail: String::new(),
            raw: None,
        }
    }

    #[test]
    fn kinds_parse_aliases() {
        assert_eq!(EventKind::parse("START"), EventKind::Started);
        assert_eq!(EventKind::parse("booted"), EventKind::Running);
        assert_eq!(EventKind::parse("guest-exited"), EventKind::Exited);
        assert_eq!(EventKind::parse("killed"), EventKind::Signal);
        assert_eq!(EventKind::parse("panic"), EventKind::Crashed);
        assert_eq!(EventKind::parse("whatever"), EventKind::Unknown);
        assert!(EventKind::Crashed.is_problem());
        assert!(EventKind::Exited.is_lifecycle());
        assert!(!EventKind::Balloon.is_lifecycle());
        for k in EventKind::ALL {
            assert_eq!(EventKind::parse(k.as_str()), *k);
        }
    }

    #[test]
    fn parse_json_line_with_details() {
        let line = r#"{"ts":1700000000,"event":"exited","code":0,"signal":9}"#;
        let row = EventRow::parse_line("macos", line).unwrap();
        assert_eq!(row.vm, "macos");
        assert_eq!(row.kind, EventKind::Exited);
        assert_eq!(row.ts, 1700000000.0);
        assert!(row.detail.contains("code=0"));
        assert!(row.detail.contains("signal=9"));
        assert!(row.raw.is_some());
    }

    #[test]
    fn parse_line_handles_missing_and_bad_fields() {
        assert!(EventRow::parse_line("x", "").is_none());
        assert!(EventRow::parse_line("x", "not json").is_none());
        assert!(EventRow::parse_line("x", "[1,2,3]").is_none());
        let row = EventRow::parse_line("x", r#"{"foo":"bar"}"#).unwrap();
        assert_eq!(row.kind, EventKind::Unknown);
        assert_eq!(row.ts, 0.0);
        assert!(row.detail.contains("foo=bar"));
        let row2 =
            EventRow::parse_line("x", r#"{"ts":5,"event":"running","message":"ready"}"#).unwrap();
        assert_eq!(row2.kind, EventKind::Running);
        assert_eq!(row2.detail, "ready");
    }

    #[test]
    fn parse_events_skips_malformed() {
        let text = "{\"event\":\"started\",\"ts\":1}\nbad\n\n{\"event\":\"running\",\"ts\":2}\n";
        let rows = parse_events("vm", text);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].kind, EventKind::Started);
        assert_eq!(rows[1].kind, EventKind::Running);
    }

    #[test]
    fn filters_combine() {
        let mut rows = vec![
            row("a", 10.0, "started"),
            row("b", 20.0, "crashed"),
            row("a", 30.0, "exited"),
        ];
        rows[1].detail = "segfault in gpu".to_string();
        let f = EventFilter {
            vm: Some("a".into()),
            ..Default::default()
        };
        assert_eq!(f.apply(&rows).len(), 2);
        let f = EventFilter {
            problems_only: true,
            ..Default::default()
        };
        assert_eq!(f.apply(&rows).len(), 1);
        let f = EventFilter {
            kind: Some(EventKind::Exited),
            ..Default::default()
        };
        assert_eq!(f.apply(&rows).len(), 1);
        let f = EventFilter {
            since_ts: Some(15.0),
            until_ts: Some(25.0),
            ..Default::default()
        };
        assert_eq!(f.apply(&rows), vec![&rows[1]]);
        let f = EventFilter {
            text: Some("SEGFAULT".into()),
            ..Default::default()
        };
        assert_eq!(f.apply(&rows).len(), 1);
        assert_eq!(EventFilter::default().apply(&rows).len(), 3);
    }

    #[test]
    fn stats_aggregate_counts_and_lifecycle() {
        let rows = vec![
            row("a", 10.0, "started"),
            row("a", 20.0, "running"),
            row("b", 15.0, "crashed"),
            row("a", 30.0, "balloon"),
        ];
        let s = stats(&rows);
        assert_eq!(s.total, 4);
        assert_eq!(s.problems, 1);
        assert_eq!(s.by_kind["started"], 1);
        assert_eq!(s.by_kind["balloon"], 1);
        assert_eq!(s.first_ts, Some(10.0));
        assert_eq!(s.last_ts, Some(30.0));
        assert_eq!(s.last_lifecycle["a"], "running");
        assert_eq!(s.last_lifecycle["b"], "crashed");
    }

    #[test]
    fn latest_tail_and_merge() {
        let a = vec![row("a", 1.0, "started"), row("a", 3.0, "exited")];
        let b = vec![row("b", 2.0, "running"), row("b", 4.0, "stopped")];
        let merged = merge(&a, &b);
        let ts: Vec<f64> = merged.iter().map(|r| r.ts).collect();
        assert_eq!(ts, vec![1.0, 2.0, 3.0, 4.0]);
        assert_eq!(latest_for(&merged, "a").unwrap().ts, 3.0);
        assert!(latest_for(&merged, "zzz").is_none());
        assert_eq!(tail(&merged, 2).len(), 2);
        assert_eq!(tail(&merged, 2)[0].ts, 3.0);
        assert!(tail(&merged, 0).is_empty());
        assert_eq!(merged.len(), 4);
    }

    #[test]
    fn file_and_directory_reads() {
        let dir = std::env::temp_dir().join(format!(
            "hayate-events-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let vm_dir = dir.join("vms/alpha");
        std::fs::create_dir_all(&vm_dir).unwrap();
        std::fs::write(
            vm_dir.join("events.jsonl"),
            "{\"event\":\"started\",\"ts\":1}\n",
        )
        .unwrap();
        std::fs::create_dir_all(dir.join("vms/beta")).unwrap();
        let rows = read_vm_events("alpha", &vm_dir.join("events.jsonl")).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(read_vm_events("missing", &dir.join("nope"))
            .unwrap()
            .is_empty());
        let all = read_all_events(&dir.join("vms"));
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].vm, "alpha");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
