#!/usr/bin/env bash
# Tunnel installer (English).
# 1) checks the system and installs missing prerequisites first,
# 2) installs the Rust binary, the `tunnel` command and the systemd service,
# 3) configures this server, then opens the Tunnel menu.
set -euo pipefail

REPO="${TUNNEL_REPO:-amir12120/tunnel}"
VERSION="${TUNNEL_VERSION:-v1.1.2}"
PREFIX="${TUNNEL_PREFIX:-/opt/tunnel}"
PACKAGE_URL="${TUNNEL_PACKAGE_URL:-}"

say() { printf '%s\n' "$*"; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

[ "$(id -u)" -eq 0 ] || die "Run this installer with sudo."

say "Tunnel installer - $VERSION"
say "Step 1/5: check the system"

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64 | Linux-amd64) TARGET=x86_64-unknown-linux-gnu ;;
  Linux-aarch64 | Linux-arm64) TARGET=aarch64-unknown-linux-gnu ;;
  *) die "Unsupported system: $(uname -s) $(uname -m). Linux amd64 and arm64 are supported." ;;
esac
say "  system: Linux $(uname -m) (target $TARGET)"
say "  kernel: $(uname -r 2>/dev/null || echo unknown)"

# The tunnel data path between the two servers needs IPv6. Check it, but keep
# going when it is off (setup still asks for a real IPv6 address).
if [ ! -s /proc/net/if_inet6 ] && ! ip -6 addr show scope global 2>/dev/null | grep -q 'inet6'; then
  say "  WARNING: IPv6 is not enabled on this server. Tunnel needs IPv6 between the two servers."
  say "           Enable IPv6 before you run the setup (or before the foreign server connects)."
else
  say "  IPv6: enabled"
fi

if [ ! -d /run/systemd/system ] && ! command -v systemctl >/dev/null 2>&1; then
  say "  systemd: not found (the installer continues without the boot service)"
else
  say "  systemd: ok"
fi

say "Step 2/5: check prerequisites and install what is missing"

# command -> package name per package manager
packages_for() {
  case "$1" in
    apt) echo "curl ca-certificates tar gzip coreutils iproute2 iputils-ping procps kmod" ;;
    dnf | yum) echo "curl ca-certificates tar gzip coreutils iproute iputils procps-ng kmod" ;;
    apk) echo "curl ca-certificates tar gzip coreutils iproute2 iputils procps kmod" ;;
    zypper) echo "curl ca-certificates tar gzip coreutils iproute2 iputils procps kmod" ;;
    pacman) echo "curl ca-certificates tar gzip coreutils iproute2 iputils procps-ng kmod" ;;
    *) echo "" ;;
  esac
}

detect_pm() {
  for pm in apt-get dnf yum apk zypper pacman; do
    if command -v "$pm" >/dev/null 2>&1; then
      echo "$pm"
      return 0
    fi
  done
  echo ""
}

pm_install() {
  local pm="$1"
  case "$pm" in
    apt-get)
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -qq || true
      # shellcheck disable=SC2086
      apt-get install -y -qq $(packages_for apt) || true
      ;;
    dnf) dnf install -y -q $(packages_for dnf) || true ;;
    yum) yum install -y -q $(packages_for yum) || true ;;
    apk) apk add --no-cache $(packages_for apk) || true ;;
    zypper) zypper --non-interactive install $(packages_for zypper) || true ;;
    pacman) pacman -Sy --noconfirm $(packages_for pacman) || true ;;
  esac
}

# Every tool below is needed by the installer, the service or `tunnel tune`.
REQUIRED_CMDS=(curl tar gzip sha256sum awk sed grep ip ping sysctl modprobe ss)
missing=()
for cmd in "${REQUIRED_CMDS[@]}"; do
  command -v "$cmd" >/dev/null 2>&1 || missing+=("$cmd")
done

if [ "${#missing[@]}" -gt 0 ]; then
  say "  missing: ${missing[*]}"
  PM="$(detect_pm)"
  if [ -n "$PM" ]; then
    say "  installing prerequisites with $PM ..."
    pm_install "$PM"
  else
    die "No supported package manager (apt, dnf, yum, apk, zypper, pacman) to install: ${missing[*]}"
  fi
  still=()
  for cmd in "${REQUIRED_CMDS[@]}"; do
    command -v "$cmd" >/dev/null 2>&1 || still+=("$cmd")
  done
  if [ "${#still[@]}" -gt 0 ]; then
    die "These prerequisites are still missing after the install: ${still[*]}. Install them manually and run the installer again."
  fi
  say "  prerequisites installed"
else
  say "  all prerequisites are already installed"
fi
say "  tools: ${REQUIRED_CMDS[*]}"

say "Step 3/5: download Tunnel $VERSION ($TARGET)"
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

say "Step 4/5: install files"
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

say "Step 5/5: check BBR / BBRv3 on this kernel"
export TUNNEL_ETC="${TUNNEL_ETC:-/etc/tunnel}"
export TUNNEL_STATE="${TUNNEL_STATE:-/var/lib/tunnel}"
export TUNNEL_LOG="${TUNNEL_LOG:-/var/log/tunnel}"
export TUNNEL_OPT="$PREFIX"
"$PREFIX/bin/tunnel" tune --verify 2>/dev/null | sed 's/^/  /' || true

say ""
say "Tunnel $ver is installed in $PREFIX."
say "Open the menu again at any time with: sudo tunnel"
say ""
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
