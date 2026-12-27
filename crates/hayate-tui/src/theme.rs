//! Colour palette and style helpers for the dashboard.

use crate::model::{MessageLevel, Tab};
use ratatui::style::{Color, Modifier, Style};

/// Accent colour used for the title and active tab.
pub const ACCENT: Color = Color::Cyan;
/// Colour for healthy/running indicators.
pub const GOOD: Color = Color::Green;
/// Colour for transitional states.
pub const WARN: Color = Color::Yellow;
/// Colour for errors and crashed VMs.
pub const BAD: Color = Color::Red;
/// Colour for secondary text.
pub const MUTED: Color = Color::DarkGray;

/// Map a VM status to a colour and glyph, identical to the classic TUI.
pub fn status_style(status: &str) -> (Color, &'static str) {
    match status {
        "running" => (GOOD, "●"),
        "paused" => (WARN, "Ⅱ"),
        "starting" => (WARN, "◌"),
        "crashed" => (BAD, "✖"),
        "stale" => (BAD, "!"),
        _ => (MUTED, "○"),
    }
}

/// Colour used for a footer message severity.
pub fn message_color(level: MessageLevel) -> Color {
    match level {
        MessageLevel::Info => WARN,
        MessageLevel::Warn => WARN,
        MessageLevel::Error => BAD,
    }
}

/// Bold style.
pub fn bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

/// Dimmed style for hints.
pub fn dim() -> Style {
    Style::default().fg(MUTED)
}

/// Style for a tab label depending on whether it is active.
pub fn tab_style(active: bool) -> Style {
    if active {
        Style::default()
            .fg(Color::Black)
            .bg(ACCENT)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(Color::Gray)
    }
}

/// Style for the row highlight of lists.
pub fn highlight() -> Style {
    Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
}

/// Style for block borders, brighter when the pane has focus.
pub fn accent() -> Style {
    Style::default().fg(ACCENT)
}

pub fn border_style(focused: bool) -> Style {
    if focused {
        Style::default().fg(ACCENT)
    } else {
        Style::default().fg(MUTED)
    }
}

/// Plain text of every tab label, used in tests.
pub fn tab_labels() -> Vec<&'static str> {
    Tab::ALL.iter().map(|t| t.label()).collect()
}

/// One-line description of the current tab for the footer.
pub fn tab_summary(tab: Tab) -> &'static str {
    tab.description()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_glyphs_match_contract() {
        assert_eq!(status_style("running"), (GOOD, "●"));
        assert_eq!(status_style("paused"), (WARN, "Ⅱ"));
        assert_eq!(status_style("starting"), (WARN, "◌"));
        assert_eq!(status_style("crashed"), (BAD, "✖"));
        assert_eq!(status_style("stale"), (BAD, "!"));
        assert_eq!(status_style("stopped"), (MUTED, "○"));
        assert_eq!(status_style("anything"), (MUTED, "○"));
    }

    #[test]
    fn tabs_have_labels() {
        assert_eq!(
            tab_labels(),
            vec!["VMs", "Monitor", "Events", "Logs", "Share", "Help"]
        );
        for tab in Tab::ALL {
            assert!(!tab_summary(tab).is_empty());
        }
    }

    #[test]
    fn message_colours() {
        assert_eq!(message_color(MessageLevel::Error), BAD);
        assert_eq!(message_color(MessageLevel::Info), WARN);
    }

    #[test]
    fn tab_styles_differ_by_state() {
        assert_ne!(tab_style(true), tab_style(false));
        assert_ne!(border_style(true), border_style(false));
    }
}
