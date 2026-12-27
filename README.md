# Tunnel

Reverse tunnel between an **Iran entry server** and a **foreign panel server**, carried over **IPv6**.
TCP and UDP inbounds, many inbounds at the same time, high connection count, written in **Rust + Tokio** as one binary.

Persian translation: [README.fa.md](README.fa.md) · BBRv3 report (Persian): [docs/BBRv3.md](docs/BBRv3.md)

## How it works

```
User --TCP/UDP--> Iran entry server (:public_port, IPv6 listener)
                       |
                       | multiplexed pool over IPv6 (:tunnel_port, TCP or WebSocket)
                       v
                  Foreign panel server  --> 127.0.0.1:local_port (your VPN panel inbound)
```

* The **Iran server** (`iran`) is the entry point. Users connect to its public ports. It listens on the tunnel port (default `7000`, dual-stack `::`) and on each public port of your inbounds.
* The **foreign server** (`foreign`) is the panel server. It dials the Iran server on its IPv6 address and keeps the tunnel open.
* One **tunnel** is one panel inbound: a name, a panel port, a public port on Iran and a protocol (`tcp`, `udp` or `both`).
  A tunnel with `proto = "both"` opens the **same public port for TCP and UDP at the same time**.
* No limit on the number of inbounds (up to 5000 per server). A port can be reused across protocols.
* **Multiplexed pool**: one or more connections between the two servers carry every service; there is no separate connection between the servers for each user connection or each tunnel (`src/mux.rs`). `tunnel setting --pool N` (1-8, default 2) or menu option 10 (Edit settings) keeps N connections open; the Iran server puts each new stream on the least loaded one.
* **Transport**: our own **WebSocket** (`ws`, default, RFC 6455, `src/ws.rs`, no external WebSocket library) or plain **TCP** (`tcp`). Both use the same tunnel port: the Iran server detects `GET ` (WebSocket) or `{` (raw JSON handshake). Set it on the foreign server with `tunnel setting --transport tcp|ws` or in the menu with option 10 (Edit settings).
* **TCP**: each user connection is a stream in that multiplexed connection; data is copied in 32 KB frames, `TCP_NODELAY`, no TLS wrapper.
* **UDP**: real datagram model. Each datagram keeps its boundary (one frame per datagram, never a byte stream). Each user address gets a session with a 120 s idle timeout (max 100 000 sessions per UDP inbound).
* **Backpressure and buffers**: every stream and UDP session has a 4 MiB byte window per direction (a single stream can keep `window / RTT` bytes moving; at 150 ms RTT about 220 Mbps). A sender waits when its window is used up; received data waits in a per-stream queue that this window bounds, so RAM does not grow without limit under load. The connection reader uses a 64 KB buffer. Frames waiting for the writer (up to 128 frames) are coalesced into one write call of up to 128 KB, so the tunnel does not make one system call per frame. Socket buffers stay with kernel auto-tuning (`tunnel tune` raises the rmem/wmem limits); the tunnel does not set `SO_SNDBUF`/`SO_RCVBUF`.
* **Reconnect**: the relay reconnects by itself after a drop. Public ports and UDP sessions stay alive for a 6 s grace period; when both processes are still running (for example a short network break), UDP sessions are re-attached to the new connection with the same panel socket. TCP connections of users break on a connection drop and reconnect from the client.
* **MTU and packet size**: the tunnel runs over TCP, so the kernel segments frames to the path MTU (no IP fragmentation of tunnel frames). UDP datagrams are never fragmented by the tunnel itself; `udp_packet_size` (default 1500) is the largest UDP payload the Iran server forwards, larger datagrams are dropped. `tunnel tune` probes the IPv6 path MTU (1280-1500) and sets the interface MTU.
* Security: every connection is authenticated with the shared token from the pairing code (constant-time compare). The admin API listens on `127.0.0.1` only.

## Install

On each Linux server (amd64 or arm64), as root:

```bash
curl -fsSL https://raw.githubusercontent.com/amir12120/tunnel/main/install.sh | sudo bash
```

Do not use `sudo bash <(curl ...)`. `sudo` closes the file descriptor of the process substitution, so bash fails with `/dev/fd/63: No such file or directory` and curl fails with error 23.

The installer first checks the system and prerequisites. If a required tool is missing (`curl`, `tar`, `gzip`, `sha256sum`, `awk`, `sed`, `grep`, `ip`, `ping`, `sysctl`, `modprobe`, `ss`), it installs it with the server's package manager (`apt`, `dnf`, `yum`, `apk`, `zypper` or `pacman`) before anything else. It also checks IPv6 and shows a warning when IPv6 is disabled.
Then it downloads the release binary, verifies its checksum, installs it, shows the BBR/BBRv3 check, configures the server and opens the menu.
If stdin is a pipe, the questions use `/dev/tty`.

### Iran entry server

```bash
curl -fsSL https://raw.githubusercontent.com/amir12120/tunnel/main/install.sh | sudo bash -s -- --role iran --public-addr 2001:db8::1 --tunnel-port 7000
```

If you downloaded `install.sh` to a file, use `sudo bash install.sh --role iran ...` with the same options.

* `--public-addr`: public IPv6 address of this server (put in the pairing code).
* `--tunnel-port`: port the foreign server connects to (default `7000`).

Then copy the pairing code: `sudo tunnel pair` (or menu option 7 on the Iran server).

### Foreign panel server

```bash
curl -fsSL https://raw.githubusercontent.com/amir12120/tunnel/main/install.sh | sudo bash -s -- --role foreign --pair 'tunnel://...'
```

or later: `sudo tunnel connect 'tunnel://...'`.

### What the installer creates

| Path | Purpose |
| --- | --- |
| `/opt/tunnel/bin/tunnel` | the Rust binary |
| `/usr/local/bin/tunnel` | command wrapper (`sudo tunnel ...`) |
| `/etc/tunnel/config.toml` | configuration (root only, mode 0700 directory) |
| `/var/lib/tunnel/` | state files (tuning report, MTU, tuning backups) |
| `/var/log/tunnel/tunnel.log` | service log |
| `/etc/systemd/system/tunnel.service` | the service (`tunnel run`), `LimitNOFILE=1048576`, restart always |
| `/etc/systemd/system/tunnel-tune.service` + `tunnel-tune.timer` | network tuning at boot and every 60 minutes |

The menu is shown after install and again with `sudo tunnel`.

## Menu

The menu on the Iran server has only the options that work there. Tunnel management (new, edit, delete, list) is on the foreign server only: the foreign server sends its tunnel list and the Iran server opens those public ports.

| Iran | Foreign | Action |
| --- | --- | --- |
| 1 | 1 | Status |
| - | 2 | New tunnel (one port, or a comma-separated list; each port becomes a `vpn-<port>` tunnel with the same port on both servers) |
| - | 3 | Edit tunnel (opens a submenu for the selected tunnel: name, panel port, public port, protocol; 0 = back to main menu) |
| - | 4 | Delete tunnel |
| - | 5 | List tunnels |
| 2 | 6 | Start |
| 3 | 7 | Stop |
| 4 | 8 | Restart |
| 5 | 9 | Logs |
| 6 | 10 | Edit settings (opens a submenu: tunnel port, peer IPv6, token, and on the foreign server transport and pool; 0 = back to main menu) |
| 7 | 11 | Show pairing code (Iran) / Connect with pairing code (foreign) |
| 8 | 12 | Network tuning (BBR, sysctl, MTU; opens a submenu: apply now, verify, rollback, show last report, hourly tuning, interval, BBR, MTU probing; 0 = back to main menu) |
| 9 | 13 | Show config file |
| 10 | 14 | Update from GitHub |
| 11 | 15 | Uninstall Tunnel |
| 0 | 0 | Exit |

## Commands

```text
tunnel setup   --role iran|foreign [--pair CODE | --server IPv6 --port N --token T]
               [--public-addr IPv6] [--tunnel-port N] [--bind-addr ADDR] [--no-service]
tunnel run
tunnel pair
tunnel connect [CODE] [--no-restart]
tunnel new     --local PORT [--remote PORT] [--proto tcp|udp|both] [--name NAME]
tunnel new     --ports PORT,PORT,... [--proto tcp|udp|both]
tunnel edit    NAME [--new-name NAME] [--local PORT] [--remote PORT] [--proto tcp|udp|both]
tunnel delete  NAME [--yes]
tunnel list    [--json]
tunnel status  [--json]
tunnel start | stop | restart | enable | disable
tunnel logs    [-n LINES] [-f]
tunnel tune    [--now | --apply | --show | --verify | --rollback] [--enable | --disable]
               [--interval MIN] [--bbr on|off] [--mtu-auto on|off] [--probe-target HOST] [--quiet]
tunnel setting [--tunnel-port N] [--token T] [--public-addr IPv6] [--server IPv6]
               [--api-port N] [--udp-packet-size N] [--transport tcp|ws] [--pool N]
tunnel update  [--force]
tunnel uninstall [--yes]
tunnel                         (interactive menu)
```

Examples:

```bash
# Foreign server: panel inbound on 443, public port 443 on Iran, TCP and UDP
sudo tunnel new --name vless-443 --local 443 --remote 443 --proto both
# Another inbound: UDP only, public port 8443 -> panel 8443
sudo tunnel new --name hysteria --local 8443 --proto udp
# Many tunnels at once: same port on both servers, each named vpn-<port>
sudo tunnel new --ports 443,8443,2053 --proto tcp
# Add the UDP side of the same ports later: those tunnels become both
sudo tunnel new --ports 443,8443 --proto udp
sudo tunnel status
sudo tunnel status --json
sudo tunnel tune --verify
```

In menu option 2 on the foreign server and with `--ports`, each port of a comma-separated list (for example `443,8443,2053`) is a separate tunnel named `vpn-<port>` with the same port on the foreign panel and on the Iran server. You choose `tcp`, `udp` or `both` once for the whole list. If a port already exists with the other protocol, the tunnel becomes `both`; a port that already covers the protocol stays unchanged. Reserved or conflicting ports are reported and skipped, and the other ports are still added. The config is saved and the service restarted once per list.

`new`, `edit` and `delete` save the config and restart the service when it is installed.
On the foreign server the relay re-registers its inbounds on the Iran server immediately after restart.
Open the public ports on the Iran firewall:

```bash
sudo ufw allow 443/tcp && sudo ufw allow 443/udp
# or: sudo firewall-cmd --permanent --add-port=443/tcp --add-port=443/udp && sudo firewall-cmd --reload
```

## Protocol (v3, multiplexed, transport and pool)

* Transport: one or more connections over IPv6 from the relay to the Iran server (`bind_addr:tunnel_port`), **WebSocket** (`ws`, default, path `/tunnel`, binary frames, no external WebSocket library) or plain **TCP** (`tcp`). The entry server tells the two apart by the first line on the same port.
* Pool: the relay opens `pool` connections (1-8, default 2) with the same `pool_id`; every connection sends the full inbound list. Each new TCP stream or UDP flow goes to the connection with the fewest open streams (round-robin on ties). A UDP flow is resumed on any live connection after a short drop; public ports close only when every connection has been gone for 6 s.
* Handshake: newline of JSON (`hello` with token, version, protocol 3, `pool_id`, `index`, `pool`, `transport` → `welcome` with version, protocol, `udp_packet_size` and features `mux-v2`, `udp-datagram`, `reconnect`, `pool`, `ws`). Protocol v2 relays still work with the new entry (one TCP connection, no pool). A new relay that talks to an old v2 entry gets an error and falls back by itself to one TCP connection with protocol 2. If the WebSocket handshake is refused three times in a row (for example an old entry or a network cut), the relay uses plain TCP with the same pool for 5 minutes, then tries WebSocket again.
* After the handshake, binary frames: `[kind: u8][stream: u32][len: u32][payload]`.
  * Session frames (stream 0): `REGISTER` (JSON `{name, proto, local_port, remote_port}`), `REGISTERED` (JSON `{name, ok}`), `REGISTER_END` (the relay sent its complete list; the entry closes removed inbounds), `PING` / `PONG` every 10 s (connection closed after 35 s of silence).
  * Stream frames: `OPEN` (JSON `{kind, proxy, local_port, remote_port, resume}`), `DATA` (TCP chunks up to 32 KB, or one UDP datagram up to 65535 bytes), `WINDOW` (u32 byte credit), `FIN` (half close), `RESET` (abort). Stream ids are allocated by the entry server.
* Flow control: each stream/session starts with 4 MiB credit in each direction; `DATA` takes bytes from the sender window, the receiver returns them with `WINDOW` after writing the local socket or sending the datagram.
* Grace period: when the connection drops, the entry keeps public listeners and UDP sessions for 6 s and the relay keeps its UDP session sockets for 6 s. If the relay reconnects in time, the entry re-sends `OPEN` with `resume: true` for every UDP session and the relay re-attaches the same panel socket.
* Pairing code: `tunnel://` + base64url(JSON) with protocol version, kind, Iran IPv6 address, tunnel port and token.

## BBR / BBRv3

`tunnel tune` prefers genuine Google BBRv3 when the kernel has it, and never reports BBRv1 as BBRv3:

* Kernel with BBRv3 (Google `google/bbr` v3 patch set or a distro kernel that includes it): `tcp_bbr` module version `3`, or a separate `bbr3` module. The tool selects it and `tunnel tune --verify` prints `VERIFIED: genuine BBRv3 is selected`.
* Mainline Linux (as of December 2026): only BBRv1 exists. The tool selects `bbr` (v1), records the real version in the report, and warns that BBRv3 needs a kernel with Google's BBRv3 patches. It never replaces the kernel automatically.
* `tunnel tune --verify` checks sysctl **and live sockets** with `ss -tinH` (how many established TCP sockets really use bbr/bbr3).
* Before any change, the old sysctl files and values (cc, qdisc, MTU) are backed up in `/var/lib/tunnel/tune-backup/`. `tunnel tune --rollback` restores them.
* The tunnel TCP sockets (relay↔entry and entry↔panel) get the selected algorithm from the kernel; UDP has no congestion control.
* Details, benchmark steps and limits: [docs/BBRv3.md](docs/BBRv3.md).

Other tuning: `/etc/sysctl.d/99-tunnel.conf` (buffers, `somaxconn=65535`, `tcp_mtu_probing=1`, `net.ipv6.bindv6only=0`, `fq`), IPv6 path MTU probing (1280-1500) and interface MTU. The systemd timer re-applies it (default every 60 minutes, minimum 5). Turn parts off with `tunnel tune --bbr off`, `tunnel tune --mtu-auto off`, `tunnel tune --disable`.

## Configuration file (`/etc/tunnel/config.toml`)

```toml
version = 1
role = "foreign"
tunnel_port = 7000
bind_addr = "::"
public_addr = ""
foreign_addr = "2001:db8::1"
api_port = 0            # 0 = default (Iran 7500, foreign 7400), 127.0.0.1 only
token = "..."
udp_packet_size = 1500  # largest UDP payload forwarded (64-65507), larger datagrams are dropped
transport = "ws"        # ws (default) or tcp (foreign server)
pool = 2                # parallel connections between the servers, 1-8 (foreign server, default 2)

[[tunnels]]
name = "vless-443"
local_port = 443
remote_port = 443
proto = "both"

[tuning]
enabled = true
bbr = true
mtu_auto = true
interval_min = 60
probe_target = ""
mtu_min = 1280
mtu_max = 1500
```

Environment variables (used by the wrapper and tests): `TUNNEL_ETC` (`/etc/tunnel`), `TUNNEL_STATE` (`/var/lib/tunnel`), `TUNNEL_LOG` (`/var/log/tunnel`), `TUNNEL_OPT` (`/opt/tunnel`).

## Status API

`GET http://127.0.0.1:7500/api/status` on the Iran server and `GET http://127.0.0.1:7400/api/status` on the foreign server return JSON with `version`, `role`, `service`, `api`, `connected`, `tunnels` (with `panel_up` for TCP on the foreign server) and `proxies` (`online`, `active`, `total`). The entry snapshot also has `streams`, `sessions` and `udp_flows`, the relay snapshot has `sessions` and `udp_sessions`. `tunnel status` merges this with local checks and shows the transport, the pool size and live sessions; `tunnel status --json` on the foreign server also has `transport` and `pool`.

## Update and uninstall

```bash
sudo tunnel update          # downloads the latest GitHub release for this CPU and restarts the service
sudo tunnel uninstall --yes # stops and removes service, timer, files and config
```

## Build and test

```bash
cargo build --release --locked
cargo test --locked               # unit tests + tests/e2e.rs (real binary, IPv6 loopback, TCP + UDP, mux, reconnect)
bash tests/smoke.sh               # Linux smoke test with a fake panel (used by "Deploy Smoke Tests")
```

Release assets (`v1.1.8`): `tunnel-1.1.8-x86_64-unknown-linux-gnu.tar.gz`, `tunnel-1.1.8-aarch64-unknown-linux-gnu.tar.gz`, `tunnel-1.1.8-checksums.txt`.
The `Release` workflow builds them; `Deploy Smoke Tests` runs unit tests, the installer check on Linux and the IPv6 smoke test on every push to `main`.
