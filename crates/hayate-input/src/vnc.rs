//! VNC keysym translation.
//!
//! VNC clients send X11 keysyms rather than physical key codes. `hayate keys
//! send-keysym` and the TUI use these helpers to translate an incoming keysym
//! to the physical QEMU key chord the guest layout expects, and (in reverse)
//! to express a chord as keysyms for clipboard/automation tooling.

use crate::chord::KeyChord;
use crate::keymap::Keymap;
use crate::keysym;
use crate::modifiers::Modifiers;
use crate::qcode::QKeyCode;

/// Map keysyms that represent non-printable keys or modifiers directly.
pub fn keysym_direct(ks: u32) -> Option<QKeyCode> {
    use keysym::*;
    let name = match ks {
        XK_BACKSPACE => "backspace",
        XK_TAB => "tab",
        XK_LINEFEED => "lf",
        XK_CLEAR => "esc",
        XK_RETURN | XK_KP_ENTER => "ret",
        XK_PAUSE => "pause",
        XK_SCROLL_LOCK => "scroll_lock",
        XK_SYS_REQ => "sysrq",
        XK_ESCAPE => "esc",
        XK_DELETE => "delete",
        XK_HOME => "home",
        XK_LEFT => "left",
        XK_UP => "up",
        XK_RIGHT => "right",
        XK_DOWN => "down",
        XK_PRIOR => "pgup",
        XK_NEXT => "pgdn",
        XK_END => "end",
        XK_BEGIN => "home",
        XK_SELECT => "menu",
        XK_PRINT => "print",
        XK_EXECUTE => "open",
        XK_INSERT => "insert",
        XK_UNDO => "undo",
        XK_REDO => "again",
        XK_MENU => "menu",
        XK_FIND => "find",
        XK_CANCEL => "esc",
        XK_HELP => "help",
        XK_BREAK => "pause",
        XK_MODE_SWITCH => "alt_r",
        XK_ISO_LEVEL3_SHIFT => "alt_r",
        XK_NUM_LOCK => "num_lock",
        XK_CAPS_LOCK => "caps_lock",
        XK_KP_HOME => "kp_7",
        XK_KP_LEFT => "kp_4",
        XK_KP_UP => "kp_8",
        XK_KP_RIGHT => "kp_6",
        XK_KP_DOWN => "kp_2",
        XK_KP_PRIOR => "kp_9",
        XK_KP_NEXT => "kp_3",
        XK_KP_END => "kp_1",
        XK_KP_BEGIN => "kp_5",
        XK_KP_INSERT => "kp_0",
        XK_KP_DELETE => "kp_decimal",
        XK_KP_MULTIPLY => "kp_multiply",
        XK_KP_ADD => "kp_add",
        XK_KP_SUBTRACT => "kp_subtract",
        XK_KP_DECIMAL => "kp_decimal",
        XK_KP_DIVIDE => "kp_divide",
        XK_SHIFT_L | XK_SHIFT_R => "shift",
        XK_CONTROL_L | XK_CONTROL_R => "ctrl",
        XK_META_L | XK_META_R => "meta_l",
        XK_ALT_L => "alt",
        XK_ALT_R => "alt_r",
        XK_SUPER_L | XK_SUPER_R => "meta_l",
        0xffbe..=0xffd5 => {
            // F1..F24 are contiguous keysyms and QKeyCodes.
            let idx = ks - 0xffbe + 1;
            return QKeyCode::parse(&format!("f{idx}"));
        }
        _ => return None,
    };
    QKeyCode::parse(name)
}

fn is_modifier_keysym(ks: u32) -> bool {
    matches!(
        ks,
        keysym::XK_SHIFT_L
            | keysym::XK_SHIFT_R
            | keysym::XK_CONTROL_L
            | keysym::XK_CONTROL_R
            | keysym::XK_META_L
            | keysym::XK_META_R
            | keysym::XK_ALT_L
            | keysym::XK_ALT_R
            | keysym::XK_SUPER_L
            | keysym::XK_SUPER_R
            | keysym::XK_CAPS_LOCK
            | keysym::XK_NUM_LOCK
    )
}

/// Translate a VNC keysym into the physical chord on `layout`.
///
/// Modifier and non-printable keysyms map directly to a single QKeyCode.
/// Printable keysyms are looked up in the layout's keysym table first and
/// then by Unicode character, so both X11 names (`exclam`) and Unicode
/// keysyms (`U20BD`) resolve correctly. Returns `None` when the guest layout
/// cannot produce that keysym.
pub fn keysym_to_chord(ks: u32, layout: &Keymap) -> Option<KeyChord> {
    if let Some(q) = keysym_direct(ks) {
        if is_modifier_keysym(ks) || !q.is_modifier() {
            return Some(KeyChord::plain(q));
        }
    }
    if let Some(stroke) = layout.stroke_for_keysym(ks) {
        return Some(KeyChord {
            mods: stroke.mods,
            key: stroke.qcode,
        });
    }
    if let Some(ch) = keysym::to_char(ks) {
        if let Some(stroke) = layout.stroke_for_char(ch) {
            return Some(KeyChord {
                mods: stroke.mods,
                key: stroke.qcode,
            });
        }
    }
    None
}

/// Keysym for a QKeyCode when it has a well-known X11 keysym (function keys,
/// navigation keys, keypad and modifiers). Printable keys need the layout and
/// are handled by [`chord_to_keysyms`].
pub fn qcode_to_keysym(q: &QKeyCode) -> Option<u32> {
    let ks = match q.as_str() {
        "backspace" => keysym::XK_BACKSPACE,
        "tab" => keysym::XK_TAB,
        "ret" => keysym::XK_RETURN,
        "esc" => keysym::XK_ESCAPE,
        "delete" => keysym::XK_DELETE,
        "home" => keysym::XK_HOME,
        "left" => keysym::XK_LEFT,
        "up" => keysym::XK_UP,
        "right" => keysym::XK_RIGHT,
        "down" => keysym::XK_DOWN,
        "pgup" => keysym::XK_PRIOR,
        "pgdn" => keysym::XK_NEXT,
        "end" => keysym::XK_END,
        "insert" => keysym::XK_INSERT,
        "pause" => keysym::XK_PAUSE,
        "scroll_lock" => keysym::XK_SCROLL_LOCK,
        "sysrq" => keysym::XK_SYS_REQ,
        "print" => keysym::XK_PRINT,
        "menu" => keysym::XK_MENU,
        "find" => keysym::XK_FIND,
        "help" => keysym::XK_HELP,
        "num_lock" => keysym::XK_NUM_LOCK,
        "caps_lock" => keysym::XK_CAPS_LOCK,
        "kp_enter" => keysym::XK_KP_ENTER,
        "kp_multiply" => keysym::XK_KP_MULTIPLY,
        "kp_add" => keysym::XK_KP_ADD,
        "kp_subtract" => keysym::XK_KP_SUBTRACT,
        "kp_decimal" => keysym::XK_KP_DECIMAL,
        "kp_divide" => keysym::XK_KP_DIVIDE,
        "kp_0" => 0xffb0,
        "kp_1" => 0xffb1,
        "kp_2" => 0xffb2,
        "kp_3" => 0xffb3,
        "kp_4" => 0xffb4,
        "kp_5" => 0xffb5,
        "kp_6" => 0xffb6,
        "kp_7" => 0xffb7,
        "kp_8" => 0xffb8,
        "kp_9" => 0xffb9,
        "shift" => keysym::XK_SHIFT_L,
        "shift_r" => keysym::XK_SHIFT_R,
        "ctrl" => keysym::XK_CONTROL_L,
        "ctrl_r" => keysym::XK_CONTROL_R,
        "meta_l" => keysym::XK_META_L,
        "meta_r" => keysym::XK_META_R,
        "alt" => keysym::XK_ALT_L,
        "alt_r" => keysym::XK_ALT_R,
        s if s.starts_with('f') && s.len() <= 3 => {
            let n: u32 = s[1..].parse().ok()?;
            if (1..=24).contains(&n) {
                0xffbe + (n - 1)
            } else {
                return None;
            }
        }
        _ => return None,
    };
    Some(ks)
}

/// Express a physical chord as VNC keysyms for `layout`: modifier keysyms
/// followed by the base key keysym. This is the inverse of
/// [`keysym_to_chord`] for printable keys.
pub fn chord_to_keysyms(chord: &KeyChord, layout: &Keymap) -> Result<Vec<u32>, String> {
    let mut out = chord.mods.keysyms();
    // Find a keymap row with the same physical key and compatible modifiers.
    let want = chord.mods.intersect(Modifiers::SHIFT | Modifiers::ALTGR);
    let evdev = chord
        .key
        .evdev()
        .ok_or_else(|| format!("key '{}' has no evdev code", chord.key))?;
    let mut chosen: Option<u32> = None;
    for entry in layout.entries() {
        if entry.evdev as i32 != evdev {
            continue;
        }
        let row_mods = entry.mods.intersect(Modifiers::SHIFT | Modifiers::ALTGR);
        if row_mods == want {
            chosen = Some(entry.keysym);
            break;
        }
    }
    if chosen.is_none() {
        for entry in layout.entries() {
            if entry.evdev as i32 == evdev && entry.qcode == chord.key {
                chosen = Some(entry.keysym);
                break;
            }
        }
    }
    if let Some(ks) = chosen {
        out.push(ks);
        return Ok(out);
    }
    if let Some(ks) = qcode_to_keysym(&chord.key) {
        out.push(ks);
        return Ok(out);
    }
    Err(format!(
        "key '{}' cannot be expressed as a VNC keysym in layout '{}'",
        chord.key,
        layout.id()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::LayoutDb;

    fn us() -> &'static Keymap {
        LayoutDb::global().require("en-us").unwrap()
    }

    #[test]
    fn direct_special_keys() {
        assert_eq!(keysym_direct(keysym::XK_RETURN).unwrap().as_str(), "ret");
        assert_eq!(keysym_direct(keysym::XK_LEFT).unwrap().as_str(), "left");
        assert_eq!(keysym_direct(0xffbf).unwrap().as_str(), "f2");
        assert!(keysym_direct(keysym::XK_SHIFT_L).is_some());
    }

    #[test]
    fn printable_keysyms_use_layout() {
        let map = us();
        let a = keysym_to_chord('a' as u32, map).unwrap();
        assert_eq!(a.key.as_str(), "a");
        assert!(a.mods.is_empty());
        let bang = keysym_to_chord('!' as u32, map).unwrap();
        assert_eq!(bang.key.as_str(), "1");
        assert!(bang.mods.contains(Modifiers::SHIFT));
    }

    #[test]
    fn ru_layout_maps_cyrillic_keysym() {
        let ru = LayoutDb::global().require("ru").unwrap();
        let ks = keysym::from_char('п');
        let chord = keysym_to_chord(ks, ru).unwrap();
        assert_eq!(chord.key.as_str(), "g");
        assert!(!chord.mods.contains(Modifiers::SHIFT));
    }

    #[test]
    fn roundtrip_chord_keysyms() {
        let map = us();
        let chord = KeyChord::parse("shift+1").unwrap();
        let syms = chord_to_keysyms(&chord, map).unwrap();
        assert!(syms.contains(&('!' as u32)));
        let back = keysym_to_chord(*syms.last().unwrap(), map).unwrap();
        assert_eq!(back.canonical(), "shift+1");
        let cmd = KeyChord::parse("meta+spc").unwrap();
        let syms = chord_to_keysyms(&cmd, map).unwrap();
        assert!(syms.contains(&0xffeb));
    }

    #[test]
    fn unknown_keysym_is_none() {
        assert!(keysym_to_chord(0x01ff_0000, us()).is_none());
    }
}
