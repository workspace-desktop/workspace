#!/usr/bin/env bash
# Makes the PKGBUILD for a build service: the one in git/, but it builds a release from the
# archive of packaging/source.sh, which holds every crate, and needs no network.
#
#   packaging/arch/source-package.sh VERSION OUT_DIR ARCHIVE
set -euo pipefail
[ $# = 3 ] || { sed -n '5p' "$0" | sed 's/^# *//' >&2; exit 2; }
HERE="$(cd "$(dirname "$0")" && pwd)"; mkdir -p "$2"
NAME="workspace-v$1"; SUM="$(sha256sum "$3" | cut -d' ' -f1)"
# pacman allows no hyphen, and sorts 0.1.0alpha.1 before 0.1.0.
sed -E -e "1s/.*/# Made by packaging\/arch\/source-package.sh from git\/PKGBUILD./" \
    -e 's/^pkgname=.*/pkgname=workspace-desktop/' -e "s/^pkgver=.*/pkgver=${1//-/}/" \
    -e "s/^source=.*/source=($NAME.tar.zst)/" -e "s/^sha256sums=.*/sha256sums=($SUM)/" \
    -e 's/^(makedepends=.*) git/\1/' -e '/^(provides|conflicts)=/d' \
    -e '/^(pkgver|prepare)\(\)/,/^\}/d' -e "s/^    cd workspace$/    cd $NAME/" \
    -e '/^    printf .version=/,/BUILD-INFO$/d' "$HERE/git/PKGBUILD" | cat -s > "$2/PKGBUILD"
cp "$HERE/git/workspace-desktop.install" "$2/"
# Every line that knows the other source has to be gone.
! grep -nE 'git|0\.r0|SKIP|BUILD-INFO' "$2/PKGBUILD" | grep -vE '^[0-9]+:(# Made by|url=|.*GitHub)' >&2 || {
    echo 'source-package: git/PKGBUILD changed in a way this script does not know' >&2; exit 1; }
