#!/usr/bin/env bash
# Hayate end-to-end test without real macOS/QEMU:
# uses a fake qemu-system-x86_64 that reports a running VM, pinned threads and exits on SIGTERM.
# Covers: plan -> up --detach -> status/metrics -> events -> bench -> stop -> hayated RPC start/stop.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
E=$(mktemp -d "${TMPDIR:-/tmp}/hayate-e2e.XXXXXX")
DAEMON_PID=""

if [[ -x "$ROOT/target/release/wsm-linux" ]]; then
  BIN_DIR="$ROOT/target/release"
else
  BIN_DIR="$ROOT/target/debug"
fi
HAYATE="$BIN_DIR/wsm-linux"
ENGINE="${HAYATE_ENGINE:-$ROOT/engine/build/hayate-engine}"

cleanup() {
  set +e
  if [[ -x "$HAYATE" ]]; then
    "$HAYATE" stop demo --timeout 3 >/dev/null 2>&1
  fi
  if [[ -n "$DAEMON_PID" ]]; then
    kill "$DAEMON_PID" 2>/dev/null
    wait "$DAEMON_PID" 2>/dev/null
  fi
  rm -rf "$E"
}
trap cleanup EXIT

for f in "$HAYATE" "$ENGINE"; do
  if [[ ! -x "$f" ]]; then
    echo "error: missing $f — run 'make build' first" >&2
    exit 1
  fi
done

step() { printf '\n\033[1;36m== %s\033[0m\n' "$*"; }
fail() { echo "FAIL: $*" >&2; exit 1; }
jqpy() { python3 -c "import json,sys; d=json.load(sys.stdin); $1"; }

mkdir -p "$E/data/assets/opencore" "$E/data/assets/ovmf" "$E/data/assets/recovery" "$E/data/vms/demo" "$E/run"

# Dummy assets: planner checks existence (sizes are validated later by real QEMU).
: > "$E/data/assets/opencore/OpenCore.qcow2"
head -c 4096 /dev/zero > "$E/data/assets/ovmf/OVMF_CODE_4M.fd"
head -c 4096 /dev/zero > "$E/data/assets/ovmf/OVMF_VARS-1920x1080.fd"
head -c 4096 /dev/zero > "$E/data/assets/recovery/BaseSystem.img"
head -c 1048576 /dev/zero > "$E/data/vms/demo/disk.qcow2"

cat > "$E/fake-qemu" <<'PY'
#!/usr/bin/env python3
"""Fake qemu-system-x86_64: records argv, names threads like KVM vCPUs, sleeps until SIGTERM."""
import ctypes, os, signal, sys, threading, time

log = os.environ.get("FAKE_QEMU_ARGS_LOG", "/tmp/hayate-e2e-argv.log")
with open(log, "a") as f:
    f.write(" ".join(sys.argv[1:]) + "\n")

stop = False
def handler(signum, frame):
    global stop
    stop = True
signal.signal(signal.SIGTERM, handler)
signal.signal(signal.SIGINT, handler)

libc = ctypes.CDLL("libc.so.6", use_errno=True)
def vcpu(i):
    libc.prctl(15, ctypes.c_char_p(f"CPU {i}/KVM".encode()), 0, 0, 0)
    while not stop:
        time.sleep(0.05)

threads = [threading.Thread(target=vcpu, args=(i,), daemon=True) for i in range(2)]
for t in threads:
    t.start()
print("fake-qemu-started", flush=True)
while not stop:
    time.sleep(0.05)
print("fake-qemu-stopped", flush=True)
sys.exit(0)
PY
chmod +x "$E/fake-qemu"

cat > "$E/config.toml" <<TOML
profile = "kaze"
cpus = 2
memory_mib = 2048
qemu_bin = "$E/fake-qemu"
ssh_port = 2222
vnc = ""
TOML

export WSM_OSK=$(printf '%064d' 0)
export HAYATE_DATA_DIR="$E/data"
export HAYATE_CONFIG="$E/config.toml"
export HAYATE_RUNTIME_DIR="$E/run"
export HAYATE_SOCKET="$E/run/hayated.sock"
export HAYATE_ENGINE="$ENGINE"
export FAKE_QEMU_ARGS_LOG="$E/argv.log"

step "plan"
PLAN=$("$HAYATE" plan demo --json)
echo "$PLAN" | jqpy '
a = d.get("argv") or []
assert d["name"] == "demo", d["name"]
assert d["profile"] == "kaze"
assert d["vcpus"] == 2 and d["memory_mib"] == 2048, (d["vcpus"], d["memory_mib"])
assert "-cpu" in a and any(x.startswith("Skylake-Client") for x in a), a[:5]
assert d["qmp"].endswith("qmp.sock"), d["qmp"]
print("plan ok: vcpus=%s mem=%s argv=%d qmp=%s" % (d["vcpus"], d["memory_mib"], len(a), d["qmp"]))'

step "up --detach"
"$HAYATE" up demo --detach
sleep 1

step "duplicate start preserves the active plan"
cp "$E/data/vms/demo/plan.json" "$E/active.json"
if "$HAYATE" up demo --detach --cpus 4; then fail "duplicate launch accepted"; fi
cmp "$E/active.json" "$E/data/vms/demo/plan.json"
if grep -Fq "$WSM_OSK" "$E/data/vms/demo/"*.json*; then fail "OSK in VM metadata"; fi

step "status / metrics"
STATUS=$("$HAYATE" status demo --json)
echo "$STATUS" | jqpy '
v, m = d["vm"], d.get("metrics") or {}
assert v["alive"] is True, v
assert v["vcpus"] == 2 and v["memory_mib"] == 2048
assert v["profile"] == "kaze"
assert m.get("threads", 0) >= 3, m
assert m.get("rss_kib", 0) > 0, m
print("status ok: %s status=%s alive=%s threads=%s rss=%s KiB" % (v["name"], v["status"], v["alive"], m.get("threads"), m.get("rss_kib")))'

step "events"
test -s "$E/data/vms/demo/events.jsonl" || fail "events.jsonl missing"
python3 - "$E/data/vms/demo/events.jsonl" <<'PY'
import json, sys
evs = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
kinds = [e.get("event") for e in evs]
assert any("spawn" in str(k) or "start" in str(k) or "running" in str(k) for k in kinds), kinds
empty_aff = [e for e in evs if e.get("event") == "affinity" and not e.get("threads")]
assert not empty_aff, f"found empty affinity events: {empty_aff}"
print("events ok: %d records, kinds=%s" % (len(evs), sorted(set(map(str, kinds)))))
PY

step "argv recorded"
grep -q -- "-qmp" "$E/argv.log" || fail "QMP args not passed to QEMU"
head -c 200 "$E/argv.log"; echo

step "bench"
"$HAYATE" bench --iterations 5 | head -12

step "stop"
"$HAYATE" stop demo --timeout 8
FINAL=$("$HAYATE" status demo --json)
echo "$FINAL" | jqpy '
v = d["vm"]
assert v["alive"] is False, v
assert v["status"] == "stopped", v["status"]
assert v.get("exit_code") == 0, v.get("exit_code")
print("stop ok: status=%s exit_code=%s" % (v["status"], v.get("exit_code")))'

step "hayated start/stop"
if [[ -x "$BIN_DIR/hayated" ]]; then
  "$BIN_DIR/hayated" --socket "$E/run/hayated.sock" >"$E/run/hayated.log" 2>&1 &
  DAEMON_PID=$!
  for _ in $(seq 1 50); do [[ -S "$E/run/hayated.sock" ]] && break; sleep 0.1; done
  [[ -S "$E/run/hayated.sock" ]] || { cat "$E/run/hayated.log"; fail "hayated did not create its socket"; }
  "$HAYATE" start demo --json | jqpy 'assert d.get("started") is True, d; print("daemon start ok: engine_pid=%s qemu_pid=%s" % (d.get("engine_pid"), d.get("qemu_pid")))'
  sleep 1
  "$HAYATE" status demo --json | jqpy 'assert d["vm"]["alive"] is True, d["vm"]; print("daemon vm alive")'
  "$HAYATE" stop demo --timeout 8 --json | jqpy 'assert d.get("stopped") is True, d; print("daemon stop ok: forced=%s waited_ms=%s" % (d.get("forced"), d.get("waited_ms")))'
  kill "$DAEMON_PID" 2>/dev/null || true
  wait "$DAEMON_PID" 2>/dev/null || true
  DAEMON_PID=""
else
  echo "skip: hayated binary not built"
fi

step "startup failure before QMP or vCPU readiness"
printf '#!/bin/sh\nsleep 0.4\nexit 1\n' > "$E/not-ready"
chmod +x "$E/not-ready"
if "$HAYATE" up demo --detach --qemu-bin "$E/not-ready" > "$E/failure.log" 2>&1; then
  fail "premature startup success"
fi
grep -q 'failed to start' "$E/failure.log" || fail "missing startup diagnostics"

step "all e2e checks passed"
