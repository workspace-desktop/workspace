#!/usr/bin/env bash
# Builds what Ubuntu 24.04 and Linux Mint 22 lack for Workspace, as three .deb files:
#   workspace-gjs              gjs 1.80 with three fixes of the next version, only for Workspace
#   libgtk4-layer-shell0       places the bar and the dock. Ubuntu has it since 25.04
#   gir1.2-gtk4layershell-1.0  the same for programs in JavaScript
# The last two sort below the packages of Ubuntu, so an upgrade of the system replaces them.
#
#   packaging/debian/build-noble.sh OUT_DIR [SOURCE_FOLDER]
#   packaging/debian/build-noble.sh --source OUT_DIR
#   packaging/debian/build-noble.sh --version
#
# --source downloads the releases and makes one archive of them. A build with SOURCE_FOLDER,
# the unpacked archive, needs no network. Needs curl, zstd, dpkg-dev, patch, g++, meson, pkgconf,
# gobject-introspection, libgirepository1.0-dev, libmozjs-115-dev, libffi-dev, libcairo2-dev,
# libgtk-4-dev, libwayland-dev, libwayland-bin and wayland-protocols.
set -euo pipefail
umask 022
VERSION=1
GJS=1.80.2
GJS_SHA256=135e39c5ac591096233e557cfe577d64093f5054411d47cb2e214bad7d4199bd
GJS_URL="https://download.gnome.org/sources/gjs/${GJS%.*}/gjs-$GJS.tar.xz"
SHELL_LIB=1.3.0
SHELL_LIB_SHA256=1ebb01ab14e98afd1727f68f64981c37bd23305b1f131f5667c02b94cf593192
SHELL_LIB_URL="https://github.com/wmww/gtk4-layer-shell/archive/refs/tags/v$SHELL_LIB.tar.gz"
[ "${1:-}" != --version ] || { echo "$VERSION"; exit; }
ONLY_SOURCE=; [ "${1:-}" != --source ] || { ONLY_SOURCE=1; shift; }
OUT="$(mkdir -p "${1:?output folder}" && cd "$1" && pwd)"
TREE="${2:+$(cd "$2" && pwd)}"
SELF="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"
WORK="$(mktemp -d "$OUT/.workspace-noble.XXXXXX")"; trap 'rm -rf -- "$WORK"' EXIT

if [ -z "$TREE" ]; then
    TREE="$WORK/workspace-noble-$VERSION"; mkdir "$TREE"
    get() { # URL SHA256 FOLDER
        curl -fsSL --proto '=https' --proto-redir '=https' -o "$WORK/archive" "$1"
        echo "$2  $WORK/archive" | sha256sum -c --quiet -
        mkdir "$TREE/$3"
        tar -C "$TREE/$3" --strip-components=1 --no-same-owner -xf "$WORK/archive"
    }
    get "$GJS_URL" "$GJS_SHA256" gjs
    get "$SHELL_LIB_URL" "$SHELL_LIB_SHA256" gtk4-layer-shell
    patch -s -d "$TREE/gjs" -p1 < "${SELF%/*}/gjs-1.80.patch"
    cp -- "$SELF" "$TREE/build-noble.sh"
    printf 'gjs %s with three fixes, and gtk4-layer-shell %s, for Workspace on Ubuntu 24.04.\n' "$GJS" "$SHELL_LIB" > "$TREE/README.md"
    touch -r "$TREE/gtk4-layer-shell/README.md" "$TREE/README.md"
fi
if [ -n "$ONLY_SOURCE" ]; then
    # The same releases give the same archive.
    tar -C "$WORK" --sort=name --mtime="$(date -u -R -r "$TREE/README.md")" --owner=0 --group=0 --numeric-owner -cf - "workspace-noble-$VERSION" \
        | zstd -q -T0 -10 -f -o "$OUT/workspace-noble-$VERSION.tar.zst"
    echo "$OUT/workspace-noble-$VERSION.tar.zst"
    exit
fi

ARCH="$(dpkg --print-architecture)"
LIB="usr/lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)"
build() { # FOLDER PREFIX LIB_DIR [OPTION]...
    local folder="$1" prefix="$2" libdir="$3"; shift 3
    meson setup "$WORK/build-$folder" "$TREE/$folder" --prefix="$prefix" --libdir="$libdir" \
        --buildtype=release --wrap-mode=nodownload "$@" > "$WORK/log" 2>&1 \
        && meson compile -C "$WORK/build-$folder" >> "$WORK/log" 2>&1 \
        && DESTDIR="$WORK/$folder" meson install -C "$WORK/build-$folder" --no-rebuild >> "$WORK/log" 2>&1 \
        || { tail -n 60 "$WORK/log" >&2; echo "build-noble: $folder did not build" >&2; exit 1; }
}
# In a folder of its own, so the gjs of the system stays as it is for everybody else.
OWN=/usr/lib/workspace/gjs
LDFLAGS="-Wl,-rpath,$OWN/lib" build gjs "$OWN" lib -Dinstalled_tests=false -Dskip_gtk_tests=true \
    -Dskip_dbus_tests=true -Dprofiler=disabled -Dreadline=disabled -Dcairo=enabled
build gtk4-layer-shell /usr "/$LIB" -Dvapi=false -Dintrospection=true -Dexamples=false -Ddocs=false \
    -Dtests=false -Dsmoke-tests=false

# pack NAME VERSION FOLDER DEPENDS HOMEPAGE DESCRIPTION: the folder with its libraries as dependencies.
pack() {
    local pkg="$3" libs files
    mapfile -t files < <(find "$pkg" -type f -exec sh -c 'head -c4 "$1" | grep -q ELF && echo "$1"' _ {} \;)
    if [ ${#files[@]} != 0 ]; then
        strip --strip-unneeded "${files[@]}"
        mkdir -p "$WORK/deps/debian"
        printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$1" "$1" > "$WORK/deps/debian/control"
        libs="$(cd "$WORK/deps" && dpkg-shlibdeps -O -l"$pkg$OWN/lib" -xlibgjs0g --ignore-missing-info "${files[@]}" 2>/dev/null \
            | sed -n 's/^shlibs:Depends=//p')" || true
        [ -n "$libs" ] || { echo "build-noble: dpkg-shlibdeps found no libraries for $1" >&2; exit 1; }
    fi
    mkdir -p "$pkg/DEBIAN"
    cat > "$pkg/DEBIAN/control" <<CONTROL
Package: $1
Version: $2
Architecture: $ARCH
Maintainer: Workspace <noreply@github.com>
Section: libs
Priority: optional
Homepage: $5
Installed-Size: $(du -ks "$pkg" | cut -f1)
Depends: ${libs:+$libs${4:+, }}$4
Description: $6
CONTROL
    dpkg-deb --root-owner-group -Zzstd --build "$pkg" "$OUT/$1_$2_$ARCH.deb"
}

G="$WORK/gjs"
rm -rf -- "$G$OWN"/{include,share,libexec} "$G$OWN/lib"/{pkgconfig,libgjs.so}
DOC="$G/usr/share/doc/workspace-gjs"; mkdir -p "$DOC"
{
    printf 'gjs %s with three fixes of version 1.82. Its source is %s\n' "$GJS" "$GJS_URL"
    printf 'The fixes are in packaging/debian/gjs-1.80.patch of https://github.com/workspace-desktop/workspace\n\n'
    cat "$TREE/gjs/COPYING"
    find "$TREE/gjs/LICENSES" -type f | sort | while read -r file; do printf '\n\n======== %s\n\n' "${file##*/}"; cat "$file"; done
} > "$DOC/copyright"
pack workspace-gjs "$GJS+workspace$VERSION" "$G" 'gir1.2-glib-2.0' https://gitlab.gnome.org/GNOME/gjs \
    'GNOME JavaScript for the Workspace desktop
 gjs 1.80 with three fixes of the next version. Without them timers of the desktop stop.
 Only Workspace uses it. The gjs of the system stays as it is.'

L="$WORK/shell-lib"; T="$WORK/shell-gir"
for name in libgtk4-layer-shell0:"$L" gir1.2-gtk4layershell-1.0:"$T"; do
    doc="${name#*:}/usr/share/doc/${name%%:*}"; mkdir -p "$doc"
    { printf 'gtk4-layer-shell %s, unchanged. Its source is %s\n\n' "$SHELL_LIB" "$SHELL_LIB_URL"; cat "$TREE"/gtk4-layer-shell/LICENSE*; } > "$doc/copyright"
done
mkdir -p "$L/$LIB" "$T/$LIB/girepository-1.0"
cp -a "$WORK/gtk4-layer-shell/$LIB"/libgtk4-layer-shell.so.* "$L/$LIB/"
cp -a "$WORK/gtk4-layer-shell/$LIB"/girepository-1.0/Gtk4LayerShell-1.0.typelib "$T/$LIB/girepository-1.0/"
HOME_PAGE=https://github.com/wmww/gtk4-layer-shell
pack libgtk4-layer-shell0 "$SHELL_LIB~workspace$VERSION" "$L" '' "$HOME_PAGE" \
    'Bars, docks and other parts of a Wayland desktop with GTK 4
 This is the unchanged release, built for Workspace.'
pack gir1.2-gtk4layershell-1.0 "$SHELL_LIB~workspace$VERSION" "$T" \
    "libgtk4-layer-shell0 (= $SHELL_LIB~workspace$VERSION), gir1.2-gtk-4.0" "$HOME_PAGE" \
    'gtk4-layer-shell for programs in JavaScript and Python
 This is the unchanged release, built for Workspace.'
