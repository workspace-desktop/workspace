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
- **An app can bring its open window forward** through `xdg-activation`, also a
  minimized one, if the user just clicked or typed in the app that asks. When
  another app asks, it has to be within 3 seconds of a click or Enter, and a
  fullscreen window stays in front. Tested with GTK 4, gedit and Blender. Not
  tested with two X11 apps.
- **Workspace draws no title bars.** Blender asks for one, except on GNOME, and had
  no window buttons. The session sets `ORIGINAL_XDG_CURRENT_DESKTOP`, which Blender
  reads first, so it draws its own. An X11 app without its own buttons has none.

## Games and pointer lock

The Core offers `zwp_pointer_constraints_v1` and `zwp_relative_pointer_manager_v1`
(see `workspace-core/src/constraints.rs`). Tested in a nested session on 2026-12-12:

| Client | Result |
| --- | --- |
| Chromium 156, Wayland, `requestPointerLock()` | Locks on click, gets relative motion, cursor hidden. A oneshot lock: after the overview or a window move it locks again on the next click. |
| Firefox 158, Wayland, `requestPointerLock()` | Locks on click, gets relative motion. Esc releases it. |
| Firefox forced X11, through xwayland-satellite 0.8.3 | Locks. Xwayland asks for a lock with a cursor hint when the page hides and warps the pointer, and a mouse cursor lands on that hint when the lock ends. |

A lock or confinement holds only while its window has the keyboard and the
pointer is over it. The overview, Alt+Tab, rio, the snap assist, a system
dialog and window moves or resizes end it, and Super shortcuts keep working.
When the shell ends a lock while the window keeps the keyboard, the Core takes
the keyboard away and gives it back at once. Browsers drop a page's lock only
when their window loses focus, so without that Chromium would believe it still
held the lock.

xwayland-satellite 0.8.3 passes both protocols to Xwayland. X11 games get XI2
raw motion from the relative pointer, and grabs with a confine window or a
hidden, warped cursor become Wayland confinements and locks. XFixes pointer
barriers stay inside Xwayland and do not stop the Wayland pointer.

## Dialogs that an app waits for

When a window waits for a dialog, choosing the window brings its newest dialog to the
front, gives it the keyboard and outlines it for a moment (see
`workspace-core/src/dialogs.rs`). The Core learns of such a dialog in these ways:

| Dialog | How the Core knows its window | Whether the app waits |
|---|---|---|
| GTK 4, and other toolkits with `xdg_wm_dialog_v1` | `xdg_toplevel.set_parent` | `xdg_dialog_v1.set_modal` |
| The file picker of Workspace | `xdg-foreign`, from the handle that the app gave the portal | the `modal` option of the call |
| The file picker of xdg-desktop-portal-gtk | the same | the `modal` option of the call |
| Either picker for an app that gave no handle, or an X11 one | workspace-portal tells the Core which process asked, and the title of a window of GTK. The Core takes a window of that process, of its Flatpak app or with its X11 class, and the one that had the keyboard first. | the `modal` option of the call |
| Other dialogs of xdg-desktop-portal-gtk, for example for printing | `xdg-foreign` | not known, so they only stay in front of their window |
| GTK 3 and older Qt, native dialogs | `xdg_toplevel.set_parent` | not known, so they only stay in front of their window |
| Dialogs that an X11 app draws itself | `xdg_toplevel.set_parent` from xwayland-satellite | not known: xwayland-satellite 0.8.3 does not pass it on |

If no window of the program that asked is there, the dialog stands for itself. The same goes
for a window of xdg-desktop-portal-gtk that two calls of different programs could mean. The
Core finds the windows of X11 apps only behind `/usr/bin/xwayland-satellite`.

## Appearance in other apps

workspace-portal is the session's settings portal backend. It serves the shell's
accent and GNOME's appearance keys to apps, and writes a picked accent's nearest
GNOME name into `org.gnome.desktop.interface accent-color` (CONFIG.md, "The
accent in other apps"). What each kind of app gets, checked 2026-12-12 in a
nested session against GNOME Calculator 51 (libadwaita 1.10) and a PyQt6
window (Qt 6.12). Cells marked "checked" were tested there; the rest follow
the toolkits' own documentation.

Settings, Appearance, "Other apps" can also restyle GTK 3, libadwaita and Qt apps
on the host (CONFIG.md, "Styles for other apps"). The table is without it.

| App kind | Dark or light | Accent | Fonts and icons |
|---|---|---|---|
| libadwaita (GTK 4) | yes, portal | yes, live (checked); a custom color shows as libadwaita's nearest of its nine | GNOME settings |
| GTK 4 and GTK 3 in Flatpak | yes, portal | libadwaita apps only | portal, passed through from GNOME settings |
| GTK 3 on the host | only through the GTK theme name | no (GTK 3 has no accent) | GNOME settings |
| Qt 6 | yes, portal, with `QT_QPA_PLATFORMTHEME=xdgdesktopportal`, which the session sets when the user has no theme of their own (checked) | no: Qt 6.12 reads no portal accent in any theme | Qt defaults; qt6ct or Kvantum for more |
| Chromium, Electron, Firefox | portal `color-scheme` | not checked | GTK settings |
| X11 apps on the bridge | GTK theme name from `settings.ini` | no | GTK 3 reads `~/.config/gtk-3.0/settings.ini` |
| winit, iced, egui, Flutter, Java | portal `color-scheme` where the toolkit reads it | no | toolkit defaults |

## Mouse cursors

Both session launchers read `org.gnome.desktop.interface cursor-theme` and
`cursor-size` at login. Explicit `XCURSOR_THEME` and `XCURSOR_SIZE` values
take precedence. The Core uses these values for the session, and the settings
portal reports them under the same GNOME keys. Log in again after changing
the cursor settings to update apps that read the environment at startup.

On Wayland, an app can request a named cursor through
`wp_cursor_shape_manager_v1`. The Core loads the shape from the host theme,
chooses an image for the output scale and draws it at the configured logical
size. This works even if a Flatpak cannot read the host theme. Clients can
still hide the cursor or supply an image with `wl_pointer.set_cursor`, for
example when a web page specifies a custom cursor.

The table gives the sources for clients that load images themselves. The
Wayland versions below all requested named shapes in a nested session at
125% scale. With `macOS-White` at 24 logical pixels, the Core chose the
32 pixel image and drew it at 30 physical pixels for every app.

| App | Without named shapes | With named shapes |
|---|---|---|
| GTK 4.24 | GTK settings, including `gtk-4.0/settings.ini`. The test window drew a 42 pixel fallback despite a size setting of 24. | Host theme |
| GTK 3.24.52 and Firefox 158 | GTK 3 read both GNOME settings on the host. | Host theme |
| Qt 6.12 on Wayland | Qt's Wayland plugin loads Xcursor images using the session environment. | Host theme |
| Chromium 156 and Electron 43 on Wayland | GTK theme and size, then libwayland-cursor loads an image for the buffer scale. | Host theme |
| Flatpak GNOME Clocks | A sandbox can read both settings through the portal but still lack the theme files. In the isolated test without a session bus, Clocks drew a 42 pixel fallback. | Host theme without filesystem access |

Xwayland sends cursor images. On X11, Chromium checks GTK for the theme
before `XCURSOR_THEME`, and checks `XCURSOR_SIZE` before GTK for the size.
Without cursor keys in XSETTINGS, a stale `gtk-3.0/settings.ini` can override the session
theme. The systemd session starts `workspace-xsettings` with the X11 bridge.
It publishes `Gtk/CursorThemeName` and `Gtk/CursorThemeSize`, sets the
default X root cursor and forwards xwayland-satellite 0.8.3's scaling keys.
It leaves other settings managers alone if their keys differ and exits if
another manager takes ownership. Clients that supply their own images still
need access to the theme files, including older clients in Flatpak.

In the same nested test, the session specified `macOS-White` and GTK's
`settings.ini` specified `capitaine-cursors`, both at 24 pixels. With
satellite alone, Chromium and Electron picked the black GTK arrow while
GTK 3 inherited a different black arrow from the root window. With the
helper running, all three used the white arrow with the same hotspot.
