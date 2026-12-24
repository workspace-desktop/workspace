# Workspace

[![CI](https://github.com/workspace-desktop/workspace/actions/workflows/ci.yml/badge.svg)](https://github.com/workspace-desktop/workspace/actions/workflows/ci.yml) [![Nightly](https://github.com/workspace-desktop/workspace/actions/workflows/nightly.yml/badge.svg)](https://github.com/workspace-desktop/workspace/releases/tag/nightly)

Workspace is an experimental Wayland desktop shell. A Rust compositor built on
Smithay manages windows, workspaces, input, displays, and the overview. Separate
GJS/GTK4 programs provide the bars, launcher, wallpaper, settings, and other shell UI.
They communicate with the compositor over D-Bus and private control channels.

The desktop follows GNOME's workflow, with configurable bars, tiling layouts, and
reloadable bar extensions. See the [architecture](docs/architecture.md) for component
responsibilities and process boundaries.

## Project status

Workspace supports nested development and a systemd-managed hardware session.
It includes multi-monitor configuration, fractional scaling, dynamic workspaces,
notifications, screenshot UI, portal integration, and an optional DNS resolver.
The [feature status](desktop/STATUS.md) lists current limitations.

Press Super+L to lock Workspace. [Check your PAM setup](desktop/RUNNING-AS-A-SESSION.md#screen-lock)
before relying on the lock. A nested lock covers only the Workspace window.

Crashes can end a session and lose unsaved work. Start nested, and keep another desktop installed
before trying a login session. Application processes are launched in separate
systemd scopes in the installed session; this is not a guarantee that applications
recover their Wayland connections or unsaved work after a compositor crash.

## Try it nested

Install the [build and runtime dependencies](desktop/RUNNING-AS-A-SESSION.md#dependencies)
first. From the repository root, in a terminal inside a graphical desktop:

```sh
WORKSPACE_BACKEND=winit bash desktop/dev-supervisor.sh
```

The supervisor builds the compositor and starts the shell in a window. Press
Super for the overview, double-tap Super for the app grid, or Super+Space for the
launcher. The host desktop may intercept Super shortcuts when nested; add **Overview** or **App grid** through the bar’s right-click **Add here**
menu and use that button instead. Stop the supervisor with Ctrl+C. Nested shell components share your
user configuration with an installed Workspace session.

For a hardware login session, follow [installation and recovery](desktop/RUNNING-AS-A-SESSION.md).
That guide lists the user-local and system-wide files the installer changes.

## Development

Commands below start at the repository root:

```sh
dbus-run-session --config-file="$PWD/desktop/workspace-core/src/agent/bus.conf" -- \
  cargo test --locked --manifest-path desktop/workspace-core/Cargo.toml
node desktop/workspace-bar/tests/items.test.js
```

Read [CONTRIBUTING.md](CONTRIBUTING.md) for the contribution workflow and
[development.md](docs/development.md) for checks and debugging. The
[documentation index](docs/README.md) links configuration, extension, and API references.

The nightly workflow builds source-and-binary tarballs on a daily schedule or by
manual request.
See the [nightly release](https://github.com/workspace-desktop/workspace/releases/tag/nightly)
for available artifacts and their build environment. Recipes for Arch, Fedora,
openSUSE and Ubuntu packages are in [packaging](packaging/README.md).

## License

Workspace uses GPL-3.0-only. See [LICENSE](LICENSE), and [LICENSES.md](LICENSES.md)
for the work by other people in it.
