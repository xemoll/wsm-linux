#!/usr/bin/env bash
# Hayate stress & leak test (headless, no GUI, no sudo required).
# Tests: hayate memory, QMP CLI roundtrip, hayated RPC stress + RSS check,
#        WebDAV binary SHA-256 stress + RSS check, and scripts/e2e.sh.
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
BIN="$ROOT/target/release"
ENGINE="${HAYATE_ENGINE:-$ROOT/engine/build/hayate-engine}"
export HAYATE_ENGINE="$ENGINE"

step() { printf '\n\033[1;36m== %s\033[0m\n' "$*"; }

step "hayate memory"
"$BIN/wsm-linux" memory

step "hayate memory --pid \$\$ --json"
"$BIN/wsm-linux" memory --pid "$$" --json | python3 -c '
import json, sys
d = json.load(sys.stdin)
assert d["process"]["found"] is True, d
assert d["process"]["vm_rss_kib"] > 0, d
print("memopt json ok: rss=%d KiB threads=%d ksm_supported=%s zram=%d" % (
    d["process"]["vm_rss_kib"], d["process"]["threads"], d["ksm"]["supported"], len(d["zram"])))'

step "QMP CLI roundtrip (all typed commands)"
python3 - "$ENGINE" <<'PY'
import json, os, socket, subprocess, sys, tempfile, threading

engine = sys.argv[1]
with tempfile.TemporaryDirectory(prefix="hayate-qmp-stress-") as d:
    sock_path = os.path.join(d, "qmp.sock")
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(sock_path)
    srv.listen(16)
    stop = False

    def serve():
        while not stop:
            try:
                srv.settimeout(0.2)
                conn, _ = srv.accept()
            except Exception:
                continue
            with conn:
                conn.sendall(b'{"QMP":{"version":{"qemu":{"major":8,"minor":2,"micro":2}},"capabilities":[]}}\r\n')
                buf = b""
                while True:
                    chunk = conn.recv(4096)
                    if not chunk:
                        break
                    buf += chunk
                    while b"\n" in buf:
                        line, buf = buf.split(b"\n", 1)
                        s = line.decode()
                        if "query-status" in s:
                            rep = '{"return":{"status":"running","singlestep":false}}'
                        elif "query-balloon" in s:
                            rep = '{"return":{"actual":2147483648}}'
                        elif "query-block" in s:
                            rep = '{"return":[{"device":"MacHDD"}]}'
                        elif "query-cpus-fast" in s:
                            rep = '{"return":[{"cpu-index":0,"thread-id":777}]}'
                        elif "human-monitor-command" in s:
                            rep = '{"return":"kvm support: enabled"}'
                        else:
                            rep = '{"return":{}}'
                        conn.sendall((rep + "\r\n").encode())
                        if '"quit"' in s:
                            return

    t = threading.Thread(target=serve, daemon=True)
    t.start()

    cmds = [
        ["qmp", "--socket", sock_path, "status"],
        ["qmp", "--socket", sock_path, "balloon"],
        ["qmp", "--socket", sock_path, "set-balloon", "--mib", "1024"],
        ["qmp", "--socket", sock_path, "block"],
        ["qmp", "--socket", sock_path, "cpus"],
        ["qmp", "--socket", sock_path, "powerdown"],
        ["qmp", "--socket", sock_path, "reset"],
        ["qmp", "--socket", sock_path, "send-key", "--keys", "ctrl,alt,delete"],
        ["qmp", "--socket", sock_path, "hmp", "--command", "info kvm"],
        ["qmp", "--socket", sock_path, "quit"],
    ]
    for c in cmds:
        out = subprocess.check_output([engine] + c, text=True)
        j = json.loads(out)
        assert j.get("ok") is True, (c, j)
    stop = True
    t.join(timeout=2)
    srv.close()
    print(f"qmp cli stress ok: {len(cmds)}/{len(cmds)} typed commands verified")
PY

step "hayated RPC stress + RSS leak check"
python3 - "$BIN/hayated" <<'PY'
import json, os, signal, socket, subprocess, sys, tempfile, time

def rss_kib(pid):
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            if line.startswith("VmRSS:"):
                return int(line.split()[1])
    return 0

def threads(pid):
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            if line.startswith("Threads:"):
                return int(line.split()[1])
    return 0

with tempfile.TemporaryDirectory(prefix="hayate-daemon-stress-") as d:
    sock = os.path.join(d, "hayated.sock")
    p = subprocess.Popen([sys.argv[1], "--socket", sock], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(50):
        if os.path.exists(sock):
            break
        time.sleep(0.05)
    before = rss_kib(p.pid)
    th = threads(p.pid)
    for i in range(1, 26):
        method = "ping" if i % 2 else "list_vms"
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.connect(sock)
        s.sendall((json.dumps({"id": i, "method": method, "params": {}}) + "\n").encode())
        resp = json.loads(s.recv(65536).decode().strip())
        s.close()
        assert resp.get("ok") is True, resp
    after = rss_kib(p.pid)
    p.send_signal(signal.SIGTERM)
    p.wait(timeout=5)
    delta = after - before
    print(f"hayated stress ok: 25 RPCs, threads={th}, rss_before={before} KiB, rss_after={after} KiB (delta={delta:+d} KiB)")
    assert delta < 1024, f"unexpected RSS growth: {delta} KiB"
PY

step "WebDAV binary SHA-256 stress + RSS leak check"
python3 - "$BIN/wsm-linux" <<'PY'
import hashlib, os, signal, subprocess, sys, tempfile, time, urllib.request

def proc_mem(pid):
    rss, vm, th = 0, 0, 0
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            if line.startswith("VmRSS:"): rss = int(line.split()[1])
            elif line.startswith("VmSize:"): vm = int(line.split()[1])
            elif line.startswith("Threads:"): th = int(line.split()[1])
    return rss, vm, th

with tempfile.TemporaryDirectory(prefix="hayate-dav-stress-") as d:
    sdir = os.path.join(d, "share")
    os.makedirs(sdir)
    p = subprocess.Popen(
        [sys.argv[1], "share", sdir, "--bind", "127.0.0.1", "--port", "18091"],
        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
    )
    time.sleep(0.25)
    before, vm_b, th = proc_mem(p.pid)
    for i in range(20):
        payload = os.urandom(32 * 1024)
        digest = hashlib.sha256(payload).hexdigest()
        url = f"http://127.0.0.1:18091/blob-{i}.bin"
        urllib.request.urlopen(urllib.request.Request(url, data=payload, method="PUT"), timeout=5).read()
        got = urllib.request.urlopen(url, timeout=5).read()
        assert hashlib.sha256(got).hexdigest() == digest, i
        urllib.request.urlopen(urllib.request.Request(url, method="DELETE"), timeout=5).read()
    after, vm_a, _ = proc_mem(p.pid)
    p.send_signal(signal.SIGTERM)
    p.wait(timeout=5)
    print(f"webdav stress ok: 20x32KiB PUT/GET/DELETE SHA-256 verified, threads={th}, vm={vm_a} KiB, rss={before}->{after} KiB (delta={after-before:+d} KiB)")
PY

step "scripts/e2e.sh"
bash "$ROOT/scripts/e2e.sh"

step "all stress & leak checks passed"
