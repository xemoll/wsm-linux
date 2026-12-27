#include "keyboard.hpp"
#include "json.hpp"

#include <algorithm>
#include <array>
#include <cctype>
#include <unordered_set>

namespace hayate::kbd {

namespace {

#include "qcodes.inc"

const std::unordered_set<std::string>& qcode_set() {
    static const std::unordered_set<std::string> set = [] {
        std::unordered_set<std::string> s;
        for (const char* name : kQCodes) s.emplace(name);
        return s;
    }();
    return set;
}

struct Alias {
    const char* from;
    const char* to;
};

constexpr Alias kAliases[] = {
    {"return", "ret"},
    {"enter", "ret"},
    {"escape", "esc"},
    {"spacebar", "spc"},
    {"space", "spc"},
    {"del", "delete"},
    {"ins", "insert"},
    {"pageup", "pgup"},
    {"page_up", "pgup"},
    {"prior", "pgup"},
    {"pagedown", "pgdn"},
    {"page_down", "pgdn"},
    {"next", "pgdn"},
    {"capslock", "caps_lock"},
    {"numlock", "num_lock"},
    {"scrolllock", "scroll_lock"},
    {"printscreen", "print"},
    {"prtsc", "print"},
    {"control", "ctrl"},
    {"ctl", "ctrl"},
    {"lctrl", "ctrl"},
    {"leftctrl", "ctrl"},
    {"left_ctrl", "ctrl"},
    {"rctrl", "ctrl_r"},
    {"rightctrl", "ctrl_r"},
    {"right_ctrl", "ctrl_r"},
    {"lshift", "shift"},
    {"leftshift", "shift"},
    {"left_shift", "shift"},
    {"rshift", "shift_r"},
    {"rightshift", "shift_r"},
    {"right_shift", "shift_r"},
    {"option", "alt"},
    {"lalt", "alt"},
    {"leftalt", "alt"},
    {"left_alt", "alt"},
    {"option_r", "alt_r"},
    {"altgr", "alt_r"},
    {"ralt", "alt_r"},
    {"rightalt", "alt_r"},
    {"cmd", "meta_l"},
    {"command", "meta_l"},
    {"super", "meta_l"},
    {"win", "meta_l"},
    {"windows", "meta_l"},
    {"kp_plus", "kp_add"},
    {"kp_minus", "kp_subtract"},
    {"kp_equal", "kp_equals"},
};

std::string lower(std::string_view s) {
    std::string out(s);
    for (char& c : out) c = static_cast<char>(std::tolower(static_cast<unsigned char>(c)));
    return out;
}

bool shifted_punct(char c, char& base) {
    switch (c) {
    case '!': base = '1'; return true;
    case '@': base = '2'; return true;
    case '#': base = '3'; return true;
    case '$': base = '4'; return true;
    case '%': base = '5'; return true;
    case '^': base = '6'; return true;
    case '&': base = '7'; return true;
    case '*': return false; // '*' is its own keypad/qcode key
    case '(': base = '9'; return true;
    case ')': base = '0'; return true;
    case '_': base = '-'; return true;
    case '+': base = '='; return true;
    case '{': base = '['; return true;
    case '}': base = ']'; return true;
    case '|': base = '\\'; return true;
    case ':': base = ';'; return true;
    case '"': base = '\''; return true;
    case '<': base = ','; return true;
    case '>': base = '.'; return true;
    case '?': base = '/'; return true;
    case '~': base = '`'; return true;
    default: return false;
    }
}

bool plain_punct(char c, std::string& key) {
    switch (c) {
    case '-': key = "minus"; return true;
    case '=': key = "equal"; return true;
    case '[': key = "bracket_left"; return true;
    case ']': key = "bracket_right"; return true;
    case ';': key = "semicolon"; return true;
    case '\'': key = "apostrophe"; return true;
    case '`': key = "grave_accent"; return true;
    case '\\': key = "backslash"; return true;
    case ',': key = "comma"; return true;
    case '.': key = "dot"; return true;
    case '/': key = "slash"; return true;
    case '*': key = "asterisk"; return true;
    default: return false;
    }
}

// Parse one single-character key, applying the US shift mapping.
bool single_char_chord(char c, unsigned& mods, std::string& key, std::string& err) {
    if (c == ' ') {
        key = "spc";
        return true;
    }
    if (c == '\t') {
        key = "tab";
        return true;
    }
    if (c == '\n' || c == '\r') {
        key = "ret";
        return true;
    }
    unsigned char uc = static_cast<unsigned char>(c);
    if (std::isalpha(uc)) {
        if (std::isupper(uc)) mods |= kShift;
        key = std::string(1, static_cast<char>(std::tolower(uc)));
        return true;
    }
    if (std::isdigit(uc)) {
        key = std::string(1, c);
        return true;
    }
    char base = 0;
    if (shifted_punct(c, base)) {
        mods |= kShift;
        if (std::isdigit(static_cast<unsigned char>(base))) {
            key = std::string(1, base);
        } else if (!plain_punct(base, key)) {
            err = std::string("unsupported shifted character: ") + c;
            return false;
        }
        return true;
    }
    if (plain_punct(c, key)) return true;
    err = std::string("unsupported character: ") + c;
    return false;
}

void push_key_event(JsonWriter& w, const std::string& qcode, bool down) {
    w.begin_object()
        .kv("type", "key")
        .key("data").begin_object()
        .kv("down", down)
        .key("key").begin_object()
        .kv("type", "qcode")
        .kv("data", qcode)
        .end_object()
        .end_object()
        .end_object();
}

std::string enqueue_events_json(const std::vector<std::string>& qcodes, bool down) {
    JsonWriter w;
    w.begin_object();
    w.kv("execute", "input-send-event");
    w.key("arguments").begin_object();
    w.key("events").begin_array();
    for (const auto& q : qcodes) push_key_event(w, q, down);
    w.end_array();
    w.end_object();
    w.end_object();
    return w.take();
}

} // namespace

std::string_view trim(std::string_view s) {
    while (!s.empty() && std::isspace(static_cast<unsigned char>(s.front()))) s.remove_prefix(1);
    while (!s.empty() && std::isspace(static_cast<unsigned char>(s.back()))) s.remove_suffix(1);
    return s;
}

bool is_qcode(std::string_view qcode) {
    return qcode_set().find(std::string(qcode)) != qcode_set().end();
}

bool is_modifier_token(std::string_view token) {
    auto bit = modifier_bit(token);
    return bit.has_value();
}

std::optional<unsigned> modifier_bit(std::string_view token) {
    std::string t = lower(trim(token));
    if (t == "shift" || t == "lshift" || t == "leftshift" || t == "left_shift" || t == "shft") {
        return kShift;
    }
    if (t == "ctrl" || t == "control" || t == "ctl" || t == "lctrl" || t == "leftctrl" ||
        t == "left_ctrl") {
        return kCtrl;
    }
    if (t == "alt" || t == "opt" || t == "option" || t == "lalt" || t == "leftalt" ||
        t == "left_alt") {
        return kAlt;
    }
    if (t == "altgr" || t == "alt_gr" || t == "alt_r" || t == "ralt" || t == "option_r" ||
        t == "rightalt") {
        return kAltGr;
    }
    if (t == "meta" || t == "meta_l" || t == "super" || t == "win" || t == "windows" ||
        t == "cmd" || t == "command" || t == "logo" || t == "lmeta") {
        return kMeta;
    }
    if (t == "meta_r" || t == "rmeta" || t == "super_r" || t == "cmd_r" || t == "command_r") {
        return kMeta;
    }
    return std::nullopt;
}

std::optional<std::string> canonical_key(std::string_view token) {
    if (token == " ") return std::string("spc");
    if (token == "\t") return std::string("tab");
    if (token == "\n" || token == "\r") return std::string("ret");
    std::string t = lower(trim(token));
    if (t.empty()) return std::nullopt;
    if (t.size() == 1) {
        unsigned char uc = static_cast<unsigned char>(t[0]);
        if (std::isalpha(uc) || std::isdigit(uc)) return t;
        if (t[0] == '+') return std::string("=");
        if (t[0] == '!') return std::string("1");
        if (t[0] == '@') return std::string("2");
        if (t[0] == '#') return std::string("3");
        if (t[0] == '$') return std::string("4");
        if (t[0] == '%') return std::string("5");
        if (t[0] == '^') return std::string("6");
        if (t[0] == '&') return std::string("7");
        if (t[0] == '(') return std::string("9");
        if (t[0] == ')') return std::string("0");
        if (t[0] == '_') return std::string("minus");
        if (t[0] == '{') return std::string("bracket_left");
        if (t[0] == '}') return std::string("bracket_right");
        if (t[0] == '|') return std::string("backslash");
        if (t[0] == ':') return std::string("semicolon");
        if (t[0] == '"') return std::string("apostrophe");
        if (t[0] == '<') return std::string("comma");
        if (t[0] == '>') return std::string("dot");
        if (t[0] == '?') return std::string("slash");
        if (t[0] == '~') return std::string("grave_accent");
        std::string mapped;
        if (plain_punct(t[0], mapped)) return mapped;
        return std::nullopt;
    }
    for (const auto& a : kAliases) {
        if (t == a.from) return std::string(a.to);
    }
    if (t == "plus") return std::string("=");
    if (t == "minus") return std::string("minus");
    if (t == "volumeup" || t == "volume_up") return std::string("volumeup");
    if (t == "volumedown" || t == "volume_down") return std::string("volumedown");
    if (t == "audio_play") return std::string("audioplay");
    if (t == "audio_next") return std::string("audionext");
    if (t == "audio_prev") return std::string("audioprev");
    if (t == "audio_stop") return std::string("audiostop");
    if (t == "audio_mute") return std::string("audiomute");
    if (t == "katakana_hiragana") return std::string("katakanahiragana");
    if (t == "hiragana_katakana") return std::string("hiragana");
    if (t == "f1" || t == "f2" || t == "f3" || t == "f4" || t == "f5" || t == "f6" ||
        t == "f7" || t == "f8" || t == "f9" || t == "f10" || t == "f11" || t == "f12" ||
        t == "f13" || t == "f14" || t == "f15" || t == "f16" || t == "f17" || t == "f18" ||
        t == "f19" || t == "f20" || t == "f21" || t == "f22" || t == "f23" || t == "f24") {
        return t;
    }
    if (t.rfind("kp_", 0) == 0 && t.size() == 4 && std::isdigit(static_cast<unsigned char>(t[3]))) {
        return t;
    }
    if (is_qcode(t)) return t;
    return std::nullopt;
}

std::vector<std::string> chord_qcodes(const Chord& chord) {
    std::vector<std::string> out;
    if (chord.mods & kCtrl) out.emplace_back("ctrl");
    if (chord.mods & kAlt) out.emplace_back("alt");
    if (chord.mods & kShift) out.emplace_back("shift");
    if (chord.mods & kMeta) out.emplace_back("meta_l");
    if (chord.mods & kAltGr) out.emplace_back("alt_r");
    if (!chord.key.empty()) out.push_back(chord.key);
    return out;
}

bool parse_chord(std::string_view input, Chord& out, std::string& err) {
    out = Chord{};
    err.clear();
    if (input.empty()) {
        err = "empty chord";
        return false;
    }
    if (input == " " || input == "\t" || input == "\n") {
        if (!single_char_chord(input[0], out.mods, out.key, err)) return false;
        return true;
    }
    std::string_view s = trim(input);
    if (s.empty()) {
        err = "empty chord";
        return false;
    }
    // Tokenise on '+' while allowing a trailing "++" (or "++" alone) to mean
    // the literal '+' key, and "ctrl++" to mean ctrl + '+'.
    std::vector<std::string> tokens;
    if (s == "++") {
        if (!single_char_chord('+', out.mods, out.key, err)) return false;
        return true;
    }
    if (s == "+") {
        if (!single_char_chord('+', out.mods, out.key, err)) return false;
        return true;
    }
    if (s == "-") {
        if (!single_char_chord('-', out.mods, out.key, err)) return false;
        return true;
    }
    bool trailing_plus = s.size() >= 2 && s[s.size() - 1] == '+' && s[s.size() - 2] == '+';
    std::string_view body = trailing_plus ? s.substr(0, s.size() - 1) : s;
    if (!trailing_plus && body.back() == '+') {
        err = "chord ends with '+' — write '++' for the plus key";
        return false;
    }
    size_t start = 0;
    while (start <= body.size()) {
        size_t pos = body.find_first_of("+-", start);
        std::string_view piece = pos == std::string_view::npos ? body.substr(start)
                                                               : body.substr(start, pos - start);
        tokens.emplace_back(piece);
        if (pos == std::string_view::npos) break;
        start = pos + 1;
    }
    if (trailing_plus) {
        // With "ctrl++", body is "ctrl+" whose split yields ["ctrl", ""];
        // replace the empty tail with a literal plus key.
        if (!tokens.empty() && tokens.back().empty()) tokens.pop_back();
        tokens.emplace_back("+");
    }
    if (tokens.empty()) {
        err = "empty chord";
        return false;
    }
    for (size_t i = 0; i < tokens.size(); ++i) {
        bool last = i + 1 == tokens.size();
        std::string tok = tokens[i];
        std::string trimmed_tok(trim(tok));
        if (trimmed_tok.empty()) {
            err = "empty component in chord";
            return false;
        }
        if (!last) {
            auto bit = modifier_bit(trimmed_tok);
            if (!bit) {
                err = "unknown modifier '" + trimmed_tok + "'";
                return false;
            }
            out.mods |= *bit;
            continue;
        }
        // Final token: it is key material, not a lone modifier.
        if (is_modifier_token(trimmed_tok)) {
            err = "chord needs a non-modifier key";
            return false;
        }
        if (trimmed_tok == "+" || trimmed_tok == "plus") {
            out.mods |= kShift;
            out.key = "equal";
            continue;
        }
        if (trimmed_tok.size() == 1) {
            char c = trimmed_tok[0];
            if (std::isupper(static_cast<unsigned char>(c))) {
                out.mods |= kShift;
                out.key = std::string(1, static_cast<char>(std::tolower(static_cast<unsigned char>(c))));
                continue;
            }
            if (c == ' ' || c == '\t' || c == '\n' || c == '\r') {
                if (!single_char_chord(c, out.mods, out.key, err)) return false;
                continue;
            }
            unsigned char uc = static_cast<unsigned char>(c);
            if (!std::isalnum(uc)) {
                char base = 0;
                if (shifted_punct(c, base)) {
                    out.mods |= kShift;
                    if (std::isdigit(static_cast<unsigned char>(base))) {
                        out.key = std::string(1, base);
                    } else if (!plain_punct(base, out.key)) {
                        err = "unsupported shifted character";
                        return false;
                    }
                    continue;
                }
                if (plain_punct(c, out.key)) continue;
                err = "unknown key '" + trimmed_tok + "'";
                return false;
            }
            out.key = std::string(1, static_cast<char>(std::tolower(uc)));
            continue;
        }
        auto canon = canonical_key(trimmed_tok);
        if (!canon) {
            err = "unknown key '" + trimmed_tok + "'";
            return false;
        }
        out.key = *canon;
    }
    if (out.key.empty()) {
        err = "chord needs a non-modifier key";
        return false;
    }
    return true;
}

std::string format_chord(unsigned mods, std::string_view key) {
    std::string out;
    auto add = [&out](std::string_view part) {
        if (!out.empty()) out.push_back('-');
        out.append(part);
    };
    if (mods & kCtrl) add("ctrl");
    if (mods & kAlt) add("alt");
    if (mods & kShift) add("shift");
    if (mods & kMeta) add("meta_l");
    if (mods & kAltGr) add("alt_r");
    add(key);
    return out;
}

std::string format_chord(const Chord& chord) {
    return format_chord(chord.mods, chord.key);
}

bool parse_sequence(std::string_view input, std::vector<Chord>& out, std::string& err) {
    out.clear();
    err.clear();
    size_t i = 0;
    while (i < input.size()) {
        while (i < input.size() &&
               (input[i] == ',' || std::isspace(static_cast<unsigned char>(input[i])))) {
            ++i;
        }
        if (i >= input.size()) break;
        size_t j = i;
        while (j < input.size() && input[j] != ',' &&
               !std::isspace(static_cast<unsigned char>(input[j]))) {
            ++j;
        }
        Chord c;
        if (!parse_chord(input.substr(i, j - i), c, err)) return false;
        out.push_back(std::move(c));
        i = j;
    }
    if (out.empty()) {
        err = "empty key sequence";
        return false;
    }
    return true;
}

int clamp_hold_ms(int hold_ms) {
    if (hold_ms < 0) return 0;
    if (hold_ms > 1000) return 1000;
    return hold_ms;
}

std::string input_send_event_json(const Chord& chord, bool down) {
    std::vector<std::string> qcodes = chord_qcodes(chord);
    if (!down) std::reverse(qcodes.begin(), qcodes.end());
    return enqueue_events_json(qcodes, down);
}

std::vector<std::string> press_release_json(const Chord& chord) {
    return {input_send_event_json(chord, true), input_send_event_json(chord, false)};
}

std::string send_key_json(const Chord& chord, int hold_ms) {
    return send_key_qcodes_json(chord_qcodes(chord), hold_ms);
}

std::string send_key_qcodes_json(const std::vector<std::string>& qcodes, int hold_ms) {
    JsonWriter w;
    w.begin_object();
    w.kv("execute", "send-key");
    w.key("arguments").begin_object();
    w.key("keys").begin_array();
    for (const auto& q : qcodes) {
        w.begin_object().kv("type", "qcode").kv("data", q).end_object();
    }
    w.end_array();
    int hold = clamp_hold_ms(hold_ms);
    if (hold > 0) w.kv("hold-time", hold);
    w.end_object();
    w.end_object();
    return w.take();
}

std::string hmp_sendkey(const Chord& chord, std::optional<int> hold_ms) {
    std::vector<std::string> names;
    unsigned m = chord.mods;
    if (m & kCtrl) names.emplace_back("ctrl");
    if (m & kAlt) names.emplace_back("alt");
    if (m & kShift) names.emplace_back("shift");
    if (m & kMeta) names.emplace_back("meta_l");
    if (m & kAltGr) names.emplace_back("alt_r");
    names.push_back(chord.key);
    std::string out = "sendkey ";
    for (size_t i = 0; i < names.size(); ++i) {
        if (i) out.push_back('-');
        out += names[i];
    }
    if (hold_ms) {
        out.push_back(' ');
        out += std::to_string(clamp_hold_ms(*hold_ms));
    }
    return out;
}

std::vector<Stroke> type_text_us(std::string_view text, int hold_ms,
                                 std::vector<std::string>& untypable) {
    untypable.clear();
    std::vector<Stroke> strokes;
    strokes.reserve(text.size());
    int hold = clamp_hold_ms(hold_ms);
    for (size_t i = 0; i < text.size(); ++i) {
        unsigned char c = static_cast<unsigned char>(text[i]);
        if (c == '\r') {
            if (i + 1 < text.size() && text[i + 1] == '\n') ++i;
            strokes.push_back(Stroke{0, "ret", hold});
            continue;
        }
        if (c == '\n') {
            strokes.push_back(Stroke{0, "ret", hold});
            continue;
        }
        if (c == '\t') {
            strokes.push_back(Stroke{0, "tab", hold});
            continue;
        }
        if (c < 0x80) {
            unsigned mods = 0;
            std::string key;
            std::string err;
            if (single_char_chord(static_cast<char>(c), mods, key, err)) {
                strokes.push_back(Stroke{mods, key, hold});
            } else {
                untypable.emplace_back(1, static_cast<char>(c));
            }
            continue;
        }
        // Collect a UTF-8 sequence for a human-readable untypable token.
        size_t len = 1;
        if ((c & 0xE0) == 0xC0) len = 2;
        else if ((c & 0xF0) == 0xE0) len = 3;
        else if ((c & 0xF8) == 0xF0) len = 4;
        if (i + len > text.size()) len = 1;
        untypable.emplace_back(text.substr(i, len));
        i += len - 1;
    }
    return strokes;
}

const std::vector<std::string>& all_qcodes() {
    static const std::vector<std::string> v = [] {
        std::vector<std::string> out;
        for (const char* name : kQCodes) out.emplace_back(name);
        return out;
    }();
    return v;
}

} // namespace hayate::kbd
