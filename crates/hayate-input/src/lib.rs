//! `hayate-input` — complete keyboard layer for Hayate.
//!
//! * 34 embedded keyboard layouts parsed from QEMU keymap tables
//! * QKeyCode validation/aliases and evdev conversion
//! * Key chord and sequence parsing (`ctrl+alt+del`, `cmd+space`, `?`)
//! * Layout-aware text translation (Unicode characters -> physical keys)
//! * VNC keysym translation in both directions
//! * QMP/QMP-HMP payload builders for `send-key` and `input-send-event`
//! * macOS and TUI shortcut catalogues
//!
//! The crate has no I/O side effects: it only reads embedded data and, for
//! [`keymap::detect_layout`], a couple of system config files.

pub mod chord;
pub mod keymap;
pub mod keymap_data;
pub mod keysym;
pub mod keysym_consts;
pub(crate) mod keysym_table;
pub mod layouts;
pub mod modifiers;
pub mod qcode;
pub mod qmp;
pub mod shortcuts;
pub mod type_text;
pub mod vnc;

pub use chord::{KeyChord, KeyError, KeySequence};
pub use keymap::{detect_layout, KeyStroke, Keymap, LayoutDb};
pub use modifiers::Modifiers;
pub use qcode::QKeyCode;
pub use type_text::{plan_text, TypePlan, Untypable};

/// Canonical layout id for user input, or an error naming the available layouts.
pub fn validate_layout(name: &str) -> Result<&'static str, String> {
    keymap::resolve_layout_id(name).ok_or_else(|| {
        format!(
            "unknown keyboard layout '{name}' (available: {})",
            LayoutDb::global().ids().join(", ")
        )
    })
}

/// Resolve a layout or return the locale-detected one, finally `"en-us"`.
pub fn resolve_default_layout(explicit: Option<&str>) -> &'static str {
    if let Some(name) = explicit {
        if let Some(id) = keymap::resolve_layout_id(name) {
            return id;
        }
    }
    detect_layout().unwrap_or("en-us")
}

/// All embedded layouts as `(id, title)`.
pub fn catalog() -> Vec<(&'static str, &'static str)> {
    LayoutDb::global().catalog()
}

/// Summary of a layout without allocating a full keymap copy.
#[derive(Debug, Clone, serde::Serialize)]
pub struct LayoutSummary {
    pub id: String,
    pub title: String,
    pub rows: usize,
    pub characters: usize,
    pub non_ascii: bool,
}

pub fn layout_summary(name: &str) -> Result<LayoutSummary, String> {
    let km = LayoutDb::global().require(name)?;
    Ok(LayoutSummary {
        id: km.id().to_string(),
        title: km.title().to_string(),
        rows: km.row_count(),
        characters: km.characters().len(),
        non_ascii: km.has_non_ascii(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_helpers_work() {
        assert_eq!(validate_layout("ru_RU.UTF-8").unwrap(), "ru");
        assert!(validate_layout("xx").is_err());
        assert_eq!(resolve_default_layout(Some("de")), "de");
        let cat = catalog();
        assert!(cat.len() >= 34);
        let s = layout_summary("en-us").unwrap();
        assert!(s.rows > 90);
        assert!(s.characters > 60);
        assert!(layout_summary("ru").unwrap().non_ascii);
    }

    #[test]
    fn end_to_end_plan_and_qmp() {
        let plan = plan_text("Привет!", "ru").unwrap();
        assert!(plan.is_complete());
        let cmds = qmp::type_plan_commands(&plan, Some(qmp::TYPING_HOLD_MS));
        assert_eq!(cmds.len(), 7);
        assert_eq!(cmds[0]["execute"], "send-key");
    }
}
