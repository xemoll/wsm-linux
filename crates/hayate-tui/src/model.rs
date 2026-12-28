//! Pure state-model types, filtering/sorting and command-palette parsing.
//!
//! Keeping these pieces free of terminal and filesystem access makes the
//! behaviour of the dashboard deterministic and easy to test.

use crate::input::InputLine;
use hayate_proto::state::VmSummary;
use std::time::{Duration, Instant};

/// Top-level tabs reachable with `1`..`6`, Tab/Shift+Tab and `?`/`e`/`m`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tab {
    Vms,
    Monitor,
    Events,
    Logs,
    Share,
    Help,
}

impl Tab {
    /// Tabs in display order.
    pub const ALL: [Tab; 6] = [
        Tab::Vms,
        Tab::Monitor,
        Tab::Events,
        Tab::Logs,
        Tab::Share,
        Tab::Help,
    ];

    /// Zero-based tab index (`0`..`5`).
    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    /// One-based shortcut digit.
    pub fn digit(self) -> char {
        char::from_digit(self.index() as u32 + 1, 10).unwrap_or('1')
    }

    /// Short label for the tab bar.
    pub fn label(self) -> &'static str {
        match self {
            Tab::Vms => "VMs",
            Tab::Monitor => "Monitor",
            Tab::Events => "Events",
            Tab::Logs => "Logs",
            Tab::Share => "Share",
            Tab::Help => "Help",
        }
    }

    /// Short description used in Help and the command palette.
    pub fn description(self) -> &'static str {
        match self {
            Tab::Vms => "VM list and details",
            Tab::Monitor => "host and VM resource history",
            Tab::Events => "engine event stream",
            Tab::Logs => "serial, QEMU, runner and event logs",
            Tab::Share => "files in the host transfer folder",
            Tab::Help => "keyboard reference",
        }
    }

    /// Next tab, wrapping around.
    pub fn next(self) -> Tab {
        let i = (self.index() + 1) % Self::ALL.len();
        Self::ALL[i]
    }

    /// Previous tab, wrapping around.
    pub fn prev(self) -> Tab {
        let i = (self.index() + Self::ALL.len() - 1) % Self::ALL.len();
        Self::ALL[i]
    }

    /// Parse a tab name as typed in the command palette.
    pub fn parse(name: &str) -> Option<Tab> {
        match name.trim().to_ascii_lowercase().as_str() {
            "vm" | "vms" | "list" | "1" => Some(Tab::Vms),
            "monitor" | "mon" | "stats" | "2" => Some(Tab::Monitor),
            "events" | "event" | "ev" | "3" => Some(Tab::Events),
            "logs" | "log" | "4" => Some(Tab::Logs),
            "share" | "transfer" | "files" | "5" => Some(Tab::Share),
            "help" | "keys" | "shortcuts" | "?" | "6" => Some(Tab::Help),
            _ => None,
        }
    }
}

/// Sort order for the VM list, cycled with `o`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortMode {
    #[default]
    Name,
    Status,
    Memory,
}

impl SortMode {
    /// Next sort mode in the cycle.
    pub fn next(self) -> Self {
        match self {
            SortMode::Name => SortMode::Status,
            SortMode::Status => SortMode::Memory,
            SortMode::Memory => SortMode::Name,
        }
    }

    /// Label for the footer.
    pub fn label(self) -> &'static str {
        match self {
            SortMode::Name => "name",
            SortMode::Status => "status",
            SortMode::Memory => "memory",
        }
    }

    /// Parse a sort name from the palette.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "name" | "n" => Some(SortMode::Name),
            "status" | "state" | "s" => Some(SortMode::Status),
            "memory" | "mem" | "ram" | "m" => Some(SortMode::Memory),
            _ => None,
        }
    }
}

/// Status filter for the VM list, cycled with `f`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusFilter {
    #[default]
    All,
    Running,
    Stopped,
    Problems,
}

impl StatusFilter {
    /// Next filter in the cycle.
    pub fn next(self) -> Self {
        match self {
            StatusFilter::All => StatusFilter::Running,
            StatusFilter::Running => StatusFilter::Stopped,
            StatusFilter::Stopped => StatusFilter::Problems,
            StatusFilter::Problems => StatusFilter::All,
        }
    }

    /// Label for the status bar.
    pub fn label(self) -> &'static str {
        match self {
            StatusFilter::All => "all",
            StatusFilter::Running => "running",
            StatusFilter::Stopped => "stopped",
            StatusFilter::Problems => "problems",
        }
    }

    /// Does a VM status pass this filter?
    pub fn matches(self, status: &str) -> bool {
        match self {
            StatusFilter::All => true,
            StatusFilter::Running => matches!(status, "running" | "starting" | "paused"),
            StatusFilter::Stopped => matches!(status, "stopped" | "unknown"),
            StatusFilter::Problems => matches!(status, "crashed" | "stale"),
        }
    }

    /// Parse a filter name from the palette.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "all" | "any" => Some(StatusFilter::All),
            "running" | "run" | "up" => Some(StatusFilter::Running),
            "stopped" | "stop" | "down" => Some(StatusFilter::Stopped),
            "problems" | "problem" | "broken" | "error" | "crashed" => Some(StatusFilter::Problems),
            _ => None,
        }
    }
}

/// Which log file is displayed on the Logs tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogKind {
    #[default]
    Serial,
    Qemu,
    Runner,
    Events,
}

impl LogKind {
    /// All log kinds in cycle order.
    pub const ALL: [LogKind; 4] = [
        LogKind::Serial,
        LogKind::Qemu,
        LogKind::Runner,
        LogKind::Events,
    ];

    /// Next log kind.
    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|k| *k == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }

    /// Previous log kind.
    pub fn prev(self) -> Self {
        let i = Self::ALL.iter().position(|k| *k == self).unwrap_or(0);
        Self::ALL[(i + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    /// Label shown on the log-kind selector.
    pub fn label(self) -> &'static str {
        match self {
            LogKind::Serial => "serial",
            LogKind::Qemu => "qemu",
            LogKind::Runner => "runner",
            LogKind::Events => "events",
        }
    }

    /// Relative file name inside the VM directory.
    pub fn file_name(self) -> &'static str {
        match self {
            LogKind::Serial => "serial.log",
            LogKind::Qemu => "qemu.log",
            LogKind::Runner => "runner.log",
            LogKind::Events => "events.jsonl",
        }
    }

    /// Parse a log kind from the palette or CLI-style argument.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "serial" | "console" | "tty" => Some(LogKind::Serial),
            "qemu" | "qemu-log" => Some(LogKind::Qemu),
            "runner" | "engine" => Some(LogKind::Runner),
            "events" | "event" => Some(LogKind::Events),
            _ => None,
        }
    }
}

/// Scope of the event stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EventScope {
    /// Only events belonging to the currently selected VM.
    #[default]
    Selected,
    /// Events across every VM in the data directory.
    All,
}

impl EventScope {
    /// Toggle scope with `a`.
    pub fn toggle(self) -> Self {
        match self {
            EventScope::Selected => EventScope::All,
            EventScope::All => EventScope::Selected,
        }
    }

    /// Label for the events header.
    pub fn label(self) -> &'static str {
        match self {
            EventScope::Selected => "selected VM",
            EventScope::All => "all VMs",
        }
    }
}

/// Modal input prompt currently open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputKind {
    Search,
    Clone { source: String },
}

/// Destructive confirmation targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    Stop,
    Kill,
    Delete,
}

impl ConfirmAction {
    /// Verb shown in the dialog title.
    pub fn verb(self) -> &'static str {
        match self {
            ConfirmAction::Stop => "Stop",
            ConfirmAction::Kill => "Force stop",
            ConfirmAction::Delete => "Delete",
        }
    }
}

/// A modal overlay drawn above the current tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Overlay {
    None,
    Confirm {
        name: String,
        action: ConfirmAction,
    },
    Input {
        kind: InputKind,
        title: String,
        line: InputLine,
    },
    Palette {
        line: InputLine,
        selected: usize,
    },
    Apps {
        name: String,
        apps: Option<Vec<String>>,
        line: InputLine,
        selected: usize,
    },
}

pub(crate) fn app_matches<'a>(apps: &'a [String], query: &str) -> Vec<&'a str> {
    let query = query.trim().to_lowercase();
    apps.iter()
        .filter(|app| query.is_empty() || app.to_lowercase().contains(&query))
        .map(String::as_str)
        .collect()
}

impl Overlay {
    /// True when a modal overlay is active.
    pub fn is_active(&self) -> bool {
        !matches!(self, Overlay::None)
    }
}

/// Severity of a footer message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MessageLevel {
    Info,
    Warn,
    Error,
}

/// Transient footer message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub text: String,
    pub level: MessageLevel,
    pub at: Instant,
}

impl Message {
    /// Create an informational message timestamped now.
    pub fn info(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            level: MessageLevel::Info,
            at: Instant::now(),
        }
    }

    /// Create a warning message timestamped now.
    pub fn warn(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            level: MessageLevel::Warn,
            at: Instant::now(),
        }
    }

    /// Create an error message timestamped now.
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            level: MessageLevel::Error,
            at: Instant::now(),
        }
    }

    /// Still visible in the footer?
    pub fn is_fresh(&self) -> bool {
        self.at.elapsed() < Duration::from_secs(6)
    }
}

/// Commands accepted by the `:` command palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Start,
    Shutdown,
    Stop,
    Kill,
    Refresh,
    Pause(bool),
    PauseVm(bool),
    View,
    Desktop,
    Apps,
    Ssh,
    Logs(LogKind),
    Tab(Tab),
    Filter(StatusFilter),
    Sort(SortMode),
    Search(String),
    ClearSearch,
    Clone(String),
    Delete,
    Events(EventScope),
    Help,
    Quit,
}

/// Description of a palette command for autocompletion.
pub const PALETTE_COMMANDS: &[&str] = &[
    "start",
    "shutdown",
    "stop",
    "kill",
    "refresh",
    "pause",
    "resume",
    "view",
    "desktop",
    "ssh",
    "logs",
    "tab",
    "filter",
    "sort",
    "search",
    "clear",
    "clone",
    "delete",
    "events",
    "help",
    "quit",
    "vm-pause",
    "vm-resume",
    "apps",
];

/// Suggestions for the palette's current query.
pub fn palette_suggestions(query: &str) -> Vec<String> {
    let q = query.trim().to_ascii_lowercase();
    PALETTE_COMMANDS
        .iter()
        .filter(|c| q.is_empty() || c.starts_with(q.as_str()) || c.contains(q.as_str()))
        .map(|c| (*c).to_string())
        .collect()
}

/// Parse a full palette line into a [`Command`].
pub fn parse_command(line: &str) -> Result<Command, String> {
    let line = line.trim().trim_start_matches(':').trim();
    if line.is_empty() {
        return Err("empty command".to_string());
    }
    let mut parts = line.splitn(2, char::is_whitespace);
    let name = parts.next().unwrap_or("").to_ascii_lowercase();
    let arg = parts.next().unwrap_or("").trim();
    match name.as_str() {
        "start" | "boot" => Ok(Command::Start),
        "shutdown" => Ok(Command::Shutdown),
        "stop" => Ok(Command::Stop),
        "kill" => Ok(Command::Kill),
        "refresh" | "reload" => Ok(Command::Refresh),
        "pause" => Ok(Command::Pause(true)),
        "resume" => Ok(Command::Pause(false)),
        "vm-pause" => Ok(Command::PauseVm(true)),
        "vm-resume" => Ok(Command::PauseVm(false)),
        "view" | "vnc" => Ok(Command::View),
        "desktop" => Ok(Command::Desktop),
        "apps" => Ok(Command::Apps),
        "ssh" => Ok(Command::Ssh),
        "logs" | "log" => {
            if arg.is_empty() {
                Ok(Command::Logs(LogKind::Serial))
            } else {
                LogKind::parse(arg)
                    .map(Command::Logs)
                    .ok_or_else(|| format!("unknown log kind '{arg}'"))
            }
        }
        "tab" => Tab::parse(arg)
            .map(Command::Tab)
            .ok_or_else(|| format!("unknown tab '{arg}'")),
        "filter" => StatusFilter::parse(arg)
            .map(Command::Filter)
            .ok_or_else(|| format!("unknown filter '{arg}'")),
        "sort" => SortMode::parse(arg)
            .map(Command::Sort)
            .ok_or_else(|| format!("unknown sort '{arg}'")),
        "search" | "find" => {
            if arg.is_empty() {
                Err("usage: search <text>".to_string())
            } else {
                Ok(Command::Search(arg.to_string()))
            }
        }
        "clear" => Ok(Command::ClearSearch),
        "clone" => {
            if arg.is_empty() {
                Err("usage: clone <new-name>".to_string())
            } else {
                Ok(Command::Clone(arg.to_string()))
            }
        }
        "delete" | "rm" => Ok(Command::Delete),
        "events" => {
            if arg.is_empty() {
                Ok(Command::Events(EventScope::Selected))
            } else {
                match arg.to_ascii_lowercase().as_str() {
                    "all" | "every" => Ok(Command::Events(EventScope::All)),
                    "selected" | "vm" | "current" => Ok(Command::Events(EventScope::Selected)),
                    _ => Err(format!("unknown event scope '{arg}'")),
                }
            }
        }
        "help" | "?" => Ok(Command::Help),
        "quit" | "q" | "exit" => Ok(Command::Quit),
        other => Err(format!("unknown command '{other}'")),
    }
}

/// Does this VM match a free-text query?
pub fn vm_matches(vm: &VmSummary, query: &str) -> bool {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return true;
    }
    vm.name.to_ascii_lowercase().contains(&q)
        || vm.status.to_ascii_lowercase().contains(&q)
        || vm.profile.to_ascii_lowercase().contains(&q)
        || vm.vnc.to_ascii_lowercase().contains(&q)
        || vm.ssh_port.to_string() == q
}

/// Rank used when sorting by status: running first, then booting, then
/// problems, then stopped/unknown.
fn status_rank(status: &str) -> u8 {
    match status {
        "running" | "paused" => 0,
        "starting" => 1,
        "stale" => 2,
        "crashed" => 3,
        "stopped" => 4,
        _ => 5,
    }
}

pub(crate) fn compare_names(left: &str, right: &str) -> std::cmp::Ordering {
    left.bytes()
        .map(|byte| byte.to_ascii_lowercase())
        .cmp(right.bytes().map(|byte| byte.to_ascii_lowercase()))
        .then_with(|| left.cmp(right))
}

/// Compute the visible VM indices in display order.
///
/// Filtering is applied before sorting, so the selected row always maps to a
/// real VM in `vms`.
pub fn visible_indices(
    vms: &[VmSummary],
    sort: SortMode,
    filter: StatusFilter,
    query: &str,
) -> Vec<usize> {
    let mut indices: Vec<usize> = vms
        .iter()
        .enumerate()
        .filter(|(_, vm)| filter.matches(&vm.status) && vm_matches(vm, query))
        .map(|(i, _)| i)
        .collect();
    match sort {
        SortMode::Name => {
            indices.sort_unstable_by(|a, b| compare_names(&vms[*a].name, &vms[*b].name))
        }
        SortMode::Status => indices.sort_by(|a, b| {
            status_rank(&vms[*a].status)
                .cmp(&status_rank(&vms[*b].status))
                .then_with(|| compare_names(&vms[*a].name, &vms[*b].name))
        }),
        SortMode::Memory => indices.sort_by(|a, b| {
            vms[*b]
                .memory_mib
                .cmp(&vms[*a].memory_mib)
                .then_with(|| vms[*a].name.cmp(&vms[*b].name))
        }),
    }
    indices
}

/// Clamp a selection cursor to `len` rows; returns `None` when empty.
pub fn clamp_selection(selected: usize, len: usize) -> Option<usize> {
    if len == 0 {
        None
    } else {
        Some(selected.min(len - 1))
    }
}

/// Move a selection cursor by a signed delta inside a list of length `len`.
pub fn move_selection(current: usize, len: usize, delta: isize, wrap: bool) -> usize {
    if len == 0 {
        return 0;
    }
    if wrap {
        let len_i = len as isize;
        (((current as isize + delta) % len_i + len_i) % len_i) as usize
    } else {
        (current as isize + delta).clamp(0, len as isize - 1) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vm(name: &str, status: &str, memory_mib: i64) -> VmSummary {
        VmSummary {
            name: name.to_string(),
            profile: "hayate".to_string(),
            stored_status: status.to_string(),
            status: status.to_string(),
            engine_pid: 0,
            qemu_pid: 0,
            alive: false,
            vcpus: 4,
            memory_mib,
            ssh_port: 2222,
            qmp: String::new(),
            vnc: String::new(),
            started_at: 0,
            started_at_iso: String::new(),
            stopped_at: 0,
            exit_code: None,
            term_signal: None,
            plan_ready: true,
            state_present: true,
        }
    }

    #[test]
    fn tabs_cycle_and_wrap() {
        assert_eq!(Tab::Vms.next(), Tab::Monitor);
        assert_eq!(Tab::Help.next(), Tab::Vms);
        assert_eq!(Tab::Vms.prev(), Tab::Help);
        assert_eq!(Tab::Logs.digit(), '4');
        assert_eq!(Tab::parse("monitor"), Some(Tab::Monitor));
        assert_eq!(Tab::parse("???"), None);
        for (i, tab) in Tab::ALL.iter().enumerate() {
            assert_eq!(tab.index(), i);
        }
    }

    #[test]
    fn filters_match_statuses() {
        assert!(StatusFilter::All.matches("stopped"));
        assert!(StatusFilter::Running.matches("starting"));
        assert!(StatusFilter::Running.matches("paused"));
        assert!(!StatusFilter::Running.matches("crashed"));
        assert!(StatusFilter::Stopped.matches("unknown"));
        assert!(StatusFilter::Problems.matches("stale"));
        assert!(StatusFilter::Problems.matches("crashed"));
        assert!(!StatusFilter::Problems.matches("running"));
    }

    #[test]
    fn log_kind_cycles() {
        assert_eq!(LogKind::Serial.next(), LogKind::Qemu);
        assert_eq!(LogKind::Events.next(), LogKind::Serial);
        assert_eq!(LogKind::Serial.prev(), LogKind::Events);
        assert_eq!(LogKind::parse("qemu"), Some(LogKind::Qemu));
        assert_eq!(LogKind::Events.file_name(), "events.jsonl");
    }

    #[test]
    fn visible_indices_sort_by_name_status_memory() {
        let vms = vec![
            vm("zeta", "stopped", 4096),
            vm("alpha", "crashed", 8192),
            vm("beta", "running", 2048),
            vm("gamma", "running", 8192),
        ];
        let by_name = visible_indices(&vms, SortMode::Name, StatusFilter::All, "");
        assert_eq!(by_name, vec![1, 2, 3, 0]);
        let by_status = visible_indices(&vms, SortMode::Status, StatusFilter::All, "");
        assert_eq!(by_status, vec![2, 3, 1, 0]);
        let by_memory = visible_indices(&vms, SortMode::Memory, StatusFilter::All, "");
        assert_eq!(by_memory[0], 1);
        assert_eq!(by_memory[1], 3);
        assert_eq!(by_memory[2], 0);
        assert_eq!(by_memory[3], 2);
    }

    #[test]
    fn visible_indices_filter_and_search() {
        let vms = vec![
            vm("alpha", "running", 4096),
            vm("beta", "stopped", 2048),
            vm("alpine", "crashed", 1024),
        ];
        let running = visible_indices(&vms, SortMode::Name, StatusFilter::Running, "");
        assert_eq!(running, vec![0]);
        let found = visible_indices(&vms, SortMode::Name, StatusFilter::All, "alp");
        assert_eq!(found, vec![0, 2]);
        let none = visible_indices(&vms, SortMode::Name, StatusFilter::All, "nomatch");
        assert!(none.is_empty());
    }

    #[test]
    fn selection_helpers() {
        assert_eq!(clamp_selection(5, 0), None);
        assert_eq!(clamp_selection(5, 3), Some(2));
        assert_eq!(move_selection(2, 3, 1, true), 0);
        assert_eq!(move_selection(0, 3, -1, true), 2);
        assert_eq!(move_selection(2, 3, 1, false), 2);
        assert_eq!(move_selection(0, 3, -1, false), 0);
        assert_eq!(move_selection(0, 0, 1, false), 0);
    }

    #[test]
    fn command_parsing() {
        assert_eq!(parse_command("start"), Ok(Command::Start));
        assert_eq!(parse_command("shutdown"), Ok(Command::Shutdown));
        assert_eq!(parse_command("desktop"), Ok(Command::Desktop));
        assert_eq!(
            parse_command(":tab monitor"),
            Ok(Command::Tab(Tab::Monitor))
        );
        assert_eq!(
            parse_command("logs runner"),
            Ok(Command::Logs(LogKind::Runner))
        );
        assert_eq!(
            parse_command("filter problems"),
            Ok(Command::Filter(StatusFilter::Problems))
        );
        assert_eq!(
            parse_command("sort memory"),
            Ok(Command::Sort(SortMode::Memory))
        );
        assert_eq!(
            parse_command("search alpine"),
            Ok(Command::Search("alpine".to_string()))
        );
        assert_eq!(
            parse_command("clone copy-1"),
            Ok(Command::Clone("copy-1".to_string()))
        );
        assert_eq!(parse_command("resume"), Ok(Command::Pause(false)));
        assert_eq!(parse_command("vm-pause"), Ok(Command::PauseVm(true)));
        assert_eq!(parse_command("vm-resume"), Ok(Command::PauseVm(false)));
        assert_eq!(parse_command(":apps"), Ok(Command::Apps));
        assert!(parse_command("").is_err());
        assert!(parse_command("bogus").is_err());
        assert!(parse_command("tab nowhere").is_err());
    }

    #[test]
    fn palette_suggestions_filter_by_substring() {
        let all = palette_suggestions("");
        assert_eq!(all.len(), PALETTE_COMMANDS.len());
        let starts = palette_suggestions("st");
        assert!(starts.contains(&"start".to_string()));
        assert!(starts.contains(&"stop".to_string()));
        let one = palette_suggestions("clone");
        assert_eq!(one, vec!["clone".to_string()]);
    }

    #[test]
    fn message_freshness() {
        let m = Message::info("hello");
        assert!(m.is_fresh());
        let old = Message {
            text: "old".to_string(),
            level: MessageLevel::Warn,
            at: Instant::now() - Duration::from_secs(10),
        };
        assert!(!old.is_fresh());
    }

    #[test]
    fn sort_modes_cycle_and_parse() {
        assert_eq!(SortMode::Name.next(), SortMode::Status);
        assert_eq!(SortMode::Status.next(), SortMode::Memory);
        assert_eq!(SortMode::Memory.next(), SortMode::Name);
        assert_eq!(SortMode::parse("memory"), Some(SortMode::Memory));
        assert_eq!(SortMode::parse("unknown"), None);
        assert_eq!(
            StatusFilter::parse("problems"),
            Some(StatusFilter::Problems)
        );
        assert_eq!(StatusFilter::parse("bogus"), None);
    }

    #[test]
    fn visible_indices_filter_sort_and_search() {
        let vms = vec![
            vm("zeta", "running", 4096),
            vm("alpha", "stopped", 8192),
            vm("beta", "running", 2048),
        ];
        assert_eq!(
            visible_indices(&vms, SortMode::Name, StatusFilter::All, ""),
            vec![1, 2, 0]
        );
        assert_eq!(
            visible_indices(&vms, SortMode::Status, StatusFilter::All, ""),
            vec![2, 0, 1]
        );
        assert_eq!(
            visible_indices(&vms, SortMode::Memory, StatusFilter::All, ""),
            vec![1, 0, 2]
        );
        assert_eq!(
            visible_indices(&vms, SortMode::Name, StatusFilter::Running, ""),
            vec![2, 0]
        );
        assert_eq!(
            visible_indices(&vms, SortMode::Name, StatusFilter::All, "ALP"),
            vec![1]
        );
        assert_eq!(
            visible_indices(&vms, SortMode::Name, StatusFilter::Running, "2222"),
            vec![2, 0]
        );
        assert!(visible_indices(&vms, SortMode::Name, StatusFilter::All, "none").is_empty());
    }

    #[test]
    fn search_matches_every_vm_field() {
        let mut sample = vm("macos", "stopped", 6144);
        sample.vnc = "127.0.0.1:5901".to_string();
        assert!(vm_matches(&sample, ""));
        assert!(vm_matches(&sample, "mac"));
        assert!(vm_matches(&sample, "STOPPED"));
        assert!(vm_matches(&sample, "hayate"));
        assert!(vm_matches(&sample, "5901"));
        assert!(vm_matches(&sample, "2222"));
        assert!(!vm_matches(&sample, "linux"));
    }

    #[test]
    fn selection_helpers_handle_edges() {
        assert_eq!(clamp_selection(0, 0), None);
        assert_eq!(clamp_selection(9, 3), Some(2));
        assert_eq!(clamp_selection(1, 3), Some(1));
        assert_eq!(move_selection(5, 0, 1, true), 0);
        assert_eq!(move_selection(0, 3, -1, true), 2);
        assert_eq!(move_selection(2, 3, 1, true), 0);
        assert_eq!(move_selection(0, 3, -1, false), 0);
        assert_eq!(move_selection(2, 3, 5, false), 2);
        assert_eq!(move_selection(1, 3, 1, false), 2);
    }

    #[test]
    fn command_parser_trims_and_validates_arguments() {
        assert!(matches!(
            parse_command("  pause  "),
            Ok(Command::Pause(true))
        ));
        assert!(matches!(parse_command("start"), Ok(Command::Start)));
        assert!(matches!(parse_command("stop"), Ok(Command::Stop)));
        assert!(matches!(parse_command("help"), Ok(Command::Help)));
        assert!(parse_command("clone").is_err());
        assert!(parse_command("search").is_err());
        assert!(parse_command("tab").is_err());
        assert!(parse_command("totally-unknown").is_err());
    }
}
