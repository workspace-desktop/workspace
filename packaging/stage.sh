#!/usr/bin/env bash
# Lays out a built Workspace under DESTDIR the way a distribution package installs it.
# Every package recipe in this folder calls it, so they all ship the same files.
#
#   packaging/stage.sh DESTDIR --pam arch|debian|fedora|suse|none [--prefix DIR] [--bin DIR]...
#
# --prefix is what takes the place of /usr, for a system that keeps programs elsewhere.
# --pam none leaves /etc/pam.d to the system.
# --bin names a folder with release binaries. Without it, each crate's own
# target/release is searched, or $CARGO_TARGET_DIR/release when that is set.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DESKTOP="$ROOT/desktop"

usage() { sed -n '5p' "$0" | sed 's/^# *//' >&2; exit 2; }
DEST="${1:-}"; [ -n "$DEST" ] && [ "${DEST#-}" = "$DEST" ] || usage
shift
PAM=
PREFIX=/usr
BIN_DIRS=()
while [ $# -gt 0 ]; do
    [ $# -ge 2 ] || usage
    case "$1" in
        --pam) PAM="$2" ;;
        --prefix) PREFIX="${2%/}" ;;
        --bin) BIN_DIRS+=("$2") ;;
        *) usage ;;
    esac
    shift 2
done
[ "$PAM" = none ] || [ -f "$ROOT/packaging/pam/$PAM" ] || usage
case "$PREFIX" in /?*) ;; *) usage ;; esac
LIB="$PREFIX/lib/workspace"
DOC="$PREFIX/share/doc/workspace"
if [ "${#BIN_DIRS[@]}" = 0 ]; then
    if [ -n "${CARGO_TARGET_DIR:-}" ]; then
        BIN_DIRS=("$CARGO_TARGET_DIR/release")
    else
        BIN_DIRS=("$DESKTOP"/{workspace-core,workspace-voice,workspace-scratch,workspace-storage,workspace-usage,workspace-picker,workspace-resolver}/target/release)
    fi
fi

put() { install -D -m"$1" "$2" "$DEST$3"; }

# A package ships everything, so one missing program is an error.
for program in workspace-core workspace-lock workspace-agent workspace-xsettings workspace-voice \
               workspace-scratch workspace-storage workspace-tmp workspace-usage workspace-picker \
               workspace-resolver workspace-resolver-ctl; do
    found=
    for dir in "${BIN_DIRS[@]}"; do
        [ -x "$dir/$program" ] && { found="$dir/$program"; break; }
    done
    [ -n "$found" ] || { echo "stage: no release build of $program" >&2; exit 1; }
    put 755 "$found" "$LIB/$program"
done

for part in workspace-bar workspace-wallpaper workspace-widgets workspace-notifications workspace-launcher workspace-settings \
            workspace-grid workspace-shot workspace-prompt workspace-portal workspace-theme workspace-setup workspace-intro workspace-tour \
            workspace-placeholder workspace-search workspace-assistant config tools; do
    mkdir -p "$DEST$LIB"
    tar -C "$DESKTOP" --exclude='*/tests' --exclude='*/target' --exclude='tools/*/docs' \
        --exclude='workspace-settings/docs' --exclude='workspace-theme/tools' -cf - "$part" \
        | tar -C "$DEST$LIB" --no-same-owner -xf -
done
for script in cursor-env.sh keyboard-env.sh snapshot.sh run-gjs.sh crash-marker.sh recover-components.sh x11-bridge.sh; do
    put 755 "$DESKTOP/session/lib/$script" "$LIB/$script"
done
put 755 "$DESKTOP/session/workspace-restore.sh" "$LIB/workspace-restore"
put 755 "$ROOT/packaging/resolver-off.sh" "$LIB/resolver-off"
[ "$PAM" != arch ] || put 644 "$ROOT/packaging/arch/resolver-off.hook" "$PREFIX/share/libalpm/hooks/workspace-resolver-off.hook"
[ -f "$DESKTOP/BUILD-INFO" ] && put 644 "$DESKTOP/BUILD-INFO" "$LIB/BUILD-INFO"

mkdir -p "$DEST$PREFIX/bin"
ln -sfn "$LIB/workspace-agent" "$DEST$PREFIX/bin/workspace-agent"
ln -sfn "$LIB/workspace-widgets/workspace-widget" "$DEST$PREFIX/bin/workspace-widget"
ln -sfn "$LIB/workspace-restore" "$DEST$PREFIX/bin/workspace-restore"
ln -sfn "$LIB/tools/workspace-check/run-check.sh" "$DEST$PREFIX/bin/workspace-check"
# No link: it finds the rest of the shell from its own path.
printf '#!/bin/sh\nexec %s "$@"\n' "$LIB/tools/workspace-ext/workspace-ext" > "$DEST$PREFIX/bin/workspace-ext"
chmod 755 "$DEST$PREFIX/bin/workspace-ext"
put 755 "$DESKTOP/session/workspace-systemd-session.sh" "$PREFIX/bin/workspace-session"

# The units name the home install. These five components also look for the shell
# tree in WORKSPACE_ROOT, which the home installer sets with drop-ins.
for unit in "$DESKTOP"/session/systemd/workspace-*; do
    name="$(basename "$unit")"
    mkdir -p "$DEST$PREFIX/lib/systemd/user"
    edit=(-e "s|%h/.local/lib/workspace|$LIB|g" -e "s|%h/.local/share/workspace|$DOC|g")
    case "$name" in
        workspace-compositor.service|workspace-bar.service|workspace-wallpaper.service|\
        workspace-widgets.service|workspace-notifications.service)
            edit+=(-e "/^\\[Service\\]/a Environment=WORKSPACE_ROOT=$LIB") ;;
    esac
    sed "${edit[@]}" "$unit" > "$DEST$PREFIX/lib/systemd/user/$name"
    chmod 644 "$DEST$PREFIX/lib/systemd/user/$name"
done
if grep -rn '%h/\.local' "$DEST$PREFIX/lib/systemd/user" >&2; then
    echo "stage: a packaged unit still points into the home folder" >&2
    exit 1
fi

# Keeps the desktop in memory when another program fills it.
for dropin in session.slice.d system/user@.service.d system/user.slice.d system/user-.slice.d; do
    case "$dropin" in system/*) to="$dropin" ;; *) to="user/$dropin" ;; esac
    put 644 "$DESKTOP/session/systemd/$dropin/60-workspace-desktop.conf" \
        "$PREFIX/lib/systemd/$to/60-workspace-desktop.conf"
done

# The apps, with the full path of their start script. An icon of our own goes into the icon
# theme, because the overview does not open one from another folder.
app() { # NAME FOLDER SCRIPT [ICON]
    mkdir -p "$DEST$PREFIX/share/applications"
    sed -e "s|^Exec=.*|Exec=$LIB/$2/$3|" ${4:+-e "s|^Icon=.*|Icon=$1|"} \
        "$DESKTOP/$2/$1.desktop" > "$DEST$PREFIX/share/applications/$1.desktop"
    chmod 644 "$DEST$PREFIX/share/applications/$1.desktop"
    [ -z "${4:-}" ] || put 644 "$DESKTOP/$2/$4" "$PREFIX/share/icons/hicolor/scalable/apps/$1.svg"
}
app org.workspacedesktop.Settings workspace-settings run-settings.sh
app org.workspacedesktop.Monitor tools/workspace-monitor run-monitor.sh org.workspacedesktop.Monitor.svg
app org.workspacedesktop.Check tools/workspace-check run-check.sh
app org.workspacedesktop.Tour workspace-tour run-tour.sh org.workspacedesktop.Tour.svg
app org.workspacedesktop.Setup workspace-setup run-setup.sh

put 644 "$ROOT/packaging/workspace.desktop" "$PREFIX/share/wayland-sessions/workspace.desktop"
put 644 "$DESKTOP/workspace-portal/workspace.portal" "$PREFIX/share/xdg-desktop-portal/portals/workspace.portal"
put 644 "$DESKTOP/workspace-portal/workspace-portals.conf" "$PREFIX/share/xdg-desktop-portal/workspace-portals.conf"
mkdir -p "$DEST/etc/xdg/xdg-desktop-portal-wlr"
sed "s|@PREFIX@|$LIB|g" "$DESKTOP/workspace-portal/xdpw-workspace.conf.in" \
    > "$DEST/etc/xdg/xdg-desktop-portal-wlr/Workspace"
chmod 644 "$DEST/etc/xdg/xdg-desktop-portal-wlr/Workspace"
[ "$PAM" = none ] || put 644 "$ROOT/packaging/pam/$PAM" /etc/pam.d/workspace-lock
put 644 "$DESKTOP/workspace-resolver/polkit/org.workspacedesktop.resolver.policy" "$PREFIX/share/polkit-1/actions/org.workspacedesktop.resolver.policy"
put 644 "$DESKTOP/workspace-storage/polkit/org.workspacedesktop.tmp.policy" "$PREFIX/share/polkit-1/actions/org.workspacedesktop.tmp.policy"
put 644 "$DESKTOP/workspace-resolver/systemd/workspace-resolver.service" "$PREFIX/lib/systemd/system/workspace-resolver.service"

put 644 "$DESKTOP/RUNNING-AS-A-SESSION.md" "$DOC/RUNNING-AS-A-SESSION.md"
put 644 "$DESKTOP/RESOLVER.md" "$DOC/RESOLVER.md"
put 644 "$DESKTOP/CONFIG.md" "$DOC/CONFIG.md"
put 644 "$ROOT/LICENSES.md" "$LIB/LICENSES.md"
put 644 "$ROOT/LICENSE" "$PREFIX/share/licenses/workspace-desktop/LICENSE"
