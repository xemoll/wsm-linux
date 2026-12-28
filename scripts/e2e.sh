#!/usr/bin/env bash
# Hayate end-to-end test without real macOS/QEMU:
# uses a fake qemu-system-x86_64 that reports a running VM, pinned threads and exits on SIGTERM.
# Covers: plan -> up --detach -> status/metrics -> events -> bench -> stop -> hayated RPC start/stop.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
E=$(mktemp -d "${TMPDIR:-/tmp}/hayate-e2e.XXXXXX")
DAEMON_PID=""
OTHER_PID=""

if [[ -n "${HAYATE_E2E_BIN_DIR:-}" ]]; then
  BIN_DIR=$HAYATE_E2E_BIN_DIR
elif [[ -x "$ROOT/target/release/wsm-linux" ]]; then
  BIN_DIR="$ROOT/target/release"
else
  BIN_DIR="$ROOT/target/debug"
fi
HAYATE="$BIN_DIR/wsm-linux"
ENGINE="${HAYATE_ENGINE:-$ROOT/engine/build/hayate-engine}"
export HAYATE_DATA_DIR="$E/data" HAYATE_CONFIG="$E/config.toml" HAYATE_ASSETS="$E/data/assets"
export HAYATE_RUNTIME_DIR="$E/run" HAYATE_SOCKET="$E/run/hayated.sock" HAYATE_ENGINE="$ENGINE"
export HOME="$E/home" XDG_DATA_HOME="$E/xdg" FAKE_QEMU_ARGS_LOG="$E/argv.log"
unset HAYATE_SSH HAYATE_SSH_KEYGEN HAYATE_QEMU_IMG WSM_OSK
unset HAYATE_VNCVIEWER HAYATE_WLVNCC HAYATE_GVNCVIEWER HAYATE_REMMINA HAYATE_KRDC

cleanup() {
  set +e
  if [[ -n "$OTHER_PID" ]]; then
    kill "$OTHER_PID" 2>/dev/null
    wait "$OTHER_PID" 2>/dev/null
  fi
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
jqpy() { python3 -c "import json,os,sys; d=json.load(sys.stdin); $1" "${@:2}"; }

mkdir -p "$E/data/assets/opencore" "$E/data/assets/ovmf" "$E/data/assets/recovery" "$E/data/vms/demo" "$E/run"

mkdir -p "$HOME"
truncate -s 1048576 "$E/data/assets/opencore/OpenCore.qcow2" "$E/data/assets/ovmf/OVMF_CODE_4M.fd"
truncate -s 131072 "$E/data/assets/ovmf/OVMF_VARS-1920x1080.fd"
head -c 4096 /dev/zero > "$E/data/assets/recovery/BaseSystem.img"
head -c 1048576 /dev/zero > "$E/data/vms/demo/disk.qcow2"

cat > "$E/fake-qemu" <<'PY'
#!/usr/bin/env python3
"""Fake qemu-system-x86_64: records argv, names threads like KVM vCPUs, sleeps until SIGTERM."""
import ctypes, json, os, signal, socket, sys, threading, time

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
path = sys.argv[sys.argv.index("-qmp") + 1].split(",")[0].removeprefix("unix:")
with socket.socket(socket.AF_UNIX) as server:
    server.bind(path)
    server.listen(1)
    server.settimeout(3)
    with server.accept()[0] as client:
        if os.getenv("FAKE_QMP_SILENT"):
            time.sleep(0.45)
            sys.exit(1)
        client.settimeout(3)
        with client.makefile("rb") as requests:
            client.sendall(b'{"QMP":{"version":{},"capabilities":[]}}\r\n')
            assert json.loads(requests.readline())["execute"] == "qmp_capabilities"
            client.sendall(b'{"return":{}}\r\n')
            assert json.loads(requests.readline())["execute"] == "query-status"
            client.sendall(b'{"return":{"status":"running","running":true}}\r\n')
os.unlink(path)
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
hugepages = 0
qemu_bin = "$E/fake-qemu"
ssh_port = 2222
vnc = ""
[ssh]
port = 3022
TOML

step "dashboard avoids QEMU and returns one coherent memory sample"
mkdir -p "$E/tools"
printf '#!/bin/sh\ntouch "$HOME/probed-qemu"\nexit 1\n' > "$E/tools/qemu-system-x86_64"
chmod +x "$E/tools/qemu-system-x86_64"
PATH="$E/tools:$PATH" "$ENGINE" latency --dashboard | jqpy '
assert 0 <= d["jitter_score"] <= 100
assert 0 <= d["memory"]["available_kib"] <= d["memory"]["total_kib"]
assert type(d["ksm"]["running"]) is bool
assert d["hugepages"]["2m_free"] <= d["hugepages"]["2m_total"]'
[[ ! -e "$HOME/probed-qemu" ]] || fail "dashboard started QEMU"
PATH="$E/tools:$PATH" "$ENGINE" latency | jqpy 'assert d["io_uring_ready"] is False'
[[ -f "$HOME/probed-qemu" ]] || fail "latency did not verify QEMU support"

step "preset preview matches apply and preserves local settings"
cat > "$E/tune.toml" <<'TOML'
disk_bus = "nvme"
aio = "threads"
extra_args = ["-S"]
[ssh]
user = "tester"
port = 3022
[share]
read_only = true
transfer_port = 9091
TOML
cp "$E/tune.toml" "$E/before.toml"
"$HAYATE" --config "$E/tune.toml" preset show minimal-ram --json > "$E/preview.json"
cmp "$E/tune.toml" "$E/before.toml"
"$HAYATE" --config "$E/tune.toml" preset apply minimal-ram --json | jqpy '
cfg = d["config"]
assert cfg == json.load(open(sys.argv[1]))["config"]
assert cfg["disk_bus"] == "nvme" and cfg["aio"] == "threads" and cfg["extra_args"] == ["-S"]
assert cfg["ssh"]["user"] == "tester" and cfg["ssh"]["port"] == 3022
assert cfg["share"]["read_only"] and cfg["share"]["transfer_port"] == 9091
assert cfg["memory_mib"] == 4096 and cfg["hugepages"] == cfg["audio"] == 0' "$E/preview.json"
cmp "$E/before.toml" "$E/tune.toml.bak"
cp "$E/tune.toml" "$E/blocked.toml"
mkdir "$E/blocked.toml.bak"
if "$HAYATE" --config "$E/blocked.toml" optimize --apply > "$E/failure.log" 2>&1; then fail "ignored backup failure"; fi
grep -q 'cannot back up' "$E/failure.log" || fail "wrong backup diagnostic"
cmp "$E/tune.toml" "$E/blocked.toml"
printf 'broken = [' > "$E/broken.toml"
if "$HAYATE" --config "$E/broken.toml" preset apply dev-balanced > "$E/failure.log" 2>&1; then fail "overwrote bad config"; fi
[[ $(cat "$E/broken.toml") == 'broken = [' ]] || fail "changed bad config"

step "doctor distinguishes host and boot requirements"
"$HAYATE" doctor --json > "$E/doctor.json" || [[ $? == 1 ]]
jqpy 'assert d["boot_prerequisites_met"] is False and d["install_media_present"] is True' < "$E/doctor.json"
mkdir -p "$E/alternate"
touch "$E/alternate/vms"
if "$HAYATE" --data-dir "$E/alternate" doctor --json > "$E/no-dir.json"; then fail "accepted a file as VM storage"; fi
jqpy 'assert any(check["id"] == "disk" and check["status"] == "fail" and "alternate/vms" in check["detail"] for check in d["checks"])' < "$E/no-dir.json"

step "unrelated PID is never signalled"
sleep 60 &
OTHER_PID=$!
mkdir "$HAYATE_DATA_DIR/vms/stale"
printf '{"name":"stale","status":"running","engine_pid":%d,"pid":%d}\n' "$OTHER_PID" "$OTHER_PID" > "$HAYATE_DATA_DIR/vms/stale/vm-state.json"
"$HAYATE" status stale --json | jqpy 'assert not d["vm"]["alive"] and not d.get("metrics")'
"$HAYATE" stop stale --json | jqpy 'assert d["already_stopped"]'
kill -0 "$OTHER_PID" || fail "unrelated process was killed"
kill "$OTHER_PID"
wait "$OTHER_PID" || true
OTHER_PID=""

step "failed disk replacement keeps the original"
VM="$HAYATE_DATA_DIR/vms/demo"
cp "$VM/disk.qcow2" "$E/original"
printf '#!/bin/sh\necho "interrupted priority=$(nice)" >&2\nexit 1\n' > "$E/bad-img"
chmod +x "$E/bad-img"
if HAYATE_QEMU_IMG="$E/bad-img" "$HAYATE" disk create demo --force > "$E/failure.log" 2>&1; then fail "failed disk creation reported success"; fi
grep -Fq "interrupted priority=$(nice)" "$E/failure.log" || fail "wrong disk creation priority"
if HAYATE_QEMU_IMG="$E/bad-img" "$HAYATE" disk compact demo > "$E/failure.log" 2>&1; then fail "failed compaction reported success"; fi
grep -Fq "interrupted priority=$(nice -n 5 nice)" "$E/failure.log" || fail "wrong compaction priority"
cmp "$E/original" "$VM/disk.qcow2"

step "compaction rejects a readable but different image"
cat > "$E/wrong-img" <<'SH'
#!/bin/sh
case "$1" in
  info)
    size=1048576
    if [ "$2" = -f ]; then size=${COMPACT_SIZE:-1048576}; fi
    printf '{"format":"qcow2","virtual-size":%s}\n' "$size" ;;
  convert)
    for output do :; done
    if [ -n "${COMPACT_COPY:-}" ]; then cat "$COMPACT_COPY" > "$output"; else printf 'wrong' > "$output"; fi ;;
  check) exit 0 ;;
  compare) cmp "$6" "$7" ;;
  *) exit 2 ;;
esac
SH
chmod +x "$E/wrong-img"
if HAYATE_QEMU_IMG="$E/wrong-img" "$HAYATE" disk compact demo > "$E/failure.log" 2>&1; then fail "published a different disk"; fi
grep -q 'compare' "$E/failure.log" || fail "missing content comparison diagnostic"
cmp "$E/original" "$VM/disk.qcow2"
if COMPACT_SIZE=2097152 HAYATE_QEMU_IMG="$E/wrong-img" "$HAYATE" disk compact demo > "$E/failure.log" 2>&1; then fail "published a resized disk"; fi
grep -q 'virtual size' "$E/failure.log" || fail "missing size comparison diagnostic"
cmp "$E/original" "$VM/disk.qcow2"

step "compaction keeps a sparse disk when the copy saves no space"
thin="$E/thin/vms/demo/disk.qcow2"
mkdir -p "$(dirname "$thin")"
truncate -s 1M "$thin"
inode=$(stat -c %i "$thin")
COMPACT_COPY="$thin" HAYATE_QEMU_IMG="$E/wrong-img" "$HAYATE" --data-dir "$E/thin" disk compact demo --json | jqpy '
assert not d["compacted"] and d["saved_bytes"] == 0 and d["before_bytes"] == d["after_bytes"]'
[[ $(stat -c %i "$thin") == "$inode" ]] || fail "replaced the original sparse disk"
if compgen -G "$thin.*.tmp" >/dev/null; then fail "left a temporary disk behind"; fi

WSM_OSK=$(printf '%064d' 0)
export WSM_OSK

step "plan"
for invalid in '--cpus 129' '--memory 255' '--memory 4294967552'; do
  if "$HAYATE" plan demo $invalid > "$E/failure.log" 2>&1; then fail "accepted $invalid"; fi
done
PLAN=$("$HAYATE" plan demo --json)
echo "$PLAN" | jqpy '
a = d.get("argv") or []
assert d["name"] == "demo", d["name"]
assert d["profile"] == "kaze"
assert d["guest_ssh_port"] == 3022
assert "user,id=net0,hostfwd=tcp:127.0.0.1:2222-:3022" in a
available = min(d["host"]["memory_available_mib"], d["host"]["memory_total_mib"])
expected = min(2048, (available - d["host"]["memory_reserve_mib"]) // 256 * 256)
assert d["vcpus"] == min(2, d["host"]["cores"], d["host"]["quota_cpus"] or 2) >= 1, d["host"]
assert not d["memory_backend"]["hugepages"]
assert d["memory_auto"] is False
assert d["storage"]["total_bytes"] > 0 and d["aio"] == "threads"
assert len(d["affinity"]["vcpu"]) == d["vcpus"]
assert all(group and set(group) <= os.sched_getaffinity(0) for group in d["affinity"]["vcpu"])
assert d["memory_mib"] == expected >= 1024, (d["memory_mib"], available)
assert a[a.index("-m") + 1] == f"{expected}M"
if expected < 2048:
    assert any("memory clamped" in warning for warning in d["warnings"])
assert "-cpu" in a and any(x.startswith("Skylake-Client") for x in a), a[:5]
assert d["qmp"].endswith("qmp.sock"), d["qmp"]
print("plan ok: vcpus=%s mem=%s argv=%d qmp=%s" % (d["vcpus"], d["memory_mib"], len(a), d["qmp"]))'

step "damaged NVRAM is not overwritten"
printf damaged > "$VM/OVMF_VARS.fd"
if "$HAYATE" up demo --detach; then fail "accepted truncated NVRAM"; fi
[[ $(cat "$VM/OVMF_VARS.fd") == damaged ]] || fail "replaced damaged NVRAM"
mv "$VM/OVMF_VARS.fd" "$E/damaged.fd"

step "up --detach"
"$HAYATE" up demo --detach
sleep 1

step "duplicate start preserves the active plan"
cp "$E/data/vms/demo/plan.json" "$E/active.json"
if "$HAYATE" up demo --detach --cpus 4; then fail "duplicate launch accepted"; fi
cmp "$E/active.json" "$E/data/vms/demo/plan.json"
if grep -Fq "$WSM_OSK" "$E/data/vms/demo/"*.json*; then fail "OSK in VM metadata"; fi
if HAYATE_QEMU_IMG="$E/bad-img" "$HAYATE" disk create demo --force > "$E/failure.log" 2>&1; then fail "replaced a live disk"; fi
grep -q 'already starting or running' "$E/failure.log" || fail "did not lock a live disk"
cmp "$E/original" "$VM/disk.qcow2"

step "guest shutdown never falls back to killing QEMU"
if "$HAYATE" shutdown demo > "$E/shutdown.log" 2>&1; then fail "shutdown without QMP succeeded"; fi
grep -q 'QMP socket not found' "$E/shutdown.log" || fail "missing shutdown diagnostics"

step "status / metrics"
STATUS=$("$HAYATE" status demo --json)
echo "$STATUS" | jqpy '
v, m = d["vm"], d.get("metrics") or {}
assert v["alive"] is True, v
with open(os.path.join(os.environ["HAYATE_DATA_DIR"], "vms/demo/plan.json")) as plan:
    saved = json.load(plan)
    assert v["vcpus"] == saved["vcpus"] and v["memory_mib"] == saved["memory_mib"]
assert v["profile"] == "kaze"
assert m.get("threads", 0) >= 3, m
assert m.get("rss_kib", 0) > 0, m
print("status ok: %s status=%s alive=%s threads=%s rss=%s KiB" % (v["name"], v["status"], v["alive"], m.get("threads"), m.get("rss_kib")))'

step "guest apps and Linux shortcuts"
mkdir -p "$HAYATE_ASSETS/ssh"
touch "$HAYATE_ASSETS/ssh/id_ed25519"
cat > "$E/ssh" <<'SH'
#!/usr/bin/env bash
[[ -z "${WSM_OSK:-}" ]] || exit 1
case "${!#}" in
  true)
    if [[ ! -e "$HOME/login-retry" ]]; then touch "$HOME/login-retry"; exit 255; fi
    touch "$HOME/login-ready" ;;
  'for dir '*) printf '/Applications/Заметки.app\0/Applications/Карты.app\0/Applications/Карты.app\0' ;;
  'open -a '*) printf '%s\n' "${!#}" >> "$HOME/opened" ;;
  pbcopy) echo 'Remote Login refused' >&2; exit 255 ;;
  'set -eu'*)
    if [[ -n "${TRUNCATE_UPLOAD:-}" ]]; then head -c 3 | sh -c "${!#}"; else exec sh -c "${!#}"; fi ;;
  *) exit 1 ;;
esac
SH
chmod +x "$E/ssh"
export HAYATE_SSH="$E/ssh"
"$HAYATE" apps demo --search ЗАМ --json | jqpy 'assert d["apps"] == ["Заметки"]'
"$HAYATE" open demo -- 'Заметки' >/dev/null
[[ $(cat "$HOME/opened") == "open -a 'Заметки'" ]] || fail "incorrect app launch"
for _ in 1 2; do
  "$HAYATE" desktop export demo --json | jqpy 'assert d["count"] == 2 and len(set(d["files"])) == 2'
done
"$HAYATE" desktop list --json | jqpy 'assert sorted(entry["app"] for entry in d["entries"]) == ["Заметки", "Карты"]'
if command -v desktop-file-validate >/dev/null; then desktop-file-validate "$XDG_DATA_HOME"/applications/*.desktop; fi

step "SSH rejecting clipboard input preserves the diagnostic"
truncate -s 4M "$E/clipboard"
if "$HAYATE" clipboard demo set < "$E/clipboard" 2> "$E/failure.log"; then fail "accepted failed copy"; fi
grep -q 'Remote Login refused' "$E/failure.log" || fail "lost SSH failure on closed input pipe"

step "list only completed transfers"
mkdir -p "$E/incoming"
printf 'done' > "$E/incoming/final.zip"
printf 'partial' > "$E/incoming/.wsm.part-0123456789abcdef0123456789abcdef"
"$HAYATE" transfer list --dir "$E/incoming" --json | jqpy 'assert d["files"] == [{"name": "final.zip", "size": 4}]'

step "stream an installer to the guest without overwriting"
cat > "$E/open" <<'SH'
#!/bin/sh
printf '%s\n' "$1" >> "$HOME/installer-opened"
SH
chmod +x "$E/open"
installer="Тест ' 100% \$(echo example).dmg"
printf 'header\0payload' > "$E/$installer"
PATH="$E:$PATH" "$HAYATE" transfer push demo "$E/$installer" --open --json | jqpy 'assert d["bytes"] == 14 and d["opened"]'
cmp "$E/$installer" "$HOME/Downloads/$installer"
[[ $(cat "$HOME/installer-opened") == "./$installer" ]] || fail "wrong installer name"
printf 'different' > "$E/$installer"
if "$HAYATE" transfer push demo "$E/$installer" 2>/dev/null; then fail "overwrote installer"; fi
[[ $(wc -c < "$HOME/Downloads/$installer") == 14 ]] || fail "original installer changed"
cp "$E/$installer" "$E/incomplete.pkg"
if TRUNCATE_UPLOAD=1 "$HAYATE" transfer push demo "$E/incomplete.pkg" 2>/dev/null; then fail "accepted a short transfer"; fi
[[ ! -e "$HOME/Downloads/incomplete.pkg" ]] || fail "published a partial transfer"
if compgen -G "$HOME/Downloads/.wsm-linux.*" >/dev/null; then fail "leaked an upload temp file"; fi
"$HAYATE" transfer push demo "$E/incomplete.pkg" >/dev/null
cmp "$E/incomplete.pkg" "$HOME/Downloads/incomplete.pkg"
[[ $(wc -l < "$HOME/installer-opened") == 1 ]] || fail "unexpected installer launch"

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
"$HAYATE" bench --iterations 5 --json | jqpy '
assert d["iterations"] == d["probe_iterations"] == 5 and d["argv_len"] > 0, d
for operation in ("probe", "plan", "plan_to_json", "json_parse", "argv_copy"):
    times = d[operation]
    assert 0 <= times["min_us"] <= times["median_us"] <= times["p95_us"] <= times["max_us"], times
print("bench ok: plan median %.1f us" % d["plan"]["median_us"])'

step "stop"
"$HAYATE" stop demo --timeout 8
FINAL=$("$HAYATE" status demo --json)
echo "$FINAL" | jqpy '
v = d["vm"]
assert v["alive"] is False, v
assert v["status"] == "stopped", v["status"]
assert v.get("exit_code") == 0, v.get("exit_code")
print("stop ok: status=%s exit_code=%s" % (v["status"], v.get("exit_code")))'

step "stopped install has no ETA"
"$HAYATE" install status demo --json | jqpy 'assert d["phase"] == "stopped" and d["eta_secs"] is None'

step "JSON and interactive app launch conflict before boot in either order"
for order in before after; do
  args=(open demo --start --view --wait 2)
  if [[ $order == before ]]; then args=(--json "${args[@]}"); else args+=(--json); fi
  result=0
  "$HAYATE" "${args[@]}" -- 'Карты' > "$E/failure.log" 2>&1 || result=$?
  [[ $result == 2 ]] && grep -q -- '--view.*--json' "$E/failure.log" || fail "accepted --json $order open --view"
  "$HAYATE" status demo --json | jqpy 'assert not d["vm"]["alive"]'
done

step "a custom disk is monitored but never replaced or mistaken for the local image"
mkdir "$HAYATE_DATA_DIR/vms/custom"
printf local > "$HAYATE_DATA_DIR/vms/custom/disk.qcow2"
printf external > "$E/custom disk.qcow2"
"$HAYATE" plan custom --disk "$E/custom disk.qcow2" --json > "$HAYATE_DATA_DIR/vms/custom/plan.json"
"$HAYATE" install status custom --json | jqpy 'assert d["disk_bytes"] == 8'
for operation in 'disk create custom --force' 'disk resize custom --size +1G' 'disk compact custom' 'snapshot custom restore test'; do
  read -ra args <<< "$operation"
  if HAYATE_QEMU_IMG="$E/bad-img" "$HAYATE" "${args[@]}" > "$E/failure.log" 2>&1; then fail "accepted $operation"; fi
  grep -q 'custom disk' "$E/failure.log" || fail "wrong disk for $operation"
done
[[ $(cat "$HAYATE_DATA_DIR/vms/custom/disk.qcow2") == local && $(cat "$E/custom disk.qcow2") == external ]] || fail "modified wrong disk"

step "invalid or outdated plans never start QEMU"
cp "$E/argv.log" "$E/previous-argv"
for test in memory size ram disk duplicate errors argument nul qmp qmp-type qmp-duplicate; do
  python3 - "$E/active.json" "$test" > "$VM/plan.json" <<'PY'
import json, sys
with open(sys.argv[1]) as source:
    plan = json.load(source)
args, test = plan["argv"], sys.argv[2]
drive = next(index for index, value in enumerate(args) if value.startswith("id=MacHDD,"))
backend = next(index for index, value in enumerate(args) if value.startswith("memory-backend-ram,"))
if test == "memory":
    plan["memory_mib"] = 2147483647
    args[args.index("-m") + 1] = "2147483647M"
    args[backend] = "memory-backend-ram,id=ram,size=2147483647M,share=on"
elif test == "size":
    args.extend(["-m", "8192M"])
elif test == "ram":
    args[backend] += ",size=8192M"
elif test == "disk":
    args[drive] = "id=MacHDD,file=missing-disk.qcow2"
elif test == "duplicate":
    args.extend(["-drive", args[drive]])
elif test == "errors":
    plan["errors"] = ["broken plan"]
elif test == "argument":
    args.append(None)
elif test == "nul":
    args.append("invalid\0option")
elif test == "qmp":
    args[args.index("-qmp") + 1] = "unix:wrong.sock,server=on,wait=off"
elif test == "qmp-type":
    plan["qmp"] = 123
    args[args.index("-qmp") + 1] = "unix:,server=on,wait=off"
elif test == "qmp-duplicate":
    args.extend(["-qmp", args[args.index("-qmp") + 1]])
json.dump(plan, sys.stdout)
PY
  if timeout 4 "$ENGINE" run --plan "$VM/plan.json" > "$E/failure.log" 2>&1; then fail "accepted invalid $test"; fi
  if [[ $test == memory ]]; then grep -q 'not enough memory' "$E/failure.log" || fail "wrong memory diagnostic"; fi
  if [[ $test == qmp* ]]; then grep -q 'QMP' "$E/failure.log" || fail "wrong QMP diagnostic"; fi
  cmp "$E/previous-argv" "$E/argv.log" || fail "QEMU started for invalid $test"
done
cp "$E/active.json" "$VM/plan.json"
mkdir "$E/state-dir"
if timeout 4 "$ENGINE" run --plan "$VM/plan.json" --state "$E/state-dir" > "$E/failure.log" 2>&1; then fail "ignored state write failure"; fi
grep -q 'cannot save VM state' "$E/failure.log" || fail "missing state write diagnostic"
cmp "$E/previous-argv" "$E/argv.log" || fail "QEMU started without a state file"
cmp "$E/original" "$VM/disk.qcow2"

step "saved plan, socket protection and standalone start"
printf preserve > "$VM/qmp.sock"
if "$HAYATE" start demo; then fail "replaced ordinary file at QMP path"; fi
[[ $(cat "$VM/qmp.sock") == preserve ]] || fail "QMP path was modified"
mv "$VM/qmp.sock" "$E/regular-file"
sed 's/aio=threads/aio=io_uring/g' "$E/active.json" > "$VM/plan.json"
"$HAYATE" start demo --json | jqpy 'assert d["started"] and d["qemu_pid"] > 1'
grep -q 'aio=io_uring' "$VM/plan.json" || fail "rewrote saved plan on fallback"
grep -q 'aio=threads' "$VM/vm-state.json" || fail "state omits actual AIO backend"
tail -1 "$E/argv.log" | grep -q 'aio=threads' || fail "custom QEMU probed or offered unverified AIO"
"$HAYATE" stop demo --timeout 8 --json | jqpy 'assert d["stopped"] and not d["forced"]'
cp "$E/active.json" "$VM/plan.json"

step "shortcut prerequisites are checked before boot"
printf '[ssh]\nidentity = "%s/missing-key"\n' "$E" > "$E/no-key.toml"
if "$HAYATE" --config "$E/no-key.toml" open demo --start --wait 2 -- 'Карты' 2> "$E/failure.log"; then fail "started with missing key"; fi
grep -q 'SSH identity not found' "$E/failure.log" || fail "missing key diagnostic"
"$HAYATE" status demo --json | jqpy 'assert not d["vm"]["alive"]'
if HAYATE_SSH="$E/no-key.toml" PATH="$E:$PATH" "$HAYATE" open demo --start --wait 2 -- 'Карты' 2> "$E/failure.log"; then fail "started without SSH"; fi
grep -q 'ssh not found' "$E/failure.log" || fail "missing SSH diagnostic"
"$HAYATE" status demo --json | jqpy 'assert not d["vm"]["alive"]'

step "application shortcuts start a guest without VNC and wait for Remote Login"
"$HAYATE" open --start --view --wait 6 demo -- 'Карты' >/dev/null
[[ -f "$HOME/login-ready" && $(tail -1 "$HOME/opened") == "open -a 'Карты'" ]] || fail "skipped Remote Login or opened the wrong app"
"$HAYATE" stop demo --timeout 8 --json | jqpy 'assert d["stopped"] and not d["already_stopped"]'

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

step "view --start checks viewer, placement and saved display before boot"
printf '#!/bin/sh\nprintf "%%s\\n" "$@" > "$HOME/viewer"\n' > "$E/vncviewer"
chmod +x "$E/vncviewer"
if PATH="$E:$PATH" "$HAYATE" view demo --start 2> "$E/failure.log"; then fail "started without VNC"; fi
grep -q 'no VNC display' "$E/failure.log" || fail "missing VNC diagnostic"
python3 - "$VM/plan.json" <<'PY'
import json, sys
with open(sys.argv[1]) as source:
    plan = json.load(source)
plan["vnc"] = "127.0.0.1:3"
plan["argv"] += ["-vnc", plan["vnc"]]
with open(sys.argv[1], "w") as target:
    json.dump(plan, target)
PY
if PATH="$E:$PATH" "$HAYATE" view demo; then fail "view booted without --start"; fi
if PATH="$E:$PATH" "$HAYATE" view demo --start --size 0x768; then fail "invalid viewer size"; fi
if PATH="$E:$PATH" HYPRLAND_INSTANCE_SIGNATURE=test "$HAYATE" view demo --start --monitor 'bad]'; then fail "invalid monitor"; fi
touch "$HOME/vncviewer"
if PATH="$HOME" "$HAYATE" view demo --start --json > "$E/no-viewer.json"; then fail "started without viewer"; fi
jqpy 'assert d["viewer"] is None and d["vnc"] == "127.0.0.1:5903"' < "$E/no-viewer.json"
if DBUS_SESSION_BUS_ADDRESS="unix:path=$E/no-bus" HAYATE_VNCVIEWER="$HOME/vncviewer" HAYATE_WLVNCC="$HOME/vncviewer" \
  HAYATE_GVNCVIEWER="$HOME/vncviewer" HAYATE_REMMINA="$HOME/vncviewer" HAYATE_KRDC="$HOME/vncviewer" \
  "$HAYATE" open --start --view --wait 2 demo -- 'Карты' 2> "$E/failure.log"; then fail "shortcut started without viewer"; fi
grep -q 'no VNC viewer' "$E/failure.log" || fail "shortcut missing viewer diagnostic"
"$HAYATE" status demo --json | jqpy 'assert not d["vm"]["alive"]'
PATH="$E:$PATH" "$HAYATE" view demo --start --size 1024x768 --json | jqpy 'assert d["viewer"] == "vncviewer" and d["vnc"] == "127.0.0.1:5903"'
for _ in $(seq 1 50); do [[ -s "$HOME/viewer" ]] && break; sleep 0.05; done
grep -Fxq -- '-geometry=1024x768' "$HOME/viewer" || fail "wrong viewer geometry"
grep -Fxq '127.0.0.1::5903' "$HOME/viewer" || fail "wrong viewer endpoint"
"$HAYATE" stop demo --timeout 8 --json | jqpy 'assert d["stopped"] and not d["already_stopped"]'

step "application shortcut starts a VNC guest and opens its display"
: > "$HOME/viewer"
PATH="$E:$PATH" "$HAYATE" open --start --view --wait 6 demo -- 'Заметки' >/dev/null
for _ in $(seq 1 50); do [[ -s "$HOME/viewer" ]] && break; sleep 0.05; done
grep -Fxq '127.0.0.1::5903' "$HOME/viewer" || fail "shortcut opened the wrong display"
[[ $(tail -1 "$HOME/opened") == "open -a 'Заметки'" ]] || fail "VNC shortcut opened the wrong app"
"$HAYATE" stop demo --timeout 8 --json | jqpy 'assert d["stopped"] and not d["already_stopped"]'

step "a socket and vCPU threads without a QMP reply are not readiness"
if FAKE_QMP_SILENT=1 "$HAYATE" up demo --detach > "$E/failure.log" 2>&1; then fail "accepted silent QMP"; fi
grep -q 'failed to start' "$E/failure.log" || fail "missing QMP failure diagnostic"

step "startup failure before QMP or vCPU readiness"
printf '#!/bin/sh\nsleep 0.4\nexit 1\n' > "$E/not-ready"
chmod +x "$E/not-ready"
if "$HAYATE" up demo --detach --qemu-bin "$E/not-ready" > "$E/failure.log" 2>&1; then
  fail "premature startup success"
fi
grep -q 'failed to start' "$E/failure.log" || fail "missing startup diagnostics"

step "all e2e checks passed"
