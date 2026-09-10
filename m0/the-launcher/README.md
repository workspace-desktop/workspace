# the-launcher

A minimal app launcher for the shell — a text list of every installed application
you can filter by typing, navigate with Up/Down, and launch with Enter or a click
(Escape closes it).

It lists:

- **Native** `.desktop` apps,
- **Flatpak** and **Snap** apps (these export `.desktop` files into `XDG_DATA_DIRS`,
  so `Gio.AppInfo` enumerates them automatically),
- **AppImages** dropped in `~/Applications` (these have no `.desktop`, so they're
  scanned for directly).

## Run

The Core **pre-warms** one launcher at startup (`--start-hidden`) and toggles it
with **Super+Space** (it sends the resident process `SIGUSR1`). Because the gjs +
GTK + app-discovery cost is paid once at startup, showing/hiding is instant. Esc or
launching an app hides it; the process stays resident for the next Super+Space.

To run one by hand inside the Core (overlay layer-shell surface, takes keyboard
focus), from the repository root:

```sh
CORE_WAYLAND_DISPLAY=theshell-0 bash m0/the-launcher/run-launcher.sh
CORE_WAYLAND_DISPLAY=theshell-0 bash m0/the-launcher/run-launcher.sh --start-hidden
```

`run-launcher.sh` points at the Core's socket (`CORE_WAYLAND_DISPLAY`, default
`wayland-1`; the supervisor defaults to `theshell-0` nested and `wayland-0` on hardware) and sets the GTK4 +
`gtk4-layer-shell` env the shell needs.

## Headless check

Print the discovered apps and exit (no window, no display needed) — handy for
verifying discovery:

```sh
gjs -m m0/the-launcher/launcher.js --list
```

## How it launches

Native/Flatpak/Snap apps are launched by spawning the `.desktop` `Exec` line
**directly** (field codes stripped), so the child inherits the launcher's
environment — including `WAYLAND_DISPLAY` pointed at the Core — and opens inside
the Core. We avoid `Gio.AppInfo.launch()` for these because, for DBus-activatable
apps, it hands the launch to the host session bus / systemd, which would start
them with the host's `WAYLAND_DISPLAY` (on the host compositor). Apps whose
`.desktop` omits `Exec` (DBusActivatable) fall back to `Gio.AppInfo.launch()`.
AppImages are made executable and spawned directly. The resident launcher hides after launching.

### Known limitation when nested under another compositor (e.g. GNOME)

When the Core runs **nested** inside a host session, two cases can still place an
app's window on the **host** instead of the Core, because both share the host's
D-Bus session bus:

- **Single-instance apps already running on the host.** A second launch of a
  `GApplication` (e.g. gnome-calculator) forwards over the shared session bus to
  the existing host instance, which raises its window on the host.
- **Flatpak apps.** `flatpak run` bridges the Wayland socket via the host's
  portal, not the `WAYLAND_DISPLAY` we pass.

A fresh, non-single-instance app (or an AppImage) opens in the Core as expected.
When the shell runs as the **real session** (not nested), there is no host bus or
host compositor, so this does not apply.
