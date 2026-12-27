#include "json.hpp"
#include "keyboard.hpp"

#include <cstdio>
#include <string>
#include <vector>

using namespace hayate;
using namespace hayate::kbd;

static int g_failures = 0;
#define CHECK(cond) do { if (!(cond)) { std::fprintf(stderr, "FAIL %s:%d: %s\n", __FILE__, __LINE__, #cond); ++g_failures; } } while (0)
#define CHECK_EQ(a, b) do { auto _a = (a); auto _b = (b); if (!(_a == _b)) { std::fprintf(stderr, "FAIL %s:%d: %s == %s\n", __FILE__, __LINE__, #a, #b); ++g_failures; } } while (0)

static Chord must_parse(const std::string& text) {
    Chord c;
    std::string err;
    bool ok = parse_chord(text, c, err);
    if (!ok) std::fprintf(stderr, "parse_chord(%s) failed: %s\n", text.c_str(), err.c_str());
    CHECK(ok);
    return c;
}

static void expect_reject(const std::string& text) {
    Chord c;
    std::string err;
    bool ok = parse_chord(text, c, err);
    CHECK(!ok);
    CHECK(!err.empty());
}

static void test_aliases_and_codes() {
    CHECK_EQ(all_qcodes().size(), size_t(162));
    CHECK(is_qcode("ret"));
    CHECK(is_qcode("kp_enter"));
    CHECK(is_qcode("meta_l"));
    CHECK(!is_qcode("enter"));
    CHECK_EQ(*canonical_key("ENTER"), std::string("ret"));
    CHECK_EQ(*canonical_key("Return"), std::string("ret"));
    CHECK_EQ(*canonical_key("Escape"), std::string("esc"));
    CHECK_EQ(*canonical_key("space"), std::string("spc"));
    CHECK_EQ(*canonical_key("del"), std::string("delete"));
    CHECK_EQ(*canonical_key("ins"), std::string("insert"));
    CHECK_EQ(*canonical_key("page_up"), std::string("pgup"));
    CHECK_EQ(*canonical_key("PageDown"), std::string("pgdn"));
    CHECK_EQ(*canonical_key("option"), std::string("alt"));
    CHECK_EQ(*canonical_key("option_r"), std::string("alt_r"));
    CHECK_EQ(*canonical_key("altgr"), std::string("alt_r"));
    CHECK_EQ(*canonical_key("cmd"), std::string("meta_l"));
    CHECK_EQ(*canonical_key("kp_plus"), std::string("kp_add"));
    CHECK_EQ(*canonical_key("G"), std::string("g"));
    CHECK_EQ(*canonical_key("7"), std::string("7"));
    CHECK_EQ(*canonical_key("!"), std::string("1"));
    CHECK_EQ(*canonical_key("+"), std::string("="));
    CHECK_EQ(*canonical_key("_"), std::string("minus"));
    CHECK_EQ(*canonical_key("?"), std::string("slash"));
    CHECK(!canonical_key("nonsense-key").has_value());
    CHECK(!canonical_key("").has_value());
    CHECK_EQ(trim("  hi \t"), std::string_view("hi"));

    CHECK(modifier_bit("shift").value() == kShift);
    CHECK(modifier_bit("Ctrl").value() == kCtrl);
    CHECK(modifier_bit("option").value() == kAlt);
    CHECK(modifier_bit("cmd").value() == kMeta);
    CHECK(modifier_bit("altgr").value() == kAltGr);
    CHECK(!modifier_bit("a").has_value());
}

static void test_parse_chords() {
    Chord c = must_parse("ctrl-alt-delete");
    CHECK_EQ(c.mods, kCtrl | kAlt);
    CHECK_EQ(c.key, std::string("delete"));
    CHECK_EQ(format_chord(c), std::string("ctrl-alt-delete"));

    c = must_parse("shift+1");
    CHECK_EQ(c.mods, kShift);
    CHECK_EQ(c.key, std::string("1"));

    c = must_parse("A");
    CHECK_EQ(c.mods, kShift);
    CHECK_EQ(c.key, std::string("a"));

    c = must_parse("!");
    CHECK_EQ(c.mods, kShift);
    CHECK_EQ(c.key, std::string("1"));

    c = must_parse("?");
    CHECK_EQ(c.mods, kShift);
    CHECK_EQ(c.key, std::string("slash"));

    c = must_parse(" ");
    CHECK_EQ(c.mods, 0u);
    CHECK_EQ(c.key, std::string("spc"));

    c = must_parse("ctrl++");
    CHECK_EQ(c.mods, kCtrl | kShift);
    CHECK_EQ(c.key, std::string("equal"));

    c = must_parse("+");
    CHECK_EQ(c.mods, kShift);
    CHECK_EQ(c.key, std::string("equal"));

    c = must_parse("++");
    CHECK_EQ(c.mods, kShift);
    CHECK_EQ(c.key, std::string("equal"));

    c = must_parse("Ctrl+Shift+Plus");
    CHECK_EQ(c.mods, kCtrl | kShift);
    CHECK_EQ(c.key, std::string("="));

    c = must_parse("altgr+e");
    CHECK_EQ(c.mods, kAltGr);
    CHECK_EQ(c.key, std::string("e"));

    c = must_parse("option_r+a");
    CHECK_EQ(c.mods, kAltGr);
    CHECK_EQ(c.key, std::string("a"));

    c = must_parse("cmd+q");
    CHECK_EQ(c.mods, kMeta);
    CHECK_EQ(c.key, std::string("q"));

    c = must_parse("super+space");
    CHECK_EQ(c.mods, kMeta);
    CHECK_EQ(c.key, std::string("spc"));

    c = must_parse("enter");
    CHECK_EQ(c.mods, 0u);
    CHECK_EQ(c.key, std::string("ret"));

    expect_reject("");
    expect_reject("   ");
    expect_reject("ctrl");
    expect_reject("ctrl+alt");
    expect_reject("shift+");
    expect_reject("ctrl+bogus");
    expect_reject("a+b");
    expect_reject("ctrl+shift+notakey");

    auto q = chord_qcodes(must_parse("ctrl-alt-shift-cmd-altgr+delete"));
    std::vector<std::string> expected = {"ctrl", "alt", "shift", "meta_l", "alt_r", "delete"};
    CHECK(q == expected);

    auto plain = chord_qcodes(must_parse("F12"));
    std::vector<std::string> f12 = {"f12"};
    CHECK(plain == f12);
}

static void test_sequences() {
    std::vector<Chord> chords;
    std::string err;
    CHECK(parse_sequence("ctrl+c, cmd+v   shift+1", chords, err));
    CHECK_EQ(chords.size(), size_t(3));
    CHECK_EQ(format_chord(chords[0]), std::string("ctrl-c"));
    CHECK_EQ(format_chord(chords[1]), std::string("meta_l-v"));
    CHECK_EQ(format_chord(chords[2]), std::string("shift-1"));

    CHECK(!parse_sequence("  ,  ", chords, err));
    CHECK(!chords.empty() || chords.empty()); // state is unspecified on failure
    CHECK(!parse_sequence("ctrl+bogus", chords, err));
}

static void test_json_commands() {
    Chord c = must_parse("ctrl+alt+delete");

    std::string no_hold = send_key_json(c, 0);
    JsonValue v = json_parse(no_hold);
    CHECK_EQ(v.at("execute").as_string(), std::string("send-key"));
    const auto& keys = v.at("arguments").at("keys").as_array();
    CHECK_EQ(keys.size(), size_t(3));
    CHECK_EQ(keys[0].at("type").as_string(), std::string("qcode"));
    CHECK_EQ(keys[0].at("data").as_string(), std::string("ctrl"));
    CHECK_EQ(keys[2].at("data").as_string(), std::string("delete"));
    CHECK(v.at("arguments").find("hold-time") == nullptr);

    std::string with_hold = send_key_json(c, 40);
    JsonValue hv = json_parse(with_hold);
    CHECK_EQ(hv.at("arguments").at("hold-time").as_int(), int64_t(40));

    std::string clamped = send_key_json(c, 9999);
    JsonValue cv = json_parse(clamped);
    CHECK_EQ(cv.at("arguments").at("hold-time").as_int(), int64_t(1000));
    CHECK_EQ(clamp_hold_ms(-5), 0);
    CHECK_EQ(clamp_hold_ms(12), 12);
    CHECK_EQ(clamp_hold_ms(1500), 1000);

    std::vector<std::string> bare = {"shift", "h"};
    JsonValue bv = json_parse(send_key_qcodes_json(bare, 12));
    CHECK_EQ(bv.at("arguments").at("keys").as_array().size(), size_t(2));
    CHECK_EQ(bv.at("arguments").at("hold-time").as_int(), int64_t(12));

    JsonValue down = json_parse(input_send_event_json(c, true));
    CHECK_EQ(down.at("execute").as_string(), std::string("input-send-event"));
    const auto& dev = down.at("arguments").at("events").as_array();
    CHECK_EQ(dev.size(), size_t(3));
    CHECK_EQ(dev[0].at("type").as_string(), std::string("key"));
    CHECK(dev[0].at("data").at("down").as_bool());
    CHECK_EQ(dev[0].at("data").at("key").at("data").as_string(), std::string("ctrl"));
    CHECK_EQ(dev[2].at("data").at("key").at("data").as_string(), std::string("delete"));

    JsonValue up = json_parse(input_send_event_json(c, false));
    const auto& uev = up.at("arguments").at("events").as_array();
    CHECK_EQ(uev.size(), size_t(3));
    CHECK(!uev[0].at("data").at("down").as_bool());
    CHECK_EQ(uev[0].at("data").at("key").at("data").as_string(), std::string("delete"));
    CHECK_EQ(uev[2].at("data").at("key").at("data").as_string(), std::string("ctrl"));

    auto pair = press_release_json(c);
    CHECK_EQ(pair.size(), size_t(2));
    CHECK_EQ(json_parse(pair[0]).at("arguments").at("events").as_array()[0].at("data").at("down").as_bool(), true);
    CHECK_EQ(json_parse(pair[1]).at("arguments").at("events").as_array()[0].at("data").at("down").as_bool(), false);
}

static void test_hmp() {
    CHECK_EQ(hmp_sendkey(must_parse("ctrl-alt-delete"), std::nullopt),
             std::string("sendkey ctrl-alt-delete"));
    CHECK_EQ(hmp_sendkey(must_parse("cmd+shift+4"), 12),
             std::string("sendkey shift-meta_l-4 12"));
    CHECK_EQ(hmp_sendkey(must_parse("altgr+e"), 5000),
             std::string("sendkey alt_r-e 1000"));
}

static void test_type_text() {
    std::vector<std::string> untypable;
    auto strokes = type_text_us("Hi!\n\t", 12, untypable);
    CHECK(untypable.empty());
    CHECK_EQ(strokes.size(), size_t(5));
    CHECK_EQ(strokes[0].mods, kShift);
    CHECK_EQ(strokes[0].key, std::string("h"));
    CHECK_EQ(strokes[1].mods, 0u);
    CHECK_EQ(strokes[1].key, std::string("i"));
    CHECK_EQ(strokes[2].mods, kShift);
    CHECK_EQ(strokes[2].key, std::string("1"));
    CHECK_EQ(strokes[3].key, std::string("ret"));
    CHECK_EQ(strokes[4].key, std::string("tab"));
    CHECK_EQ(strokes[0].hold_ms, 12);

    auto folded = type_text_us("a\r\nb\rc", 40, untypable);
    CHECK(untypable.empty());
    CHECK_EQ(folded.size(), size_t(5));
    CHECK_EQ(folded[1].key, std::string("ret"));
    CHECK_EQ(folded[2].key, std::string("b"));
    CHECK_EQ(folded[3].key, std::string("ret"));
    CHECK_EQ(folded[4].key, std::string("c"));
    CHECK_EQ(folded[0].hold_ms, 40);

    auto plain = type_text_us("a*b-c=d?", 10, untypable);
    CHECK(untypable.empty());
    CHECK_EQ(plain.size(), size_t(8));
    CHECK_EQ(plain[1].mods, 0u);
    CHECK_EQ(plain[1].key, std::string("asterisk"));
    CHECK_EQ(plain[7].mods, kShift);
    CHECK_EQ(plain[7].key, std::string("slash"));

    auto cyr = type_text_us("привет😀", 12, untypable);
    CHECK(cyr.empty());
    CHECK_EQ(untypable.size(), size_t(7));
    CHECK_EQ(untypable[0], std::string("п"));
    CHECK_EQ(untypable[6], std::string("😀"));
}

int main() {
    test_aliases_and_codes();
    test_parse_chords();
    test_sequences();
    test_json_commands();
    test_hmp();
    test_type_text();
    if (g_failures) {
        std::fprintf(stderr, "%d keyboard test(s) failed\n", g_failures);
        return 1;
    }
    std::printf("all keyboard tests passed\n");
    return 0;
}
