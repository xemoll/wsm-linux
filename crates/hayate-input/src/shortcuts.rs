//! Curated keyboard shortcut reference for macOS guests and the Hayate TUI.

use crate::chord::{KeyChord, KeyError};
use serde::Serialize;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Shortcut {
    pub id: &'static str,
    pub category: &'static str,
    /// Chord syntax understood by [`KeyChord::parse`].
    pub keys: &'static str,
    pub title: &'static str,
    pub note: &'static str,
}

/// macOS shortcuts that work in a Hayate guest (Cmd maps to QEMU Meta,
/// which macOS sees as the Command key).
pub const MACOS_SHORTCUTS: &[Shortcut] = &[
    Shortcut {
        id: "spotlight",
        category: "System",
        keys: "cmd+spc",
        title: "Spotlight search",
        note: "Cmd+Space",
    },
    Shortcut {
        id: "mission_control",
        category: "System",
        keys: "ctrl+up",
        title: "Mission Control",
        note: "Ctrl+Up",
    },
    Shortcut {
        id: "app_expose",
        category: "System",
        keys: "ctrl+down",
        title: "App Exposé",
        note: "Ctrl+Down",
    },
    Shortcut {
        id: "show_desktop",
        category: "System",
        keys: "f11",
        title: "Show Desktop",
        note: "F11",
    },
    Shortcut {
        id: "launchpad",
        category: "System",
        keys: "f4",
        title: "Launchpad",
        note: "F4",
    },
    Shortcut {
        id: "lock_screen",
        category: "System",
        keys: "cmd+ctrl+q",
        title: "Lock Screen",
        note: "Cmd+Ctrl+Q",
    },
    Shortcut {
        id: "logout",
        category: "System",
        keys: "cmd+shift+q",
        title: "Log Out",
        note: "Cmd+Shift+Q",
    },
    Shortcut {
        id: "sleep",
        category: "System",
        keys: "cmd+alt+power",
        title: "Sleep",
        note: "Cmd+Option+Power",
    },
    Shortcut {
        id: "force_quit",
        category: "System",
        keys: "cmd+alt+esc",
        title: "Force Quit dialog",
        note: "Cmd+Option+Esc",
    },
    Shortcut {
        id: "screenshot",
        category: "System",
        keys: "cmd+shift+3",
        title: "Screenshot (whole screen)",
        note: "Cmd+Shift+3",
    },
    Shortcut {
        id: "screenshot_selection",
        category: "System",
        keys: "cmd+shift+4",
        title: "Screenshot (selection)",
        note: "Cmd+Shift+4",
    },
    Shortcut {
        id: "screenshot_options",
        category: "System",
        keys: "cmd+shift+5",
        title: "Screenshot toolbar",
        note: "Cmd+Shift+5",
    },
    Shortcut {
        id: "screenshot_clipboard",
        category: "System",
        keys: "cmd+ctrl+shift+3",
        title: "Screenshot to clipboard",
        note: "Cmd+Ctrl+Shift+3",
    },
    Shortcut {
        id: "app_switcher",
        category: "System",
        keys: "cmd+tab",
        title: "Switch applications",
        note: "Cmd+Tab",
    },
    Shortcut {
        id: "switch_window",
        category: "System",
        keys: "cmd+grave_accent",
        title: "Switch windows of app",
        note: "Cmd+`",
    },
    Shortcut {
        id: "emoji",
        category: "System",
        keys: "cmd+ctrl+spc",
        title: "Emoji & symbols picker",
        note: "Cmd+Ctrl+Space",
    },
    Shortcut {
        id: "finder",
        category: "Finder",
        keys: "cmd+n",
        title: "New Finder window",
        note: "Cmd+N",
    },
    Shortcut {
        id: "new_folder",
        category: "Finder",
        keys: "cmd+shift+n",
        title: "New folder",
        note: "Cmd+Shift+N",
    },
    Shortcut {
        id: "quick_look",
        category: "Finder",
        keys: "spc",
        title: "Quick Look selected file",
        note: "Space",
    },
    Shortcut {
        id: "rename",
        category: "Finder",
        keys: "ret",
        title: "Rename selected file",
        note: "Return",
    },
    Shortcut {
        id: "trash",
        category: "Finder",
        keys: "cmd+backspace",
        title: "Move to Trash",
        note: "Cmd+Delete",
    },
    Shortcut {
        id: "copy",
        category: "Editing",
        keys: "cmd+c",
        title: "Copy",
        note: "Cmd+C",
    },
    Shortcut {
        id: "cut",
        category: "Editing",
        keys: "cmd+x",
        title: "Cut",
        note: "Cmd+X",
    },
    Shortcut {
        id: "paste",
        category: "Editing",
        keys: "cmd+v",
        title: "Paste",
        note: "Cmd+V",
    },
    Shortcut {
        id: "paste_plain",
        category: "Editing",
        keys: "cmd+shift+v",
        title: "Paste and Match Style",
        note: "Cmd+Shift+V",
    },
    Shortcut {
        id: "undo",
        category: "Editing",
        keys: "cmd+z",
        title: "Undo",
        note: "Cmd+Z",
    },
    Shortcut {
        id: "redo",
        category: "Editing",
        keys: "cmd+shift+z",
        title: "Redo",
        note: "Cmd+Shift+Z",
    },
    Shortcut {
        id: "select_all",
        category: "Editing",
        keys: "cmd+a",
        title: "Select All",
        note: "Cmd+A",
    },
    Shortcut {
        id: "find",
        category: "Editing",
        keys: "cmd+f",
        title: "Find",
        note: "Cmd+F",
    },
    Shortcut {
        id: "find_next",
        category: "Editing",
        keys: "cmd+g",
        title: "Find Next",
        note: "Cmd+G",
    },
    Shortcut {
        id: "word_left",
        category: "Editing",
        keys: "alt+left",
        title: "Move word left",
        note: "Option+Left",
    },
    Shortcut {
        id: "word_right",
        category: "Editing",
        keys: "alt+right",
        title: "Move word right",
        note: "Option+Right",
    },
    Shortcut {
        id: "line_start",
        category: "Editing",
        keys: "cmd+left",
        title: "Beginning of line",
        note: "Cmd+Left",
    },
    Shortcut {
        id: "line_end",
        category: "Editing",
        keys: "cmd+right",
        title: "End of line",
        note: "Cmd+Right",
    },
    Shortcut {
        id: "delete_word",
        category: "Editing",
        keys: "alt+backspace",
        title: "Delete word backwards",
        note: "Option+Delete",
    },
    Shortcut {
        id: "new_tab",
        category: "Windows",
        keys: "cmd+t",
        title: "New tab (browser/Terminal)",
        note: "Cmd+T",
    },
    Shortcut {
        id: "close_tab",
        category: "Windows",
        keys: "cmd+w",
        title: "Close window/tab",
        note: "Cmd+W",
    },
    Shortcut {
        id: "close",
        category: "Windows",
        keys: "cmd+q",
        title: "Quit application",
        note: "Cmd+Q",
    },
    Shortcut {
        id: "hide",
        category: "Windows",
        keys: "cmd+h",
        title: "Hide application",
        note: "Cmd+H",
    },
    Shortcut {
        id: "minimize",
        category: "Windows",
        keys: "cmd+m",
        title: "Minimize window",
        note: "Cmd+M",
    },
    Shortcut {
        id: "zoom",
        category: "Windows",
        keys: "cmd+ctrl+f",
        title: "Toggle full screen",
        note: "Cmd+Ctrl+F",
    },
    Shortcut {
        id: "new_window",
        category: "Windows",
        keys: "cmd+shift+w",
        title: "Close window",
        note: "Cmd+Shift+W",
    },
    Shortcut {
        id: "terminal_clear",
        category: "Terminal",
        keys: "cmd+k",
        title: "Clear scrollback (Terminal)",
        note: "Cmd+K",
    },
    Shortcut {
        id: "terminal_interrupt",
        category: "Terminal",
        keys: "ctrl+c",
        title: "Interrupt process",
        note: "Ctrl+C",
    },
    Shortcut {
        id: "terminal_eof",
        category: "Terminal",
        keys: "ctrl+d",
        title: "End of input",
        note: "Ctrl+D",
    },
    Shortcut {
        id: "terminal_suspend",
        category: "Terminal",
        keys: "ctrl+z",
        title: "Suspend process",
        note: "Ctrl+Z",
    },
    Shortcut {
        id: "terminal_clear_line",
        category: "Terminal",
        keys: "ctrl+u",
        title: "Clear line",
        note: "Ctrl+U",
    },
    Shortcut {
        id: "terminal_clear_screen",
        category: "Terminal",
        keys: "ctrl+l",
        title: "Clear screen",
        note: "Ctrl+L",
    },
];

/// Keyboard reference for the Hayate TUI (kept in sync with hayate-tui).
pub const TUI_KEYS: &[(&str, &str)] = &[
    ("j / Down", "select next VM"),
    ("k / Up", "select previous VM"),
    ("g / G", "jump to first / last VM"),
    ("PgUp / PgDn", "page through the VM list"),
    ("Home / End", "jump to first / last VM"),
    ("Tab / Shift+Tab", "switch pane or tab"),
    (
        "1..6",
        "jump to tab: VMs, Monitor, Events, Logs, Share, Help",
    ),
    ("Enter", "start selected VM (or confirm in dialogs)"),
    ("s", "start selected VM"),
    ("x", "stop selected VM (SIGTERM)"),
    ("K", "force stop selected VM (SIGKILL)"),
    ("c", "clone selected VM"),
    ("d", "delete selected VM (asks for confirmation)"),
    ("r", "refresh now"),
    ("Space", "pause / resume automatic refresh"),
    ("/", "search VMs and events"),
    ("f", "cycle status filter"),
    ("o", "sort order: name / status / memory"),
    ("v", "open selected VM display (VNC)"),
    ("p", "open SSH session to selected VM"),
    ("l", "open serial log for selected VM"),
    ("e", "jump to events tab"),
    ("m", "jump to monitor tab"),
    ("?", "toggle this help"),
    ("q / Ctrl+C", "quit"),
];

/// Find a macOS shortcut by id.
pub fn find(id: &str) -> Option<&'static Shortcut> {
    MACOS_SHORTCUTS.iter().find(|s| s.id == id)
}

/// Search shortcuts by id, title, category, note or key text.
pub fn search(query: &str) -> Vec<&'static Shortcut> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return MACOS_SHORTCUTS.iter().collect();
    }
    MACOS_SHORTCUTS
        .iter()
        .filter(|s| {
            s.id.contains(&q)
                || s.title.to_ascii_lowercase().contains(&q)
                || s.category.to_ascii_lowercase().contains(&q)
                || s.note.to_ascii_lowercase().contains(&q)
                || s.keys.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

/// Parse the chord of a catalogue entry.
pub fn chord_for(id: &str) -> Result<KeyChord, KeyError> {
    let s = find(id).ok_or_else(|| KeyError(format!("unknown shortcut '{id}'")))?;
    KeyChord::parse(s.keys)
}

/// Categories in declaration order.
pub fn categories() -> Vec<&'static str> {
    let mut out = Vec::new();
    for s in MACOS_SHORTCUTS {
        if !out.contains(&s.category) {
            out.push(s.category);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chord::KeyChord;

    #[test]
    fn every_shortcut_chord_parses() {
        for s in MACOS_SHORTCUTS {
            KeyChord::parse(s.keys).unwrap_or_else(|e| panic!("{}: {e}", s.id));
            assert!(!s.title.is_empty());
        }
    }

    #[test]
    fn ids_are_unique() {
        let mut ids: Vec<&str> = MACOS_SHORTCUTS.iter().map(|s| s.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), MACOS_SHORTCUTS.len());
        assert!(MACOS_SHORTCUTS.len() >= 40);
    }

    #[test]
    fn search_and_lookup() {
        assert_eq!(find("spotlight").unwrap().keys, "cmd+spc");
        assert!(search("screenshot").len() >= 3);
        assert!(search("").len() == MACOS_SHORTCUTS.len());
        assert_eq!(chord_for("copy").unwrap().canonical(), "meta+c");
        assert!(chord_for("nope").is_err());
    }
}
