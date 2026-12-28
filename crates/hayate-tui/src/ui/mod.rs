//! Rendering layer: header, per-tab bodies, footer and modal overlays.

pub mod events;
pub mod help;
pub mod logs;
pub mod monitor;
pub mod overlays;
pub mod share;
pub mod vms;

use crate::app::App;
use crate::model::Tab;
use crate::theme::{self, ACCENT};
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;

/// Smallest terminal size that can show the dashboard without clipping.
pub const MIN_WIDTH: u16 = 60;
/// Smallest terminal height that can show header, body and footer.
pub const MIN_HEIGHT: u16 = 16;

pub fn resize(app: &mut App, width: u16, height: u16) {
    if width < MIN_WIDTH || height < MIN_HEIGHT {
        return;
    }
    let rows = usize::from(height - 4 - 1 - 2);
    app.vm_page = rows;
    app.share_page = rows - 4;
    app.event_scroll.set_tail(app.event_scroll.len(), rows);
    app.log_scroll.set_tail(app.log_lines.len(), rows - 3);
    app.help_scroll
        .set_bounds(help::body().line_count(width - 2), rows - 3);
}

fn list_window(selected: usize, total: usize, area: Rect) -> (usize, usize) {
    let rows = usize::from(area.height.saturating_sub(2)).max(1);
    (
        selected
            .saturating_sub(rows / 2)
            .min(total.saturating_sub(rows)),
        rows,
    )
}

/// Draw the full dashboard for the current state.
pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.width < MIN_WIDTH || area.height < MIN_HEIGHT {
        render_too_small(frame, area);
        return;
    }
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(4),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(area);

    render_header(frame, app, chunks[0]);
    match app.tab {
        Tab::Vms => vms::draw(frame, app, chunks[1]),
        Tab::Monitor => monitor::draw(frame, app, chunks[1]),
        Tab::Events => events::draw(frame, app, chunks[1]),
        Tab::Logs => logs::draw(frame, app, chunks[1]),
        Tab::Share => share::draw(frame, app, chunks[1]),
        Tab::Help => help::draw(frame, app, chunks[1]),
    }
    render_footer(frame, app, chunks[2]);
    overlays::draw(frame, app);
}

/// Friendly placeholder shown while the terminal is smaller than the layout
/// needs, instead of rendering a truncated and unusable dashboard.
fn render_too_small(frame: &mut Frame, area: Rect) {
    frame.render_widget(Clear, area);
    let mut lines = vec![Line::from(Span::styled(
        "Terminal too small",
        Style::default()
            .fg(theme::WARN)
            .add_modifier(Modifier::BOLD),
    ))];
    if area.height >= 2 {
        lines.push(Line::from(Span::styled(
            format!(
                "need at least {MIN_WIDTH}x{MIN_HEIGHT}, current {}x{}",
                area.width, area.height
            ),
            theme::dim(),
        )));
    }
    let text_area = if area.height >= 4 && area.width >= 20 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Fill(1),
                Constraint::Length(lines.len() as u16),
                Constraint::Fill(1),
            ])
            .split(area);
        chunks[1]
    } else {
        area
    };
    frame.render_widget(
        Paragraph::new(lines).alignment(Alignment::Center),
        text_area,
    );
}

fn render_header(frame: &mut Frame, app: &App, area: ratatui::layout::Rect) {
    let mut top: Vec<Span<'static>> = vec![
        Span::styled(
            " wsm-linux ",
            Style::default().fg(ACCENT).add_modifier(Modifier::BOLD),
        ),
        Span::raw(format!("— {} VM(s)", app.vms.len())),
    ];
    if app.paused {
        top.push(Span::styled(
            " · ⏸ PAUSED",
            Style::default()
                .fg(theme::WARN)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if !app.host_summary.is_empty() {
        top.push(Span::styled(
            format!(" · {}", app.host_summary),
            Style::default().fg(theme::GOOD),
        ));
    }

    let mut tabs: Vec<Span<'static>> = vec![Span::raw(" ")];
    for tab in Tab::ALL {
        let active = tab == app.tab;
        tabs.push(Span::styled(
            format!(" {} {} ", tab.digit(), tab.label()),
            theme::tab_style(active),
        ));
        tabs.push(Span::raw(" "));
    }
    if !app.search_text().is_empty() {
        tabs.push(Span::styled(
            format!(" /{}/ ", app.search_text()),
            Style::default().fg(Color::Magenta),
        ));
    }
    if app.filter != crate::model::StatusFilter::All {
        tabs.push(Span::styled(
            format!("[{}] ", app.filter.label()),
            Style::default().fg(theme::WARN),
        ));
    }
    if app.sort != crate::model::SortMode::Name {
        tabs.push(Span::styled(
            format!("↑{} ", app.sort.label()),
            theme::dim(),
        ));
    }

    let header = Paragraph::new(vec![Line::from(top), Line::from(tabs)]).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::MUTED)),
    );
    frame.render_widget(header, area);
}

fn render_footer(frame: &mut Frame, app: &App, area: ratatui::layout::Rect) {
    let line = if let Some(msg) = app.message.as_ref().filter(|msg| msg.is_fresh()) {
        Line::from(Span::styled(
            format!(" {}", msg.text),
            Style::default()
                .fg(theme::message_color(msg.level))
                .add_modifier(Modifier::BOLD),
        ))
    } else if let Some(label) = app.busy() {
        Line::from(format!(
            " {label}{}",
            if app.should_quit {
                " · quitting when finished"
            } else {
                ""
            }
        ))
    } else {
        default_footer(app)
    };
    frame.render_widget(Paragraph::new(line), area);
}

/// Footer hint line shown when no message is active.
pub fn default_footer(app: &App) -> Line<'static> {
    let text = match app.tab {
        Tab::Vms => {
            " ↑↓ select · V desktop · A apps · S shutdown · ? help · q quit · P/R pause/resume · / search"
        }
        Tab::Monitor => " m monitor · 1 VMs · 2 Monitor · 3 Events · 4 Logs · 5 Share · 6 Help · : command",
        Tab::Events => " ↑↓ scroll · a scope · / search events · ? help · q quit",
        Tab::Logs => " ↑↓ scroll · [ ] cycle log · g/G top/end · l serial · ? help · q quit",
        Tab::Share => " ↑↓ select · / search files · r refresh · ? help · q quit",
        Tab::Help => " ↑↓ scroll · PgUp/PgDn page · ? close help · q quit",
    };
    Line::from(Span::styled(format!(" {text}"), theme::dim()))
}

/// A single-line, fixed-width progress bar plus a percentage label.
pub fn percent_label(value: f64) -> String {
    if !value.is_finite() {
        return "0%".to_string();
    }
    format!("{:.0}%", value.clamp(0.0, 100.0))
}

/// Standard bordered block used by tab panes.
pub fn pane_block(title: impl Into<String>, focused: bool) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border_style(focused))
        .title(Span::styled(
            format!(" {} ", title.into()),
            Style::default()
                .fg(if focused { ACCENT } else { theme::MUTED })
                .add_modifier(Modifier::BOLD),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_labels() {
        assert_eq!(percent_label(50.0), "50%");
        assert_eq!(percent_label(-3.0), "0%");
        assert_eq!(percent_label(140.0), "100%");
        assert_eq!(percent_label(f64::NAN), "0%");
    }
}
