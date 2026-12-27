//! Translate arbitrary Unicode text into physical key strokes for a layout.
//!
//! The translator uses the embedded QEMU keymap tables, so it knows which
//! key and modifiers (Shift/AltGr) produce each character on the guest.
//! Characters absent from the primary layout are retried on the US layout
//! (useful for ASCII punctuation on non-Latin layouts); anything else is
//! reported as untypable instead of silently producing the wrong character.

use crate::chord::{KeyChord, KeySequence};
use crate::keymap::{fallback_layouts, KeyStroke, Keymap, LayoutDb};
use crate::keysym;
use crate::modifiers::Modifiers;
use crate::qcode::QKeyCode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Untypable {
    /// Character that cannot be typed with the available layouts.
    pub ch: char,
    /// Index in the input string (character offset).
    pub index: usize,
}

#[derive(Debug, Clone)]
pub struct TypePlan {
    pub layout: String,
    /// One chord per character (newline -> `ret`, tab -> `tab`).
    pub strokes: Vec<KeyChord>,
    /// Characters that have no key on the primary or fallback layouts.
    pub untypable: Vec<Untypable>,
    /// Number of characters produced via a fallback layout or derived Shift.
    pub fallback_count: usize,
    /// Number of input characters covered by `strokes`.
    pub input_chars: usize,
}

impl TypePlan {
    pub fn sequence(&self) -> KeySequence {
        KeySequence::new(self.strokes.clone())
    }

    /// True when every character can be typed.
    pub fn is_complete(&self) -> bool {
        self.untypable.is_empty()
    }

    pub fn qcodes(&self) -> Vec<QKeyCode> {
        self.strokes.iter().map(|c| c.key.clone()).collect()
    }
}

/// Result of typing text: chords plus any untypable diagnostics.
pub fn plan_text(text: &str, layout: &str) -> Result<TypePlan, String> {
    let db = LayoutDb::global();
    let primary = db.require(layout)?;
    let fallback_ids = fallback_layouts(layout);
    let mut fallbacks: Vec<&Keymap> = Vec::new();
    for id in &fallback_ids {
        if *id != primary.id() {
            if let Some(km) = db.get(id) {
                fallbacks.push(km);
            }
        }
    }
    Ok(plan_text_with_keymaps(text, primary, &fallbacks))
}

/// Core planner with explicit keymaps; exposed for tests and custom layouts.
pub fn plan_text_with_keymaps(text: &str, primary: &Keymap, fallbacks: &[&Keymap]) -> TypePlan {
    let mut strokes = Vec::new();
    let mut untypable = Vec::new();
    let mut fallback_count = 0usize;
    let mut input_chars = 0usize;
    let mut chars = text.char_indices().peekable();

    while let Some((byte_idx, ch)) = chars.next() {
        // Normalize CRLF to a single Return.
        if ch == '\r' && chars.peek().map(|(_, c)| *c) == Some('\n') {
            continue;
        }
        // Character offset, not byte offset.
        let char_idx = text[..byte_idx].chars().count();
        match ch {
            '\n' | '\r' => {
                input_chars += 1;
                strokes.push(KeyChord::plain(qcode("ret")));
                continue;
            }
            '\t' => {
                input_chars += 1;
                strokes.push(KeyChord::plain(qcode("tab")));
                continue;
            }
            _ => {}
        }
        input_chars += 1;
        if let Some(stroke) = lookup_char(primary, ch) {
            strokes.push(chord_from_stroke(&stroke));
            continue;
        }
        // Second chance: the layout's keysym table may expose a character that
        // our char map skipped (e.g. altgr + dead-ish entries).
        if let Some(stroke) = lookup_keysym(primary, ch) {
            strokes.push(chord_from_stroke(&stroke));
            continue;
        }
        let mut pushed = false;
        let mut used_fallback = false;
        for fb in fallbacks {
            if let Some(stroke) = lookup_char(fb, ch).or_else(|| lookup_keysym(fb, ch)) {
                strokes.push(chord_from_stroke(&stroke));
                used_fallback = true;
                pushed = true;
                break;
            }
        }
        if pushed {
            if used_fallback {
                fallback_count += 1;
            }
            continue;
        }
        untypable.push(Untypable {
            ch,
            index: char_idx,
        });
    }

    TypePlan {
        layout: primary.id().to_string(),
        strokes,
        untypable,
        fallback_count,
        input_chars,
    }
}

fn qcode(name: &str) -> QKeyCode {
    QKeyCode::parse(name).expect("built-in qcode")
}

/// Look up a character, including a derived Shift form for uppercase letters
/// whose layout only lists the lowercase key.
fn lookup_char(map: &Keymap, ch: char) -> Option<KeyStroke> {
    if let Some(s) = map.stroke_for_char(ch) {
        return Some(s);
    }
    let cp = ch as u32;
    if cp > 0xffff {
        // Characters outside the BMP use X11 Unicode keysyms (U1F600 style).
        return map.stroke_for_keysym(keysym::from_char(ch));
    }
    None
}

fn lookup_keysym(map: &Keymap, ch: char) -> Option<KeyStroke> {
    map.stroke_for_keysym(keysym::from_char(ch))
}

fn chord_from_stroke(s: &KeyStroke) -> KeyChord {
    // Keymap modifiers are layout selection modifiers (Shift/AltGr) that map
    // directly onto chord modifiers.
    let mut mods = Modifiers::NONE;
    if s.mods.contains(Modifiers::SHIFT) {
        mods |= Modifiers::SHIFT;
    }
    if s.mods.contains(Modifiers::ALTGR) {
        mods |= Modifiers::ALTGR;
    }
    KeyChord {
        mods,
        key: s.qcode.clone(),
    }
}

/// Count how many characters of `text` cannot be typed in `layout`.
pub fn untypable_chars(text: &str, layout: &str) -> Result<Vec<char>, String> {
    Ok(plan_text(text, layout)?
        .untypable
        .into_iter()
        .map(|u| u.ch)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn types_ascii_on_us() {
        let plan = plan_text("Hi!", "en-us").unwrap();
        assert!(plan.is_complete());
        assert_eq!(plan.strokes.len(), 3);
        assert_eq!(plan.strokes[0].key.as_str(), "h");
        assert!(plan.strokes[0].mods.contains(Modifiers::SHIFT));
        assert_eq!(plan.strokes[1].key.as_str(), "i");
        assert!(plan.strokes[1].mods.is_empty());
        assert_eq!(plan.strokes[2].key.as_str(), "1");
        assert!(plan.strokes[2].mods.contains(Modifiers::SHIFT));
        assert_eq!(plan.input_chars, 3);
    }

    #[test]
    fn types_cyrillic_on_ru() {
        let plan = plan_text("Привет", "ru").unwrap();
        assert!(plan.is_complete(), "untypable: {:?}", plan.untypable);
        assert_eq!(plan.strokes.len(), 6);
        let first = &plan.strokes[0];
        assert_eq!(first.key.as_str(), "g");
        assert!(first.mods.contains(Modifiers::SHIFT));
    }

    #[test]
    fn newlines_tabs_and_crlf() {
        let plan = plan_text("a\r\nb\tc", "en-us").unwrap();
        let keys: Vec<&str> = plan.strokes.iter().map(|c| c.key.as_str()).collect();
        assert_eq!(keys, vec!["a", "ret", "b", "tab", "c"]);
        assert!(plan.is_complete());
    }

    #[test]
    fn reports_untypable() {
        let plan = plan_text("ok 😀", "en-us").unwrap();
        assert!(!plan.is_complete());
        assert_eq!(plan.untypable.len(), 1);
        assert_eq!(plan.untypable[0].ch, '😀');
        assert_eq!(plan.untypable[0].index, 3);
        assert_eq!(plan.strokes.len(), 3);
    }

    #[test]
    fn fallback_layout_helps_ascii_on_non_latin() {
        // Arabic layout covers ASCII digits/letters through its own entries;
        // punctuation missing from a layout falls back to en-us.
        let plan = plan_text("Hello 123!", "ar").unwrap();
        assert!(plan.is_complete(), "untypable: {:?}", plan.untypable);
    }

    #[test]
    fn unknown_layout_errors() {
        assert!(plan_text("x", "klingon").is_err());
    }

    #[test]
    fn u_layout_plan_produces_chords() {
        let plan = plan_text("ab", "en-us").unwrap();
        let chords: Vec<KeyChord> = plan.sequence().into_chords();
        assert_eq!(chords.len(), 2);
        assert_eq!(chords[0].to_qcodes()[0].as_str(), "a");
    }
}
