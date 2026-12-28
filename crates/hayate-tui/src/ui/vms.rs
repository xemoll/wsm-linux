//! VM list and VM details pane (the original dashboard screen).

use crate::app::App;
use crate::charts::{bar, cpu_percent, human_duration, series, sparkline};
use crate::theme::{self, status_style};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};
use ratatui::Frame;

/// Draw the split VM list / details view.
pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let main = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(area);
    draw_list(frame, app, main[0]);
    draw_details(frame, app, main[1]);
}

fn draw_list(frame: &mut Frame, app: &App, area: Rect) {
    let (offset, rows) = super::list_window(app.selected, app.visible.len(), area);
    let items: Vec<ListItem> = if app.loading_vms() {
        vec![ListItem::new("Loading VMs…")]
    } else if app.vms.is_empty() {
        vec![ListItem::new(
            "no VMs yet\n\nCheck your host:\n  wsm-linux doctor\nAvailable commands:\n  wsm-linux --help",
        )]
    } else if app.visible.is_empty() {
        vec![ListItem::new(
            "no VMs match the current filter/search\n\n  Esc   clear search\n  f     cycle status filter",
        )]
    } else {
        app.visible
            .iter()
            .skip(offset)
            .take(rows)
            .filter_map(|idx| app.vms.get(*idx))
            .map(|v| {
                let (color, sym) = status_style(&v.status);
                let line = Line::from(vec![
                    Span::styled(format!("{sym} "), Style::default().fg(color)),
                    Span::styled(
                        format!("{:<12}", truncate(&v.name, 12)),
                        Style::default().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(format!("{:<9}", v.status), Style::default().fg(color)),
                    Span::raw(format!("{} vCPU / {} MiB", v.vcpus, v.memory_mib)),
                ]);
                ListItem::new(line)
            })
            .collect()
    };
    let title = format!(" VMs {}/{} ", app.visible.len(), app.vms.len());
    let list = List::new(items)
        .block(super::pane_block(title, true))
        .highlight_style(theme::highlight())
        .highlight_symbol("> ");
    let mut state = ListState::default();
    if !app.vms.is_empty() && !app.visible.is_empty() {
        state.select(Some(app.selected - offset));
    }
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_details(frame: &mut Frame, app: &App, area: Rect) {
    let lines = detail_lines(app);
    let paragraph = Paragraph::new(Text::from(lines))
        .block(super::pane_block("Details", false))
        .scroll((0, 0));
    frame.render_widget(paragraph, area);
}

/// Build the details pane text for the selected VM.
pub fn detail_lines(app: &App) -> Vec<Line<'static>> {
    let Some(v) = app.current_vm() else {
        return vec![Line::from("Select a VM with ↑/↓ or j/k.")];
    };
    let (color, _) = status_style(&v.status);
    let mut lines: Vec<Line<'static>> = vec![
        Line::from(vec![
            Span::styled(
                v.name.clone(),
                Style::default().add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
            Span::styled(v.status.clone(), Style::default().fg(color)),
        ]),
        Line::from(""),
        kv("profile", v.profile.clone()),
        kv("vcpus", v.vcpus.to_string()),
        kv("memory", format!("{} MiB", v.memory_mib)),
        kv("ssh", format!("127.0.0.1:{}", v.ssh_port)),
        kv(
            "vnc",
            if v.vnc.is_empty() {
                "(disabled)".to_string()
            } else {
                v.vnc.clone()
            },
        ),
        kv("qmp", v.qmp.clone()),
        kv("engine pid", v.engine_pid.to_string()),
        kv("qemu pid", v.qemu_pid.to_string()),
        kv("alive", v.alive.to_string()),
        kv(
            "started",
            if v.started_at_iso.is_empty() {
                "-".to_string()
            } else {
                v.started_at_iso.clone()
            },
        ),
    ];
    if let Some(e) = v.exit_code {
        lines.push(kv("exit code", e.to_string()));
    }
    if let Some(sig) = v.term_signal {
        lines.push(kv("signal", sig.to_string()));
    }
    if let Some(plan) = &app.plan_details {
        lines.push(Line::from(""));
        lines.push(kv(
            "disk bus",
            format!(
                "{} · cache {} · aio {}",
                plan.disk_bus, plan.cache, plan.aio
            ),
        ));
        lines.push(kv(
            "display",
            format!("{} · gpu {} · mouse {}", plan.display, plan.gpu, plan.mouse),
        ));
        let audio = if plan.audio {
            format!("{} / {}", plan.audio_backend, plan.audio_device)
        } else {
            "disabled".to_string()
        };
        lines.push(kv("audio", audio));
        lines.push(kv(
            "keymap",
            if plan.keymap.is_empty() {
                "(qemu default)".to_string()
            } else {
                plan.keymap.clone()
            },
        ));
        if plan.warnings > 0 || plan.errors > 0 {
            lines.push(kv(
                "plan issues",
                format!("{} warning(s), {} error(s)", plan.warnings, plan.errors),
            ));
        }
    }
    if v.alive {
        if let Some(m) = &app.live_metrics {
            lines.push(Line::from(""));
            lines.push(kv("rss", format!("{} MiB", m.rss_kib / 1024)));
            lines.push(kv("threads", m.threads.to_string()));
            lines.push(kv(
                "cpu",
                format!("{:.2} s · up {}", m.cpu_seconds, human_duration(m.uptime_s)),
            ));
            if let Some(hist) = app.vm_history.get(&v.name) {
                if !hist.is_empty() {
                    let rss = series(hist, |s| s.rss_mib);
                    let cpu = series(hist, |s| s.cpu_cores);
                    lines.push(kv("rss trend", sparkline(&rss, 28)));
                    lines.push(Line::from(vec![
                        Span::styled(
                            format!("{:<12} ", "cpu trend"),
                            Style::default().fg(theme::MUTED),
                        ),
                        Span::styled(sparkline(&cpu, 28), Style::default().fg(theme::ACCENT)),
                        Span::raw(format!(
                            " {}",
                            bar(
                                cpu.last().copied().unwrap_or(0.0) / (v.vcpus.max(1) as f64),
                                8
                            )
                        )),
                    ]));
                }
            }
        }
    }
    if !v.plan_ready {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "no plan.json — run `wsm-linux up <name>` once",
            Style::default().fg(theme::WARN),
        )));
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "A apps · v VNC · p ssh · c clone · d delete · K kill",
        theme::dim(),
    )));
    lines
}

fn kv(key: &str, value: impl Into<String>) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{key:<12} "), Style::default().fg(theme::MUTED)),
        Span::raw(value.into()),
    ])
}

/// Truncate a string to at most `width` characters, adding an ellipsis.
pub fn truncate(s: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= width {
        return s.to_string();
    }
    if width == 1 {
        return "…".to_string();
    }
    let mut out: String = s.chars().take(width - 1).collect();
    out.push('…');
    out
}

/// Compact one-line status summary used in tests and headers.
pub fn vm_row_text(vm: &hayate_proto::state::VmSummary) -> String {
    let (_, sym) = status_style(&vm.status);
    format!(
        "{sym} {} {} vCPU / {} MiB",
        vm.name, vm.vcpus, vm.memory_mib
    )
}

/// Convenience helper for other tabs that need the data directory path.
pub fn data_dir_text(app: &App) -> String {
    app.paths.data_dir.display().to_string()
}

/// CPU percent for the selected VM, if it has history.
pub fn selected_cpu_percent(app: &App) -> f64 {
    let Some(vm) = app.current_vm() else {
        return 0.0;
    };
    let Some(hist) = app.vm_history.get(&vm.name) else {
        return 0.0;
    };
    let last = hist.last().map(|s| s.cpu_cores).unwrap_or(0.0);
    cpu_percent(last, vm.vcpus)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::data::Paths;
    use crate::model::Tab;
    use hayate_proto::state::VmSummary;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn vm(name: &str, status: &str) -> VmSummary {
        VmSummary {
            name: name.to_string(),
            profile: "hayate".to_string(),
            stored_status: status.to_string(),
            status: status.to_string(),
            engine_pid: 1,
            qemu_pid: 0,
            alive: false,
            vcpus: 4,
            memory_mib: 4096,
            ssh_port: 2222,
            qmp: "/tmp/qmp.sock".to_string(),
            vnc: "127.0.0.1:0".to_string(),
            started_at: 0,
            started_at_iso: String::new(),
            stopped_at: 0,
            exit_code: None,
            term_signal: None,
            plan_ready: true,
            state_present: true,
        }
    }

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hayate-tui-vms-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("vms")).unwrap();
        dir
    }

    #[test]
    fn truncate_short_and_long() {
        assert_eq!(truncate("abc", 5), "abc");
        assert_eq!(truncate("abcdef", 5), "abcd…");
        assert_eq!(truncate("abc", 1), "…");
        assert_eq!(truncate("abc", 0), "");
        assert_eq!(truncate("日本語テスト", 4), "日本語…");
    }

    #[test]
    fn vm_row_text_contains_status() {
        let text = vm_row_text(&vm("macos", "running"));
        assert!(text.contains("● macos"));
        assert!(text.contains("4 vCPU / 4096 MiB"));
    }

    #[test]
    fn details_show_empty_selection_message() {
        let root = tmp("empty");
        let app = App::without_host_probes(Paths::rooted(&root));
        let lines = detail_lines(&app);
        assert_eq!(lines.len(), 1);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn details_include_plan_and_status() {
        let root = tmp("details");
        let dir = root.join("vms/macos");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("plan.json"),
            r#"{"profile":"kaze","keymap":"ru","mouse":"tablet","display":"vnc","gpu":"vmware-svga","audio":false,"disk_bus":"nvme","cache":"none","aio":"io_uring"}"#,
        )
        .unwrap();
        let app = App::without_host_probes(Paths::rooted(&root));
        assert_eq!(app.tab, Tab::Vms);
        let text: String = detail_lines(&app)
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("macos"));
        assert!(
            text.contains("kaze"),
            "details text missing plan profile:\n{text}\nplan={:?}",
            app.plan_details
        );
        assert!(text.contains("keymap"));
        assert!(text.contains("ru"));
        assert!(text.contains("audio"));
        assert!(text.contains("disabled"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn details_render_without_touching_disk() {
        let root = tmp("details2");
        let dir = root.join("vms/alpha");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("plan.json"),
            r#"{"profile":"hayate","ssh_port":2222}"#,
        )
        .unwrap();
        let app = App::without_host_probes(Paths::rooted(&root));
        let lines = detail_lines(&app);
        assert!(lines.len() > 5);
        assert_eq!(selected_cpu_percent(&app), 0.0);
        let _ = fs::remove_dir_all(&root);
    }
}
