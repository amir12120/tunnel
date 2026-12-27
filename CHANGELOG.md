# Changelog

## v1.1.8

* Larger per-stream flow-control window: `STREAM_WINDOW` goes from 1 MiB to 4 MiB per stream and direction. A single TCP stream can now keep `window / RTT` bytes moving; at 150 ms RTT the 1 MiB window capped one stream at about 55 Mbps, and 4 MiB raises that to about 220 Mbps. UDP sessions get the same 4 MiB window. The worst-case buffered data per stream rises from 1 MiB to 4 MiB.
* Larger TCP chunk in a DATA frame: `TCP_CHUNK` goes from 16 KB to 32 KB. Each 32 KB chunk is still one frame with the 9-byte header (about 0.027% header overhead instead of 0.055%), half as many frames and header parses per byte.
* Tests: new unit test that a full 4 MiB window of 32 KB chunks is reserved without a WINDOW frame and that the next chunk waits for credit. The WebSocket and TCP pool end-to-end tests send 8 MiB in both directions at the same time.
* README (English and Persian): chunk size and window size updated in the TCP, backpressure and protocol sections.

## v1.1.7

* Menu: Edit settings now opens a submenu that lists the settings with their current values: tunnel port, peer IPv6 address, token, and on the foreign server transport and connection pool. You change one setting at a time. The menu stays in this submenu until you pick "0) Back to main menu". Works on the Iran and the foreign menu.
* Menu: Network tuning now opens a submenu instead of asking for an action word: apply now, verify, rollback, show last report, hourly tuning, interval, BBR, MTU probing. The current state is shown next to each option. The menu stays in this submenu until you pick "0) Back to main menu". Works on the Iran and the foreign menu.
* Menu: Edit tunnel (foreign server) now opens a submenu for the selected tunnel: name, panel port, public port, protocol. It shows the current value of each field and changes one field at a time. "0) Back to main menu" returns to the main menu.
* Tests and docs: end-to-end tests, smoke test, deploy workflow and README (English and Persian) use the new submenus.

## v1.1.6

* Write buffer for the tunnel connection: frames that are already waiting for the writer (up to 128 frames) are now coalesced into one write call of up to 128 KB instead of one system call per frame. On WebSocket this also means fewer and larger binary frames. The buffer is reused, so steady traffic allocates less. This lowers CPU per byte on small servers; throughput and memory stay flat in a 480 MiB local long-run test.
* WebSocket layer: the write path no longer copies the frame buffer for every partial write (`poll_write`, `flush`, `pong`).
* Relay: a refused WebSocket handshake no longer drops the pool to one protocol v2 TCP connection forever. After three refusals in a row the relay uses plain TCP with the same pool (protocol 3) for 5 minutes, then tries WebSocket again. A real old protocol v2 entry is still detected by its "incompatible protocol version" answer and gets the one-connection fallback.
* Tests: new unit test for the writer buffer (200 frames of different sizes, slow reader, order and content must stay exact).
* README (English and Persian): the backpressure section now describes the buffers and explains that socket buffers stay with kernel auto-tuning.

## v1.1.5

* Fix a crash in the Iran entry server with a connection pool: when two streams changed the pool counts at the same moment, the "least loaded connection" pick could divide by zero and panic. The user connection was then reset ("connection reset by peer"). The counts are now read once per pick. This was the rare reset seen in the end-to-end test with pool 2 and 30 to 50 parallel TCP connections.
* Multiplexed TCP streams: the two directions (local socket to tunnel, tunnel to local socket) no longer wait on each other. A stream with a large transfer in both directions at the same time could block both ways when its 1 MiB window was full. The per-stream event queue is now unbounded, limited by the send window, and the connection reader never waits on one stream.
* Relay: when `transport = ws` reaches an old protocol v2 Iran entry (no WebSocket), the relay now falls back to one plain TCP connection with protocol 2 as documented, instead of retrying the WebSocket handshake forever. The switch happens after three refused WebSocket handshakes in a row, so a short network cut does not drop the pool to one TCP connection.
* Iran menu: the message after Edit settings now names option 7 (Show pairing code) for the pairing code.
* Tests: new end-to-end test for `transport = tcp` with pool 3 (large transfer, 30 parallel connections, UDP session kept across a cut and reconnect). The bulk test now sends 8 MiB in both directions at the same time. The end-to-end test helper now keeps the daemon stderr in `daemon-stderr.txt`.

## v1.1.4

* Menu: option 13 (Show config file) on the foreign server now writes the active transport and pool into an old config file and shows them. Config files from versions before v1.1.1 had no `transport` and `pool` keys; the relay still used the defaults (`ws`, pool 2), but the file did not show them. To change them, use option 10 (Edit settings).
* Update: `tunnel update` writes the active transport and pool into an old config file too.

## v1.1.3

* Default transport is now `ws` (WebSocket) and the default connection pool is 2. Existing config files keep their values. The Iran server still accepts TCP and WebSocket on the same tunnel port, so no change is needed there.
* Menu: every page now clears the screen first. After you pick an option, the result is shown on a fresh screen, and the menu waits for Enter before it clears the screen and shows the menu again. Piped output (tests, logs) stays plain.

## v1.1.2

* Fix a race in the Iran entry server with a connection pool: when two pool connections sent their inbound list at the same time, both could pass the "already open" check. The second one then aborted the running public listener of the first one and its own bind could fail, so a public port (often UDP) stayed closed. Inbound registration and removal now run one at a time under a lock.
* CI: the end-to-end tests run one at a time, because running them together on a shared runner hit the port and UDP wait timeouts.

## v1.1.1

* Menu on the foreign server: option 10 (Edit settings) now also asks for the transport (`tcp` or `ws`) and the connection pool size (1-8). The current values are the defaults, so Enter keeps them. After saving, the menu restarts the service and prints the new transport and pool. The Iran menu is unchanged.
* Docs (English and Persian): the transport and pool bullets now mention the menu option.

## v1.1.0

* **WebSocket transport (`ws`)**: set it on the foreign server with `tunnel setting --transport tcp|ws` (default `tcp`). The Iran server auto-detects TCP or WebSocket on the same tunnel port (`GET ` = WebSocket, `{` = raw handshake). Our own RFC 6455 implementation in `src/ws.rs` (sha1, handshake client/server, binary frames, masking, ping→pong), no external WebSocket library.
* **Connection pool**: `tunnel setting --pool N` on the foreign server (1-8, default 1). The relay opens N connections with one shared `pool_id`; every connection registers the full tunnel list. Each new stream or UDP flow goes to the least loaded connection (round-robin on ties). UDP flows are resumed on any live connection of the pool after a short drop; public ports close only when all connections are gone for 6 s.
* **Protocol v3**: `hello` carries `pool_id`, `index`, `pool` and `transport`; `welcome` features add `pool` and `ws`. The entry still accepts protocol v2 relays (one TCP connection, no pool). A new relay that reaches an old v2 entry falls back by itself to one TCP connection with protocol 2.
* Status: `tunnel status` shows transport, pool size and live sessions; `tunnel status --json` adds `transport`, `pool` and `sessions`; admin snapshots add `sessions`.
* Settings: `tunnel setting` shows and validates transport and pool; `--transport` and `--pool` are refused on the Iran server.
* Menu on the Iran server: removed the tunnel options that do nothing there (new, edit, delete, list tunnels). The foreign server sends its tunnel list and the Iran server opens those public ports. The Iran menu is now: 1 Status, 2 Start, 3 Stop, 4 Restart, 5 Logs, 6 Edit settings, 7 Show pairing code, 8 Network tuning, 9 Show config file, 10 Update from GitHub, 11 Uninstall. The foreign menu keeps its numbers.
* README (English and Persian): menu table shows Iran and foreign numbers side by side; the pairing code is menu option 7 on the Iran server.
* Tests: end-to-end and install-job menu checks use the Iran numbering and check that the removed options are not shown on the Iran server. This menu fix was committed after the v1.0.2 release, so v1.0.2 installs still showed the full foreign menu; v1.1.0 is the first release with the Iran menu.
* Tests: new end-to-end test for `transport = "ws"` + `pool = 2` (TCP and UDP, 256 KiB through WebSocket frames, 30 parallel connections, pool reconnect after a cut with UDP session kept); WebSocket unit tests; fixed a read-state bug when a WebSocket frame is larger than one read (40 KB roundtrip).
* Tests: end-to-end test now kills the daemons it started at the end (it leaked one running daemon).
* Note: WSS (WebSocket over TLS) is not in this release yet.

## v1.0.2

* Menu option 2 (New tunnel) now accepts one port or a comma-separated list of ports, for example `443,8443,2053`.
* Each port in the list becomes a separate tunnel named `vpn-<port>`, with the same port on the foreign panel and on the Iran server. You choose `tcp`, `udp` or `both` once for the whole list.
* Add the TCP ports in one entry, then the UDP ports in a second entry: a port that already exists with the other protocol becomes `both`. A port that already covers the protocol is left unchanged and reported.
* Reserved ports (`tunnel_port`, API port) or ports used by another tunnel are reported and skipped. The other ports in the list are still added.
* The config is saved and the service restarted once per list, not once per port.
* New CLI: `tunnel new --ports 443,8443,2053 --proto both` (same logic as the menu).
* Tests: unit tests for the port list and merge logic, a menu end-to-end test, a smoke test that uses bulk tunnels live, and an install-job check.

## v1.0.1

* Menu: Start, Stop, Restart, Update and Uninstall no longer close the menu when the service is not installed or the shell is not root. They print what to do instead.
* Menu: Status before setup prints a short hint and keeps the menu open.
* Menu tests: end-to-end and smoke tests now use every menu option: status, new/edit/delete/list tunnel, start/stop/restart guard, logs, settings, pairing code, connect, all network tuning actions, config view, update from a local release and uninstall.
* Install docs (English and Persian): use `curl -fsSL ... | sudo bash` instead of `sudo bash <(curl ...)`. `sudo` closes the process substitution file and fails with `/dev/fd/63: No such file or directory` and curl error 23.
* Installer: the IPv6 check only warns when IPv6 is off, and the README now says so.

## v1.0.0

First release of Tunnel, written from scratch in Rust with Tokio as one binary.

### Features

* Reverse tunnel between an Iran entry server and a foreign panel server over IPv6.
* TCP and UDP inbounds, `tcp` / `udp` / `both` protocols, TCP and UDP on the same public port.
* Unlimited number of inbounds (up to 5000 tunnels per server).
* **Multiplexed transport (protocol v2)**: one IPv6 TCP connection carries every TCP stream and every UDP session; no connection per service or per user connection.
* **UDP datagram model**: one frame per datagram, session management with 120 s idle timeout (max 100 000 sessions per inbound).
* **Backpressure**: 1 MiB byte window per stream/session in each direction and bounded queues; no unbounded RAM growth under load.
* **Automatic reconnect** with a 6 s grace period: UDP sessions stay bound to the same panel socket across a short network break and are resumed on the new connection.
* **MTU and packet size**: IPv6 path MTU probing (1280-1500), interface MTU setting, `udp_packet_size` cap, no fragmentation of tunnel frames.
* Pairing code (`tunnel://...`) with shared token authentication, constant-time compare.
* **BBRv3 aware tuning**: detects genuine Google BBRv3 (`tcp_bbr` module version 3 or `bbr3` module), never reports BBRv1 as BBRv3, warns when only BBRv1 is available, backs up old settings and supports `tunnel tune --rollback`; `tunnel tune --verify` checks live sockets with `ss`.
* Installer checks prerequisites first and installs missing tools with the server package manager (`apt`/`dnf`/`yum`/`apk`/`zypper`/`pacman`), checks IPv6, verifies the release checksum, shows the BBR check.
* Interactive menu after install: status, new/edit/delete/list tunnel, start/stop/restart, logs, settings, pairing code, network tuning (now/verify/rollback/show/on/off/interval/bbr/mtu), config view, update, uninstall.
* Local admin API on 127.0.0.1 (`tunnel status --json`) with stream, UDP flow and UDP session counts.
* systemd service with `LimitNOFILE=1048576`, logs to `/var/log/tunnel/tunnel.log`.
* English docs, Persian translation and a Persian BBRv3 report (`docs/BBRv3.md`).
* GitHub Actions: `Deploy Smoke Tests` (unit tests, installer check, IPv6 smoke test with 100 parallel connections) and `Release` (x86_64 + aarch64 assets and checksums).
