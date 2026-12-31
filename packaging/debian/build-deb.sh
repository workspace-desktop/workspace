#!/usr/bin/env bash
# Builds a .deb from release binaries that were built on the oldest Debian or Ubuntu
# it should run on. The C library and PipeWire versions come from dpkg-shlibdeps.
# On Ubuntu 24.04 it uses the gjs from build-noble.sh.
#
#   packaging/debian/build-deb.sh VERSION OUT_DIR [--bin DIR]...
set -euo pipefail
umask 022
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
VERSION="${1:?version}"; OUT="$(mkdir -p "${2:?output folder}" && cd "$2" && pwd)"; shift 2
# dpkg sorts 1~alpha before 1, and would take what follows a hyphen for a revision.
VERSION="$(printf '%s' "$VERSION" | sed -E 's/-(alpha|beta)/~\1/')"
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
PKG="$WORK/pkg"; ARCH="$(dpkg --print-architecture)"

"$ROOT/packaging/stage.sh" "$PKG" --pam debian "$@"
# Debian keeps licence texts in the package's own documentation folder.
install -D -m644 "$PKG/usr/share/licenses/workspace-desktop/LICENSE" "$PKG/usr/share/doc/workspace-desktop/copyright"
rm -r "$PKG/usr/share/licenses"
find "$PKG/usr/lib/workspace" -maxdepth 1 -type f -exec sh -c \
    'head -c4 "$1" | grep -q ELF && strip --strip-unneeded "$1"' _ {} \;

GJS=gjs
if [ "$(. /etc/os-release && echo "${UBUNTU_CODENAME:-}")" = noble ]; then
    # Its gjs stops timers and loses answers while it cleans up memory. The desktop takes the one
    # from build-noble.sh instead. All its programs start with one of these scripts or units, and
    # what they start in turn finds gjs in the same PATH.
    GJS=workspace-gjs
    OWN=/usr/lib/workspace/gjs/bin
    mapfile -t SCRIPTS < <(grep -rlE '^ *exec gjs ' "$PKG/usr/lib/workspace")
    sed -i "1a export PATH=\"$OWN:\$PATH\"" "${SCRIPTS[@]}"
    UNITS="$PKG/usr/lib/systemd/user"
    sed -i "s|^ExecStart=gjs |ExecStart=$OWN/gjs |" "$UNITS/workspace-trash-cleanup.service"
    sed -i "s|^ExecStart=\(.*/workspace-core\) |ExecStart=/usr/bin/env PATH=$OWN:\${PATH} \1 |" "$UNITS/workspace-compositor.service"
    grep -q "^ExecStart=$OWN/gjs " "$UNITS/workspace-trash-cleanup.service" &&
        grep -q "^ExecStart=.*PATH=$OWN:.*/workspace-core " "$UNITS/workspace-compositor.service" || {
        echo 'build-deb: a unit starts gjs or the compositor in a way this script does not know' >&2; exit 1; }
fi

mkdir -p "$WORK/debian" "$PKG/DEBIAN"
printf 'Source: workspace-desktop\n\nPackage: workspace-desktop\nArchitecture: any\n' > "$WORK/debian/control"
LIBS="$(cd "$WORK" && find "$PKG/usr/lib/workspace" -maxdepth 1 -type f -exec sh -c \
    'head -c4 "$1" | grep -q ELF && echo "$1"' _ {} \; | xargs dpkg-shlibdeps -O 2>/dev/null \
    | sed -n 's/^shlibs:Depends=//p')"
[ -n "$LIBS" ] || { echo 'build-deb: dpkg-shlibdeps found no libraries' >&2; exit 1; }

cat > "$PKG/DEBIAN/control" <<CONTROL
Package: workspace-desktop
Version: $VERSION
Architecture: $ARCH
Maintainer: Workspace <noreply@github.com>
Section: x11
Priority: optional
Homepage: https://github.com/workspace-desktop/workspace
Installed-Size: $(du -ks "$PKG" | cut -f1)
Depends: $LIBS, curl, dbus-user-session, gir1.2-gtk-4.0, gir1.2-gtk4layershell-1.0, gir1.2-polkit-1.0, gir1.2-rsvg-2.0, gir1.2-secret-1, gir1.2-soup-3.0, $GJS, libegl1, libgles2, libgtk4-layer-shell0, libpam-systemd, librsvg2-common, procps, systemd, xdg-desktop-portal, xdg-desktop-portal-gtk, xdg-utils, xkb-data
Recommends: adwaita-icon-theme, adwaita-icon-theme-legacy, bluez, bubblewrap, fonts-inter, gir1.2-gstreamer-1.0, gstreamer1.0-plugins-bad, gstreamer1.0-plugins-base, gstreamer1.0-plugins-good, gstreamer1.0-pulseaudio, gstreamer1.0-tools, libarchive-tools | unzip, mesa-utils, network-manager, openssl, pipewire, pipewire-bin, pipewire-pulse, pkexec, pulseaudio-utils, python3, wireplumber, workspace-wallpapers, xdg-desktop-portal-wlr, xwayland-satellite
Suggests: ddcutil
Description: Wayland desktop with a Rust compositor and a GTK shell
 Workspace manages windows, workspaces, screens and input in a compositor built on
 Smithay. Separate GTK programs draw the bar, dock, launcher, settings and wallpaper.
CONTROL
(cd "$PKG" && find etc -type f -printf '/%p\n') > "$PKG/DEBIAN/conffiles"
cat > "$PKG/DEBIAN/prerm" <<'PRERM'
#!/bin/sh
# A failure keeps the package.
[ "$1" != remove ] || /usr/lib/workspace/resolver-off
PRERM
chmod 755 "$PKG/DEBIAN/prerm"
dpkg-deb --root-owner-group -Zzstd --build "$PKG" "$OUT/workspace-desktop_${VERSION}_$ARCH.deb"
