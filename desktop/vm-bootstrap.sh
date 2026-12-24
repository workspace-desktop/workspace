#!/usr/bin/env bash
#
# One-shot setup for running the Workspace shell on a fresh Ubuntu VM. Run it once after
# getting the repo onto the VM (see RUNNING-AS-A-SESSION.md). Installs the system deps +
# Rust toolchain, then builds workspace-core. Re-running it is safe (apt/rustup are idempotent;
# it just rebuilds).
#
#   ./desktop/vm-bootstrap.sh
#
# Then, from a real TTY login (Ctrl+Alt+F3, NOT ssh — libseat needs a logind session):
#   $CARGO_TARGET_DIR/release/workspace-core --tty     # ~/.cache/workspace-target by default (see below)
# or nested in the VM's desktop:
#   WORKSPACE_WAYLAND_DISPLAY=wayland-1 ./desktop/dev-supervisor.sh

set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"

echo "[bootstrap] installing system deps (sudo apt)…"
sudo apt update
sudo apt install -y \
    build-essential pkg-config curl \
    gjs gir1.2-gtk-4.0 libgtk4-layer-shell0 gir1.2-gtk4layershell-1.0 \
    libwayland-dev libxkbcommon-dev libpixman-1-dev \
    libdrm-dev libgbm-dev libinput-dev libseat-dev libudev-dev \
    libpipewire-0.3-dev libsqlite3-dev libclang-dev
# (the libgtk4-layer-shell packages may be absent on 24.04 LTS — if apt can't find them,
#  build gtk4-layer-shell from source: https://github.com/wmww/gtk4-layer-shell)

# Install rustup unless a NEW-ENOUGH toolchain is already on PATH. Checking presence
# alone isn't enough: Ubuntu's apt `cargo` is Rust 1.75, but workspace-core needs 1.89+, so a
# stale apt cargo would skip the install and then fail `cargo build` with a cryptic
# feature-not-available error. Check the version.
rust_ok=0
if command -v rustc >/dev/null 2>&1; then
    ver="$(rustc --version 2>/dev/null | awk '{print $2}')" # e.g. 1.88.0
    major="${ver%%.*}"
    minor="${ver#*.}"
    minor="${minor%%.*}"
    if [ "${major:-0}" -gt 1 ] || { [ "${major:-0}" -eq 1 ] && [ "${minor:-0}" -ge 89 ]; }; then
        rust_ok=1
    fi
fi
if [ "$rust_ok" -eq 0 ]; then
    echo "[bootstrap] installing a current Rust toolchain via rustup (need 1.89+; apt's is too old)…"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    # shellcheck source=/dev/null
    . "$HOME/.cargo/env"
fi

# Build into a VM-LOCAL target dir, NOT the repo's target/. Important when the repo is a
# host-mounted shared folder: the host's Arch-built artifacts and the VM's Ubuntu-built
# ones would otherwise share target/ and clobber each other (different libc/toolchain).
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$HOME/.cache/workspace-target}"
echo "[bootstrap] building workspace-core into $CARGO_TARGET_DIR (a few minutes the first time)…"
# --locked: build against the committed Cargo.lock, don't silently update deps.
( cd "$HERE/workspace-core" && cargo build --release --locked )

BIN="$CARGO_TARGET_DIR/release/workspace-core"
[ -x "$BIN" ] || { echo "[bootstrap] the build produced no $BIN" >&2; exit 1; }
echo
echo "[bootstrap] done. Binary: $BIN"
echo "  TTY backend (from a VT login, Ctrl+Alt+F3 — NOT ssh):  $BIN --tty"
echo "  nested in the VM's desktop:  WORKSPACE_WAYLAND_DISPLAY=wayland-1 WORKSPACE_CORE_BIN=$BIN $HERE/dev-supervisor.sh"
