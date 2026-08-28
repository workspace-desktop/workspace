#!/usr/bin/env bash
# Install the systemd-managed Workspace session, USER-LOCAL (no root except the
# one wayland-sessions .desktop the display manager reads). Lays the shell out
# under ~/.local/lib/workspace to match the unit ExecStart paths, installs the
# systemd user units, and (with sudo) drops the session entry the DM lists.
#
#   bash install-systemd-session.sh          # build (release) + install
#   bash install-systemd-session.sh --no-build
set -eu

HERE="$(cd "$(dirname "$0")/.." && pwd)"   # m0/
PREFIX="$HOME/.local/lib/workspace"
UNIT_DIR="$HOME/.config/systemd/user"
DATA_DIR="$HOME/.local/share/workspace"
DO_BUILD=1
[ "${1:-}" = "--no-build" ] && DO_BUILD=0

echo "==> Building the-core (release)"
if [ "$DO_BUILD" = 1 ]; then
    ( cd "$HERE/the-core" && cargo build --release )
fi
CORE_BIN="$HERE/the-core/target/release/the-core"
[ -x "$CORE_BIN" ] || { echo "the-core release binary missing: $CORE_BIN"; exit 1; }

# ONE installer at a time. Two runs share $PREFIX, and with fixed staging names they
# also share their scratch and backup trees: the second run's `rm -rf` deletes the tree
# the first is about to publish, and $PREFIX/the-bar can end up absent entirely — at
# which point workspace-bar.service restarts with no ExecStart script to run. The lock
# is released when this shell exits, however it exits.
mkdir -p "$PREFIX"
if command -v flock >/dev/null 2>&1; then
    exec 9>"$PREFIX/.install.lock"
    if ! flock -w 120 9; then
        echo "another install is running (waited 120s); giving up" >&2
        exit 1
    fi
fi

echo "==> Installing shell payload to $PREFIX"
mkdir -p "$PREFIX" "$UNIT_DIR" "$DATA_DIR"
# The units append logs under the state dir; create it at install time too so
# even the very first login never races systemd's stdio setup (see the wrapper).
mkdir -p "${XDG_STATE_HOME:-$HOME/.local/state}/workspace"
install -m755 "$CORE_BIN" "$PREFIX/the-core"
install -m755 "$HERE/session/lib/run-gjs.sh" "$PREFIX/run-gjs.sh"
install -m755 "$HERE/session/lib/crash-marker.sh" "$PREFIX/crash-marker.sh"
# The GJS component trees + shared config/theme. Staged then SWAPPED, never
# rm -rf'd in place: a live bar watches its extension directory, so deleting the
# tree under a running session made every extension vanish at once and left an
# empty bar with no way to log out (dogfooding report). The swap is two renames
# on the same filesystem, so the window where the payload is absent is a syscall
# wide instead of a whole recursive copy, and a component that reloads mid-swap
# still finds a complete tree.
for d in the-bar the-wallpaper the-notifications the-launcher the-settings \
         the-grid the-shot the-prompt the-portal the-theme the-setup the-intro config; do
    # Per-process names as well as the lock: the lock covers concurrent runs of THIS
    # script, and a stale `.the-bar.new` left by a run that was killed mid-copy would
    # otherwise be adopted as if it were ours.
    stage="$PREFIX/.$d.new.$$"
    old="$PREFIX/.$d.old.$$"
    rm -rf "$stage" "$old"
    cp -a "$HERE/$d" "$stage"
    if [ -e "$PREFIX/$d" ]; then
        mv "$PREFIX/$d" "$old"
    fi
    if ! mv "$stage" "$PREFIX/$d"; then
        # Publishing failed with the old tree already moved aside: put it back rather
        # than leave the component with no files at all.
        echo "install: publishing $d failed; restoring the previous copy" >&2
        [ -e "$old" ] && mv "$old" "$PREFIX/$d"
        rm -rf "$stage"
        exit 1
    fi
    rm -rf "$old"
done
# The systemd path launches components with THESHELL_ROOT at the install prefix.
cp -f "$HERE/RUNNING-AS-A-SESSION.md" "$DATA_DIR/" 2>/dev/null || true

# Settings as a REAL app: a desktop entry so it shows in the app grid/launcher
# (users can lose both the quick-settings gear and the bar menu; the app list
# must always have it). Exec resolved to the installed payload.
APPS_DIR="$HOME/.local/share/applications"
mkdir -p "$APPS_DIR"
# Desktop Entry Exec quoting: the path goes inside double quotes with \ and "
# escaped, so a prefix containing spaces/reserved characters still launches.
EXEC_Q=$(printf '%s' "$PREFIX/the-settings/run-settings.sh" | sed 's/\\/\\\\/g; s/"/\\"/g')
sed "s|^Exec=.*|Exec=\"$EXEC_Q\"|" \
    "$HERE/the-settings/org.theshell.Settings.desktop" > "$APPS_DIR/org.theshell.Settings.desktop"
update-desktop-database "$APPS_DIR" 2>/dev/null || true

echo "==> Installing systemd user units to $UNIT_DIR"
for u in workspace-wayland.socket workspace-compositor.service \
         workspace-bar.service workspace-wallpaper.service \
         workspace-notifications.service workspace-xwayland.service \
         workspace-session.target; do
    install -m644 "$HERE/session/systemd/$u" "$UNIT_DIR/$u"
done
# THESHELL_ROOT for the component units (so extensions/config resolve).
mkdir -p "$UNIT_DIR/workspace-compositor.service.d" \
         "$UNIT_DIR/workspace-bar.service.d" \
         "$UNIT_DIR/workspace-wallpaper.service.d" \
         "$UNIT_DIR/workspace-notifications.service.d"
for svc in compositor bar wallpaper notifications; do
    # Quote the value: a $HOME (hence $PREFIX) containing spaces would otherwise
    # be split by systemd's Environment= parser and truncate the path.
    cat > "$UNIT_DIR/workspace-$svc.service.d/root.conf" <<CONF
[Service]
Environment="THESHELL_ROOT=$PREFIX"
CONF
done
systemctl --user daemon-reload 2>/dev/null || true  # non-fatal: units load at next login

echo "==> Installing the session entry (needs sudo for /usr/local)"
sudo install -m755 "$HERE/session/workspace-systemd-session.sh" /usr/local/bin/workspace-systemd-session
sudo install -m644 "$HERE/session/workspace-systemd.desktop" /usr/share/wayland-sessions/workspace-systemd.desktop
# Portal backend + routing, so screenshots / settings portals resolve (without
# these, external apps' portal requests time out).
sudo install -Dm644 "$HERE/the-portal/theshell.portal" \
    /usr/share/xdg-desktop-portal/portals/theshell.portal
sudo install -Dm644 "$HERE/the-portal/workspace-portals.conf" \
    /usr/share/xdg-desktop-portal/workspace-portals.conf

# The DNS resolver: a SYSTEM service, its polkit action, and the root-only control
# helper the DNS settings page runs under pkexec. Root-owned copies under
# /usr/lib/workspace, deliberately: pkexec elevates whatever path it is handed, so a
# helper left in the user's checkout would be one the user (or anything running as
# them) could replace before typing the password — and the settings page refuses to
# elevate anything but this path. Installing the unit does NOT enable it; the
# Settings → DNS switch does that, after a probe.
RESOLVER_TARGET="${CARGO_TARGET_DIR:-$HERE/the-resolver/target}"
case "$RESOLVER_TARGET" in /*) ;; *) RESOLVER_TARGET="$HERE/the-resolver/$RESOLVER_TARGET" ;; esac
if [ "$DO_BUILD" = 1 ]; then
    echo "==> Building the-resolver (release)"
    ( cd "$HERE/the-resolver" && cargo build --release )
fi
if [ -x "$RESOLVER_TARGET/release/the-resolver" ] && [ -x "$RESOLVER_TARGET/release/the-resolver-ctl" ]; then
    echo "==> Installing the DNS resolver system-wide (needs sudo)"
    sudo install -Dm755 "$RESOLVER_TARGET/release/the-resolver" /usr/lib/workspace/the-resolver
    sudo install -Dm755 "$RESOLVER_TARGET/release/the-resolver-ctl" /usr/lib/workspace/the-resolver-ctl
    sudo install -Dm644 "$HERE/the-resolver/polkit/org.theshell.resolver.policy" \
        /usr/share/polkit-1/actions/org.theshell.resolver.policy
    sudo install -Dm644 "$HERE/the-resolver/systemd/workspace-resolver.service" \
        /etc/systemd/system/workspace-resolver.service
    sudo systemctl daemon-reload || echo "    NOTE: systemctl daemon-reload failed; the unit loads at next boot"
else
    echo "    NOTE: the-resolver is not built; Settings → DNS keeps its advanced modes off."
    echo "          cargo build --release --manifest-path $HERE/the-resolver/Cargo.toml, then rerun."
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
XDPW_TEMPLATE="$HERE/the-portal/xdpw-workspace.conf.in"
if [ ! -e "$XDPW_TEMPLATE" ]; then
    # The screen picker is optional, and the installer must not die because it is
    # missing — `set -e` would abort here, half-installed, over a feature the user may
    # not even use. Screencasting still works; xdg-desktop-portal-wlr falls back to its
    # own chooser.
    echo "    NOTE: no screencast chooser template; leaving $XDPW_CONF alone."
elif [ ! -e "$XDPW_CONF" ] || grep -q 'the-shot/run-output-chooser.sh' "$XDPW_CONF" 2>/dev/null; then
    mkdir -p "$XDPW_DIR"
    sed "s|@PREFIX@|$PREFIX|g" "$XDPW_TEMPLATE" > "$XDPW_CONF"
    echo "    screencast chooser -> $XDPW_CONF"
else
    echo "    NOTE: $XDPW_CONF exists and is hand-edited; left alone."
    echo "          For the visual screen picker set, under [screencast]:"
    echo "            chooser_type=simple"
    echo "            chooser_cmd=$PREFIX/the-shot/run-output-chooser.sh"
fi

echo "==> Done. Log out and pick 'Workspace (systemd)' at the greeter."
echo "    Live test now (nested) with: systemctl --user start workspace-session.target"
