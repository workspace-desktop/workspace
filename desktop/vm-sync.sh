#!/usr/bin/env bash
#
# vm-sync.sh — run in the VM: pull the host checkout (VirtualBox shared folder) into
# the VM-local working copy, rebuild workspace-core, and reinstall the session bits
# (wrapper, wayland-session .desktop, portal backend). This replaces the manual
# rsync → cargo build → install-session.sh dance after every host-side edit.
#
# The shared folder is read from /mnt/host/Workspace; the session runs the LOCAL copy
# (building on vboxsf is brutally slow and the GDM session has no cargo in PATH, so the
# pre-built binary must live in-tree). Override with WORKSPACE_VM_SRC / WORKSPACE_VM_DST.
set -euo pipefail

DEFAULT_SRC=/mnt/host/Workspace
SRC="${WORKSPACE_VM_SRC:-$DEFAULT_SRC}"
DST="${WORKSPACE_VM_DST:-$HOME/Documents/Workspace}"
SHARE_NAME="${WORKSPACE_VM_SHARE:-Workspace}"

# 1. Ensure the shared folder is mounted and READABLE BY THIS USER. VirtualBox's
#    auto-mount either doesn't happen or mounts root-only; (re)mount with uid/gid so
#    no manual workaround is needed. Only the DEFAULT source is auto-mounted: a custom
#    WORKSPACE_VM_SRC that isn't readable is an error, not a cue to touch /mnt/host.
if [ ! -r "$SRC/desktop" ]; then
    if [ "$SRC" != "$DEFAULT_SRC" ]; then
        echo "[vm-sync] error: WORKSPACE_VM_SRC=$SRC is not readable (no desktop/); mount it yourself or unset the override" >&2
        exit 1
    fi
    echo "[vm-sync] $SRC not readable — (re)mounting the vboxsf share"
    sudo mkdir -p "$DEFAULT_SRC"
    sudo chmod 755 /mnt/host 2>/dev/null || true
    # Only replace a vboxsf mount (e.g. a root-only auto-mount). Anything else mounted
    # here is not ours to unmount.
    _fstype="$(findmnt -n -o FSTYPE -- "$DEFAULT_SRC" 2>/dev/null || true)"
    if [ -n "$_fstype" ] && [ "$_fstype" != vboxsf ]; then
        echo "[vm-sync] error: $DEFAULT_SRC has a non-vboxsf mount ($_fstype); refusing to unmount it" >&2
        exit 1
    fi
    sudo umount "$DEFAULT_SRC" 2>/dev/null || true
    sudo mount -t vboxsf -o "uid=$(id -u),gid=$(id -g)" "$SHARE_NAME" "$DEFAULT_SRC"
fi

# 2. Mirror the checkout (delete stale files; never the build dirs), then NORMALIZE
#    PERMISSIONS: vboxsf mounts are 777, and rsync -a would preserve that — the bar's
#    extension host refuses to load extensions from group/other-writable dirs.
#
#    Guard the --delete: canonicalize DST and refuse anything that doesn't look like a
#    dedicated workspace copy (a typo'd WORKSPACE_VM_DST like "$HOME" must not have its
#    contents deleted). Acceptable targets: nonexistent/empty dirs, or an existing sync
#    destination (has desktop/workspace-core).
#    realpath -m, not readlink -f: -f fails on a missing intermediate component, and
#    an unresolved fallback would let "new/../../etc"-shaped overrides dodge the
#    checks below once mkdir -p creates the component. -m resolves regardless; a
#    canonicalization failure is fatal, never a fall-through to the raw path.
if ! DST="$(realpath -m -- "$DST")"; then
    echo "[vm-sync] error: cannot canonicalize WORKSPACE_VM_DST=$DST" >&2
    exit 1
fi
case "$DST" in
    ''|/|/home|/root|/usr|/etc|/var|/tmp|"$HOME")
        echo "[vm-sync] error: refusing to sync into WORKSPACE_VM_DST=$DST" >&2
        exit 1
        ;;
esac
if [ -e "$DST" ] && [ ! -d "$DST/desktop/workspace-core" ] && [ -n "$(ls -A "$DST" 2>/dev/null)" ]; then
    echo "[vm-sync] error: $DST exists, is not empty, and has no desktop/workspace-core — not a Workspace copy; refusing rsync --delete into it" >&2
    exit 1
fi
mkdir -p "$DST"
rsync -a --delete --exclude target --exclude .git "$SRC/" "$DST/"
chmod -R go-w "$DST"
echo "[vm-sync] synced $SRC -> $DST"

# 3. Rebuild workspace-core (rustup cargo; the GDM session has no cargo in PATH and falls
#    back to this in-tree binary).
export PATH="$HOME/.cargo/bin:$PATH"
( cd "$DST/desktop/workspace-core" && cargo build )
echo "[vm-sync] built $DST/desktop/workspace-core/target/debug/workspace-core"

# 4. Reinstall the session registration (wrapper + .desktop + portal backend).
#    Run UNPRIVILEGED: install-session.sh elevates per command with its own sudo
#    calls — running the whole user-writable script as root would let a planted
#    replacement in the env-controlled DST execute with root privileges.
"$DST/desktop/session/install-session.sh"

echo "[vm-sync] done — log out and pick 'Workspace Shell' to run the new build."
