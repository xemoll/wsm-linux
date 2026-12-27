#!/usr/bin/env python3
"""Generate hayate-input data files from system sources.

Inputs (override with env vars):
  QEMU_KEYMAPS_DIR  /usr/share/qemu/keymaps
  X11_KEYSYMDEF     /usr/include/X11/keysymdef.h

Outputs under crates/hayate-input/data:
  keymaps/<id>.map   comment-stripped QEMU keymap tables
  keysyms.tsv        X11 keysym name -> value
  qcodes.tsv         QEMU QKeyCode -> evdev keycode (from keymap headers)

Rust tables under crates/hayate-input/src are produced by the second stage,
scripts/gen-rust-data.py, which owns layouts.rs and compiles all data files
into embedded static tables.

The QKeyCode list below mirrors QAPI enum QKeyCode (qapi/ui.json) and is
verified against the evdev annotations in the keymap headers.
"""
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CRATE = os.path.join(ROOT, "crates", "hayate-input")
KEYMAPS_SRC = os.environ.get("QEMU_KEYMAPS_DIR", "/usr/share/qemu/keymaps")
KEYSYMDEF = os.environ.get("X11_KEYSYMDEF", "/usr/include/X11/keysymdef.h")

QKEYCODES = """unmapped shift shift_r alt alt_r ctrl ctrl_r menu esc 1 2 3 4 5 6 7 8 9 0
minus equal backspace tab q w e r t y u i o p bracket_left bracket_right ret a s d f g h j k l
semicolon apostrophe grave_accent backslash z x c v b n m comma dot slash asterisk spc caps_lock
f1 f2 f3 f4 f5 f6 f7 f8 f9 f10 num_lock scroll_lock kp_divide kp_multiply kp_subtract kp_add
kp_enter kp_decimal sysrq kp_0 kp_1 kp_2 kp_3 kp_4 kp_5 kp_6 kp_7 kp_8 kp_9 less f11 f12 print
home pgup pgdn end left up down right insert delete stop again props undo front copy open paste
find cut lf help meta_l meta_r compose pause ro hiragana henkan yen muhenkan katakanahiragana
kp_comma kp_equals power sleep wake audionext audioprev audiostop audioplay audiomute volumeup
volumedown mediaselect mail calculator computer ac_home ac_back ac_forward ac_refresh ac_bookmarks
lang1 lang2 f13 f14 f15 f16 f17 f18 f19 f20 f21 f22 f23 f24""".split()


def parse_keymap(path):
    meta = {"name": "", "layout": "", "model": "", "variant": "", "options": ""}
    rows = []
    evdev_qcode = {}
    with open(path, encoding="utf-8", errors="replace") as fh:
        for raw in fh:
            line = raw.rstrip("\n")
            m = re.match(r'^#\s*(name|layout|variant|model|options)\s*:\s*"?([^"]*)"?\s*$', line)
            if m:
                meta[m.group(1)] = m.group(2).strip()
                continue
            m = re.match(r'^# evdev (\d+) \(0x[0-9a-fA-F]+\), QKeyCode "([^"]+)"', line)
            if m:
                evdev_qcode[int(m.group(1))] = m.group(2)
                continue
            if not line or line.lstrip().startswith("#"):
                continue
            rows.append(" ".join(line.split()))
    return meta, rows, evdev_qcode


def main():
    if not os.path.isdir(KEYMAPS_SRC):
        sys.exit(f"keymaps dir not found: {KEYMAPS_SRC}")
    data_dir = os.path.join(CRATE, "data")
    km_out = os.path.join(data_dir, "keymaps")
    os.makedirs(km_out, exist_ok=True)

    layouts = []
    evdev = {}
    for name in sorted(os.listdir(KEYMAPS_SRC)):
        src = os.path.join(KEYMAPS_SRC, name)
        if not os.path.isfile(src):
            continue
        meta, rows, evq = parse_keymap(src)
        if not rows:
            continue
        for code, q in evq.items():
            evdev[q] = code
        header = [
            f"# hayate-input generated keymap: {name}",
            f"# name: {meta['name'] or name}",
            f"# layout: {meta['layout'] or name}  model: {meta['model']}  variant: {meta['variant']}",
        ]
        with open(os.path.join(km_out, f"{name}.map"), "w", encoding="utf-8") as out:
            out.write("\n".join(header + rows) + "\n")
        layouts.append((name, meta.get("name") or name))

    # keysyms.tsv from X11 keysymdef.h
    keysyms = []
    if os.path.isfile(KEYSYMDEF):
        with open(KEYSYMDEF, encoding="utf-8", errors="replace") as fh:
            for line in fh:
                m = re.match(r"^#define XK_(\w+)\s+0x([0-9a-fA-F]+)(.*)$", line)
                if m:
                    um = re.search(r"/\* U\+([0-9A-Fa-f]{4,6})\b", m.group(3))
                    cp = int(um.group(1), 16) if um else (int(m.group(2), 16) if (0x20 <= int(m.group(2), 16) <= 0xff) else 0)
                    keysyms.append((m.group(1), int(m.group(2), 16), cp))
    else:
        # minimal fallback: Latin-1 direct mapping + common names
        keysyms = [(f"U{cp:04X}", 0x01000000 | cp, cp) for cp in range(0x20, 0x7F)]
    with open(os.path.join(data_dir, "keysyms.tsv"), "w", encoding="utf-8") as out:
        out.write("# name\tkeysym\tunicode\n")
        for n, v, cp in sorted(keysyms, key=lambda x: x[0]):
            out.write(f"{n}\t{v}\t{cp}\n")

    # qcodes.tsv
    known = set(QKEYCODES)
    with open(os.path.join(data_dir, "qcodes.tsv"), "w", encoding="utf-8") as out:
        out.write("# qcode\tevdev\tflags\n")
        for q in QKEYCODES:
            flags = ""
            if q in ("shift", "shift_r"):
                flags = "modifier,shift"
            elif q in ("alt", "alt_r"):
                flags = "modifier,alt"
            elif q in ("ctrl", "ctrl_r"):
                flags = "modifier,ctrl"
            elif q in ("meta_l", "meta_r"):
                flags = "modifier,meta"
            out.write(f"{q}\t{evdev.get(q, -1)}\t{flags}\n")

    ev_found = sum(1 for q in QKEYCODES if q in evdev)
    missing = sorted(known - set(evdev))
    print(f"layouts: {len(layouts)}; keymap rows: {sum(len(parse_keymap(os.path.join(KEYMAPS_SRC, n))[1]) for n in sorted(os.listdir(KEYMAPS_SRC)) if os.path.isfile(os.path.join(KEYMAPS_SRC, n)))}")
    print(f"keysyms: {len(keysyms)}; qcodes: {len(QKEYCODES)} ({ev_found} with evdev)")
    if missing:
        print("qcodes without keymap annotation:", " ".join(missing))


if __name__ == "__main__":
    main()
