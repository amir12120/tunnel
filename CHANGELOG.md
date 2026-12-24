# Changelog

## v1.0.0

First release of Tunnel, written from scratch in Rust with Tokio as one static-style binary.

### Features

* Reverse tunnel between an Iran entry server and a foreign panel server over IPv6.
* TCP and UDP inbounds, `tcp` / `udp` / `both` protocols, TCP and UDP on the same public port.
* Unlimited number of inbounds (up to 5000 tunnels per server), per-connection data path for maximum speed and many connections.
* Pairing code (`tunnel://...`) with shared token authentication for control and data connections.
* Interactive menu after install: status, new/edit/delete/list tunnel, start/stop/restart, logs, settings, pairing code, network tuning, config view, update, uninstall.
* Network tuning: BBR + fq, sysctl profile, IPv6 path MTU probing (1280-1500) with a systemd timer.
* Local admin API on 127.0.0.1 (`tunnel status --json`).
* systemd service with `LimitNOFILE=1048576`, logs to `/var/log/tunnel/tunnel.log`.
* Installer for Linux amd64 and arm64 with checksum verification, English docs and Persian translation.
* GitHub Actions: `Deploy Smoke Tests` (unit tests, installer check, IPv6 smoke test with 100 parallel connections) and `Release` (x86_64 + aarch64 assets and checksums).
