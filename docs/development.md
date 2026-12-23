# Development

Install the [dependencies](../m0/RUNNING-AS-A-SESSION.md#dependencies) first.
Run the commands below from the repository root. The compositor declares Rust 1.89
and the resolver Rust 1.88; CI currently uses Rust 1.96.0. Use CI's toolchain when
reproducing its Clippy results.

## Rust

```sh
dbus-run-session -- cargo test --locked --manifest-path m0/the-core/Cargo.toml
cargo clippy --all-targets --locked --manifest-path m0/the-core/Cargo.toml -- -D warnings
cargo test --locked --manifest-path m0/the-resolver/Cargo.toml
cargo clippy --all-targets --locked --manifest-path m0/the-resolver/Cargo.toml -- -D warnings
cargo fmt --manifest-path m0/the-core/Cargo.toml --check
cargo fmt --manifest-path m0/the-resolver/Cargo.toml --check
```

The compositor's bus contract test needs a D-Bus session. It skips when no bus is
available, so the private `dbus-run-session` wrapper matters for local verification.
The test supplies its own caller authorization and uses a unique service name.

## JavaScript and shell

The following JavaScript and installer checks run in CI:

```sh
node m0/the-bar/tests/items.test.js
node m0/the-bar/tests/surface.test.js
node m0/the-bar/tests/homes.test.js
dbus-run-session -- gjs -m m0/the-bar/tests/config.test.gjs
dbus-run-session -- gjs -m m0/the-bar/tests/notify.test.gjs
dbus-run-session -- gjs -m m0/the-bar/tests/screencast.test.gjs
dbus-run-session -- gjs -m m0/the-bar/tests/filewatch.test.gjs
dbus-run-session -- gjs -m m0/the-bar/tests/discovery.test.gjs
dbus-run-session -- gjs -m m0/the-settings/tests/profile-apply.test.js
dbus-run-session -- gjs -m m0/the-settings/tests/snapshot-restore.test.js
dbus-run-session -- bash m0/the-settings/tests/extensions-install.test.sh
dbus-run-session -- gjs -m m0/tools/workspace-monitor/tests/procs.test.js
dbus-run-session -- gjs -m m0/the-settings/tests/about.test.js
dbus-run-session -- gjs -m m0/the-shot/tests/screens.test.js
dbus-run-session -- gjs -m m0/the-shot/tests/control.test.js
python3 m0/session/tests/install-update.test.py
bash m0/session/tests/run-gjs.test.sh
bash m0/session/tests/autostart-show-in.test.sh
bash m0/the-shot/tests/run-output-chooser.test.sh
bash m0/the-shot/tests/run-shot.test.sh
```

Use a private bus: notification tests claim service names that would conflict with
a running desktop. Additional focused checks, not currently in CI:

```sh
node m0/the-bar/tests/ext-helpers.test.js
node m0/the-theme/tests/translucency.test.js
dbus-run-session -- gjs -m m0/the-bar/tests/media.test.gjs
dbus-run-session -- sh -c 'DBUS_SYSTEM_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gjs -m m0/the-bar/tests/bluetooth.test.gjs'
dbus-run-session -- gjs -m m0/the-settings/tests/page-patches.test.js
dbus-run-session -- gjs -m m0/the-settings/tests/active-config.test.js
dbus-run-session -- gjs -m m0/the-theme/tests/config-path.test.js
dbus-run-session -- gjs -m m0/the-notifications/tests/limits.test.js
dbus-run-session -- gjs -m m0/the-notifications/tests/identity.test.js
bash m0/the-notifications/tests/authz.test.sh
bash m0/the-notifications/tests/daemon.test.sh
bash m0/the-settings/tests/profile-apply.test.sh
bash m0/tools/workspace-ext/tests/cli.test.sh
bash m0/session/tests/recover-components.test.sh
bash m0/session/tests/dev-app-pids.test.sh
dbus-run-session -- gjs -m m0/the-launcher/tests/exec-line.test.js
node m0/the-bar/tests/winlist.test.js
dbus-run-session -- gjs -m m0/the-bar/tests/faults.test.gjs
dbus-run-session -- gjs -m m0/the-bar/tests/taskbar.test.gjs
dbus-run-session -- gjs -m m0/the-bar/tests/load-race.test.gjs
dbus-run-session -- gjs -m m0/the-settings/tests/mouse-reset.test.gjs
```

The last five are not in `.github/workflows/ci.yml` yet. `taskbar.test.gjs`,
`load-race.test.gjs` and `mouse-reset.test.gjs` need `gtk4-broadwayd`, which comes from the `libgtk-4-bin`
package, and the CI image does not install it yet. Adding them takes three edits
to ci.yml: add `libgtk-4-bin` to the `apt-get install` list of the JavaScript job,
then

```yaml
          node m0/the-bar/tests/winlist.test.js
```

under "Pure logic under node", and

```yaml
          dbus-run-session -- gjs -m m0/the-bar/tests/faults.test.gjs
          dbus-run-session -- gjs -m m0/the-bar/tests/taskbar.test.gjs
          dbus-run-session -- gjs -m m0/the-bar/tests/load-race.test.gjs
          dbus-run-session -- gjs -m m0/the-settings/tests/mouse-reset.test.gjs
```

under "GJS modules on a private bus". `taskbar.test.gjs` runs the taskbar and the
pinned dock on a private headless display (`gtk4-broadwayd`) against a fake Core.
`load-race.test.gjs` runs two overlapping loads of one extension in a real
<<<<<<< fd80d7a752e2a25faa5119ca069cac56510b6b42
extension host on the same kind of display. `mouse-reset.test.gjs` resets the Mouse &
touchpad page there while a hardware read is under way. All three start
=======
extension host on the same kind of display. `quarantine.test.gjs` checks that a
busy extension timer cannot keep a blocked extension in the bar. `mouse-reset.test.gjs` resets the Mouse &
touchpad page there while a hardware read is under way, and gives one mouse its own settings. All four start
>>>>>>> 3f0641dd
`gtk4-broadwayd` with `--unixsocket`, so it opens no TCP port. Without `gtk4-broadwayd` they print
`SKIP:` and exit 77, so in CI a missing package fails the step instead of passing it.

The notification authorization/daemon wrappers create private buses; the daemon
test requires a display and skips without one. Extension tests use temporary data
directories, and profile-apply checks pure document logic. The launcher's Exec test
spawns `/bin/sh` with app.slice placement turned off, so it needs neither systemd
nor a display. The dev-app-pids test starts and stops only its own `sleep`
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
