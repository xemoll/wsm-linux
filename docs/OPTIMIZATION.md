# wsm-linux Optimization Notes

This document records the performance-oriented parts of wsm-linux: what was
changed, why it helps, and how to verify it. It focuses on behaviour that is
observable from the CLI, engine, and TUI.

## 1. Goals

wsm-linux runs macOS guests on Linux/KVM. Three resources dominate the user
experience:

1. **Input latency and stutter** — timer interrupts, TLB misses, CPU
   frequency scaling and host contention show up as audio crackle, dropped
   keystrokes, and sluggish UI.
2. **Memory footprint** — the guest comfortably needs several GiB; the host
   should reclaim unused pages and avoid overcommit surprises.
3. **Operator time** — diagnosing a misconfigured plan should not require
   reading QEMU flags by hand.

The codebase therefore optimises in three layers: the engine (probe, planner,
memopt, scheduler), the data layer (compiled keyboard tables, bounded file
reads), and the operator interfaces (CLI reports, TUI history).

## 2. Engine: host probing and latency score

`probe.cpp` collects host facts once and derives an actionable latency score
rounded to a percentage:

- presence of `/dev/kvm`,
- CPU vendor and model,
- `kvm.ignore_msrs` and `kvm.report_ignored_msrs`,
- cpufreq availability and current governor,
- hugepage totals (2 MiB and 1 GiB),
- transparent hugepage setting,
- NonStop TSC exposure,
- io_uring support,
- CPU topology, L3 groups and eligible vCPU sets.

`compute_jitter_score()` weights these factors and
`latency_grade()` maps the result to `A`–`D`. The score is deliberately
monotone: fixing a factor never lowers it. Unit checks in
`engine/tests/engine_tests.cpp` verify the ideal host scores 100 (`A`) while
a poor host drops below 55 (`D`).

Why this matters: the probe result drives `wsm-linux tune` and `wsm-linux optimize`
recommendations, so we avoid guessing. For example, if the host lacks
NonStop TSC, pinning vCPUs to separate physical cores reduces cross-CPU TSC
compensation overhead.

## 3. Engine: memory optimisation

`memopt.cpp` inspects `/proc/meminfo`, KSM state, hugepage pools and the
QEMU process via `/proc/<pid>`. It produces a structured report with:

- total, available, free, buffers and cached memory,
- swap usage,
- KSM running/pages sharing,
- hugepage free and total counts (2 MiB and 1 GiB),
- QEMU RSS, virtual size and thread count (when a PID is known).

The planned memory flags include `-mem-prealloc` and hugepage-backed memory
only when the host actually has a free hugepage pool. `wsm-linux memory` prints
the current picture; `wsm-linux optimize` combines it with the latency report.

From the TUI, `engine::memopt(None)` feeds the header's host summary every
five seconds. Sampling at five seconds instead of every frame keeps the
probe cheap: reading `/proc/meminfo` and KSM sysfs is fast but not free, and
the dashboard only needs coarse host trends.

## 4. Engine: scheduler and affinity

`scheduler.cpp` parses CPU lists (`parse_cpu_list("0-3,8,10-11")`),
groups CPUs by L3 cache, and computes recommended vCPU and host-CPU sets.
The recommendations aim to:

- avoid SMT siblings for vCPU placement when the host exposes them,
- keep vCPUs within shared L3 groups where possible,
- leave housekeeping CPUs free for the host kernel and I/O,
- honour existing taskset/cpuset restrictions of the wsm-linux process.

The planner consumes the schedule when generating QEMU arguments. The
`Affinity` event in `events.jsonl` records applied changes so the TUI and
`wsm-linux diag` can display what happened.

## 5. Engine: planner and reports

`planner.cpp` builds complete QEMU argv lists plus a JSON plan containing
metadata (`name`, `profile`, `vcpus`, `memory_mib`, `ssh_port`, `disk_bus`,
`cache`, `aio`, `gpu`, `display`, `mouse`, `keymap`, `audio`, ...) and the
final `argv` array. Profiles (`kaze`, `hayate`, `shizuku`) trade off CPU
features, display defaults, and tuning for different priorities.

`hayate-proto::plan_report` turns a stored plan back into operator-facing
facts:

- `PlanFeatures::from_plan` reads both metadata and argv, so older plans
  without newer metadata fields are still understood.
- `hints()` explains risks and opportunities with stable codes:
  `no-kvm`, `no-avx2`, `no-tlb-flush`, `hugepages`, `cache-unsafe`,
  `aio-io-uring`, `hostfwd-exposed`, `no-hostfwd`, `audio-profile`,
  `no-qmp`, `no-serial-log`.
- `diff_plans()` lists field changes between two plans and summarizes argv
  length differences.
- `render_report()` lays out a headline, hints grouped by severity, and a
  wrapped argv preview.

This replaces inspection of multi-kilobyte JSON by hand and gives tests a
stable contract.

## 6. Rust: compiled keyboard tables

The original keyboard prototype read `keysyms.tsv`, `qcodes.tsv`, and 34
keymap files at runtime from a data directory. That cost disk I/O, parsing
time, and made binary distribution fragile. The generated modules now embed
everything:

- `keymap_data.rs` — 10,059 lines with all 34 maps as string constants.
- `keysym_table.rs` — 2,114 `(name, keysym, unicode)` rows in one static
  array.
- `keysym_consts.rs` — 2,114 typed constants so callers never parse strings
  for common keys.
- `layouts.rs` — `LAYOUT_SOURCES` referencing the embedded constants.

Lookup paths:

- `LayoutDb` parses a `Keymap` lazily on first access and caches it in the
  global `OnceLock`.
- `keysym::parse_token` resolves `0x...` and `UXXXX` numerically, otherwise
  uses a stack/fixed lookup over the static table; no allocation beyond the
  returned string.
- `Keymap` stores separate maps for keysym and character lookups, so
  planning a text of length *n* is O(n) hash lookups.
- `type_text` preallocates strokes from the input byte length.

Regeneration is reproducible: `scripts/gen-keyboard-data.py` extracts data
from QEMU/X11 headers, `scripts/gen-rust-data.py` emits the Rust modules,
and `engine/src/qcodes.inc` is derived from the same `qcodes.tsv`.

## 7. Rust: history and units

`hayate-proto::history` provides bounded ring buffers for samples:

- `History<T>` stores up to `capacity` samples in a `VecDeque`, dropping
  the oldest on push. Summaries compute CPU rates between adjacent samples,
  RSS percentiles (nearest-rank), memory slope in KiB/s, and a heuristic
  leak flag.
- `hayate-proto::units` parses and formats human sizes (`1.5G`, `512MiB`),
  durations (`250ms`, `2m30s`), ratios, ports and hostfwd strings.

Keeping parsing and formatting in one crate avoids divergent ad-hoc code in
the CLI and TUI, and the functions are unit-tested with edge cases (zero,
negative, malformed suffixes).

## 8. Rust: events pipeline

Events written by the engine are JSON objects, one per line. The Rust side
normalizes them:

- `EventKind::parse` accepts aliases (`start`, `launch`, `booting`, `plan`,
  `booted`, `ready`, `exit`, `guest-exited`, `killed`, `crash`, `panic`, ...)
  and collapses unknown names to `Unknown`.
- `EventRow::parse_line` extracts timestamp from `ts` or `timestamp` as
  integer or float, builds a compact detail string from `detail`, `code`,
  `signal`, and keeps the parsed raw value only when needed.
- `EventFilter` supports VM, kind, problems-only, time window and substring
  filters; `EventStats` aggregates counts, first/last timestamps and the last
  lifecycle state per VM.
- `merge()` merges sorted per-VM files by timestamp in linear time.

`read_all_events()` and per-VM readers tolerate missing files and invalid
lines, skipping them instead of failing an entire tab.

## 9. TUI: bounded reads and sampling

The dashboard must stay responsive even with giant logs and many VMs:

- Logs: `read_tail()` opens the file, seeks to at most the last 512 KiB,
  drops a partial first line when starting mid-file, and returns at most 400
  lines. A 10 GiB serial log therefore costs a constant-size read.
- Events: the TUI keeps a bounded tail per selected scope (capped lines) and
  filters in memory.
- Host probes run every five seconds; VM state and metrics refresh at one
  second; rendering is decoupled from polling (200 ms event loop).
- History buffers cap at 120 samples per VM (two minutes at one-second
  cadence). Sparklines are drawn from at most the buffer length.
- `vm_metrics()` only touches `/proc/<pid>` for running VMs with a live
  QEMU PID; stopped VMs skip the probe.
- File metadata and directory listings for Share use a single `read_dir`
  pass.

Selection preservation also matters for perceived performance: each refresh
rebuilds the visible index list once and keeps the selected VM by name,
avoiding flicker and lost highlights.

## 10. TUI: rendering

The TUI uses `ratatui` with immediate-mode drawing. The expensive part of a
terminal UI is usually redundant full-screen writes, so the app:

- draws only when state changes or a tick fires,
- computes visible rows with `Constraint` layout rather than nested manual
  scroll loops,
- renders a fixed page of lines per pane (VM_PAGE = 10, TEXT_PAGE = 15,
  LOG_PAGE = 18) instead of building widgets for thousands of lines,
- truncates long VM names in-row without allocating the entire formatted
  line twice.

The theme module centralizes styles so draws do not repeatedly construct
colours and modifiers.

## 11. Startup and communication

- Host probes are persisted across CLI invocations: the first call runs
  `qemu-system-x86_64 --version`, while later calls reuse a fingerprinted
  cache entry (binary path, size, mtime, inode) under
  `$XDG_CACHE_HOME/hayate/qemu-version.json` (override with
  `HAYATE_PROBE_CACHE`, disable with `HAYATE_NO_PROBE_CACHE=1`). Any QEMU
  upgrade changes the fingerprint and refreshes the entry automatically.
- Version probing uses `run_capture_line()` (`fork` + `execvp` directly,
  no shell pipeline, bounded first line, 2 s timeout) instead of
  `popen("... | head -n 1")`.
- `hayate-engine snapshot` returns `{host, latency}` from a single
  `probe_host()` call; `hayate-proto::engine::snapshot()` consumes it with
  an automatic fallback to separate `probe` + `latency` calls, and is used
  by `wsm-linux report` and `wsm-linux optimize`.
- On this machine the warm cache cuts `hayate-engine probe` from ~18.2 ms
  to ~1.7 ms and `latency`/`snapshot` to ~2.2 ms (median of 15 runs,
  Release, `HAYATE_NATIVE=OFF`). Cold cache pays the one-time QEMU query
  (~17.5 ms).
- In the TUI, `host_snapshot()` runs `latency` and `memopt` in parallel
  threads, so a host refresh waits for the slower command rather than their
  sum.
- The Rust CLI talks to the engine over a Unix socket with newline-delimited
  JSON (`hayate-proto::rpc`), using timeouts and ping checks to avoid
  hanging on a stale daemon.
- QMP calls go through `hayate-engine qmp ...` or direct engine QMP code;
  each command has a timeout and the negotiation is explicit.
- `hayated` supervises VMs and exposes start/stop/status/list over RPC.
  Its state file is written atomically (temp file + rename) so readers never
  observe half-written JSON.
- `hayate-proto::events` and `history` keep parsing allocation-light where
  it matters (borrowed JSON maps for details, bounded buffers for series).

## 12. Measuring locally

Useful commands:

```sh
# Host readiness and jitter score (single snapshot = 1 probe)
wsm-linux latency --json
./engine/build/hayate-engine snapshot

# Instrument timings: cold cache vs warm fingerprint cache
HAYATE_NO_PROBE_CACHE=1 ./engine/build/hayate-engine probe
./engine/build/hayate-engine probe

# Memory and KSM/hugepage report
wsm-linux memory --json

# Plan hints for an existing VM or a saved plan.json
wsm-linux plan macos --explain
wsm-linux plan-audit plan.json --diff old.json

# Full quality gate (generated tables, fmt, clippy -D warnings, tests, engine)
scripts/check.sh

# Engine-level test suite
cmake --build engine/build -j4
./engine/build/hayate-keyboard-tests
./engine/build/hayate-engine-tests

# Full Rust workspace tests
cargo test --workspace --no-fail-fast

# Stress script (creates temporary VMs; check it first)
scripts/stress-test.sh
```

The benchmark subcommand (`wsm-linux bench`) measures QMP round trips and
report generation; it is intended for before/after comparisons on the same
host.

## 13. Future work

Ideas that follow from the current structure without changing contracts:

- Cache parsed `plan.json` per VM keyed by mtime instead of re-reading each
  refresh on the TUI's Monitor tab.
- Incremental log reading using inode + offset instead of tail windows when
  files are small enough to track.
- Persist the remaining static host facts (CPU topology, GPU/IOMMU probe)
  keyed by kernel/CPU model next to the QEMU version cache if cold start ever
  matters; currently warm `probe`/`snapshot` are ~2 ms.
- Optional `--follow` streaming for events through the RPC socket rather
  than polling files.
- SIMD-assisted keymap construction if layout parsing ever becomes a
  startup bottleneck (currently sub-millisecond).
- Exporting engine memory samples into `history::History` directly so host
  and QEMU series share one implementation.
