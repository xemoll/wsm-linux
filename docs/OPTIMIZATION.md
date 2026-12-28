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

`hayate-engine latency` reads CPU topology, memory, KVM settings and scheduling
information. It skips QEMU version detection, GPU and home disk discovery.
`probe` and `snapshot` still include those checks.

The jitter score is a configuration heuristic, not a measurement in milliseconds.
`compute_jitter_score()` considers KVM access, MSR settings, the CPU governor,
hugepages, THP, TSC, kernel version, swap use and L3 groups. The grade ranges
from A to D. Use [measured timings](PERFORMANCE.md) to assess manager overhead.

## 3. Engine: memory optimisation

`memopt.cpp` inspects `/proc/meminfo`, KSM state, hugepage pools and the
QEMU process via `/proc/<pid>`. It produces a structured report with:

- total, available, free, buffers and cached memory,
- swap usage,
- KSM running/pages sharing,
- hugepage free and total counts (2 MiB and 1 GiB),
- QEMU RSS, virtual size and thread count (when a PID is known).

Automatic sizing checks MemAvailable and cgroup v2 limits, including ancestor
`memory.max` and `memory.high` headroom. The host reserve is 2–4 GiB plus
1 GiB if memory PSI `some avg10` reaches 1%. Explicit sizes and preallocated
hugepages keep a minimum of 2 GiB for Linux. The hugepage backend uses at most
two preallocation threads and needs a writable pool of unreserved 2 MiB pages.
The supervisor checks headroom again at launch, without resizing a running VM.

## 4. Engine: scheduler and affinity

The scheduler and planner count physical cores in the process affinity mask.
Automatic planning leaves one core out of the vCPU set on 4–7 cores and two
on 8 or more. `shizuku` caps automatic sizing at two vCPUs. Without SMT,
`hayate` keeps at least one core out when possible. With CPU PSI `some avg10`
at or above 20%, automatic plans with at least four vCPUs drop one more.
An explicit `--cpus` can use all available cores within the cgroup CPU quota.
This does not isolate cores from host processes.

The supervisor intersects saved affinity masks with the current allowed CPUs.
It stops scanning threads once all requested vCPUs are pinned in vCPU-only
mode. Full pinning keeps checking for new I/O workers. On an idle guest the
supervisor waits for signals or the next deadline rather than waking every
40 ms. Applied changes are logged as `affinity` events.

## 5. Engine: planner and reports

`planner.cpp` builds complete QEMU argv lists plus a JSON plan containing
metadata (`name`, `profile`, `vcpus`, `memory_mib`, `ssh_port`, `disk_bus`,
`cache`, `aio`, `gpu`, `display`, `mouse`, `keymap`, `audio`, ...) and the
final `argv` array. Profiles (`kaze`, `hayate`, `shizuku`) trade off CPU
features, display defaults, and tuning for different priorities.

The host storage probe follows the image path, not the guest controller or
the user's home directory. It resolves partitions, device-mapper slaves
and single-device Btrfs. Automatic I/O uses writeback and threads unless
the image is on SSD/NVMe and a read-only block probe confirms `io_uring`
with the system QEMU. The supervisor can fall back to threads at launch
without rewriting the plan. SATA exposes `rotation_rate=1` on solid-state
storage. For VirtIO, `shizuku` disables busy polling on the I/O thread.

`hayate-proto::plan_report` turns a stored plan back into operator-facing
facts:

- `PlanFeatures::from_plan` reads both metadata and argv, so older plans
  without newer metadata fields are still understood.
- `hints()` explains risks and opportunities with stable codes:
  `no-kvm`, `no-avx2`, `hugepages`, `cache-unsafe`,
  `hostfwd-exposed`, `no-hostfwd`, `audio-profile`,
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

- VM state refreshes about once a second. Unchanged stopped plans use cached
  summaries keyed by device, inode, size and change time. Live processes are
  rechecked, and samples from a replaced process are discarded.
- Each log or events file is read from the tail (up to 512 KiB, 400 lines).
  Unchanged files skip the read. All-VM events merge changed tails with the
  previous 400 rows; removing old data can require a full refill.
- Share and the header count use one-shot directory watches. Changes trigger
  a rescan at the next refresh. Watches expire after 30 seconds; where inotify
  is unavailable, the dashboard falls back to ordinary directory scans.
- History holds up to 120 samples per VM. Only the selected live guest is
  sampled. The selected VM and file are tracked by name across refreshes.

## 10. TUI: rendering

Lists build widgets only for the visible rows. Page size follows the current
terminal dimensions. Consecutive navigation presses can share a frame for up
to 8 ms; non-navigation keys end the batch. The input wait is at most 200 ms
when idle and shortens to 1–25 ms while waiting for jobs or file scans. Input
interrupts the wait immediately.

## 11. Startup and communication

- Only the QEMU version is cached across CLI invocations. The first call runs
  `qemu-system-x86_64 --version`, while later calls reuse a fingerprinted
  cache entry (binary path, size, mtime, inode) under
  `$XDG_CACHE_HOME/hayate/qemu-version.json` (override with
  `HAYATE_PROBE_CACHE`, disable with `HAYATE_NO_PROBE_CACHE=1`). Any QEMU
  upgrade changes the fingerprint and refreshes the entry automatically.
- Version probing uses `run_capture_line()` (`fork` + `execvp` directly,
  no shell pipeline, bounded first line, 5 s timeout) instead of
  `popen("... | head -n 1")`.
- `hayate-engine snapshot` returns `{host, latency}` from a single
  `probe_host()` call; `hayate-proto::engine::snapshot()` consumes it with
  an automatic fallback to separate `probe` + `latency` calls, and is used
  by `wsm-linux report` and `wsm-linux optimize`.
- One background worker runs `latency --dashboard` about every five seconds.
  This supplies latency and memory from one process without invoking QEMU.
  The next batch cannot start until the previous one finishes.
- The Rust CLI talks to the daemon over a Unix socket with newline-delimited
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
cmake --build engine/build -j1
ctest --test-dir engine/build --output-on-failure

# Full Rust workspace tests, one build job and one test thread
CARGO_BUILD_JOBS=1 RUST_TEST_THREADS=1 cargo test --workspace --locked
```

`wsm-linux bench` measures host probing, planning, JSON encoding and parsing,
and argument copying. It does not start a guest.
