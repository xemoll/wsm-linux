//! Monitor tab: host health plus per-VM CPU/RSS history sparklines.

use crate::app::App;
use crate::charts::{bar, cpu_percent, human_duration, human_kib, series, sparkline};
use crate::theme;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

/// Draw the monitor tab.
pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(9), Constraint::Min(5)])
        .split(area);

    let host_lines = host_lines(app);
    frame.render_widget(
        Paragraph::new(Text::from(host_lines))
            .block(super::pane_block("Host", true))
            .wrap(Wrap { trim: false }),
        chunks[0],
    );

    let vm_lines = vm_lines(app);
    frame.render_widget(
        Paragraph::new(Text::from(vm_lines)).block(super::pane_block("VM history", false)),
        chunks[1],
    );
}

/// Build the host health pane lines.
pub fn host_lines(app: &App) -> Vec<Line<'static>> {
    let h = &app.host;
    let mut lines = Vec::new();
    match (h.available_kib, h.total_kib) {
        (Some(avail), Some(total)) if total > 0 => {
            let ratio = 1.0 - (avail as f64 / total as f64);
            lines.push(Line::from(vec![
                Span::styled("memory  ", Style::default().fg(theme::MUTED)),
                Span::styled(bar(ratio, 32), Style::default().fg(theme::ACCENT)),
                Span::raw(format!(
                    "  {} used / {} total ({} MiB free)",
                    super::percent_label(ratio * 100.0),
                    human_kib(total),
                    avail / 1024
                )),
            ]));
        }
        _ => lines.push(Line::from(Span::styled(
            "memory  host memory not sampled yet (r to refresh)",
            theme::dim(),
        ))),
    }
    lines.push(Line::from(vec![
        Span::styled("jitter  ", Style::default().fg(theme::MUTED)),
        Span::raw(match (h.jitter_score, h.grade.as_deref()) {
            (Some(score), grade) => format!("{score}/100 ({})", grade.unwrap_or("?")),
            _ => "-".to_string(),
        }),
        Span::raw(format!(
            "   · load {}   · KSM {}   · hugepages {}/{}",
            h.load_avg
                .map(|v| format!("{v:.2}"))
                .unwrap_or_else(|| "-".to_string()),
            if h.ksm_running { "on" } else { "off" },
            h.hugepages_free.unwrap_or(0),
            h.hugepages_total.unwrap_or(0),
        )),
    ]));
    lines.push(Line::from(vec![
        Span::styled("history ", Style::default().fg(theme::MUTED)),
        if app.host_history.is_empty() {
            Span::raw("no samples yet")
        } else {
            let used = series(&app.host_history, |s| s.used_ratio() * 100.0);
            Span::styled(sparkline(&used, 40), Style::default().fg(theme::GOOD))
        },
        Span::raw(format!("  {} sample(s)", app.host_history.len())),
    ]));
    lines.push(Line::from(vec![
        Span::styled("share   ", Style::default().fg(theme::MUTED)),
        Span::raw(format!(
            "{} file(s) in {} · HTTP :8088 configured by `hayate share`",
            app.host.xfer_files,
            app.paths.data_dir.join("transfer").display()
        )),
    ]));
    lines.push(Line::from(Span::styled(
        "Sampled every 5s; VM history sampled every refresh (1s). Space pauses auto-refresh.",
        theme::dim(),
    )));
    lines
}

/// Build the selected VM history pane lines.
pub fn vm_lines(app: &App) -> Vec<Line<'static>> {
    let Some(vm) = app.current_vm() else {
        return vec![Line::from("No VM selected. Pick one on the VMs tab (1).")];
    };
    let (color, sym) = theme::status_style(&vm.status);
    let mut lines: Vec<Line<'static>> = vec![Line::from(vec![
        Span::styled(format!("{sym} "), Style::default().fg(color)),
        Span::styled(
            vm.name.clone(),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!(
            "  {} · {} vCPU · {} MiB configured · up {}",
            vm.status,
            vm.vcpus,
            vm.memory_mib,
            human_duration(app.live_metrics.as_ref().map(|m| m.uptime_s).unwrap_or(0.0))
        )),
    ])];

    let Some(hist) = app.vm_history.get(&vm.name) else {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "No live samples yet — start the VM to collect CPU/RSS history.",
            theme::dim(),
        )));
        return lines;
    };
    if hist.is_empty() {
        lines.push(Line::from(Span::styled(
            "No live samples yet — start the VM to collect CPU/RSS history.",
            theme::dim(),
        )));
        return lines;
    }
    let rss = series(hist, |s| s.rss_mib);
    let cpu_cores = series(hist, |s| s.cpu_cores);
    let cpu_pct: Vec<f64> = cpu_cores
        .iter()
        .map(|c| cpu_percent(*c, vm.vcpus))
        .collect();
    let last_rss = rss.last().copied().unwrap_or(0.0);
    let last_pct = cpu_pct.last().copied().unwrap_or(0.0);
    let peak_pct = cpu_pct.iter().copied().fold(0.0_f64, f64::max);
    lines.push(Line::from(""));
    lines.push(Line::from(vec![
        Span::styled("RSS  ", Style::default().fg(theme::MUTED)),
        Span::styled(sparkline(&rss, 44), Style::default().fg(theme::GOOD)),
        Span::raw(format!("  {:.0} MiB", last_rss)),
    ]));
    lines.push(Line::from(vec![
        Span::styled("CPU  ", Style::default().fg(theme::MUTED)),
        Span::styled(sparkline(&cpu_pct, 44), Style::default().fg(theme::ACCENT)),
        Span::raw(format!(
            "  {} of {} cores (peak {})",
            super::percent_label(last_pct),
            vm.vcpus,
            super::percent_label(peak_pct)
        )),
    ]));
    lines.push(Line::from(vec![
        Span::styled("load ", Style::default().fg(theme::MUTED)),
        Span::styled(bar(last_pct / 100.0, 32), Style::default().fg(theme::WARN)),
        Span::raw(format!(
            "  {} samples, last {:.2} cores",
            hist.len(),
            cpu_cores.last().copied().unwrap_or(0.0)
        )),
    ]));
    if let Some(m) = &app.live_metrics {
        lines.push(Line::from(""));
        lines.push(Line::from(format!(
            "threads {} · cpu total {:.2}s · vsz {} · rss {}",
            m.threads,
            m.cpu_seconds,
            human_kib(m.vsz_kib),
            human_kib(m.rss_kib)
        )));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use crate::charts::{History, VmSample};
    use crate::data::{HostSnapshot, Paths};
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hayate-tui-mon-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("vms")).unwrap();
        dir
    }

    fn text(lines: &[Line<'_>]) -> String {
        lines
            .iter()
            .map(|l| {
                l.spans
                    .iter()
                    .map(|s| s.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn host_lines_empty_snapshot() {
        let root = tmp("host");
        let app = App::without_host_probes(Paths::rooted(&root));
        let out = text(&host_lines(&app));
        assert!(out.contains("not sampled yet"));
        assert!(out.contains("KSM off"));
        assert!(out.contains("history"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn host_lines_with_metrics() {
        let root = tmp("host2");
        let dir = root.join("vms/one");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plan.json"), r#"{"profile":"hayate"}"#).unwrap();
        let mut app = App::without_host_probes(Paths::rooted(&root));
        app.host = HostSnapshot {
            jitter_score: Some(88),
            grade: Some("A".to_string()),
            available_kib: Some(12 * 1024 * 1024),
            total_kib: Some(16 * 1024 * 1024),
            ksm_running: true,
            hugepages_free: Some(5),
            hugepages_total: Some(50),
            xfer_files: 2,
            load_avg: Some(0.5),
        };
        let out = text(&host_lines(&app));
        assert!(out.contains("88/100 (A)"));
        assert!(out.contains("KSM on"));
        assert!(out.contains("25% used"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn vm_lines_without_history_explains() {
        let root = tmp("vm");
        let dir = root.join("vms/one");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plan.json"), r#"{"profile":"hayate","vcpus":4}"#).unwrap();
        let app = App::without_host_probes(Paths::rooted(&root));
        let out = text(&vm_lines(&app));
        assert!(out.contains("No live samples yet"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn vm_lines_with_history_show_sparklines() {
        let root = tmp("vm2");
        let dir = root.join("vms/one");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("plan.json"), r#"{"profile":"hayate","vcpus":2}"#).unwrap();
        let mut app = App::without_host_probes(Paths::rooted(&root));
        let mut hist = History::new(10);
        hist.push(VmSample {
            rss_mib: 100.0,
            cpu_cores: 0.5,
            uptime_s: 10.0,
        });
        hist.push(VmSample {
            rss_mib: 200.0,
            cpu_cores: 1.0,
            uptime_s: 20.0,
        });
        app.vm_history.insert("one".to_string(), hist);
        let out = text(&vm_lines(&app));
        assert!(out.contains("200 MiB"));
        assert!(out.contains("RSS"));
        assert!(out.contains("50%"), "output was:\n{out}");
        assert!(out.contains("2 samples"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn vm_lines_without_vm() {
        let root = tmp("none");
        let app = App::without_host_probes(Paths::rooted(&root));
        let out = text(&vm_lines(&app));
        assert!(out.contains("No VM selected"));
        let _ = fs::remove_dir_all(&root);
    }
}
