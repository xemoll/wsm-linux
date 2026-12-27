//! Events tab: parsed `events.jsonl` stream for the selected VM or all VMs.

use crate::app::App;
use crate::charts::human_bytes;
use crate::data::{format_clock, EventRecord};
use crate::theme;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

/// Draw the events table.
pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let filtered = filtered_events(app);
    let title = if app.search.is_empty() {
        format!(
            " Events — {} ({} event(s)) ",
            app.event_scope.label(),
            filtered.len()
        )
    } else {
        format!(
            " Events — {} ({} / {} match /{}/) ",
            app.event_scope.label(),
            filtered.len(),
            app.events.len(),
            app.search
        )
    };
    let max_offset = filtered.len().saturating_sub(crate::app::TEXT_PAGE);
    let offset = app.event_scroll.offset().min(max_offset);
    let lines: Vec<Line<'static>> = if filtered.is_empty() {
        vec![Line::from(Span::styled(
            if app.events.is_empty() {
                " no events recorded yet — start a VM or press a to show all VMs"
            } else {
                " no events match the current search"
            },
            theme::dim(),
        ))]
    } else {
        filtered.iter().map(|ev| format_event_line(ev)).collect()
    };
    let paragraph = Paragraph::new(lines)
        .block(super::pane_block(title, true))
        .scroll((offset as u16, 0));
    frame.render_widget(paragraph, area);
}

/// Filter the loaded events by the global search text.
pub fn filtered_events(app: &App) -> Vec<&EventRecord> {
    let q = app.search.trim().to_ascii_lowercase();
    app.events
        .iter()
        .filter(|ev| {
            q.is_empty()
                || ev.vm.to_ascii_lowercase().contains(&q)
                || ev.event.to_ascii_lowercase().contains(&q)
                || ev.detail.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

/// Colour for an event kind.
pub fn event_style(event: &str, detail: &str) -> Style {
    match event {
        "started" => Style::default().fg(theme::ACCENT),
        "running" => Style::default().fg(theme::GOOD),
        "exited" => {
            if detail.contains("code=0") && !detail.contains("signal=") {
                Style::default().fg(theme::GOOD)
            } else {
                Style::default().fg(theme::BAD)
            }
        }
        "signal" => Style::default().fg(theme::WARN),
        "affinity" => Style::default().fg(theme::MUTED),
        "raw" => theme::dim(),
        _ => Style::default(),
    }
}

/// Render one event as a table-like line.
pub fn format_event_line(ev: &EventRecord) -> Line<'static> {
    let muted = Style::default().fg(theme::MUTED);
    let detail = if ev.detail.is_empty() {
        String::new()
    } else {
        format!("  {}", ev.detail)
    };
    Line::from(vec![
        Span::styled(format!(" {} ", format_clock(ev.ts)), muted),
        Span::styled(
            format!("{:<10}", super::vms::truncate(&ev.vm, 10)),
            Style::default().add_modifier(ratatui::style::Modifier::BOLD),
        ),
        Span::styled(
            format!("{:<9}", ev.event),
            event_style(&ev.event, &ev.detail),
        ),
        Span::raw(if detail.is_empty() {
            format!(" ({})", human_bytes(ev.raw.len() as u64))
        } else {
            detail
        }),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::EventRecord;

    fn ev(vm: &str, ts: i64, kind: &str, detail: &str) -> EventRecord {
        EventRecord {
            vm: vm.to_string(),
            ts,
            event: kind.to_string(),
            detail: detail.to_string(),
            raw: "{}".to_string(),
        }
    }

    fn line_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn event_line_contains_columns() {
        let line = format_event_line(&ev("macos", 1700000000, "started", "pid=42 argv=9 args"));
        let text = line_text(&line);
        assert!(text.contains("macos"));
        assert!(text.contains("started"));
        assert!(text.contains("pid=42"));
        assert_eq!(text.matches(':').count(), 2);
        assert!(line.spans[0].style.fg.is_some());
    }

    #[test]
    fn event_line_handles_unknown_clock_and_empty_detail() {
        let line = format_event_line(&ev("vm", 0, "raw", ""));
        let text = line_text(&line);
        assert!(text.contains("--:--:--"));
        assert!(text.contains("raw"));
        assert!(text.contains("2 B"));
    }

    #[test]
    fn event_styles_distinguish_exit_codes() {
        assert_eq!(
            event_style("exited", "code=0"),
            event_style("exited", "code=0")
        );
        assert_ne!(
            event_style("exited", "code=0"),
            event_style("exited", "code=1")
        );
        assert_ne!(
            event_style("running", ""),
            event_style("exited", "signal=15")
        );
    }

    #[test]
    fn truncation_long_vm_names() {
        let line = format_event_line(&ev("very-long-vm-name", 10, "running", ""));
        let text = line_text(&line);
        assert!(text.contains("very-long…"));
    }
}
