//! X11 keysym names, values and char conversions.
//!
//! Data comes from X11 `keysymdef.h` (see `scripts/gen-keyboard-data.py`).
//! Special "Unicode keysyms" (`0x01000000 | codepoint`) are handled
//! dynamically, which is how QEMU keymaps represent non-Latin characters.

pub use crate::keysym_consts::*;

use std::collections::HashMap;
use std::sync::OnceLock;

// Keysym data lives in the generated `keysym_table` module.

pub const XK_BACKSPACE: u32 = 0xff08;
pub const XK_TAB: u32 = 0xff09;
pub const XK_LINEFEED: u32 = 0xff0a;
pub const XK_CLEAR: u32 = 0xff0b;
pub const XK_RETURN: u32 = 0xff0d;
pub const XK_PAUSE: u32 = 0xff13;
pub const XK_SCROLL_LOCK: u32 = 0xff14;
pub const XK_SYS_REQ: u32 = 0xff15;
pub const XK_ESCAPE: u32 = 0xff1b;
pub const XK_DELETE: u32 = 0xffff;
pub const XK_HOME: u32 = 0xff50;
pub const XK_LEFT: u32 = 0xff51;
pub const XK_UP: u32 = 0xff52;
pub const XK_RIGHT: u32 = 0xff53;
pub const XK_DOWN: u32 = 0xff54;
pub const XK_PRIOR: u32 = 0xff55;
pub const XK_NEXT: u32 = 0xff56;
pub const XK_END: u32 = 0xff57;
pub const XK_BEGIN: u32 = 0xff58;
pub const XK_SELECT: u32 = 0xff60;
pub const XK_PRINT: u32 = 0xff61;
pub const XK_EXECUTE: u32 = 0xff62;
pub const XK_INSERT: u32 = 0xff63;
pub const XK_UNDO: u32 = 0xff65;
pub const XK_REDO: u32 = 0xff66;
pub const XK_MENU: u32 = 0xff67;
pub const XK_FIND: u32 = 0xff68;
pub const XK_CANCEL: u32 = 0xff69;
pub const XK_HELP: u32 = 0xff6a;
pub const XK_BREAK: u32 = 0xff6b;
pub const XK_MODE_SWITCH: u32 = 0xff7e;
pub const XK_NUM_LOCK: u32 = 0xff7f;
pub const XK_KP_ENTER: u32 = 0xff8d;
pub const XK_KP_HOME: u32 = 0xff95;
pub const XK_KP_LEFT: u32 = 0xff96;
pub const XK_KP_UP: u32 = 0xff97;
pub const XK_KP_RIGHT: u32 = 0xff98;
pub const XK_KP_DOWN: u32 = 0xff99;
pub const XK_KP_PRIOR: u32 = 0xff9a;
pub const XK_KP_NEXT: u32 = 0xff9b;
pub const XK_KP_END: u32 = 0xff9c;
pub const XK_KP_BEGIN: u32 = 0xff9d;
pub const XK_KP_INSERT: u32 = 0xff9e;
pub const XK_KP_DELETE: u32 = 0xff9f;
pub const XK_KP_MULTIPLY: u32 = 0xffaa;
pub const XK_KP_ADD: u32 = 0xffab;
pub const XK_KP_SUBTRACT: u32 = 0xffad;
pub const XK_KP_DECIMAL: u32 = 0xffae;
pub const XK_KP_DIVIDE: u32 = 0xffaf;
pub const XK_F1: u32 = 0xffbe;
pub const XK_SHIFT_L: u32 = 0xffe1;
pub const XK_SHIFT_R: u32 = 0xffe2;
pub const XK_CONTROL_L: u32 = 0xffe3;
pub const XK_CONTROL_R: u32 = 0xffe4;
pub const XK_CAPS_LOCK: u32 = 0xffe5;
pub const XK_META_L: u32 = 0xffe7;
pub const XK_META_R: u32 = 0xffe8;
pub const XK_ALT_L: u32 = 0xffe9;
pub const XK_ALT_R: u32 = 0xffea;
pub const XK_SUPER_L: u32 = 0xffeb;
pub const XK_SUPER_R: u32 = 0xffec;
pub const XK_ISO_LEVEL3_SHIFT: u32 = 0xfe03;

struct Tables {
    by_name: HashMap<&'static str, u32>,
    by_lower: HashMap<String, u32>,
    by_value: HashMap<u32, &'static str>,
    by_unicode: HashMap<u32, u32>,
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let mut by_name = HashMap::new();
        let mut unicode_map: HashMap<u32, u32> = HashMap::new();
        for &(name, value, unicode) in crate::keysym_table::KEYSYM_TABLE {
            if !name.is_empty() {
                by_name.insert(name, value);
            }
            if value != 0 && unicode != 0 {
                unicode_map.entry(value).or_insert(unicode);
            }
        }
        let mut by_lower = HashMap::with_capacity(by_name.len());
        for (name, value) in &by_name {
            by_lower.entry(name.to_ascii_lowercase()).or_insert(*value);
        }
        let mut by_value = HashMap::with_capacity(by_name.len());
        for (name, value) in &by_name {
            by_value.entry(*value).or_insert(*name);
        }
        Tables {
            by_name,
            by_lower,
            by_value,
            by_unicode: unicode_map,
        }
    })
}

/// Parse a keysym token as found in QEMU keymap files: an X11 name, a single
/// ASCII character, `UXXXX`/`UXXXXXXXX` (Unicode keysym), or `0x...`.
pub fn parse_token(token: &str) -> Option<u32> {
    let t = token.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        return u32::from_str_radix(hex, 16).ok();
    }
    if let Some(rest) = t.strip_prefix('U') {
        if (4..=8).contains(&rest.len()) && rest.chars().all(|c| c.is_ascii_hexdigit()) {
            if let Ok(cp) = u32::from_str_radix(rest, 16) {
                if cp != 0 && char::from_u32(cp).is_some() {
                    return Some(0x0100_0000 | cp);
                }
            }
        }
    }
    if t.chars().count() == 1 {
        let ch = t.chars().next().unwrap();
        if (ch as u32) <= 0xff {
            return Some(ch as u32);
        }
    }
    // Accept the C spelling used in keysymdef.h (`XK_BackSpace`) alongside
    // the plain symbolic name (`BackSpace`).
    let t = t.strip_prefix("XK_").unwrap_or(t);
    let tables = tables();
    if let Some(v) = tables.by_name.get(t) {
        return Some(*v);
    }
    tables.by_lower.get(&t.to_ascii_lowercase()).copied()
}

/// Canonical keysym for a Unicode scalar. Latin-1 maps directly; everything
/// else uses the X11 Unicode keysym range.
pub fn from_char(ch: char) -> u32 {
    let cp = ch as u32;
    if (0x20..=0x7e).contains(&cp) || (0xa0..=0xff).contains(&cp) {
        cp
    } else {
        0x0100_0000 | cp
    }
}

/// Reverse of [`from_char`] for keysyms that denote printable characters.
pub fn to_char(keysym: u32) -> Option<char> {
    let cp = if keysym & 0xff00_0000 == 0x0100_0000 {
        keysym & 0x00ff_ffff
    } else if (0x20..=0x7e).contains(&keysym) || (0xa0..=0xff).contains(&keysym) {
        keysym
    } else {
        *tables().by_unicode.get(&keysym)?
    };
    if cp < 0x20 || cp == 0x7f {
        return None;
    }
    char::from_u32(cp)
}

/// Human-readable name of a keysym value (`Return`, `U20BD`, or `0x...`).
pub fn name_of(value: u32) -> String {
    if value & 0xff00_0000 == 0x0100_0000 {
        return format!("U{:04X}", value & 0x00ff_ffff);
    }
    if let Some(name) = tables().by_value.get(&value) {
        return (*name).to_string();
    }
    if (0x20..=0x7e).contains(&value) {
        return char::from_u32(value).unwrap().to_string();
    }
    format!("0x{value:x}")
}

pub fn list() -> Vec<(&'static str, u32)> {
    let mut out: Vec<(&'static str, u32)> =
        tables().by_name.iter().map(|(k, v)| (*k, *v)).collect();
    out.sort_by_key(|(name, _)| *name);
    out
}

pub fn count() -> usize {
    tables().by_name.len()
}

/// Map VNC/keysym values of non-character keys (navigation, modifiers, F-keys)
/// to their names for reporting and fallback translation.
pub fn special_name(keysym: u32) -> Option<&'static str> {
    let name = match keysym {
        XK_BACKSPACE => "BackSpace",
        XK_TAB => "Tab",
        XK_LINEFEED => "Linefeed",
        XK_RETURN => "Return",
        XK_ESCAPE => "Escape",
        XK_DELETE => "Delete",
        XK_HOME => "Home",
        XK_LEFT => "Left",
        XK_UP => "Up",
        XK_RIGHT => "Right",
        XK_DOWN => "Down",
        XK_PRIOR => "Prior",
        XK_NEXT => "Next",
        XK_END => "End",
        XK_INSERT => "Insert",
        XK_UNDO => "Undo",
        XK_MENU => "Menu",
        XK_FIND => "Find",
        XK_HELP => "Help",
        XK_PAUSE => "Pause",
        XK_SCROLL_LOCK => "Scroll_Lock",
        XK_SYS_REQ => "Sys_Req",
        XK_PRINT => "Print",
        XK_NUM_LOCK => "Num_Lock",
        XK_CAPS_LOCK => "Caps_Lock",
        XK_KP_ENTER => "KP_Enter",
        XK_KP_MULTIPLY => "KP_Multiply",
        XK_KP_ADD => "KP_Add",
        XK_KP_SUBTRACT => "KP_Subtract",
        XK_KP_DECIMAL => "KP_Decimal",
        XK_KP_DIVIDE => "KP_Divide",
        XK_SHIFT_L => "Shift_L",
        XK_SHIFT_R => "Shift_R",
        XK_CONTROL_L => "Control_L",
        XK_CONTROL_R => "Control_R",
        XK_META_L => "Meta_L",
        XK_META_R => "Meta_R",
        XK_ALT_L => "Alt_L",
        XK_ALT_R => "Alt_R",
        XK_SUPER_L => "Super_L",
        XK_SUPER_R => "Super_R",
        XK_MODE_SWITCH => "Mode_switch",
        XK_ISO_LEVEL3_SHIFT => "ISO_Level3_Shift",
        _ => return None,
    };
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_and_chars() {
        assert_eq!(parse_token("Return"), Some(0xff0d));
        assert_eq!(parse_token("exclam"), Some(0x21));
        assert_eq!(parse_token("a"), Some(0x61));
        assert_eq!(parse_token("U20BD"), Some(0x0100_20bd));
        assert_eq!(parse_token("0x41"), Some(0x41));
        assert_eq!(parse_token("not_a_keysym_zz"), None);
        assert_eq!(to_char(from_char('Я')), Some('Я'));
        assert_eq!(to_char(from_char('!')), Some('!'));
        assert_eq!(to_char(0xff0d), None);
        assert_eq!(to_char(0x06c1), Some('а'));
        assert_eq!(to_char(0x06d0), Some('п'));
        assert_eq!(to_char(0x20ac), Some('€'));
        assert_eq!(name_of(0xff0d), "Return");
        assert_eq!(name_of(0x0100_20bd), "U20BD");
        assert!(count() > 2000);
        assert_eq!(special_name(XK_RETURN), Some("Return"));
    }

    #[test]
    fn list_is_sorted() {
        let l = list();
        assert!(l.windows(2).all(|w| w[0].0 <= w[1].0));
    }
}
