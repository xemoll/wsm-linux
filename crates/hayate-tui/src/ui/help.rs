//! Help tab: keyboard reference, palette commands and shortcut notes.

use crate::app::App;
use crate::model::PALETTE_COMMANDS;
use crate::theme;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;

/// Draw the scrollable keyboard help pane.
pub fn draw(frame: &mut Frame, app: &App, area: Rect) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Min(3)])
        .split(area);

    let header = Paragraph::new(Line::from(vec![
        Span::styled(" Keyboard reference  ", theme::bold()),
        Span::styled(
            format!(
                "scroll {}  ·  j/k PgUp/PgDn Home/End  ·  Esc or ? to leave",
                app.help_scroll.percent()
            ),
            theme::dim(),
        ),
    ]))
    .block(super::pane_block(" Help ", true));
    frame.render_widget(header, chunks[0]);

    let lines = help_lines();
    let body = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((app.help_scroll.offset().min(u16::MAX as usize) as u16, 0))
        .block(super::pane_block(" Keys & commands ", false));
    frame.render_widget(body, chunks[1]);
}

/// All help text lines rendered in the Help tab.
pub fn help_lines() -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(section("Global keys"));
    for (keys, action) in GLOBAL_KEYS {
        lines.push(binding(keys, action));
    }
    lines.push(Line::default());
    lines.push(section("Tab switching"));
    for (keys, action) in TAB_KEYS {
        lines.push(binding(keys, action));
    }
    lines.push(Line::default());
    lines.push(section("Tab-specific keys"));
    for (keys, action) in TAB_LOCAL_KEYS {
        lines.push(binding(keys, action));
    }
    lines.push(Line::default());
    lines.push(section("Command palette (press : or ? then commands)"));
    for command in PALETTE_COMMANDS {
        lines.push(Line::from(Span::styled(
            format!("  :{command}"),
            theme::accent(),
        )));
    }
    lines.push(Line::default());
    lines.push(section("Quick reference (shared key table)"));
    for (keys, action) in hayate_input::shortcuts::TUI_KEYS {
        lines.push(binding(keys, action));
    }
    lines.push(Line::default());
    lines.push(section("Editing inside input dialogs"));
    for (keys, action) in INPUT_KEYS {
        lines.push(binding(keys, action));
    }
    lines.push(Line::default());
    lines.push(section("Tips"));
    for tip in TIPS {
        lines.push(Line::from(Span::styled(format!("  • {tip}"), theme::dim())));
    }
    lines
}

const GLOBAL_KEYS: &[(&str, &str)] = &[
    ("?", "open this help / return to previous tab"),
    (":", "open the command palette"),
    ("Esc", "clear search, cancel dialog, or close help"),
    ("q", "quit wsm-linux TUI"),
    ("Ctrl+C", "quit from any dialog, finishing pending VM work"),
    ("r", "refresh VM list and metrics now"),
    ("Space", "pause / resume automatic refresh"),
    ("/", "search VMs (filters list, events and share)"),
    (
        "f",
        "cycle status filter: all → running → stopped → problems",
    ),
    ("o", "cycle sort order: name → status → memory"),
    ("Tab / Shift+Tab", "next / previous tab"),
    ("1 … 6", "jump directly to a tab"),
    ("e", "jump to Events"),
    ("m", "jump to Monitor"),
    ("l", "jump to Logs (serial log)"),
];

const TAB_KEYS: &[(&str, &str)] = &[
    ("1", "VMs — list, details, power actions, clone and delete"),
    (
        "2",
        "Monitor — host memory, jitter, KSM and VM trend charts",
    ),
    ("3", "Events — lifecycle event stream (all or selected VM)"),
    ("4", "Logs — serial / QEMU / runner / events log tail"),
    ("5", "Share — files in the host share directory"),
    ("6", "Help — this keyboard reference"),
];

const TAB_LOCAL_KEYS: &[(&str, &str)] = &[
    ("j / k or ↓ / ↑", "move selection or scroll text"),
    ("g / G or Home / End", "jump to first / last item"),
    ("PgUp / PgDn", "page through VMs or scroll text by a screen"),
    ("Enter", "start selected VM (VMs tab)"),
    ("s", "start selected VM in the background"),
    ("P / R", "pause / resume selected VM (keeps its RAM)"),
    ("S", "ask guest OS to shut down (ACPI, never forces exit)"),
    ("x", "terminate QEMU (SIGTERM, asks first; may lose work)"),
    ("K", "kill selected VM immediately (SIGKILL, asks first)"),
    ("c", "clone selected VM (asks for a new name)"),
    (
        "d",
        "delete selected VM (asks first; refuses while running)",
    ),
    ("v", "open selected VM display with the VNC viewer"),
    ("V", "start or resume the VM and open its desktop"),
    ("p", "open SSH connection to selected VM"),
    (
        "A / :apps",
        "search apps · Enter opens · F2 creates a Linux shortcut",
    ),
    ("a", "toggle Events scope: selected VM ↔ all VMs"),
    (
        "] / [ or t",
        "switch log file: serial → qemu → runner → events",
    ),
];

const INPUT_KEYS: &[(&str, &str)] = &[
    ("Enter", "submit input; y confirms destructive actions"),
    ("Esc", "cancel dialog"),
    ("← / →", "move cursor one character"),
    ("Ctrl+← / Ctrl+→ or Alt+← / Alt+→", "jump by word"),
    ("Home / End or Ctrl+A / Ctrl+E", "start / end of line"),
    ("Backspace / Delete", "delete before / under cursor"),
    ("Ctrl+U / Ctrl+K", "kill to start / kill to end"),
    ("Ctrl+W", "delete previous word"),
    ("Tab", "complete command in palette"),
];

const TIPS: &[&str] = &[
    "Space pauses sampling so the trend charts hold still while you inspect them.",
    "Search text filters the VMs list and the Events tab at the same time.",
    "Clone copies disk images with reflink when the filesystem supports it.",
    "Logs follow the newest content automatically until you scroll up.",
];

fn section(title: &str) -> Line<'static> {
    Line::from(Span::styled(
        format!("  {title}"),
        theme::bold().add_modifier(ratatui::style::Modifier::UNDERLINED),
    ))
}

fn binding(keys: &str, action: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("    {keys:<32}"), theme::accent()),
        Span::raw(action.to_string()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_lists_every_tab_and_core_keys() {
        let text: String = help_lines()
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect::<Vec<_>>()
            .join(" ");
        for needle in [
            "VMs", "Monitor", "Events", "Logs", "Share", "Help", "Ctrl+C", "Enter", "clone",
            "delete", "kill", "Ctrl+W", ":refresh",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in help: {text}");
        }
    }

    #[test]
    fn palette_commands_all_have_help_entries() {
        let text: String = help_lines()
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect::<Vec<_>>()
            .join("\n");
        for cmd in PALETTE_COMMANDS {
            assert!(
                text.contains(&format!(":{cmd}")),
                "palette {cmd} not in help"
            );
        }
    }
}
