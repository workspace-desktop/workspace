# Workspace Desktop

Workspace is a desktop for Linux. Its Wayland compositor is written in Rust with Smithay
and draws the windows and the overview. The bar, launcher, settings and wallpaper are
separate programs in JavaScript with GTK 4. The lock screen is a small Rust program.

> **This is an alpha.** One person has used it every day since August 2026, on one PC
> with three screens and an AMD card. It can crash. A crash of the compositor can close
> your apps and lose unsaved work. Keep your current desktop installed. You choose
> between them on the login screen.

## What it does

- Tiling, floating and mixed layouts, with the mouse or the keyboard.
- Workspaces that come and go as you need them, and an overview of all of them.
- Bars you arrange by dragging, with extensions that reload while you edit them.
- Several screens with different scales and rotations. It remembers each arrangement.
- Screenshots and screen recording, notifications, night light, and a lock screen.
- Settings for all of that in one app.

Voice control, desktop widgets and hidden workspaces for coding agents are not finished.
They stay off until you turn them on in Settings > System > Labs.
[Feature status](desktop/STATUS.md) lists the limits of each part.

## What you need

| | |
| --- | --- |
| Processor | four cores, 2017 or newer |
| Memory | 8 GB. The desktop itself aims at 1 GB or less when idle |
| Graphics | a card or chip with 3D acceleration and a Mesa driver |
| System | systemd, logind and PAM |

NVIDIA's own driver has not been tested. Virtual machines work for a first look.

## Install

Arch, Fedora, openSUSE, Debian, Ubuntu and Linux Mint install Workspace from our package
repository, and new versions come with the updates of the system. The
[install page](INSTALL.md) has the commands for each system, the way to build it yourself, and
the way back. NixOS has a module.

Then log out and choose Workspace on the login screen. Your other desktop stays installed.
GNOME and Workspace share the dark or light style and the fonts, so a change in one shows
in the other. Once you pick an accent color in Workspace, GNOME gets the same one, and
again each time Workspace starts. "Apply appearance to apps" on the Appearance page in
Settings turns that off.

## Try it in a window

Install the [build and runtime dependencies](desktop/RUNNING-AS-A-SESSION.md#dependencies)
first. From the repository root, in a terminal inside a graphical desktop:

```sh
WORKSPACE_BACKEND=winit bash desktop/dev-supervisor.sh
```

This builds the compositor and starts the desktop in a window. Press Super for the
overview, double-tap it for the app grid, or press Super+Space for the launcher. Your
current desktop may take these keys for itself. In that case, right-click the wallpaper,
choose "Edit desktop layout", click a plus in the bar, add Overview or App grid and click
Done. The lock screen covers only this window. Stop Workspace with Ctrl+C. It uses the
same settings as an installed Workspace.

## When something goes wrong

Ctrl+Alt+F3 opens a text console. The log is `~/.local/state/workspace/session.log`.
Every login adds to it, after a line that starts with `=== workspace session start`.

Ask questions, report bugs and suggest ideas in
[Discussions](https://github.com/workspace-desktop/workspace/discussions). The
[issues](https://github.com/workspace-desktop/workspace/issues) list known problems and
planned changes. From the log, copy only the part you need and read it first, because it
can hold window titles and paths. Report security problems [in private](SECURITY.md).

## Data

Workspace has no account, no telemetry and no update check of its own. It connects to the
internet in these cases:

- The bar loads the album picture of the music that plays, from the address the player
  gives. It does not do that for Flatpak and Snap apps.
- The AI assistants page in Settings looks up the newest versions of the AI tools you have
  installed, for example at registry.npmjs.org, when you open it. It also starts these
  tools to ask for their version, and some for their sign-in.
- The hardware check sends one report about your computer when you press Send in it, and never
  by itself. You can read the whole report first.
- Things you turn on or start yourself: currency rates (European Central Bank),
  downloads of extensions, language models, AI tools and virus definitions, GitHub runners,
  widgets that load something, encrypted DNS, Tailscale, Voice, the Magic Cursor and AI
  workspaces.

## Contributing

New features wait until the alpha is stable. Bug reports with steps to repeat them help
most. [CONTRIBUTING.md](CONTRIBUTING.md) describes the workflow,
[development.md](docs/development.md) the checks, and the
[documentation index](docs/README.md) links the rest.

## License

GPL-3.0-only, see [LICENSE](LICENSE). [LICENSES.md](LICENSES.md) lists the work of other
people in it.
