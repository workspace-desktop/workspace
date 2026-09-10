# Workspace

[![CI](https://github.com/SilasVogt/Workspace/actions/workflows/ci.yml/badge.svg)](https://github.com/SilasVogt/Workspace/actions/workflows/ci.yml) [![Nightly](https://github.com/SilasVogt/Workspace/actions/workflows/nightly.yml/badge.svg)](https://github.com/SilasVogt/Workspace/releases/tag/nightly)

A Wayland desktop shell written from scratch. The compositor is Rust on Smithay. Everything you actually see, the bar, the launcher, the settings app, the wallpaper, is a separate GJS and GTK4 program talking to the compositor over D-Bus.

It follows GNOME's design closely on purpose. The goal is a desktop that feels familiar to use and is possible to read, change and debug one piece at a time.

## State of the project

Early, and honest about it. It runs as a real session on real hardware, on a three monitor desk, as the author's daily driver. Screen capture works in OBS. Apps survive a compositor crash. There is a settings app with 20 pages.

It is also young enough that a bug can end your session, and several did during development. If you try it, keep a second TTY open and expect to file issues. Nothing here is packaged for a distribution yet.

## How it is put together

Two kinds of program, one bus between them.

`the-core` is the compositor. Rust, Smithay 0.7, edition 2021, minimum rustc 1.88. It owns the screen: window management, tiling, input, outputs, the overview, screen capture. It exposes `org.theshell.*` interfaces on the session bus and a private control socket for the things that must not be reachable from an ordinary client, such as taking a screenshot.

Everything else is a GJS and GTK4 client. Each is a normal Wayland application that happens to draw shell chrome through wlr-layer-shell.

| Component | What it does |
| --- | --- |
| `the-bar` | Bars and docks. Every item is a hot reloadable extension loaded from disk. |
| `the-launcher` | Application launcher, opened with Super+Space. |
| `the-grid` | The application grid. |
| `the-wallpaper` | Per monitor wallpaper, desktop icons, macOS style stacks. |
| `the-settings` | Settings, 20 pages. |
| `the-notifications` | The `org.freedesktop.Notifications` daemon and notification centre. |
| `the-shot` | Screenshot UI and the screencast output picker. |
| `the-portal` | The `xdg-desktop-portal` backend. |
| `the-prompt` | System modal dialogs that a client cannot spoof. |
| `the-theme` | Shared CSS, hot reloaded. |

Splitting it this way means a crashing bar cannot take the compositor down with it, and you can restart one component without logging out. That property is load bearing, not incidental.

## Running it

You need a Linux system with systemd, Wayland, GTK4, gtk4-layer-shell, and GJS. Development happens on Arch, and the release checks also cover openSUSE Leap and Tumbleweed, Fedora and Ubuntu.

Nested, inside your current desktop, which is how you should start:

```bash
cd m0
./dev-supervisor.sh
```

That opens a window running the whole shell. It picks the winit backend when it finds a host compositor. Set `THESHELL_BACKEND=winit` explicitly if you are running it from a shell with no `WAYLAND_DISPLAY`, or it will try to take over your real displays.

As a real session, which installs to `~/.local/lib/workspace` and adds a session entry your display manager will offer:

```bash
bash m0/session/install-systemd-session.sh
```

Then log out and pick "Workspace (systemd)". Read `m0/RUNNING-AS-A-SESSION.md` first. It explains what the installer touches and how to get back out.

From then on, one command builds and installs the checkout again:

```bash
workspace-update            # build (niced) → install → restart the bar/wallpaper/notifications that changed
workspace-update --pull     # git pull --ff-only first
workspace-update <checkout> # switch to installing a different checkout
```

It only asks for sudo when a root-owned file (the session entry, portal routing) actually differs. When the compositor binary changed it says so and leaves the logging-out to you.

## Working on it

```bash
cd m0/the-core && cargo test        # 151 tests
node m0/the-bar/tests/items.test.js # the bar's pure logic
```

`CONTRIBUTING.md` lists the full set; CI runs them on every pull request. A prebuilt tarball of `main` is published every night as the [`nightly` pre-release](https://github.com/SilasVogt/Workspace/releases/tag/nightly).

The compositor writes to `~/.local/state/workspace/session.log`, not the journal. That is the first place to look when something goes wrong. `m0/stall-probe.js` answers "who stopped responding" when the desktop hitches, by measuring the compositor's own main loop separately from the machine's.

`CONTRIBUTING.md` has the rest: how the code is organised, what a good patch looks like, and how changes get reviewed.

## Licence

GPL-3.0. See `LICENSE`. Parts of the compositor began as Smithay's example code, which is MIT; `NOTICE.md` lists them with the licence text.
