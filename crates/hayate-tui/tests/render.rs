//! End-to-end rendering checks using ratatui's in-memory [`TestBackend`].
//!
//! These tests exercise the public `hayate_tui` library exactly as the binary
//! does: build an [`App`] over a temporary data directory, feed key events and
//! render complete frames without needing a pseudo-terminal.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use hayate_tui::app::App;
use hayate_tui::data::Paths;
use hayate_tui::ui;
use ratatui::backend::TestBackend;
use ratatui::Terminal;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "hayate-tui-it-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn write_plan(root: &Path, name: &str) {
    let dir = root.join("vms").join(name);
    fs::create_dir_all(&dir).expect("create vm dir");
    let plan = json!({
        "name": name,
        "profile": "hayate",
        "vcpus": 4,
        "memory_mib": 6144,
        "ssh_port": 2222,
        "qmp": dir.join("qmp.sock").to_string_lossy(),
        "vnc": "127.0.0.1:5900",
        "disk_bus": "virtio",
        "cache": "none",
        "aio": "io_uring",
        "gpu": "vmware-svga",
        "display": "vnc",
        "mouse": "tablet",
        "keymap": "de",
        "audio": true,
        "audio_backend": "pipewire",
        "audio_device": "usb-audio",
        "warnings": [],
        "errors": [],
        "argv": ["-enable-kvm", "-m", "6144"]
    });
    fs::write(
        dir.join("plan.json"),
        serde_json::to_string_pretty(&plan).unwrap(),
    )
    .expect("write plan");
}

fn render(app: &App, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal
        .draw(|frame| ui::draw(frame, app))
        .expect("draw dashboard");
    let buffer = terminal.backend().buffer().clone();
    buffer.content.iter().map(|cell| cell.symbol()).collect()
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

#[test]
fn empty_dashboard_renders_header_tabs_and_actions() {
    let tmp = TempDir::new("empty");
    let app = App::without_host_probes(Paths::rooted(&tmp.path));
    let screen = render(&app, 120, 36);
    assert!(screen.contains("wsm-linux"));
    assert!(screen.contains("0 VM(s)"));
    for label in ["VMs", "Monitor", "Events", "Logs", "Share", "Help"] {
        assert!(screen.contains(label), "missing tab {label}");
    }
    assert!(screen.contains("no VMs yet"));
}

#[test]
fn vm_plan_details_render_in_dashboard() {
    let tmp = TempDir::new("details");
    write_plan(&tmp.path, "alpha");
    let app = App::without_host_probes(Paths::rooted(&tmp.path));
    assert_eq!(app.vms.len(), 1);
    let screen = render(&app, 130, 42);
    assert!(screen.contains("alpha"));
    assert!(screen.contains("hayate"));
    assert!(screen.contains("6144 MiB"));
    assert!(screen.contains("virtio"));
    assert!(screen.contains("de"));
    assert!(screen.contains("pipewire"));
}

#[test]
fn keyboard_navigation_and_help_render_end_to_end() {
    let tmp = TempDir::new("navigation");
    write_plan(&tmp.path, "alpha");
    let mut app = App::without_host_probes(Paths::rooted(&tmp.path));

    press(&mut app, KeyCode::Char('6'));
    let screen = render(&app, 120, 36);
    assert!(screen.contains("Keyboard reference"));
    assert!(app.tab.label() == "Help");

    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('3'));
    let events_screen = render(&app, 120, 36);
    assert!(events_screen.contains("Events"));

    press(&mut app, KeyCode::Char(':'));
    let palette = render(&app, 120, 36);
    assert!(palette.contains("Command palette"));
    for c in "tab logs".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    let logs = render(&app, 120, 36);
    assert!(logs.contains("Logs"));
    assert!(app.tab.label() == "Logs");
}

#[test]
fn minimum_and_tiny_terminal_sizes_render_safely() {
    let tmp = TempDir::new("sizes");
    let app = App::without_host_probes(Paths::rooted(&tmp.path));

    // Exactly at the supported minimum the full dashboard renders.
    let screen = render(&app, ui::MIN_WIDTH, ui::MIN_HEIGHT);
    assert!(screen.contains("wsm-linux"));
    assert!(screen.contains("VMs"));

    // Below the minimum a readable hint replaces the clipped dashboard.
    for (w, h) in [(59, 16), (60, 15), (30, 8), (20, 6), (5, 2), (1, 1)] {
        let screen = render(&app, w, h);
        if w >= 15 && h >= 1 {
            assert!(
                screen.contains("Terminal too small"),
                "missing hint at {w}x{h}: {screen:?}"
            );
        }
    }
}

#[test]
fn logs_follow_the_viewport_and_search_while_paused() {
    let tmp = TempDir::new("log-size");
    for name in ["alpha", "beta"] {
        write_plan(&tmp.path, name);
        let text: String = (0..100)
            .map(|row| format!("{name}-line-{row:02}\n"))
            .collect();
        fs::write(tmp.path.join("vms").join(name).join("serial.log"), text).unwrap();
    }
    let mut app = App::without_host_probes(Paths::rooted(&tmp.path));
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Char('4'));
    for (width, height) in [(80, 24), (60, 16), (108, 39)] {
        ui::resize(&mut app, width, height);
        let screen = render(&app, width, height);
        assert!(screen.contains("alpha-line-99"));
        assert!(screen.contains(&format!("alpha-line-{}", 110 - height)));
        press(&mut app, KeyCode::Home);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.log_scroll.offset(), usize::from(height - 10));
        press(&mut app, KeyCode::End);
    }
    press(&mut app, KeyCode::Home);
    for key in "/beta".chars() {
        press(&mut app, KeyCode::Char(key));
    }
    press(&mut app, KeyCode::Enter);
    let screen = render(&app, 108, 39);
    assert!(screen.contains("beta-line-99"));
    assert!(!screen.contains("alpha-line"));
    press(&mut app, KeyCode::Char('?'));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.search, "beta");
    press(&mut app, KeyCode::Char('/'));
    press(&mut app, KeyCode::Char('x'));
    press(&mut app, KeyCode::Enter);
    assert!(app.log_path.is_empty());
    assert!(render(&app, 108, 39).contains("no VM selected"));
}

#[test]
fn wrapped_help_and_filtered_events_reach_the_last_visible_row() {
    let tmp = TempDir::new("help-event-size");
    write_plan(&tmp.path, "alpha");
    let text: String = (0..100).map(|row| format!("sample{row:02}\n")).collect();
    fs::write(tmp.path.join("vms/alpha/events.jsonl"), text).unwrap();
    let mut app = App::without_host_probes(Paths::rooted(&tmp.path));
    for (width, height) in [(60, 16), (80, 24), (128, 44)] {
        ui::resize(&mut app, width, height);
        press(&mut app, KeyCode::Char('?'));
        press(&mut app, KeyCode::End);
        assert!(render(&app, width, height).contains("scroll up."));
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Char('3'));
        let screen = render(&app, width, height);
        assert!(screen.contains("sample99"));
        assert!(screen.contains(&format!("sample{}", 107 - height)));
    }
    ui::resize(&mut app, 60, 16);
    for key in "/sample9".chars() {
        press(&mut app, KeyCode::Char(key));
    }
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.event_scroll.len(), 10);
    assert_eq!(app.event_scroll.offset(), 1);
    assert!(render(&app, 60, 16).contains("sample99"));
    press(&mut app, KeyCode::Up);
    assert!(render(&app, 60, 16).contains("sample90"));
}

#[test]
fn confirm_overlay_renders_for_delete() {
    let tmp = TempDir::new("confirm");
    write_plan(&tmp.path, "alpha");
    let mut app = App::without_host_probes(Paths::rooted(&tmp.path));
    press(&mut app, KeyCode::Char('d'));
    let screen = render(&app, 120, 36);
    assert!(screen.contains("Delete VM"));
    assert!(screen.contains("alpha"));
    assert!(screen.contains("[y] yes"));
    press(&mut app, KeyCode::Enter);
    assert!(render(&app, 120, 36).contains("Delete VM"));
    // Cancel keeps the VM and closes the modal.
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.vms.len(), 1);
}

#[test]
fn stop_warns_about_unsaved_work_and_needs_explicit_approval() {
    let tmp = TempDir::new("stop");
    write_plan(&tmp.path, "alpha");
    let mut app = App::without_host_probes(Paths::rooted(&tmp.path));
    press(&mut app, KeyCode::Char('x'));
    for key in [KeyCode::Enter, KeyCode::Char('x')] {
        press(&mut app, key);
        let screen = render(&app, 120, 36);
        assert!(screen.contains("Stop VM alpha"));
        assert!(screen.contains("SIGTERM"));
        assert!(screen.contains("[y] yes"));
    }
    press(&mut app, KeyCode::Esc);
    assert!(!render(&app, 120, 36).contains("Stop VM alpha"));
}
