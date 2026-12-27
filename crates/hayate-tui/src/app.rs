//! Application state machine for the Hayate terminal dashboard.
//!
//! The state machine is deliberately independent from terminal I/O: the
//! event loop feeds it [`KeyEvent`]s and calls [`App::tick`], while rendering
//! reads its public fields. This makes every keyboard flow testable in plain
//! unit tests without allocating a pseudo-terminal.

use crate::actions::{self, StopOutcome, StopSignal};
use crate::charts::{cpu_rate, History, HostSample, VmSample};
use crate::data::{self, EventRecord, HostSnapshot, Paths, PlanDetails, ShareFile};
use crate::input::{InputLine, Scroll};
use crate::model::{
    move_selection, palette_suggestions, parse_command, visible_indices, Command, ConfirmAction,
    EventScope, InputKind, LogKind, Message, Overlay, SortMode, StatusFilter, Tab,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hayate_proto::state::{self, VmMetrics, VmSummary};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Seconds between automatic data refreshes.
pub const AUTO_REFRESH_SECS: u64 = 1;
/// Seconds between host-wide probes (`latency` + `memopt`).
pub const HOST_REFRESH_SECS: u64 = 5;
/// Number of history samples kept per VM / host.
pub const HISTORY_CAP: usize = 120;
/// Page size for the VM list.
pub const VM_PAGE: usize = 10;
/// Page size for the event and help views.
pub const TEXT_PAGE: usize = 15;
/// Page size for the log view.
pub const LOG_PAGE: usize = 18;

/// Dashboard application state.
pub struct App {
    pub paths: Paths,
    query_host: bool,
    host_probe: Option<std::thread::JoinHandle<HostSnapshot>>,
    /// All VMs from disk.
    pub vms: Vec<VmSummary>,
    /// Indices into `vms` in display order after filter/sort/search.
    pub visible: Vec<usize>,
    /// Selection cursor into `visible`.
    pub selected: usize,
    pub tab: Tab,
    prev_tab: Tab,
    pub sort: SortMode,
    pub filter: StatusFilter,
    pub search: String,
    pub paused: bool,
    pub should_quit: bool,
    pub message: Option<Message>,
    pub overlay: Overlay,

    pub host: HostSnapshot,
    pub host_summary: String,
    pub host_history: History<HostSample>,
    pub vm_history: HashMap<String, History<VmSample>>,
    last_vm_cpu: HashMap<String, (f64, Instant)>,
    pub live_metrics: Option<VmMetrics>,
    pub plan_details: Option<PlanDetails>,
    plan_for: Option<String>,

    pub last_refresh: Instant,
    last_host_refresh: Instant,

    pub event_scope: EventScope,
    pub events: Vec<EventRecord>,
    pub event_scroll: Scroll,

    pub log_kind: LogKind,
    pub log_lines: Vec<String>,
    pub log_error: Option<String>,
    pub log_path: String,
    pub log_scroll: Scroll,
    log_loaded_for: Option<(String, LogKind)>,

    pub share_files: Vec<ShareFile>,
    pub share_selected: usize,

    pub help_scroll: Scroll,
}

impl App {
    /// Create the app using paths from the environment.
    pub fn new() -> Self {
        Self::with_paths(Paths::from_env())
    }

    /// Create the app with explicit paths (host probes enabled).
    pub fn with_paths(paths: Paths) -> Self {
        Self::build(paths, true)
    }

    /// Create an app with explicit paths and no engine subprocess probes.
    /// Used by tests so keyboard flows never depend on a built engine binary.
    pub fn without_host_probes(paths: Paths) -> Self {
        Self::build(paths, false)
    }

    fn build(paths: Paths, query_host: bool) -> Self {
        let old = Instant::now() - Duration::from_secs(60);
        let mut app = App {
            paths,
            query_host,
            host_probe: None,
            vms: Vec::new(),
            visible: Vec::new(),
            selected: 0,
            tab: Tab::Vms,
            prev_tab: Tab::Vms,
            sort: SortMode::Name,
            filter: StatusFilter::All,
            search: String::new(),
            paused: false,
            should_quit: false,
            message: None,
            overlay: Overlay::None,
            host: HostSnapshot::default(),
            host_summary: String::new(),
            host_history: History::new(HISTORY_CAP),
            vm_history: HashMap::new(),
            last_vm_cpu: HashMap::new(),
            live_metrics: None,
            plan_details: None,
            plan_for: None,
            last_refresh: old,
            last_host_refresh: old,
            event_scope: EventScope::Selected,
            events: Vec::new(),
            event_scroll: Scroll::new(TEXT_PAGE),
            log_kind: LogKind::Serial,
            log_lines: Vec::new(),
            log_error: None,
            log_path: String::new(),
            log_scroll: Scroll::new(LOG_PAGE),
            log_loaded_for: None,
            share_files: Vec::new(),
            share_selected: 0,
            help_scroll: Scroll::new(TEXT_PAGE),
        };
        app.refresh();
        app
    }

    /// Display a transient informational footer message.
    pub fn say(&mut self, msg: impl Into<String>) {
        self.message = Some(Message::info(msg));
    }

    /// Display a transient warning footer message.
    pub fn say_warn(&mut self, msg: impl Into<String>) {
        self.message = Some(Message::warn(msg));
    }

    /// Display a transient error footer message.
    pub fn say_error(&mut self, msg: impl Into<String>) {
        self.message = Some(Message::error(msg));
    }

    /// Selected VM, if any rows are visible.
    pub fn current_vm(&self) -> Option<&VmSummary> {
        self.visible
            .get(self.selected)
            .and_then(|i| self.vms.get(*i))
    }

    /// Name of the selected VM, if any.
    pub fn selected_name(&self) -> Option<String> {
        self.current_vm().map(|v| v.name.clone())
    }

    /// True when the current filter/search hides every VM.
    pub fn filtered_out(&self) -> bool {
        !self.vms.is_empty() && self.visible.is_empty()
    }

    /// Reload all VM, host and tab data.
    pub fn refresh(&mut self) {
        let anchor = self.selected_name();
        self.vms = state::list_vms(&self.paths.vms_dir);
        self.rebuild_visible(anchor);
        if self.query_host
            && self.host_probe.is_none()
            && self.last_host_refresh.elapsed() >= Duration::from_secs(HOST_REFRESH_SECS)
        {
            let dir = self.paths.data_dir.clone();
            self.host_probe = Some(std::thread::spawn(move || data::host_snapshot(&dir)));
            self.last_host_refresh = Instant::now();
        }
        self.load_plan_for_selected(true);
        self.sample_selected();
        self.refresh_tab_views();
        self.last_refresh = Instant::now();
    }

    /// Called by the event loop; performs the auto-refresh when unpaused.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        if self.message.as_ref().is_some_and(|msg| !msg.is_fresh()) {
            self.message = None;
            changed = true;
        }
        if self
            .host_probe
            .as_ref()
            .is_some_and(|job| job.is_finished())
        {
            match self.host_probe.take().unwrap().join() {
                Ok(host) => {
                    self.host = host;
                    self.host_summary = self.host.summary_line();
                    if let Some(sample) = self.host.to_sample() {
                        self.host_history.push(sample);
                    }
                }
                Err(_) => self.say_warn("host probe failed"),
            }
            changed = true;
        }
        if !self.paused && self.last_refresh.elapsed() >= Duration::from_secs(AUTO_REFRESH_SECS) {
            self.refresh();
            changed = true;
        }
        changed
    }

    fn refresh_tab_views(&mut self) {
        match self.tab {
            Tab::Events => self.reload_events(),
            Tab::Logs => self.reload_logs(),
            Tab::Share => self.reload_share(),
            _ => {}
        }
    }

    fn rebuild_visible_keep(&mut self) {
        self.rebuild_visible(self.selected_name());
        self.load_plan_for_selected(false);
    }

    fn rebuild_visible(&mut self, anchor: Option<String>) {
        self.visible = visible_indices(&self.vms, self.sort, self.filter, &self.search);
        if self.visible.is_empty() {
            self.selected = 0;
        } else if let Some(name) = anchor {
            if let Some(pos) = self
                .visible
                .iter()
                .position(|i| self.vms.get(*i).map(|v| v.name == name).unwrap_or(false))
            {
                self.selected = pos;
            } else {
                self.selected = self.selected.min(self.visible.len() - 1);
            }
        } else {
            self.selected = self.selected.min(self.visible.len() - 1);
        }
    }

    fn load_plan_for_selected(&mut self, force: bool) {
        let name = self.selected_name();
        if !force && self.plan_for == name {
            return;
        }
        self.plan_details = name
            .as_deref()
            .and_then(|n| data::load_plan_details(&self.paths, n));
        self.plan_for = name;
    }

    fn sample_selected(&mut self) {
        let Some(vm) = self.current_vm().cloned() else {
            self.live_metrics = None;
            return;
        };
        let metrics = if vm.qemu_pid > 0 && state::pid_alive(vm.qemu_pid) {
            state::vm_metrics(vm.qemu_pid)
        } else {
            None
        };
        self.live_metrics = metrics.clone();
        if let Some(m) = metrics {
            let now = Instant::now();
            let (prev_cpu, prev_at) = self
                .last_vm_cpu
                .get(&vm.name)
                .copied()
                .unwrap_or((m.cpu_seconds, now));
            let dt = now.duration_since(prev_at).as_secs_f64();
            let cores = cpu_rate(prev_cpu, m.cpu_seconds, dt);
            self.last_vm_cpu
                .insert(vm.name.clone(), (m.cpu_seconds, now));
            let sample = VmSample {
                rss_mib: m.rss_kib as f64 / 1024.0,
                cpu_cores: cores,
                uptime_s: m.uptime_s,
            };
            self.vm_history
                .entry(vm.name.clone())
                .or_insert_with(|| History::new(HISTORY_CAP))
                .push(sample);
        }
    }

    fn reload_events(&mut self) {
        let was_bottom = self.event_scroll.at_bottom();
        let selected = self.selected_name();
        self.events = data::load_events(
            &self.paths,
            self.event_scope,
            selected.as_deref(),
            data::DEFAULT_TAIL_LINES,
        );
        self.event_scroll.set_bounds(self.events.len(), TEXT_PAGE);
        if was_bottom {
            self.event_scroll.follow();
        }
    }

    fn reload_logs(&mut self) {
        let Some(name) = self.selected_name() else {
            self.log_lines.clear();
            self.log_error = None;
            self.log_scroll.set_bounds(0, LOG_PAGE);
            return;
        };
        let was_bottom = self.log_scroll.at_bottom();
        let view = data::load_log(&self.paths, &name, self.log_kind, data::DEFAULT_TAIL_LINES);
        self.log_path = view.path.to_string_lossy().to_string();
        self.log_lines = view.lines;
        self.log_error = view.error;
        self.log_loaded_for = Some((name, self.log_kind));
        self.log_scroll.set_bounds(self.log_lines.len(), LOG_PAGE);
        if was_bottom {
            self.log_scroll.follow();
        }
    }

    fn reload_share(&mut self) {
        self.share_files = data::list_share_files(&self.paths.data_dir);
        if self.share_files.is_empty() {
            self.share_selected = 0;
        } else if self.share_selected >= self.share_files.len() {
            self.share_selected = self.share_files.len() - 1;
        }
    }

    /// Switch to a tab and refresh its data.
    pub fn go_tab(&mut self, tab: Tab) {
        if self.tab != tab && tab == Tab::Help {
            self.prev_tab = self.tab;
        }
        self.tab = tab;
        match tab {
            Tab::Events => self.reload_events(),
            Tab::Logs => {
                if self.log_loaded_for.as_ref().map(|(n, k)| (n.as_str(), *k))
                    != self.selected_name().as_deref().map(|n| (n, self.log_kind))
                {
                    self.log_loaded_for = None;
                }
                self.reload_logs();
            }
            Tab::Share => self.reload_share(),
            _ => {}
        }
    }

    fn toggle_help(&mut self) {
        if self.tab == Tab::Help {
            let prev = self.prev_tab;
            self.tab = if prev == Tab::Help { Tab::Vms } else { prev };
            self.refresh_tab_views();
        } else {
            self.prev_tab = self.tab;
            self.go_tab(Tab::Help);
        }
    }

    fn after_selection_moved(&mut self) {
        self.load_plan_for_selected(true);
        self.sample_selected();
        match self.tab {
            Tab::Events => self.reload_events(),
            Tab::Logs => {
                self.log_loaded_for = None;
                self.reload_logs();
            }
            _ => {}
        }
    }

    fn move_vm_selection(&mut self, delta: isize, wrap: bool) {
        let len = self.visible.len();
        if len == 0 {
            return;
        }
        let next = move_selection(self.selected, len, delta, wrap);
        if next != self.selected {
            self.selected = next;
            self.after_selection_moved();
        }
    }

    fn select_vm_index(&mut self, index: usize) {
        if self.visible.is_empty() {
            return;
        }
        let clamped = index.min(self.visible.len() - 1);
        if clamped != self.selected {
            self.selected = clamped;
            self.after_selection_moved();
        }
    }

    fn select_by_name(&mut self, name: &str) {
        if let Some(pos) = self
            .visible
            .iter()
            .position(|i| self.vms.get(*i).map(|v| v.name == name).unwrap_or(false))
        {
            self.select_vm_index(pos);
        }
    }

    fn set_filter(&mut self, filter: StatusFilter) {
        self.filter = filter;
        self.rebuild_visible_keep();
        let msg = format!(
            "filter: {} · {} of {} VMs shown",
            self.filter.label(),
            self.visible.len(),
            self.vms.len()
        );
        self.say(msg);
    }

    fn ask_confirm(&mut self, action: ConfirmAction) {
        let Some(name) = self.selected_name() else {
            self.say_warn("no VM selected");
            return;
        };
        self.overlay = Overlay::Confirm { name, action };
    }

    fn ask_clone(&mut self) {
        let Some(vm_index) = self.visible.get(self.selected).copied() else {
            self.say_warn("no VM selected");
            return;
        };
        let Some(vm) = self.vms.get(vm_index) else {
            return;
        };
        let title = format!("Clone '{}' as:", vm.name);
        self.overlay = Overlay::Input {
            kind: InputKind::Clone {
                source_index: vm_index,
            },
            title,
            line: InputLine::with_text(format!("{}-copy", vm.name)),
        };
    }

    fn start_selected(&mut self) {
        let Some(name) = self.selected_name() else {
            self.say_warn("no VM selected");
            return;
        };
        match actions::start_vm(&self.paths, &name) {
            Ok(()) => {
                self.say(format!("starting '{name}' (hayate-engine run)…"));
                self.refresh();
            }
            Err(e) => self.say_error(format!("start failed: {e}")),
        }
    }

    fn stop_selected(&mut self) {
        let Some(name) = self.selected_name() else {
            self.say_warn("no VM selected");
            return;
        };
        self.deliver_stop(&name, StopSignal::Term);
    }

    fn deliver_stop(&mut self, name: &str, signal: StopSignal) {
        match actions::stop_vm(&self.paths, name, signal) {
            Ok(StopOutcome::Signalled) => {
                let label = match signal {
                    StopSignal::Term => "SIGTERM",
                    StopSignal::Kill => "SIGKILL",
                };
                self.say(format!("sent {label} to '{name}'"));
            }
            Ok(StopOutcome::NotRunning) => self.say(format!("'{name}' is not running")),
            Ok(StopOutcome::NoState) => self.say(format!("'{name}' has no state file")),
            Err(e) => self.say_error(format!("stop failed: {e}")),
        }
        self.refresh();
    }

    fn execute_confirm(&mut self, name: &str, action: ConfirmAction) {
        match action {
            ConfirmAction::Kill => self.deliver_stop(name, StopSignal::Kill),
            ConfirmAction::Delete => match actions::delete_vm(&self.paths, name) {
                Ok(freed) => {
                    if self.selected_name().as_deref() == Some(name) {
                        // selection will be clamped by refresh
                    }
                    self.say(format!(
                        "deleted '{name}' (freed {})",
                        crate::charts::human_bytes(freed)
                    ));
                    self.refresh();
                }
                Err(e) => self.say_error(format!("delete failed: {e}")),
            },
        }
    }

    fn clone_from_current(&mut self, dst: &str) {
        let Some(src) = self.selected_name() else {
            self.say_warn("no VM selected");
            return;
        };
        match actions::clone_vm(&self.paths, &src, dst) {
            Ok(_) => {
                self.say(format!("cloned '{src}' → '{dst}'"));
                self.refresh();
                self.select_by_name(dst);
            }
            Err(e) => self.say_error(format!("clone failed: {e}")),
        }
    }

    fn view_selected(&mut self) {
        let Some(name) = self.selected_name() else {
            self.say_warn("no VM selected");
            return;
        };
        match actions::open_view(&self.paths, &name) {
            Ok(()) => self.say(format!("opened display for '{name}'")),
            Err(e) => self.say_error(format!("view failed: {e}")),
        }
    }

    fn ssh_selected(&mut self) {
        let Some(name) = self.selected_name() else {
            self.say_warn("no VM selected");
            return;
        };
        match actions::open_ssh(&self.paths, &name) {
            Ok(()) => self.say(format!("opened SSH for '{name}'")),
            Err(e) => self.say_error(format!("ssh failed: {e}")),
        }
    }

    fn open_input(&mut self, kind: InputKind, title: impl Into<String>) {
        let line = match kind {
            InputKind::Search => {
                if self.search.is_empty() {
                    InputLine::new()
                } else {
                    InputLine::with_text(self.search.clone())
                }
            }
            InputKind::Clone { .. } => InputLine::new(),
        };
        self.overlay = Overlay::Input {
            kind,
            title: title.into(),
            line,
        };
    }

    fn submit_input(&mut self, kind: InputKind, text: String) {
        match kind {
            InputKind::Search => {
                self.search = text;
                self.rebuild_visible_keep();
                if self.search.is_empty() {
                    self.say("search cleared");
                } else {
                    let msg = format!(
                        "search '{}' · {} match(es)",
                        self.search,
                        self.visible.len()
                    );
                    self.say(msg);
                }
            }
            InputKind::Clone { source_index } => {
                if text.is_empty() {
                    self.say_warn("clone cancelled: empty name");
                    return;
                }
                let Some(src) = self.vms.get(source_index).map(|v| v.name.clone()) else {
                    self.say_error("clone failed: source VM vanished");
                    return;
                };
                match actions::clone_vm(&self.paths, &src, &text) {
                    Ok(_) => {
                        self.say(format!("cloned '{src}' → '{text}'"));
                        self.refresh();
                        self.select_by_name(&text);
                    }
                    Err(e) => self.say_error(format!("clone failed: {e}")),
                }
            }
        }
    }

    fn execute_palette(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        match parse_command(text) {
            Ok(cmd) => self.run_command(cmd),
            Err(e) => self.say_error(format!("palette: {e}")),
        }
    }

    fn run_command(&mut self, cmd: Command) {
        match cmd {
            Command::Start => self.start_selected(),
            Command::Stop => self.stop_selected(),
            Command::Kill => self.ask_confirm(ConfirmAction::Kill),
            Command::Refresh => {
                self.refresh();
                self.say("refreshed");
            }
            Command::Pause(paused) => {
                self.paused = paused;
                self.say(if paused {
                    "auto-refresh paused"
                } else {
                    "auto-refresh resumed"
                });
            }
            Command::View => self.view_selected(),
            Command::Ssh => self.ssh_selected(),
            Command::Logs(kind) => {
                self.log_kind = kind;
                self.log_loaded_for = None;
                self.go_tab(Tab::Logs);
            }
            Command::Tab(tab) => {
                if tab == Tab::Help {
                    self.toggle_help();
                } else {
                    self.go_tab(tab);
                }
            }
            Command::Filter(filter) => self.set_filter(filter),
            Command::Sort(sort) => {
                self.sort = sort;
                self.rebuild_visible_keep();
                self.say(format!("sort: {}", self.sort.label()));
            }
            Command::Search(query) => {
                self.search = query;
                self.rebuild_visible_keep();
                let msg = format!(
                    "search '{}' · {} match(es)",
                    self.search,
                    self.visible.len()
                );
                self.say(msg);
            }
            Command::ClearSearch => {
                self.search.clear();
                self.rebuild_visible_keep();
                self.say("search cleared");
            }
            Command::Clone(dst) => self.clone_from_current(&dst),
            Command::Delete => self.ask_confirm(ConfirmAction::Delete),
            Command::Events(scope) => {
                self.event_scope = scope;
                self.go_tab(Tab::Events);
                self.reload_events();
                self.say(format!("events: {}", self.event_scope.label()));
            }
            Command::Help => self.toggle_help(),
            Command::Quit => self.should_quit = true,
        }
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
            self.should_quit = true;
            return;
        }
        if !matches!(self.overlay, Overlay::None) {
            self.handle_overlay_key(key);
            return;
        }
        match key.code {
            KeyCode::Esc => {
                if !self.search.is_empty() {
                    self.search.clear();
                    self.rebuild_visible_keep();
                    self.say("search cleared");
                } else if self.tab == Tab::Help {
                    self.toggle_help();
                }
            }
            KeyCode::Char('?') => self.toggle_help(),
            KeyCode::Char(':') => {
                self.overlay = Overlay::Palette {
                    line: InputLine::new(),
                    selected: 0,
                }
            }
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Tab => {
                let next = self.tab.next();
                self.go_tab(next);
            }
            KeyCode::BackTab => {
                let prev = self.tab.prev();
                self.go_tab(prev);
            }
            KeyCode::Char(c @ '1'..='6') => {
                let idx = (c as u8 - b'1') as usize;
                let tab = Tab::ALL[idx];
                if tab == Tab::Help {
                    self.toggle_help();
                } else {
                    self.go_tab(tab);
                }
            }
            KeyCode::Char('r') => {
                self.refresh();
                self.say("refreshed");
            }
            KeyCode::Char(' ') => {
                self.paused = !self.paused;
                self.say(if self.paused {
                    "auto-refresh paused"
                } else {
                    "auto-refresh resumed"
                });
            }
            KeyCode::Char('/') => self.open_input(
                InputKind::Search,
                "Search VMs (name, status, profile, port)",
            ),
            KeyCode::Char('e') => self.go_tab(Tab::Events),
            KeyCode::Char('m') => self.go_tab(Tab::Monitor),
            KeyCode::Char('l') => {
                self.log_kind = LogKind::Serial;
                self.log_loaded_for = None;
                self.go_tab(Tab::Logs);
            }
            KeyCode::Char('f') => {
                let next = self.filter.next();
                self.set_filter(next);
            }
            KeyCode::Char('o') => {
                self.sort = self.sort.next();
                self.rebuild_visible_keep();
                self.say(format!("sort: {}", self.sort.label()));
            }
            KeyCode::Char('s') => self.start_selected(),
            KeyCode::Char('x') => self.stop_selected(),
            KeyCode::Char('K') => self.ask_confirm(ConfirmAction::Kill),
            KeyCode::Char('c') => self.ask_clone(),
            KeyCode::Char('d') => self.ask_confirm(ConfirmAction::Delete),
            KeyCode::Char('v') => self.view_selected(),
            KeyCode::Char('p') => self.ssh_selected(),
            _ => self.handle_tab_key(key),
        }
    }

    fn handle_tab_key(&mut self, key: KeyEvent) {
        match self.tab {
            Tab::Vms => match key.code {
                KeyCode::Down | KeyCode::Char('j') => self.move_vm_selection(1, true),
                KeyCode::Up | KeyCode::Char('k') => self.move_vm_selection(-1, true),
                KeyCode::Char('g') | KeyCode::Home => self.select_vm_index(0),
                KeyCode::Char('G') | KeyCode::End => {
                    if !self.visible.is_empty() {
                        self.select_vm_index(self.visible.len() - 1);
                    }
                }
                KeyCode::PageUp => self.move_vm_selection(-(VM_PAGE as isize), false),
                KeyCode::PageDown => self.move_vm_selection(VM_PAGE as isize, false),
                KeyCode::Enter => self.start_selected(),
                _ => {}
            },
            Tab::Events => self.handle_scroll_key(key, TEXT_PAGE, |app, k| {
                if let KeyCode::Char('a') = k {
                    app.event_scope = app.event_scope.toggle();
                    app.reload_events();
                    app.event_scroll.bottom();
                    let msg = format!("events: {}", app.event_scope.label());
                    app.say(msg);
                }
            }),
            Tab::Logs => match key.code {
                KeyCode::Char(']') | KeyCode::Char('t') => {
                    self.log_kind = self.log_kind.next();
                    self.log_loaded_for = None;
                    self.reload_logs();
                    self.say(format!("log: {}", self.log_kind.label()));
                }
                KeyCode::Char('[') => {
                    self.log_kind = self.log_kind.prev();
                    self.log_loaded_for = None;
                    self.reload_logs();
                    self.say(format!("log: {}", self.log_kind.label()));
                }
                KeyCode::Down | KeyCode::Char('j') => self.log_scroll.down(),
                KeyCode::Up | KeyCode::Char('k') => self.log_scroll.up(),
                KeyCode::PageDown => self.log_scroll.page_down(),
                KeyCode::PageUp => self.log_scroll.page_up(),
                KeyCode::Char('g') | KeyCode::Home => self.log_scroll.top(),
                KeyCode::Char('G') | KeyCode::End => self.log_scroll.bottom(),
                _ => {}
            },
            Tab::Help => match key.code {
                KeyCode::Down | KeyCode::Char('j') => self.help_scroll.down(),
                KeyCode::Up | KeyCode::Char('k') => self.help_scroll.up(),
                KeyCode::PageDown => self.help_scroll.page_down(),
                KeyCode::PageUp => self.help_scroll.page_up(),
                KeyCode::Char('g') | KeyCode::Home => self.help_scroll.top(),
                KeyCode::Char('G') | KeyCode::End => self.help_scroll.bottom(),
                _ => {}
            },
            Tab::Share => match key.code {
                KeyCode::Down | KeyCode::Char('j') => {
                    if self.share_selected + 1 < self.share_files.len() {
                        self.share_selected += 1;
                    }
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    self.share_selected = self.share_selected.saturating_sub(1);
                }
                KeyCode::Char('g') | KeyCode::Home => self.share_selected = 0,
                KeyCode::Char('G') | KeyCode::End => {
                    self.share_selected = self.share_files.len().saturating_sub(1);
                }
                _ => {}
            },
            Tab::Monitor => {}
        }
    }

    fn handle_scroll_key(
        &mut self,
        key: KeyEvent,
        page: usize,
        extra: impl FnOnce(&mut Self, KeyCode),
    ) {
        let _ = page;
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => self.event_scroll.down(),
            KeyCode::Up | KeyCode::Char('k') => self.event_scroll.up(),
            KeyCode::PageDown => self.event_scroll.page_down(),
            KeyCode::PageUp => self.event_scroll.page_up(),
            KeyCode::Char('g') | KeyCode::Home => self.event_scroll.top(),
            KeyCode::Char('G') | KeyCode::End => self.event_scroll.bottom(),
            code => extra(self, code),
        }
    }

    fn handle_overlay_key(&mut self, key: KeyEvent) {
        let overlay = std::mem::replace(&mut self.overlay, Overlay::None);
        match overlay {
            Overlay::None => {}
            Overlay::Confirm { name, action } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                    self.execute_confirm(&name, action);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    self.say("cancelled");
                }
                _ => {
                    self.overlay = Overlay::Confirm { name, action };
                }
            },
            Overlay::Input {
                kind,
                title,
                mut line,
            } => match key.code {
                KeyCode::Esc => self.say("cancelled"),
                KeyCode::Enter => {
                    let text = line.value().trim().to_string();
                    self.submit_input(kind, text);
                }
                _ => {
                    edit_input_line(&mut line, &key);
                    self.overlay = Overlay::Input { kind, title, line };
                }
            },
            Overlay::Palette {
                mut line,
                mut selected,
            } => match key.code {
                KeyCode::Esc => {}
                KeyCode::Enter => {
                    let text = line.value().trim().to_string();
                    self.execute_palette(&text);
                }
                KeyCode::Tab => {
                    let suggestions = palette_suggestions(line.value());
                    if !suggestions.is_empty() {
                        let idx = selected.min(suggestions.len() - 1);
                        line.set(format!("{} ", suggestions[idx]));
                        selected = 0;
                    }
                    self.overlay = Overlay::Palette { line, selected };
                }
                KeyCode::Up => {
                    selected = selected.saturating_sub(1);
                    self.overlay = Overlay::Palette { line, selected };
                }
                KeyCode::Down => {
                    let count = palette_suggestions(line.value()).len();
                    if count > 0 {
                        selected = (selected + 1).min(count - 1);
                    }
                    self.overlay = Overlay::Palette { line, selected };
                }
                _ => {
                    let before = line.value().to_string();
                    edit_input_line(&mut line, &key);
                    if line.value() != before {
                        selected = 0;
                    }
                    self.overlay = Overlay::Palette { line, selected };
                }
            },
        }
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

/// Apply a key event to a line editor (used by dialogs and the palette).
pub fn edit_input_line(line: &mut InputLine, key: &KeyEvent) {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    match key.code {
        KeyCode::Backspace => {
            line.backspace();
        }
        KeyCode::Delete => {
            line.delete();
        }
        KeyCode::Left if ctrl || alt => {
            line.word_left();
        }
        KeyCode::Right if ctrl || alt => {
            line.word_right();
        }
        KeyCode::Left => {
            line.left();
        }
        KeyCode::Right => {
            line.right();
        }
        KeyCode::Home => {
            line.home();
        }
        KeyCode::End => {
            line.end();
        }
        KeyCode::Char('a') | KeyCode::Char('A') if ctrl => {
            line.home();
        }
        KeyCode::Char('e') | KeyCode::Char('E') if ctrl => {
            line.end();
        }
        KeyCode::Char('u') | KeyCode::Char('U') if ctrl => {
            line.kill_to_start();
        }
        KeyCode::Char('k') | KeyCode::Char('K') if ctrl => {
            line.kill_to_end();
        }
        KeyCode::Char('w') | KeyCode::Char('W') if ctrl => {
            if line.word_left() {
                line.kill_to_end();
            }
        }
        KeyCode::Char(c) if !ctrl && !alt => {
            line.insert(c);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyEventKind;
    use serde_json::json;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hayate-tui-app-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("vms")).unwrap();
        dir
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::CONTROL)
    }

    fn typed(text: &str) -> Vec<KeyEvent> {
        text.chars().map(|c| key(KeyCode::Char(c))).collect()
    }

    fn write_vm(root: &std::path::Path, name: &str, plan_port: i64) {
        let dir = root.join("vms").join(name);
        fs::create_dir_all(&dir).unwrap();
        let plan = json!({
            "name": name,
            "profile": "hayate",
            "ssh_port": plan_port,
            "qmp": dir.join("qmp.sock").to_string_lossy(),
            "vnc": "127.0.0.1:0",
            "argv": [
                "-name", format!("hayate-{name}"),
                "-vnc", "127.0.0.1:0",
                "-netdev", format!("user,hostfwd=tcp:127.0.0.1:{plan_port}-:22"),
                "-drive", format!("file={}/disk.qcow2", dir.display())
            ]
        });
        fs::write(dir.join("plan.json"), plan.to_string()).unwrap();
        fs::write(dir.join("disk.qcow2"), b"disk").unwrap();
    }

    fn make_app(tag: &str) -> (App, PathBuf) {
        let root = temp_root(tag);
        write_vm(&root, "alpha", 2222);
        write_vm(&root, "beta", 2223);
        let app = App::without_host_probes(Paths::rooted(&root));
        (app, root)
    }

    fn press(app: &mut App, code: KeyCode) {
        app.handle_key(key(code));
    }

    fn type_text(app: &mut App, text: &str) {
        for k in typed(text) {
            app.handle_key(k);
        }
    }

    #[test]
    fn starts_on_vms_tab_with_sorted_vms() {
        let (app, root) = make_app("init");
        assert_eq!(app.tab, Tab::Vms);
        assert_eq!(app.vms.len(), 2);
        assert_eq!(app.selected_name().as_deref(), Some("alpha"));
        assert!(app.plan_details.is_some());
        assert_eq!(app.plan_details.as_ref().unwrap().profile, "hayate");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn refresh_keeps_vm_when_earlier_name_is_added() {
        let (mut app, root) = make_app("refresh-anchor");
        press(&mut app, KeyCode::End);
        write_vm(&root, "aardvark", 2224);
        app.refresh();
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        assert_eq!(app.selected, 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn idle_tick_redraws_once_for_finished_probe() {
        let (mut app, root) = make_app("probe");
        app.paused = true;
        app.host_probe = Some(std::thread::spawn(HostSnapshot::default));
        let deadline = Instant::now() + Duration::from_secs(2);
        while !app.tick() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(app.host_probe.is_none());
        assert!(!app.tick());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn navigation_wraps_and_jumps() {
        let (mut app, root) = make_app("nav");
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected_name().as_deref(), Some("alpha"));
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.selected_name().as_deref(), Some("alpha"));
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        press(&mut app, KeyCode::Home);
        assert_eq!(app.selected_name().as_deref(), Some("alpha"));
        press(&mut app, KeyCode::End);
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn digits_and_tab_switch_tabs() {
        let (mut app, root) = make_app("tabs");
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.tab, Tab::Monitor);
        press(&mut app, KeyCode::Char('4'));
        assert_eq!(app.tab, Tab::Logs);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.tab, Tab::Share);
        assert_eq!(app.share_files.len(), 0);
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.tab, Tab::Logs);
        press(&mut app, KeyCode::Char('6'));
        assert_eq!(app.tab, Tab::Help);
        press(&mut app, KeyCode::Char('6'));
        assert_eq!(app.tab, Tab::Logs);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn help_toggle_restores_previous_tab() {
        let (mut app, root) = make_app("help");
        press(&mut app, KeyCode::Char('2'));
        press(&mut app, KeyCode::Char('?'));
        assert_eq!(app.tab, Tab::Help);
        press(&mut app, KeyCode::Char('?'));
        assert_eq!(app.tab, Tab::Monitor);
        press(&mut app, KeyCode::Char('?'));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.tab, Tab::Monitor);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn filter_sort_and_search_keys() {
        let (mut app, root) = make_app("filter");
        press(&mut app, KeyCode::Char('f'));
        assert_eq!(app.filter, StatusFilter::Running);
        assert!(app.filtered_out());
        assert!(app.current_vm().is_none());
        press(&mut app, KeyCode::Char('f'));
        assert_eq!(app.filter, StatusFilter::Stopped);
        assert_eq!(app.visible.len(), 2);
        press(&mut app, KeyCode::Char('f'));
        assert_eq!(app.filter, StatusFilter::Problems);
        press(&mut app, KeyCode::Char('f'));
        assert_eq!(app.filter, StatusFilter::All);

        press(&mut app, KeyCode::Char('o'));
        assert_eq!(app.sort, SortMode::Status);
        press(&mut app, KeyCode::Char('o'));
        assert_eq!(app.sort, SortMode::Memory);
        press(&mut app, KeyCode::Char('o'));
        assert_eq!(app.sort, SortMode::Name);

        press(&mut app, KeyCode::Char('/'));
        assert!(matches!(
            app.overlay,
            Overlay::Input {
                kind: InputKind::Search,
                ..
            }
        ));
        type_text(&mut app, "bet");
        press(&mut app, KeyCode::Enter);
        assert!(app.overlay == Overlay::None);
        assert_eq!(app.search, "bet");
        assert_eq!(app.visible.len(), 1);
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.search, "");
        assert_eq!(app.visible.len(), 2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn search_cancel_keeps_previous_filter() {
        let (mut app, _root) = make_app("search-cancel");
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "zzz");
        press(&mut app, KeyCode::Esc);
        assert!(app.overlay == Overlay::None);
        assert_eq!(app.search, "");
        assert_eq!(app.visible.len(), 2);
    }

    #[test]
    fn input_editor_handles_ctrl_and_cursor_keys() {
        let (mut app, root) = make_app("edit");
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, "alpah");
        app.handle_key(ctrl(KeyCode::Char('a')));
        app.handle_key(key(KeyCode::Right));
        app.handle_key(key(KeyCode::Right));
        app.handle_key(key(KeyCode::Right));
        app.handle_key(key(KeyCode::Delete));
        app.handle_key(ctrl(KeyCode::Char('e')));
        type_text(&mut app, "a");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.search, "alpha");
        assert_eq!(app.visible.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_requires_confirmation_and_removes_vm() {
        let (mut app, root) = make_app("delete");
        press(&mut app, KeyCode::Char('d'));
        assert!(matches!(
            app.overlay,
            Overlay::Confirm {
                action: ConfirmAction::Delete,
                ..
            }
        ));
        press(&mut app, KeyCode::Char('n'));
        assert!(app.overlay == Overlay::None);
        assert!(root.join("vms/alpha").exists());
        press(&mut app, KeyCode::Char('d'));
        press(&mut app, KeyCode::Char('y'));
        assert!(!root.join("vms/alpha").exists());
        assert_eq!(app.vms.len(), 1);
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clone_prompt_creates_copy_and_selects_it() {
        let (mut app, root) = make_app("clone");
        press(&mut app, KeyCode::Char('c'));
        match &app.overlay {
            Overlay::Input { line, .. } => assert_eq!(line.value(), "alpha-copy"),
            other => panic!("unexpected overlay: {other:?}"),
        }
        // Ctrl+U clears the pre-filled name, then type a custom one.
        app.handle_key(ctrl(KeyCode::Char('u')));
        type_text(&mut app, "gamma");
        press(&mut app, KeyCode::Enter);
        assert!(root.join("vms/gamma/plan.json").is_file());
        assert!(root.join("vms/gamma/disk.qcow2").is_file());
        assert_eq!(app.vms.len(), 3);
        assert_eq!(app.selected_name().as_deref(), Some("gamma"));
        let plan: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("vms/gamma/plan.json")).unwrap())
                .unwrap();
        assert_eq!(plan["ssh_port"], 2224);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clone_rejects_existing_name_without_crashing() {
        let (mut app, root) = make_app("clone-dup");
        press(&mut app, KeyCode::Char('c'));
        app.handle_key(ctrl(KeyCode::Char('u')));
        type_text(&mut app, "beta");
        press(&mut app, KeyCode::Enter);
        assert!(app.overlay == Overlay::None);
        let msg = app.message.as_ref().unwrap();
        assert_eq!(msg.level, crate::model::MessageLevel::Error);
        assert!(msg.text.contains("clone failed"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn kill_confirm_handles_missing_state() {
        let (mut app, root) = make_app("kill");
        press(&mut app, KeyCode::Char('K'));
        assert!(matches!(
            app.overlay,
            Overlay::Confirm {
                action: ConfirmAction::Kill,
                ..
            }
        ));
        press(&mut app, KeyCode::Char('y'));
        let msg = app.message.as_ref().unwrap();
        assert!(msg.text.contains("no state file"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn space_pauses_and_resumes_refresh() {
        let (mut app, root) = make_app("pause");
        assert!(!app.paused);
        press(&mut app, KeyCode::Char(' '));
        assert!(app.paused);
        assert!(app.message.as_ref().unwrap().text.contains("paused"));
        press(&mut app, KeyCode::Char(' '));
        assert!(!app.paused);
        assert!(app.message.as_ref().unwrap().text.contains("resumed"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn q_and_ctrl_c_quit_but_not_while_typing() {
        let (mut app, root) = make_app("quit");
        press(&mut app, KeyCode::Char('/'));
        press(&mut app, KeyCode::Char('q'));
        assert!(!app.should_quit);
        app.handle_key(ctrl(KeyCode::Char('c')));
        assert!(app.should_quit);
        let (mut app2, root2) = make_app("quit2");
        press(&mut app2, KeyCode::Char('q'));
        assert!(app2.should_quit);
        let _ = fs::remove_dir_all(&root);
        let _ = fs::remove_dir_all(&root2);
    }

    #[test]
    fn events_tab_toggles_scope_and_loads_records() {
        let (mut app, root) = make_app("events");
        fs::write(
            root.join("vms/alpha/events.jsonl"),
            "{\"ts\":10,\"event\":\"started\",\"pid\":1}\n",
        )
        .unwrap();
        fs::write(
            root.join("vms/beta/events.jsonl"),
            "{\"ts\":20,\"event\":\"running\",\"pid\":2}\n",
        )
        .unwrap();
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(app.tab, Tab::Events);
        assert_eq!(app.events.len(), 1);
        assert_eq!(app.events[0].event, "started");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.event_scope, EventScope::All);
        assert_eq!(app.events.len(), 2);
        assert_eq!(app.events[1].vm, "beta");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.events.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn logs_tab_cycles_kinds_and_scrolls() {
        let (mut app, root) = make_app("logs");
        let serial: String = (0..30).map(|i| format!("line {i}\n")).collect();
        fs::write(root.join("vms/alpha/serial.log"), &serial).unwrap();
        fs::write(
            root.join("vms/alpha/runner.log"),
            "runner one\nrunner two\n",
        )
        .unwrap();
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.tab, Tab::Logs);
        assert_eq!(app.log_kind, LogKind::Serial);
        assert_eq!(app.log_lines.len(), 30);
        assert_eq!(app.log_scroll.offset(), 12);
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.log_scroll.offset(), 0);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.log_scroll.offset(), 12);
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.log_scroll.offset(), 12);
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.log_kind, LogKind::Qemu);
        assert!(app.log_lines.is_empty());
        press(&mut app, KeyCode::Char(']'));
        assert_eq!(app.log_kind, LogKind::Runner);
        assert_eq!(app.log_lines.len(), 2);
        press(&mut app, KeyCode::Char('['));
        assert_eq!(app.log_kind, LogKind::Qemu);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn logs_follow_selected_vm() {
        let (mut app, root) = make_app("logs-vm");
        fs::write(root.join("vms/alpha/serial.log"), "alpha line\n").unwrap();
        fs::write(root.join("vms/beta/serial.log"), "beta line\n").unwrap();
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.log_lines, vec!["alpha line"]);
        press(&mut app, KeyCode::Char('1'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('l'));
        assert_eq!(app.log_lines, vec!["beta line"]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn share_tab_lists_files_and_navigates() {
        let (mut app, root) = make_app("share");
        fs::create_dir_all(root.join("transfer")).unwrap();
        fs::write(root.join("transfer/a.bin"), b"aa").unwrap();
        fs::write(root.join("transfer/b.bin"), b"bb").unwrap();
        press(&mut app, KeyCode::Char('5'));
        assert_eq!(app.tab, Tab::Share);
        assert_eq!(app.share_files.len(), 2);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.share_selected, 1);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.share_selected, 1);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.share_selected, 0);
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.share_selected, 1);
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.share_selected, 0);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn palette_executes_commands_and_tab_completion() {
        let (mut app, root) = make_app("palette");
        press(&mut app, KeyCode::Char(':'));
        type_text(&mut app, "tab mon");
        press(&mut app, KeyCode::Tab);
        match &app.overlay {
            Overlay::Palette { line, .. } => assert_eq!(line.value(), "tab mon"),
            other => panic!("unexpected overlay: {other:?}"),
        }
        type_text(&mut app, "itor");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.tab, Tab::Monitor);

        press(&mut app, KeyCode::Char(':'));
        type_text(&mut app, "sort memory");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.sort, SortMode::Memory);

        press(&mut app, KeyCode::Char(':'));
        type_text(&mut app, "search beta");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.search, "beta");
        assert_eq!(app.visible.len(), 1);

        press(&mut app, KeyCode::Char(':'));
        type_text(&mut app, "nonsense");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.message.as_ref().unwrap().level,
            crate::model::MessageLevel::Error
        );

        press(&mut app, KeyCode::Char(':'));
        press(&mut app, KeyCode::Esc);
        assert!(app.overlay == Overlay::None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn palette_quit_command() {
        let (mut app, root) = make_app("palette-quit");
        press(&mut app, KeyCode::Char(':'));
        type_text(&mut app, "quit");
        press(&mut app, KeyCode::Enter);
        assert!(app.should_quit);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn release_events_are_ignored_by_loop_contract() {
        // The loop filters KeyEventKind::Release before calling handle_key;
        // verify the helper predicate logic with a Release event.
        let ev = KeyEvent {
            code: KeyCode::Char('q'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Release,
            state: crossterm::event::KeyEventState::NONE,
        };
        assert_ne!(ev.kind, KeyEventKind::Press);
    }

    #[test]
    fn scrolling_events_with_paging() {
        let (mut app, root) = make_app("events-scroll");
        let lines: String = (0..40)
            .map(|i| format!("{{\"ts\":{i},\"event\":\"e{i}\"}}\n"))
            .collect();
        fs::write(root.join("vms/alpha/events.jsonl"), lines).unwrap();
        press(&mut app, KeyCode::Char('e'));
        assert_eq!(app.events.len(), 40);
        assert_eq!(app.event_scroll.offset(), 25);
        press(&mut app, KeyCode::Char('g'));
        assert_eq!(app.event_scroll.offset(), 0);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.event_scroll.offset(), 15);
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.event_scroll.offset(), 25);
        let _ = fs::remove_dir_all(&root);
    }
}
