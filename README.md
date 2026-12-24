# Tunnel

Reverse tunnel between an **Iran entry server** and a **foreign panel server**, carried over **IPv6**.
TCP and UDP inbounds, many inbounds at the same time, high connection count, written in **Rust + Tokio** as one binary.

Persian translation: [README.fa.md](README.fa.md)

## How it works

```
User --TCP/UDP--> Iran entry server (:public_port, IPv6 listener)
                       |
                       | tunnel: control + data connections over IPv6/tunnel_port
                       v
                  Foreign panel server  --> 127.0.0.1:local_port (your VPN panel inbound)
```

* The **Iran server** (`iran`) is the entry point. Users connect to its public ports. It listens on the tunnel port (default `7000`, dual-stack `::`) and on each public port of your inbounds.
* The **foreign server** (`foreign`) is the panel server. It dials the Iran server on its IPv6 address and keeps the tunnel open. Inbound traffic is relayed to `127.0.0.1:<panel port>` on the foreign server.
* One **tunnel** is one panel inbound: a name, a panel port, a public port on Iran and a protocol (`tcp`, `udp` or `both`).
  A tunnel with `proto = "both"` opens the **same public port for TCP and UDP at the same time**.
* No limit on the number of inbounds (up to 5000 per server). Each inbound can be `tcp`, `udp` or `both`; a port can be reused across protocols.
* Maximum speed: the data path is a direct byte copy on a dedicated TCP connection per user connection (64 KB buffers, `TCP_NODELAY`, no protocol muxing, no TLS wrapper). Each user connection costs one data connection and does not block other connections.
* Security: every control and data connection is authenticated with the shared token from the pairing code (constant-time compare). The admin API listens on `127.0.0.1` only.

## Install

On each Linux server (amd64 or arm64), as root:

```bash
sudo bash <(curl -fsSL https://raw.githubusercontent.com/amir12120/tunnel/main/install.sh)
```

The installer downloads the release binary, installs it, configures the server and opens the menu.
It works from `sudo` with a terminal. If stdin is a pipe, the questions use `/dev/tty`.

### Iran entry server

```bash
sudo bash install.sh --role iran --public-addr 2001:db8::1 --tunnel-port 7000
```

* `--public-addr`: public IPv6 address of this server (put in the pairing code).
* `--tunnel-port`: port the foreign server connects to (default `7000`).

Then copy the pairing code: `sudo tunnel pair` (or menu option 11).

### Foreign panel server

```bash
sudo bash install.sh --role foreign --pair 'tunnel://...'
```

or later: `sudo tunnel connect 'tunnel://...'`.

### What the installer creates

| Path | Purpose |
| --- | --- |
| `/opt/tunnel/bin/tunnel` | the Rust binary |
| `/usr/local/bin/tunnel` | command wrapper (`sudo tunnel ...`) |
| `/etc/tunnel/config.toml` | configuration (root only, mode 0700 directory) |
| `/var/lib/tunnel/` | state files (tuning report, MTU) |
| `/var/log/tunnel/tunnel.log` | service log |
| `/etc/systemd/system/tunnel.service` | the service (`tunnel run`), `LimitNOFILE=1048576`, restart always |
| `/etc/systemd/system/tunnel-tune.service` + `tunnel-tune.timer` | network tuning at boot and every 60 minutes |

The menu is shown after install and again with `sudo tunnel`.

## Menu

| Option | Action |
| --- | --- |
| 1 | Status |
| 2 | New tunnel |
| 3 | Edit tunnel |
| 4 | Delete tunnel |
| 5 | List tunnels |
| 6 | Start |
| 7 | Stop |
| 8 | Restart |
| 9 | Logs |
| 10 | Edit settings |
| 11 | Show pairing code (Iran) / Connect with pairing code (foreign) |
| 12 | Network tuning |
| 13 | Show config file |
| 14 | Update from GitHub |
| 15 | Uninstall Tunnel |
| 0 | Exit |

## Commands

```text
tunnel setup   --role iran|foreign [--pair CODE | --server IPv6 --port N --token T]
               [--public-addr IPv6] [--tunnel-port N] [--bind-addr ADDR] [--no-service]
tunnel run
tunnel pair
tunnel connect [CODE] [--no-restart]
tunnel new     --local PORT [--remote PORT] [--proto tcp|udp|both] [--name NAME]
tunnel edit    NAME [--new-name NAME] [--local PORT] [--remote PORT] [--proto tcp|udp|both]
tunnel delete  NAME [--yes]
tunnel list    [--json]
tunnel status  [--json]
tunnel start | stop | restart | enable | disable
tunnel logs    [-n LINES] [-f]
tunnel tune    [--now | --apply | --show] [--enable | --disable] [--interval MIN]
               [--bbr on|off] [--mtu-auto on|off] [--probe-target HOST] [--quiet]
tunnel setting [--tunnel-port N] [--token T] [--public-addr IPv6] [--server IPv6]
               [--api-port N] [--udp-packet-size N]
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
sudo tunnel status
sudo tunnel status --json
```

`new`, `edit` and `delete` save the config and restart the service when it is installed.
On the foreign server the relay re-registers its inbounds on the Iran server immediately after restart.
Open the public ports on the Iran firewall:

```bash
sudo ufw allow 443/tcp && sudo ufw allow 443/udp
# or: sudo firewall-cmd --permanent --add-port=443/tcp --add-port=443/udp && sudo firewall-cmd --reload
```

## Protocol (v1)

* Transport: TCP over IPv6 between the two servers; one shared listener on the Iran side (`bind_addr:tunnel_port`).
* Control connection: newline-delimited JSON messages, token check with `hello`, keepalive every 10 s, connection closed after 35 s of silence.
  Messages: `hello`, `welcome`, `register` (proxy name, protocol, panel port, public port), `registered`, `open` (user connection, request id), `open_failed`, `keepalive`.
* Data connection: the relay opens a second TCP connection to the Iran server for each user connection, sends `data` hello (`id`, token, proxy) and then relays bytes.
  The Iran server pairs it with the waiting `open` and copies bytes in both directions.
* TCP: raw byte stream, 64 KB buffers in each direction.
* UDP: the public UDP socket is held by the Iran server. Each user address gets a flow; datagrams are sent over the data connection as frames (`u16` length + payload, max 65535 bytes), idle flows expire after 120 s, up to 100 000 flows.
* Pairing code: `tunnel://` + base64url(JSON) with protocol version, kind, Iran IPv6 address, tunnel port and token.

## Performance

* No limit on the number of inbounds (5000 tunnels max, one or two public ports each).
* Per-connection data path; no muxing and no head-of-line blocking.
* `TCP_NODELAY` on control and data sockets, `SO_REUSEADDR`, `LimitNOFILE=1048576` in the systemd unit.
* Network tuning (`tunnel tune`) writes `/etc/sysctl.d/99-tunnel.conf`: BBR + fq, larger socket buffers, `somaxconn=65535`, `net.ipv6.bindv6only=0`, and MTU probing over IPv6.
  A systemd timer re-applies it (default every 60 minutes, minimum 5) and re-probes the path MTU (1280-1500) for the IPv6 route to the probe target (default: the peer server).
  Turn parts off with `tunnel tune --bbr off`, `tunnel tune --mtu-auto off`, `tunnel tune --disable`.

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
udp_packet_size = 1500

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

`GET http://127.0.0.1:7500/api/status` on the Iran server and `GET http://127.0.0.1:7400/api/status` on the foreign server return JSON with `version`, `role`, `service`, `api`, `connected`, `tunnels` (with `panel_up` for TCP on the foreign server) and `proxies` (`online`, `active`, `total`). `tunnel status` merges this with local checks.

## Update and uninstall

```bash
sudo tunnel update          # downloads the latest GitHub release for this CPU and restarts the service
sudo tunnel uninstall --yes # stops and removes service, timer, files and config
```

## Build and test

```bash
cargo build --release --locked
cargo test --locked               # unit tests + tests/e2e.rs (real binary, IPv6 loopback, TCP + UDP)
bash tests/smoke.sh               # Linux smoke test with a fake panel (used by "Deploy Smoke Tests")
```

Release assets (`v1.0.0`): `tunnel-1.0.0-x86_64-unknown-linux-gnu.tar.gz`, `tunnel-1.0.0-aarch64-unknown-linux-gnu.tar.gz`, `tunnel-1.0.0-checksums.txt`.
The `Release` workflow builds them; `Deploy Smoke Tests` runs unit tests, the installer check on Linux and the IPv6 smoke test on every push to `main`.
