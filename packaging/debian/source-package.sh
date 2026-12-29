#!/usr/bin/env bash
# Makes a Debian source package (.dsc and .tar.xz) with every crate in it, for a build
# service that compiles without network access.
#
#   packaging/debian/source-package.sh workspace-desktop VERSION OUT_DIR [ARCHIVE]
#   packaging/debian/source-package.sh xwayland-satellite OUT_DIR
#
# ARCHIVE is the one from packaging/source.sh. Without it, it is made from the current commit.
# Needs cargo, git, curl, zstd and dpkg-dev.
set -euo pipefail
umask 022
HERE="$(cd "$(dirname "$0")" && pwd)"
usage() { sed -n '5,6p' "$0" | sed 's/^# *//' >&2; exit 2; }
NAME="${1:-}"
case "$NAME:$#" in
    workspace-desktop:3|workspace-desktop:4) VERSION="$2"; OUT="$3"; ARCHIVE="${4:+$(realpath "$4")}" ;;
    xwayland-satellite:2) VERSION="$("$HERE/build-xwayland-satellite.sh" --version)"; OUT="$2" ;;
    *) usage ;;
esac
OUT="$(mkdir -p "$OUT" && cd "$OUT" && pwd)"
WORK="$(mktemp -d "$OUT/.$NAME.XXXXXX")"; trap 'rm -rf -- "$WORK"' EXIT

RUST='cargo (>= 1.92), rustc (>= 1.92), clang, libclang-dev, gcc, pkgconf'
if [ "$NAME" = workspace-desktop ]; then
    ARCHIVE="${ARCHIVE:-$("$HERE/../source.sh" "$VERSION" "$WORK/archive")}"
    # The same order as in build-deb.sh: 0.1.0~alpha.1 is before 0.1.0.
    DEB_VERSION="$(printf '%s' "$VERSION" | sed -E 's/-(alpha|beta|rc)/~\1/')"
    BUILD_DEPENDS="$RUST, zstd, libdrm-dev, libgbm-dev, libinput-dev, libpipewire-0.3-dev, libpixman-1-dev, libseat-dev, libsqlite3-dev, libsystemd-dev, libudev-dev, libwayland-dev, libxkbcommon-dev"
    HOMEPAGE=https://github.com/workspace-desktop/workspace
    SUMMARY='Wayland desktop with a Rust compositor and a GTK shell'
    BUILD="for crate in workspace-core workspace-voice workspace-scratch workspace-storage workspace-usage workspace-picker workspace-resolver; do CARGO_TARGET_DIR=\$(CURDIR)/target cargo build --release --locked --offline --manifest-path desktop/\$\$crate/Cargo.toml || exit 1; done"
    PACK="packaging/debian/build-deb.sh $VERSION .. --bin target/release"
else
    ARCHIVE="$("$HERE/build-xwayland-satellite.sh" --source "$WORK/archive")"
    DEB_VERSION="$VERSION"
    BUILD_DEPENDS="$RUST, zstd, libxcb1-dev, libxcb-cursor-dev"
    HOMEPAGE=https://github.com/Supreeeme/xwayland-satellite
    SUMMARY='X11 apps in Wayland desktops without an X server of their own'
    BUILD=':'
    PACK='./build-xwayland-satellite.sh .. .'
fi

TREE="$WORK/$NAME-$DEB_VERSION"; mkdir "$TREE" "$TREE/debian" "$TREE/debian/source"
tar --zstd -C "$TREE" --strip-components=1 --no-same-owner -xf "$ARCHIVE"
echo '3.0 (native)' > "$TREE/debian/source/format"
# Without this dpkg-source leaves out .gitignore and the like, and cargo then refuses the crate.
echo 'tar-ignore = "nothing-is-left-out"' > "$TREE/debian/source/options"
cat > "$TREE/debian/control" <<CONTROL
Source: $NAME
Section: x11
Priority: optional
Maintainer: Workspace <noreply@github.com>
Homepage: $HOMEPAGE
Standards-Version: 4.7.2
Rules-Requires-Root: no
Build-Depends: $BUILD_DEPENDS

Package: $NAME
Architecture: amd64 arm64
Description: $SUMMARY
 The full description and the dependencies come from the build script.
CONTROL
# Every file in the archive has the time of its commit or release.
TIME="$(stat -c %Y "$TREE/README.md")"
cat > "$TREE/debian/changelog" <<CHANGELOG
$NAME ($DEB_VERSION) unstable; urgency=medium

  * See $HOMEPAGE/releases

 -- Workspace <noreply@github.com>  $(date -u -R -d "@$TIME")
CHANGELOG
# The build scripts make the whole .deb themselves, so debhelper has nothing to do here.
{
    printf '#!/usr/bin/make -f\n'
    printf 'ARCH := $(shell dpkg-architecture -qDEB_HOST_ARCH)\n\n'
    printf 'build build-arch:\n\t%s\n\ttouch build\n\n' "$BUILD"
    printf 'binary binary-arch: build\n\t%s\n\tdpkg-distaddfile %s x11 optional\n\n' "$PACK" "${NAME}_${DEB_VERSION}_\$(ARCH).deb"
    printf 'clean:\n\trm -rf build target\n\nbuild-indep binary-indep:\n\n.PHONY: binary binary-arch build-arch build-indep binary-indep clean\n'
} > "$TREE/debian/rules"
chmod 755 "$TREE/debian/rules"
cd "$WORK"
SOURCE_DATE_EPOCH="$TIME" dpkg-source -Zxz -z6 -b "$TREE" >&2
mv "$WORK/${NAME}_$DEB_VERSION".{dsc,tar.xz} "$OUT/"
echo "$OUT/${NAME}_$DEB_VERSION.dsc"
