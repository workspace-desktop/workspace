#!/usr/bin/env bash
# Install the systemd-managed session under ~/.local/lib/workspace and its user
# units. System-wide session/portal files and the optional DNS resolver need sudo
# when their contents, permissions, or ownership differ.
#
#   bash install-systemd-session.sh          # build (release) + install
#   bash install-systemd-session.sh --no-build
set -eu

DO_BUILD=1
for arg in "$@"; do
    case "$arg" in
        --no-build) DO_BUILD=0 ;;
        -h|--help) sed -n '2,7p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "install-systemd-session.sh: unknown option $arg" >&2; exit 2 ;;
    esac
done

HERE="$(cd "$(dirname "$0")/.." && pwd)"   # desktop/
PREFIX="$HOME/.local/lib/workspace"
UNIT_DIR="$HOME/.config/systemd/user"
DATA_DIR="$HOME/.local/share/workspace"

# ONE installer at a time. Two runs share $PREFIX, and with fixed staging names they
# also share their scratch and backup trees: the second run's `rm -rf` deletes the tree
# the first is about to publish, and $PREFIX/workspace-bar can end up absent entirely — at
# which point workspace-bar.service restarts with no ExecStart script to run. The lock
# is released when this shell exits, however it exits.
mkdir -p "$PREFIX"
# workspace-update holds this same lock across its change detection + this install,
# and says so; taking it again here (a new open file description) would deadlock.
if [ "${WORKSPACE_INSTALL_LOCK_HELD:-}" != 1 ]; then
    command -v flock >/dev/null 2>&1 || {
        echo "flock (util-linux) is required to serialize Workspace installation" >&2
        exit 1
    }
    exec 9>"$PREFIX/.install.lock"
    if ! flock -n 9; then
        echo "another install is running; waiting for it (up to an hour)"
        if ! flock -w 3600 9; then
            echo "still locked after an hour; giving up" >&2
            exit 1
        fi
    fi
fi

if [ "$DO_BUILD" = 1 ]; then
    echo "==> Building workspace-core (release)"
    ( cd "$HERE/workspace-core" && cargo build --release --locked )
fi
# cargo resolves a RELATIVE CARGO_TARGET_DIR against its own cwd — workspace-core/ here.
TARGET_DIR="${CARGO_TARGET_DIR:-$HERE/workspace-core/target}"
case "$TARGET_DIR" in /*) ;; *) TARGET_DIR="$HERE/workspace-core/$TARGET_DIR" ;; esac
CORE_BIN="$TARGET_DIR/release/workspace-core"
LOCK_BIN="$TARGET_DIR/release/workspace-lock"
[ -x "$LOCK_BIN" ] || { echo "workspace-lock release binary missing: $LOCK_BIN"; exit 1; }
[ -x "$CORE_BIN" ] || { echo "workspace-core release binary missing: $CORE_BIN"; exit 1; }

STORAGE_TARGET="${CARGO_TARGET_DIR:-$HERE/workspace-storage/target}"
case "$STORAGE_TARGET" in /*) ;; *) STORAGE_TARGET="$HERE/workspace-storage/$STORAGE_TARGET" ;; esac
STORAGE_BIN="$STORAGE_TARGET/release/workspace-storage"
if [ "$DO_BUILD" = 1 ]; then
    echo "==> Building workspace-storage (release)"
    ( cd "$HERE/workspace-storage" && cargo build --release --locked )
fi

USAGE_TARGET="${CARGO_TARGET_DIR:-$HERE/workspace-usage/target}"
case "$USAGE_TARGET" in /*) ;; *) USAGE_TARGET="$HERE/workspace-usage/$USAGE_TARGET" ;; esac
USAGE_BIN="$USAGE_TARGET/release/workspace-usage"
if [ "$DO_BUILD" = 1 ]; then
    echo "==> Building workspace-usage (release)"
    ( cd "$HERE/workspace-usage" && cargo build --release --locked )
fi

PICKER_TARGET="${CARGO_TARGET_DIR:-$HERE/workspace-picker/target}"
case "$PICKER_TARGET" in /*) ;; *) PICKER_TARGET="$HERE/workspace-picker/$PICKER_TARGET" ;; esac
PICKER_BIN="$PICKER_TARGET/release/workspace-picker"
if [ "$DO_BUILD" = 1 ]; then
    echo "==> Building workspace-picker (release)"
    ( cd "$HERE/workspace-picker" && cargo build --release --locked )
fi

# A source tree without the helper must not pick up a stale shared target.
VOICE_TARGET="${CARGO_TARGET_DIR:-$HERE/workspace-voice/target}"
case "$VOICE_TARGET" in /*) ;; *) VOICE_TARGET="$HERE/workspace-voice/$VOICE_TARGET" ;; esac
VOICE_BIN="$VOICE_TARGET/release/workspace-voice"
if [ "$DO_BUILD" = 1 ] && [ -f "$HERE/workspace-voice/Cargo.toml" ]; then
    echo "==> Building workspace-voice (release)"
    ( cd "$HERE/workspace-voice" && cargo build --release --locked )
fi

SCRATCH_TARGET="${CARGO_TARGET_DIR:-$HERE/workspace-scratch/target}"
case "$SCRATCH_TARGET" in /*) ;; *) SCRATCH_TARGET="$HERE/workspace-scratch/$SCRATCH_TARGET" ;; esac
SCRATCH_BIN="$SCRATCH_TARGET/release/workspace-scratch"
if [ "$DO_BUILD" = 1 ]; then
    echo "==> Building workspace-scratch (release)"
    ( cd "$HERE/workspace-scratch" && cargo build --release --locked )
fi

# Build the crates before changing the installed payload. --no-build accepts a
# compositor-only tree; the resolver remains optional in that case.
RESOLVER_TARGET="${CARGO_TARGET_DIR:-$HERE/workspace-resolver/target}"
case "$RESOLVER_TARGET" in /*) ;; *) RESOLVER_TARGET="$HERE/workspace-resolver/$RESOLVER_TARGET" ;; esac
if [ "$DO_BUILD" = 1 ]; then
    echo "==> Building workspace-resolver (release)"
    ( cd "$HERE/workspace-resolver" && cargo build --release --locked )
fi

echo "==> Installing shell payload to $PREFIX"
mkdir -p "$PREFIX" "$UNIT_DIR" "$DATA_DIR"
# The units append logs under the state dir; create it at install time too so
# even the very first login never races systemd's stdio setup (see the wrapper).
# Private: the session log in it records app names, window titles and paths. The
# chmod fixes a directory an older install created world-readable.
STATE_DIR="${XDG_STATE_HOME:-$HOME/.local/state}/workspace"
(umask 077 && mkdir -p "$STATE_DIR")
chmod 0700 "$STATE_DIR" || echo "    NOTE: could not make $STATE_DIR private (chmod 0700)" >&2
# The version the About page shows. A release archive carries its own desktop/BUILD-INFO;
# a checkout gets one in the same format from git, and a plain `git archive` gets its
# commit. Git only from the checkout's own repository: a home directory kept in git
# must not lend the shell its commit.
# This run's scratch and backup names carry its PID and a random part. The PID alone
# is not enough: a run killed earlier may have had the same PID, and its backups must
# not look like this run's.
RUN_ID=$(od -An -N8 -tx1 /dev/urandom 2>/dev/null | tr -d ' \n') || RUN_ID=
[ -n "$RUN_ID" ] || RUN_ID="$RANDOM$RANDOM$RANDOM"
RUN_ID="$$-$RUN_ID"
BUILD_INFO="$PREFIX/.BUILD-INFO.src.$RUN_ID"
# The payload: the compositor, its helper scripts, and the GJS component trees with
# the shared config/theme. All of it is staged first and published only once every
# copy succeeded. A failed or interrupted install puts back what it already swapped,
# so the previous payload stays whole instead of half old and half new.
#   name in $PREFIX|source|mode (files only; an empty mode means a directory)
PAYLOAD=(
    "workspace-core|$CORE_BIN|755"
    "cursor-env.sh|$HERE/session/lib/cursor-env.sh|644"
    "keyboard-env.sh|$HERE/session/lib/keyboard-env.sh|644"
    "workspace-lock|$LOCK_BIN|755"
    "run-gjs.sh|$HERE/session/lib/run-gjs.sh|755"
    "crash-marker.sh|$HERE/session/lib/crash-marker.sh|755"
    "recover-components.sh|$HERE/session/lib/recover-components.sh|755"
    "x11-bridge.sh|$HERE/session/lib/x11-bridge.sh|755"
    # Configuration snapshots and the way back to one. The session wrapper sources the
    # first; the second is the hand tool, and it has to work from a TTY when the desktop
    # will not start — which is the only time it really matters.
    "snapshot.sh|$HERE/session/lib/snapshot.sh|755"
    "workspace-restore|$HERE/session/workspace-restore.sh|755"
    "BUILD-INFO|$BUILD_INFO|644"
)
# The Credits page opens this file.
if [ -f "$HERE/../LICENSES.md" ]; then
    PAYLOAD+=("LICENSES.md|$HERE/../LICENSES.md|644")
fi
if [ -x "$SCRATCH_BIN" ]; then
    PAYLOAD+=("workspace-scratch|$SCRATCH_BIN|755")
else
    PAYLOAD+=("workspace-scratch||retire")
fi
if [ -x "$STORAGE_BIN" ]; then
    PAYLOAD+=("workspace-storage|$STORAGE_BIN|755")
else
    PAYLOAD+=("workspace-storage||retire")
fi
if [ -x "$USAGE_BIN" ]; then
    PAYLOAD+=("workspace-usage|$USAGE_BIN|755")
else
    PAYLOAD+=("workspace-usage||retire")
fi
if [ -x "$PICKER_BIN" ]; then
    PAYLOAD+=("workspace-picker|$PICKER_BIN|755")
else
    # Without it, apps get the file picker of GTK.
    PAYLOAD+=("workspace-picker||retire")
fi
# Older compositor-only builds can still install with --no-build.
if [ -x "$TARGET_DIR/release/workspace-agent" ]; then
    PAYLOAD+=("workspace-agent|$TARGET_DIR/release/workspace-agent|755")
fi
if [ -x "$TARGET_DIR/release/workspace-xsettings" ]; then
    PAYLOAD+=("workspace-xsettings|$TARGET_DIR/release/workspace-xsettings|755")
fi
if [ -f "$HERE/workspace-voice/Cargo.toml" ] && [ -x "$VOICE_BIN" ] && [ -f "$VOICE_BIN" ]; then
    PAYLOAD+=("workspace-voice|$VOICE_BIN|755")
else
    # Retire an older helper in the same transaction. On failure it goes back
    # alongside its matching Core. No executable means voice is unavailable.
    PAYLOAD+=("workspace-voice||retire")
fi
# The GJS component trees + shared config/theme. Staged then SWAPPED, never
# rm -rf'd in place: a live bar watches its extension directory, so deleting the
# tree under a running session made every extension vanish at once and left an
# empty bar with no way to log out (dogfooding report). The swap is two renames
# on the same filesystem, so the window where the payload is absent is a syscall
# wide instead of a whole recursive copy, and a component that reloads mid-swap
# still finds a complete tree.
for d in workspace-bar workspace-wallpaper workspace-widgets workspace-notifications workspace-launcher workspace-settings \
         workspace-grid workspace-shot workspace-prompt workspace-portal workspace-theme workspace-setup workspace-intro workspace-tour \
         workspace-placeholder workspace-search workspace-assistant config tools; do
    PAYLOAD+=("$d|$HERE/$d|")
done
# Splits one PAYLOAD entry into name, src, mode, stage and old. Per-run names as well
# as the lock: the lock covers concurrent runs of THIS script, and a stale
# `.workspace-bar.new` left by a run that was killed mid-copy would otherwise be adopted as
# if it were ours.
payload_entry() {
    name="${1%%|*}"; src="${1#*|}"; mode="${src#*|}"; src="${src%%|*}"
    stage="$PREFIX/.$name.new.$RUN_ID"
    old="$PREFIX/.$name.old.$RUN_ID"
}
# Whether a leftover name ending in `.<pid>` (older installers) or `.<pid>-<random>`
# belongs to a running process. This run has created nothing when the sweep runs, so a
# name with this run's PID comes from a dead process that had the same PID.
leftover_is_live() {
    local token="${1##*.}"
    [[ "$token" =~ ^([0-9]+)(-[0-9a-f]+)?$ ]] || return 0
    local pid="${BASH_REMATCH[1]}"
    [ "$pid" != "$$" ] && { kill -0 "$pid" 2>/dev/null || [ -d "/proc/$pid" ]; }
}
# The rollback reads what happened from the files themselves, so it is right at any
# point a signal can stop the script: once publishing starts, a missing stage means
# its new copy is in place, and an existing old copy means the previous one was saved.
publishing=0
fresh=0
payload_abort() {
    trap - EXIT INT TERM HUP
    set +e
    local spec stuck problem=
    local failed=() kept=() missing=()
    for spec in "${PAYLOAD[@]}"; do
        payload_entry "$spec"
        stuck=0
        if [ "$publishing" = 1 ]; then
            if [ "$mode" = retire ]; then
                if [ -e "$old" ] || [ -L "$old" ]; then
                    mv -T "$old" "$PREFIX/$name" || stuck=1
                fi
            elif [ -n "$mode" ]; then
                if [ -e "$old" ]; then
                    # Stopped between the hard link and the rename: both names are the
                    # same file and the live one is intact. mv refuses that pair.
                    if [ "$old" -ef "$PREFIX/$name" ]; then
                        rm -f "$old" || stuck=1
                    else
                        mv -f "$old" "$PREFIX/$name" || stuck=1
                    fi
                elif [ ! -e "$stage" ]; then
                    rm -f "$PREFIX/$name" || stuck=1
                fi
            else
                if [ ! -e "$stage" ]; then
                    mv "$PREFIX/$name" "$stage" 2>/dev/null || rm -rf "$PREFIX/$name"
                fi
                # A new tree that is still there could not be moved aside. Moving the
                # previous one now would put it inside the new tree instead of back.
                if [ -e "$PREFIX/$name" ] || [ -L "$PREFIX/$name" ]; then
                    if [ -e "$old" ] || [ ! -e "$stage" ]; then stuck=1; fi
                elif [ -e "$old" ]; then
                    mv "$old" "$PREFIX/$name" || stuck=1
                fi
            fi
        fi
        rm -rf "$stage"
        # The previous copy stays when it could not go back, so nothing is lost.
        if [ "$stuck" = 1 ]; then
            failed+=("$name")
            if [ -e "$old" ]; then kept+=("$old"); fi
        else
            rm -rf "$old"
        fi
        # Older installations may have neither build metadata nor optional helpers.
        case "$name" in BUILD-INFO|LICENSES.md|workspace-voice|workspace-storage|workspace-scratch|workspace-usage|workspace-picker|keyboard-env.sh) continue ;; esac
        if [ ! -e "$PREFIX/$name" ] && [ ! -L "$PREFIX/$name" ]; then
            missing+=("$name")
        fi
    done
    rm -f "$BUILD_INFO"
    if [ "${#failed[@]}" -gt 0 ]; then
        problem="could not roll back ${failed[*]}"
    fi
    if [ "${#missing[@]}" -gt 0 ]; then
        problem="${problem:+$problem; }$PREFIX has no ${missing[*]}"
    fi
    if [ "${#adopted[@]}" -gt 0 ]; then
        problem="${problem:+$problem; }${adopted[*]} is the copy an interrupted install had staged, not a finished installation"
    fi
    if [ "$fresh" = 1 ] && [ "${#failed[@]}" -eq 0 ]; then
        echo "install: $1; nothing was installed. Run the installer again." >&2
    elif [ -n "$problem" ]; then
        echo "install: $1; $problem. Run the installer again; it replaces the whole payload." >&2
        if [ "${#kept[@]}" -gt 0 ]; then
            echo "install: the previous copies are kept as ${kept[*]}" >&2
        fi
    else
        echo "install: $1; the previous installation is back in place" >&2
    fi
    exit 1
}
# A run that died without its traps (SIGKILL, the OOM killer, a power cut) leaves its
# staged and saved copies behind, named with its PID. The lock rules out a live
# installer, and a live PID is left alone anyway. This run publishes the whole payload,
# which also repairs a half-published one. A run killed between the two renames of a
# directory leaves that component missing, though, and this run may still fail before
# it publishes. So a missing component first gets the dead run's saved copy back (the
# version installed before), or its staged copy when there is no saved one. Saved
# copies may be the only ones left of what that run had replaced, so the rest stay
# until this run has published everything. Staged copies go once the component exists.
interrupted=0
stale_old=()
adopted=()   # components put back from a staged copy, which was never published
for spec in "${PAYLOAD[@]}"; do
    payload_entry "$spec"
    dead_old=()
    dead_new=()
    for leftover in "$PREFIX/.$name.old."* "$PREFIX/.$name.new."*; do
        [ -e "$leftover" ] || [ -L "$leftover" ] || continue
        leftover_is_live "$leftover" && continue
        interrupted=1
        case "$leftover" in
            "$PREFIX/.$name.old."*) dead_old+=("$leftover") ;;
            *) dead_new+=("$leftover") ;;
        esac
    done
    if [ ! -e "$PREFIX/$name" ] && [ ! -L "$PREFIX/$name" ]; then
        for leftover in "${dead_old[@]}" "${dead_new[@]}"; do
            if mv -T "$leftover" "$PREFIX/$name"; then
                echo "    $name was missing; put back $leftover"
                case "$leftover" in "$PREFIX/.$name.new."*) adopted+=("$name") ;; esac
                break
            fi
        done
    fi
    for leftover in "${dead_old[@]}"; do
        if [ -e "$leftover" ] || [ -L "$leftover" ]; then stale_old+=("$leftover"); fi
    done
    for leftover in "${dead_new[@]}"; do
        if [ ! -e "$leftover" ] && [ ! -L "$leftover" ]; then continue; fi
        if [ -e "$PREFIX/$name" ] || [ -L "$PREFIX/$name" ]; then
            rm -rf "$leftover" || echo "    NOTE: could not remove $leftover" >&2
        else
            echo "    NOTE: $PREFIX/$name is missing; keeping $leftover" >&2
        fi
    done
done
for leftover in "$PREFIX/.BUILD-INFO.src."*; do
    [ -e "$leftover" ] || continue
    leftover_is_live "$leftover" && continue
    rm -f "$leftover" || echo "    NOTE: could not remove $leftover" >&2
done
if [ "$interrupted" = 1 ]; then
    echo "    An earlier install was interrupted; this install replaces the whole payload."
fi
# Whether any of the payload is in place yet. A first install that fails has nothing to
# put back, so it says that instead of naming every component as missing.
fresh=1
for spec in "${PAYLOAD[@]}"; do
    payload_entry "$spec"
    if [ -e "$PREFIX/$name" ] || [ -L "$PREFIX/$name" ]; then fresh=0; break; fi
done
trap 'payload_abort "install stopped before it finished"' EXIT INT TERM HUP
if [ -f "$HERE/BUILD-INFO" ]; then
    cp "$HERE/BUILD-INFO" "$BUILD_INFO"
else
    TOP="$(cd "$HERE/.." && pwd -P)"
    if [ "$(git -C "$TOP" rev-parse --show-toplevel 2>/dev/null)" = "$TOP" ]; then
        GIT_VERSION="$(git -C "$TOP" describe --always --dirty 2>/dev/null || echo unknown)"
        GIT_COMMIT="$(git -C "$TOP" rev-parse HEAD 2>/dev/null || echo unknown)"
    else
        # An extracted `git archive` has no repository, but git wrote the commit into
        # this file. A checkout's copy still holds the placeholder and is skipped.
        GIT_VERSION=unknown GIT_COMMIT=unknown
        if [ -r "$HERE/session/archive-commit" ]; then
            while IFS= read -r line; do
                if [[ "$line" =~ ^commit=([0-9a-f]{40}|[0-9a-f]{64})$ ]]; then
                    GIT_COMMIT="${BASH_REMATCH[1]}"
                    break
                fi
            done < "$HERE/session/archive-commit"
        fi
    fi
    {
        echo "version=$GIT_VERSION"
        echo "commit=$GIT_COMMIT"
        echo "built=$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null)"
        echo "rustc=$(rustc --version 2>/dev/null || echo unknown)"
        echo "arch=$(uname -m 2>/dev/null)"
        echo "glibc=$(ldd --version 2>/dev/null | head -1)"
        echo "workspace-core-sha256=$(sha256sum "$CORE_BIN" 2>/dev/null | cut -d' ' -f1)"
    } > "$BUILD_INFO"
fi
for spec in "${PAYLOAD[@]}"; do
    payload_entry "$spec"
    rm -rf "$stage" "$old"
    if [ "$mode" = retire ]; then continue; fi
    if [ -n "$mode" ]; then
        install -m"$mode" "$src" "$stage" || payload_abort "copying $name failed"
    else
        cp -a "$src" "$stage" || payload_abort "copying $name failed"
    fi
done
publishing=1
for spec in "${PAYLOAD[@]}"; do
    payload_entry "$spec"
    if [ "$mode" = retire ]; then
        if [ -f "$PREFIX/$name" ] || [ -L "$PREFIX/$name" ]; then
            mv -T "$PREFIX/$name" "$old" || payload_abort "retiring $name failed"
        fi
    elif [ -n "$mode" ]; then
        # A file is replaced by one rename, so it is never missing. The hard link
        # keeps the old copy for a rollback.
        if [ -e "$PREFIX/$name" ]; then
            ln -f "$PREFIX/$name" "$old" || payload_abort "publishing $name failed"
        fi
        mv -f "$stage" "$PREFIX/$name" || payload_abort "publishing $name failed"
    else
        if [ -e "$PREFIX/$name" ]; then
            mv "$PREFIX/$name" "$old" || payload_abort "publishing $name failed"
        fi
        mv "$stage" "$PREFIX/$name" || payload_abort "publishing $name failed"
    fi
done
trap - EXIT INT TERM HUP
rm -f "$BUILD_INFO"
for spec in "${PAYLOAD[@]}"; do
    payload_entry "$spec"
    if [ "$mode" = retire ] && { [ -e "$old" ] || [ -L "$old" ]; }; then
        echo "    Retired $name because this build does not include it."
    fi
    rm -rf "$old" || echo "    NOTE: could not remove $old" >&2
done
for leftover in "${stale_old[@]}"; do
    rm -rf "$leftover" || echo "    NOTE: could not remove $leftover" >&2
done
# The systemd path launches components with WORKSPACE_ROOT at the install prefix.
cp -f "$HERE/RUNNING-AS-A-SESSION.md" "$DATA_DIR/" 2>/dev/null || true

# Settings as a REAL app: a desktop entry so it shows in the app grid/launcher
# (users can lose both the quick-settings gear and the bar menu; the app list
# must always have it). Exec resolved to the installed payload.
APPS_DIR="$HOME/.local/share/applications"
mkdir -p "$APPS_DIR"
# Desktop Entry Exec quoting: the path goes inside double quotes with \ and "
# escaped, so a prefix containing spaces/reserved characters still launches.
EXEC_Q=$(printf '%s' "$PREFIX/workspace-settings/run-settings.sh" | sed 's/\\/\\\\/g; s/"/\\"/g; s/%/%%/g')
# Verified with GLib's loader: spaces, & | ( ) [ ] $ ' and \ in the prefix launch the
# exact script; a prefix containing " or % is rejected by GLib itself (its binary-token
# scan cannot read \" or %%) — a GLib limit, not this writer's.
# awk + ENVIRON, not a sed replacement: `&`, `|` and `\` in the prefix would be sed syntax.
EXEC_LINE="Exec=\"$EXEC_Q\"" awk '/^Exec=/ { print ENVIRON["EXEC_LINE"]; next } { print }' \
    "$HERE/workspace-settings/org.workspacedesktop.Settings.desktop" > "$APPS_DIR/org.workspacedesktop.Settings.desktop"
# The monitor (tools/workspace-monitor) as an app too: process/CPU/memory view of
# the shell's own components, the session log, the compositor's live state.
EXEC_M=$(printf '%s' "$PREFIX/tools/workspace-monitor/run-monitor.sh" | sed 's/\\/\\\\/g; s/"/\\"/g; s/%/%%/g')
EXEC_LINE="Exec=\"$EXEC_M\"" awk '/^Exec=/ { print ENVIRON["EXEC_LINE"]; next } { print }' \
    "$HERE/tools/workspace-monitor/org.workspacedesktop.Monitor.desktop" > "$APPS_DIR/org.workspacedesktop.Monitor.desktop"
# The hardware check, the same way.
EXEC_C=$(printf '%s' "$PREFIX/tools/workspace-check/run-check.sh" | sed 's/\\/\\\\/g; s/"/\\"/g; s/%/%%/g')
EXEC_LINE="Exec=\"$EXEC_C\"" awk '/^Exec=/ { print ENVIRON["EXEC_LINE"]; next } { print }' \
    "$HERE/tools/workspace-check/org.workspacedesktop.Check.desktop" > "$APPS_DIR/org.workspacedesktop.Check.desktop"
# The tour, so its windows have a name and an icon. The icon lives beside it.
EXEC_T=$(printf '%s' "$PREFIX/workspace-tour/run-tour.sh" | sed 's/\\/\\\\/g; s/"/\\"/g; s/%/%%/g')
EXEC_LINE="Exec=\"$EXEC_T\"" ICON_LINE="Icon=$PREFIX/workspace-tour/org.workspacedesktop.Tour.svg" \
    awk '/^Exec=/ { print ENVIRON["EXEC_LINE"]; next } /^Icon=/ { print ENVIRON["ICON_LINE"]; next } { print }' \
    "$HERE/workspace-tour/org.workspacedesktop.Tour.desktop" > "$APPS_DIR/org.workspacedesktop.Tour.desktop"
# The setup window has a name and an icon through it.
EXEC_U=$(printf '%s' "$PREFIX/workspace-setup/run-setup.sh" | sed 's/\\/\\\\/g; s/"/\\"/g; s/%/%%/g')
EXEC_LINE="Exec=\"$EXEC_U\"" awk '/^Exec=/ { print ENVIRON["EXEC_LINE"]; next } { print }' \
    "$HERE/workspace-setup/org.workspacedesktop.Setup.desktop" > "$APPS_DIR/org.workspacedesktop.Setup.desktop"
update-desktop-database "$APPS_DIR" 2>/dev/null || true

echo "==> Installing systemd user units to $UNIT_DIR"
for u in workspace-wayland.socket workspace-compositor.service \
         workspace-bar.service workspace-wallpaper.service \
         workspace-notifications.service workspace-xwayland.service \
         workspace-widgets.service workspace-widgets.path \
         workspace-x11.socket workspace-x11-hold.service workspace-xsettings.service \
         workspace-recover.service workspace-recover.timer \
         workspace-trash-cleanup.service workspace-trash-cleanup.timer \
         workspace-session.target; do
    install -m644 "$HERE/session/systemd/$u" "$UNIT_DIR/$u"
done
# Keeps the desktop in memory when another program fills it. The files for the system
# manager that belong to it are in ROOT_FILES.
MEMORY_CONF=60-workspace-desktop.conf
# Whether someone switched the systemd file $1 off with a link to /dev/null. Then it stays off.
switched_off() {
    [ "$(stat -L -c %t:%T "$1" 2>/dev/null)" = 1:3 ] || return 1
    echo "    $1 is switched off with a link to /dev/null, so it stays off"
}
switched_off "$UNIT_DIR/session.slice.d/$MEMORY_CONF" \
    || install -D -m644 "$HERE/session/systemd/session.slice.d/$MEMORY_CONF" "$UNIT_DIR/session.slice.d/$MEMORY_CONF"
# WORKSPACE_ROOT for the component units (so extensions/config resolve).
mkdir -p "$UNIT_DIR/workspace-compositor.service.d" \
         "$UNIT_DIR/workspace-bar.service.d" \
         "$UNIT_DIR/workspace-wallpaper.service.d" \
         "$UNIT_DIR/workspace-widgets.service.d" \
         "$UNIT_DIR/workspace-notifications.service.d"
for svc in compositor bar wallpaper widgets notifications; do
    # Quote the value: a $HOME (hence $PREFIX) containing spaces would otherwise
    # be split by systemd's Environment= parser and truncate the path.
    cat > "$UNIT_DIR/workspace-$svc.service.d/root.conf" <<CONF
[Service]
Environment="WORKSPACE_ROOT=$PREFIX"
CONF
done
systemctl --user daemon-reload 2>/dev/null || true  # non-fatal: units load at next login

# The one-command updater: `workspace-update` rebuilds and reinstalls from the
# checkout recorded here, so the next update needs no path and no thinking.
install -m755 "$HERE/session/workspace-update.sh" "$PREFIX/workspace-update"
mkdir -p "$HOME/.local/bin"
ln -sfn "$PREFIX/workspace-update" "$HOME/.local/bin/workspace-update"
ln -sfn "$PREFIX/workspace-widgets/workspace-widget" "$HOME/.local/bin/workspace-widget"
ln -sfn "$PREFIX/tools/workspace-check/run-check.sh" "$HOME/.local/bin/workspace-check"
# No link: it finds the rest of the shell from its own path.
rm -f "$HOME/.local/bin/workspace-ext"
printf '#!/usr/bin/env bash\nexec %q "$@"\n' "$PREFIX/tools/workspace-ext/workspace-ext" > "$HOME/.local/bin/workspace-ext"
chmod 755 "$HOME/.local/bin/workspace-ext"
if [ -x "$TARGET_DIR/release/workspace-agent" ]; then
    ln -sfn "$PREFIX/workspace-agent" "$HOME/.local/bin/workspace-agent"
fi
# Whole-or-not: a reader between truncate and write would see an empty record.
printf '%s\n' "$(cd "$HERE/.." && pwd)" > "$DATA_DIR/.source-tree.$$" \
    && mv -f "$DATA_DIR/.source-tree.$$" "$DATA_DIR/source-tree"

echo "==> Root-owned files (session entry, portal routing, resolver)"
# Only touched when they differ from what is installed: a routine update of the
# shell payload must not ask for a password. When they DO differ and there is no
# terminal to ask on, the commands are left in a script to run later instead of
# aborting the whole install half-way (that happened, silently, behind a pipe).
#   src|dest|mode
ROOT_FILES=(
    "$HERE/session/workspace-systemd-session.sh|/usr/local/bin/workspace-systemd-session|755"
    "$HERE/session/workspace-systemd.desktop|/usr/share/wayland-sessions/workspace-systemd.desktop|644"
    "$HERE/workspace-portal/workspace.portal|/usr/share/xdg-desktop-portal/portals/workspace.portal|644"
    "$HERE/workspace-portal/workspace-portals.conf|/usr/share/xdg-desktop-portal/workspace-portals.conf|644"
)
for d in user@.service.d user.slice.d user-.slice.d; do
    ROOT_FILES+=("$HERE/session/systemd/system/$d/$MEMORY_CONF|/etc/systemd/system/$d/$MEMORY_CONF|644")
done
# The resolver is installed but never enabled here. Settings → DNS owns activation.
if [ -x "$RESOLVER_TARGET/release/workspace-resolver" ] && [ -x "$RESOLVER_TARGET/release/workspace-resolver-ctl" ]; then
    ROOT_FILES+=(
        "$RESOLVER_TARGET/release/workspace-resolver|/usr/lib/workspace/workspace-resolver|755"
        "$RESOLVER_TARGET/release/workspace-resolver-ctl|/usr/lib/workspace/workspace-resolver-ctl|755"
        "$HERE/workspace-resolver/polkit/org.workspacedesktop.resolver.policy|/usr/share/polkit-1/actions/org.workspacedesktop.resolver.policy|644"
        "$HERE/workspace-resolver/systemd/workspace-resolver.service|/etc/systemd/system/workspace-resolver.service|644"
    )
else
    echo "    NOTE: resolver binaries missing; leaving the system resolver installation unchanged."
fi
# Settings → Storage runs this as root after a password. It changes nothing by itself.
if [ -x "$STORAGE_TARGET/release/workspace-tmp" ]; then
    ROOT_FILES+=(
        "$STORAGE_TARGET/release/workspace-tmp|/usr/lib/workspace/workspace-tmp|755"
        "$HERE/workspace-storage/polkit/org.workspacedesktop.tmp.policy|/usr/share/polkit-1/actions/org.workspacedesktop.tmp.policy|644"
    )
fi
ROOT_RELOAD=0
RESOLVER_CHANGED=0
MEMORY_CHANGED=0
PENDING="$DATA_DIR/pending-root-step.sh"
# Every such script has a folder of its own with its files. Remove all but the folder $1.
drop_pending_files() {
    local d
    for d in "$DATA_DIR"/pending-root-files* "$DATA_DIR"/.pending-root-files.*; do
        [ "$d" = "${1:-}" ] || rm -rf -- "$d"
    done
}
root_todo=()   # the specs that differ
root_after=()  # the commands that follow them, for $PENDING
for spec in "${ROOT_FILES[@]}"; do
    src="${spec%%|*}"; rest="${spec#*|}"; dest="${rest%%|*}"; mode="${rest#*|}"
    if [[ "$dest" = /etc/systemd/* ]] && switched_off "$dest"; then continue; fi
    # Content AND mode: a session script that lost its x bit is as broken as a stale one.
    if ! cmp -s "$src" "$dest" || [ "$(stat -c %a "$dest" 2>/dev/null)" != "$mode" ] \
       || [ "$(stat -c %u:%g "$dest" 2>/dev/null)" != "0:0" ]; then
        root_todo+=("$spec")
        case "$dest" in /etc/systemd/system/*) ROOT_RELOAD=1 ;; esac
        case "$dest" in
            /usr/lib/workspace/workspace-resolver*) RESOLVER_CHANGED=1 ;;
            */"$MEMORY_CONF") MEMORY_CHANGED=1 ;;
        esac
    fi
done
if [ "$ROOT_RELOAD" = 1 ]; then
    root_after+=("sudo systemctl daemon-reload || echo 'NOTE: systemd reload failed; run sudo systemctl daemon-reload when the system bus is available.'")
fi
if [ "$RESOLVER_CHANGED" = 1 ]; then
    root_after+=("echo 'Resolver binaries updated. If DNS uses Workspace, run sudo systemctl restart workspace-resolver to load them.'")
fi
# Never restart the user manager for it: that ends every program of the user.
MEMORY_NOTE='The protection for a full memory starts when you restart the computer.'
if [ "$MEMORY_CHANGED" = 1 ]; then
    root_after+=("echo '$MEMORY_NOTE'")
fi
if [ "${#root_todo[@]}" = 0 ]; then
    echo "    up to date; no sudo needed"
    rm -rf "$PENDING"; drop_pending_files
elif command -v sudo >/dev/null 2>&1 \
     && { [ -t 0 ] || sudo -n true 2>/dev/null; }; then
    for spec in "${root_todo[@]}"; do
        src="${spec%%|*}"; rest="${spec#*|}"; dest="${rest%%|*}"; mode="${rest#*|}"
        echo "    sudo install -Dm$mode $src $dest"
        sudo install -D -o root -g root -m "$mode" "$src" "$dest"
    done
    if [ "$ROOT_RELOAD" = 1 ]; then
        sudo systemctl daemon-reload || echo "    NOTE: systemd reload failed; run sudo systemctl daemon-reload when the system bus is available."
    fi
    if [ "$RESOLVER_CHANGED" = 1 ]; then
        echo "    Resolver binaries updated. If DNS uses Workspace, run sudo systemctl restart workspace-resolver to load them."
    fi
    if [ "$MEMORY_CHANGED" = 1 ]; then
        echo "    $MEMORY_NOTE"
    fi
    rm -rf "$PENDING"; drop_pending_files
else
    # The directory must be ours and closed to others: whoever can write to it can
    # rename their own script over this one before it is run with sudo.
    if [ ! -O "$DATA_DIR" ]; then
        echo "install: $DATA_DIR belongs to another user, so the root step is not written there." >&2
        echo "         Do not run $PENDING: someone else may have written it. Take the directory back (chown) and run the installer again." >&2
        exit 1
    fi
    data_mode=$(stat -L -c %a "$DATA_DIR/" 2>/dev/null) || data_mode=
    if [ -z "$data_mode" ] || (( 8#$data_mode & 8#022 )); then
        if ! chmod go-w "$DATA_DIR/"; then
            echo "install: other users may be able to write to $DATA_DIR and chmod go-w failed; not writing the root step" >&2
            exit 1
        fi
        [ -z "$data_mode" ] || echo "    NOTE: other users could write to $DATA_DIR; removed their write permission."
    fi
    # The files themselves wait there too. The tree this installer runs from can be
    # gone by then, and when it was in /tmp anyone may have put another one in its place.
    pending_files=$(umask 077 && mktemp -d "$DATA_DIR/pending-root-files.XXXXXX")
    root_cmds=()
    for spec in "${root_todo[@]}"; do
        src="${spec%%|*}"; rest="${spec#*|}"; dest="${rest%%|*}"; mode="${rest#*|}"
        # The whole path as the name, because several files are called $MEMORY_CONF.
        copy="${dest#/}"
        copy="$pending_files/${copy//\//-}"
        cp -- "$src" "$copy"
        # The script can run much later, and the file can be switched off by then.
        off=
        [[ "$dest" != /etc/systemd/* ]] || off="[ \"\$(stat -L -c %t:%T $(printf '%q' "$dest") 2>/dev/null)\" = 1:3 ] || "
        root_cmds+=("${off}sudo install -D -o root -g root -m $mode $(printf '%q' "$copy") $(printf '%q' "$dest")")
    done
    root_cmds+=("${root_after[@]}")
    # A new private file renamed over the old one, never a write into it. Whatever is
    # at that path now gets replaced, not trusted: a file another user owns, one that
    # others can write, or a symlink. A reader never sees half a script either.
    pending_tmp=$(umask 077 && mktemp "$DATA_DIR/.pending-root-step.XXXXXX")
    if ! {
        echo '#!/usr/bin/env bash'
        echo '# Root-owned files the last Workspace install could not update with sudo.'
        echo '# Run: bash '"$PENDING"
        echo 'set -e'
        printf '%s\n' "${root_cmds[@]}"
    } > "$pending_tmp" || ! chmod 0600 "$pending_tmp" || ! mv -fT "$pending_tmp" "$PENDING"; then
        rm -rf "$pending_tmp" "$pending_files"
        echo "install: could not write $PENDING" >&2
        exit 1
    fi
    # Only now: until here the script before this one was there, and it needs its files.
    drop_pending_files "$pending_files"
    echo "    SUDO UNAVAILABLE; the commands are in $PENDING — run it when you can:"
    printf '        %s\n' "${root_cmds[@]}"
fi

# The screencast output picker. xdpw's default chooser is slurp — a bare crosshair with
# no indication that a choice is being asked for; this points it at the shell's own
# window instead. USER-scoped and desktop-specific ($XDG_CURRENT_DESKTOP filename), so it
# applies only to Workspace logins and needs no root.
#
# Never clobber a hand-edited file: only write when it is absent or still carries our
# marker, so someone who tuned max_fps or swapped the chooser keeps their version.
XDPW_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal-wlr"
XDPW_CONF="$XDPW_DIR/Workspace"
XDPW_TEMPLATE="$HERE/workspace-portal/xdpw-workspace.conf.in"
if [ ! -e "$XDPW_TEMPLATE" ]; then
    # The screen picker is optional, and the installer must not die because it is
    # missing — `set -e` would abort here, half-installed, over a feature the user may
    # not even use. Screencasting still works; xdg-desktop-portal-wlr falls back to its
    # own chooser.
    echo "    NOTE: no screencast chooser template; leaving $XDPW_CONF alone."
elif [ ! -e "$XDPW_CONF" ] || grep -q 'workspace-shot/run-output-chooser.sh' "$XDPW_CONF" 2>/dev/null; then
    mkdir -p "$XDPW_DIR"
    sed "s|@PREFIX@|$PREFIX|g" "$XDPW_TEMPLATE" > "$XDPW_CONF"
    echo "    screencast chooser -> $XDPW_CONF"
else
    echo "    NOTE: $XDPW_CONF exists and is hand-edited; left alone."
    echo "          For the visual screen picker set, under [screencast]:"
    echo "            chooser_type=simple"
    echo "            chooser_cmd=$PREFIX/workspace-shot/run-output-chooser.sh"
fi

echo "==> Done. Log out and pick 'Workspace (systemd)' at the greeter."
echo "    For a nested test, run: WORKSPACE_BACKEND=winit bash $HERE/dev-supervisor.sh"
