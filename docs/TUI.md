# wsm-linux TUI

`hayate-tui` is a keyboard-driven terminal dashboard for local macOS VMs on
Linux/KVM. It refreshes VM state in the background, streams activity into
history buffers, and dispatches actions through the same `hayate` CLI or
direct engine invocation used elsewhere.

Run it with:

```sh
wsm-linux tui
# or
cargo run -p hayate-tui
```

## 1. Layout

`hayate-tui --help` and `--version` work without a terminal. The dashboard
itself requires interactive stdin and stdout: when run from a pipe or script it
exits with a clear error and points at the `hayate` CLI instead of panicking.

The layout needs at least **60×16** cells. Smaller terminals show a centered
`Terminal too small` hint with the required and current size, then redraw the
full dashboard as soon as the window grows. Resizing the terminal triggers an
automatic redraw. `SIGINT`, `SIGTERM` and `SIGHUP` (and closing the terminal
window) restore terminal attributes and leave the alternate screen cleanly; a
watchdog thread guarantees this even if the input backend is blocked on a
vanished TTY.

```
┌ wsm-linux · 3 VMs · host: jitter 92 (A) · 41 GiB free · paused ┐
│ [1 VMs] [2 Monitor] [3 Events] [4 Logs] [5 Share] [6 Help] ...  │
├───────────────────────────────┬─────────────────────────────────┤
│  VMs 3/3                      │  Details                        │
│  ● macos      running  4 vCPU │  macos · running                │
│  ◌ sonoma     starting 4 vCPU │  profile  hayate                │
│  ○ sequoia    stopped  2 vCPU │  ssh      127.0.0.1:2223        │
│                               │  ...                            │
├───────────────────────────────┴─────────────────────────────────┤
│ : palette · / search · ? help · q quit                          │
└─────────────────────────────────────────────────────────────────┘
```

The top header carries the host summary, VM count, active tab bar, paused
badge, and active search/filter/sort badges. The footer shows transient
messages for six seconds, then falls back to context-sensitive hints.

## 2. Tabs

| # | tab | purpose |
|---|-----|---------|
| 1 | VMs | VM list, details, start/stop/clone/delete/view/ssh |
| 2 | Monitor | host and selected-VM metric history, sparklines, bars |
| 3 | Events | lifecycle/event log across VMs with scope toggle |
| 4 | Logs | tail of serial, QEMU, runner or events files |
| 5 | Share | files exported to the guest, sizes and ages |
| 6 | Help | shortcut reference and keybinding guide |

`Tab` and `Shift-Tab` cycle forward and backward; digits jump directly.
Opening Help remembers the previous tab so closing Help returns there.

## 3. Global keys

These work on every tab unless a text input or modal dialog is open.

| key | action |
|-----|--------|
| `1`–`6` | jump to tab |
| `Tab` / `Shift-Tab` | cycle tabs |
| `?` | toggle Help |
| `:` | open command palette |
| `/` | open search |
| `f` | cycle filter: all → running → stopped → problems |
| `o` | cycle sort: name → status → memory |
| `Space` | pause / resume UI auto-refresh only |
| `P` / `R` | pause / resume the selected guest via QMP |
| `A` | search guest applications and create Linux launchers |
| `r` | refresh now and show a status message |
| `e` | jump to Events |
| `m` | jump to Monitor |
| `l` | jump to Logs tab, serial log of selected VM |
| `s` | start selected VM |
| `S` | ask the guest OS to shut down via ACPI |
| `x` | terminate QEMU (SIGTERM, confirmation) |
| `K` | kill selected VM (SIGKILL, confirmation) |
| `c` | clone selected VM (name prompt) |
| `d` | delete selected VM (confirmation) |
| `v` / `V` | open VNC viewer / start or resume and open the desktop |
| `p` | open SSH session |
| `q` / `Ctrl-C` | quit |
| `Esc` | close overlay, clear search, or leave Help |

While an overlay is active, global shortcuts are suppressed so typing `q`
into a clone name does not quit the application. `Ctrl-C` remains an escape
hatch except while editing text where it is ignored like other control keys.

## 4. VMs tab

### Navigation

| key | action |
|-----|--------|
| `j` / `Down` | select next VM (wraps) |
| `k` / `Up` | select previous VM (wraps) |
| `g` / `Home` | first VM |
| `G` / `End` | last VM |
| `PageDown` / `PageUp` | move one visible page of VMs |
| `Enter` or `s` | start selected VM |
| `l` | open serial log for selected VM |
| `r` | refresh now |

Selection is kept by VM name across refreshes, so background reloads do not
move the highlight. When a filter hides the highlighted VM, the cursor is
clamped to the nearest visible row.

### Details pane

The right pane shows metadata from `vm-state.json` plus plan hints parsed
from `plan.json`: profile, vCPUs, memory, SSH port, VNC address, QMP socket,
engine and QEMU PIDs, liveness, start time, exit code and signal. When a VM
is running, live metrics from `/proc/<qemu-pid>` are displayed with RSS and
CPU trends. When `plan.json` is missing, a hint explains how to boot it once
with `wsm-linux up <vm>` to create the plan.

### Starting and stopping

`s` starts the saved `plan.json` directly, without requiring a daemon. The
engine runs in its own session and appends output to `runner.log`. The TUI
checks that the expected engine and QEMU processes are running. This does
not mean that macOS has finished booting. To change the plan use `wsm-linux up`.

`P` and `R` pause and resume the guest via QMP. Pausing preserves RAM and
keeps the disk in use. `Space` only changes dashboard refresh. Use the guest's
Shut Down menu or `S` (`:shutdown`) to request shutdown via ACPI. The guest
may ask for confirmation or ignore the request. It is never forced to exit.
`x` (`:stop`) sends SIGTERM and `K` sends SIGKILL to the verified VM processes
after confirmation. Both can lose unsaved work.

### Cloning

Press `c` and edit the suggested `<name>-copy`. The source must be stopped.
While holding the VM lock, the TUI validates the plan and paths before
copying any images. It refuses ambiguous disks, linked images and unsupported
writable external drives. A single low-priority GNU `cp --reflink=auto
--sparse=always` copies local `.qcow2`, `.img`, `.raw`, `.iso` and firmware
`.fd` files to a private staging directory. On filesystems without reflinks,
allow enough space for another copy.

The clone gets its own paths, SSH port, VNC display (if enabled) and network
MAC for standard plans. Only the completed directory is published. An
existing destination is never replaced. The selection follows the clone
unless you moved to another VM while the copy was running.

### Deleting

`d` asks for confirmation, then refuses if the VM is running, removes the VM
directory recursively, and reports how many bytes were freed.

### Viewing and SSH

`v` opens `wsm-linux view <vm>` without changing the VM state. `V` (`:desktop`)
adds `--start` to start a saved plan or resume a paused VM before connecting.
`p` hands the terminal to an interactive
`wsm-linux ssh <vm>` session. Exit SSH to return to the dashboard. Set
`HAYATE_BIN` to override the CLI; otherwise the TUI looks for `wsm-linux`
next to its own executable and then on `PATH`.

### Applications

Enable Remote Login and authorize the SSH key in the guest first. Press
`A` or type `:apps` on a running VM. Type a name to filter installed apps
and system utilities. Use the arrow keys, `Enter` to open the selected app
or `F2` to export a Linux desktop shortcut. `Esc` closes the picker. A late
SSH response will not reopen it. VNC shows the guest desktop, not a
separate native window for each app.

## 5. Monitor tab

The top pane summarizes the latest host snapshot: jitter score and grade,
memory used/free with a bar, KSM status, hugepage pool, load average, transfer
file count, and a sparkline of memory-used history.

The bottom pane focuses on the selected VM: name, status, vCPU count, memory,
uptime, RSS sparkline with current MiB, CPU-percent sparkline and bar (percent
of total vCPU capacity), peak and latest core usage, sample count, and live
`/proc` details (threads, total CPU seconds, virtual size).

Samples are pushed every refresh tick (one second) with a capacity of 120
samples (two minutes of history). Host probes run every five seconds to avoid
perturbing the system they measure.

When nothing has been sampled yet (for example in tests or immediately after
startup), the panes show a short "waiting for samples" hint rather than an
empty plot.

## 6. Events tab

Events come from each VM's `events.jsonl`, one JSON object per line. wsm-linux
summarizes common fields into a compact detail column:

```
12:04:31  macos    started   ...
12:04:44  macos    running   ...
12:31:02  macos    exited    code=0
```

Colours: `started` cyan, `running` green, clean `exited` green, non-zero
exit or `crashed` red, `signal` yellow, `affinity` muted, unknown raw records
dim.

| key | action |
|-----|--------|
| `j` / `k` / arrows | scroll one line |
| `PageUp` / `PageDown` | scroll one visible page |
| `g` / `Home` | top |
| `G` / `End` | bottom |
| `a` | toggle scope: selected VM ↔ all VMs |

Search (`/`) filters events across VM, event name and detail text. New events
appear live; if the view was at the bottom it keeps following, otherwise the
scroll offset is preserved.

## 7. Logs tab

Four log kinds are available in a cycle:

| kind | file in VM directory |
|------|----------------------|
| `serial` | `serial.log` |
| `qemu` | `qemu.log` |
| `runner` | `runner.log` |
| `events` | `events.jsonl` |

| key | action |
|-----|--------|
| `j` / `k` / arrows | scroll |
| `PageUp` / `PageDown` | page |
| `g` / `G` | top / bottom |
| `]` or `t` | next log kind |
| `[` | previous log kind |

The viewer reads at most 400 tail lines and bounds reads to a 512 KiB tail
window for huge files. Lines are numbered and coloured by keywords: `error`,
`fatal`, `panic`, `failed`, `traceback` red; `warn` yellow; `ready`,
`started`, `boot` green. Switching log kind resets to follow mode; navigating
to the bottom re-enables live tail automatically.

## 8. Share tab

Share lists regular files by name, with their size and age. Use the arrows,
`j`/`k`, Home/End or PageUp/PageDown to move. The selection follows the file
name when the list changes. A missing directory appears empty. While the
folder is unchanged, the dashboard reuses its listing for up to 30 seconds.

## 9. Help tab

The built-in key reference scrolls with `j`/`k`, arrows, PageUp/PageDown and
Home/End. Press `?` or `Esc` to return to the previous tab.

## 10. Search and filtering

VMs, Events and Share keep independent queries. Press `/` to edit a query,
Enter to apply it, or Esc to cancel the edit. Outside the prompt, Esc clears
the active search. VM search matches names, status, profile and SSH port;
Events matches VM, event name and detail text; Share matches filenames.

The VMs tab shows `visible/total`. Status filters include:

- `all` — every VM.
- `running` — `running`, `starting` or `paused`.
- `stopped` — `stopped` or `unknown`.
- `problems` — `crashed` or `stale`.

Sort by name, status (running and paused first), or memory (largest first).

## 11. Input line editing

Every text prompt (search and clone) uses a shared line editor:

| key | action |
|-----|--------|
| printable character | insert at cursor |
| `Left` / `Right` | move cursor |
| `Ctrl+Left` / `Alt+Left` | previous word |
| `Ctrl+Right` / `Alt+Right` | next word |
| `Home` / `Ctrl-A` | start of line |
| `End` / `Ctrl-E` | end of line |
| `Backspace` | delete before cursor |
| `Delete` | delete under cursor |
| `Ctrl-U` | kill to start |
| `Ctrl-K` | kill to end |
| `Ctrl-W` | kill previous word |

The rendered line shows a `▏` caret at the cursor position. `Enter` submits;
`Esc` cancels and no action is performed. Global shortcuts do not fire while
typing.

## 12. Command palette

Press `:` to open the palette. Type to filter built-in commands, use
`Up`/`Down` to choose, `Tab` to complete the selected suggestion, and `Enter`
to execute:

```
start      stop       kill       refresh    pause
resume     view       ssh        logs       events
monitor    share      help       vms        filter
sort       search     clone      delete     quit
vm-pause   vm-resume  apps       desktop    shutdown
```

`vm-pause`/`vm-resume` control QEMU; `pause`/`resume` toggle UI refresh. `clone` and
`delete` ask for the selected VM. Unknown commands produce a red error
message in the footer instead of crashing or closing the palette silently.

## 13. Confirmations

Destructive actions (`x` SIGTERM, `K` SIGKILL, `d` delete) open a confirmation
dialog naming the VM and action. Only `y`/`Y` confirms; `n`/`N`/`Esc`
cancels and reports `cancelled`. Any other key leaves the dialog open so a
stray keystroke cannot accidentally kill a guest.

## 14. Refresh model

- Input wakes the event loop immediately. The wait is at most 200 ms at rest
  and 1–25 ms while collecting background scans and actions. Consecutive
  navigation keys can share one redraw within an 8 ms window. Page sizes
  follow the terminal dimensions.
- Auto-refresh runs at most once per second (`AUTO_REFRESH_SECS`).
- One background worker samples latency and memory in a single process every
  five seconds. The file count is reused while its directory watch is valid.
- Launch, clone, delete, application requests, VNC and QMP controls run
  outside the input loop. The busy indicator identifies the current action.
- Manual `r` requests a fresh scan even when automatic refresh is paused.
  Host probes remain rate-limited.
- `Space` pauses auto-refresh without closing the UI; the header shows a
  `paused` badge.
- Tests use `App::without_host_probes`, which skips dashboard probes and
  runs against a temporary directory so no host state is touched.

## 15. Module structure

```
crates/hayate-tui/src/
  main.rs      terminal setup, event loop
  app.rs       App state, key dispatch, actions, tests
  model.rs     tabs, filters, commands, palette, visibility
  input.rs     InputLine and Scroll primitives
  charts.rs    sparklines, bars, human units, history buffers
  data.rs      paths, host snapshots, events, logs, share, plans
  actions.rs   start/stop/delete/clone/view/ssh side effects
  theme.rs     colours and reusable styles
  ui/
    mod.rs     frame layout, header, footer
    vms.rs     VM list and details
    monitor.rs host and VM history panes
    events.rs  event table
    logs.rs    numbered log viewer
    share.rs   shared files
    help.rs    keyboard reference
    overlays.rs confirm, input, palette dialogs
```

Run `cargo test -p hayate-tui` for the unit, rendering and process tests.
The test suite does not need a macOS VM or an interactive terminal.
