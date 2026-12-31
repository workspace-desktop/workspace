#!/usr/bin/env bash
# Makes a Debian source package (.dsc and .tar.xz) with every crate in it, for a build
# service that compiles without network access.
#
#   packaging/debian/source-package.sh workspace-desktop VERSION OUT_DIR [ARCHIVE]
#   packaging/debian/source-package.sh xwayland-satellite|workspace-noble OUT_DIR
#
# workspace-noble is what Ubuntu 24.04 lacks, see build-noble.sh. The other two get a second .dsc
# for that system, where Rust has other package names. The build service picks it by its name.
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
    workspace-noble:2) VERSION="$("$HERE/build-noble.sh" --version)"; OUT="$2" ;;
    *) usage ;;
esac
OUT="$(mkdir -p "$OUT" && cd "$OUT" && pwd)"
WORK="$(mktemp -d "$OUT/.$NAME.XXXXXX")"; trap 'rm -rf -- "$WORK"' EXIT

NOBLE_RUST=1.97
RUST="cargo (>= 1.92) | cargo-$NOBLE_RUST, rustc (>= 1.92) | rustc-$NOBLE_RUST, clang, libclang-dev, gcc, pkgconf"
PACKAGES="$NAME"
if [ "$NAME" = workspace-desktop ]; then
    ARCHIVE="${ARCHIVE:-$("$HERE/../source.sh" "$VERSION" "$WORK/archive")}"
    # The same order as in build-deb.sh: 1~alpha is before 1.
    DEB_VERSION="$(printf '%s' "$VERSION" | sed -E 's/-(alpha|beta)/~\1/')"
    BUILD_DEPENDS="$RUST, zstd, libdrm-dev, libgbm-dev, libinput-dev, libpipewire-0.3-dev, libpixman-1-dev, libseat-dev, libsqlite3-dev, libsystemd-dev, libudev-dev, libwayland-dev, libxkbcommon-dev"
    HOMEPAGE=https://github.com/workspace-desktop/workspace
    SUMMARY='Wayland desktop with a Rust compositor and a GTK shell'
    BUILD="for crate in workspace-core workspace-voice workspace-scratch workspace-storage workspace-usage workspace-picker workspace-resolver; do CARGO_TARGET_DIR=\$(CURDIR)/target cargo build --release --locked --offline --manifest-path desktop/\$\$crate/Cargo.toml || exit 1; done"
    PACK="packaging/debian/build-deb.sh $VERSION .. --bin target/release"
elif [ "$NAME" = workspace-noble ]; then
    ARCHIVE="$("$HERE/build-noble.sh" --source "$WORK/archive")"
    DEB_VERSION="$VERSION"
    BUILD_DEPENDS='zstd, g++, meson, pkgconf, gobject-introspection, libgirepository1.0-dev, libmozjs-115-dev, libffi-dev, libcairo2-dev, libgtk-4-dev, libwayland-dev, libwayland-bin, wayland-protocols'
    HOMEPAGE=https://github.com/workspace-desktop/workspace
    SUMMARY='What Ubuntu 24.04 lacks for the Workspace desktop'
    PACKAGES='workspace-gjs libgtk4-layer-shell0 gir1.2-gtk4layershell-1.0'
    BUILD=':'
    PACK='./build-noble.sh .. .'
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
CONTROL
for package in $PACKAGES; do
    cat >> "$TREE/debian/control" <<CONTROL

Package: $package
Architecture: amd64 arm64
Description: $SUMMARY
 The full description and the dependencies come from the build script.
CONTROL
done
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
    printf 'ARCH := $(shell dpkg-architecture -qDEB_HOST_ARCH)\n'
    printf 'export PATH := /usr/lib/rust-%s/bin:$(PATH)\n\n' "$NOBLE_RUST"
    printf 'build build-arch:\n\t%s\n\ttouch build\n\n' "$BUILD"
    printf 'binary binary-arch: build\n\t%s\n' "$PACK"
    printf '\tfor name in %s; do dpkg-distaddfile $$(basename ../$${name}_*_$(ARCH).deb) x11 optional || exit 1; done\n\n' "$PACKAGES"
    printf 'clean:\n\trm -rf build target\n\nbuild-indep binary-indep:\n\n.PHONY: binary binary-arch build-arch build-indep binary-indep clean\n'
} > "$TREE/debian/rules"
chmod 755 "$TREE/debian/rules"
cd "$WORK"
SOURCE_DATE_EPOCH="$TIME" dpkg-source -Zxz -z6 -b "$TREE" >&2
mv "$WORK/${NAME}_$DEB_VERSION".{dsc,tar.xz} "$OUT/"
DSC="$OUT/${NAME}_$DEB_VERSION.dsc"
if grep -q "| cargo-$NOBLE_RUST" "$DSC"; then
    # The build service does not choose between two packages. Both files name the same archive.
    sed -E 's/(cargo|rustc) \(>= 1\.92\) \| //g' "$DSC" > "$OUT/$NAME-xUbuntu_24.04.dsc"
    sed -i -E "s/ \| (cargo|rustc)-$NOBLE_RUST//g" "$DSC"
fi
echo "$DSC"
