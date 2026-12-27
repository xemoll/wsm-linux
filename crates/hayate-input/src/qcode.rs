//! QEMU `QKeyCode` values, aliases and evdev numbers.
//!
//! The table is generated from QEMU's QAPI `QKeyCode` enum and the evdev
//! annotations in QEMU's own keymap files (see `scripts/gen-keyboard-data.py`).

use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

const QCODES_TSV: &str = include_str!("../data/qcodes.tsv");

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QCodeInfo {
    pub name: &'static str,
    pub evdev: i32,
    pub is_modifier: bool,
    pub modifier: Option<&'static str>,
}

fn table() -> &'static Vec<QCodeInfo> {
    static TABLE: OnceLock<Vec<QCodeInfo>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut out = Vec::with_capacity(180);
        for line in QCODES_TSV.lines() {
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            let mut cols = line.split('\t');
            let name = cols.next().unwrap_or("");
            let evdev = cols
                .next()
                .and_then(|v| v.parse::<i32>().ok())
                .unwrap_or(-1);
            let flags = cols.next().unwrap_or("");
            let is_modifier = flags.split(',').any(|f| f == "modifier");
            let modifier = flags
                .split(',')
                .find(|f| matches!(*f, "shift" | "alt" | "ctrl" | "meta"))
                .map(|f| match f {
                    "shift" => "shift",
                    "alt" => "alt",
                    "ctrl" => "ctrl",
                    "meta" => "meta",
                    _ => unreachable!(),
                });
            out.push(QCodeInfo {
                name,
                evdev,
                is_modifier,
                modifier,
            });
        }
        out
    })
}

/// A validated QEMU QKeyCode name such as `ret`, `esc` or `meta_l`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct QKeyCode(String);

/// Common spelling variants accepted on the command line and in configs.
const ALIASES: &[(&str, &str)] = &[
    ("return", "ret"),
    ("enter", "ret"),
    ("escape", "esc"),
    ("space", "spc"),
    ("spacebar", "spc"),
    ("del", "delete"),
    ("ins", "insert"),
    ("pageup", "pgup"),
    ("page_up", "pgup"),
    ("pagedown", "pgdn"),
    ("page_down", "pgdn"),
    ("capslock", "caps_lock"),
    ("caps", "caps_lock"),
    ("numlock", "num_lock"),
    ("scrolllock", "scroll_lock"),
    ("printscreen", "print"),
    ("prtsc", "print"),
    ("control", "ctrl"),
    ("lctrl", "ctrl"),
    ("control_l", "ctrl"),
    ("rctrl", "ctrl_r"),
    ("control_r", "ctrl_r"),
    ("lshift", "shift"),
    ("shift_l", "shift"),
    ("rshift", "shift_r"),
    ("shift_r", "shift_r"),
    ("option", "alt"),
    ("opt", "alt"),
    ("lalt", "alt"),
    ("alt_l", "alt"),
    ("option_r", "alt_r"),
    ("ralt", "alt_r"),
    ("altgr", "alt_r"),
    ("alt_gr", "alt_r"),
    ("meta", "meta_l"),
    ("super", "meta_l"),
    ("win", "meta_l"),
    ("windows", "meta_l"),
    ("cmd", "meta_l"),
    ("command", "meta_l"),
    ("logo", "meta_l"),
    ("super_l", "meta_l"),
    ("meta_r", "meta_r"),
    ("super_r", "meta_r"),
    ("cmd_r", "meta_r"),
    ("menu", "menu"),
    ("apps", "menu"),
    ("contextmenu", "menu"),
    ("minus", "minus"),
    ("equals", "equal"),
    ("leftbracket", "bracket_left"),
    ("rightbracket", "bracket_right"),
    ("grave", "grave_accent"),
    ("backtick", "grave_accent"),
    ("backslash", "backslash"),
    ("quote", "apostrophe"),
    ("apostrophe", "apostrophe"),
    ("semicolon", "semicolon"),
    ("comma", "comma"),
    ("period", "dot"),
    ("dot", "dot"),
    ("slash", "slash"),
    ("asterisk", "asterisk"),
    ("star", "asterisk"),
    ("minus", "minus"),
    ("kp_enter", "kp_enter"),
    ("kp_plus", "kp_add"),
    ("kp_minus", "kp_subtract"),
    ("kp_asterisk", "kp_multiply"),
    ("kp_slash", "kp_divide"),
    ("kp_period", "kp_decimal"),
    ("up", "up"),
    ("down", "down"),
    ("left", "left"),
    ("right", "right"),
    ("pgup", "pgup"),
    ("pgdn", "pgdn"),
    ("home", "home"),
    ("end", "end"),
    ("pause", "pause"),
    ("sysrq", "sysrq"),
    ("lang1", "lang1"),
    ("lang2", "lang2"),
    ("ac_home", "ac_home"),
    ("ac_back", "ac_back"),
];

impl QKeyCode {
    /// Parse a QEMU key name. Case-insensitive; accepts common aliases and
    /// single ASCII characters for the letter/digit keys.
    pub fn parse(raw: &str) -> Option<QKeyCode> {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return None;
        }
        let canonical = Self::canonical_name(&lower)?;
        Some(QKeyCode(canonical.to_string()))
    }

    fn canonical_name(lower: &str) -> Option<&'static str> {
        if let Some(info) = table().iter().find(|i| i.name == lower) {
            // `unmapped` is a valid QKeyCode but never useful as a key press.
            return Some(info.name);
        }
        if let Some((_, to)) = ALIASES.iter().find(|(from, _)| *from == lower) {
            // Aliases resolve to entries in the table.
            return table().iter().find(|i| i.name == *to).map(|i| i.name);
        }
        if lower.len() == 1 {
            let ch = lower.chars().next().unwrap();
            if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
                return table().iter().find(|i| i.name == lower).map(|i| i.name);
            }
        }
        None
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn info(&self) -> Option<&'static QCodeInfo> {
        table().iter().find(|i| i.name == self.0)
    }

    pub fn evdev(&self) -> Option<i32> {
        self.info().and_then(|i| (i.evdev >= 0).then_some(i.evdev))
    }

    pub fn is_modifier(&self) -> bool {
        self.info().map(|i| i.is_modifier).unwrap_or(false)
    }

    pub fn modifier_kind(&self) -> Option<&'static str> {
        self.info().and_then(|i| i.modifier)
    }

    pub fn modifier(&self) -> Option<crate::modifiers::Modifiers> {
        use crate::modifiers::Modifiers;
        match self.modifier_kind()? {
            "shift" => Some(Modifiers::SHIFT),
            "ctrl" => Some(Modifiers::CTRL),
            "alt" if self.0 == "alt_r" => Some(Modifiers::ALTGR),
            "alt" => Some(Modifiers::ALT),
            "meta" => Some(Modifiers::META),
            _ => None,
        }
    }

    /// Reverse evdev lookup, excluding modifiers.
    pub fn from_evdev(evdev: i32) -> Option<QKeyCode> {
        table()
            .iter()
            .find(|i| i.evdev == evdev)
            .map(|i| QKeyCode(i.name.to_string()))
    }

    pub fn all() -> Vec<QKeyCode> {
        table()
            .iter()
            .filter(|i| i.name != "unmapped")
            .map(|i| QKeyCode(i.name.to_string()))
            .collect()
    }

    pub fn modifier_codes() -> Vec<QKeyCode> {
        table()
            .iter()
            .filter(|i| i.is_modifier)
            .map(|i| QKeyCode(i.name.to_string()))
            .collect()
    }
}

impl std::fmt::Display for QKeyCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::str::FromStr for QKeyCode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        QKeyCode::parse(s).ok_or_else(|| format!("unknown QEMU key '{s}'"))
    }
}

impl TryFrom<String> for QKeyCode {
    type Error = String;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        QKeyCode::parse(&value).ok_or_else(|| format!("unknown QEMU key '{value}'"))
    }
}

impl From<QKeyCode> for String {
    fn from(value: QKeyCode) -> Self {
        value.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_valid() {
        let all = QKeyCode::all();
        assert!(all.len() > 150);
        assert!(QKeyCode::parse("ret").is_some());
        assert!(QKeyCode::parse("ctrl_r").is_some());
        assert!(QKeyCode::parse("definitely_not_a_key").is_none());
    }

    #[test]
    fn aliases_and_evdev() {
        assert_eq!(QKeyCode::parse("Enter").unwrap().as_str(), "ret");
        assert_eq!(QKeyCode::parse("ESC").unwrap().as_str(), "esc");
        assert_eq!(QKeyCode::parse("cmd").unwrap().as_str(), "meta_l");
        assert_eq!(QKeyCode::parse("space").unwrap().as_str(), "spc");
        assert_eq!(QKeyCode::parse("a").unwrap().evdev(), Some(30));
        assert_eq!(QKeyCode::from_evdev(1).unwrap().as_str(), "esc");
        assert!(QKeyCode::parse("ctrl").unwrap().is_modifier());
        assert_eq!(QKeyCode::parse("a").unwrap().modifier(), None);
        assert_eq!(
            QKeyCode::parse("shift_r").unwrap().modifier(),
            Some(crate::modifiers::Modifiers::SHIFT)
        );
    }

    #[test]
    fn serde_roundtrip() {
        let k = QKeyCode::parse("delete").unwrap();
        let s = serde_json::to_string(&k).unwrap();
        assert_eq!(s, "\"delete\"");
        let back: QKeyCode = serde_json::from_str(&s).unwrap();
        assert_eq!(back, k);
        assert!(serde_json::from_str::<QKeyCode>("\"nope\"").is_err());
    }
}
