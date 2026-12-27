#pragma once

#include <cstdint>
#include <optional>
#include <string>
#include <string_view>
#include <vector>

namespace hayate::kbd {

// Modifier bits matching the Rust hayate-input crate.
inline constexpr unsigned kShift = 1u << 0;
inline constexpr unsigned kCtrl = 1u << 1;
inline constexpr unsigned kAlt = 1u << 2;
inline constexpr unsigned kMeta = 1u << 3;
inline constexpr unsigned kAltGr = 1u << 4;

struct Chord {
    unsigned mods = 0;
    std::string key;
};

struct Stroke {
    unsigned mods = 0;
    std::string key;
    int hold_ms = 12;
};

// Trim ASCII whitespace from both ends.
std::string_view trim(std::string_view s);

// Canonicalise a single key token or alias (enter -> ret, option -> alt,
// escaped_space -> spc, ...). Returns std::nullopt for unknown tokens.
std::optional<std::string> canonical_key(std::string_view token);

// True when `qcode` is one of QEMU's QKeyCode values.
bool is_qcode(std::string_view qcode);

// True when `token` names a modifier.
bool is_modifier_token(std::string_view token);

// Map a modifier token to its bit, if any.
std::optional<unsigned> modifier_bit(std::string_view token);

// Parse a chord such as "ctrl-alt-delete", "shift+1" or "cmd+q".
// Single printable ASCII characters follow the US layout mapping
// (! -> shift+1, A -> shift+a, ' ' -> spc, ...).
bool parse_chord(std::string_view input, Chord& out, std::string& err);

// Render a chord in canonical "ctrl-alt-shift-meta_l-alt_r-key" form.
std::string format_chord(unsigned mods, std::string_view key);

// Render a chord in QMP send-key-compatible canonical form.
std::string format_chord(const Chord& chord);

// Parse a comma or whitespace separated sequence of chords.
bool parse_sequence(std::string_view input, std::vector<Chord>& out, std::string& err);

// Convert a chord into the modifier key list followed by the key itself.
std::vector<std::string> chord_qcodes(const Chord& chord);

// Clamp a hold time to the QMP accepted range [0, 1000] ms.
int clamp_hold_ms(int hold_ms);

// Build one input-send-event press or release command for a chord.
std::string input_send_event_json(const Chord& chord, bool down);

// Build paired press (down) and release commands for one chord.
std::vector<std::string> press_release_json(const Chord& chord);

// Build a QMP send-key command with an explicit hold time.
std::string send_key_json(const Chord& chord, int hold_ms);

// Build a QMP send-key command for a bare qcode list.
std::string send_key_qcodes_json(const std::vector<std::string>& qcodes, int hold_ms);

// Build the HMP equivalent ("sendkey ctrl-alt-delete 12").
std::string hmp_sendkey(const Chord& chord, std::optional<int> hold_ms);

// Build typed text as a list of strokes for the US layout. Newlines become
// ret, tabs become tab, CR is folded into a single ret. Characters that
// cannot be typed with the US layout are appended to `untypable` and skipped.
std::vector<Stroke> type_text_us(std::string_view text, int hold_ms, std::vector<std::string>& untypable);

// Modern keycode aliases accepted by QEMU send-key, kept alongside the
// canonical set for validation of CLI input.
const std::vector<std::string>& all_qcodes();

} // namespace hayate::kbd
