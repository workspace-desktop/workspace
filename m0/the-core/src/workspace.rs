//! Minimal in-memory workspace model for M0.
//!
//! There is no dynamic-workspace policy (plan §5): a fixed set of
//! [`WORKSPACE_COUNT`] workspaces, exactly one active at a time. The active
//! workspace's windows live in [`TheCore::space`]; switching stashes the active
//! set and restores the target set, which is the observable effect behind
//! acceptance criterion 6.

use smithay::desktop::Window;
use smithay::input::pointer::MotionEvent;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER};

use crate::layout::{self, LayoutKind, LayoutSnapshot};
use crate::state::TheCore;

/// Default FIXED workspace count (plan §5's "a fixed set of, say, 4") — used
/// when the policy is `Fixed` with no persisted count.
pub const WORKSPACE_COUNT: usize = 4;

/// Workspace counting policy: GNOME-style dynamic (grow as used, exactly one
/// trailing empty, empties collapse when left) or a fixed count.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "policy", rename_all = "lowercase")]
#[derive(Default)]
pub enum WorkspacePolicy {
    #[default]
    Dynamic,
    Fixed { count: usize },
}


impl WorkspacePolicy {
    fn path() -> std::path::PathBuf {
        if let Ok(p) = std::env::var("THESHELL_WORKSPACES") {
            return p.into();
        }
        let base = std::env::var("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config")
            });
        base.join("theshell").join("workspaces.json")
    }

    /// Load the persisted policy; any problem (missing, malformed) = default.
    pub fn load() -> Self {
        std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// Persist (best-effort — a read-only config dir must not break the shell).
    pub fn save(&self) {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            if let Err(e) = std::fs::write(&path, json) {
                tracing::warn!(error = %e, "workspaces: could not persist policy");
            }
        }
    }
}

/// Whether an unfullscreen sends a window back from the workspace of its own.
/// Fullscreen and maximise share one home (a repeated request keeps the home it
/// has). It stays only when the window is still maximised and that maximise is
/// what made the home; a home fullscreen made goes away with fullscreen, even
/// for a window maximised in place before.
pub fn unfullscreen_leaves_home(still_maximized: bool, maximize_owns_home: bool) -> bool {
    !(still_maximized && maximize_owns_home)
}

/// Whether an unmaximise sends a window back from the workspace of its own: not
/// while it is still fullscreen, which then holds the home.
pub fn unmaximize_leaves_home(still_fullscreen: bool) -> bool {
    !still_fullscreen
}

impl TheCore {
    /// How many workspaces THIS output participates in, for the overview's strip.
    ///
    /// 0 means "no strip on this screen". Under `layout.workspacesOnlyOnPrimary` only
    /// the primary follows workspace switches, so a switcher on the others is a control
    /// that cannot do anything. Render and hit-testing must both ask this, or the strip
    /// disappears while its click targets stay behind.
    pub fn workspaces_for_output(&self, output: &smithay::output::Output) -> usize {
        if crate::state::layout_config().workspaces_only_on_primary
            && output.name() != self.layout_output_name()
        {
            return 0;
        }
        self.workspaces.len()
    }

    /// Should THIS output paint the workspace-switch slide right now?
    ///
    /// The slide is one piece of global state consumed by a per-output render loop, so
    /// without asking per output every screen animates a change that happened on one.
    /// Workspaces are global, so every output that follows them reads the same
    /// position; each converts it with its own axis and size.
    pub fn ws_slide_active_for(&self, output: &smithay::output::Output) -> bool {
        self.ws_slide
            .as_ref()
            .is_some_and(|s| s.shows_on(&output.name(), std::time::Instant::now()))
    }

    /// True while a slide exists. Both backends keep requesting frames while it
    /// does; the frame that finds it settled clears it ([`Self::ws_slide_tick`]) and
    /// paints the normal scene, after which the redraws stop.
    pub fn ws_slide_anim_active(&self) -> bool {
        self.ws_slide.is_some()
    }

    /// Drop a slide that has come to rest or sits under the overview. Called at the
    /// top of each output render, before the scene is chosen, so the settled frame
    /// is the normal 1:1 one.
    pub fn ws_slide_tick(&mut self) {
        let showing = self.overview.showing;
        if self
            .ws_slide
            .as_ref()
            .is_some_and(|s| s.should_clear(std::time::Instant::now(), showing))
        {
            self.ws_slide = None;
        }
    }

    /// Switch to workspace `requested` (wrapped into `0..WORKSPACE_COUNT`).
    ///
    /// Unmaps the active workspace's windows, restores the target's, mirrors the
    /// new active into the shared snapshot (so `GetSnapshot`/`ActiveWorkspace`
    /// read it), and emits `ActiveChanged`. No-op if already active.
    pub fn activate_workspace(&mut self, requested: u32) {
        // A live system modal (the-prompt) holds ALL input exclusively (S2): a
        // workspace switch re-maps windows and reassigns keyboard focus, which
        // would steal the keyboard from the password/consent prompt. Refuse while
        // one is up (covers the D-Bus path AND internal keybindings).
        if self.modal.as_ref().is_some_and(|s| s.alive()) {
            tracing::info!(
                requested,
                "workspace switch refused: a system modal is active"
            );
            return;
        }
        let target = (requested as usize).min(self.workspaces.len().saturating_sub(1));
        if target == self.active_workspace {
            return;
        }
        // Which screens this switch actually changes. Under
        // `layout.workspacesOnlyOnPrimary` only the primary swaps its windows; the
        // other monitors keep exactly what they had. Both the animation and the
        // layout hand-off below depend on this, so decide it once, up front.
        let only_primary = crate::state::layout_config().workspaces_only_on_primary;
        let primary = self.layout_output_name();

        // Arm or retarget the visual slide (desktop only: the overview recomposition
        // has its own presentation, and mixing the two scenes would double-animate).
        // A switch during a running slide carries on from its position and speed.
        // The row is captured before the dynamic-workspace cleanup below can drop
        // the workspace being left; the slide keeps that one as an empty gap.
        if let (Some(from), Some(to)) = (
            self.workspaces.get(self.active_workspace).map(|w| w.stable_id),
            self.workspaces.get(target).map(|w| w.stable_id),
        ) {
            crate::ws_slide::arm(
                &mut self.ws_slide,
                !self.overview.showing && !self.shared.reduced_animations(),
                self.workspaces.iter().map(|w| w.stable_id).collect(),
                from,
                to,
                std::time::Instant::now(),
                crate::ws_slide::slide_omega(),
                only_primary.then(|| primary.clone()),
            );
        } else {
            self.ws_slide = None;
        }

        // Cancel any in-flight pointer grab (interactive move/resize) so the
        // dragged window can't "follow" the pointer into the new workspace. An
        // in-flight OVERVIEW drag is abandoned too — its press-time hit and window
        // belong to the old workspace, and a later release must not act on them.
        self.cancel_pointer_grab();
        self.overview.drag = None;

        // Stash the current active workspace's windows with their locations into
        // its Workspace. The active workspace keeps its windows in `space`; an
        // inactive one keeps them in `stashed`.
        // `layout.workspacesOnlyOnPrimary`: a workspace switch changes the PRIMARY
        // screen only, and every other monitor keeps what is on it — the reference
        // monitor stays put while you flip through workspaces on the main one. Windows
        // on other screens are simply never stashed, so they stay mapped.
        //
        // Their LAYOUT has to travel with them. `Workspace.layouts` is keyed by
        // workspace FIRST and output second, so leaving it behind stranded the side
        // monitor's tree in the workspace we are leaving, while the workspace we enter
        // minted a fresh empty one for that screen (layout_mut creates on demand). The
        // windows were then owned by no live layout: they could not be gutter-resized
        // or drag-retiled, the next window opened there tiled full-screen on top of
        // them, and switching back re-tiled them from the old tree so they jumped.
        // Hand the entry over so the tree follows the windows it describes.
        if only_primary && target != self.active_workspace {
            let moving: Vec<String> = self.workspaces[self.active_workspace]
                .layouts
                .keys()
                .filter(|name| name.as_str() != primary)
                .cloned()
                .collect();
            for name in moving {
                let moved_kind = self.workspaces[self.active_workspace].kinds.remove(&name);
                if let Some(layout) = self.workspaces[self.active_workspace].layouts.remove(&name) {
                    // The ACTIVE side layout is the authoritative one: it tracks the
                    // windows currently mapped on that screen, which a switch never
                    // moves. Anything the target already held for that output describes
                    // windows that are not there, so it loses — but say so, because the
                    // only way to get one is an out-of-band write (Workspaces1.SetLayout
                    // against an inactive workspace) and silence would make that
                    // impossible to explain.
                    if self.workspaces[target].layouts.contains_key(&name) {
                        tracing::debug!(
                            output = %name,
                            from = self.active_workspace,
                            to = target,
                            "workspaces-only-on-primary: replacing the target's stale side layout"
                        );
                    }
                    // A layout without a recorded kind was built in the workspace's own.
                    let kind = moved_kind.unwrap_or(self.workspaces[self.active_workspace].kind);
                    self.workspaces[target].install_layout(&name, kind, layout);
                }
            }
        }
        let windows: Vec<Window> = self
            .space
            .elements()
            .filter(|w| !only_primary || self.output_name_for_window(w) == primary)
            .cloned()
            .collect();
        let current: Vec<(Window, Point<i32, Logical>)> = windows
            .into_iter()
            .map(|w| {
                let loc = self.space.element_location(&w).unwrap_or_default();
                (w, loc)
            })
            .collect();
        for (w, _) in &current {
            // Deactivate while stashed so a client that repaints off-screen does
            // not render itself focused (set_focus does not touch
            // xdg_toplevel.activated). Mirrors input.rs click-to-focus.
            w.set_activated(false);
            if let Some(t) = w.toplevel() {
                t.send_pending_configure();
            }
            self.space.unmap_elem(w);
        }
        self.workspaces[self.active_workspace].stashed = current;

        // Restore the target workspace's windows at their previous locations,
        // skipping any that died while stashed (belt-and-suspenders alongside
        // toplevel_destroyed reaping).
        let restore = std::mem::take(&mut self.workspaces[target].stashed);
        for (w, loc) in restore {
            if w.alive() {
                self.space.map_element(w, loc, false);
            }
        }

        // Let the target workspace's layout reflow on entry. Floating's arrange is
        // a no-op (clients own their geometry), so this is behaviour-neutral today;
        // tiling/rows modes re-flow here in later phases.
        self.active_workspace = target;
        self.arrange_all();

        // Activate the topmost restored window (space.elements() yields
        // back-to-front z-order, so the last element is on top) and give it
        // keyboard focus; configure the rest inactive. Mirrors input.rs
        // click-to-focus. When the target workspace is empty, `top` is None and
        // focus is set to None — preserving the old clear-on-empty behaviour.
        // Clone `top` + the focus surface up front so the &mut self in
        // keyboard.set_focus does not conflict with borrowing self.space.
        let top = self.space.elements().last().cloned();
        let serial = SERIAL_COUNTER.next_serial();
        for w in self.space.elements() {
            w.set_activated(Some(w) == top.as_ref());
            if let Some(t) = w.toplevel() {
                t.send_pending_configure();
            }
        }
        let focus = top
            .as_ref()
            .and_then(|w| w.toplevel())
            .map(|t| t.wl_surface().clone());
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, focus.clone(), serial);
        }
        // A keyboard-interactive layer (the app grid switching from its row, the
        // launcher) keeps the keyboard through the switch: typing must not land in
        // the window that just came up behind it. The window takes over when the
        // layer goes (refresh_layer_keyboard_focus). A switch from inside the
        // overview makes that window the one to restore, also when the workspace
        // the grid opened on had none.
        if self.focused_layer.is_some() {
            if self.overview.showing {
                self.focus_before_layer = focus;
            }
            self.refresh_layer_keyboard_focus();
        }

        // The pointer may now be over a different surface (windows moved/hid);
        // re-evaluate at the current cursor so a stationary cursor's next
        // click/scroll doesn't land on the pre-switch surface.
        self.refresh_pointer_focus();

        // The visible window set changed (stash swapped) without any client
        // commit: schedule a repaint under the on-demand redraw scheme.
        self.queue_redraw();

        self.shared.set_active(target as u32);
        tracing::info!(active = target, "workspace activated");

        // Hand the emit to the dedicated bus-emit thread (non-blocking) instead of
        // emitting here: zbus's emit blocks, and this runs on the calloop thread.
        if let Some(tx) = &self.bus_signal_tx {
            if let Err(e) = tx.send(crate::bus::BusSignal::ActiveChanged(target as u32)) {
                tracing::warn!(error = %e, "bus-emit thread gone; dropped ActiveChanged");
            }
        }

        // Windows changed workspaces (and focus likely moved) — refresh Windows1.
        self.refresh_windows_snapshot();
        // Leaving an empty dynamic workspace collapses it (GNOME).
        self.ensure_workspace_invariant();
    }

    /// Swap workspace `idx`'s layout to `kind`, re-absorbing its existing windows.
    /// The live D-Bus hook behind `Workspaces1.SetLayout`.
    ///
    /// Snapshot windows -> [`build`](crate::layout::build) the new layout ->
    /// re-absorb -> arrange. Works whether the workspace is active (its windows
    /// live in [`TheCore::space`]) or inactive (its windows are in
    /// [`Workspace::stashed`](crate::layout::Workspace::stashed)):
    ///
    /// - **Inactive**: snapshot from the stash directly (the old layout can't read
    ///   them — they're in no `Space`), build, install. The next
    ///   [`activate_workspace`](Self::activate_workspace) already arranges on
    ///   entry, so no immediate arrange is needed.
    /// - **Active**: snapshot via the live layout (it reads `space`), build,
    ///   install, then arrange immediately so the change is visible.
    ///
    /// NOTE: switching layouts re-absorbs windows at their *current* positions;
    /// it does not yet remember/restore per-window floating geometry, size, or
    /// `Placement` across mode swaps (so `tiled -> floating` leaves windows where
    /// they were tiled). Faithful float/tile position+size+placement memory needs
    /// continuous tracking (updating on every move, not just at switch time) and
    /// lands with Phase 5 / Mixed mode, where toggling a single window between
    /// tiled and floating is a first-class interaction.
    ///
    /// Out-of-range `idx` is ignored (no panic on a stray bus call).
    /// Push the per-workspace mode list to the bus (property + signal) — call
    /// after anything that changes a workspace's kind or the workspace set.
    pub fn publish_layouts(&self) {
        let modes: Vec<String> = self
            .workspaces
            .iter()
            .map(|w| w.kind.mode_str().to_string())
            .collect();
        self.shared.set_layouts(modes.clone());
        if let Some(tx) = &self.bus_signal_tx {
            let json = serde_json::to_string(&modes).unwrap_or_else(|_| "[]".into());
            let _ = tx.send(crate::bus::BusSignal::LayoutsChanged(json));
        }
    }

    pub fn set_workspace_layout(&mut self, idx: usize, kind: LayoutKind) {
        if idx >= self.workspaces.len() {
            tracing::warn!(idx, "SetLayout: workspace index out of range");
            return;
        }
        // NOT set yet. `Workspace::layout_mut` mints a missing layout on demand using
        // the workspace's current kind, and the snapshot loop below calls it: setting the
        // new kind first meant an output that had no layout got one built in the NEW kind
        // and was then snapshotted empty, losing whatever was on that screen. Assign it
        // after the rebuild, so a lazily created layout is minted in the OLD kind and its
        // snapshot carries real windows.
        if idx == self.active_workspace {
            // Cancel any in-flight grab first: rebuilding + arranging the active
            // layout while a MoveSurfaceGrab is live would let the grab keep
            // map_element'ing the window out of its newly-assigned tile.
            self.cancel_pointer_grab();
            // Snapshot the live layout (reads self.space), then build + install +
            // arrange. with_layout takes the boxed layout out and restores it, so
            // we capture the snapshot inside it and swap the box afterwards.
            // One rebuild per output, and the windows MUST be split between them.
            //
            // `Floating::snapshot` returns the whole compositor Space, and it cannot do
            // otherwise: Floating has no model of its own (the Space is the model) and
            // `Layout::snapshot` is handed `&mut self.space` whole. Feeding that list to
            // every output built a tree containing every window on every screen, and the
            // arrange that follows then map_element'd each window once per output, so
            // they all ended up piled on whichever output happened to run last, each
            // carrying two or three conflicting configures. Tiled and Mixed scope their
            // own snapshots, so this only bit a workspace that was Floating at the time,
            // which is the default mode and what Super+T switches away from.
            //
            // Partition by window centre, the same ownership rule used by
            // `output_name_for_window` and by the inactive branch below, and de-duplicate
            // so one window lands in exactly one tree.
            let outputs: Vec<String> = self.layout_outputs().iter().map(|o| o.name()).collect();
            let mut all: Vec<_> = Vec::new();
            for name in &outputs {
                let snap =
                    self.with_layout_on(name, |layout, space, _area| layout.snapshot(space));
                all.extend(snap.items);
            }
            let owners: Vec<(String, Rectangle<i32, Logical>)> = outputs
                .iter()
                .filter_map(|n| {
                    self.space
                        .outputs()
                        .find(|o| o.name() == *n)
                        .and_then(|o| self.space.output_geometry(o))
                        .map(|g| (n.clone(), g))
                })
                .collect();
            let mut per_output = layout::partition_by_output(all, &outputs, |centre| {
                owners
                    .iter()
                    .find(|(_, g)| {
                        g.contains((centre.x as i32, centre.y as i32))
                    })
                    .map(|(n, _)| n.clone())
                    .unwrap_or_default()
            });
            // Cleared before inserting, as the inactive branch below already does. An
            // output that has gone since the last rebuild is not in `outputs`, so its
            // layout would survive here and go on tracking windows — windows that
            // partition_by_output has already handed to a screen that still exists. Two
            // layouts claiming the same window is how one of them silently stops
            // arranging it.
            self.workspaces[idx].clear_layouts();
            for name in outputs {
                let items = per_output.remove(&name).unwrap_or_default();
                let out_area = self.work_area_for(&name);
                let screen_kind = self.kind_for_output(kind, &name);
                self.workspaces[idx].install_layout(
                    &name,
                    screen_kind,
                    layout::build(screen_kind, LayoutSnapshot { items }, out_area),
                );
            }
            // The kind goes in before the arrange: `arrange_all` runs the per-screen
            // refresh, which compares each screen's layout with the kind the
            // workspace asks for. With the old kind still in place it rebuilt the
            // main screen straight back, and the config watch redid the switch
            // later from a snapshot in which every window floated.
            self.workspaces[idx].kind = kind;
            self.arrange_all();
            self.queue_redraw();
            // Tiles moved under a possibly-stationary cursor — refresh focus.
            self.refresh_pointer_focus();
        } else {
            // Inactive: windows are stashed (in no Space). Build the snapshot from
            // the stash + each window's per-window WinId.
            let items: Vec<_> = self.workspaces[idx]
                .stashed
                .iter()
                .filter_map(|(w, loc)| {
                    let st = layout::window_state(w)?;
                    let geo = Rectangle::new(*loc, w.geometry().size);
                    let centre = smithay::utils::Point::<f64, smithay::utils::Logical>::from((
                        (loc.x + geo.size.w / 2) as f64,
                        (loc.y + geo.size.h / 2) as f64,
                    ));
                    Some(((st.id, geo, st.placement), centre))
                })
                .collect();
            // Split the stash by the screen each window was last on, so every output
            // gets a layout that tracks its own windows.
            let mut per_output: std::collections::BTreeMap<String, Vec<_>> =
                std::collections::BTreeMap::new();
            for (item, centre) in items {
                per_output
                    .entry(self.output_name_at(centre))
                    .or_default()
                    .push(item);
            }
            let outputs: Vec<String> =
                self.layout_outputs().iter().map(|o| o.name()).collect();
            self.workspaces[idx].clear_layouts();
            for name in outputs {
                let items = per_output.remove(&name).unwrap_or_default();
                let out_area = self.work_area_for(&name);
                let screen_kind = self.kind_for_output(kind, &name);
                self.workspaces[idx].install_layout(
                    &name,
                    screen_kind,
                    layout::build(screen_kind, LayoutSnapshot { items }, out_area),
                );
            }
            // No arrange now: activate_workspace arranges the target on entry.
        }

        self.workspaces[idx].kind = kind;
        tracing::info!(idx, mode = ?self.workspaces[idx].kind, "layout set");
        self.publish_layouts();
    }

    /// SET the active workspace's layout mode directly (Super+T = Tiled, Super+M =
    /// Mixed, Super+G = Floating). Idempotent: a no-op when already in that mode, so
    /// re-pressing the key never rebuilds or disturbs the existing layout — unlike a
    /// toggle, pressing the same key twice keeps you there.
    pub fn set_active_mode(&mut self, kind: LayoutKind) {
        let name = self.workspaces[self.active_workspace].kind.mode_str();
        let already = match kind {
            LayoutKind::Tiled => name == "tiled",
            LayoutKind::Mixed(_) => name == "mixed",
            LayoutKind::Floating => name == "floating",
            // Other tiled-family kinds (Rows/Monocle/…) aren't key-bound; (re)build.
            _ => false,
        };
        if already {
            return;
        }
        self.set_workspace_layout(self.active_workspace, kind);
    }

    /// Toggle the keyboard-focused window between tiled and floating (Mixed mode).
    /// Bound to `Super+F`. A no-op in single-mode layouts (their `toggle_float` is a
    /// no-op) and when nothing is focused.
    pub fn toggle_focused_window_float(&mut self) {
        let keyboard = self.seat.get_keyboard().unwrap();
        let Some(surface) = keyboard.current_focus() else {
            return;
        };
        let Some(window) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &surface))
            .cloned()
        else {
            return;
        };
        // Cancel any in-flight drag first: a live DragTileGrab/MoveSurfaceGrab would
        // keep acting on the window's OLD role (re-tiling a just-floated window, or
        // re-mapping a just-tiled one), same as set_workspace_layout does.
        self.cancel_pointer_grab();
        let out = self.output_name_for_window(&window);
        self.with_layout_on(&out, |layout, space, area| {
            layout.toggle_float(space, area, &window)
        });
        self.arrange_all();
        // Keep force_float consistent with this manual per-window choice: a window the
        // user just tiled is no longer force-floating (even if its app is pinned), so
        // the (frozen, now is_user_decided) flag matches reality.
        let pinned =
            layout::app_id_of(&window).is_some_and(|id| self.always_float_apps.contains(&id));
        let out = self.output_name_for_window(&window);
        let floats_now = layout::window_state(&window).is_some_and(|s| {
            self.workspaces[self.active_workspace]
                .layout(&out)
                .is_some_and(|l| l.floats(s.id))
        });
        layout::set_force_float(&window, floats_now && pinned);
        // Raise the just-toggled (still-focused) window to the top. arrange re-raises
        // all floats, so without this a freshly-floated window could sit under an
        // older overlapping float and be hidden.
        self.space.raise_element(&window, true);
        self.queue_redraw();
        self.refresh_pointer_focus();
    }

    /// Toggle the focused window's APP between always-float and normal (per-app
    /// permanent float). Bound to `Super+Shift+F`. Records the `app_id` globally so
    /// future windows of that app auto-float, and flips every currently-mapped window
    /// of that app on the ACTIVE workspace to match right now.
    ///
    /// Scope (v1): the immediate flip covers the active workspace + all future windows
    /// (via the app_id set). Windows of the app already mapped on OTHER (stashed)
    /// workspaces aren't retroactively re-floated — re-pin there, or rely on it for the
    /// app's next-opened window. Cross-workspace retro-flip is a follow-up.
    pub fn toggle_focused_app_always_float(&mut self) {
        let keyboard = self.seat.get_keyboard().unwrap();
        let Some(surface) = keyboard.current_focus() else {
            return;
        };
        let Some(focused) = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &surface))
            .cloned()
        else {
            return;
        };
        let Some(app_id) = layout::app_id_of(&focused).filter(|id| !id.is_empty()) else {
            return;
        };
        // Toggle membership; `now_float` is the new pin state for this app.
        let now_float = if self.always_float_apps.remove(&app_id) {
            false
        } else {
            self.always_float_apps.insert(app_id.clone());
            true
        };
        self.cancel_pointer_grab();
        let matching: Vec<Window> = self
            .space
            .elements()
            .filter(|w| layout::app_id_of(w).as_deref() == Some(app_id.as_str()))
            .cloned()
            .collect();
        let mut floated = Vec::new();
        for w in &matching {
            layout::set_force_float(w, now_float);
            let Some(id) = layout::window_state(w).map(|s| s.id) else {
                continue;
            };
            // Target = what the layout WANTS now that force_float changed. On unpin this
            // is should_float, so a dialog / fixed-size window stays floating instead of
            // being wrongly tiled; on pin it's true.
            let out = self.output_name_for_window(w);
            let ws = &self.workspaces[self.active_workspace];
            let desired = ws.layout(&out).is_some_and(|l| l.wants_float(w));
            let floats = ws.layout(&out).is_some_and(|l| l.floats(id));
            if floats != desired {
                self.with_layout_on(&out, |layout, space, area| {
                    layout.toggle_float(space, area, w)
                });
                if desired {
                    floated.push(w.clone());
                }
            }
        }
        self.arrange_all();
        // Newly-floated windows (and the focused one) go on top so they aren't hidden
        // under older floats — arrange preserves existing float z-order otherwise.
        for w in &floated {
            self.space.raise_element(w, false);
        }
        self.space.raise_element(&focused, true);
        self.queue_redraw();
        self.refresh_pointer_focus();
    }

    /// Apply a gutter drag to the active layout: nudge the split ratio, then
    /// re-arrange so the change is visible. Driven by [`GutterResizeGrab`]; routes
    /// through [`Layout::resize_gutter`] so the engine stays authoritative.
    ///
    /// [`GutterResizeGrab`]: crate::grabs::GutterResizeGrab
    /// [`Layout::resize_gutter`]: crate::layout::Layout::resize_gutter
    pub fn resize_active_gutter(
        &mut self,
        gutter: &layout::Gutter,
        output: &str,
        delta_fraction: f32,
    ) {
        // The gutter belongs to one screen's layout: the one the drag STARTED on,
        // carried by the grab. Resolving it from the gutter's rect on every motion
        // fell back to the primary screen once the drag's screen was unplugged, and
        // node ids are per tree — the delta then resized an unrelated split there.
        // Teardown cancels the grab too; this is the guard for the motion that
        // races it.
        if !self.space.outputs().any(|o| o.name() == output) {
            return;
        }
        // Coalesced: the motion accumulates and one arrange runs per frame (a 16 ms
        // timer), instead of an arrange_all — every screen, every tile — per pointer
        // event. One grab at a time, so a pending entry is always this gutter's.
        // (A new drag starting inside the previous one's flush window applies the
        // old delta first rather than crediting it to the new gutter.)
        // A different gutter, or a REVERSAL: motion the other way is applied first,
        // not summed. Summing would lose it at the layout's clamp — a -0.2 that the
        // bound cut to -0.1, followed by +0.2, nets to zero and leaves the gutter
        // pinned instead of moving it back (review).
        if self.gutter_pending.as_ref().is_some_and(|(g, _, pending)| {
            g.node != gutter.node
                || g.boundary != gutter.boundary
                || (*pending != 0.0 && pending.signum() != delta_fraction.signum())
        }) {
            self.flush_gutter_resize();
        }
        match self.gutter_pending.as_mut() {
            Some((_, _, pending)) => *pending += delta_fraction,
            None => self.gutter_pending = Some((*gutter, output.to_string(), delta_fraction)),
        }
        if !self.gutter_flush_armed {
            let flush = Timer::from_duration(std::time::Duration::from_millis(16));
            match self.loop_handle.insert_source(flush, |_, _, data| {
                data.state.flush_gutter_resize();
                TimeoutAction::Drop
            }) {
                Ok(_) => self.gutter_flush_armed = true,
                Err(_) => self.flush_gutter_resize(), // no timer: apply now, as before
            }
        }
    }

    /// Apply the gutter motion accumulated since the last frame (see
    /// [`Self::resize_active_gutter`]). A screen that went away meanwhile drops it.
    pub fn flush_gutter_resize(&mut self) {
        self.gutter_flush_armed = false;
        let Some((gutter, output, delta)) = self.gutter_pending.take() else {
            return;
        };
        if delta == 0.0 || !self.space.outputs().any(|o| o.name() == output) {
            return;
        }
        self.with_layout_on(&output, |layout, _space, _area| {
            layout.resize_gutter(&gutter, delta)
        });
        self.arrange_all();
        self.queue_redraw();
    }

    /// Finish a tiled-window drag at `pos`: apply the drop (re-tile / swap, or
    /// nothing for a snap-back), then re-arrange so the window lands in its tile.
    /// Driven by [`DragTileGrab::unset`](crate::grabs::DragTileGrab) so it runs on
    /// both a normal drop and a cancelled drag (e.g. a workspace switch mid-drag) —
    /// the window is never left floated.
    ///
    /// The grab restores the window to its pre-drag `Space` position before calling
    /// this, so a no-op snap-back is already correct even though `arrange`'s diff
    /// would skip an unchanged tile; a real re-tile changes the geometry and
    /// `arrange` re-maps it. (No layout-specific cache hook required.)
    ///
    /// Deliberately does NOT refresh pointer focus: it's invoked from inside the
    /// grab's teardown, where a synthetic `pointer.motion` would re-enter the (still
    /// being torn down) grab's `motion` and re-float the window. The caller refreshes
    /// focus after the grab is fully gone.
    pub fn end_drag_tile(&mut self, window: &Window, pos: Point<f64, Logical>) {
        // The drop decides the screen. A cross-monitor drop HANDS THE WINDOW OVER: the
        // source layout forgets it, the target adopts it as a tile.
        //
        // This used to bail out early and `toggle_float` instead, on the single-output
        // assumption that only one screen had a layout at all, so a drop anywhere else
        // could only be "float it under the cursor". With a layout per output that
        // branch floated the window on the TARGET's layout — which does not track it,
        // so it was a no-op: the source kept tiling the window, the source never
        // reflowed, and the next arrange snapped the window back to where it came from
        // (user report: preview shows on the other screen, drop does nothing).
        let out = self.output_name_at(pos);
        if !self.hand_window_to_output(window, &out) {
            self.with_layout_on(&out, |layout, space, area| {
                layout.drag_end(space, area, window, pos)
            });
        }
        // The window's COMMITTED size is still the pre-drop one — for a drag-restored
        // maximised window, the maximised size the client has not shed yet — so its
        // centre may still lie on the screen it came from, and `arrange_all`'s
        // `reconcile_window_outputs` would read that stale centre and hand the window
        // straight back (review: a 2560-wide browser dropped on a 1080-wide portrait
        // screen bounced to the primary). The hand-over above set `reconcile_exempt`
        // for exactly this; a same-screen drop needs none.
        self.arrange_all();
        self.queue_redraw();
        // Tiles moved under a possibly-stationary cursor, but we're inside the grab's
        // pointer dispatch — defer the focus refresh to after it returns.
        self.needs_pointer_refresh = true;
    }

    /// Move ONE window to workspace `target` (the overview drag's drop action; the
    /// future Windows1.MoveToWorkspace shares it). Handles every pairing of
    /// active/stashed source and target; a same-workspace drop is a no-op. The window
    /// keeps its current location. The overview stays as-is (the caller decides).
    pub fn move_window_to_workspace(&mut self, window: &Window, target: usize) {
        if target >= self.workspaces.len() {
            // Both callers pre-validate (drag via hit(), the bus via workspaces.len());
            // a silent wrap would land the window somewhere unexpected if that ever
            // regresses — fail loudly instead.
            tracing::warn!(target, "move_window_to_workspace: workspace out of range");
            return;
        }
        if !window.alive() {
            return;
        }

        // Where does it live now? (One pass: workspace + stash index together.)
        // A minimised window is on no workspace's stash; moving it is re-pointing
        // where it will be restored (review). Nothing to map or unmap.
        if let Some(m) = self.minimized.iter_mut().find(|m| &m.window == window) {
            m.workspace_id = self.workspaces[target].stable_id;
            self.refresh_windows_snapshot();
            return;
        }
        let in_active = self.space.elements().any(|w| w == window);
        let stash_pos = if in_active {
            None
        } else {
            self.workspaces.iter().enumerate().find_map(|(i, ws)| {
                ws.stashed
                    .iter()
                    .position(|(w, _)| w == window)
                    .map(|j| (i, j))
            })
        };
        let from = if in_active {
            self.active_workspace
        } else {
            match stash_pos {
                Some((i, _)) => i,
                None => return, // unknown window (died mid-drag)
            }
        };
        if from == target {
            return;
        }

        self.cancel_pointer_grab();

        // If the departing window holds keyboard focus, it must not keep it while
        // hidden — typing would land on an invisible surface.
        let had_focus = in_active
            && self.seat.get_keyboard().and_then(|k| k.current_focus())
                == window.toplevel().map(|t| t.wl_surface().clone());

        // Detach from the source…
        let loc = if in_active {
            let loc = self.space.element_location(window).unwrap_or_default();
            self.forget_window_everywhere(window);
            self.space.unmap_elem(window);
            self.arrange_all();
            loc
        } else {
            let (i, j) = stash_pos.expect("checked above");
            let (w, loc) = self.workspaces[i].stashed.remove(j);
            for layout in self.workspaces[i].layouts.values_mut() {
                layout.forget(&w);
            }
            loc
        };

        // …attach to the target.
        if target == self.active_workspace {
            self.space.map_element(window.clone(), loc, false);
            // map_new ADOPTS the window into the layout (a bare arrange only lays out
            // windows the layout already tracks — the moved one would float unmanaged).
            // Adopt by the location it was just mapped at, NOT by pointer or focus: this
            // window already has a home and re-homing it would move it out from under
            // the user.
            let (out, at) = self.layout_target_at(window, loc);
            self.with_layout_in(&out, at, |layout, space, area| {
                layout.map_new(space, area, window.clone())
            });
            // A new layout may want to centre it once it settles (autofloat gate).
            self.layout_epoch = self.layout_epoch.wrapping_add(1);
        } else {
            self.workspaces[target].stashed.push((window.clone(), loc));
            // Deactivate while stashed, mirroring activate_workspace's stash path.
            window.set_activated(false);
            if let Some(t) = window.toplevel() {
                t.send_pending_configure();
            }
            // Rebuild the target's layout from its stash so it TRACKS the newcomer on
            // its next activation (the same snapshot+build path SetLayout uses for
            // inactive workspaces). Costs that workspace's transient layout state
            // (split ratios) — correctness over split memory, for now.
            // `kind` is kept in lockstep with the layouts, so there is no longer a
            // name round-trip that could fail to parse.
            let kind = self.workspaces[target].kind;
            self.set_workspace_layout(target, kind);
        }

        // Re-anchor keyboard focus if the moved window had it: the new top window on
        // the ACTIVE workspace (or nothing), mirroring a workspace switch.
        if had_focus {
            let top = self.space.elements().last().cloned();
            let serial = SERIAL_COUNTER.next_serial();
            for w in self.space.elements() {
                w.set_activated(Some(w) == top.as_ref());
                if let Some(t) = w.toplevel() {
                    t.send_pending_configure();
                }
            }
            if let Some(keyboard) = self.seat.get_keyboard() {
                let focus = top
                    .as_ref()
                    .and_then(|w| w.toplevel())
                    .map(|t| t.wl_surface().clone());
                keyboard.set_focus(self, focus, serial);
            }
        }

        self.queue_redraw();
        self.refresh_pointer_focus();
        self.refresh_windows_snapshot();
        tracing::info!(from, target, "window moved between workspaces");
    }

    /// Cancel any in-flight interactive pointer grab (move/resize). `unset_grab`
    /// runs the grab's `unset` (which finishes a resize cleanly) and clears pointer
    /// focus. `get_pointer()` returns a cheap `Arc`-backed clone, so holding it
    /// across `unset_grab(self, ..)` doesn't conflict with the `&mut self` borrow.
    pub(crate) fn cancel_pointer_grab(&mut self) {
        // A gutter drag's motion still waiting for its frame goes with the grab:
        // applied after a workspace switch or a layout replacement, it would land
        // on the NEW active layout, where its per-tree node id names some other split.
        self.gutter_pending = None;
        // A POPUP grab must be unwound, never merely dropped. smithay's
        // `PopupPointerGrab::unset` tears down only the KEYBOARD grab, so unsetting the
        // pointer grab underneath an open menu leaves that popup alive and still
        // recorded as topmost on the seat-wide grab stack, with no pointer grab left
        // that could ever dismiss it. The next `xdg_popup.grab` from ANY client whose
        // parent is not that orphan is then killed with `not_the_topmost_popup` — which
        // is how an open bar menu came to execute the wallpaper on right-click, three
        // times in a row, each time to a freshly restarted process.
        self.dismiss_popup_grab();
        if let Some(pointer) = self.seat.get_pointer() {
            if pointer.is_grabbed() {
                let serial = SERIAL_COUNTER.next_serial();
                let time = self.start_time.elapsed().as_millis() as u32;
                pointer.unset_grab(self, serial, time);
            }
        }
    }

    /// Unwind the seat's popup grab, if one is installed.
    ///
    /// `ungrab` is the only call that BOTH sends `xdg_popup.popup_done` down the chain
    /// and drains smithay's seat-wide `active_grabs`. Dropping the pointer grab does
    /// neither. Safe to call unconditionally; an already-ended grab is dropped quietly.
    pub(crate) fn dismiss_popup_grab(&mut self) {
        let Some(mut grab) = self.popup_grab.take() else {
            return;
        };
        if grab.has_ended() {
            return;
        }
        // TAKEN from `self` before ungrabbing: `ungrab` re-enters the compositor (it
        // sends popup_done and moves keyboard focus), and the field must already be
        // empty if that re-entry reaches this function again.
        let _ = grab.ungrab(smithay::desktop::PopupUngrabStrategy::All);
    }

    /// Re-evaluate what surface the pointer is over at its current location and
    /// deliver a synthetic motion, so a stationary cursor's focus stays correct
    /// after windows move/hide (workspace switch, layout change).
    pub(crate) fn refresh_pointer_focus(&mut self) {
        // A screen frozen after a GPU loss shows windows as they were. A focus
        // change now, say onto a window mapped since, would retarget a drag
        // the user holds to a window they can't see. Wait for new pixels.
        if crate::udev::frozen_now(self) {
            self.pointer_refresh_due = true;
            return;
        }
        if let Some(pointer) = self.seat.get_pointer() {
            let location = pointer.current_location();
            let under = self.pointer_surface_under(location);
            let time = self.start_time.elapsed().as_millis() as u32;
            pointer.motion(
                self,
                under,
                &MotionEvent {
                    location,
                    serial: SERIAL_COUNTER.next_serial(),
                    time,
                },
            );
            pointer.frame(self);
        }
    }

    /// A GPU loss froze the screens. Release held repeating keys (see
    /// `release_held_keys`) and hold the keyboard with a [`FreezeGrab`], so
    /// no focus change, say onto a window mapped meanwhile, happens while the
    /// user cannot see it. A focus change also tells the new client which
    /// keys are down.
    pub(crate) fn start_input_freeze(&mut self) {
        self.release_held_keys();
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if !self.freeze_grab {
            // An open menu holds the keyboard with its own grab, and Smithay
            // has no way to hand that grab back after this one. Close the
            // menu, as a system modal taking the seat does.
            self.dismiss_popup_grab();
            self.focus_after_freeze = None;
            self.freeze_grab = true;
            let start = smithay::input::keyboard::GrabStartData { focus: keyboard.current_focus() };
            keyboard.set_grab(self, FreezeGrab { start }, SERIAL_COUNTER.next_serial());
        }
    }

    /// The screens show new pixels again: release the keyboard and apply the
    /// last focus change asked for meanwhile.
    pub(crate) fn end_input_freeze(&mut self) {
        if crate::udev::frozen_now(self) {
            return;
        }
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        // A system modal opened during the freeze replaces FreezeGrab and owns
        // focus, but the modifier update below is still owed.
        if self.freeze_grab {
            // Keys must not go to a window the rebuilt renderer cannot draw:
            // the user would type into something they can't see. They click
            // a window to focus one again.
            let target = self.focus_after_freeze.clone().unwrap_or_else(|| keyboard.current_focus());
            let drawable = target.is_none_or(|surface| crate::udev::surface_drawable(self, &surface));
            // The check lost a context again: the freeze holds until that
            // GPU rebuilds.
            if crate::udev::frozen_now(self) {
                return;
            }
            keyboard.unset_grab(self);
            self.freeze_grab = false;
            let asked = self.focus_after_freeze.take();
            if !drawable {
                keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
            } else if let Some(focus) = asked {
                keyboard.set_focus(self, focus, SERIAL_COUNTER.next_serial());
            }
        }
        // Smithay updates its modifier state before the input filter runs, so
        // a Shift or Caps Lock press swallowed during the freeze changed it
        // without telling the client. Send the focused client the current
        // state, or it types unshifted text while Shift is still held.
        if let Some(surface) = keyboard.current_focus() {
            let seat = self.seat.clone();
            let mods = keyboard.modifier_state();
            smithay::input::keyboard::KeyboardTarget::modifiers(&surface, &seat, self, mods, SERIAL_COUNTER.next_serial());
        }
    }

    /// A GPU loss froze the screens: send the focused client a release for
    /// every held key that repeats, so client-side key repeat stops while
    /// rebuilds block this thread. The physical release still goes out later:
    /// a client that got this one sees a second release, which it ignores,
    /// and a client focused since then gets the release it needs. Modifiers
    /// do not repeat and are left alone.
    pub(crate) fn release_held_keys(&mut self) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let held = keyboard.pressed_keys();
        let repeating: Vec<_> = keyboard.with_xkb_state(self, |ctx| {
            let Ok(xkb) = ctx.xkb().lock() else {
                return Vec::new();
            };
            // SAFETY: the keymap is only read.
            let keymap = unsafe { xkb.keymap() };
            held.iter().copied().filter(|key| keymap.key_repeats(*key)).collect()
        });
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.start_time.elapsed().as_millis() as u32;
        for key in repeating {
            keyboard.input_forward(self, key, smithay::backend::input::KeyState::Released, serial, time, false);
        }
    }

    /// Run the pointer update held back while a screen was frozen: clamp it
    /// to the outputs, which may have changed meanwhile, and re-resolve what
    /// is under it.
    pub(crate) fn resume_pointer_after_freeze(&mut self) {
        if !self.pointer_refresh_due || crate::udev::frozen_now(self) {
            return;
        }
        self.pointer_refresh_due = false;
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let pos = pointer.current_location();
        let location = self.clamp_to_outputs(pos);
        let under = self.pointer_surface_under(location);
        let time = self.start_time.elapsed().as_millis() as u32;
        pointer.motion(self, under, &MotionEvent { location, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(self);
        if location != pos {
            self.screencopy_cursor_moved(pos, location);
            self.queue_redraw();
        }
    }

    /// Remove a destroyed toplevel's window from the active space and from every
    /// inactive-workspace stash, matched by its surface.
    pub fn remove_window(&mut self, surface: &WlSurface) {
        // The window's last picture shrinks away, when it was on screen: a window
        // closed on another workspace has no picture worth showing here.
        let mapped = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .cloned();
        if let Some(id) = mapped.as_ref().and_then(|w| crate::layout::window_state(w).map(|s| s.id)) {
            let animate = self.window_animations();
            self.polish.note_closed(id, animate);
            if animate {
                self.queue_redraw();
            }
        }
        // Cancel the in-flight pointer grab ONLY when it holds THIS window: grab
        // teardown re-maps its window into the authoritative Space
        // (DragTileGrab::unset), which would resurrect a dead window into
        // focus/hit-test/render paths. The grab's press focus is the dragged
        // window's surface, so an exact match identifies it; an unrelated
        // window's death must not cancel the user's live drag elsewhere. (A grab
        // rooted on a SUBSURFACE of the dying window misses this match — the
        // grabs' own alive() guards then end it on the next event instead.)
        let grab_holds_window = self
            .seat
            .get_pointer()
            .and_then(|p| p.grab_start_data())
            .and_then(|sd| sd.focus)
            .is_some_and(|(focus, _)| focus == *surface);
        if grab_holds_window {
            self.cancel_pointer_grab();
        }
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .cloned();
        if let Some(window) = window {
            // Let the active layout forget it (Floating: no-op), then unmap from the
            // authoritative Space, then re-arrange so the survivors fill the freed
            // space (tiled reflow; Floating's arrange is a no-op).
            self.forget_window_everywhere(&window);
            self.space.unmap_elem(&window);
            self.arrange_all();
            self.queue_redraw();
        }
        // A minimised window is in neither the Space nor a stash; every caller of
        // this reaper must drop its record too, or closes would grow the list
        // forever (CodeRabbit). toplevel_destroyed also clears its fullscreen origin.
        self.minimized.retain(|m| {
            !m.window
                .toplevel()
                .is_some_and(|t| t.wl_surface() == surface)
        });
        // Reap from every inactive workspace's stash too (Space::refresh only reaps
        // the active space — M0.6 stashed-window reaping). Each reaped window is
        // forgotten by ITS workspace's layout first, so a non-floating layout
        // doesn't retain dead per-window state.
        for ws in &mut self.workspaces {
            let stashed = std::mem::take(&mut ws.stashed);
            for (w, loc) in stashed {
                if w.toplevel().is_some_and(|t| t.wl_surface() == surface) {
                    for layout in ws.layouts.values_mut() {
                        layout.forget(&w);
                    }
                } else {
                    ws.stashed.push((w, loc));
                }
            }
        }
        self.refresh_windows_snapshot(); // a window is gone (Windows1)
    }

    /// Enforce the workspace-counting policy. Idempotent and cheap; called
    /// after anything that changes the window population or the active index.
    ///
    /// Dynamic (GNOME): empty workspaces collapse — except the ACTIVE one (it
    /// collapses when left) and one trailing empty, which always exists. A
    /// [`Workspace::fullscreen_home`] that lost its window collapses even at
    /// the tail. Fixed(n): exactly n workspaces; shrinking folds the removed
    /// workspaces' windows into the last kept one.
    pub fn ensure_workspace_invariant(&mut self) {
        if self.workspace_invariant_running {
            return; // activate_workspace inside the FIXED branch re-enters
        }
        self.workspace_invariant_running = true;
        let before = self.workspaces.len();
        let index_before = self.active_workspace;
        // Composition, not just count: the Dynamic branch can drop the emptied
        // active workspace AND append a fresh spare in one pass — same length,
        // different workspaces — and the published layout list must follow (review).
        let ids_before: Vec<u64> = self.workspaces.iter().map(|w| w.stable_id).collect();
        // An ACTIVE but emptied fullscreen home (its window died) must not
        // linger as a ghost: step off it first so compaction can take it.
        if self.workspaces[self.active_workspace].fullscreen_home
            && !self.workspace_occupied(self.active_workspace)
        {
            if self.workspaces.len() > 1 {
                let fallback = if self.active_workspace > 0 {
                    self.active_workspace - 1
                } else {
                    1
                };
                self.activate_workspace(fallback as u32);
            } else {
                // Sole survivor: it IS the session's workspace now — demote it
                // to an ordinary empty one instead of ghosting the flag.
                self.workspaces[self.active_workspace].fullscreen_home = false;
            }
        }
        let active_id = self.workspaces[self.active_workspace].stable_id;

        match self.workspace_policy {
            crate::workspace::WorkspacePolicy::Fixed { count } => {
                let count = count.clamp(1, 16);
                if self.active_workspace >= count {
                    self.activate_workspace(count as u32 - 1);
                }
                while self.workspaces.len() > count {
                    let ws = self.workspaces.pop().expect("len > count >= 1");
                    // Its minimised windows fold like its stashed ones: they restore
                    // into the last workspace kept, not whichever is active by then.
                    let keep = self.workspaces[count - 1].stable_id;
                    for m in &mut self.minimized {
                        if m.workspace_id == ws.stable_id {
                            m.workspace_id = keep;
                        }
                    }
                    // Fold the removed workspace's windows into the last kept
                    // one (GNOME's static-workspace behaviour on shrink).
                    for (w, loc) in ws.stashed {
                        if w.alive() {
                            self.adopt_window_into(count - 1, w, loc);
                        }
                    }
                }
                while self.workspaces.len() < count {
                    self.workspaces.push(crate::layout::Workspace::new_of(crate::state::layout_config().new_workspaces));
                }
            }
            crate::workspace::WorkspacePolicy::Dynamic => {
                // A fullscreened window must be able to come HOME: workspaces
                // referenced as fullscreen origins are pinned even while empty.
                let pinned: std::collections::HashSet<u64> =
                    self.fullscreen_origins.values().copied().collect();
                // Occupancy snapshot first (mutation below shifts indexes).
                let occupied: Vec<bool> = (0..self.workspaces.len())
                    .map(|i| self.workspace_occupied(i))
                    .collect();
                // The spare — the one empty workspace kept to the right — exists so
                // there is always somewhere to put the next window. When the
                // workspace being LOOKED AT is itself empty it already is that
                // somewhere: no second empty beside it (report: "keep one empty to
                // the right, but not when the one you are looking at is empty").
                // A fullscreen home is never the spare, empty or not.
                let active_empty = !occupied[self.active_workspace]
                    && !self.workspaces[self.active_workspace].fullscreen_home;
                let mut keep: Vec<bool> = Vec::with_capacity(self.workspaces.len());
                for (i, ws) in self.workspaces.iter().enumerate() {
                    let is_active = ws.stable_id == active_id;
                    let is_last = i == occupied.len() - 1 && !active_empty;
                    // An orphaned fullscreen home is ALWAYS collapsible — it
                    // exists solely for its (now gone) window.
                    let orphan_home = ws.fullscreen_home && !occupied[i] && !is_active;
                    keep.push(
                        !orphan_home
                            && (occupied[i]
                                || is_active
                                || is_last
                                || pinned.contains(&ws.stable_id)),
                    );
                }
                let mut it = keep.iter();
                self.workspaces.retain(|_| *it.next().expect("lockstep"));
                if self.workspaces.is_empty() {
                    self.workspaces.push(crate::layout::Workspace::new_of(crate::state::layout_config().new_workspaces));
                }
                // Re-anchor the active INDEX before the trailing-empty check:
                // workspace_occupied treats the (stale) active index as the
                // live Space, which would miscount a now-shifted tail.
                self.active_workspace = self
                    .workspaces
                    .iter()
                    .position(|w| w.stable_id == active_id)
                    .unwrap_or_else(|| self.active_workspace.min(self.workspaces.len() - 1));
                // Exactly one trailing empty: append when the tail is occupied
                // (or is a fullscreen home, which must not double as "the empty") —
                // unless the active workspace is empty and so already the spare.
                let last = self.workspaces.len() - 1;
                if !active_empty
                    && (self.workspace_occupied(last) || self.workspaces[last].fullscreen_home)
                {
                    self.workspaces.push(crate::layout::Workspace::new_of(crate::state::layout_config().new_workspaces));
                }
            }
        }

        // Re-anchor the active INDEX to the surviving workspace identity.
        self.active_workspace = self
            .workspaces
            .iter()
            .position(|w| w.stable_id == active_id)
            .unwrap_or_else(|| self.active_workspace.min(self.workspaces.len() - 1));

        let now = self.workspaces.len();
        let composition_changed =
            now != before || self.workspaces.iter().map(|w| w.stable_id).ne(ids_before.iter().copied());
        self.shared.set_active(self.active_workspace as u32);
        if self.active_workspace != index_before {
            // Compaction renumbered the active workspace: the bar tracks its
            // index via ActiveChanged, not WorkspacesChanged.
            if let Some(tx) = &self.bus_signal_tx {
                let _ = tx.send(crate::bus::BusSignal::ActiveChanged(
                    self.active_workspace as u32,
                ));
            }
        }
        if composition_changed {
            self.shared.set_workspace_count(now as u32);
            if let Some(tx) = &self.bus_signal_tx {
                let _ = tx.send(crate::bus::BusSignal::WorkspacesChanged(now as u32));
            }
            self.publish_layouts(); // count changed => the mode list changed shape
            self.queue_redraw(); // pills/pagers and the overview strip re-render
        }
        self.workspace_invariant_running = false;
        // A structural change may have been published MID-mutation by the
        // re-entrant paths (the guard makes them no-ops, but activate paths
        // still publish snapshots). One fresh publish after settling; the
        // nested invariant call it triggers finds nothing to do.
        if composition_changed || self.active_workspace != index_before {
            self.refresh_windows_snapshot();
        }
    }

    /// Whether workspace `idx` holds any window (live windows only).
    fn workspace_occupied(&self, idx: usize) -> bool {
        // A minimised window still belongs to its workspace; collapsing that
        // workspace would leave it nowhere to be restored to.
        let stable = self.workspaces[idx].stable_id;
        let minimised_here = self
            .minimized
            .iter()
            .any(|m| m.workspace_id == stable && m.window.alive());
        if idx == self.active_workspace {
            self.space.elements().next().is_some() || minimised_here
        } else {
            self.workspaces[idx].stashed.iter().any(|(w, _)| w.alive()) || minimised_here
        }
    }

    /// Attach `window` to workspace `target` at `loc` — into the live Space
    /// when `target` is active, else into its stash (+ layout rebuild so the
    /// layout tracks it on activation).
    fn adopt_window_into(
        &mut self,
        target: usize,
        window: smithay::desktop::Window,
        loc: smithay::utils::Point<i32, smithay::utils::Logical>,
    ) {
        if target == self.active_workspace {
            self.space.map_element(window.clone(), loc, false);
            // Adopted at its real location (see move_window_to_workspace).
            let (out, at) = self.layout_target_at(&window, loc);
            self.with_layout_in(&out, at, |layout, space, area| {
                layout.map_new(space, area, window.clone())
            });
            // A new layout may want to centre it once it settles (autofloat gate).
            self.layout_epoch = self.layout_epoch.wrapping_add(1);
        } else {
            self.workspaces[target].stashed.push((window, loc));
            let kind = self.workspaces[target].kind;
            self.set_workspace_layout(target, kind);
        }
    }

    /// Switch the counting policy (Workspaces1.SetPolicy), persist it, and
    /// re-establish the invariant immediately.
    pub fn set_workspace_policy(&mut self, policy: crate::workspace::WorkspacePolicy) {
        if self.workspace_policy == policy {
            return;
        }
        self.workspace_policy = policy;
        policy.save();
        self.shared
            .set_workspace_policy_json(serde_json::to_string(&policy).unwrap_or_default());
        self.ensure_workspace_invariant();
        // Folded/renumbered windows must publish immediately, not on the next
        // unrelated commit.
        self.refresh_windows_snapshot();
        tracing::info!(
            ?policy,
            count = self.workspaces.len(),
            "workspace policy set"
        );
    }

    /// macOS-style fullscreen: move `window` into a NEW workspace of its own
    /// (inserted right after the active one) and switch to it. Dynamic policy
    /// only — under Fixed the caller fullscreens in place. Returns whether the
    /// window moved.
    pub fn fullscreen_to_new_workspace(
        &mut self,
        window: &Window,
        home_output: &smithay::output::Output,
    ) -> bool {
        if !matches!(
            self.workspace_policy,
            crate::workspace::WorkspacePolicy::Dynamic
        ) {
            return false;
        }
        if !self.space.elements().any(|w| w == window) {
            return false; // only the active workspace's windows fullscreen interactively
        }
        let Some(st) = layout::window_state(window) else {
            return false;
        };
        // Already on a home of its own (a repeated set_fullscreen, or fullscreen
        // after a maximise that moved it): keep that home. Building another each
        // time let a client mint a workspace per request, and it overwrote the
        // recorded origin with the old home, so the return leg lost its way.
        if self.workspaces[self.active_workspace].fullscreen_home
            && self.fullscreen_origins.contains_key(&st.id)
        {
            return false;
        }
        // `home_output`: the screen the home fills — the CALLER resolves it from the
        // window's centre (`TheCore::home_output_for`) BEFORE this move, since the
        // remap below leaves the window at the home's origin with its old size and
        // a re-query afterwards could answer a neighbouring screen. With no output
        // at all the caller does not get here: the session idles blind and the
        // window fullscreens where it is. (This used to be an `.expect`, and a
        // client asking for fullscreen in that state took the compositor down.)
        // Even a LONE window moves to a dedicated home: staying in a Mixed/
        // Tiled layout would let the next launched window re-tile the
        // "fullscreen" one. (Its old workspace empties and collapses.)
        self.cancel_pointer_grab();
        let origin_id = self.workspaces[self.active_workspace].stable_id;
        self.fullscreen_origins.insert(st.id, origin_id);

        let insert_at = self.active_workspace + 1;
        let mut home = crate::layout::Workspace::new_floating();
        home.fullscreen_home = true;
        let home_loc = self
            .space
            .output_geometry(home_output)
            .map(|g| g.loc)
            .unwrap_or_default();

        // Detach from the active workspace…
        self.forget_window_everywhere(window);
        self.space.unmap_elem(window);
        self.arrange_all();
        // …into the new home (at the output origin — it will fill the output).
        home.stashed.push((window.clone(), home_loc));
        self.workspaces.insert(insert_at, home);
        self.shared
            .set_workspace_count(self.workspaces.len() as u32);
        if let Some(tx) = &self.bus_signal_tx {
            let _ = tx.send(crate::bus::BusSignal::WorkspacesChanged(
                self.workspaces.len() as u32,
            ));
        }
        self.activate_workspace(insert_at as u32);
        true
    }

    /// The return leg: on unfullscreen (or the window's death), bring it back
    /// to the workspace it came from and let the orphaned home collapse.
    pub fn return_from_fullscreen_workspace(&mut self, window: &Window) {
        let Some(st) = layout::window_state(window) else {
            return;
        };
        self.maximize_homes.remove(&st.id);
        let Some(origin_id) = self.fullscreen_origins.remove(&st.id) else {
            return;
        };
        if !window.alive() {
            self.ensure_workspace_invariant();
            return;
        }
        let target = self
            .workspaces
            .iter()
            .position(|w| w.stable_id == origin_id)
            .unwrap_or(0); // origins are pinned; 0 is a never-panic fallback
        self.move_window_to_workspace(window, target);
        self.activate_workspace(target as u32);
        self.ensure_workspace_invariant();
    }
}

/// The keyboard grab held while a GPU loss freezes the screens (see
/// [`TheCore::start_input_freeze`]). Focus changes are recorded, not made.
/// Key presses were already held back by the input filter; releases still go
/// to the focused client, so keys held from before the loss do not stick.
pub(crate) struct FreezeGrab {
    start: smithay::input::keyboard::GrabStartData<TheCore>,
}

impl smithay::input::keyboard::KeyboardGrab<TheCore> for FreezeGrab {
    fn input(
        &mut self,
        data: &mut TheCore,
        handle: &mut smithay::input::keyboard::KeyboardInnerHandle<'_, TheCore>,
        keycode: smithay::input::keyboard::Keycode,
        state: smithay::backend::input::KeyState,
        modifiers: Option<smithay::input::keyboard::ModifiersState>,
        serial: smithay::utils::Serial,
        time: u32,
    ) {
        if state == smithay::backend::input::KeyState::Released {
            handle.input(data, keycode, state, modifiers, serial, time);
        }
    }

    fn set_focus(
        &mut self,
        data: &mut TheCore,
        _handle: &mut smithay::input::keyboard::KeyboardInnerHandle<'_, TheCore>,
        focus: Option<WlSurface>,
        _serial: smithay::utils::Serial,
    ) {
        data.focus_after_freeze = Some(focus);
    }

    fn start_data(&self) -> &smithay::input::keyboard::GrabStartData<TheCore> {
        &self.start
    }

    fn unset(&mut self, data: &mut TheCore) {
        data.freeze_grab = false;
    }
}

#[cfg(test)]
mod tests {
    use super::{unfullscreen_leaves_home, unmaximize_leaves_home};

    #[test]
    fn maximised_in_place_then_fullscreen() {
        // No home from the maximise; fullscreen made one. Unfullscreen returns
        // even though the window is still maximised.
        assert!(unfullscreen_leaves_home(true, false));
        // Other order: unmaximise while fullscreen keeps the home, the later
        // unfullscreen returns.
        assert!(!unmaximize_leaves_home(true));
        assert!(unfullscreen_leaves_home(false, false));
    }

    #[test]
    fn maximised_to_own_home_then_fullscreen() {
        // Unfullscreen first: the maximise's home stays; unmaximise returns.
        assert!(!unfullscreen_leaves_home(true, true));
        assert!(unmaximize_leaves_home(false));
        // Unmaximise first: fullscreen holds the home (and the handler drops the
        // maximise's claim), then unfullscreen returns.
        assert!(!unmaximize_leaves_home(true));
        assert!(unfullscreen_leaves_home(false, false));
    }
}
