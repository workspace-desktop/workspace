#!/usr/bin/env bash
# Builds xwayland-satellite, the bridge for X11 apps, as a .deb. Debian and Ubuntu have
# no package of it. The version sorts below one of theirs, so theirs replaces it.
#
#   packaging/debian/build-xwayland-satellite.sh OUT_DIR [SOURCE_FOLDER]
#   packaging/debian/build-xwayland-satellite.sh --source OUT_DIR
#   packaging/debian/build-xwayland-satellite.sh --version
#
# --source downloads the release and makes an archive with every crate in it. A build
# with SOURCE_FOLDER, the unpacked archive, needs no network.
# Needs cargo, curl, dpkg-dev, binutils, zstd, gcc, clang, libclang-dev, pkgconf, libxcb1-dev
# and libxcb-cursor-dev.
set -euo pipefail
umask 022
UPSTREAM=0.8.3
SHA256=8b32873d7d740143ce9efa3cfb43c17d0176b89d2e8ffaa497db709f154fc478
VERSION="$UPSTREAM~workspace1"
SOURCE_URL="https://github.com/Supreeeme/xwayland-satellite/archive/refs/tags/v$UPSTREAM.tar.gz"
[ "${1:-}" != --version ] || { echo "$VERSION"; exit; }
ONLY_SOURCE=; [ "${1:-}" != --source ] || { ONLY_SOURCE=1; shift; }
OUT="$(mkdir -p "${1:?output folder}" && cd "$1" && pwd)"
TREE="${2:+$(cd "$2" && pwd)}"
SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
WORK="$(mktemp -d "$OUT/.xwayland-satellite.XXXXXX")"; trap 'rm -rf -- "$WORK"' EXIT

if [ -z "$TREE" ]; then
    curl -fsSL --proto '=https' --proto-redir '=https' -o "$WORK/source.tar.gz" "$SOURCE_URL"
    echo "$SHA256  $WORK/source.tar.gz" | sha256sum -c --quiet -
    TREE="$WORK/xwayland-satellite-$UPSTREAM"
    tar -C "$WORK" --no-same-owner -xf "$WORK/source.tar.gz"
    cd "$TREE"
    mkdir -p .cargo
    cargo vendor --locked --versioned-dirs vendor >> .cargo/config.toml 2> "$WORK/vendor.log" || { cat "$WORK/vendor.log" >&2; exit 1; }
    cp -- "$SELF" build-xwayland-satellite.sh
    cp -- "${SELF%/*}/../licenses/OFL-1.1.txt" .
fi
if [ -n "$ONLY_SOURCE" ]; then
    # The same release gives the same archive.
    tar -C "$WORK" --sort=name --mtime="$(date -u -R -r Cargo.toml)" --owner=0 --group=0 --numeric-owner -cf - "xwayland-satellite-$UPSTREAM" \
        | zstd -q -T0 -10 -f -o "$OUT/xwayland-satellite-$VERSION.tar.zst"
    echo "$OUT/xwayland-satellite-$VERSION.tar.zst"
    exit
fi

cd "$TREE"
# Otherwise its build script looks for a tag in a repository around this folder.
export GIT_CEILING_DIRECTORIES="${TREE%/*}"
# Without "systemd" it never says that it is ready, and the unit of Workspace waits for that.
CARGO_TARGET_DIR="$WORK/target" cargo build --release --locked --offline --features systemd
PKG="$WORK/pkg"; DOC="$PKG/usr/share/doc/xwayland-satellite"
install -D -m755 "$WORK/target/release/xwayland-satellite" "$PKG/usr/bin/xwayland-satellite"
strip --strip-unneeded "$PKG/usr/bin/xwayland-satellite"
install -D -m644 xwayland-satellite.man "$PKG/usr/share/man/man1/xwayland-satellite.1"
gzip -9n "$PKG/usr/share/man/man1/xwayland-satellite.1"
mkdir -p "$DOC"
{
    printf 'xwayland-satellite %s, unchanged. Its source is %s\n' "$UPSTREAM" "$SOURCE_URL"
    printf 'Its licence comes first, then those of the crates and of the font that are in the program.\n'
    cat LICENSE
    # Only what is in the program: no build tools and no tests.
    cargo tree --offline --locked --features systemd --edges normal,no-proc-macro --prefix none --format '{p}' \
        | sed -nE 's/^([^ ]+) v([^ ]+)$/\1-\2/p' | sort -u | while read -r crate; do
            printf '\n\n======== %s\n' "$crate"
            # A crate that took parts from others has their texts in a folder or beside those files.
            find "vendor/$crate" -type f -not -name '*.rs' -not -path '*/tests/*' \
                \( -ipath '*/licenses/*' -o -iregex '.*/\(licen[sc]e\|copying\|copyright\|notice\)[^/]*' \) | sort | while read -r file; do
                printf '\n'; cat "$file"
            done
        done
    printf '\n\n======== Open Sans\n\n'
    printf 'Copyright 2020 The Open Sans Project Authors (https://github.com/googlefonts/opensans)\n\n'
    cat OFL-1.1.txt
} > "$DOC/copyright"

mkdir -p "$WORK/debian" "$PKG/DEBIAN"
printf 'Source: xwayland-satellite\n\nPackage: xwayland-satellite\nArchitecture: any\n' > "$WORK/debian/control"
LIBS="$(cd "$WORK" && dpkg-shlibdeps -O "$PKG/usr/bin/xwayland-satellite" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')" || true
[ -n "$LIBS" ] || { echo 'build-xwayland-satellite: dpkg-shlibdeps found no libraries' >&2; exit 1; }
ARCH="$(dpkg --print-architecture)"
cat > "$PKG/DEBIAN/control" <<CONTROL
Package: xwayland-satellite
Version: $VERSION
Architecture: $ARCH
Maintainer: Workspace <noreply@github.com>
Section: x11
Priority: optional
Homepage: https://github.com/Supreeeme/xwayland-satellite
Installed-Size: $(du -ks "$PKG" | cut -f1)
Depends: $LIBS, xwayland (>= 2:23.1)
Description: X11 apps in Wayland desktops without an X server of their own
 It starts Xwayland and shows each X11 window as a Wayland window.
 This is the unchanged release, built for Workspace.
CONTROL
dpkg-deb --root-owner-group -Zzstd --build "$PKG" "$OUT/xwayland-satellite_${VERSION}_$ARCH.deb"
