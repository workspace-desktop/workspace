# App compatibility

Live-session sweep on real hardware (CachyOS, RX 7900 XT, DRM/TTY backend,
single 2560x1440 output), 2026-08-21. Method: launch each app into the running
session, verify a toplevel appears in `Windows1.Windows`, watch `coredumpctl`
for the launch window, scan stderr, then kill only the launched process group.

The X11 rows go through the bridge: `workspace-xwayland.service` runs
[xwayland-satellite](https://github.com/Supreeeme/xwayland-satellite) on
`DISPLAY=:12` — rootless Xwayland that talks plain xdg-shell, so the Core
carries no X11 code. `workspace-x11.socket` holds the `:12` sockets; see
RUNNING-AS-A-SESSION.md.

## Results

| App | Kind | Display path | Result |
| --- | --- | --- | --- |
| GNOME Clocks | Flatpak, GTK4 | Wayland | OK |
| Amberol | Flatpak, GTK4 | Wayland | OK |
| Epiphany | Flatpak, GTK4 | Wayland | OK |
| Dolphin | Flatpak, Qt6 | Wayland | OK |
| Obsidian | Flatpak, Electron | Wayland | OK |
| Vesktop | Flatpak, Electron | Wayland | OK |
| Discord | Flatpak, Electron | Wayland + X11 module | OK with the bridge (see below) |
| Chrome / Chromium | Flatpak + native | Wayland | OK |
| LibreOffice | Flatpak | Wayland | OK |
| Inkscape | Flatpak, GTK3 | Wayland | OK |
| Ghostty | native, GTK4 | Wayland | OK |
| Code - OSS | native, Electron | Wayland | OK |
| Firefox | native, GTK3 | Wayland | OK |
| FileZilla | native, wx/GTK3 | Wayland | OK |
| glxgears | native, Xlib/GLX | **X11 bridge** | OK, vsynced |
| Chromium `--ozone-platform=x11` | native | **X11 bridge** | OK |
| Firefox forced X11 | native | **X11 bridge** | OK via `GDK_BACKEND=x11`; `MOZ_ENABLE_WAYLAND=0` alone prints "cannot open display" (Firefox quirk, not the bridge — same env works for every other client) |
| baka-mplayer | native, Qt5 | xcb fallback | SIGABRT when `QT_QPA_PLATFORM` pinned `wayland` and qt5-wayland is absent; fixed session-side with the `wayland;xcb` fallback list |
| LiteXL | AppImage, SDL | Wayland | OK |
| Warp | AppImage | Wayland | OK |
| Helium | AppImage, Chromium | Wayland | OK |

Zero compositor-attributable coredumps across the sweep. Snap is not installed
on this machine — no Snap coverage yet.

## Findings that changed the session

- **No X display = native-module crash loops.** Discord's `discord_utils`
  module calls libX11 unconditionally; without an X display the renderer
  segfaults inside `libX11.so.6` every ~90 s (black main window, splash stuck,
  RAM climbing). The bridge fixes it; anything shipping X11-assuming native
  modules would hit the same wall.
- **`QT_QPA_PLATFORM` must be a fallback list.** A hard `wayland` pin qFatals
  every Qt app whose distro package set omits the wayland platform plugin.
  The session now exports `wayland;xcb`.
- **Known gap:** the Core does not implement `xdg-activation`, so
  xwayland-satellite warns that X11 windows may not receive focus reliably
  (focus-stealing policy). Follow-up work.
