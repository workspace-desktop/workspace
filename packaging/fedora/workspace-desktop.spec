# Fedora and openSUSE. COPR and the openSUSE Build Service build it from a source
# archive with vendored crates, see packaging/README.md.
%global debug_package %{nil}
# The interpreters of the scripts are in the list below, by package name.
%global __requires_exclude ^(/usr)?/bin/.*$
%bcond_with prebuilt

# RPM allows no hyphen, and sorts 1~alpha before 1.
%global upstream 1-alpha

Name:           workspace-desktop
Version:        %(echo %{upstream} | tr - '~')
Release:        1%{?dist}
Summary:        Wayland desktop with a Rust compositor and a GTK shell
License:        GPL-3.0-only
URL:            https://github.com/workspace-desktop/workspace
Source0:        workspace-v%{upstream}.tar.zst
ExclusiveArch:  x86_64 aarch64

BuildRequires:  zstd systemd-rpm-macros
%if %{without prebuilt}
BuildRequires:  cargo >= 1.92 clang gcc pkgconf-pkg-config
BuildRequires:  pkgconfig(gbm) pkgconfig(libdrm) pkgconfig(libinput) pkgconfig(libpipewire-0.3)
BuildRequires:  pkgconfig(libseat) pkgconfig(libudev) pkgconfig(pixman-1) pkgconfig(sqlite3)
BuildRequires:  pkgconfig(wayland-server) pkgconfig(xkbcommon)
%endif

Requires:       bash coreutils curl findutils gawk grep sed systemd util-linux
Requires:       gjs xdg-desktop-portal xdg-desktop-portal-gtk xdg-utils xkeyboard-config
Recommends:     NetworkManager bluez bubblewrap openssl pipewire wireplumber
# The icons of our apps, for example of Settings.
Recommends:     adwaita-icon-theme adwaita-icon-theme-legacy
BuildRequires:  hicolor-icon-theme
Requires:       hicolor-icon-theme
# Fedora and openSUSE have eglinfo in packages of different names.
Recommends:     /usr/bin/eglinfo
# The volume in the bar.
Recommends:     pipewire-pulseaudio pulseaudio-utils
# Settings unpacks extensions with it.
Recommends:     bsdtar
Recommends:     xdg-desktop-portal-wlr xwayland-satellite
# For the root steps in Settings: the resolver and a full /tmp.
Recommends:     /usr/bin/pkexec
# Settings empties old trash, sets account pictures and shows GitHub runners with it.
Recommends:     /usr/bin/python3
# The pictures on the desktop. Another package of wallpapers can take their place.
Recommends:     workspace-wallpapers
Suggests:       ddcutil
%if 0%{?suse_version}
Requires:       dbus-1-daemon dbus-1-tools Mesa-libEGL1 procps
Recommends:     pipewire-tools xwayland
# Screen recording.
Recommends:     gstreamer-utils gstreamer-plugins-base gstreamer-plugins-good gstreamer-plugins-bad typelib(Gst)
Requires:       typelib(Gtk) = 4.0 typelib(Gtk4LayerShell) typelib(Polkit) typelib(PolkitAgent)
Requires:       typelib(Rsvg) = 2.0 typelib(Secret) typelib(Soup) = 3.0
# GTK draws SVG icons itself from 4.20 on.
Requires:       (gdk-pixbuf-loader-rsvg if libgtk-4-1 < 4.20)
%else
Requires:       dbus-daemon procps-ng
Recommends:     pipewire-utils xorg-x11-server-Xwayland
# Screen recording. gstreamer1 has the tools and the introspection data.
Recommends:     gstreamer1 gstreamer1-plugins-base gstreamer1-plugins-good gstreamer1-plugins-bad-free
Requires:       gtk4 gtk4-layer-shell librsvg2 libsecret libsoup3 mesa-libEGL mesa-libgbm polkit-libs
%endif

%description
Workspace manages windows, workspaces, screens and input in a compositor built on
Smithay. Separate GTK programs draw the bar, dock, launcher, settings and wallpaper.

%prep
%autosetup -n workspace-v%{upstream}

%build
%if %{without prebuilt}
export CARGO_TARGET_DIR=$PWD/target
for crate in workspace-core workspace-voice workspace-scratch workspace-storage workspace-usage workspace-picker workspace-resolver; do
    cargo build --release --locked --offline --manifest-path desktop/$crate/Cargo.toml
done
%endif

%install
%if %{without prebuilt}
export CARGO_TARGET_DIR=$PWD/target
%else
# The programs of the archive, not those of a target folder in the environment.
unset CARGO_TARGET_DIR
%endif
%if 0%{?suse_version}
packaging/stage.sh %{buildroot} --pam suse
# openSUSE only strips programs while it makes debug packages.
find %{buildroot}%{_prefix}/lib/workspace -maxdepth 1 -type f -exec sh -c \
    'head -c4 "$1" | grep -q ELF && strip --strip-unneeded "$1"' _ {} \;
%else
packaging/stage.sh %{buildroot} --pam fedora
%endif

%preun
# 0 = removed, not updated. A failure keeps the package.
[ "$1" -gt 0 ] || %{_prefix}/lib/workspace/resolver-off

%files
%{_bindir}/workspace-*
%{_prefix}/lib/workspace
%{_prefix}/lib/systemd/system/workspace-resolver.service
%{_prefix}/lib/systemd/user/workspace-*
%{_prefix}/lib/systemd/system/user@.service.d/60-workspace-desktop.conf
%{_prefix}/lib/systemd/system/user-.slice.d/60-workspace-desktop.conf
# No other package owns these two folders.
%dir %{_prefix}/lib/systemd/system/user.slice.d
%{_prefix}/lib/systemd/system/user.slice.d/60-workspace-desktop.conf
%dir %{_prefix}/lib/systemd/user/session.slice.d
%{_prefix}/lib/systemd/user/session.slice.d/60-workspace-desktop.conf
%{_datadir}/applications/org.workspacedesktop.*.desktop
%{_datadir}/icons/hicolor/scalable/apps/org.workspacedesktop.*.svg
%{_datadir}/wayland-sessions/workspace.desktop
%{_datadir}/xdg-desktop-portal/portals/workspace.portal
%{_datadir}/xdg-desktop-portal/workspace-portals.conf
%{_datadir}/polkit-1/actions/org.workspacedesktop.*.policy
%{_datadir}/doc/workspace
%{_datadir}/licenses/workspace-desktop
%config(noreplace) %{_sysconfdir}/pam.d/workspace-lock
%dir %{_sysconfdir}/xdg/xdg-desktop-portal-wlr
%config(noreplace) %{_sysconfdir}/xdg/xdg-desktop-portal-wlr/Workspace
%if 0%{?suse_version}
# openSUSE refuses a package with a folder that no installed package owns.
%dir %{_prefix}/lib/systemd/system/user@.service.d
%dir %{_prefix}/lib/systemd/system/user-.slice.d
%dir %{_datadir}/wayland-sessions
%dir %{_datadir}/xdg-desktop-portal
%dir %{_datadir}/xdg-desktop-portal/portals
%endif
