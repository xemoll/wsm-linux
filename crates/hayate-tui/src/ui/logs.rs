//! Logs tab: tail of serial, QEMU, runner or events files.

use crate::app::{App, LOG_PAGE};
use crate::model::LogKind;
use crate::theme;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::Frame;

/// Draw the log toolbar and scrolling log body.
pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(3)])
        .split(area);

    let vm = app
        .selected_name()
        .unwrap_or_else(|| "(no VM selected)".to_string());
    let mut tabs: Vec<Span<'static>> = vec![Span::raw(" Log file: ")];
    for kind in LogKind::ALL {
        let active = kind == app.log_kind;
        tabs.push(Span::styled(
            format!(" {} ", kind.label()),
            theme::tab_style(active),
        ));
        tabs.push(Span::raw(" "));
    }
    tabs.push(Span::styled(
        format!(
            "  {} lines · scroll {}{}",
            app.log_lines.len(),
            app.log_scroll.percent(),
            if app.log_scroll.at_bottom() && !app.log_lines.is_empty() {
                " (live tail)"
            } else {
                ""
            }
        ),
        theme::dim(),
    ));
    frame.render_widget(
        Paragraph::new(Line::from(tabs)).block(
            ratatui::widgets::Block::default()
                .borders(ratatui::widgets::Borders::ALL)
                .border_style(Style::default().fg(theme::MUTED))
                .title(format!(" {vm} · {} ", app.log_path)),
        ),
        chunks[0],
    );

    let lines: Vec<Line<'static>> = if let Some(err) = &app.log_error {
        vec![Line::from(Span::styled(
            format!(" cannot read log: {err}"),
            Style::default().fg(theme::BAD),
        ))]
    } else if app.log_lines.is_empty() {
        let hint = if app.selected_name().is_none() {
            "no VM selected — create or select a VM on the VMs tab".to_string()
        } else {
            format!(
                "no {} lines yet — {} (start the VM, or press ] to switch log)",
                app.log_kind.label(),
                app.log_path
            )
        };
        vec![Line::from(Span::styled(hint, theme::dim()))]
    } else {
        let max_offset = app.log_lines.len().saturating_sub(LOG_PAGE);
        let offset = app.log_scroll.offset().min(max_offset);
        app.log_lines
            .iter()
            .enumerate()
            .skip(offset)
            .take(LOG_PAGE)
            .map(|(i, line)| format_log_line(i + 1, line))
            .collect()
    };
    frame.render_widget(
        Paragraph::new(lines).block(super::pane_block(
            format!(" {} log ", app.log_kind.label()),
            false,
        )),
        chunks[1],
    );
}

/// Choose a colour for a log line based on common severity keywords.
pub fn log_line_color(line: &str) -> Option<Color> {
    let lower = line.to_ascii_lowercase();
    if lower.contains("error")
        || lower.contains("fatal")
        || lower.contains("panic")
        || lower.contains("failed")
        || lower.contains("traceback")
    {
        Some(theme::BAD)
    } else if lower.contains("warn") {
        Some(theme::WARN)
    } else if lower.contains("ready") || lower.contains("started") || lower.contains("boot") {
        Some(theme::GOOD)
    } else {
        None
    }
}

/// Format one numbered log line.
pub fn format_log_line(number: usize, text: &str) -> Line<'static> {
    let style = match log_line_color(text) {
        Some(c) => Style::default().fg(c),
        None => Style::default(),
    };
    Line::from(vec![
        Span::styled(
            format!("{number:>5} "),
            Style::default()
                .fg(theme::MUTED)
                .add_modifier(Modifier::DIM),
        ),
        Span::styled(text.to_string(), style),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn line_numbers_are_right_aligned() {
        let line = format_log_line(7, "hello");
        let text = render(&line);
        assert!(text.starts_with("    7 hello"));
        let big = render(&format_log_line(123456, "x"));
        assert!(big.starts_with("123456 x"));
    }

    #[test]
    fn severity_colours() {
        assert_eq!(log_line_color("ERROR: disk full"), Some(theme::BAD));
        assert_eq!(log_line_color("kernel panic"), Some(theme::BAD));
        assert_eq!(log_line_color("WARNING: slow"), Some(theme::WARN));
        assert_eq!(log_line_color("boot complete"), Some(theme::GOOD));
        assert_eq!(log_line_color("plain output"), None);
    }
}
