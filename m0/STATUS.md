# Workspace — Status

Living progress tracker: **what's actually shipped vs the roadmap.** Unlike the plan/spec
docs (`../m0-plan.md`, `../shell-specification.md`, `../gnome-rebuild-architecture.md`, which
are static design), this file is updated as features land.

Workspace is a **from-scratch, GNOME-faithful, component-isolated Rust/Smithay** desktop
shell — its own Wayland compositor (`the-core`) plus isolated GJS components (`the-bar`,
`the-wallpaper`, the launcher), not a libmutter fork. The milestone *names* below come from
the GNOME-rebuild roadmap; our implementation maps loosely (the M0 PoC already grew a real
panel, WM, and extension host).

Legend: ✅ done · 🟡 partial / in progress · ⬜ not started

## Roadmap

| # | Milestone | Status | Notes |
|---|-----------|--------|-------|
| **M0** | Bootstrap PoC — compositor + a drawn component + a real window | ✅ | `the-core` (Smithay, nested winit), GJS bar, Shell Bus subset, window mapping + tiling. PR #1. |
| **M1** | Panel + basic window management — a usable WM | ✅ | Top bar; tiling (BSP / rows / mixed / floating) + workspaces; mouse-driven mixed tiling; the config-driven **Bar primitive** with modes + the in-place editor. Shipped beyond the original scope. |
| **M2** | Extension API spine v0 + an indicator extension | ✅ | `the-bar` is a hot-reloadable disk-loaded GJS **extension host**; every bar item (clock, workspaces, settings gear) is an extension with a curated `ctx`. (#33) |
| **M3** | Overview state machine (HIDDEN / WINDOW_PICKER / APP_GRID) + dash | 🟡 | **WINDOW_PICKER + APP_GRID shipped**: theme-grey backdrop, the workspace scene shrunk to a rounded aspect-true tile, live workspace thumbnails (click to switch, DRAG windows between workspaces), bare-Super tap (double-tap → app grid), Esc, the full `Overview1` bus. APP_GRID = `the-grid` overlay (workspace strip + paginated apps). The dash (`reveal:overview`) still to come. |
| **M4** | App grid + app system (`.desktop`, favorites) | 🟡 | The **launcher** (keyboard list) + **the-grid**: a paginated GNOME-style app grid (native/Flatpak/Snap/AppImage via shared discovery), sort A–Z/newest/oldest/custom with drag-arrange + folders, drag-onto-workspace launch, opened from the `app-grid` bar button or double-Super. Favorites/dash still to come. |
| **M5** | Search controller + `SearchProvider2` | ⬜ | |
| **M6** | Dynamic workspaces + WorkspaceTracker | 🟡 | Fixed 4 workspaces today; dynamic + trailing-empty not done. |
| **M7** | Quick settings, notifications, OSDs | ⬜ | |
| **M8+** | Lock screen, polkit, screenshot, a11y, IME, greeter | ⬜ | The long tail. |

## Shipped components

**the-core** (Rust / Smithay compositor)
- ✅ Nested **winit** backend (the dev/nested path).
- 🟡 **DRM/TTY** backend staged in — display + libinput + VT-switch all work per VM logs. Session plumbing implemented (untested at a real DM login): `theshell-session.sh` auto-picks `--tty` on a bare TTY, the supervisor pins the socket name (`THESHELL_BIND_SOCKET`) and propagates the session env to D-Bus/systemd. Not daily-usable: no cursor, no linux-dmabuf, no shell chrome on the TTY render path yet.
- ✅ Tiling layouts (BSP / rows / mixed / floating), 4 workspaces, wlr-layer-shell, popup grab, re-tile when a bar's exclusive zone changes (#54).
- ✅ Reliability pass: graceful render path, off-thread bus emit, no-panic-on-reachable-paths doctrine.
- ✅ **Display configuration**: EDID monitor identity (`src/edid.rs`), per-monitor-set
  profiles persisted/restored across port swaps (`src/displays.rs` → `displays.json`),
  `Outputs1` bus API, in-place mode/orientation/position apply (`DrmCompositor::use_mode`,
  no output teardown), disable/enable, and **per-output mirroring** (scaled + letterboxed
  source clone on the DRM render path; mirror-all = every secondary mirroring the primary).
  Kernel-style connector names (`HDMI-A-1`, was `HDMIA-1`).

**the-bar** (GJS / GTK4 layer-shell)
- ✅ Extension host (#33); config-driven single **Bar** with modes — any edge, fill/dock/floating, size, exclusive (#51); hot-reload.
- ✅ Right-click **in-place editor** (edge / mode / thickness) (#53).
- ✅ `reveal` visibility axis (`always` / `autohide` / `dodge` / `overview`) — only `always` implemented; rest reserved (#55).
- ✅ Supervisor host-display fix (#52).

**the-wallpaper** (GJS / GTK4 layer-shell) — ✅ complete
- Per-monitor `layer:background`; dark/light variants (`theme:auto` follows the system).
- Scaling: Zoom / Fit / Stretch / Center / **Tile** (#56, #58).
- Single image **or** folder source: **slideshow** (crossfade) / **random** / static (#59).
- Settings UI: gear → Wallpaper… (theme, source, images/folders, rotation, interval, fade, scaling) (#57, #60).
- Crash-safe on bad config/folders; hot-reload throughout.

**the-settings** (GJS / GTK4)
- ✅ **Displays panel**: monitor layout canvas (drag-to-arrange with snapping), per-monitor
  resolution / refresh rate / orientation, enable/disable, primary, Join/Mirror modes
  **plus per-output "mirror of X"** (extend the desk while the projector clones the main
  monitor — the mirror is scaled + letterboxed). Apply with a 15 s keep/revert countdown.
  Backed by the Core's `org.theshell.Outputs1` (`GetState`/`Apply`/`Changed`); applied
  arrangements persist per **EDID-identified monitor set** in `displays.json` and are
  restored across port swaps (see `CONFIG.md`). Read-only when nested (winit).
- ✅ Appearance (theme picker) + Wallpaper panels (#57, #60, #104–#106).

**Infrastructure**
- ✅ Config-driven supervisor (`dev-supervisor.sh`) — setsid process groups, crash-loop backoff, ordered reap; supervises core + bar + wallpaper.
- ✅ Strict-JSON config (`config.json`) shared across GJS / Rust / bash; schema in `CONFIG.md`.
- ✅ Branch + PR + adversarial-review workflow (merge only at a clean review).

## Next up (priority order)

1. **Live in-place reconcile** for the bar — re-apply layer-shell to the live window instead of quit→restart, killing the editor's ~1s flicker (and the wallpaper-edit flash).
2. Editor exposes `layer` (background/top — already a config field).
3. **Item orientation** — vertical bars stack items but each renders left-to-right; pass `ctx.orientation` so widgets render vertically.
4. Implement the `reveal` modes: autohide (edge-hover) → dodge (smart-hide, needs window/fullscreen state from the-core) → overview.
5. Free-floating **background widgets** (desktop widgets: `layer:background` + free placement).
6. Multiple bars per screen + edge-meeting (ExtensionHost surfaces-map / instanceId refactor).
7. Drag handles for the bar editor.
8. **M3 overview** — the signature workflow; unlocks the dash (`reveal:overview`) and the shrink-to-rounded-tile render (honoring screen aspect ratio + the wallpaper mode).

_Tech debt:_ config-reading helpers (`resolveConfigPath` / `ensureUserConfig` / image scan) are duplicated across `the-bar/config.js`, `the-wallpaper/*.js` — fold into a shared shell-config module when it grows. The wallpaper tile path is HiDPI scale-unaware (the whole component is).
