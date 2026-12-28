//! Share tab: files in the host transfer directory and their ages.

use crate::app::App;
use crate::charts::human_bytes;
use crate::data::{format_age, ShareFile};
use crate::theme;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};
use ratatui::Frame;
use std::time::SystemTime;

/// Draw the share browser: directory summary plus a selectable file list.
pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let chunks = ratatui::layout::Layout::default()
        .direction(ratatui::layout::Direction::Vertical)
        .constraints([
            ratatui::layout::Constraint::Length(4),
            ratatui::layout::Constraint::Min(3),
        ])
        .split(area);

    render_summary(frame, app, chunks[0]);
    render_list(frame, app, chunks[1]);
}

fn render_summary(frame: &mut Frame, app: &App, area: Rect) {
    let dir = app.paths.data_dir.join("transfer").display().to_string();
    let width = usize::from(area.width.saturating_sub(4));
    let dir_display = if dir.chars().count() > width {
        let tail: String = dir.chars().rev().take(width.saturating_sub(1)).collect();
        format!("…{}", tail.chars().rev().collect::<String>())
    } else {
        dir
    };
    let lines = vec![
        Line::from(vec![
            Span::raw(" "),
            Span::styled(dir_display, theme::bold()),
        ]),
        Line::from(vec![
            Span::styled(" Send to guest: ", theme::dim()),
            Span::styled("wsm-linux transfer push <vm> <file>", theme::bold()),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(lines).block(super::pane_block(" Share · host transfer folder ", false)),
        area,
    );
}

fn render_list(frame: &mut Frame, app: &App, area: Rect) {
    if app.share_rows.is_empty() {
        let hint = if app.loading_files() {
            " Reading transfer folder…"
        } else if app.share_files.is_empty() {
            " Drop files in this folder, then press r to refresh."
        } else {
            " No matching files. Press Esc to clear the search."
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(hint, theme::dim())))
                .block(super::pane_block(" Files ", true)),
            area,
        );
        return;
    }

    let now = SystemTime::now();
    let (offset, rows) = super::list_window(app.share_selected, app.share_rows.len(), area);
    let items: Vec<ListItem<'static>> = app
        .share_rows
        .iter()
        .skip(offset)
        .take(rows)
        .map(|&index| share_item(index, &app.share_files[index], now))
        .collect();
    let mut state = ListState::default();
    state.select(Some(app.share_selected - offset));
    frame.render_stateful_widget(
        List::new(items)
            .block(super::pane_block(
                format!(
                    " Files ({}/{}) ",
                    app.share_selected + 1,
                    app.share_rows.len()
                ),
                true,
            ))
            .highlight_symbol("> ")
            .highlight_style(theme::highlight()),
        area,
        &mut state,
    );
}

/// Build one share row: marker, name, byte size, and age.
pub fn share_item(index: usize, file: &ShareFile, now: SystemTime) -> ListItem<'static> {
    let _ = index;
    let name = super::vms::truncate(&file.name, 34);
    let age = format_age(file.modified, now);
    ListItem::new(Line::from(vec![
        Span::styled(
            format!("{name:<34}"),
            Style::default().add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("{:>10}  ", human_bytes(file.size)), theme::dim()),
        Span::styled(format!("{age:>10}"), theme::dim()),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn file(name: &str, size: u64, _age_secs: u64) -> ShareFile {
        ShareFile {
            name: name.to_string(),
            size,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
        }
    }

    #[test]
    fn share_file_metadata_is_displayed() {
        let f = file("report.pdf", 2048, 0);
        assert_eq!(f.name, "report.pdf");
        assert!(human_bytes(f.size).contains("2"));
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_120);
        assert_eq!(format_age(f.modified, now), "2m ago");
        let _ = share_item(0, &f, now);
    }
}
