# M0 scaffold

Proof-of-concept slice. **Read `../m0-build-brief.md` first** — it has the full
instructions, pinned versions, run/test commands, and the task checklist.
`../m0-plan.md` has the rationale and acceptance criteria.

## What's here

- **`the-core/`** — the Smithay (Rust) compositor. `Cargo.toml` is provided with
  pinned deps; **you implement `src/main.rs`** (start from Smithay's `smallvil`
  example, add layer-shell from `anvil`). This is the main build task.
- **`the-bar/bar.js`** — the GJS + GTK4 + gtk4-layer-shell bar. Complete; talks to
  the Core over D-Bus.
- **`dev-supervisor.sh`** — launches the Core, keeps the bar alive (crash-isolation
  demo).

## Quick start (on a real Linux desktop session)

Easiest — the supervisor starts the Core and keeps the bar alive (sets the GTK
env vars for you):

```bash
THESHELL_WAYLAND_DISPLAY=wayland-1 ./dev-supervisor.sh
```

Or by hand:

```bash
# Terminal 1 — the compositor (a nested window opens; advertises e.g. wayland-1):
cd the-core && cargo run -- --winit

# Terminal 2 — the bar, pointed at the Core's socket. Two env vars are required
# for GTK4 clients nested under the Core (see "Client requirements" below):
WAYLAND_DISPLAY=wayland-1 GDK_BACKEND=wayland GSK_RENDERER=gl \
  LD_PRELOAD=/usr/lib/libgtk4-layer-shell.so.0 gjs -m the-bar/bar.js

# Terminal 3 — a test client (the bundled one, or any GTK4 app you have):
WAYLAND_DISPLAY=wayland-1 GDK_BACKEND=wayland GSK_RENDERER=gl gjs -m test-client.js
# e.g. also works: gnome-calculator, nautilus, foot, weston-terminal
```

### Client requirements (GTK4 nested under the Core)

- `GSK_RENDERER=gl` (or `cairo`) — GTK4's default Vulkan renderer crashes nested
  with `VK_ERROR_SURFACE_LOST_KHR`.
- `LD_PRELOAD=…/libgtk4-layer-shell.so.0` — gtk4-layer-shell must load before
  libwayland-client, or `LayerShell.is_supported()` is false (GJS can't control
  link order). The path varies by distro; the supervisor auto-detects it.

These are *client* requirements; the compositor itself is correct (it advertises
`zwlr_layer_shell_v1`).

## Verifying it works

```bash
# The compositor advertises layer-shell + the other globals:
WAYLAND_DISPLAY=wayland-1 cargo run --manifest-path the-core/Cargo.toml --example list-globals

# The Shell Bus (no UI needed):
busctl --user introspect org.theshell.Core /org/theshell/Workspaces
busctl --user call org.theshell.Core /org/theshell/Workspaces \
       org.theshell.Workspaces1 Activate u 2
busctl --user get-property org.theshell.Core /org/theshell/Workspaces \
       org.theshell.Workspaces1 ActiveWorkspace

# The bus contract, as a CI-friendly test (skips if no session bus):
cargo test --manifest-path the-core/Cargo.toml

# Crash isolation + late-join reconnect (criterion 7), scripted:
THESHELL_WAYLAND_DISPLAY=wayland-1 ./demo-crash-isolation.sh
```

## Acceptance criteria status (`../m0-plan.md` §4)

| # | Criterion | Status |
|---|---|---|
| 1 | Compositor boots & composites (winit) | ✅ |
| 2 | Real apps work (xdg-shell + input) | ✅ |
| 3 | External layer-shell bar, anchored, exclusive zone | ✅ |
| 4 | GJS + GTK4 + gtk4-layer-shell path works | ✅ |
| 5 | Bus read path (live `ActiveChanged` / `GetSnapshot`) | ✅ |
| 6 | Bus write path (`Activate` switches workspace) | ⚠️ bus mechanism ✅ (busctl/test); **bar button not clickable yet** — see Known gaps |
| 7 | Crash isolation + supervisor restart + late-join | ✅ |
| 8 | (stretch) hot-reload loop | ✅ |

> TTY/DRM backend (criterion 1's "on a TTY") is intentionally a later milestone
> (`m0-plan.md` §5/§10.4); all functional work is on the winit backend.

## Known gaps (surfaced by visual testing — next pass / M1)

- **Input is not routed to layer surfaces (real bug).** `src/input.rs`
  (`surface_under` + pointer/keyboard focus) only considers windows in the `Space`,
  not `layer_map_for_output`, so **the bar is not clickable**. The `Activate` write
  path is proven over D-Bus (`busctl`, the integration test), but you can't yet
  trigger it by clicking the bar's button. Fix: include layer surfaces in
  pointer/keyboard focus (as anvil does).
- **No interactive window move/resize** — grabs were intentionally dropped for M0;
  windows can't be dragged.
- **No resize reflow** — resizing the nested winit window doesn't re-lay-out apps.
- **No theming** (M0 non-goal §5); single output; fixed 4 workspaces.
