# Development

Install the [dependencies](../m0/RUNNING-AS-A-SESSION.md#dependencies) first.
Run the commands below from the repository root. The compositor declares Rust 1.89
and the resolver Rust 1.88; CI currently uses Rust 1.96.0. Use CI's toolchain when
reproducing its Clippy results.

## A private bus

Tests that need D-Bus run on a bus of their own. Define this in your shell, from the
root of the repository:

```sh
private_bus() {
  dbus-run-session --config-file="$PWD/m0/the-core/src/agent/bus.conf" -- "$@"
}
```

Do not use plain `dbus-run-session` on a desktop you are working on. A GTK program on
that bus starts a second document portal, which takes the place of the real one. Flatpak
apps that are open then can't read or upload files until you restart them. The bus above
can't start any service.

## Rust

```sh
private_bus cargo test --locked --manifest-path m0/the-core/Cargo.toml
cargo clippy --all-targets --locked --manifest-path m0/the-core/Cargo.toml -- -D warnings
cargo test --locked --manifest-path m0/the-resolver/Cargo.toml
cargo clippy --all-targets --locked --manifest-path m0/the-resolver/Cargo.toml -- -D warnings
cargo fmt --manifest-path m0/the-core/Cargo.toml --check
cargo fmt --manifest-path m0/the-resolver/Cargo.toml --check
```

The compositor's bus contract test needs a D-Bus session. It skips when no bus is
available, so `private_bus` matters for local verification.
The test supplies its own caller authorization and uses a unique service name.

## JavaScript and shell

The following JavaScript and installer checks run in CI:

```sh
node m0/the-bar/tests/items.test.js
node m0/the-bar/tests/surface.test.js
node m0/the-bar/tests/homes.test.js
private_bus gjs -m m0/the-bar/tests/config.test.gjs
private_bus gjs -m m0/the-bar/tests/notify.test.gjs
private_bus gjs -m m0/the-bar/tests/screencast.test.gjs
private_bus gjs -m m0/the-bar/tests/camera.test.gjs
private_bus gjs -m m0/the-bar/tests/microphone.test.gjs
private_bus gjs -m m0/the-bar/tests/filewatch.test.gjs
private_bus gjs -m m0/the-bar/tests/discovery.test.gjs
private_bus gjs -m m0/the-bar/tests/pins.test.js
private_bus gjs -m m0/the-launcher/tests/apps.test.js
private_bus gjs -m m0/the-settings/tests/profile-apply.test.js
private_bus gjs -m m0/the-settings/tests/snapshot-restore.test.js
private_bus bash m0/the-settings/tests/extensions-install.test.sh
private_bus gjs -m m0/tools/workspace-monitor/tests/procs.test.js
private_bus gjs -m m0/the-settings/tests/about.test.js
private_bus gjs -m m0/the-shot/tests/screens.test.js
private_bus gjs -m m0/the-shot/tests/control.test.js
private_bus gjs -m m0/the-shot/tests/indicator.test.js
private_bus gjs -m m0/the-shot/tests/audio.test.js
private_bus gjs -m m0/the-wallpaper/tests/desktop-menu.test.js
python3 m0/session/tests/install-update.test.py
bash m0/session/tests/run-gjs.test.sh
bash m0/session/tests/autostart-show-in.test.sh
bash m0/the-shot/tests/run-output-chooser.test.sh
bash m0/the-shot/tests/run-shot.test.sh
bash m0/the-shot/tests/run-recorder.test.sh
```

Notification tests claim service names that would conflict with a running desktop. More of them, each for one part:

```sh
node m0/the-bar/tests/ext-helpers.test.js
node m0/the-theme/tests/translucency.test.js
node m0/the-theme/tests/contract.test.js
private_bus gjs -m m0/the-bar/tests/media.test.gjs
private_bus sh -c 'DBUS_SYSTEM_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gjs -m m0/the-bar/tests/bluetooth.test.gjs'
private_bus gjs -m m0/the-settings/tests/page-patches.test.js
private_bus gjs -m m0/the-settings/tests/active-config.test.js
private_bus gjs -m m0/the-theme/tests/config-path.test.js
private_bus gjs -m m0/the-notifications/tests/limits.test.js
private_bus gjs -m m0/the-notifications/tests/identity.test.js
bash m0/the-notifications/tests/authz.test.sh
bash m0/the-notifications/tests/daemon.test.sh
bash m0/the-settings/tests/profile-apply.test.sh
bash m0/tools/workspace-ext/tests/cli.test.sh
bash m0/session/tests/recover-components.test.sh
bash m0/session/tests/dev-app-pids.test.sh
private_bus gjs -m m0/the-launcher/tests/exec-line.test.js
node m0/the-bar/tests/winlist.test.js
private_bus gjs -m m0/the-bar/tests/faults.test.gjs
private_bus gjs -m m0/the-bar/tests/taskbar.test.gjs
private_bus gjs -m m0/the-bar/tests/load-race.test.gjs
private_bus gjs -m m0/the-bar/tests/quarantine.test.gjs
private_bus gjs -m m0/the-settings/tests/mouse-reset.test.gjs
```

CI runs most of these in the job "GJS components" of `.github/workflows/ci.yml`. The
tests of the installer and of the start scripts are in "Installer and nightly packaging
fixtures". Four test files do not run in CI: `sandbox.mjs`, `guide.mjs` and `web.mjs` in
`m0/the-widgets/tests`, because bubblewrap does not work in that container, and
`m0/the-settings/tests/github-runners.test.py`, which needs a PID namespace of its own.
A new test needs a line in "GJS components": under "Pure logic under node", or under
"GJS modules on a private bus". That job runs on Debian 13, because GTK 4.18 is the
oldest version Workspace supports. `taskbar.test.gjs` runs the taskbar and the
pinned dock on a private headless display (`gtk4-broadwayd`) against a fake Core.
`load-race.test.gjs` runs two overlapping loads of one extension in a real
extension host on the same kind of display. `quarantine.test.gjs` checks that a
busy extension timer cannot keep a blocked extension in the bar. `mouse-reset.test.gjs`
resets the Mouse & touchpad page there while a hardware read is under way, and gives
one mouse its own settings. All four start
`gtk4-broadwayd` with `--unixsocket`, so it opens no TCP port. Without `gtk4-broadwayd` they print
`SKIP:` and exit 77, so in CI a missing package fails the step instead of passing it.

The notification authorization/daemon wrappers create private buses; the daemon
test requires a display and skips without one. Extension tests use temporary data
directories, and profile-apply checks pure document logic. The launcher's Exec test
spawns `/bin/sh` with app.slice placement turned off, so it needs neither systemd
nor a display. The pins and apps tests work in temporary folders; the apps test
runs itself again with `HOME` and the XDG folders pointing into one, so the user's
own apps stay out of it. The dev-app-pids test starts and stops only its own `sleep`
processes, by the pids it got back. The installer test
uses temporary files and mocked commands; it needs Python 3, Git, Rust's `rustc`
for package metadata, GNU utilities, and zstd. It does not install into the host system.

CI also runs cargo-deny for each crate against the root `deny.toml`. With cargo-deny
installed, use `(cd m0/the-core && cargo deny --config ../../deny.toml check)` and
the equivalent command in `m0/the-resolver`.

## Running and debugging

```sh
THESHELL_BACKEND=winit bash m0/dev-supervisor.sh
```

This requires a host graphical display. The explicit backend prevents accidental
selection of the DRM/TTY backend when display variables are missing. The supervisor
otherwise selects winit when either `WAYLAND_DISPLAY` or `DISPLAY` is present.

Installed systemd units write to `~/.local/state/workspace/session.log` (subject to
XDG state configuration). A nested supervisor normally writes to its terminal.
Use `gjs -m m0/stall-probe.js --seconds 600` against a running shell to investigate
stalls. Workspace Monitor provides component process and log views.

For changes to rendering, input, outputs, or session behavior, record the backend,
GPU, monitor arrangement, and steps used for manual verification. Headless tests
do not establish that a hardware login or display change works.
