#!/usr/bin/env bash
#
# One-shot setup for running the Workspace shell on a fresh Ubuntu VM. Run it once after
# getting the repo onto the VM (see RUNNING-AS-A-SESSION.md). Installs the system deps +
# Rust toolchain, then builds the-core. Re-running it is safe (apt/rustup are idempotent;
# it just rebuilds).
#
#   ./m0/vm-bootstrap.sh
#
# Then, from a real TTY login (Ctrl+Alt+F3, NOT ssh — libseat needs a logind session):
#   ./m0/the-core/target/debug/the-core --tty
# or nested in the VM's desktop:
#   THESHELL_WAYLAND_DISPLAY=wayland-1 ./m0/dev-supervisor.sh

set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"

echo "[bootstrap] installing system deps (sudo apt)…"
sudo apt update
sudo apt install -y \
    build-essential pkg-config curl \
    gjs gir1.2-gtk-4.0 libgtk4-layer-shell0 gir1.2-gtk4layershell-1.0 \
    libwayland-dev libxkbcommon-dev \
    libdrm-dev libgbm-dev libinput-dev libseat-dev libudev-dev
# (the libgtk4-layer-shell packages may be absent on 24.04 LTS — if apt can't find them,
#  build gtk4-layer-shell from source: https://github.com/wmww/gtk4-layer-shell)

if ! command -v cargo >/dev/null 2>&1; then
    echo "[bootstrap] installing the Rust toolchain via rustup (apt's cargo is too old)…"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    # shellcheck source=/dev/null
    . "$HOME/.cargo/env"
fi

# Build into a VM-LOCAL target dir, NOT the repo's target/. Important when the repo is a
# host-mounted shared folder: the host's Arch-built artifacts and the VM's Ubuntu-built
# ones would otherwise share target/ and clobber each other (different libc/toolchain).
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/workspace-target}"
echo "[bootstrap] building the-core into $CARGO_TARGET_DIR (a few minutes the first time)…"
( cd "$HERE/the-core" && cargo build )

BIN="$CARGO_TARGET_DIR/debug/the-core"
echo
echo "[bootstrap] done. Binary: $BIN"
echo "  TTY backend (from a VT login, Ctrl+Alt+F3 — NOT ssh):  $BIN --tty"
echo "  nested in the VM's desktop:  THESHELL_WAYLAND_DISPLAY=wayland-1 THESHELL_CORE_BIN=$BIN $HERE/dev-supervisor.sh"
