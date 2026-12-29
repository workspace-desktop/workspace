#!/usr/bin/env bash
# Builds xwayland-satellite, the bridge for X11 apps, as a .deb. Debian and Ubuntu have
# no package of it. The version sorts below one of theirs, so theirs replaces it.
#
#   packaging/debian/build-xwayland-satellite.sh OUT_DIR [SOURCE_ARCHIVE]
#
# Needs cargo, dpkg-dev, binutils, clang, libclang-dev, libsystemd-dev, libxcb1-dev and libxcb-cursor-dev.
# Without SOURCE_ARCHIVE it downloads the release from GitHub.
set -euo pipefail
umask 022
VERSION=0.8.3
SHA256=8b32873d7d740143ce9efa3cfb43c17d0176b89d2e8ffaa497db709f154fc478
OUT="$(mkdir -p "${1:?output folder}" && cd "$1" && pwd)"
WORK="$(mktemp -d "$OUT/.xwayland-satellite.XXXXXX")"; trap 'rm -rf -- "$WORK"' EXIT
ARCH="$(dpkg --print-architecture)"

if [ -n "${2:-}" ]; then
    cp -- "$2" "$WORK/source.tar.gz"
else
    curl -fsSL --proto '=https' -o "$WORK/source.tar.gz" \
        "https://github.com/Supreeeme/xwayland-satellite/archive/refs/tags/v$VERSION.tar.gz"
fi
echo "$SHA256  $WORK/source.tar.gz" | sha256sum -c --quiet -
tar -C "$WORK" --no-same-owner -xf "$WORK/source.tar.gz"
cd "$WORK/xwayland-satellite-$VERSION"

# Without "systemd" it never says that it is ready, and the unit of Workspace waits for that.
CARGO_TARGET_DIR="$WORK/target" cargo build --release --locked --features systemd
PKG="$WORK/pkg"; DOC="$PKG/usr/share/doc/xwayland-satellite"
install -D -m755 "$WORK/target/release/xwayland-satellite" "$PKG/usr/bin/xwayland-satellite"
strip --strip-unneeded "$PKG/usr/bin/xwayland-satellite"
install -D -m644 LICENSE "$DOC/copyright"
install -D -m644 xwayland-satellite.man "$PKG/usr/share/man/man1/xwayland-satellite.1"
gzip -9n "$PKG/usr/share/man/man1/xwayland-satellite.1"

mkdir -p "$WORK/debian" "$PKG/DEBIAN"
printf 'Source: xwayland-satellite\n\nPackage: xwayland-satellite\nArchitecture: any\n' > "$WORK/debian/control"
LIBS="$(cd "$WORK" && dpkg-shlibdeps -O "$PKG/usr/bin/xwayland-satellite" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')"
[ -n "$LIBS" ] || { echo 'build-xwayland-satellite: dpkg-shlibdeps found no libraries' >&2; exit 1; }
cat > "$PKG/DEBIAN/control" <<CONTROL
Package: xwayland-satellite
Version: $VERSION~workspace1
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
dpkg-deb --root-owner-group -Zzstd --build "$PKG" "$OUT/xwayland-satellite_$VERSION~workspace1_$ARCH.deb"
