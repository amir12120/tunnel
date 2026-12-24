#!/usr/bin/env bash
# End-to-end smoke test on Linux: runs the real Tunnel binary as the Iran entry
# server and as the foreign relay with a fake VPN panel. The tunnel data path
# uses IPv6 loopback (::1). Covers TCP, UDP, TCP+UDP on one public port, 100
# parallel connections, status JSON on both sides, add/edit/delete tunnel and
# stop.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN="${TUNNEL_BIN:-$ROOT/target/release/tunnel}"
if [ ! -x "$BIN" ]; then
  BIN="$ROOT/target/debug/tunnel"
fi
[ -x "$BIN" ] || { echo "Build the binary first: cargo build --release"; exit 1; }

WORK="${SMOKE_WORK:-$(mktemp -d /tmp/tunnel-smoke.XXXXXX)}"
ENTRY_PID=""
RELAY_PID=""
PANEL_PID=""

cleanup() {
  [ -n "$RELAY_PID" ] && kill "$RELAY_PID" 2>/dev/null || true
  [ -n "$ENTRY_PID" ] && kill "$ENTRY_PID" 2>/dev/null || true
  [ -n "$PANEL_PID" ] && kill "$PANEL_PID" 2>/dev/null || true
  [ -z "${SMOKE_WORK:-}" ] && rm -rf "$WORK"
  return 0
}
trap cleanup EXIT

log() { printf '== %s\n' "$*"; }
fail() {
  printf 'SMOKE FAILED: %s\n' "$*" >&2
  for file in "$WORK"/*.out "$WORK"/*.log; do
    if [ -f "$file" ]; then
      printf -- '--- %s\n' "$file"
      tail -n 40 "$file"
    fi
  done
  exit 1
}

log "check IPv6 loopback (::1)"
python3 - <<'PY' || fail "IPv6 loopback ::1 is not available on this host"
import socket

sock = socket.socket(socket.AF_INET6, socket.SOCK_STREAM)
sock.bind(("::1", 0))
sock.close()
PY

mkdir -p "$WORK/iran/etc" "$WORK/foreign/etc"

cat >"$WORK/panel.py" <<'PY'
"""Fake VPN panel: HTTP on 18180, TCP echo and UDP echo on 18190.

The panel ports differ from the public ports (18080, 18090) because the panel
and the entry server run on one machine here, and the entry server binds its
public ports on :: (dual stack), which overlaps 127.0.0.1 on the same port.
"""
import http.server
import socket
import socketserver
import threading


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"TUNNEL-OK"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        return


class Server(socketserver.ThreadingTCPServer):
    allow_reuse_address = True
    daemon_threads = True


def handle_tcp(conn):
    try:
        while True:
            data = conn.recv(65536)
            if not data:
                break
            conn.sendall(b"TCP:" + data)
    except OSError:
        pass
    finally:
        conn.close()


def tcp_echo(port):
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", port))
    srv.listen(256)
    while True:
        conn, _addr = srv.accept()
        threading.Thread(target=handle_tcp, args=(conn,), daemon=True).start()


def udp_echo(port):
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.bind(("127.0.0.1", port))
    while True:
        data, addr = sock.recvfrom(65535)
        sock.sendto(b"UDP:" + data, addr)


threading.Thread(target=lambda: Server(("127.0.0.1", 18180), Handler).serve_forever(), daemon=True).start()
threading.Thread(target=tcp_echo, args=(18190,), daemon=True).start()
threading.Thread(target=udp_echo, args=(18190,), daemon=True).start()
threading.Event().wait()
PY

log "start the fake VPN panel on 127.0.0.1"
python3 "$WORK/panel.py" >"$WORK/panel.out" 2>&1 &
PANEL_PID=$!
sleep 1

iran() { TUNNEL_ETC="$WORK/iran/etc" TUNNEL_STATE="$WORK/iran/state" TUNNEL_LOG="$WORK/iran/log" "$BIN" "$@"; }
foreign() { TUNNEL_ETC="$WORK/foreign/etc" TUNNEL_STATE="$WORK/foreign/state" TUNNEL_LOG="$WORK/foreign/log" "$BIN" "$@"; }

log "configure the Iran entry server"
iran setup --role iran --public-addr ::1 --tunnel-port 17000 --api-port 17500 --no-service \
  >"$WORK/iran.setup" 2>&1 || { cat "$WORK/iran.setup"; fail "iran setup"; }
PAIR=$(iran pair)
printf '%s\n' "$PAIR" | grep -q '^tunnel://' || fail "pairing code is missing"
grep -q 'role = "iran"' "$WORK/iran/etc/config.toml" || fail "iran config"

log "configure the foreign panel server from the pairing code"
foreign setup --role foreign --pair "$PAIR" --api-port 17400 --no-service \
  >"$WORK/foreign.setup" 2>&1 || { cat "$WORK/foreign.setup"; fail "foreign setup"; }
grep -q 'foreign_addr = "::1"' "$WORK/foreign/etc/config.toml" || fail "foreign address"
grep -q 'tunnel_port = 17000' "$WORK/foreign/etc/config.toml" || fail "foreign tunnel port"

log "add two inbounds: TCP only and TCP+UDP on the same port"
foreign new --name vless-443 --local 18180 --remote 18080 --proto tcp >/dev/null || fail "new vless-443"
foreign new --name dual-18090 --local 18190 --remote 18090 --proto both >/dev/null || fail "new dual-18090"
grep -q 'name = "vless-443"' "$WORK/foreign/etc/config.toml" || fail "vless-443 in config"
grep -q 'name = "dual-18090"' "$WORK/foreign/etc/config.toml" || fail "dual-18090 in config"

start_entry() {
  # Run the binary directly here: $! must be the tunnel process itself, so
  # stop_relay really closes the relay (a shell function would add a subshell).
  TUNNEL_ETC="$WORK/iran/etc" TUNNEL_STATE="$WORK/iran/state" TUNNEL_LOG="$WORK/iran/log" \
    "$BIN" run >>"$WORK/entry.out" 2>&1 &
  ENTRY_PID=$!
}
start_relay() {
  TUNNEL_ETC="$WORK/foreign/etc" TUNNEL_STATE="$WORK/foreign/state" TUNNEL_LOG="$WORK/foreign/log" \
    "$BIN" run >>"$WORK/relay.out" 2>&1 &
  RELAY_PID=$!
}
stop_relay() {
  if [ -n "$RELAY_PID" ]; then
    kill "$RELAY_PID" 2>/dev/null || true
    wait "$RELAY_PID" 2>/dev/null || true
  fi
  RELAY_PID=""
  sleep 0.4
}
restart_relay() {
  stop_relay
  start_relay
}

wait_tcp() {
  python3 - "$1" "$2" "$3" <<'PY'
import socket
import sys
import time

host, port, tries = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
for _ in range(tries):
    try:
        socket.create_connection((host, port), timeout=1).close()
        sys.exit(0)
    except OSError:
        time.sleep(0.5)
sys.exit(1)
PY
}

wait_closed() {
  python3 - "$1" "$2" "$3" <<'PY'
import socket
import sys
import time

host, port, tries = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
for _ in range(tries):
    try:
        socket.create_connection((host, port), timeout=1).close()
    except OSError:
        sys.exit(0)
    time.sleep(0.5)
sys.exit(1)
PY
}

check_http() {
  python3 - "$1" "$2" <<'PY'
import sys
import time
import urllib.request

url, tries = sys.argv[1], int(sys.argv[2])
for _ in range(tries):
    try:
        with urllib.request.urlopen(url, timeout=3) as response:
            if response.read().decode() == "TUNNEL-OK":
                sys.exit(0)
    except OSError:
        pass
    time.sleep(0.5)
sys.exit(1)
PY
}

check_tcp() {
  python3 - "$1" "$2" <<'PY'
import socket
import sys

host, port = sys.argv[1], int(sys.argv[2])
sock = socket.create_connection((host, port), timeout=5)
sock.settimeout(5)
sock.sendall(b"ping")
data = sock.recv(64)
sock.close()
if data != b"TCP:ping":
    raise SystemExit("bad tcp payload: %r" % data)
PY
}

check_udp() {
  python3 - "$1" "$2" <<'PY'
import socket
import sys

host, port = sys.argv[1], int(sys.argv[2])
sock = socket.socket(socket.AF_INET6, socket.SOCK_DGRAM)
sock.settimeout(2)
for _attempt in range(10):
    sock.sendto(b"ping", (host, port))
    try:
        data, _addr = sock.recvfrom(2048)
    except socket.timeout:
        continue
    if data != b"UDP:ping":
        raise SystemExit("bad udp payload: %r" % data)
    sys.exit(0)
sys.exit(1)
PY
}

log "start the entry server (Iran) and the relay (foreign)"
start_entry
sleep 0.8
start_relay

log "wait for the public ports on Iran (IPv6 ::1)"
wait_tcp ::1 18080 60 || fail "public TCP port 18080 did not open on Iran"
wait_tcp ::1 18090 60 || fail "public TCP port 18090 did not open on Iran"
sleep 1

log "check TCP (HTTP panel) through the IPv6 tunnel"
check_http "http://[::1]:18080/" 30 || fail "HTTP through the tunnel"

log "check TCP echo through the both-protocol tunnel"
check_tcp ::1 18090 || fail "TCP echo through the tunnel"

log "check UDP echo through the both-protocol tunnel"
check_udp ::1 18090 || fail "UDP echo through the tunnel"

log "check status JSON on both sides"

# Save the raw admin answer and the listeners that own the API ports, so a
# failure shows what the status command really saw.
dump_admin() {
  python3 - "$1" <<'PY' >"$WORK/admin-raw.out" 2>&1 || true
import socket
import sys

port = int(sys.argv[1])
try:
    sock = socket.create_connection(("127.0.0.1", port), timeout=2)
    sock.settimeout(2)
    sock.sendall(b"GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
    data = b""
    while True:
        part = sock.recv(65536)
        if not part:
            break
        data += part
    print("port", port, "raw:", data.decode(errors="replace"))
except OSError as exc:
    print("port", port, "error:", exc)
PY
  ss -ltnp 2>/dev/null | grep -E '17400|17500' >>"$WORK/admin-raw.out" 2>&1 || true
}

check_foreign_status() {
  foreign status --json >"$WORK/f-status.json"
  python3 - "$WORK/f-status.json" <<'PY'
import json
import sys

data = json.load(open(sys.argv[1]))
assert data["role"] == "foreign", data
assert data["api"] is True, data
assert data["connected"] is True, data
names = {item["name"]: item for item in data["proxies"]}
for name in ("vless-443-tcp", "dual-18090-tcp", "dual-18090-udp"):
    assert name in names, sorted(names)
    assert names[name]["online"] is True, names[name]
assert all(t["panel_up"] is True for t in data["tunnels"]), data["tunnels"]
print("foreign status ok:", sorted(names))
PY
}

for attempt in 1 2 3 4 5 6 7 8 9 10; do
  if check_foreign_status; then break; fi
  if [ "$attempt" -eq 10 ]; then
    dump_admin 17400
    fail "foreign status"
  fi
  sleep 0.5
done

check_iran_status() {
  iran status --json >"$WORK/i-status.json"
  python3 - "$WORK/i-status.json" <<'PY'
import json
import sys

data = json.load(open(sys.argv[1]))
assert data["role"] == "iran", data
assert data["api"] is True, data
assert data["connected"] is True, data
assert data["public_addr"] == "::1", data
online = {item["name"] for item in data["proxies"] if item["online"]}
assert {"vless-443-tcp", "dual-18090-tcp", "dual-18090-udp"}.issubset(online), online
print("iran status ok:", sorted(online))
PY
}

for attempt in 1 2 3 4 5 6 7 8 9 10; do
  if check_iran_status; then break; fi
  if [ "$attempt" -eq 10 ]; then
    dump_admin 17500
    fail "iran status"
  fi
  sleep 0.5
done

log "check 100 connections at the same time through the tunnel"
python3 - <<'PY' || fail "many connections"
import concurrent.futures
import socket


def one(index):
    sock = socket.create_connection(("::1", 18090), timeout=15)
    sock.settimeout(15)
    message = ("conn-%d" % index).encode()
    sock.sendall(message)
    data = sock.recv(64)
    sock.close()
    if data != b"TCP:" + message:
        raise AssertionError("bad answer: %r" % data)
    return index


with concurrent.futures.ThreadPoolExecutor(max_workers=50) as pool:
    results = list(pool.map(one, range(100)))
assert len(results) == 100
print("100 parallel TCP connections ok")
PY

log "add a tunnel, edit it, then delete one tunnel"
foreign new --name extra --local 18190 --remote 18092 --proto both >/dev/null || fail "new extra"
restart_relay
wait_tcp ::1 18092 60 || fail "new tunnel port 18092 did not open"
check_tcp ::1 18092 || fail "TCP on new tunnel"
check_udp ::1 18092 || fail "UDP on new tunnel"

foreign edit extra --remote 18094 >/dev/null || fail "edit extra"
restart_relay
wait_tcp ::1 18094 60 || fail "edited tunnel port 18094 did not open"
wait_closed ::1 18092 30 || fail "old public port 18092 stayed open after edit"
check_tcp ::1 18094 || fail "TCP on edited tunnel"
check_udp ::1 18094 || fail "UDP on edited tunnel"

foreign delete vless-443 --yes >/dev/null || fail "delete vless-443"
restart_relay
wait_closed ::1 18080 30 || fail "deleted tunnel port 18080 stayed open"
check_tcp ::1 18094 || fail "tunnel stopped working after delete"

log "check the menu: status, list, logs, tuning, config"
printf '1\n5\n9\n12\nverify\n12\nshow\n12\non\n12\noff\n12\ninterval\n30\n12\nbbr\nn\n12\nbbr\ny\n12\nmtu\ny\n12\nnow\n12\nrollback\n13\n0\n' \
  | foreign >"$WORK/menu.out" 2>&1 || fail "menu options"
for want in \
  'TUNNEL' \
  'dual-18090' \
  'tunnel.log' \
  'BBR in this kernel:' \
  'No tuning report yet' \
  'Hourly tuning is on.' \
  'Hourly tuning is off.' \
  'Tuning runs every 30 minutes.' \
  'BBR is off.' \
  'BBR is on.' \
  'MTU probing is on.' \
  'Run tuning with sudo: sudo tunnel tune --apply' \
  'Run rollback with sudo: sudo tunnel tune --rollback' \
  'Token length:'
  do
  grep -q "$want" "$WORK/menu.out" || { cat "$WORK/menu.out"; fail "menu output is missing: $want"; }
done
printf '6\n7\n8\n14\n15\n0\n' | foreign >"$WORK/menu-guards.out" 2>&1 || fail "menu guards"
for want in \
  'Tunnel service is not installed' \
  'Run update with sudo: sudo tunnel update' \
  'Run uninstall with sudo: sudo tunnel uninstall'
do
  grep -q "$want" "$WORK/menu-guards.out" || { cat "$WORK/menu-guards.out"; fail "menu guard is missing: $want"; }
done

log "add a tunnel from the menu and use it through the tunnel"
printf '2\n18180\n18096\nmenu-add\ntcp\n0\n' | foreign >"$WORK/menu-new.out" 2>&1 || fail "menu new"
grep -q "Tunnel 'menu-add' added" "$WORK/menu-new.out" || { cat "$WORK/menu-new.out"; fail "menu new message"; }
restart_relay
wait_tcp ::1 18096 60 || fail "menu tunnel port 18096 did not open"
check_http "http://[::1]:18096/" 30 || fail "HTTP through the menu tunnel"

printf '3\nmenu-add\nmenu-edit\n18190\n18098\nboth\n0\n' | foreign >"$WORK/menu-edit.out" 2>&1 || fail "menu edit"
grep -q "Tunnel 'menu-edit' updated" "$WORK/menu-edit.out" || { cat "$WORK/menu-edit.out"; fail "menu edit message"; }
restart_relay
wait_tcp ::1 18098 60 || fail "menu edited port 18098 did not open"
wait_closed ::1 18096 30 || fail "menu old port 18096 stayed open"
check_tcp ::1 18098 || fail "TCP on the menu tunnel"
check_udp ::1 18098 || fail "UDP on the menu tunnel"

printf '4\nmenu-edit\ny\n0\n' | foreign >"$WORK/menu-del.out" 2>&1 || fail "menu delete"
grep -q "Tunnel 'menu-edit' deleted" "$WORK/menu-del.out" || { cat "$WORK/menu-del.out"; fail "menu delete message"; }
restart_relay
wait_closed ::1 18098 30 || fail "menu deleted port 18098 stayed open"

log "add many tunnels at once from the menu (comma-separated, same port on both servers)"
printf '2\n18091,18093\ntcp\n0\n' | foreign >"$WORK/menu-bulk1.out" 2>&1 || fail "menu bulk tcp"
grep -q "Batch result: 2 added, 0 updated, 0 unchanged, 0 failed." "$WORK/menu-bulk1.out" || { cat "$WORK/menu-bulk1.out"; fail "menu bulk tcp result"; }
grep -q "Added tunnel 'vpn-18091': public 18091/tcp on the Iran server -> panel 127.0.0.1:18091 on the foreign server." "$WORK/menu-bulk1.out" || { cat "$WORK/menu-bulk1.out"; fail "menu bulk tcp tunnel"; }
printf '2\n18091,18093\nudp\n0\n' | foreign >"$WORK/menu-bulk2.out" 2>&1 || fail "menu bulk udp"
grep -q "Batch result: 0 added, 2 updated, 0 unchanged, 0 failed." "$WORK/menu-bulk2.out" || { cat "$WORK/menu-bulk2.out"; fail "menu bulk udp result"; }
grep -q "Updated tunnel 'vpn-18091' to both" "$WORK/menu-bulk2.out" || { cat "$WORK/menu-bulk2.out"; fail "menu bulk udp tunnel"; }
printf '2\n18093,18095\nboth\n0\n' | foreign >"$WORK/menu-bulk3.out" 2>&1 || fail "menu bulk both"
grep -q "Batch result: 1 added, 0 updated, 1 unchanged, 0 failed." "$WORK/menu-bulk3.out" || { cat "$WORK/menu-bulk3.out"; fail "menu bulk both result"; }
grep -q "Added tunnel 'vpn-18095': public 18095/both" "$WORK/menu-bulk3.out" || { cat "$WORK/menu-bulk3.out"; fail "menu bulk both tunnel"; }
for name in vpn-18091 vpn-18093 vpn-18095; do
  grep -A3 "name = \"$name\"" "$WORK/foreign/etc/config.toml" | grep -q 'proto = "both"' \
    || { cat "$WORK/foreign/etc/config.toml"; fail "bulk tunnel $name is not both"; }
done
# Point the bulk tunnels at the fake panel (the panel and entry share one host
# here, so the panel port differs from the public port) and use them live.
foreign edit vpn-18091 --local 18190 >/dev/null || fail "edit vpn-18091"
foreign edit vpn-18095 --local 18190 >/dev/null || fail "edit vpn-18095"
restart_relay
wait_tcp ::1 18091 60 || fail "bulk tunnel port 18091 did not open"
wait_tcp ::1 18095 60 || fail "bulk tunnel port 18095 did not open"
check_tcp ::1 18091 || fail "TCP on bulk tunnel 18091"
check_udp ::1 18091 || fail "UDP on bulk tunnel 18091"
check_tcp ::1 18095 || fail "TCP on bulk tunnel 18095"
check_udp ::1 18095 || fail "UDP on bulk tunnel 18095"

log "stop the relay and confirm the public port closes"
stop_relay
wait_closed ::1 18094 30 || fail "public port stayed open after the relay stopped"

log "smoke test passed"
