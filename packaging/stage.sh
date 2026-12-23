#!/usr/bin/env bash
# Lays out a built Workspace under DESTDIR the way a distribution package installs it.
# Every package recipe in this folder calls it, so they all ship the same files.
#
#   packaging/stage.sh DESTDIR --pam arch|debian|fedora|suse [--bin DIR]...
#
# --bin names a folder with release binaries. Without it, each crate's own
# target/release is searched, or $CARGO_TARGET_DIR/release when that is set.
set -euo pipefail

LIB=/usr/lib/workspace
DOC=/usr/share/doc/workspace
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
M0="$ROOT/m0"

usage() { sed -n '5p' "$0" | sed 's/^# *//' >&2; exit 2; }
DEST="${1:-}"; [ -n "$DEST" ] && [ "${DEST#-}" = "$DEST" ] || usage
shift
PAM=
BIN_DIRS=()
while [ $# -gt 0 ]; do
    [ $# -ge 2 ] || usage
    case "$1" in
        --pam) PAM="$2" ;;
        --bin) BIN_DIRS+=("$2") ;;
        *) usage ;;
    esac
    shift 2
done
[ -f "$ROOT/packaging/pam/$PAM" ] || usage
if [ "${#BIN_DIRS[@]}" = 0 ]; then
    if [ -n "${CARGO_TARGET_DIR:-}" ]; then
        BIN_DIRS=("$CARGO_TARGET_DIR/release")
    else
        BIN_DIRS=("$M0"/{the-core,the-voice,the-scratch,the-storage,the-usage,the-resolver}/target/release)
    fi
fi

put() { install -D -m"$1" "$2" "$DEST$3"; }

# A package ships everything, so one missing program is an error.
for program in the-core the-lock workspace-agent workspace-xsettings the-voice \
               workspace-scratch workspace-storage workspace-tmp workspace-usage \
               the-resolver the-resolver-ctl; do
    found=
    for dir in "${BIN_DIRS[@]}"; do
        [ -x "$dir/$program" ] && { found="$dir/$program"; break; }
    done
    [ -n "$found" ] || { echo "stage: no release build of $program" >&2; exit 1; }
    put 755 "$found" "$LIB/$program"
done

for part in the-bar the-wallpaper the-widgets the-notifications the-launcher the-settings \
            the-grid the-shot the-prompt the-portal the-theme the-setup the-intro the-tour \
            the-placeholder the-search the-agent config tools; do
    mkdir -p "$DEST$LIB"
    tar -C "$M0" --exclude='*/tests' --exclude='*/target' --exclude='tools/*/docs' \
        --exclude='the-settings/docs' --exclude='the-theme/tools' -cf - "$part" \
        | tar -C "$DEST$LIB" --no-same-owner -xf -
done
for script in cursor-env.sh snapshot.sh run-gjs.sh crash-marker.sh recover-components.sh x11-bridge.sh; do
    put 755 "$M0/session/lib/$script" "$LIB/$script"
done
put 755 "$M0/session/workspace-restore.sh" "$LIB/workspace-restore"
put 755 "$ROOT/packaging/resolver-off.sh" "$LIB/resolver-off"
[ "$PAM" != arch ] || put 644 "$ROOT/packaging/arch/resolver-off.hook" /usr/share/libalpm/hooks/workspace-resolver-off.hook
[ -f "$M0/BUILD-INFO" ] && put 644 "$M0/BUILD-INFO" "$LIB/BUILD-INFO"

mkdir -p "$DEST/usr/bin"
ln -sfn "$LIB/workspace-agent" "$DEST/usr/bin/workspace-agent"
ln -sfn "$LIB/the-widgets/workspace-widget" "$DEST/usr/bin/workspace-widget"
ln -sfn "$LIB/workspace-restore" "$DEST/usr/bin/workspace-restore"
# No link: it finds the rest of the shell from its own path.
printf '#!/bin/sh\nexec %s "$@"\n' "$LIB/tools/workspace-ext/workspace-ext" > "$DEST/usr/bin/workspace-ext"
chmod 755 "$DEST/usr/bin/workspace-ext"
put 755 "$M0/session/workspace-systemd-session.sh" /usr/bin/workspace-session

# The units name the home install. These five components also look for the shell
# tree in THESHELL_ROOT, which the home installer sets with drop-ins.
for unit in "$M0"/session/systemd/*; do
    name="$(basename "$unit")"
    mkdir -p "$DEST/usr/lib/systemd/user"
    edit=(-e "s|%h/.local/lib/workspace|$LIB|g" -e "s|%h/.local/share/workspace|$DOC|g")
    case "$name" in
        workspace-compositor.service|workspace-bar.service|workspace-wallpaper.service|\
        workspace-widgets.service|workspace-notifications.service)
            edit+=(-e "/^\\[Service\\]/a Environment=THESHELL_ROOT=$LIB") ;;
    esac
    sed "${edit[@]}" "$unit" > "$DEST/usr/lib/systemd/user/$name"
    chmod 644 "$DEST/usr/lib/systemd/user/$name"
done
if grep -rn '%h/\.local' "$DEST/usr/lib/systemd/user" >&2; then
    echo "stage: a packaged unit still points into the home folder" >&2
    exit 1
fi

# The apps, with the full path of their start script.
app() { # NAME FOLDER SCRIPT [ICON]
    mkdir -p "$DEST/usr/share/applications"
    sed -e "s|^Exec=.*|Exec=$LIB/$2/$3|" ${4:+-e "s|^Icon=.*|Icon=$LIB/$2/$4|"} \
        "$M0/$2/$1.desktop" > "$DEST/usr/share/applications/$1.desktop"
    chmod 644 "$DEST/usr/share/applications/$1.desktop"
}
app org.theshell.Settings the-settings run-settings.sh
app org.theshell.Monitor tools/workspace-monitor run-monitor.sh
app org.theshell.Tour the-tour run-tour.sh org.theshell.Tour.svg

put 644 "$ROOT/packaging/workspace.desktop" /usr/share/wayland-sessions/workspace.desktop
put 644 "$M0/the-portal/theshell.portal" /usr/share/xdg-desktop-portal/portals/theshell.portal
put 644 "$M0/the-portal/workspace-portals.conf" /usr/share/xdg-desktop-portal/workspace-portals.conf
mkdir -p "$DEST/etc/xdg/xdg-desktop-portal-wlr"
sed "s|@PREFIX@|$LIB|g" "$M0/the-portal/xdpw-workspace.conf.in" \
    > "$DEST/etc/xdg/xdg-desktop-portal-wlr/Workspace"
chmod 644 "$DEST/etc/xdg/xdg-desktop-portal-wlr/Workspace"
put 644 "$ROOT/packaging/pam/$PAM" /etc/pam.d/the-lock
put 644 "$M0/the-resolver/polkit/org.theshell.resolver.policy" /usr/share/polkit-1/actions/org.theshell.resolver.policy
put 644 "$M0/the-storage/polkit/org.theshell.tmp.policy" /usr/share/polkit-1/actions/org.theshell.tmp.policy
put 644 "$M0/the-resolver/systemd/workspace-resolver.service" /usr/lib/systemd/system/workspace-resolver.service

put 644 "$M0/RUNNING-AS-A-SESSION.md" "$DOC/RUNNING-AS-A-SESSION.md"
put 644 "$M0/RESOLVER.md" "$DOC/RESOLVER.md"
put 644 "$M0/CONFIG.md" "$DOC/CONFIG.md"
put 644 "$ROOT/LICENSES.md" "$LIB/LICENSES.md"
put 644 "$ROOT/LICENSE" /usr/share/licenses/workspace-desktop/LICENSE
