//! Builders for QMP key injection commands.
//!
//! QEMU offers two relevant primitives:
//! * `send-key` presses a set of keys simultaneously, holds them for an
//!   optional `hold-time` (milliseconds), then releases them. One invocation
//!   corresponds to one chord.
//! * `input-send-event` accepts explicit key-down/key-up events, giving
//!   deterministic sequences and finer control (used by automation).
//!
//! Every builder returns plain [`serde_json::Value`] objects ready to be sent
//! through `hayate-engine qmp execute --json ...` or a raw QMP socket.

use crate::chord::{KeyChord, KeySequence};
use crate::qcode::QKeyCode;
use crate::type_text::TypePlan;
use serde_json::{json, Value};

/// Maximum hold time QEMU accepts (seconds converted to ms by callers is not
/// needed here; QEMU caps at 1000 ms).
pub const MAX_HOLD_MS: u64 = 1000;

/// `{ "type": "qcode", "data": "<name>" }` — the key encoding used by
/// `send-key` and `input-send-event`.
pub fn key_value(key: &QKeyCode) -> Value {
    json!({ "type": "qcode", "data": key.as_str() })
}

/// A `send-key` command for a single chord. All keys (modifiers + key) go in
/// one array, so they are pressed together.
pub fn send_key_command(chord: &KeyChord, hold_ms: Option<u64>) -> Value {
    let mut args = serde_json::Map::new();
    args.insert(
        "keys".into(),
        Value::Array(chord.to_qcodes().iter().map(key_value).collect()),
    );
    if let Some(ms) = hold_ms {
        args.insert("hold-time".into(), json!(ms.min(MAX_HOLD_MS)));
    }
    json!({ "execute": "send-key", "arguments": Value::Object(args) })
}

/// A `send-key` command from raw QKeyCodes pressed together.
pub fn send_key_qcodes_command(qcodes: &[QKeyCode], hold_ms: Option<u64>) -> Value {
    let mut args = serde_json::Map::new();
    args.insert(
        "keys".into(),
        Value::Array(qcodes.iter().map(key_value).collect()),
    );
    if let Some(ms) = hold_ms {
        args.insert("hold-time".into(), json!(ms.min(MAX_HOLD_MS)));
    }
    json!({ "execute": "send-key", "arguments": Value::Object(args) })
}

/// One `send-key` command per chord in a sequence.
pub fn sequence_commands(seq: &KeySequence, hold_ms: Option<u64>) -> Vec<Value> {
    seq.chords()
        .iter()
        .map(|c| send_key_command(c, hold_ms))
        .collect()
}

/// One `send-key` command per character stroke of a typing plan. Untypable
/// characters are skipped (check [`TypePlan::is_complete`] before calling when
/// exact output matters).
pub fn type_plan_commands(plan: &TypePlan, hold_ms: Option<u64>) -> Vec<Value> {
    plan.strokes
        .iter()
        .map(|c| send_key_command(c, hold_ms))
        .collect()
}

/// Explicit key-down or key-up events for a chord, as an `input-send-event`
/// command. Pressing goes modifiers-first; releasing goes key-first.
pub fn input_send_event_command(chord: &KeyChord, down: bool) -> Value {
    let mut qcodes: Vec<QKeyCode> = chord.to_qcodes();
    if !down {
        qcodes.reverse();
    }
    let events: Vec<Value> = qcodes
        .iter()
        .map(|q| {
            json!({
                "type": "key",
                "data": { "down": down, "key": key_value(q) }
            })
        })
        .collect();
    json!({ "execute": "input-send-event", "arguments": { "events": events } })
}

/// Down + up command pair for a chord (two separate commands so the caller
/// can insert a delay between them).
pub fn press_release_commands(chord: &KeyChord) -> [Value; 2] {
    [
        input_send_event_command(chord, true),
        input_send_event_command(chord, false),
    ]
}

/// HMP `sendkey` command line for a chord, e.g. `sendkey ctrl-alt-delete 20`.
pub fn hmp_sendkey(chord: &KeyChord, hold_ms: Option<u64>) -> String {
    match hold_ms {
        Some(ms) => format!("sendkey {} {}", chord.to_hmp(), ms.min(MAX_HOLD_MS)),
        None => format!("sendkey {}", chord.to_hmp()),
    }
}

/// Build the `human-monitor-command` QMP wrapper around [`hmp_sendkey`].
pub fn hmp_sendkey_qmp(chord: &KeyChord, hold_ms: Option<u64>) -> Value {
    json!({
        "execute": "human-monitor-command",
        "arguments": { "command-line": hmp_sendkey(chord, hold_ms) }
    })
}

/// Reasonable default hold time for typing text (fast enough for forms and
/// terminals while giving the guest time to sample each key).
pub const TYPING_HOLD_MS: u64 = 12;

/// Default hold time for shortcuts/combos.
pub const COMBO_HOLD_MS: u64 = 40;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn send_key_shape() {
        let chord = KeyChord::parse("ctrl+alt+delete").unwrap();
        let cmd = send_key_command(&chord, Some(30));
        assert_eq!(cmd["execute"], "send-key");
        assert_eq!(cmd["arguments"]["hold-time"], 30);
        assert_eq!(
            cmd["arguments"]["keys"],
            json!([
                {"type":"qcode","data":"ctrl"},
                {"type":"qcode","data":"alt"},
                {"type":"qcode","data":"delete"}
            ])
        );
    }

    #[test]
    fn hold_time_is_clamped() {
        let chord = KeyChord::parse("esc").unwrap();
        let cmd = send_key_command(&chord, Some(99_999));
        assert_eq!(cmd["arguments"]["hold-time"], MAX_HOLD_MS);
        let cmd = send_key_command(&chord, None);
        assert!(cmd["arguments"].get("hold-time").is_none());
    }

    #[test]
    fn input_events_press_and_release_order() {
        let chord = KeyChord::parse("ctrl+c").unwrap();
        let down = input_send_event_command(&chord, true);
        assert_eq!(
            down["arguments"]["events"][0]["data"]["key"]["data"],
            "ctrl"
        );
        assert_eq!(down["arguments"]["events"][1]["data"]["key"]["data"], "c");
        assert_eq!(down["arguments"]["events"][0]["data"]["down"], true);
        let up = input_send_event_command(&chord, false);
        assert_eq!(up["arguments"]["events"][0]["data"]["key"]["data"], "c");
        assert_eq!(up["arguments"]["events"][0]["data"]["down"], false);
        assert_eq!(up["arguments"]["events"][1]["data"]["key"]["data"], "ctrl");
    }

    #[test]
    fn sequence_and_typing() {
        let seq = KeySequence::parse("cmd+space, ctrl+c").unwrap();
        let cmds = sequence_commands(&seq, Some(COMBO_HOLD_MS));
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0]["arguments"]["keys"][0]["data"], "meta_l");

        let plan = crate::type_text::plan_text("Hi", "en-us").unwrap();
        let cmds = type_plan_commands(&plan, Some(TYPING_HOLD_MS));
        assert_eq!(cmds.len(), 2);
        assert_eq!(cmds[0]["arguments"]["keys"][0]["data"], "shift");
        assert_eq!(cmds[0]["arguments"]["keys"][1]["data"], "h");
    }

    #[test]
    fn hmp_spelling() {
        let c = KeyChord::parse("ctrl+alt+del").unwrap();
        assert_eq!(hmp_sendkey(&c, None), "sendkey ctrl-alt-delete");
        assert_eq!(hmp_sendkey(&c, Some(15)), "sendkey ctrl-alt-delete 15");
        let wrapped = hmp_sendkey_qmp(&c, None);
        assert_eq!(
            wrapped["arguments"]["command-line"],
            "sendkey ctrl-alt-delete"
        );
    }
}
