#!/usr/bin/env bash
# Tunnel installer (English). Installs the Rust binary, the `tunnel` command
# and the systemd service, configures this server, then opens the Tunnel menu.
set -euo pipefail

REPO="${TUNNEL_REPO:-amir12120/tunnel}"
VERSION="${TUNNEL_VERSION:-v1.0.0}"
PREFIX="${TUNNEL_PREFIX:-/opt/tunnel}"
PACKAGE_URL="${TUNNEL_PACKAGE_URL:-}"

say() { printf '%s\n' "$*"; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "Run this installer with sudo."
command -v curl >/dev/null 2>&1 || die "curl is required. Install it and run again."
command -v tar >/dev/null 2>&1 || die "tar is required."

say "Tunnel installer - $VERSION"
say "Step 1/4: check the CPU"

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64 | Linux-amd64) TARGET=x86_64-unknown-linux-gnu ;;
  Linux-aarch64 | Linux-arm64) TARGET=aarch64-unknown-linux-gnu ;;
  *) die "Unsupported system: $(uname -s) $(uname -m). Linux amd64 and arm64 are supported." ;;
esac
say "  target: $TARGET"

say "Step 2/4: install helper tools"
install_tools() {
  if command -v apt-get >/dev/null 2>&1; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq >/dev/null 2>&1 || true
    apt-get install -y -qq curl ca-certificates tar iproute2 iputils-ping >/dev/null 2>&1 || true
  elif command -v dnf >/dev/null 2>&1; then
    dnf install -y -q curl ca-certificates tar iproute iputils >/dev/null 2>&1 || true
  elif command -v yum >/dev/null 2>&1; then
    yum install -y -q curl ca-certificates tar iproute iputils >/dev/null 2>&1 || true
  elif command -v apk >/dev/null 2>&1; then
    apk add --no-cache curl ca-certificates tar iproute2 iputils >/dev/null 2>&1 || true
  else
    say "  Unknown package manager. Install curl, tar, iproute2 and ping yourself for tuning."
  fi
}
install_tools

say "Step 3/4: download Tunnel $VERSION ($TARGET)"
ver="${VERSION#v}"
asset="tunnel-${ver}-${TARGET}.tar.gz"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
if [ -n "$PACKAGE_URL" ]; then
  base="${PACKAGE_URL%/*}"
  asset="${PACKAGE_URL##*/}"
  say "  using $PACKAGE_URL"
  curl -fsSL --retry 3 -o "$tmp/$asset" "$PACKAGE_URL"
else
  base="https://github.com/${REPO}/releases/download/${VERSION}"
  curl -fsSL --retry 3 -o "$tmp/$asset" "$base/$asset"
fi
if curl -fsSL --retry 2 -o "$tmp/checksums.txt" "$base/tunnel-${ver}-checksums.txt"; then
  expected=$(awk -v name="$asset" '$2 == name { print $1 }' "$tmp/checksums.txt" | head -1)
  if [ -n "$expected" ]; then
    actual=$(sha256sum "$tmp/$asset" | awk '{print $1}')
    [ "$expected" = "$actual" ] || die "Checksum mismatch. The download stopped."
    say "  checksum ok"
  fi
fi
mkdir -p "$tmp/src"
tar -xzf "$tmp/$asset" -C "$tmp/src"
binary=$(find "$tmp/src" -maxdepth 2 -type f -name tunnel | head -1)
[ -n "$binary" ] || die "The package does not contain the tunnel binary."
[ -x "$binary" ] || chmod 0755 "$binary"

say "Step 4/4: install files"
install -d -m 0755 "$PREFIX" "$PREFIX/bin"
install -m 0755 "$binary" "$PREFIX/bin/tunnel"
"$PREFIX/bin/tunnel" --version >/dev/null || die "The tunnel binary does not run on this server."

cat > /usr/local/bin/tunnel <<EOF
#!/bin/sh
# Tunnel command wrapper. Installed by install.sh.
export TUNNEL_ETC="\${TUNNEL_ETC:-/etc/tunnel}"
export TUNNEL_STATE="\${TUNNEL_STATE:-/var/lib/tunnel}"
export TUNNEL_LOG="\${TUNNEL_LOG:-/var/log/tunnel}"
export TUNNEL_OPT="\${TUNNEL_OPT:-$PREFIX}"
exec "$PREFIX/bin/tunnel" "\$@"
EOF
chmod 0755 /usr/local/bin/tunnel
install -d -m 0700 /etc/tunnel

say ""
say "Tunnel $ver is installed in $PREFIX."
say "Open the menu again at any time with: sudo tunnel"
say ""

export TUNNEL_ETC="${TUNNEL_ETC:-/etc/tunnel}"
export TUNNEL_STATE="${TUNNEL_STATE:-/var/lib/tunnel}"
export TUNNEL_LOG="${TUNNEL_LOG:-/var/log/tunnel}"
export TUNNEL_OPT="$PREFIX"
rm -rf "$tmp"
trap - EXIT

run_menu=1
# The one-line install runs from a pipe, so the questions need the terminal.
if [ ! -t 0 ]; then
  if (exec 3</dev/tty) 2>/dev/null; then
    "$PREFIX/bin/tunnel" setup "$@" </dev/tty || exit $?
    exec "$PREFIX/bin/tunnel" </dev/tty
  fi
  if [ "$#" -eq 0 ]; then
    say "No terminal for the setup questions."
    say "Run it again with the options, or open the menu with: sudo tunnel"
    exit 0
  fi
  run_menu=0
fi

"$PREFIX/bin/tunnel" setup "$@"
status=$?
if [ "$status" -ne 0 ]; then
  exit "$status"
fi
if [ "$run_menu" -eq 1 ]; then
  exec "$PREFIX/bin/tunnel"
fi
