# workspace-launcher

A minimal app launcher for the shell — a text list of every installed application
you can filter by typing, navigate with Up/Down, and launch with Enter or a click
(Escape closes it).

It lists:

- **Native** `.desktop` apps,
- **Flatpak** and **Snap** apps (these export `.desktop` files into `XDG_DATA_DIRS`,
  so `Gio.AppInfo` enumerates them automatically),
- **AppImages** in `~/Applications`, `~/AppImages` and `~/.local/bin`, top level
  only. They have no `.desktop`, so these folders are scanned directly, up to 2000
  entries per folder. An AppImage that a `.desktop` entry already starts
  (AppImageLauncher, Gear Lever) is listed once, through that entry. The file is
  never run or unpacked to find a name or an icon: the name comes from the file
  name without its version and architecture, and the icon is a generic one.

Snap apps need `/var/lib/snapd/desktop` in `XDG_DATA_DIRS`. Login shells get it
from snapd's `/etc/profile.d` script; the Workspace session scripts add it when
snapd is installed, because the session's services do not start from a login
shell.

## When an app does not start

Choose **Show details** to read the error and copy the app's output.
If you chose a coding assistant in Settings, **Ask my assistant** opens an
editable question. It can include the app name, exit code or signal, and
the name of a library that failed to load. It leaves out the command line and
the rest of the log. Review the text before opening the assistant.

Choose **Copy and open** to copy the question to the clipboard and open
your assistant. Paste the question there when you are ready.
You send the question yourself. The local-only setting disables this action.
A file that failed a launch check has no **Try again** button. Open the file
again to repeat the checks.

## Run

The Core starts the launcher on the first **Super+Space**, shown. While it runs,
Super+Space sends it `SIGUSR1` to hide the window when it is on screen and
`SIGUSR2` to show it when it is not, without a new process. Esc or launching an
app hides it. The process then keeps running, so the next Super+Space is
instant. In low memory mode (`shell.lowMemory`, see [CONFIG.md](../CONFIG.md))
it exits after 60 seconds hidden to free its memory, and the next Super+Space
starts a new one, which pays the gjs, GTK and app discovery cost again. The
timeouts are in [`workspace-theme/idle-exit.js`](../workspace-theme/idle-exit.js).

To run one by hand inside the Core (overlay layer-shell surface, takes keyboard
focus), from the repository root:

```sh
CORE_WAYLAND_DISPLAY=workspace-0 bash desktop/workspace-launcher/run-launcher.sh
```

`run-launcher.sh` points at the Core's socket (`CORE_WAYLAND_DISPLAY`, default
`wayland-1`; the supervisor defaults to `workspace-0` nested and `wayland-0` on hardware) and sets the GTK4 +
`gtk4-layer-shell` env the shell needs.

## Headless check

Print the discovered apps and exit (no window, no display needed) — handy for
verifying discovery:

```sh
gjs -m desktop/workspace-launcher/launcher.js --list
```

## How it launches

Native/Flatpak/Snap apps are launched by spawning the `.desktop` `Exec` line
**directly** (field codes stripped), so the child inherits the launcher's
environment — including `WAYLAND_DISPLAY` pointed at the Core — and opens inside
the Core. We avoid `Gio.AppInfo.launch()` for these because, for DBus-activatable
apps, it hands the launch to the host session bus / systemd, which would start
them with the host's `WAYLAND_DISPLAY` (on the host compositor). Apps whose
`.desktop` omits `Exec` (DBusActivatable) fall back to `Gio.AppInfo.launch()`.
An AppImage with a desktop entry (AppImageLauncher, Gear Lever) starts through
that entry like any other app. One found only in an AppImage folder
(`~/Applications`, `~/AppImages`, `~/.local/bin`) starts through the Core: the
launcher checks that the file is executable and an ELF program for this
computer, then calls `Core1.RunFile`, and the Core checks it again and starts it
with no `/bin/sh` fallback. Without a running Core nothing starts, and a
notification says so. The launcher never sets the exec bit. Clicking a file
without it shows a notification that says how to allow it. The launcher
hides after launching.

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
