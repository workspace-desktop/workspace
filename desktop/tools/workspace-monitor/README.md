# Workspace Monitor

A debugging window for the shell itself — the thing btop cannot tell you, because
to btop every component is just `gjs`.

    desktop/tools/workspace-monitor/run-monitor.sh [--page processes|logs|state] [--compact]

It is installed with the payload and appears in the app grid as **Workspace Monitor**.

## Pages

- **Processes** — every process that *is* the shell, named by component
  (`workspace-core`, `workspace-bar`, `workspace-grid`, …) and tagged **Rust** / **JS** / **X11**.
  Summary tiles, CPU-by-language and memory-by-language graphs (last 120 s),
  a sortable table (CPU % of one core, RSS, PSS, threads, uptime, role, systemd
  unit), and per-process graphs for the selected row. A badge appears when the
  installed compositor binary has changed since the running one started — a relog
  is what runs the new one.
- **Logs** — `~/.local/state/workspace/session.log`, live. Only appended bytes are
  read (that file has been 200 MB), the on-screen buffer is bounded, lines are
  coloured by level/source, and there is a filter box (substring, or `re:regex`),
  level toggles and follow.
- **State** — what the compositor reports on the shell bus: the window list with
  geometry/states/focus, the workspaces, the outputs (position, rotation, scale,
  primary). Refreshes on the Core's own change signals. The **GTK Inspector**
  button opens GTK's inspector for this app; for any other GJS component, launch
  it with `GTK_DEBUG=interactive` and the same inspector attaches to that process
  (widget tree, CSS, GObject properties, all live).

## Two shapes

The header's compact button re-maps the window as a fixed-size floating square
(CPU + memory graphs and a two-line summary) that stays above tiles; its expand
button brings the full, resizable, tiling window back. Both are ordinary
xdg-toplevels — the floating one satisfies the layout's fixed-size auto-float
rule, so no compositor changes are involved.

## Development

- `dbus-run-session -- gjs -m desktop/tools/workspace-monitor/tests/procs.test.js` — headless tests for
  discovery, classification and `/proc` parsing (fixtures captured live).
- `bash desktop/tools/workspace-monitor/run-monitor.sh --page logs --screenshot out.png` renders the window to a PNG
  after 3.5 s and quits (review generated images for personal data before sharing).
- Sampling is 1 Hz; PSS (`smaps_rollup`) is read every other tick because it costs
  a few milliseconds per process.
