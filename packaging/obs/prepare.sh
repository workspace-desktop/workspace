#!/usr/bin/env bash
# Makes the source packages for the openSUSE Build Service from the current commit. It
# builds them for every system and signs a repository for each.
#
#   packaging/obs/prepare.sh VERSION OUT_DIR
#
# OUT_DIR gets one folder for each package of the project. A folder can hold the recipes of
# several systems, and each system takes the one it knows. Needs cargo, git, curl, zstd and dpkg-dev.
set -euo pipefail
[ $# = 2 ] || { sed -n '5p' "$0" | sed 's/^# *//' >&2; exit 2; }
HERE="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$1"; OUT="$(mkdir -p "$2" && cd "$2" && pwd)"
[ -z "$(ls -A "$OUT")" ] || { echo "prepare: $OUT is not empty" >&2; exit 1; }

DESKTOP="$OUT/workspace-desktop"
ARCHIVE="$("$HERE/source.sh" "$VERSION" "$DESKTOP")"
# The service reads the version before it has rpm, so it has to stand there as it is.
sed -E -e "s/^(%global upstream ).*/\1$VERSION/" -e "s/^(Version: *).*/\1${VERSION/-/\~}/" \
    "$HERE/fedora/workspace-desktop.spec" > "$DESKTOP/workspace-desktop.spec"
[ "$(grep -cE "^(%global upstream|Version: +)[ ]*${VERSION%%-*}" "$DESKTOP/workspace-desktop.spec")" = 2 ] || {
    echo 'prepare: fedora/workspace-desktop.spec has its version in a way this script does not know' >&2; exit 1; }
"$HERE/arch/source-package.sh" "$VERSION" "$DESKTOP" "$ARCHIVE"
"$HERE/debian/source-package.sh" workspace-desktop "$VERSION" "$DESKTOP" "$ARCHIVE"

# Ubuntu has no package of the bridge for X11 apps.
"$HERE/debian/source-package.sh" xwayland-satellite "$OUT/xwayland-satellite"

# Leap has no gtk4-layer-shell. The one of Tumbleweed builds there without changes.
mkdir "$OUT/gtk4-layer-shell"
echo '<link project="openSUSE:Factory" package="gtk4-layer-shell"/>' > "$OUT/gtk4-layer-shell/_link"
