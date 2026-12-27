# wsm-linux Keyboard Guide

wsm-linux treats keyboard input as a first-class subsystem rather than a string
bolted onto QMP. This document describes every layer: the generated layout
database, the Rust `hayate-input` crate, the `wsm-linux keys` command family, the
C++ engine helpers, and how input reaches a running macOS guest.

## 1. Why a keyboard subsystem?

QEMU's `send-key` accepts a list of *qcodes* (physical key positions) and an
optional `hold-time`. It deliberately does **not** accept text, characters or
modifier names such as `cmd`. A naive `send-key` wrapper therefore fails in
predictable ways:

- `cmd+q` becomes the invalid qcode `cmd` instead of `meta_l` + `q`.
- `!` is not a qcode; it is `shift` + `1` on a US layout.
- Cyrillic `ж` cannot be expressed as a US qcode at all; the guest layout
  maps `;` to `ж`, or the VNC layer needs an explicit keysym.
- Typing a sentence with a single `send-key` call produces bursts that the
  guest drops or reorders because all keys are held simultaneously.

`hayate-input` solves these by keeping a real layout database (the same
keymap data QEMU ships), translating characters and names to physical
strokes, and emitting one paced `send-key` (or press/release pair) per stroke.

## 2. Layout catalog

All 34 layouts installed with QEMU's keymap collection are embedded in the
crate at compile time:

| id | layout name | notes |
|----|-------------|-------|
| `ar` | Arabic | right-to-left text, digits unshifted |
| `be` | Belgian | AZERTY |
| `bepo` | BEPO | French ergonomic layout |
| `cz` | Czech | QWERTZ with accented rows |
| `da` | Danish | |
| `de` | German | QWERTZ, umlauts |
| `de-ch` | Swiss German | |
| `en-gb` | UK English | `£`, different shifted digits |
| `en-us` | US English | default fallback layout |
| `es` | Spanish | `ñ`, inverted punctuation |
| `et` | Estonian | |
| `fi` | Finnish | |
| `fo` | Faroese | |
| `fr` | French | AZERTY |
| `fr-be` | Belgian French | |
| `fr-ca` | Canadian French | |
| `fr-ch` | Swiss French | |
| `hr` | Croatian | |
| `hu` | Hungarian | QWERTZ |
| `is` | Icelandic | |
| `it` | Italian | |
| `ja` | Japanese | kana keysyms |
| `lt` | Lithuanian | |
| `lv` | Latvian | |
| `mk` | Macedonian | Cyrillic |
| `nl` | Dutch | |
| `no` | Norwegian | |
| `pl` | Polish | |
| `pt` | Portuguese | |
| `pt-br` | Brazilian Portuguese | |
| `ru` | Russian | Cyrillic windows layout |
| `sl` | Slovenian | |
| `sv` | Swedish | |
| `th` | Thai | |

Each layout is parsed once into a `Keymap` containing `(keysym, evdev,
modifiers, qcode)` entries. Only the minimum modifiers needed to reach a
keysym are stored: `shift` and `altgr`. Lock flags such as `numlock` and
`capslock` are ignored because QMP sends explicit modifier strokes.

### Locale resolution

`resolve_layout_id()` accepts several spellings and locale formats:

- Exact id, e.g. `en-us`, `fr-ca`, `pt-br`.
- Common aliases: `us` → `en-us`, `uk` / `gb` → `en-gb`,
  `ru_RU.UTF-8` → `ru`, `se` → `sv`, `dk` → `da`, `jp` / `ja_JP` → `ja`.
- Environment form `lang_TERRITORY[.encoding][@modifier]`; the territory is
  matched case-insensitively where a `lang-TERRITORY` layout exists.
- Encoding suffixes (`.UTF-8`, `.utf8`) and `@euro` style modifiers are
  stripped before matching.

`detect_layout()` inspects, in order: `LC_ALL`, `LC_MESSAGES`, `LANG`,
`/etc/vconsole.conf` (`KEYMAP=`), and `/etc/default/keyboard`
(`XKBLAYOUT=`). When nothing matches it returns `en-us`.

Example:

```sh
$ LANG=ru_RU.UTF-8 wsm-linux keys detect
detected layout: ru (Russian)
effective layout: ru
```

With `--json`:

```json
{
  "detected": "ru",
  "effective": "ru",
  "locale": "ru_RU.UTF-8",
  "title": "Russian"
}
```

### Resolution priority in commands

Every `wsm-linux keys` command resolves its layout in this order:

1. `--layout <id>` on the command line (validated).
2. `keymap` in the VM configuration file, if present.
3. `detect_layout()` from the environment.
4. `en-us` fallback.

`plan_text()` additionally lifts modifiers onto the layout row when a
keysym is available directly (for example `Shift+2` on `en-gb` produces `"`).
Characters that a layout lacks fall back to `en-us` while recording a
fallback count, and characters absent from both are reported as untypable.

## 3. Chord syntax

A chord is a set of modifiers followed by exactly one non-modifier key.
wsm-linux accepts three equivalent separators: `-` (canonical), `+`, and any
mix of the two.

```
ctrl-alt-delete
ctrl+alt+delete
Shift+1
cmd+q
option_r+e
ctrl-alt-shift-cmd-altgr+delete
```

### Modifier names

| canonical | accepted spellings | QMP qcodes | bit |
|-----------|--------------------|------------|-----|
| `ctrl` | `ctrl`, `control`, `ctl`, `lctrl`, `leftctrl`, `left_ctrl` | `ctrl` | 0x02 |
| `alt` | `alt`, `opt`, `option`, `lalt`, `leftalt`, `left_alt` | `alt` | 0x04 |
| `shift` | `shift`, `shft`, `lshift`, `leftshift`, `left_shift` | `shift` | 0x01 |
| `meta` | `meta`, `meta_l`, `super`, `win`, `windows`, `cmd`, `command`, `logo`, `lmeta` | `meta_l` | 0x08 |
| `altgr` | `altgr`, `alt_gr`, `alt_r`, `ralt`, `option_r`, `rightalt` | `alt_r` | 0x10 |

Single-letter modifier abbreviations (`c`, `a`, `s`, `m`) are intentionally
**not** accepted: `cmd+a` should mean Command plus the letter A, not a chain
of ambiguous modifiers. Duplicate modifiers are harmless
(`ctrl+ctrl+c` == `ctrl+c`).

A chord consisting only of modifiers (`ctrl`, `ctrl+alt`) is rejected with
`chord needs a non-modifier key`. Likewise an unknown leading token such as
`foo+a` fails with `unknown modifier 'foo'`.

### Key names and aliases

Canonical forms follow QEMU's `QKeyCode` enum. Friendly aliases map onto
them:

| user writes | canonical qcode |
|-------------|-----------------|
| `enter`, `return` | `ret` |
| `escape` | `esc` |
| `space`, `spacebar` | `spc` |
| `del` | `delete` |
| `ins` | `insert` |
| `pageup`, `page_up`, `prior` | `pgup` |
| `pagedown`, `page_down`, `next` | `pgdn` |
| `capslock` | `caps_lock` |
| `numlock` | `num_lock` |
| `scrolllock` | `scroll_lock` |
| `printscreen`, `prtsc` | `print` |
| `kp_plus` | `kp_add` |
| `kp_minus` | `kp_subtract` |
| `kp_equal` | `kp_equals` |
| `volume_up` | `volumeup` |
| `volume_down` | `volumedown` |
| `audio_play` | `audioplay` |
| `katakana_hiragana` | `katakanahiragana` |

Key names are case-insensitive: `F12`, `f12` and `Cmd+Q` all parse. A single
letter or digit is always the corresponding plain qcode (`a`–`z`, `0`–`9`).

### Single characters

When a one-character token is used as the final key, the US layout mapping
is applied automatically:

| character | chord |
|-----------|-------|
| `a`–`z` | plain qcode |
| `A`–`Z` | `shift` + lower-case qcode |
| `0`–`9` | plain digit qcode |
| `! @ # $ % ^ & ( )` | `shift` + `1 2 3 4 5 6 7 9 0` |
| `_` | `shift` + `minus` |
| `+` | `shift` + `equal` |
| `{ }` | `shift` + `bracket_left` / `bracket_right` |
| `\|` | `shift` + `backslash` |
| `: "` | `shift` + `semicolon` / `apostrophe` |
| `< >` | `shift` + `comma` / `dot` |
| `?` | `shift` + `slash` |
| `~` | `shift` + `grave_accent` |
| `- = [ ] ; ' \` \ , . /` | their plain qcodes |
| `*` | `asterisk` (no shift) |
| space, tab, newline | `spc`, `tab`, `ret` |

Writing a literal plus sign is easy: use `++` or `+` alone, or `ctrl++` for
Control-plus. A trailing single plus (`ctrl+`) is a syntax error because it
is almost always a typo.

### Canonical rendering

`format_chord()` emits modifiers in the fixed order
`ctrl`, `alt`, `shift`, `meta_l`, `alt_r`, then the key, joined with `-`.
`ctrl-alt-delete` stays `ctrl-alt-delete`; `cmd+shift+4` becomes
`shift-meta_l-4` in QMP order and `sendkey shift-meta_l-4` in HMP.

## 4. Typing text

`wsm-linux keys type "Hello!"` builds a `TypePlan`: one `KeyChord` per input
character. Newlines (`\n`, `\r`, and `\r\n` folded into a single stroke) emit
`ret`; tabs emit `tab`. Everything else is looked up in the layout's
character map.

```sh
$ wsm-linux keys type 'Hi!'
layout en-us · 3 strokes
  1  shift+h        shift,h
  2  i              i
  3  shift+1        shift,1
```

For Russian, the `ru` layout knows Cyrillic keysyms:

```sh
$ wsm-linux keys type 'Привет' --layout ru
layout ru · 6 strokes
  1  shift+п  ...
  ...
```

Emoji or characters the layout and its fallback cannot produce are listed:

```sh
$ wsm-linux keys type 'hi 😀' --layout en-us
...
untypable: 😀 (at index 3)
```

Exit status is `1` when any character is untypable, even in dry-run mode.
When `--vm <name>` is given, wsm-linux refuses to send a partial string unless
the plan is complete.

### Pacing

`send-key` holds every listed key simultaneously. For combinations that is
exactly what we want, but for text it causes rollover and dropped keys. Each
stroke is therefore sent as its own `send-key` command with:

- `--hold-ms` (default 12 ms, clamped to 0..1000),
- `--timeout-ms` per QMP command (default 5000).

Control characters are never typed implicitly; use explicit chords or
`wsm-linux keys send`.

## 5. Command reference

### `wsm-linux keys layouts`

List all embedded layouts. With `--json`, prints an array of layout ids and
titles.

### `wsm-linux keys show --layout <id> [--keysyms] [--limit N]`

Show layout metadata and a preview of its mapped characters. `--keysyms`
switches the preview to `(keysym, chord)` pairs. `--limit` caps the number of
rows (default 64).

### `wsm-linux keys detect`

Print detected and effective layouts. The detected id comes from the locale
chain; the effective id is validated against the catalog.

### `wsm-linux keys type <TEXT> [--layout <id>] [--hold-ms N] [--vm NAME]`

Plan how `<TEXT>` would be typed. With `--vm`, send the plan through QMP. If
`--vm` is omitted the command is a dry-run plan. `--json` returns:

```json
{
  "layout": "en-us",
  "input_chars": 3,
  "strokes_total": 3,
  "fallback_count": 0,
  "complete": true,
  "strokes": [
    {"chord": "shift+h", "qcodes": ["shift", "h"], "hold_ms": 12},
    {"chord": "i", "qcodes": ["i"], "hold_ms": 12},
    {"chord": "shift+1", "qcodes": ["shift", "1"], "hold_ms": 12}
  ],
  "untypable": []
}
```

### `wsm-linux keys send <SEQUENCE> [--vm NAME] [--hold-ms N]`

Parse a comma/space separated chord sequence such as
`"cmd+space, cmd+shift+3"` and send it. Dry-run prints the canonical chords,
their HMP form, and the QMP JSON that would be sent.

### `wsm-linux keys keysym <KEYSYM>... [--layout <id>] [--vm NAME]`

Resolve X11 keysyms (`XK_BackSpace`, `0xff1b`, `U20BD`, `EuroSign`, `ru`
Cyrillic names) to chords. Useful for VNC clients and automation that speak
keysyms rather than qcodes. Unknown keysyms are reported and cause exit
status 1.

### `wsm-linux keys shortcuts [QUERY] [--tui]`

Search a curated macOS shortcut reference (48 entries across System, Finder,
Editing, Windows and Terminal). `--tui` prints the keybindings for the
wsm-linux TUI instead.

## 6. QMP wire format

For one chord, the canonical QMP command is:

```json
{
  "execute": "send-key",
  "arguments": {
    "keys": [
      {"type": "qcode", "data": "ctrl"},
      {"type": "qcode", "data": "alt"},
      {"type": "qcode", "data": "delete"}
    ],
    "hold-time": 40
  }
}
```

`hold-time` is omitted when it is zero, matching QEMU's default. Values above
1000 are clamped; negative values clamp to 0.

For applications that need explicit key-down / key-up pairs (long holds,
games, modifier state kept across several events), wsm-linux also builds
`input-send-event` commands:

```json
{
  "execute": "input-send-event",
  "arguments": {
    "events": [
      {"type": "key", "data": {"down": true, "key": {"type": "qcode", "data": "ctrl"}}},
      {"type": "key", "data": {"down": true, "key": {"type": "qcode", "data": "q"}}}
    ]
  }
}
```

The release command reverses the event order: the main key goes up first,
then modifiers in reverse. This avoids stuck-modifier bugs when the guest
stops reading momentarily.

### HMP form

`hmp_sendkey()` produces `sendkey ctrl-alt-delete` or
`sendkey ctrl-alt-delete 12`. It is used for diagnostics and for comparison
with QEMU's monitor documentation.

### Engine CLI

The engine exposes the keyboard helpers directly:

```sh
hayate-engine qmp --socket <qmp.sock> send-key --keys shift,h --hold-ms 12
```

`--hold-ms` must be 0..1000 and is validated by the CLI. The JSON reply
includes `"hold_ms"` when a hold was supplied. `wsm-linux qmp Key --keys ...`
remains available through the Rust wrapper for raw qcode injection.

## 7. VNC keysym translation

VNC clients send X11 keysyms, not qcodes. `keysym_to_chord()` resolves a
keysym in three stages:

1. Direct special keys (`XK_Return`, `XK_Tab`, arrows, function keys,
   keypad keys, `XK_Print`, ...) map straight to a qcode.
2. If the layout has a row whose keysym matches, that row's chord is used
   (including `shift` / `altgr` from the keymap flags).
3. Otherwise the keysym is converted to a Unicode scalar via
   `keysym::to_char()` (Latin-1, `0x01000000 | codepoint`, and legacy
   Cyrillic/Greek/Hebrew/EuroSign entries) and looked up in the layout's
   character map.

The reverse direction, `qcode_to_keysym()` and
`chord_to_keysyms()`, is useful for echoing what would be sent. Layout-aware
translation means a Russian keymap turns `XK_Cyrillic_ve` into the physical
`d` qcode without hard-coding layout tables per language.

## 8. The `hayate-input` Rust API

```rust
use hayate_input::{plan_text, KeyChord, KeySequence, LayoutDb, QKeyCode};

let layout = LayoutDb::global().require("en-us")?;
let chord: KeyChord = "cmd+shift+4".parse()?;
assert_eq!(chord.to_qcodes()[0].as_str(), "meta_l");
assert_eq!(chord.to_hmp(), "shift-meta_l-4");

let seq: KeySequence = "ctrl+c, cmd+v".parse()?;
assert_eq!(seq.len(), 2);

let plan = plan_text("Привет", "ru")?;
assert!(plan.is_complete());
assert_eq!(plan.strokes.len(), 6);

let key = QKeyCode::parse("enter")?;
assert_eq!(key.as_str(), "ret");
assert_eq!(key.evdev(), Some(28));
```

Module map:

- `modifiers` — modifier bitflags, parsing, qcode and keysym expansion.
- `qcode` — QKeyCode newtype validated against 162 known qcodes, evdev map,
  modifier classification.
- `keysym` — 2,114 X11 keysyms as compile-time constants plus parsing,
  Unicode conversion and lookup tables.
- `keymap` — layout parsing, `LayoutDb`, locale detection and aliases.
- `chord` — `KeyChord`, `KeySequence`, character-to-chord conversion.
- `type_text` — `TypePlan`, text planning with fallback accounting.
- `vnc` — keysym ↔ chord translation.
- `qmp` — JSON builders for `send-key`, `input-send-event`, HMP strings.
- `shortcuts` — macOS shortcut catalog and TUI key reference.
- `keymap_data`, `keysym_table`, `keysym_consts` — generated tables.

### QMP builders

```rust
use hayate_input::qmp::{send_key_command, type_plan_commands};

let cmd = send_key_command(&"ctrl+alt+delete".parse()?, Some(40));
assert_eq!(cmd["execute"], "send-key");

let cmds = type_plan_commands(&plan_text("Hi!", "en-us")?, 12);
assert_eq!(cmds.len(), 3);
```

All builders return `serde_json::Value`, so they can be sent through
`hayate_proto::qmp::call` or serialized for scripts.

## 9. Engine C++ helpers

`engine/src/keyboard.{hpp,cpp}` mirrors the chord, JSON and HMP logic without
depending on Rust:

- `parse_chord`, `format_chord`, `parse_sequence`
- `chord_qcodes`, `clamp_hold_ms`
- `input_send_event_json`, `press_release_json`
- `send_key_json`, `send_key_qcodes_json`
- `hmp_sendkey`
- `type_text_us`
- `all_qcodes`, `is_qcode`, `canonical_key`, `modifier_bit`

The canonical qcode list lives in `engine/src/qcodes.inc`, generated from the
same tab-separated data as the Rust crate. `QmpClient::send_key_with_hold()`
uses these builders, and `hayate-engine qmp send-key --hold-ms` exposes them
to shell scripts.

Run the C++ tests with:

```sh
cmake -S engine -B engine/build -DHAYATE_NATIVE=OFF
cmake --build engine/build
./engine/build/hayate-keyboard-tests
./engine/build/hayate-engine-tests
```

## 10. Regenerating data

Keyboard data is generated, never hand-edited:

1. `scripts/gen-keyboard-data.py` reads QEMU keymaps from
   `/usr/share/qemu/keymaps`, X11 keysyms from `/usr/include/X11/keysymdef.h`
   (or a fetched copy), and QEMU's QKeyCode list, producing
   `crates/hayate-input/data/{keymaps/*.map,keysyms.tsv,qcodes.tsv}`.
2. `scripts/gen-rust-data.py` converts those files into
   `keymap_data.rs`, `keysym_table.rs`, `keysym_consts.rs`, and `layouts.rs`.
3. `engine/src/qcodes.inc` is derived from `qcodes.tsv`.

After regenerating, run `cargo test -p hayate-input`, `cargo test -p
hayate-cli keys`, and the engine tests.

## 11. TUI keyboard coverage

The `hayate-tui` interface is fully driveable without a mouse. Global keys:

| key | action |
|-----|--------|
| `1`..`6` | jump to VMs / Monitor / Events / Logs / Share / Help |
| `Tab` / `Shift-Tab` | next / previous tab |
| `?` | toggle Help |
| `:` | command palette |
| `/` | search |
| `f` | cycle status filter (all / running / stopped / problems) |
| `o` | cycle sort (name / status / memory) |
| `Space` | pause or resume auto-refresh |
| `r` | refresh now |
| `q` / `Ctrl-C` | quit (from any non-input context) |
| `Esc` | cancel overlay, clear search, or leave Help |

On the VMs tab, `j`/`k` or arrows move, `g`/`G` or Home/End jump, PageUp and
PageDown move ten rows, `Enter` or `s` starts, `x` sends SIGTERM, `K` opens a
SIGKILL confirmation, `d` opens a delete confirmation, `c` clones the VM with
a prefilled name, `v` opens the VNC viewer, `p` opens SSH, and `l` jumps to
the serial log. See [TUI.md](TUI.md) for the full reference.

## 12. Troubleshooting

**`unknown key 'cmd'`** — `cmd` is only recognised as a modifier position.
`cmd+q` works; `q+cmd` does not. Use canonical chord order.

**Cyrillic/emoji is untypable** — the chosen layout does not map that
character. Pass `--layout ru` or another matching layout. Emoji generally
have no keyboard keysym and must be pasted through a guest mechanism.

**Text arrives as one giant burst** — the guest is receiving a bare
`send-key` command from another tool. Use `wsm-linux keys type --vm` which
sends one paced command per stroke, or increase `--hold-ms`.

**Keys stick down** — a previous client sent `input-send-event` without a
release. Send the reverse chord or reset the VM; prefer `send-key`, which
pairs press and release atomically inside QEMU.

**Layout is wrong under sudo or a service** — environment variables changed.
Pass `--layout` explicitly or set `keymap` in the config. Services should not
rely on the invoking shell's `LANG`.

**`wsm-linux keys send` says QMP socket not found** — the VM is not running or
its QMP socket is disabled. Check `wsm-linux status <vm>` and the plan's `qmp`
field.

## 13. Design constraints

- No runtime parsing of large tables: all keysym and keymap data is compiled
  in, parsed once behind `OnceLock`.
- No locale or layout heuristics outside `layout.rs`; `detect_layout_with`
  makes the lookup testable without mutating process environment.
- One canonical chord representation everywhere; display order is stable.
- JSON builders never interpolate user text manually; `serde_json` and
  `JsonWriter` handle escaping.
- Hold times and sizes are clamped at boundaries (0..1000 ms).
- The C++ engine remains usable stand-alone; it does not link Rust.
