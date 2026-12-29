# Workspace Monitor

A debugging and inspection window for the Workspace shell.

    desktop/tools/workspace-monitor/run-monitor.sh [--page processes|state|config|logs] [--compact]

It is installed with the payload and appears in the app grid as **Workspace Monitor**.

## Pages

- **Processes** lists every shell process by component name (`workspace-core`, `workspace-bar`, `workspace-grid`, `workspace-scratch`, and others), tagged by language (`Rust`, `JS`, `X11`, `Helper`). Summary tiles and charts report real physical RAM using PSS, split cleanly into each process's Private memory plus one **Shared runtimes & libraries** row so every row sums to total Shell RAM (PSS), with PSS, Swap and RSS columns kept for reference. The RAM tile adds the memory that Linux moved to swap, and its tooltip compares both together with the 1 GB target. The compositor tile shows how much memory it uses on the graphics card. Graphics chips without memory of their own use RAM, and the tile does not count that. The monitor has a row of its own but stays out of every total. An **Expected** column marks expected CPU usage (`Low`, `Medium`, `Burst`) and flags hot processes, while a 2-minute peak and recent-exits strip attributes short-lived bursts.
- **State** inspects the live shell: component loaded/pre-warmed inventory, compositor frame timing and flags, with "idle" instead of a frame rate while nothing is drawn (`Diagnostics1`, `Core1`, `Overview1`), live bars and extension health (`Bar1.Inspect`, with `config.json` fallback), app grid state (`Grid1.Inspect`, with `layout.json` fallback), placed desktop widgets, active agent workspaces (`AgentWorkspaces1`), workspaces, windows, and outputs. Sections include collapsible raw JSON views and a one-click Copy JSON snapshot action.
- **Config** provides a live, read-only viewer for Workspace JSON config/state files and `theme.css` with syntax highlighting, search, copy, automatic reload on file changes, and an Open in editor action.
- **Logs** tails `~/.local/state/workspace/session.log` incrementally with a bounded buffer, level filters, substring or `re:` regex filtering, copy, and follow.

## Two shapes

The round compact toggle button in the header re-maps the window as a fixed-size floating square (CPU and stacked PSS memory charts plus a two-line summary) that floats above tiles. Its expand button returns to the full resizable window.

## Development

Run the headless tests from the repository root:

```sh
dbus-run-session --config-file="$PWD/desktop/workspace-core/src/agent/bus.conf" -- gjs -m desktop/tools/workspace-monitor/tests/procs.test.js
dbus-run-session --config-file="$PWD/desktop/workspace-core/src/agent/bus.conf" -- gjs -m desktop/tools/workspace-monitor/tests/state-data.test.js
python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/tools/workspace-monitor/tests/pages.test.gjs
dbus-run-session --config-file="$PWD/desktop/workspace-core/src/agent/bus.conf" -- gjs -m desktop/workspace-bar/tests/inspect.test.gjs
dbus-run-session --config-file="$PWD/desktop/workspace-core/src/agent/bus.conf" -- gjs -m desktop/workspace-grid/tests/inspect.test.gjs
python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-bar/tests/live-inspect.test.gjs
python3 -B desktop/workspace-settings/tests/private-buses.py --broadway gjs -m desktop/workspace-grid/tests/live-inspect.test.gjs
node desktop/workspace-theme/tests/corners.test.js
```

`bash desktop/tools/workspace-monitor/run-monitor.sh --page state --screenshot out.png` renders the window to a PNG after 3.5 s and quits. Review generated screenshots for personal data before sharing, especially on the Config and Logs pages.

Sampling runs at 1 Hz; `smaps_rollup` refreshes on process start, when RSS shifts by more than 1%, and in small round-robin batches to avoid main-loop stalls. The compositor's graphics memory is read every 5 seconds. While the window is suspended (GTK's `suspended`, which Mutter reports and workspace-core does not yet), sampling goes on for the history and nothing is drawn or asked over D-Bus.
