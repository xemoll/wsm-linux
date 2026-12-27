//! Keyboard modifier bit set used by chords, keymaps and QMP payloads.

use std::fmt;

/// A set of keyboard modifiers. `SHIFT` and `ALTGR` also drive keymap level
/// selection; `CTRL`, `ALT` and `META` are chord-only modifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub struct Modifiers(pub u8);

impl Modifiers {
    pub const NONE: Modifiers = Modifiers(0);
    pub const SHIFT: Modifiers = Modifiers(1 << 0);
    pub const CTRL: Modifiers = Modifiers(1 << 1);
    pub const ALT: Modifiers = Modifiers(1 << 2);
    pub const META: Modifiers = Modifiers(1 << 3);
    pub const ALTGR: Modifiers = Modifiers(1 << 4);

    /// Number of set bits — used to prefer the simplest keymap entry.
    pub fn len(self) -> u32 {
        self.0.count_ones()
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn contains(self, other: Modifiers) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn insert(&mut self, other: Modifiers) {
        self.0 |= other.0;
    }

    pub fn remove(&mut self, other: Modifiers) {
        self.0 &= !other.0;
    }

    pub fn union(self, other: Modifiers) -> Modifiers {
        Modifiers(self.0 | other.0)
    }

    pub fn intersect(self, other: Modifiers) -> Modifiers {
        Modifiers(self.0 & other.0)
    }

    /// Parse a modifier word as accepted in chord syntax and TUI shortcuts.
    pub fn parse_word(word: &str) -> Option<Modifiers> {
        let w = word.trim().to_ascii_lowercase().replace(['-', ' '], "_");
        let m = match w.as_str() {
            "shift" | "shft" | "lshift" | "shift_l" => Modifiers::SHIFT,
            "shift_r" | "rshift" => Modifiers::SHIFT,
            "ctrl" | "control" | "ctl" | "lctrl" | "control_l" => Modifiers::CTRL,
            "ctrl_r" | "rctrl" | "control_r" => Modifiers::CTRL,
            "alt" | "opt" | "option" | "lalt" | "alt_l" => Modifiers::ALT,
            "alt_r" | "ralt" | "altgr" | "alt_gr" | "option_r" => Modifiers::ALTGR,
            "meta" | "super" | "win" | "windows" | "cmd" | "command" | "logo" => Modifiers::META,
            "meta_r" | "rmeta" | "super_r" | "cmd_r" => Modifiers::META,
            _ => return None,
        };
        Some(m)
    }

    /// Canonical modifier words in press order. `ALTGR` is emitted after `ALT`
    /// because it maps to the right Alt key.
    pub fn words(self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.contains(Modifiers::CTRL) {
            out.push("ctrl");
        }
        if self.contains(Modifiers::ALT) {
            out.push("alt");
        }
        if self.contains(Modifiers::SHIFT) {
            out.push("shift");
        }
        if self.contains(Modifiers::META) {
            out.push("meta");
        }
        if self.contains(Modifiers::ALTGR) {
            out.push("altgr");
        }
        out
    }

    /// QKeyCode names pressed for this modifier set (in deterministic order).
    pub fn qcodes(self) -> Vec<&'static str> {
        let mut out = Vec::new();
        if self.contains(Modifiers::CTRL) {
            out.push("ctrl");
        }
        if self.contains(Modifiers::ALT) {
            out.push("alt");
        }
        if self.contains(Modifiers::SHIFT) {
            out.push("shift");
        }
        if self.contains(Modifiers::META) {
            out.push("meta_l");
        }
        if self.contains(Modifiers::ALTGR) {
            out.push("alt_r");
        }
        out
    }

    /// Modifier keysyms understood by VNC clients.
    pub fn keysyms(self) -> Vec<u32> {
        let mut out = Vec::new();
        if self.contains(Modifiers::SHIFT) {
            out.push(0xffe1); // Shift_L
        }
        if self.contains(Modifiers::CTRL) {
            out.push(0xffe3); // Control_L
        }
        if self.contains(Modifiers::ALT) {
            out.push(0xffe9); // Alt_L
        }
        if self.contains(Modifiers::META) {
            out.push(0xffeb); // Super_L
        }
        if self.contains(Modifiers::ALTGR) {
            out.push(0xffea); // Alt_R
        }
        out
    }
}

impl std::ops::BitOr for Modifiers {
    type Output = Modifiers;
    fn bitor(self, rhs: Modifiers) -> Modifiers {
        self.union(rhs)
    }
}

impl std::ops::BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, rhs: Modifiers) {
        self.insert(rhs);
    }
}

impl fmt::Display for Modifiers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.words().join("+"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_render() {
        assert_eq!(Modifiers::parse_word("Ctrl"), Some(Modifiers::CTRL));
        assert_eq!(Modifiers::parse_word("command"), Some(Modifiers::META));
        assert_eq!(Modifiers::parse_word("altgr"), Some(Modifiers::ALTGR));
        assert_eq!(Modifiers::parse_word("nope"), None);
        let m = Modifiers::CTRL | Modifiers::SHIFT;
        assert_eq!(m.to_string(), "ctrl+shift");
        assert_eq!(m.qcodes(), vec!["ctrl", "shift"]);
        assert_eq!(m.len(), 2);
        assert!(m.contains(Modifiers::SHIFT));
        assert!(!m.contains(Modifiers::ALT));
    }
}
