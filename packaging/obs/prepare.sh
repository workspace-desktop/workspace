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
VERSION="$1"
# The archive holds the commit, the recipes come from the folder. They have to be the same.
CHANGES="$(git -C "$HERE" status --porcelain -- .)"
[ -z "$CHANGES" ] || { echo 'prepare: commit the changes in packaging/ first' >&2; exit 1; }
OUT="$(mkdir -p "$2" && cd "$2" && pwd)"
FILES="$(ls -A "$OUT")"
[ -z "$FILES" ] || { echo "prepare: $OUT is not empty" >&2; exit 1; }

DESKTOP="$OUT/workspace-desktop"
ARCHIVE="$("$HERE/source.sh" "$VERSION" "$DESKTOP")"
# The service reads the version before it has rpm, so it has to stand there as it is.
sed -E -e "s/^(%global upstream ).*/\1$VERSION/" -e "s/^(Version: *).*/\1${VERSION//-/\~}/" \
    "$HERE/fedora/workspace-desktop.spec" > "$DESKTOP/workspace-desktop.spec"
grep -qFx "%global upstream $VERSION" "$DESKTOP/workspace-desktop.spec" &&
    [ "$(sed -nE 's/^Version: +//p' "$DESKTOP/workspace-desktop.spec")" = "${VERSION//-/\~}" ] || {
    echo 'prepare: fedora/workspace-desktop.spec has its version in a way this script does not know' >&2; exit 1; }
"$HERE/arch/source-package.sh" "$VERSION" "$DESKTOP" "$ARCHIVE"
"$HERE/debian/source-package.sh" workspace-desktop "$VERSION" "$DESKTOP" "$ARCHIVE"
# The compositor needs more memory and space to compile than the smallest computers there have.
cat > "$DESKTOP/_constraints" <<'CONSTRAINTS'
<constraints>
  <hardware>
    <memory><size unit="G">10</size></memory>
    <disk><size unit="G">20</size></disk>
    <processors>4</processors>
  </hardware>
</constraints>
CONSTRAINTS

# Debian and Ubuntu have no package of the bridge for X11 apps.
"$HERE/debian/source-package.sh" xwayland-satellite "$OUT/xwayland-satellite"
# Only for Ubuntu 24.04.
"$HERE/debian/source-package.sh" workspace-noble "$OUT/workspace-noble"

# Leap has no gtk4-layer-shell. The one of Tumbleweed builds there without changes.
mkdir "$OUT/gtk4-layer-shell"
echo '<link project="openSUSE:Factory" package="gtk4-layer-shell"/>' > "$OUT/gtk4-layer-shell/_link"
