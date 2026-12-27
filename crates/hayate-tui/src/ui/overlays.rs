//! Modal overlays: confirmation dialogs, text input and command palette.

use crate::app::App;
use crate::input::InputLine;
use crate::model::Overlay;
use crate::theme;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

/// Draw whichever overlay is active, if any.
pub fn draw(frame: &mut Frame, app: &App) {
    match &app.overlay {
        Overlay::None => {}
        Overlay::Confirm { name, action } => draw_confirm(frame, name, *action),
        Overlay::Input { kind, title, line } => {
            let _ = kind;
            draw_input(frame, title, line)
        }
        Overlay::Palette { line, selected } => draw_palette(frame, line, *selected),
    }
}

fn popup_rect(area: Rect, width: u16, height: u16) -> Rect {
    let width = width.min(area.width.saturating_sub(2)).max(10);
    let height = height.min(area.height.saturating_sub(2)).max(5);
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage(
                (100 - (height as u32 * 100 / area.height.max(1) as u32).min(100)) as u16 / 2,
            ),
            Constraint::Length(height),
            Constraint::Min(0),
        ])
        .split(area);
    let horizontal = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(
                (100 - (width as u32 * 100 / area.width.max(1) as u32).min(100)) as u16 / 2,
            ),
            Constraint::Length(width),
            Constraint::Min(0),
        ])
        .split(vertical[1]);
    horizontal[1]
}

fn draw_confirm(frame: &mut Frame, name: &str, action: crate::model::ConfirmAction) {
    let area = frame.area();
    let rect = popup_rect(area, 58, 9);
    frame.render_widget(Clear, rect);
    let warning = match action {
        crate::model::ConfirmAction::Kill => "immediate SIGKILL — unsaved guest state is lost",
        crate::model::ConfirmAction::Delete => "removes the VM directory and all of its disks",
    };
    let lines = vec![
        Line::default(),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format!("{} VM ", action.verb()),
                Style::default()
                    .fg(theme::WARN)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(name.to_string(), theme::accent()),
            Span::raw("?"),
        ]),
        Line::default(),
        Line::from(Span::styled(format!("  {warning}"), theme::dim())),
        Line::default(),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(
                format!("[{}] yes", action.hotkey()),
                Style::default()
                    .fg(theme::GOOD)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("    "),
            Span::styled("[n / Esc] cancel", theme::dim()),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(lines)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(theme::WARN))
                    .title(format!(" Confirm {} ", action.verb())),
            )
            .wrap(Wrap { trim: false }),
        rect,
    );
}

fn draw_input(frame: &mut Frame, title: &str, line: &InputLine) {
    let area = frame.area();
    let rect = popup_rect(area, 62, 8);
    frame.render_widget(Clear, rect);
    let body = vec![
        Line::default(),
        Line::from(vec![
            Span::styled("  ", theme::dim()),
            Span::styled(line.rendered_with_cursor(), theme::bold()),
        ]),
        Line::default(),
        Line::from(Span::styled(
            "  Enter confirm · Esc cancel · Ctrl+U clear line · Ctrl+W delete word",
            theme::dim(),
        )),
    ];
    frame.render_widget(
        Paragraph::new(body)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::default().fg(theme::ACCENT))
                    .title(format!(" {title} ")),
            )
            .wrap(Wrap { trim: false }),
        rect,
    );
}

fn draw_palette(frame: &mut Frame, line: &InputLine, selected: usize) {
    let area = frame.area();
    let width = area.width.saturating_sub(12).clamp(20, 74);
    let max_height = area.height.saturating_sub(6).clamp(6, 18);
    let rect = popup_rect(area, width, max_height);
    frame.render_widget(Clear, rect);

    let inner_height = max_height.saturating_sub(4) as usize;
    let suggestions = crate::model::palette_suggestions(line.value());
    let items: Vec<ListItem<'static>> = suggestions
        .iter()
        .take(inner_height.max(1))
        .map(|name| {
            ListItem::new(Line::from(Span::styled(
                format!(" :{name}"),
                theme::accent(),
            )))
        })
        .collect();
    let list_height = items.len() as u16 + 2;

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(list_height.min(max_height.saturating_sub(3))),
        ])
        .split(rect);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" :", theme::accent()),
            Span::styled(line.rendered_with_cursor(), theme::bold()),
        ]))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme::ACCENT))
                .title(" Command palette — Enter run · Tab complete · Esc close "),
        ),
        chunks[0],
    );

    let mut state = ListState::default();
    let visible = items.len();
    let sel = if visible == 0 {
        None
    } else {
        Some(selected.min(visible - 1))
    };
    state.select(sel);
    let empty_hint = vec![ListItem::new(Line::from(Span::styled(
        "  no matching command",
        theme::dim(),
    )))];
    let list = List::new(if items.is_empty() { empty_hint } else { items })
        .highlight_style(theme::highlight());
    frame.render_stateful_widget(
        list.block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(theme::MUTED)),
        ),
        chunks[1],
        &mut state,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    #[test]
    fn popup_rect_stays_inside_area() {
        let area = Rect::new(0, 0, 80, 24);
        let r = popup_rect(area, 58, 9);
        assert!(r.x >= area.x && r.y >= area.y);
        assert!(r.x + r.width <= area.x + area.width);
        assert!(r.y + r.height <= area.y + area.height);
        assert!(r.width >= 10 && r.height >= 5);
    }

    #[test]
    fn palette_renders_suggestions() {
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        let line = InputLine::with_text("st");
        terminal.draw(|f| draw_palette(f, &line, 0)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let text: String = buffer.content.iter().map(|c| c.symbol()).collect();
        assert!(text.contains(":start"));
        assert!(text.contains("Command palette"));
    }
}
