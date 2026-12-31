# Running and installing Workspace

Workspace can run nested inside another desktop or as a hardware login session.
Start nested. Hardware sessions are experimental. Keep another desktop
available for recovery.

All commands below start at the repository root unless stated otherwise.

## Dependencies

The compositor declares Rust 1.89 and the resolver Rust 1.88; CI uses Rust 1.96.0
and the committed lockfiles. Building the compositor also needs a C toolchain, pkg-config, and
Wayland, xkbcommon, Pixman, DRM, GBM, libinput, libseat, and udev development files.
Voice needs PipeWire's development files and libclang, and the usage history needs
SQLite's. The installer stops before it changes anything when one is missing.
The [CI workflow](../.github/workflows/ci.yml) records the Ubuntu build packages.

To run the shell, install:

- GJS, GTK4, and gtk4-layer-shell, including their GObject introspection typelibs.
- Wayland/EGL/GLES runtime libraries, XKB keyboard data, icon themes, and a font.
- D-Bus, systemd user services, and a usable logind/libseat session for the hardware backend.
- Linux-PAM with `libpam.so.0` and a compatible [screen lock policy](#screen-lock).
- xdg-desktop-portal, its GTK fallback backend, and Polkit/PolkitAgent typelibs for the portal process.
- Bash and GNU command-line utilities; util-linux supplies `flock` and `setsid`.

Optional integrations need their own host services: NetworkManager for network and
DNS settings, BlueZ for Bluetooth, PipeWire/PulseAudio tools for audio,
xdg-desktop-portal-wlr for screencasting, and xwayland-satellite 0.7 or newer plus
Xwayland for X11 applications. Extension downloads use curl and archive tools; see
[the extension reference](workspace-bar/EXTENSIONS.md).

For screen sharing, run PipeWire with a session manager such as WirePlumber.
Workspace starts `xdg-desktop-portal-wlr.service` with the compositor. The
backend asks which screen to share, even with one monitor. In OBS, add
"Screen Capture (PipeWire)". Window capture through the portal is unavailable.

If OBS omits that source, check what the desktop portal advertises.

```sh
busctl --user get-property org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.ScreenCast AvailableSourceTypes
```

`u 1` means the portal offers screen capture. If you see `u 0` after login,
check `systemctl --user status xdg-desktop-portal-wlr.service`. Workspace
checks for an inactive backend about every 30 seconds. Reopen OBS after
the portal reports a screen source.

X11 applications use display `:12`. At login, `workspace-x11.socket` binds both `:12`
sockets in the user manager and keeps them until logout; `DISPLAY=:12` is set only
after that succeeds, and before the compositor starts, so every app inherits it.
xwayland-satellite receives the sockets with `-listenfd`. If another user already
holds `:12`, or `/tmp/.X11-unix` is not the usual root-owned sticky directory,
`DISPLAY` stays unset and X11-only applications fail to start. Check
`systemctl --user status workspace-x11.socket` and the session log.

Check typelib availability before launching:

```sh
gjs -c "imports.gi.versions.Gtk = '4.0'; imports.gi.versions.Gtk4LayerShell = '1.0'; imports.gi.Gtk; imports.gi.Gtk4LayerShell; imports.gi.Polkit; imports.gi.PolkitAgent;"
```

Package names and availability differ by distribution. `desktop/vm-bootstrap.sh` is an Ubuntu
VM helper that installs packages and a toolchain; inspect it before running it.
It is not a general cross-distribution installer.

## Screen lock

The compositor starts `workspace-lock` from its own directory. Press Super+L, search
for Lock or choose Lock in the power menu. Type your password and press Enter.
Escape clears the field. The default idle lock and blanking delays are both
five minutes. Change them under Privacy and Power in Settings.

The locker uses the first installed service in this order, `workspace-lock`, `vlock`,
`system-local-login`, then `login`. It looks in `/etc/pam.d`, `/usr/lib/pam.d` and
`/usr/etc/pam.d`. It checks both authentication and account status for the real
user ID. It supports a single hidden password prompt. Policies that require
multiple prompts or a password change can prevent unlocking. Missing or failing
PAM services leave the session locked. Test your distribution's policy in a nested window first.

If the locker fails to start or cannot check your password in a real login
session, press Ctrl+Alt+F3 and sign in on the text console. Run `loginctl` to
find the graphical session ID. Run `loginctl unlock-session ID` with that ID,
then switch back to the graphical session. Without the ID, loginctl targets the
text console. In a nested window, close the window instead. That ends the nested
session, and unsaved work in it is lost.

Workspace accepts logind's Unlock signal for its own hardware session so you
can recover without losing open work. Native processes running as your user
can also request this and are outside the lock's protection. Flatpak apps
have no general system bus access by default. A nested window does not
listen for the host's Unlock signal.

Distribution packages should ship `workspace-lock` beside `workspace-core`, depend on
Linux-PAM and provide a `workspace-lock` PAM service with the distribution's
interactive authentication and account rules. For example, on Debian the
service can include `@include common-auth` and `@include common-account` on
separate lines. The Workspace installer leaves the system PAM files alone.

Hardware sessions request a delay inhibitor from logind. On a sleep request,
the compositor holds it until each output has presented the lock cover or
powered off. Logind can deny the inhibitor or enforce its own time limit.
A nested session never inhibits the host's sleep or locks the host desktop.

## Nested development

Run from a terminal in a graphical desktop:

```sh
WORKSPACE_BACKEND=winit bash desktop/dev-supervisor.sh
```

The supervisor builds the compositor, opens its window, and starts shell components
on `workspace-0`. It requires the host's `WAYLAND_DISPLAY` or `DISPLAY` to reach a
real display. An explicit winit backend does not create a headless renderer.

Without an explicit backend, the supervisor selects winit if either host display
variable exists and DRM/TTY otherwise. Do not start the hardware backend from an
ordinary desktop terminal expecting a nested window.

Ctrl+C stops the supervisor and its supervised processes. Logs normally appear in
that terminal. Nested components use your normal shell configuration, and the host
and nested desktop can share D-Bus services. Single-instance applications already
running on the host may open their windows there. The host may also intercept
Super shortcuts. In that case, right-click the wallpaper, choose **Edit desktop layout**, click
a plus in the bar, add **Overview** or **App grid**, click **Done** and use that button instead.

## Install a hardware login session

There are two ways. A [package](../packaging/README.md) installs Workspace for all
users under `/usr/lib/workspace`, and the package manager updates and removes it.
The installer below builds a checkout and installs it for your user. If both are
there, your own install is the one that starts.

```sh
bash desktop/session/install-systemd-session.sh
```

The installer builds the six Rust crates in release mode. It copies the UI and
compositor into a user-local prefix, installs systemd user units, and asks for sudo
for changed system files. The DNS resolver is installed but not enabled.

| Location | Installed files |
| --- | --- |
| `~/.local/lib/workspace/` | Compositor, UI components, tools, config defaults, update and restore scripts |
| `~/.config/systemd/user/` | `workspace-*` services, sockets, timers, the widgets path unit and the session target, and the components' `root.conf` drop-ins |
| `~/.config/systemd/user/session.slice.d/60-workspace-desktop.conf` | Keeps the desktop in memory when another program fills it |
| `~/.local/share/workspace/` | Session guide, source checkout record, and a deferred root-step script when needed |
| `~/.local/bin/` | Links to `workspace-update`, `workspace-widget` and `workspace-agent`, and the start script `workspace-ext` |
| `~/.local/share/applications/` | `org.workspacedesktop.Settings.desktop`, `org.workspacedesktop.Monitor.desktop`, `org.workspacedesktop.Check.desktop`, `org.workspacedesktop.Tour.desktop` and `org.workspacedesktop.Setup.desktop` |
| `/usr/local/bin/workspace-systemd-session` | Session launcher |
| `/usr/share/wayland-sessions/workspace-systemd.desktop` | Display-manager session entry |
| `/usr/share/xdg-desktop-portal/` | `portals/workspace.portal` and `workspace-portals.conf` |
| `/usr/lib/workspace/` | `workspace-resolver`, `workspace-resolver-ctl` and `workspace-tmp` |
| `/usr/share/polkit-1/actions/` | `org.workspacedesktop.resolver.policy` and `org.workspacedesktop.tmp.policy`, which say who may change the resolver and `/tmp` |
| `/etc/systemd/system/workspace-resolver.service` | Resolver system unit |
| `/etc/systemd/system/user@.service.d/60-workspace-desktop.conf` | When the memory is full, Linux closes the session late instead of first |
| `60-workspace-desktop.conf` in `/etc/systemd/system/user.slice.d/` and `/etc/systemd/system/user-.slice.d/` | The part of the memory protection that systemd needs in the groups above the session |
| `$XDG_CONFIG_HOME/xdg-desktop-portal-wlr/Workspace` | Workspace screencast chooser config; defaults to `~/.config/...` |

The install prefix and user-unit paths currently use the literal home locations
above. Some runtime configuration and state files honor XDG overrides; see
[CONFIG.md](CONFIG.md). Existing screencast chooser configuration is preserved
unless it contains `workspace-shot/run-output-chooser.sh`. The installer treats that
command path as a managed-file marker and replaces the whole file, including
any custom settings added alongside it.

If the installer cannot prompt for sudo, it leaves commands in
`~/.local/share/workspace/pending-root-step.sh`. Read and run that script before
logging into a new installation. Root-owned session and resolver files are shared
across users on the machine.

The four `60-workspace-desktop.conf` files take full effect after a restart of the computer.
The three in `/etc` apply to every user and every desktop. They protect up to 512 MB for all
users together, and only memory that is in use. The one for `user@.service` also lets a
program ask to lock up to 1 GB of memory instead of 8 MB. The compositor does that for the
code of its libraries. A `memlock` line in `limits.conf` wins over it, and
`DefaultLimitMEMLOCK` in `system.conf` does not. To switch one off, replace it with a link to
`/dev/null`. The installer leaves such a link alone.

Log out and select **Workspace (systemd)** in the display manager. Do not start
`workspace-session.target` inside an existing graphical session as a nested test:
it launches the DRM compositor and uses the hardware-session socket.

The older `desktop/session/install-session.sh` registers **Workspace Shell** and runs
from its recorded checkout. It remains a development path; moving that checkout
requires rerunning its installer. Prefer the systemd installation described above.

## Updates and nightly archives

```sh
workspace-update
workspace-update --pull
workspace-update /path/to/another/checkout
```

Ensure `~/.local/bin` is on PATH. The updater builds the six Rust crates, installs
changed files, and restarts the bar, wallpaper, widget, and notification services that
changed and are active.
It reports compositor changes; log out and back in to run the new compositor.
Resolver binary changes require a separate resolver restart if it is in use. The
installer does not activate DNS or restart a running resolver for you.

`--no-build` reuses existing release binaries; `--no-restart` leaves running UI
services alone. `CARGO_TARGET_DIR` applies to every crate. Relative target paths
resolve within each crate, while an absolute path can hold all builds.

For a [nightly archive](https://github.com/workspace-desktop/workspace/releases/tag/nightly),
verify its published checksum, extract it, enter the extracted directory, and run:

```sh
bash desktop/session/install-systemd-session.sh --no-build
```

The binaries require the architecture and runtime libraries described in the
release notes and `desktop/BUILD-INFO`. Build from source if they do not match your system.
`--pull` requires a Git checkout and cannot update an extracted archive.

## Logs and recovery

The installed session appends logs to `~/.local/state/workspace/session.log`.
The directory is mode 0700 and the log 0600; each login resets both.
Startup failures can also appear in `journalctl --user -u workspace-compositor.service`.
Inspect both if no session log appears. Redact private paths, window titles, and
other personal data before you post a log in public.

If the shell cannot start, switch to a TTY, sign in, and inspect snapshots:

```sh
~/.local/lib/workspace/workspace-restore
~/.local/lib/workspace/workspace-restore good
```

The second command restores the most recent snapshot marked good, if one exists.
Snapshots cover `config.json`, `displays.json`, `theme.css`, and `workspaces.json`;
they do not restore application data or system DNS settings. Log out and back in
after restoring. A session crash loop also attempts a known-good config restore
before giving up and returning to the login screen.

Application scopes and the systemd listening socket can outlive a compositor
process. Existing Wayland connections and window state are not preserved by that
socket alone. Treat compositor crashes as possible application data loss.

### Full VRAM and GPU resets

When another program fills video memory, the kernel rejects the compositor's
GPU work. Mesa ends any process whose GL context did not ask to be told about
this, which is how GNOME Shell takes the whole session down. workspace-core asks for a
robust context where the driver supports it (radeonsi, iris and most other Mesa
drivers do). On a rejected frame it keeps the last good image on screen and
builds a new renderer every 0.1 to 2 seconds until the GPU accepts work again.
Until a new frame is on every screen of that GPU, the pointer stays put and key
presses, clicks and scrolling reach no app, since the old image may not show
where they would go. Ctrl+Alt+F1 to F12 still
switch VTs. Then a notification says how long the display was frozen
and, when the driver gives no cause (usually a memory shortage), which process
held the most VRAM.

The session log shows `renderer ready ... robust=true` at startup when this
protection is active. With `robust=false` a full VRAM still ends the session.
Applications with their own non-robust contexts, including most GTK apps, can
still be ended by Mesa during the shortage.

To test the recovery path on hardware that can't be made to reset, set
`WORKSPACE_FAKE_GPU_RESET=<seconds>[:<failing rebuilds>]` in the environment of an
installed session (the nested winit backend ignores it), for example `120:3` in a file under `~/.config/environment.d/`.
After that many seconds workspace-core treats its context as lost and fails the given
number of rebuilds before it recovers. Remove the line afterwards.

## Keyboard layout

The session takes the layout that `localectl status` shows, and the one of the text
console when there is no other. Layouts without Latin letters get US in front of them,
unless the desktop already has a key that switches. Press both Shift keys to switch.

To use another layout, for example with a variant, set it in a file such as
`~/.config/environment.d/keyboard.conf` and restart the computer. Files there need
a name that ends in `.conf`.

```sh
XKB_DEFAULT_LAYOUT=us
XKB_DEFAULT_VARIANT=colemak
XKB_DEFAULT_OPTIONS=caps:escape
```

## Removal

There is no automated uninstaller. To return to your previous desktop, log out and
select it at the display manager. If Workspace DNS is enabled, turn it off in
Settings first so it restores the saved NetworkManager settings before stopping
the resolver. Do not remove the resolver while network connections still point to it.

From another desktop or TTY, remove the installed files listed above that you no
longer need, then run `systemctl --user daemon-reload`. Removing the session entry
hides Workspace from the login picker. Remove shared system files only when no
other user needs them; after removing the resolver unit, run
`sudo systemctl daemon-reload` too. These commands remove the memory protection, and
the folders only when nothing else is in them. Restart the computer afterwards:

```sh
for d in user@.service.d user.slice.d user-.slice.d; do
    sudo rm -f "/etc/systemd/system/$d/60-workspace-desktop.conf"
    sudo rmdir --ignore-fail-on-non-empty "/etc/systemd/system/$d"
done
rm -f ~/.config/systemd/user/session.slice.d/60-workspace-desktop.conf
rmdir --ignore-fail-on-non-empty ~/.config/systemd/user/session.slice.d
```

Preserve configuration and snapshots until you have confirmed the replacement desktop
and DNS work.

If you also installed the older checkout-based session, it has two additional
files: `/usr/local/bin/workspace-checkout-session` and
`/usr/share/wayland-sessions/workspace-checkout.desktop`.
