//! Key chords (`ctrl+alt+delete`, `cmd+space`) and key sequences.
//!
//! Chord syntax is deliberately forgiving: modifier words are case-insensitive
//! and accept macOS/Linux/QEMU aliases (`cmd`, `command`, `super`, `win` all
//! mean the Meta key; `opt`/`option` mean Alt; `altgr` means right Alt).
//! The key may be a QEMU key name, a single character (`?` becomes
//! `shift+slash`, `A` becomes `shift+a`) or an explicit shifted spelling.

use crate::modifiers::Modifiers;
use crate::qcode::QKeyCode;
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyError(pub String);

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for KeyError {}

/// One simultaneous key combination: zero or more modifiers plus one key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyChord {
    pub mods: Modifiers,
    pub key: QKeyCode,
}

impl KeyChord {
    pub fn new(mods: Modifiers, key: QKeyCode) -> Self {
        KeyChord { mods, key }
    }

    pub fn plain(key: QKeyCode) -> Self {
        KeyChord {
            mods: Modifiers::NONE,
            key,
        }
    }

    pub fn shifted(key: QKeyCode) -> Self {
        KeyChord {
            mods: Modifiers::SHIFT,
            key,
        }
    }

    /// Parse a chord such as `ctrl+alt+delete`, `Cmd+Shift+3` or `?`.
    pub fn parse(input: &str) -> Result<KeyChord, KeyError> {
        let t = input.trim();
        if t.is_empty() {
            return Err(KeyError("empty key chord".into()));
        }
        // Single characters cover plain keys, letters and shifted symbols.
        if t.chars().count() == 1 {
            let ch = t.chars().next().unwrap();
            if let Some(chord) = char_chord(ch) {
                return Ok(chord);
            }
            return Err(KeyError(format!("character '{ch}' has no key chord")));
        }
        let last = t.chars().last().unwrap();
        if last == '+' && !t.ends_with("++") {
            // "ctrl+" is incomplete; "ctrl++" handled below.
            return Err(KeyError(format!("incomplete chord '{input}'")));
        }

        // Split on '+' ignoring the empty field produced by a trailing plus.
        let mut tokens: Vec<String> = Vec::new();
        if let Some(prefix) = t.strip_suffix("++") {
            // "ctrl++" -> modifiers ["ctrl"], key "+"
            for part in prefix.split('+') {
                tokens.push(part.trim().to_string());
            }
            tokens.push("+".to_string());
        } else {
            for part in t.split('+') {
                tokens.push(part.trim().to_string());
            }
        }
        if tokens.iter().any(|x| x.is_empty()) {
            return Err(KeyError(format!(
                "malformed chord '{input}' (empty part; escape '+' as '++')"
            )));
        }

        let key_tok = tokens.pop().unwrap();
        let mut mods = Modifiers::NONE;
        for tok in &tokens {
            let Some(m) = Modifiers::parse_word(tok) else {
                return Err(KeyError(format!(
                    "unknown modifier '{tok}' in chord '{input}'"
                )));
            };
            mods |= m;
        }
        let (key, extra) = parse_key_token(&key_tok)?;
        if key.is_modifier() {
            return Err(KeyError(format!(
                "chord '{input}' must end with a non-modifier key"
            )));
        }
        mods |= extra;
        Ok(KeyChord { mods, key })
    }

    /// QKeyCodes pressed together, modifiers first. This is the order QEMU's
    /// `send-key` expects; all keys are released after `hold-time`.
    pub fn to_qcodes(&self) -> Vec<QKeyCode> {
        let mut out: Vec<QKeyCode> = Vec::with_capacity(6);
        for name in self.mods.qcodes() {
            out.push(QKeyCode::parse(name).expect("modifier qcode is valid"));
        }
        out.push(self.key.clone());
        out
    }

    /// HMP `sendkey` spelling, e.g. `ctrl-alt-delete`.
    pub fn to_hmp(&self) -> String {
        let mut parts: Vec<String> = self.mods.words().into_iter().map(String::from).collect();
        // HMP uses qcode spellings; map our canonical words that differ.
        for p in parts.iter_mut() {
            if p == "meta" {
                *p = "meta_l".into();
            } else if p == "altgr" {
                *p = "alt_r".into();
            }
        }
        parts.push(self.key.as_str().to_string());
        parts.join("-")
    }

    /// Canonical text form (`ctrl+shift+delete`).
    pub fn canonical(&self) -> String {
        let mut parts: Vec<String> = self.mods.words().into_iter().map(String::from).collect();
        parts.push(self.key.as_str().to_string());
        parts.join("+")
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

impl std::str::FromStr for KeyChord {
    type Err = KeyError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        KeyChord::parse(s)
    }
}

/// Parse the key token of a chord, returning any implicit modifiers (Shift for
/// symbols like `!` or uppercase letters).
fn parse_key_token(token: &str) -> Result<(QKeyCode, Modifiers), KeyError> {
    let t = token.trim();
    if t.chars().count() == 1 {
        let ch = t.chars().next().unwrap();
        if let Some(chord) = char_chord(ch) {
            return Ok((chord.key, chord.mods));
        }
    }
    match t.to_ascii_lowercase().as_str() {
        "plus" => Ok((QKeyCode::parse("equal").unwrap(), Modifiers::SHIFT)),
        "minus" => Ok((QKeyCode::parse("minus").unwrap(), Modifiers::NONE)),
        lower => QKeyCode::parse(lower)
            .map(|q| (q, Modifiers::NONE))
            .ok_or_else(|| KeyError(format!("unknown key '{token}'"))),
    }
}

/// Map an ASCII character to the US-physical chord that produces it. This is
/// only for chord syntax and VNC fallback; layout-aware text typing lives in
/// `type_text` and uses the actual keymap tables.
pub fn char_chord(ch: char) -> Option<KeyChord> {
    let q = |name: &str| QKeyCode::parse(name).expect("built-in qcode");
    let plain = match ch {
        'a'..='z' | '0'..='9' => return Some(KeyChord::plain(q(&ch.to_string()))),
        'A'..='Z' => return Some(KeyChord::shifted(q(&ch.to_ascii_lowercase().to_string()))),
        ' ' => q("spc"),
        '\n' | '\r' => q("ret"),
        '\t' => q("tab"),
        '-' => q("minus"),
        '=' => q("equal"),
        '[' => q("bracket_left"),
        ']' => q("bracket_right"),
        '\\' => q("backslash"),
        ';' => q("semicolon"),
        '\'' => q("apostrophe"),
        '`' => q("grave_accent"),
        ',' => q("comma"),
        '.' => q("dot"),
        '/' => q("slash"),
        _ => return shifted_punctuation(ch),
    };
    Some(KeyChord::plain(plain))
}

fn shifted_punctuation(ch: char) -> Option<KeyChord> {
    let q = |name: &str| QKeyCode::parse(name).expect("built-in qcode");
    let key = match ch {
        '!' => "1",
        '@' => "2",
        '#' => "3",
        '$' => "4",
        '%' => "5",
        '^' => "6",
        '&' => "7",
        '*' => "8",
        '(' => "9",
        ')' => "0",
        '_' => "minus",
        '+' => "equal",
        '{' => "bracket_left",
        '}' => "bracket_right",
        '|' => "backslash",
        ':' => "semicolon",
        '"' => "apostrophe",
        '~' => "grave_accent",
        '<' => "comma",
        '>' => "dot",
        '?' => "slash",
        _ => return None,
    };
    Some(KeyChord::shifted(q(key)))
}

/// A list of chords pressed one after another (separated by commas or
/// whitespace). Each element is sent as its own QMP `send-key` call so keys
/// are released between chords.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct KeySequence {
    chords: Vec<KeyChord>,
}

impl KeySequence {
    pub fn new(chords: Vec<KeyChord>) -> Self {
        KeySequence { chords }
    }

    /// Parse `ctrl+alt+delete, ctrl+c` or whitespace-separated chords.
    pub fn parse(input: &str) -> Result<KeySequence, KeyError> {
        let mut chords = Vec::new();
        for tok in input.split(|c: char| c == ',' || c.is_whitespace()) {
            let t = tok.trim();
            if t.is_empty() {
                continue;
            }
            // A bare comma-separated list may contain "ctrl++" which the
            // splitter leaves intact because '+' is not a separator.
            chords.push(KeyChord::parse(t)?);
        }
        if chords.is_empty() {
            return Err(KeyError("empty key sequence".into()));
        }
        Ok(KeySequence { chords })
    }

    pub fn chords(&self) -> &[KeyChord] {
        &self.chords
    }

    pub fn into_chords(self) -> Vec<KeyChord> {
        self.chords
    }

    pub fn len(&self) -> usize {
        self.chords.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chords.is_empty()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, KeyChord> {
        self.chords.iter()
    }
}

impl fmt::Display for KeySequence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parts: Vec<String> = self.chords.iter().map(|c| c.canonical()).collect();
        f.write_str(&parts.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_chords() {
        let c = KeyChord::parse("ctrl+alt+delete").unwrap();
        assert_eq!(c.key.as_str(), "delete");
        assert_eq!(c.mods, Modifiers::CTRL | Modifiers::ALT);
        assert_eq!(
            c.to_qcodes().iter().map(|q| q.as_str()).collect::<Vec<_>>(),
            vec!["ctrl", "alt", "delete"]
        );
        assert_eq!(c.to_hmp(), "ctrl-alt-delete");
    }

    #[test]
    fn aliases_and_symbols() {
        let cmd = KeyChord::parse("Cmd+Space").unwrap();
        assert_eq!(cmd.key.as_str(), "spc");
        assert_eq!(cmd.mods, Modifiers::META);
        assert_eq!(cmd.to_qcodes()[0].as_str(), "meta_l");

        let bang = KeyChord::parse("ctrl+!").unwrap();
        assert_eq!(bang.key.as_str(), "1");
        assert!(bang.mods.contains(Modifiers::SHIFT));
        assert!(bang.mods.contains(Modifiers::CTRL));

        let plus = KeyChord::parse("ctrl++").unwrap();
        assert_eq!(plus.key.as_str(), "equal");
        assert!(plus.mods.contains(Modifiers::SHIFT));
        assert_eq!(
            KeyChord::parse("+").unwrap(),
            KeyChord::shifted(QKeyCode::parse("equal").unwrap())
        );
        assert_eq!(KeyChord::parse("A").unwrap().mods, Modifiers::SHIFT);
    }

    #[test]
    fn rejects_invalid() {
        assert!(KeyChord::parse("").is_err());
        assert!(KeyChord::parse("ctrl+").is_err());
        assert!(KeyChord::parse("hyper+delete").is_err());
        assert!(KeyChord::parse("ctrl+shift").is_err());
        assert!(KeyChord::parse("nonsensekey").is_err());
    }

    #[test]
    fn sequences() {
        let seq = KeySequence::parse("cmd+space, ctrl+c").unwrap();
        assert_eq!(seq.len(), 2);
        assert_eq!(seq.chords()[0].key.as_str(), "spc");
        assert_eq!(seq.chords()[1].key.as_str(), "c");
        assert_eq!(seq.to_string(), "meta+spc ctrl+c");
        assert!(KeySequence::parse("  ").is_err());
    }

    #[test]
    fn altgr_uses_right_alt() {
        let c = KeyChord::parse("altgr+a").unwrap();
        let codes = c.to_qcodes();
        let qs: Vec<&str> = codes.iter().map(|q| q.as_str()).collect();
        assert_eq!(qs, vec!["alt_r", "a"]);
        assert_eq!(c.to_hmp(), "alt_r-a");
    }
}
