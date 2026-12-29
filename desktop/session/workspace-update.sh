#!/usr/bin/env bash
#
# workspace-update — build the shell from a checkout and put it live, in one go.
#
#   workspace-update                # the checkout recorded by the last install
#   workspace-update <checkout>     # a specific checkout (repo root or its desktop/)
#   workspace-update --pull         # git pull --ff-only the checkout first
#   workspace-update --no-build     # reuse the release binaries already built
#   workspace-update --no-restart   # install only; leave the running session alone
#
# What it does, in order:
#   1. release builds of the Core and its helpers (niced: the shell's own watchdogs run on this box)
#   2. the user-level install (payload under ~/.local/lib/workspace, systemd units)
#   3. the root-owned files, but ONLY when they actually changed — otherwise no
#      sudo prompt at all; if a prompt is impossible (no terminal) it leaves a
#      script under ~/.local/share/workspace to run later
#   4. restarts the GJS services whose payload changed (bar, wallpaper, widgets,
#      notifications) if a Workspace session is running
#   5. tells you whether the compositor binary changed, which needs a log-out
#      (it never ends the session for you)
#
# The installed copy under ~/.local/lib/workspace re-executes the checkout's own
# copy of this script, so the checkout being installed always drives the update.
set -euo pipefail

PREFIX="$HOME/.local/lib/workspace"
DATA_DIR="$HOME/.local/share/workspace"
SOURCE_RECORD="$DATA_DIR/source-tree"

TREE=""
PULL=0
BUILD=1
RESTART=1
REEXEC=1
for arg in "$@"; do
    case "$arg" in
        --pull) PULL=1 ;;
        --no-build) BUILD=0 ;;
        --no-restart) RESTART=0 ;;
        --no-reexec) REEXEC=0 ;;
        -h|--help) sed -n '2,23p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "workspace-update: unknown option $arg" >&2; exit 2 ;;
        *) TREE="$arg" ;;
    esac
done

# ---- which checkout ---------------------------------------------------------
# Accept the repo root or its desktop/. With no argument: the checkout recorded by the
# last install, else the checkout this script lives in (when run from one).
resolve_tree() {
    local t="$1"
    t="$(cd "$t" 2>/dev/null && pwd)" || return 1
    if [ -f "$t/workspace-core/Cargo.toml" ]; then printf '%s\n' "$t"; return 0; fi
    if [ -f "$t/desktop/workspace-core/Cargo.toml" ]; then printf '%s\n' "$t/desktop"; return 0; fi
    return 1
}
HERE="$(cd "$(dirname "$0")" && pwd)"
if [ -z "$TREE" ] && [ -s "$SOURCE_RECORD" ]; then
    TREE="$(cat "$SOURCE_RECORD")"
    # A folder under /tmp can be gone by now, and another user can have made a new one there,
    # or a link to any folder. So the folder behind it has to be ours, and only that one is used.
    if ! real="$(cd -- "$TREE" 2>/dev/null && pwd -P)"; then
        echo "workspace-update: '$TREE' is not there any more. Pass your checkout: workspace-update /path/to/Workspace" >&2
        exit 1
    fi
    if [ "$(stat -c %u -- "$real" 2>/dev/null)" != "$(id -u)" ]; then
        echo "workspace-update: '$TREE' belongs to another user now. Pass your own checkout: workspace-update /path/to/Workspace" >&2
        exit 1
    fi
    TREE="$real"
fi
if [ -z "$TREE" ]; then
    TREE="$HERE/.."
fi
if ! DESKTOP="$(resolve_tree "$TREE")"; then
    echo "workspace-update: '$TREE' is not a Workspace checkout (no desktop/workspace-core/Cargo.toml)" >&2
    echo "  pass the checkout: workspace-update /path/to/Workspace" >&2
    exit 1
fi
ROOT="$(cd "$DESKTOP/.." && pwd)"

# The checkout's own copy of this script knows the checkout's installer; the copy
# under $PREFIX may be older. Hand over once (never loops: --no-reexec).
if [ "$REEXEC" = 1 ] && [ -f "$DESKTOP/session/workspace-update.sh" ] \
   && [ "$(cd "$DESKTOP/session" && pwd)" != "$HERE" ]; then
    exec bash "$DESKTOP/session/workspace-update.sh" --no-reexec "$@"
fi

say() { printf '\033[1m==> %s\033[0m\n' "$*"; }

# ---- one update at a time ---------------------------------------------------
# The installer's own lock, taken before anything is pulled or built and held to
# the end, so pull → build → change snapshot → install → record is one
# transaction. Two checkouts sharing an absolute CARGO_TARGET_DIR (vm-bootstrap
# sets one) would otherwise overwrite each other's release binary between the
# build and the install, and one could ship the other's compositor under its own
# UI payload. The installer is told the lock is held (re-taking it on a new file
# description would block on ourselves). A build can take minutes, so a second
# update waits for it rather than giving up.
mkdir -p "$PREFIX" "$DATA_DIR"
if command -v flock >/dev/null 2>&1; then
    exec 9>"$PREFIX/.install.lock"
    if ! flock -n 9; then
        echo "workspace-update: another update is running; waiting for it (up to an hour)"
        if ! flock -w 3600 9; then
            echo "workspace-update: still locked after an hour; giving up" >&2
            exit 1
        fi
    fi
    export WORKSPACE_INSTALL_LOCK_HELD=1
else
    # Without the lock the guarantee above is gone; say so rather than pretend.
    echo "workspace-update: flock (util-linux) is required to serialise updates" >&2
    exit 1
fi

say "Checkout: $ROOT"
if git -C "$ROOT" rev-parse --is-inside-work-tree >/dev/null 2>&1; then
    branch="$(git -C "$ROOT" rev-parse --abbrev-ref HEAD 2>/dev/null || echo '?')"
    head="$(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo '?')"
    echo "    $branch @ $head"
    if [ "$PULL" = 1 ]; then
        say "git pull --ff-only"
        git -C "$ROOT" pull --ff-only
        echo "    now @ $(git -C "$ROOT" rev-parse --short HEAD)"
    fi
    if [ -n "$(git -C "$ROOT" status --porcelain --untracked-files=no 2>/dev/null)" ]; then
        echo "    (uncommitted changes in the checkout; installing them as they are)"
    fi
elif [ "$PULL" = 1 ]; then
    echo "workspace-update: --pull needs a git checkout" >&2
    exit 1
fi

# ---- 1. build ---------------------------------------------------------------
# Same rule as the installer: cargo's target dir, wherever the environment put it;
# a relative CARGO_TARGET_DIR is relative to cargo's cwd, which is workspace-core/.
TARGET_DIR="${CARGO_TARGET_DIR:-$DESKTOP/workspace-core/target}"
case "$TARGET_DIR" in /*) ;; *) TARGET_DIR="$DESKTOP/workspace-core/$TARGET_DIR" ;; esac
CORE_BIN="$TARGET_DIR/release/workspace-core"
if [ "$BUILD" = 1 ]; then
    say "Building the Core and its helpers (release, niced)"
    t0=$(date +%s)
    # nice: a full-core build on the machine running the shell starves the shell's
    # own callbacks, and its watchdogs used to blame extensions for that.
    for crate in workspace-core workspace-resolver workspace-scratch workspace-storage workspace-usage workspace-picker workspace-voice; do
        if [ "$crate" = workspace-voice ] && [ ! -f "$DESKTOP/$crate/Cargo.toml" ]; then continue; fi
        ( cd "$DESKTOP/$crate" && nice -n 19 cargo build --release --locked )
    done
    echo "    built in $(( $(date +%s) - t0 ))s"
fi
[ -x "$CORE_BIN" ] || { echo "workspace-update: no release binary at $CORE_BIN (drop --no-build)" >&2; exit 1; }

# ---- what will change -------------------------------------------------------
# Decided BEFORE the install swaps the trees, so the restart set is exact.
sum() { [ -f "$1" ] && sha256sum "$1" | cut -c1-64 || echo none; }
core_before="$(sum "$PREFIX/workspace-core")"
core_after="$(sum "$CORE_BIN")"
tree_differs() { [ ! -d "$PREFIX/$1" ] || ! diff -rq "$DESKTOP/$1" "$PREFIX/$1" >/dev/null 2>&1; }
# A component runs code from the sibling trees it imports (every one imports
# workspace-theme; the wallpaper also workspace-launcher). Those are read once at start-up,
# so a change there is a change to the component: derive the set from the
# imports rather than keep a list that goes stale.
deps_of() {
    grep -rhoE "from ['\"]\.\./[A-Za-z0-9_-]+/" "$DESKTOP/$1" --include='*.js' 2>/dev/null \
        | sed -E "s|.*\.\./([A-Za-z0-9_-]+)/|\1|" | sort -u || true
}
changed=()
for c in workspace-bar workspace-wallpaper workspace-widgets workspace-notifications; do
    hit=""
    tree_differs "$c" && hit="$c"
    if [ -z "$hit" ]; then
        for d in $(deps_of "$c"); do
            if tree_differs "$d"; then hit="$c (via $d)"; break; fi
        done
    fi
    [ -n "$hit" ] && changed+=("$c") && echo "    changed: $hit"
done

# ---- 2 + 3. install ---------------------------------------------------------
say "Installing"
bash "$DESKTOP/session/install-systemd-session.sh" --no-build
# Written whole-or-not (a torn record would send the next update at a half path).
printf '%s\n' "$ROOT" > "$SOURCE_RECORD.$$" && mv -f "$SOURCE_RECORD.$$" "$SOURCE_RECORD"

# ---- 4. restart what changed ------------------------------------------------
session_up=0
systemctl --user is-active --quiet workspace-session.target 2>/dev/null && session_up=1
restarted=()
skipped=()   # changed but not restarted, each with its reason
if [ "${#changed[@]}" -gt 0 ]; then
    if [ "$RESTART" = 0 ]; then
        for c in "${changed[@]}"; do skipped+=("${c#workspace-} (--no-restart)"); done
    elif [ "$session_up" = 0 ]; then
        for c in "${changed[@]}"; do skipped+=("${c#workspace-} (no Workspace session running; starts with the next one)"); done
    else
        say "Restarting changed components"
        for c in "${changed[@]}"; do
            unit="workspace-${c#workspace-}.service"
            if ! systemctl --user is-active --quiet "$unit" 2>/dev/null; then
                skipped+=("${c#workspace-} (unit not active)")
            elif systemctl --user restart "$unit"; then
                restarted+=("${c#workspace-}")
            else
                skipped+=("${c#workspace-} (restart FAILED: journalctl --user -u $unit)")
            fi
        done
    fi
fi

# ---- 5. summary -------------------------------------------------------------
say "Done"
if [ "${#changed[@]}" = 0 ]; then
    echo "    bar, wallpaper, widgets, notifications: unchanged"
fi
if [ "${#restarted[@]}" -gt 0 ]; then
    echo "    restarted: ${restarted[*]}"
fi
for s in "${skipped[@]}"; do
    echo "    not restarted: $s"
done
if [ "$core_before" != "$core_after" ]; then
    if [ "$session_up" = 1 ]; then
        echo "    workspace-core changed: the running compositor is still the old one."
        echo "    LOG OUT AND BACK IN to run the new compositor (this never does that for you)."
    else
        echo "    workspace-core changed: the next login runs it."
    fi
else
    echo "    workspace-core: unchanged"
fi
if [ -s "$DATA_DIR/pending-root-step.sh" ]; then
    echo
    echo "    ROOT STEP PENDING (sudo unavailable). Run:"
    echo "        bash $DATA_DIR/pending-root-step.sh"
fi
