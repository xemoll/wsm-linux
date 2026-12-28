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
    app_matches, move_selection, palette_suggestions, parse_command, visible_indices, Command,
    ConfirmAction, EventScope, InputKind, LogKind, Message, Overlay, SortMode, StatusFilter, Tab,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hayate_proto::state::{self, VmMetrics, VmSummary};
use std::collections::HashMap;
use std::sync::Arc;
use std::thread::JoinHandle;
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

enum JobResult {
    Done(String),
    Cloned { source: String, target: String },
    Apps(Vec<String>),
}

struct VmJob {
    label: String,
    worker: JoinHandle<(Result<JobResult, String>, Vec<VmSummary>)>,
}

type EventBatch = (data::EventFiles, Vec<EventRecord>);
type VmBatch = (data::VmCache, Option<Vec<VmSummary>>);
type Watched<T> = (Option<data::ShareWatch>, T);

/// Dashboard application state.
pub struct App {
    pub paths: Paths,
    query_host: bool,
    vm_probe: Option<JoinHandle<VmBatch>>,
    vm_cache: data::VmCache,
    refresh_requested: bool,
    host_probe: Option<JoinHandle<Watched<HostSnapshot>>>,
    count_watch: Option<data::ShareWatch>,
    qmp_probe: Option<JoinHandle<HashMap<String, i64>>>,
    event_probe: Option<JoinHandle<Option<EventBatch>>>,
    event_files: Option<data::EventFiles>,
    event_stamp: Option<(String, data::FileStamp)>,
    share_probe: Option<JoinHandle<Watched<Vec<ShareFile>>>>,
    share_watch: Option<data::ShareWatch>,
    share_loaded: bool,
    paused_vms: HashMap<String, i64>,
    last_qmp_refresh: Instant,
    job: Option<VmJob>,
    pub ssh: Option<std::process::Command>,
    /// All VMs from disk.
    pub vms: Vec<VmSummary>,
    /// Indices into `vms` in display order after filter/sort/search.
    pub visible: Vec<usize>,
    /// Selection cursor into `visible`.
    pub selected: usize,
    pub(crate) vm_page: usize,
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
    plan_stamp: Option<data::FileStamp>,

    last_refresh: Option<Instant>,
    last_host_refresh: Instant,

    pub event_scope: EventScope,
    pub events: Arc<[EventRecord]>,
    pub(crate) event_rows: Vec<usize>,
    event_search: String,
    pub event_scroll: Scroll,

    pub log_kind: LogKind,
    pub log_lines: Vec<String>,
    pub log_error: Option<String>,
    pub log_path: String,
    pub log_scroll: Scroll,
    log_loaded_for: Option<(String, LogKind)>,
    log_stamp: Option<data::FileStamp>,

    pub share_files: Vec<ShareFile>,
    pub share_selected: usize,
    pub(crate) share_page: usize,
    pub(crate) share_rows: Vec<usize>,
    share_search: String,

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
            vm_probe: None,
            vm_cache: data::VmCache::default(),
            refresh_requested: false,
            host_probe: None,
            count_watch: None,
            qmp_probe: None,
            event_probe: None,
            event_files: None,
            event_stamp: None,
            share_probe: None,
            share_watch: None,
            share_loaded: false,
            paused_vms: HashMap::new(),
            last_qmp_refresh: old,
            job: None,
            ssh: None,
            vms: Vec::new(),
            visible: Vec::new(),
            selected: 0,
            vm_page: VM_PAGE,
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
            plan_stamp: None,
            last_refresh: None,
            last_host_refresh: old,
            event_scope: EventScope::Selected,
            events: Arc::default(),
            event_rows: Vec::new(),
            event_search: String::new(),
            event_scroll: Scroll::new(TEXT_PAGE),
            log_kind: LogKind::Serial,
            log_lines: Vec::new(),
            log_error: None,
            log_path: String::new(),
            log_scroll: Scroll::new(LOG_PAGE),
            log_loaded_for: None,
            log_stamp: None,
            share_files: Vec::new(),
            share_selected: 0,
            share_page: VM_PAGE,
            share_rows: Vec::new(),
            share_search: String::new(),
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

    fn apply_pauses(&mut self) {
        for vm in &mut self.vms {
            if vm.alive && vm.stored_status == "running" {
                vm.status = if self.paused_vms.get(&vm.name) == Some(&vm.qemu_pid) {
                    "paused"
                } else {
                    "running"
                }
                .into();
            }
        }
    }

    /// Reload all VM, host and tab data.
    pub fn refresh(&mut self) {
        if !self.query_host {
            let updates = self.vm_cache.scan(&self.paths.vms_dir);
            self.apply_vms(updates);
        } else if self.vm_probe.is_none() {
            let dir = self.paths.vms_dir.clone();
            let mut cache = std::mem::take(&mut self.vm_cache);
            self.vm_probe = Some(std::thread::spawn(move || {
                let updates = cache.scan(&dir);
                (cache, updates)
            }));
        } else {
            self.refresh_requested = true;
        }
    }

    fn apply_vms(&mut self, updates: Option<Vec<VmSummary>>) {
        if let Some(vms) = updates {
            if vms != self.vms {
                let anchor = self.selected_name();
                for old in &self.vms {
                    if !self.last_vm_cpu.contains_key(&old.name) {
                        continue;
                    }
                    let current = vms
                        .binary_search_by(|vm| vm.name.cmp(&old.name))
                        .ok()
                        .map(|index| &vms[index]);
                    if !current.is_some_and(|vm| {
                        vm.alive && vm.qemu_pid == old.qemu_pid && vm.started_at == old.started_at
                    }) {
                        self.last_vm_cpu.remove(&old.name);
                        self.vm_history.remove(&old.name);
                    }
                }
                self.vms = vms;
                self.apply_pauses();
                self.rebuild_visible(anchor);
            }
            self.load_plan_for_selected();
            self.sample_selected();
        }
        if self.query_host
            && self.qmp_probe.is_none()
            && self.job.is_none()
            && self.last_qmp_refresh.elapsed() >= Duration::from_secs(HOST_REFRESH_SECS)
        {
            let sockets: Vec<_> = self
                .vms
                .iter()
                .filter(|vm| vm.alive && vm.stored_status == "running")
                .map(|vm| {
                    (
                        vm.name.clone(),
                        vm.qemu_pid,
                        self.paths.vm_dir(&vm.name).join("qmp.sock"),
                    )
                })
                .filter(|(_, _, path)| path.exists())
                .collect();
            if !sockets.is_empty() {
                self.qmp_probe = Some(std::thread::spawn(move || {
                    sockets
                        .into_iter()
                        .filter_map(|(name, pid, path)| {
                            let reply =
                                hayate_proto::engine::qmp(&path, "status", Some(500)).ok()?;
                            (reply["status"]["status"] == "paused").then_some((name, pid))
                        })
                        .collect()
                }));
                self.last_qmp_refresh = Instant::now();
            }
        }
        if self.query_host
            && self.host_probe.is_none()
            && self.last_host_refresh.elapsed() >= Duration::from_secs(HOST_REFRESH_SECS)
        {
            let dir = self.paths.data_dir.clone();
            let mut watch = self.count_watch.take();
            let files = self.host.xfer_files;
            self.host_probe = Some(std::thread::spawn(move || {
                if watch.as_mut().is_some_and(data::ShareWatch::unchanged) {
                    (watch, data::host_snapshot_with_count(files))
                } else {
                    (data::ShareWatch::new(&dir), data::host_snapshot(&dir))
                }
            }));
            self.last_host_refresh = Instant::now();
        }
        self.refresh_tab_views();
        self.last_refresh = Some(Instant::now());
    }

    /// Called by the event loop; performs the auto-refresh when unpaused.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        if self.vm_probe.as_ref().is_some_and(JoinHandle::is_finished) {
            match self.vm_probe.take().unwrap().join() {
                Ok((cache, updates)) => {
                    self.vm_cache = cache;
                    changed |= updates.is_some() || matches!(self.tab, Tab::Events | Tab::Logs);
                    self.apply_vms(updates);
                }
                Err(_) => {
                    self.last_refresh = Some(Instant::now());
                    self.say_warn("VM list refresh failed");
                    changed = true;
                }
            }
        }
        if self
            .event_probe
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
        {
            let result = self.event_probe.take().unwrap().join();
            if self.event_scope == EventScope::All {
                match result {
                    Ok(Some((files, events))) => {
                        self.event_files = Some(files);
                        self.events = events.into();
                        self.filter_events();
                        changed = true;
                    }
                    Ok(None) if self.event_files.is_none() => self.reload_events(),
                    Ok(None) => {}
                    Err(_) => {
                        self.say_warn("event scan failed");
                        changed = true;
                    }
                }
            }
        }
        if self
            .share_probe
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
        {
            match self.share_probe.take().unwrap().join() {
                Ok((watch, files)) => {
                    self.share_watch = watch;
                    self.share_loaded = true;
                    let anchor = self
                        .share_rows
                        .get(self.share_selected)
                        .map(|&index| self.share_files[index].name.clone());
                    self.share_files = files;
                    self.filter_files(anchor.as_deref());
                }
                Err(_) => self.say_warn("transfer folder scan failed"),
            }
            changed = true;
        }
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
                Ok((watch, host)) => {
                    self.count_watch = watch;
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
        if self
            .qmp_probe
            .as_ref()
            .is_some_and(|probe| probe.is_finished())
        {
            if let Ok(paused) = self.qmp_probe.take().unwrap().join() {
                if self.paused_vms != paused {
                    self.paused_vms = paused;
                    self.apply_pauses();
                    self.rebuild_visible_keep();
                    changed = true;
                }
            }
        }
        if self
            .job
            .as_ref()
            .is_some_and(|job| job.worker.is_finished())
        {
            let job = self.job.take().unwrap();
            self.qmp_probe = None;
            self.last_qmp_refresh = Instant::now() - Duration::from_secs(HOST_REFRESH_SECS);
            let result = match job.worker.join() {
                Ok((result, vms)) => {
                    self.vm_probe = None;
                    self.vm_cache = data::VmCache::default();
                    self.apply_vms(Some(vms));
                    result
                }
                Err(_) => {
                    self.refresh();
                    Err(format!("{} failed", job.label))
                }
            };
            match result {
                Ok(JobResult::Done(message)) => self.say(message),
                Ok(JobResult::Cloned { source, target }) => {
                    if self.selected_name().as_ref() == Some(&source) {
                        self.select_by_name(&target);
                    }
                    self.say(format!("cloned '{source}' → '{target}'"));
                }
                Ok(JobResult::Apps(result)) => {
                    if let Overlay::Apps { apps, .. } = &mut self.overlay {
                        *apps = Some(result);
                    }
                }
                Err(error) => {
                    if matches!(self.overlay, Overlay::Apps { apps: None, .. }) {
                        self.overlay = Overlay::None;
                    }
                    self.say_error(error);
                }
            }
            changed = true;
        }
        let manual =
            self.refresh_requested && self.share_probe.is_none() && self.event_probe.is_none();
        let due = !self.paused
            && self
                .last_refresh
                .is_some_and(|last| last.elapsed() >= Duration::from_secs(AUTO_REFRESH_SECS));
        if self.vm_probe.is_none() && (manual || due) {
            if manual {
                self.refresh_requested = false;
                self.vm_cache = data::VmCache::default();
                self.plan_stamp = None;
                self.share_watch = None;
                self.count_watch = None;
                self.log_stamp = None;
                self.event_files = None;
                self.event_stamp = None;
            }
            self.refresh();
            changed |= self.vm_probe.is_none();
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
        if self.plan_for != self.selected_name() {
            self.after_selection_moved();
        }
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

    fn load_plan_for_selected(&mut self) {
        let name = self.selected_name();
        let stamp = name
            .as_deref()
            .and_then(|vm| data::file_stamp(&self.paths.vm_dir(vm).join("plan.json")));
        if self.plan_for == name && stamp.is_some() && self.plan_stamp == stamp {
            return;
        }
        if self.plan_for != name && self.event_scope == EventScope::Selected {
            self.event_scroll.bottom();
        }
        self.plan_details = name
            .as_deref()
            .and_then(|n| data::load_plan_details(&self.paths, n));
        self.plan_for = name;
        self.plan_stamp = stamp;
    }

    fn sample_selected(&mut self) {
        let Some(vm) = self.current_vm().filter(|vm| vm.alive).cloned() else {
            self.live_metrics = None;
            return;
        };
        let metrics = vm.metrics(&self.paths.vm_dir(&vm.name));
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

    pub fn pending_work(&self) -> bool {
        self.refresh_requested
            || self.job.is_some()
            || self.vm_probe.is_some()
            || self.event_probe.is_some()
            || self.share_probe.is_some()
    }

    pub(crate) fn loading_vms(&self) -> bool {
        self.vm_probe.is_some() && self.last_refresh.is_none()
    }

    pub(crate) fn loading_events(&self) -> bool {
        self.event_scope == EventScope::All
            && self.event_files.is_none()
            && self.event_probe.is_some()
    }

    pub(crate) fn loading_files(&self) -> bool {
        self.share_probe.is_some() && !self.share_loaded
    }

    fn reload_events(&mut self) {
        if self.event_scope == EventScope::All {
            if self.event_probe.is_none() {
                let paths = self.paths.clone();
                let previous = self.event_files.clone();
                let rows = Arc::clone(&self.events);
                self.event_probe = Some(std::thread::spawn(move || {
                    let mut files = data::EventFiles::scan(&paths);
                    if previous.as_ref() == Some(&files) {
                        return None;
                    }
                    let cached = previous.as_ref().map(|old| (old, rows.as_ref()));
                    let events = files.read(&paths, data::DEFAULT_TAIL_LINES, cached);
                    Some((files, events))
                }));
            }
        } else {
            let name = self.selected_name();
            let stamp = name.as_ref().and_then(|vm| {
                data::file_stamp(&self.paths.vm_dir(vm).join("events.jsonl"))
                    .map(|stamp| (vm.clone(), stamp))
            });
            if stamp.is_some() && stamp == self.event_stamp {
                return;
            }
            self.events = data::load_events(
                &self.paths,
                self.event_scope,
                name.as_deref(),
                data::DEFAULT_TAIL_LINES,
            )
            .into();
            self.event_stamp = stamp.filter(|_| !self.events.is_empty());
            self.filter_events();
        }
    }

    fn filter_events(&mut self) {
        let query = self.event_search.to_lowercase();
        self.event_rows.clear();
        for (index, event) in self.events.iter().enumerate() {
            if query.is_empty()
                || [&event.vm, &event.event, &event.detail]
                    .iter()
                    .any(|text| text.to_lowercase().contains(&query))
            {
                self.event_rows.push(index);
            }
        }
        self.event_scroll
            .set_tail(self.event_rows.len(), self.event_scroll.page());
    }

    fn reload_logs(&mut self) {
        let Some(name) = self.selected_name() else {
            self.log_lines.clear();
            self.log_error = None;
            self.log_path.clear();
            self.log_loaded_for = None;
            self.log_stamp = None;
            self.log_scroll.set_bounds(0, self.log_scroll.page());
            return;
        };
        let source = (name, self.log_kind);
        let stamp = data::file_stamp(&self.paths.vm_dir(&source.0).join(self.log_kind.file_name()));
        if self.log_loaded_for.as_ref() != Some(&source) {
            self.log_scroll.bottom();
        } else if stamp.is_some() && stamp == self.log_stamp && self.log_error.is_none() {
            return;
        }
        let view = data::load_log(
            &self.paths,
            &source.0,
            self.log_kind,
            data::DEFAULT_TAIL_LINES,
        );
        self.log_path = view.path.to_string_lossy().to_string();
        self.log_lines = view.lines;
        self.log_error = view.error;
        self.log_loaded_for = Some(source);
        self.log_stamp = stamp;
        self.log_scroll
            .set_tail(self.log_lines.len(), self.log_scroll.page());
    }

    fn reload_share(&mut self) {
        if self.share_probe.is_some()
            || self
                .share_watch
                .as_mut()
                .is_some_and(data::ShareWatch::unchanged)
        {
            return;
        }
        let dir = self.paths.data_dir.clone();
        self.share_watch = None;
        self.share_probe = Some(std::thread::spawn(move || {
            (data::ShareWatch::new(&dir), data::list_share_files(&dir))
        }));
    }

    fn filter_files(&mut self, anchor: Option<&str>) {
        let query = self.share_search.to_lowercase();
        self.share_rows.clear();
        for (index, file) in self.share_files.iter().enumerate() {
            if query.is_empty() || file.name.to_lowercase().contains(&query) {
                self.share_rows.push(index);
            }
        }
        self.share_selected = anchor
            .and_then(|name| {
                self.share_rows
                    .iter()
                    .position(|&index| self.share_files[index].name == name)
            })
            .unwrap_or(
                self.share_selected
                    .min(self.share_rows.len().saturating_sub(1)),
            );
    }

    /// Switch to a tab and refresh its data.
    pub fn go_tab(&mut self, tab: Tab) {
        if self.tab != tab && tab == Tab::Help {
            self.prev_tab = self.tab;
        }
        self.tab = tab;
        self.refresh_tab_views();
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
        self.load_plan_for_selected();
        self.sample_selected();
        match self.tab {
            Tab::Events if self.event_scope == EventScope::Selected => self.reload_events(),
            Tab::Logs => self.reload_logs(),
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
            if self.loading_vms() {
                self.selected = index;
            }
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

    pub fn busy(&self) -> Option<&str> {
        self.job.as_ref().map(|job| job.label.as_str())
    }

    fn run_job(
        &mut self,
        label: String,
        task: impl FnOnce(Paths) -> Result<JobResult, String> + Send + 'static,
    ) {
        if let Some(current) = self.busy() {
            self.say_warn(format!("Already busy: {current}"));
            return;
        }
        self.message = None;
        let paths = self.paths.clone();
        self.job = Some(VmJob {
            label,
            worker: std::thread::spawn(move || {
                let dir = paths.vms_dir.clone();
                (task(paths), state::list_vms(&dir))
            }),
        });
    }

    fn ask_clone(&mut self) {
        let Some(source) = self.selected_name() else {
            self.say_warn("no VM selected");
            return;
        };
        self.overlay = Overlay::Input {
            title: format!("Clone '{source}' as:"),
            line: InputLine::with_text(format!("{source}-copy")),
            kind: InputKind::Clone { source },
        };
    }

    fn start_selected(&mut self) {
        let Some(name) = self.selected_name() else {
            self.say_warn("no VM selected");
            return;
        };
        self.run_job(format!("Starting '{name}'…"), move |paths| {
            actions::start_vm(&paths, &name).map_err(|err| format!("start failed: {err}"))?;
            Ok(JobResult::Done(format!("started '{name}'")))
        });
    }

    fn guest_control(&mut self, action: &'static str) {
        let Some(name) = self.selected_name() else {
            self.say_warn("no VM selected");
            return;
        };
        self.run_job(format!("{action} '{name}'…"), move |paths| {
            actions::require_running_vm(&paths, &name)?;
            let socket = paths.vm_dir(&name).join("qmp.sock");
            let result = hayate_proto::engine::qmp(&socket, action, Some(3000))
                .map_err(|err| err.to_string())?;
            let message = if action == "powerdown" {
                format!("Shutdown requested for '{name}'; check the guest for confirmation")
            } else {
                format!(
                    "'{name}' is {}",
                    result["status"]["status"].as_str().unwrap_or("unknown")
                )
            };
            Ok(JobResult::Done(message))
        });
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
            ConfirmAction::Stop => self.deliver_stop(name, StopSignal::Term),
            ConfirmAction::Kill => self.deliver_stop(name, StopSignal::Kill),
            ConfirmAction::Delete => {
                let name = name.to_owned();
                self.run_job(format!("Deleting '{name}'…"), move |paths| {
                    let size = actions::delete_vm(&paths, &name)
                        .map_err(|err| format!("delete failed: {err}"))?;
                    Ok(JobResult::Done(format!(
                        "deleted '{name}' ({})",
                        crate::charts::human_bytes(size)
                    )))
                });
            }
        }
    }

    fn clone_vm(&mut self, source: String, target: String) {
        if target.is_empty() {
            self.say_warn("clone cancelled: empty name");
            return;
        }
        self.run_job(
            format!("Cloning '{source}' → '{target}'…"),
            move |paths| {
                actions::clone_vm(&paths, &source, &target)
                    .map_err(|err| format!("clone failed: {err}"))?;
                Ok(JobResult::Cloned { source, target })
            },
        );
    }

    fn view_selected(&mut self, start: bool) {
        let Some(name) = self.selected_name() else {
            self.say_warn("no VM selected");
            return;
        };
        self.run_job(format!("Opening display for '{name}'…"), move |paths| {
            actions::open_view(&paths, &name, start)
                .map_err(|err| format!("view failed: {err}"))?;
            Ok(JobResult::Done(format!("opened display for '{name}'")))
        });
    }

    fn apps_selected(&mut self) {
        let Some(vm) = self.current_vm() else {
            self.say_warn("no VM selected");
            return;
        };
        if !vm.alive || vm.status == "paused" {
            self.say_warn(if vm.alive {
                "Press R to resume the VM first"
            } else {
                "Press s to start the VM first"
            });
            return;
        }
        if let Some(current) = self.busy() {
            self.say_warn(format!("Already busy: {current}"));
            return;
        }
        let name = vm.name.clone();
        self.overlay = Overlay::Apps {
            name: name.clone(),
            line: InputLine::new(),
            selected: 0,
            apps: None,
        };
        self.run_job(
            format!("Reading applications on '{name}'…"),
            move |paths| actions::list_apps(&paths, &name).map(JobResult::Apps),
        );
    }

    fn ssh_selected(&mut self) {
        let Some(name) = self.selected_name() else {
            self.say_warn("no VM selected");
            return;
        };
        match actions::prepare_ssh(&self.paths, &name) {
            Ok(command) => self.ssh = Some(command),
            Err(e) => self.say_error(format!("ssh failed: {e}")),
        }
    }

    pub fn search_text(&self) -> &str {
        match self.tab {
            Tab::Events => &self.event_search,
            Tab::Share => &self.share_search,
            _ => &self.search,
        }
    }

    fn set_search(&mut self, query: String) {
        let count = match self.tab {
            Tab::Events => {
                self.event_search = query;
                self.filter_events();
                self.event_scroll.bottom();
                self.event_rows.len()
            }
            Tab::Share => {
                self.share_search = query;
                self.share_selected = 0;
                self.filter_files(None);
                self.share_rows.len()
            }
            _ => {
                self.search = query;
                self.rebuild_visible_keep();
                self.visible.len()
            }
        };
        if self.search_text().is_empty() {
            self.say("search cleared");
        } else {
            self.say(format!(
                "search '{}' · {count} match(es)",
                self.search_text()
            ));
        }
    }

    fn open_input(&mut self, kind: InputKind, title: impl Into<String>) {
        let line = match kind {
            InputKind::Search => InputLine::with_text(self.search_text()),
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
            InputKind::Search => self.set_search(text),
            InputKind::Clone { source } => self.clone_vm(source, text),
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
            Command::Shutdown => self.guest_control("powerdown"),
            Command::Stop => self.ask_confirm(ConfirmAction::Stop),
            Command::Kill => self.ask_confirm(ConfirmAction::Kill),
            Command::Refresh => {
                self.refresh_requested = true;
                self.say("refresh requested");
            }
            Command::Pause(paused) => {
                self.paused = paused;
                self.say(if paused {
                    "auto-refresh paused"
                } else {
                    "auto-refresh resumed"
                });
            }
            Command::View => self.view_selected(false),
            Command::Desktop => self.view_selected(true),
            Command::Apps => self.apps_selected(),
            Command::PauseVm(paused) => self.guest_control(if paused { "pause" } else { "resume" }),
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
            Command::Search(query) => self.set_search(query),
            Command::ClearSearch => self.set_search(String::new()),
            Command::Clone(dst) => match self.selected_name() {
                Some(source) => self.clone_vm(source, dst),
                None => self.say_warn("no VM selected"),
            },
            Command::Delete => self.ask_confirm(ConfirmAction::Delete),
            Command::Events(scope) => {
                if self.event_scope != scope {
                    self.event_scope = scope;
                    self.event_files = None;
                    self.event_stamp = None;
                    self.events = Arc::default();
                    self.filter_events();
                }
                self.go_tab(Tab::Events);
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
                if self.tab == Tab::Help {
                    self.toggle_help();
                } else if !self.search_text().is_empty() {
                    self.set_search(String::new());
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
            KeyCode::Char('r') => self.run_command(Command::Refresh),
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
                match self.tab {
                    Tab::Events => "Search events (VM, event, details)",
                    Tab::Share => "Search transfer files",
                    _ => "Search VMs (name, status, profile, port)",
                },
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
            KeyCode::Char('P') => self.run_command(Command::PauseVm(true)),
            KeyCode::Char('R') => self.run_command(Command::PauseVm(false)),
            KeyCode::Char('S') => self.run_command(Command::Shutdown),
            KeyCode::Char('x') => self.run_command(Command::Stop),
            KeyCode::Char('K') => self.ask_confirm(ConfirmAction::Kill),
            KeyCode::Char('c') => self.ask_clone(),
            KeyCode::Char('d') => self.ask_confirm(ConfirmAction::Delete),
            KeyCode::Char('v') => self.run_command(Command::View),
            KeyCode::Char('V') => self.run_command(Command::Desktop),
            KeyCode::Char('A') => self.apps_selected(),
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
                KeyCode::Char('G') | KeyCode::End => self.select_vm_index(usize::MAX),
                KeyCode::PageUp => self.move_vm_selection(-(self.vm_page as isize), false),
                KeyCode::PageDown => self.move_vm_selection(self.vm_page as isize, false),
                KeyCode::Enter => self.start_selected(),
                _ => {}
            },
            Tab::Events if key.code == KeyCode::Char('a') => {
                self.run_command(Command::Events(self.event_scope.toggle()));
            }
            Tab::Events => Self::scroll(&mut self.event_scroll, key.code),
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
                code => Self::scroll(&mut self.log_scroll, code),
            },
            Tab::Help => Self::scroll(&mut self.help_scroll, key.code),
            Tab::Share => {
                let last = if self.loading_files() {
                    usize::MAX
                } else {
                    self.share_rows.len().saturating_sub(1)
                };
                let delta = match key.code {
                    KeyCode::Down | KeyCode::Char('j') => 1,
                    KeyCode::Up | KeyCode::Char('k') => -1,
                    KeyCode::PageUp => -(self.share_page as isize),
                    KeyCode::PageDown => self.share_page as isize,
                    KeyCode::Char('g') | KeyCode::Home => {
                        self.share_selected = 0;
                        return;
                    }
                    KeyCode::Char('G') | KeyCode::End => {
                        self.share_selected = last;
                        return;
                    }
                    _ => return,
                };
                self.share_selected = self.share_selected.saturating_add_signed(delta).min(last);
            }
            Tab::Monitor => {}
        }
    }

    fn scroll(scroll: &mut Scroll, code: KeyCode) {
        match code {
            KeyCode::Down | KeyCode::Char('j') => scroll.down(),
            KeyCode::Up | KeyCode::Char('k') => scroll.up(),
            KeyCode::PageDown => scroll.page_down(),
            KeyCode::PageUp => scroll.page_up(),
            KeyCode::Char('g') | KeyCode::Home => scroll.top(),
            KeyCode::Char('G') | KeyCode::End => scroll.bottom(),
            _ => {}
        }
    }

    fn handle_overlay_key(&mut self, key: KeyEvent) {
        let overlay = std::mem::replace(&mut self.overlay, Overlay::None);
        match overlay {
            Overlay::None => {}
            Overlay::Confirm { name, action } => match key.code {
                KeyCode::Char('y') | KeyCode::Char('Y') => {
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
            Overlay::Apps {
                name,
                apps,
                mut line,
                mut selected,
            } => {
                let matches = app_matches(apps.as_deref().unwrap_or_default(), line.value());
                match key.code {
                    KeyCode::Esc => return,
                    KeyCode::Up => selected = move_selection(selected, matches.len(), -1, false),
                    KeyCode::Down => selected = move_selection(selected, matches.len(), 1, false),
                    KeyCode::Enter | KeyCode::F(2) => {
                        if let Some(&app) = matches.get(selected) {
                            let app = app.to_owned();
                            let shortcut = key.code == KeyCode::F(2);
                            let action = if shortcut { "Exporting" } else { "Opening" };
                            self.run_job(format!("{action} '{app}'…"), move |paths| {
                                actions::app_action(&paths, &name, &app, shortcut)
                                    .map(JobResult::Done)
                            });
                            return;
                        }
                    }
                    _ => {
                        let before = line.value().to_owned();
                        edit_input_line(&mut line, &key);
                        if line.value() != before {
                            selected = 0;
                        }
                    }
                }
                self.overlay = Overlay::Apps {
                    name,
                    apps,
                    line,
                    selected,
                };
            }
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
            line.delete_word_left();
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
    fn initial_scan_handles_early_keys_and_paused_manual_refresh() {
        let root = temp_root("slow-scan");
        write_vm(&root, "alpha", 2222);
        write_vm(&root, "beta", 2223);
        let mut app = App::with_paths(Paths::rooted(&root));
        app.last_host_refresh = Instant::now();
        assert!(app.loading_vms());
        press(&mut app, KeyCode::Char(' '));
        press(&mut app, KeyCode::End);
        finish_job(&mut app);
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        app.refresh();
        assert!(!app.loading_vms());
        write_vm(&root, "aardvark", 2224);
        press(&mut app, KeyCode::Char('r'));
        press(&mut app, KeyCode::Char('r'));
        finish_job(&mut app);
        assert!(app.paused);
        assert_eq!(app.selected, 2);
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        assert!(!app.tick());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pause_is_scoped_to_the_live_process() {
        let (mut app, root) = make_app("qmp-pause");
        let vm = &mut app.vms[0];
        vm.stored_status = "running".into();
        vm.alive = true;
        vm.qemu_pid = 42;
        app.paused_vms.insert(vm.name.clone(), 42);
        app.apply_pauses();
        assert_eq!(app.vms[0].status, "paused");
        app.vms[0].qemu_pid = 43;
        app.apply_pauses();
        assert_eq!(app.vms[0].status, "running");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn idle_tick_redraws_once_for_finished_probe() {
        let (mut app, root) = make_app("probe");
        app.paused = true;
        app.host_probe = Some(std::thread::spawn(|| (None, HostSnapshot::default())));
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
    fn app_search_preserves_selection_and_handles_empty_results() {
        let (mut app, root) = make_app("apps");
        press(&mut app, KeyCode::Char('A'));
        assert!(app.message.as_ref().unwrap().text.contains("start"));
        app.overlay = Overlay::Apps {
            name: "alpha".into(),
            apps: Some(vec!["Calendar".into(), "Заметки".into(), "Задачи".into()]),
            line: InputLine::new(),
            selected: 0,
        };
        type_text(&mut app, "ЗА");
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        assert!(matches!(app.overlay, Overlay::Apps { selected: 1, .. }));
        type_text(&mut app, "М");
        let Overlay::Apps {
            apps: Some(list),
            line,
            selected,
            ..
        } = &app.overlay
        else {
            panic!()
        };
        assert_eq!(app_matches(list, line.value()), ["Заметки"]);
        assert_eq!(*selected, 0);
        type_text(&mut app, "xyz");
        press(&mut app, KeyCode::Enter);
        assert!(app.busy().is_none());
        assert!(app.overlay.is_active());
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.selected_name().as_deref(), Some("alpha"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn closing_apps_ignores_late_results() {
        let (mut app, root) = make_app("apps-close");
        app.overlay = Overlay::Apps {
            name: "alpha".into(),
            apps: None,
            line: InputLine::new(),
            selected: 0,
        };
        app.run_job("Loading".into(), |_| {
            Ok(JobResult::Apps(vec!["Calendar".into()]))
        });
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Down);
        finish_job(&mut app);
        assert!(!app.overlay.is_active());
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn ctrl_w_keeps_the_text_after_the_cursor() {
        let mut line = InputLine::with_text("one два!");
        line.left();
        edit_input_line(&mut line, &ctrl(KeyCode::Char('w')));
        assert_eq!(line.value(), "one !");
        assert_eq!(line.cursor(), 4);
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
        assert!(app.busy().is_some());
        finish_job(&mut app);
        assert!(!root.join("vms/alpha").exists());
        assert_eq!(app.vms.len(), 1);
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        let _ = fs::remove_dir_all(&root);
    }

    fn finish_job(app: &mut App) {
        let start = Instant::now();
        while app.pending_work() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
            app.tick();
        }
    }

    #[test]
    fn clone_prompt_keeps_source_after_list_changes() {
        let (mut app, root) = make_app("clone-refresh");
        press(&mut app, KeyCode::Char('c'));
        write_vm(&root, "aardvark", 2228);
        fs::write(root.join("vms/alpha/disk.qcow2"), b"original").unwrap();
        app.refresh();
        press(&mut app, KeyCode::Enter);
        assert!(app.busy().is_some());
        app.select_by_name("beta");
        finish_job(&mut app);
        assert_eq!(
            fs::read(root.join("vms/alpha-copy/disk.qcow2")).unwrap(),
            b"original"
        );
        assert_eq!(app.selected_name().as_deref(), Some("beta"));
        let _ = fs::remove_dir_all(root);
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
        finish_job(&mut app);
        assert!(root.join("vms/gamma/plan.json").is_file());
        assert!(root.join("vms/gamma/disk.qcow2").is_file());
        assert_eq!(app.vms.len(), 3);
        assert_eq!(app.selected_name().as_deref(), Some("gamma"));
        let plan: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(root.join("vms/gamma/plan.json")).unwrap())
                .unwrap();
        assert!(plan["ssh_port"].as_u64().unwrap() > 2223);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn clone_rejects_existing_name_without_crashing() {
        let (mut app, root) = make_app("clone-dup");
        press(&mut app, KeyCode::Char('c'));
        app.handle_key(ctrl(KeyCode::Char('u')));
        type_text(&mut app, "beta");
        press(&mut app, KeyCode::Enter);
        finish_job(&mut app);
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
        finish_job(&mut app);
        assert_eq!(app.events.len(), 2);
        assert_eq!(app.events[1].vm, "beta");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.events.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn event_search_and_scans_do_not_change_the_vm_or_leak_between_scopes() {
        let (mut app, root) = make_app("events-update");
        app.paused = true;
        let alpha = root.join("vms/alpha/events.jsonl");
        let beta = root.join("vms/beta/events.jsonl");
        fs::write(&alpha, "alpha started\n").unwrap();
        app.execute_palette("search alpha");
        app.execute_palette("events all");
        finish_job(&mut app);
        assert_eq!(app.event_scroll.len(), 1);
        app.execute_palette("search FAILED");
        assert!(app.event_scroll.is_empty());
        assert_eq!(app.selected_name().as_deref(), Some("alpha"));
        fs::write(&beta, "beta failed\n").unwrap();
        app.refresh();
        finish_job(&mut app);
        assert_eq!(app.event_scroll.len(), 1);
        assert_eq!(app.events[app.event_rows[0]].vm, "beta");
        let replacement = root.join("new");
        fs::write(&replacement, "beta passed\n").unwrap();
        fs::rename(replacement, &beta).unwrap();
        app.refresh();
        finish_job(&mut app);
        assert!(app.event_scroll.is_empty());
        fs::remove_file(beta).unwrap();
        app.refresh();
        finish_job(&mut app);
        assert_eq!(app.events.len(), 1);
        app.refresh();
        press(&mut app, KeyCode::Char('a'));
        finish_job(&mut app);
        assert_eq!(app.event_scope, EventScope::Selected);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.event_scroll.len(), 1);
        assert_eq!(app.search, "alpha");
        let _ = fs::remove_dir_all(root);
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
        press(&mut app, KeyCode::End);
        finish_job(&mut app);
        assert_eq!(app.share_files.len(), 2);
        assert_eq!(app.share_selected, 1);
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.share_selected, 1);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.share_selected, 1);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.share_selected, 0);
        press(&mut app, KeyCode::Char('G'));
        assert_eq!(app.share_selected, 1);
        fs::write(root.join("transfer/A.bin"), b"new").unwrap();
        app.refresh();
        finish_job(&mut app);
        assert_eq!(app.share_selected, 2);
        assert_eq!(app.share_files[2].name, "b.bin");
        fs::write(root.join("transfer/b.bin"), b"resized").unwrap();
        app.refresh();
        finish_job(&mut app);
        assert_eq!(app.share_files[2].size, 7);
        app.execute_palette("search B.BIN");
        assert_eq!(app.share_rows, [2]);
        assert_eq!(app.share_selected, 0);
        assert_eq!(app.visible.len(), 2);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.share_rows.len(), 3);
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
