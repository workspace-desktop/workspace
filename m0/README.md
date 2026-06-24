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

```bash
# Terminal 1 — the compositor (a nested window opens):
cd the-core && cargo run -- --winit

# Terminal 2 — the bar + a test app, pointed at the Core's socket (e.g. wayland-1):
WAYLAND_DISPLAY=wayland-1 GDK_BACKEND=wayland gjs -m the-bar/bar.js
WAYLAND_DISPLAY=wayland-1 foot
```

Or: `THESHELL_WAYLAND_DISPLAY=wayland-1 ./dev-supervisor.sh`

**Done when** the 7 (+1 stretch) acceptance criteria in `../m0-plan.md` §4 pass.
