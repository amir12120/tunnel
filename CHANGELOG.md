# Changelog

## Unreleased

* Menu on the Iran server: removed the tunnel options that do nothing there (new, edit, delete, list tunnels). The foreign server sends its tunnel list and the Iran server opens those public ports. The Iran menu is now: 1 Status, 2 Start, 3 Stop, 4 Restart, 5 Logs, 6 Edit settings, 7 Show pairing code, 8 Network tuning, 9 Show config file, 10 Update from GitHub, 11 Uninstall. The foreign menu keeps its numbers.
* README (English and Persian): menu table shows Iran and foreign numbers side by side; the pairing code is menu option 7 on the Iran server.
* Tests: end-to-end and install-job menu checks use the Iran numbering and check that the removed options are not shown on the Iran server.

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
