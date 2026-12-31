# Development

Install the [dependencies](../desktop/RUNNING-AS-A-SESSION.md#dependencies) first.
Run the commands below from the repository root. Building all of it
needs Rust 1.92, for the file picker. The compositor alone needs 1.89 and the resolver 1.88.
CI currently uses Rust 1.96.0. Use CI's toolchain when reproducing its Clippy results.

## A private bus

Tests that need D-Bus run on a bus of their own. Define this in your shell, from the
root of the repository:

```sh
private_bus() {
  dbus-run-session --config-file="$PWD/desktop/workspace-core/src/agent/bus.conf" -- "$@"
}
```

Do not use plain `dbus-run-session` on a desktop you are working on. A GTK program on
that bus starts a second document portal, which takes the place of the real one. Flatpak
apps that are open then can't read or upload files until you restart them. The bus above
can't start any service.

## Rust

```sh
private_bus cargo test --locked --manifest-path desktop/workspace-core/Cargo.toml
cargo clippy --all-targets --locked --manifest-path desktop/workspace-core/Cargo.toml -- -D warnings
cargo test --locked --manifest-path desktop/workspace-resolver/Cargo.toml
cargo clippy --all-targets --locked --manifest-path desktop/workspace-resolver/Cargo.toml -- -D warnings
cargo fmt --manifest-path desktop/workspace-core/Cargo.toml --check
cargo fmt --manifest-path desktop/workspace-resolver/Cargo.toml --check
```

The compositor's bus contract test needs a D-Bus session. It skips when no bus is
available, so `private_bus` matters for local verification.
The test supplies its own caller authorization and uses a unique service name.

## JavaScript and shell

The following JavaScript and installer checks run in CI:

```sh
node desktop/workspace-bar/tests/items.test.js
node desktop/workspace-bar/tests/surface.test.js
node desktop/workspace-bar/tests/homes.test.js
private_bus gjs -m desktop/workspace-bar/tests/config.test.gjs
private_bus gjs -m desktop/workspace-bar/tests/notify.test.gjs
private_bus gjs -m desktop/workspace-bar/tests/screencast.test.gjs
private_bus gjs -m desktop/workspace-bar/tests/camera.test.gjs
private_bus gjs -m desktop/workspace-bar/tests/microphone.test.gjs
private_bus gjs -m desktop/workspace-bar/tests/filewatch.test.gjs
private_bus gjs -m desktop/workspace-bar/tests/discovery.test.gjs
private_bus gjs -m desktop/workspace-bar/tests/pins.test.js
private_bus gjs -m desktop/workspace-launcher/tests/apps.test.js
private_bus gjs -m desktop/workspace-settings/tests/profile-apply.test.js
private_bus gjs -m desktop/workspace-settings/tests/snapshot-restore.test.js
private_bus bash desktop/workspace-settings/tests/extensions-install.test.sh
private_bus gjs -m desktop/tools/workspace-monitor/tests/procs.test.js
node desktop/tools/workspace-check/tests/checks.test.js
python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/tools/workspace-check/tests/window.test.gjs
private_bus gjs -m desktop/workspace-settings/tests/about.test.js
private_bus gjs -m desktop/workspace-shot/tests/screens.test.js
private_bus gjs -m desktop/workspace-shot/tests/control.test.js
private_bus gjs -m desktop/workspace-shot/tests/indicator.test.js
private_bus gjs -m desktop/workspace-shot/tests/audio.test.js
private_bus gjs -m desktop/workspace-wallpaper/tests/desktop-menu.test.js
python3 desktop/session/tests/install-update.test.py
bash desktop/session/tests/run-gjs.test.sh
bash desktop/session/tests/autostart-show-in.test.sh
bash desktop/workspace-shot/tests/run-output-chooser.test.sh
bash desktop/workspace-shot/tests/run-shot.test.sh
bash desktop/workspace-shot/tests/run-recorder.test.sh
```

Notification tests claim service names that would conflict with a running desktop. More of them, each for one part:

```sh
node desktop/workspace-bar/tests/ext-helpers.test.js
node desktop/workspace-theme/tests/translucency.test.js
node desktop/workspace-theme/tests/contract.test.js
private_bus gjs -m desktop/workspace-bar/tests/media.test.gjs
private_bus sh -c 'DBUS_SYSTEM_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gjs -m desktop/workspace-bar/tests/bluetooth.test.gjs'
private_bus gjs -m desktop/workspace-settings/tests/page-patches.test.js
private_bus gjs -m desktop/workspace-settings/tests/active-config.test.js
private_bus gjs -m desktop/workspace-theme/tests/config-path.test.js
private_bus gjs -m desktop/workspace-notifications/tests/limits.test.js
private_bus gjs -m desktop/workspace-notifications/tests/identity.test.js
bash desktop/workspace-notifications/tests/authz.test.sh
bash desktop/workspace-notifications/tests/daemon.test.sh
bash desktop/workspace-settings/tests/profile-apply.test.sh
bash desktop/tools/workspace-ext/tests/cli.test.sh
bash desktop/session/tests/recover-components.test.sh
bash desktop/session/tests/dev-app-pids.test.sh
private_bus gjs -m desktop/workspace-launcher/tests/exec-line.test.js
node desktop/workspace-bar/tests/winlist.test.js
private_bus gjs -m desktop/workspace-bar/tests/faults.test.gjs
private_bus gjs -m desktop/workspace-bar/tests/taskbar.test.gjs
private_bus gjs -m desktop/workspace-bar/tests/load-race.test.gjs
private_bus gjs -m desktop/workspace-bar/tests/quarantine.test.gjs
private_bus gjs -m desktop/workspace-settings/tests/mouse-reset.test.gjs
```

CI runs most of these in the job "GJS components" of `.github/workflows/ci.yml`. The
tests of the installer and of the start scripts are in "Installer and nightly packaging
fixtures". Four test files do not run in CI: `sandbox.mjs`, `guide.mjs` and `web.mjs` in
`desktop/workspace-widgets/tests`, because bubblewrap does not work in that container, and
`desktop/workspace-settings/tests/github-runners.test.py`, which needs a PID namespace of its own.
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
installed, use `(cd desktop/workspace-core && cargo deny --config ../../deny.toml check)` and
the equivalent command in `desktop/workspace-resolver`.

CI skips a job that an earlier run passed on the same files. The first job, "select jobs
to run", compares the files in that job's list in `ci.yml` and the workflow file itself
with the record the passing run saved. A test that reads a file outside its job's list
needs that file in the list. Otherwise a change to the file does not run the test again.
A re-run of a job always runs it, and the checks of a release run every job.

## Running and debugging

```sh
WORKSPACE_BACKEND=winit bash desktop/dev-supervisor.sh
```

This requires a host graphical display. The explicit backend prevents accidental
selection of the DRM/TTY backend when display variables are missing. The supervisor
otherwise selects winit when either `WAYLAND_DISPLAY` or `DISPLAY` is present.

Installed systemd units write to `~/.local/state/workspace/session.log` (subject to
XDG state configuration). A nested supervisor normally writes to its terminal.
Use `gjs -m desktop/stall-probe.js --seconds 600` against a running shell to investigate
stalls. Workspace Monitor provides component process and log views.

For changes to rendering, input, outputs, or session behavior, record the backend,
GPU, monitor arrangement, and steps used for manual verification. Headless tests
do not establish that a hardware login or display change works.
