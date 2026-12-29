# Architecture and repository layout

## Source layout

| Path | Contents |
| --- | --- |
| `desktop/workspace-core/` | Rust/Smithay compositor, rendering, input, layouts, workspaces, D-Bus, and private control channels |
| `desktop/workspace-bar/` | GJS/GTK4 bar host and its built-in extensions |
| `desktop/workspace-launcher/`, `desktop/workspace-grid/` | Launcher and app grid, with shared application discovery |
| `desktop/workspace-search/` | Shared JavaScript module for search: sums, units, currencies, and actions |
| `desktop/workspace-wallpaper/` | Wallpaper and desktop UI |
| `desktop/workspace-widgets/` | Desktop widgets, which run in a sandbox, and the `workspace-widget` command |
| `desktop/workspace-placeholder/` | The window that asks what to open in a new place of a layout |
| `desktop/workspace-settings/` | Settings application |
| `desktop/workspace-notifications/` | Notification service and toast UI |
| `desktop/workspace-shot/`, `desktop/workspace-prompt/`, `desktop/workspace-portal/` | Capture UI, system prompts, and desktop portal integration |
| `desktop/workspace-intro/`, `desktop/workspace-setup/` | Intro animation and first-run setup |
| `desktop/workspace-tour/` | Open House, the desktop tour; runs only while it is open |
| `desktop/workspace-theme/` | Shared JavaScript theme module, not a separate service |
| `desktop/workspace-voice/`, `desktop/voice-protocol/` | Voice, a Rust program of its own, and the protocol it shares with the compositor |
| `desktop/live-tree/`, `desktop/live-reflex/`, `desktop/workspace-chatgpt/` | Rust libraries that only Voice uses |
| `desktop/workspace-assistant/` | Magic Cursor and the windows for T3 Code threads |
| `desktop/workspace-scratch/`, `desktop/workspace-storage/`, `desktop/workspace-usage/` | Small Rust programs for scratch space clean-up, disk use, and the usage history |
| `desktop/workspace-picker/` | The window that chooses files for apps, a Rust program that `workspace-portal` starts for each call |
| `desktop/workspace-resolver/` | Optional Rust DNS daemon and privileged configuration helper |
| `desktop/session/` | Installers, session wrappers, systemd units, update and recovery scripts |
| `desktop/config/` | Defaults, presets, and example themes |
| `desktop/tools/` | Extension CLI, Workspace Monitor and the hardware check |
| `packaging/` | Package recipes and the licence list |
| `.github/` | CI, nightly packaging, and contribution templates |
| `docs/`, `desktop/docs/` | References |

The Rust crates have separate manifests and lockfiles. There is no root Cargo
workspace. `desktop/` is the current source directory, despite its milestone name.
Installed components live together under `~/.local/lib/workspace`; the resolver's
privileged binaries live under `/usr/lib/workspace`.

## Process boundaries

The compositor owns Wayland state and its calloop event loop. The D-Bus service
runs on a background thread. Mutating calls pass commands into the compositor loop;
read calls use shared snapshots. See [the implemented bus reference](../shell-bus-api.md).

Bars, wallpaper, widgets, launcher, app grid, settings, notifications, and auxiliary UI run
outside the compositor. A crashing bar does not directly terminate the compositor.
Extensions, however, run **inside the bar process**. A blocking extension can hang
that bar; exception handling, tracked resources, and watchdog recovery reduce the
impact but do not sandbox extension code. Install extensions only from sources you trust.

The compositor renders the overview scene and some window chrome itself. GTK CSS
styles GTK clients, not every pixel the compositor draws.

Normal session-bus clients can read shell metadata. Privileged mutations check
caller identity in `desktop/workspace-core/src/authz.rs`. Capture and prompt control use
private channels in `control.rs`; the screen capture protocols (wlr-screencopy and
ext-image-copy-capture) have their own client authorization.
These mechanisms do not isolate the desktop from a compromised unsandboxed process
running as the same user. See [SECURITY.md](../SECURITY.md).

## Local checkouts and worktrees

`git rev-parse --show-toplevel` identifies the checkout root. `git worktree list`
lists additional linked checkouts. A parent Projects folder and sibling worktrees
are not subdirectories of this repository and are not included in a clone.

Check `git status --short` in each worktree before removing it. Use Git's worktree
commands to move or remove linked checkouts; moving a directory alone leaves Git's
recorded paths stale. A local worktree does not publish its branch automatically.
