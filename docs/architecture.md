# Architecture and repository layout

## Source layout

| Path | Contents |
| --- | --- |
| `m0/the-core/` | Rust/Smithay compositor, rendering, input, layouts, workspaces, D-Bus, and private control channels |
| `m0/the-bar/` | GJS/GTK4 bar host and its built-in extensions |
| `m0/the-launcher/`, `m0/the-grid/` | Launcher and app grid, with shared application discovery |
| `m0/the-wallpaper/` | Wallpaper and desktop UI |
| `m0/the-settings/` | Settings application; some controls remain planned |
| `m0/the-notifications/` | Notification service and toast UI |
| `m0/the-shot/`, `m0/the-prompt/`, `m0/the-portal/` | Capture UI, system prompts, and desktop portal integration |
| `m0/the-intro/`, `m0/the-setup/` | Intro animation and first-run setup |
| `m0/the-theme/` | Shared JavaScript theme module, not a separate service |
| `m0/the-resolver/` | Optional Rust DNS daemon and privileged configuration helper |
| `m0/session/` | Installers, session wrappers, systemd units, update and recovery scripts |
| `m0/config/` | Defaults, presets, and example themes |
| `m0/tools/` | Extension CLI and Workspace Monitor |
| `.github/` | CI, nightly packaging, review automation, and contribution templates |
| `docs/`, `m0/docs/` | Current references and labeled historical records |

The two Rust crates have separate manifests and lockfiles. There is no root Cargo
workspace. `m0/` is the current source directory, despite its milestone name.
Installed components live together under `~/.local/lib/workspace`; the resolver's
privileged binaries live under `/usr/lib/workspace`.

## Process boundaries

The compositor owns Wayland state and its calloop event loop. The D-Bus service
runs on a background thread. Mutating calls pass commands into the compositor loop;
read calls use shared snapshots. See [the implemented bus reference](../shell-bus-api.md).

Bars, wallpaper, launcher, app grid, settings, notifications, and auxiliary UI run
outside the compositor. A crashing bar does not directly terminate the compositor.
Extensions, however, run **inside the bar process**. A blocking extension can hang
that bar; exception handling, tracked resources, and watchdog recovery reduce the
impact but do not sandbox extension code. Install extensions only from sources you trust.

The compositor renders the overview scene and some window chrome itself. GTK CSS
styles GTK clients, not every pixel the compositor draws.

Normal session-bus clients can read shell metadata. Privileged mutations check
caller identity in `m0/the-core/src/authz.rs`. Capture and prompt control use
private channels in `control.rs`; screencopy has its own client authorization.
These mechanisms do not isolate the desktop from a compromised unsandboxed process
running as the same user. See [SECURITY.md](../SECURITY.md).

## Local checkouts and worktrees

`git rev-parse --show-toplevel` identifies the checkout root. `git worktree list`
lists additional linked checkouts. A parent Projects folder and sibling worktrees
are not subdirectories of this repository and are not included in a clone.

Check `git status --short` in each worktree before removing it. Use Git's worktree
commands to move or remove linked checkouts; moving a directory alone leaves Git's
recorded paths stale. A local worktree does not publish its branch automatically.
