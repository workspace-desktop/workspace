//! The workspaces, in memory.
//!
//! How many there are follows [`WorkspacePolicy`], and exactly one is active at a
//! time. The active workspace's windows live in [`WorkspaceCore::space`]; switching stashes the active
//! set and restores the target set.

use smithay::desktop::Window;
use smithay::input::pointer::MotionEvent;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER};

use crate::layout::{self, LayoutKind, LayoutSnapshot};
use crate::state::WorkspaceCore;

/// How many workspaces the tests of the overview draw.
#[cfg(test)]
pub const WORKSPACE_COUNT: usize = 4;

/// Workspace counting policy: GNOME-style dynamic (grow as used, exactly one
/// trailing empty, empties collapse when left) or a fixed count.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "policy", rename_all = "lowercase")]
#[derive(Default)]
pub enum WorkspacePolicy {
    #[default]
    Dynamic,
    Fixed {
        count: usize,
    },
}

impl WorkspacePolicy {
    fn path() -> std::path::PathBuf {
        if let Ok(p) = std::env::var("WORKSPACE_WORKSPACES") {
            return p.into();
        }
        let base = std::env::var("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| {
                std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config")
            });
        base.join("workspace").join("workspaces.json")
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
        // A test run changed the workspaces of the person who ran it.
        if cfg!(test) {
            return;
        }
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

/// Whether a window that goes fullscreen gets a workspace of its own: when the user
/// wants that (`layout.fullscreenToNewWorkspace`) and its screen has workspaces. With
/// `layout.workspacesOnlyOnPrimary` a side screen has none, and a home built for it
/// switched the MAIN screen to that new workspace instead.
pub fn fullscreen_gets_own_workspace(enabled: bool, screen_has_workspaces: bool) -> bool {
    enabled && screen_has_workspaces
}

/// Where the user goes when the active workspace is a fullscreen home whose window
/// closed: the workspace before it, which is the one the window came from (a home
/// is inserted right after its origin), else the next one. `None` when the home is
/// the only workspace left.
pub fn emptied_home_fallback(active: usize, count: usize) -> Option<usize> {
    match (active, count) {
        (_, 0 | 1) => None,
        (0, _) => Some(1),
        (a, _) => Some(a - 1),
    }
}

/// Whether an unmaximise sends a window back from the workspace of its own: not
/// while it is still fullscreen, which then holds the home.
pub fn unmaximize_leaves_home(still_fullscreen: bool) -> bool {
    !still_fullscreen
}

impl WorkspaceCore {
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
    /// The overview or a workspace slide recomposes `output`'s scene instead
    /// of the 1:1 one. Never while the session intro covers the screens: the
    /// cover is part of the 1:1 scene's chrome, so it stays until it lifts.
    pub fn scene_recomposed(&self, output: &smithay::output::Output) -> bool {
        !self.intro.covers() && (self.overview_render_active() || self.ws_slide_active_for(output))
    }

    pub fn ws_slide_active_for(&self, output: &smithay::output::Output) -> bool {
        self.ws_slide
            .as_ref()
            .is_some_and(|s| s.shows_on(&output.name(), std::time::Instant::now()))
    }

    /// True while a slide moves on its own. Both backends keep requesting frames
    /// while it does; the frame that finds it settled clears it
    /// ([`Self::ws_slide_tick`]) and paints the normal scene, after which the
    /// redraws stop. A slide a touchpad swipe holds owes no frames: each swipe
    /// update asks for the one it needs.
    pub fn ws_slide_anim_active(&self) -> bool {
        self.ws_slide.as_ref().is_some_and(|s| !s.held())
    }

    /// Schedule a repaint for the workspace slide, restricting dirty outputs to
    /// `only_output` (plus its mirrors) when `workspacesOnlyOnPrimary` is active.
    pub(crate) fn queue_ws_slide_redraw(&mut self) {
        if let Some(name) = self
            .ws_slide
            .as_ref()
            .and_then(|s| s.only_output.as_ref())
            .filter(|n| !n.is_empty())
            .cloned()
        {
            self.queue_redraw_output_names([name]);
        } else {
            self.queue_redraw();
        }
    }

    fn picker_slide_visible(&self, only_output: Option<&str>) -> bool {
        // The full app grid has a fixed row, also while a swipe holds it. Other screens can still show the picker.
        let grid = if self.overview_weights()[crate::overview::APP_GRID] > 0.999 {
            self.grid_output()
        } else {
            None
        };
        self.space.outputs().any(|o| {
            let name = o.name();
            grid.as_ref() != Some(o)
                && only_output.is_none_or(|target| target == name)
                && !self.displays.mirrors.contains_key(&name)
        })
    }

    /// Drop a slide that has come to rest or is no longer visible. Called at the
    /// top of each output render, before the scene is chosen, so the settled frame
    /// is the normal 1:1 one.
    pub fn ws_slide_tick(&mut self) {
        if self.ws_slide.as_ref().is_some_and(|s| {
            s.settled(std::time::Instant::now())
                || (self.overview.showing && !self.picker_slide_visible(s.only_output.as_deref()))
        }) {
            let slide = self.ws_slide.take();
            if self.overview.showing {
                // Another screen can still show the slide from its last frame:
                // it takes no clicks until it has drawn the end.
                let start = self.start_time;
                let moved: Vec<_> = self
                    .overview
                    .spread
                    .screens
                    .iter_mut()
                    .filter(|(name, s)| {
                        slide
                            .as_ref()
                            .is_some_and(|slide| slide.shows_on(name, start + s.sampled()))
                    })
                    .map(|(name, s)| {
                        s.row_stale = true;
                        name.clone()
                    })
                    .collect();
                self.queue_redraw_output_names(moved);
            }
        }
    }

    /// A live system modal (workspace-prompt) or the lock screen holds ALL input
    /// exclusively (S2). A workspace switch re-maps windows and reassigns keyboard
    /// focus, so it waits, whoever asks: the bus, a shortcut, or an app that goes
    /// fullscreen. [`Self::ensure_workspace_invariant`] runs again after it.
    fn workspace_held(&self) -> bool {
        self.locked() || self.modal.as_ref().is_some_and(|s| s.alive())
    }

    /// Switch to workspace `requested` (wrapped into the number of workspaces).
    ///
    /// Unmaps the active workspace's windows, restores the target's, mirrors the
    /// new active into the shared snapshot (so `GetSnapshot`/`ActiveWorkspace`
    /// read it), and emits `ActiveChanged`. No-op if already active.
    pub fn activate_workspace(&mut self, requested: u32) {
        if self.workspace_held() {
            tracing::info!(
                requested,
                "workspace switch refused: a system modal or the lock screen is up"
            );
            return;
        }
        let target = (requested as usize).min(self.workspaces.len().saturating_sub(1));
        if target == self.active_workspace {
            return;
        }
        self.pending_forward = None;
        crate::usage::count("workspaces");
        self.cancel_switcher();
        self.dismiss_magic();
        // Which screens this switch actually changes. Under
        // `layout.workspacesOnlyOnPrimary` only the primary swaps its windows; the
        // other monitors keep exactly what they had. Both the animation and the
        // layout hand-off below depend on this, so decide it once, up front.
        let only_primary = crate::state::layout_config().workspaces_only_on_primary;
        let primary = self.layout_output_name();

        // Save the row before dynamic cleanup can remove an empty workspace.
        // The picker moves the cards it already shows. The desktop can skip
        // intermediate workspaces on a jump.
        let row = self.workspaces.iter().map(|w| w.stable_id).collect();
        let only_output = only_primary.then(|| primary.clone());
        let now = std::time::Instant::now();
        let curve = crate::scene::curve();
        if self.overview.showing {
            // The last frame drew the new workspace as a neighbour, without buttons.
            for screen in self.overview.spread.screens.values_mut() {
                screen.row_stale = true;
            }
            let visible = self.picker_slide_visible(only_output.as_deref());
            self.ws_slide = (visible && self.window_animations()).then(|| {
                crate::ws_slide::WsSlide::picker(
                    self.ws_slide.as_ref(),
                    row,
                    self.active_workspace,
                    target,
                    now,
                    only_output,
                    curve,
                )
            });
        } else if let (Some(from), Some(to)) = (
            self.workspaces.get(self.active_workspace),
            self.workspaces.get(target),
        ) {
            let (from, to) = (from.stable_id, to.stable_id);
            let moving = self
                .ws_slide
                .as_mut()
                .and_then(|s| Some((s.home.take()?, s.progress(now))));
            crate::ws_slide::arm(
                &mut self.ws_slide,
                !self.shared.reduced_animations(),
                row,
                from,
                to,
                now,
                crate::ws_slide::slide_motion(curve),
                only_output,
                curve,
            );
            if let Some((home, progress)) = moving {
                self.carry_home(home, progress);
            }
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
        let mut sent: Vec<(Window, bool)> = Vec::new();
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
                    if let Some(stale) = self.workspaces[target].layouts.get(&name) {
                        tracing::debug!(
                            output = %name,
                            from = self.active_workspace,
                            to = target,
                            "workspaces-only-on-primary: replacing the target's stale side layout"
                        );
                        // A window that was just sent here from that screen is in it. It
                        // stays there, and the layout that comes along takes it back.
                        for (window, _) in &self.workspaces[target].stashed {
                            let id = layout::window_state(window).map(|s| s.id);
                            if let Some(id) = id.filter(|id| stale.tracks(*id)) {
                                sent.push((window.clone(), stale.floats(id)));
                            }
                        }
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
            .filter(|w| !only_primary || self.lives_on_main(w))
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
            // A resize the switch ended must not move it once it is shown again.
            crate::grabs::resize_grab::cancel(w);
            self.space.unmap_elem(w);
        }
        // The window with the keyboard gets it back when this workspace opens again. While
        // the app grid or the launcher is open, that has it instead: then it is the window
        // that has opened behind it, or the one that had the keyboard before.
        let opened = self.pending_map_focus.as_ref().and_then(|w| w.toplevel());
        let opened = opened.map(|t| t.wl_surface().clone());
        let keyboard = self.seat.get_keyboard().and_then(|k| k.current_focus());
        let used = [opened, keyboard, self.focus_before_layer.clone()];
        let front = used.iter().flatten().find_map(|surface| {
            let is = |w: &Window| w.toplevel().is_some_and(|t| t.wl_surface() == surface);
            let (window, _) = current.iter().find(|(w, _)| is(w))?;
            Some(layout::window_state(window)?.id)
        });
        let stashed = |new: &mut Window| current.iter().any(|(w, _)| w == new);
        // It is no longer the one that gets the keyboard when the app grid closes.
        self.pending_map_focus.take_if(stashed);
        let left = &mut self.workspaces[self.active_workspace];
        left.front = front;
        left.stashed = current;

        // Restore the target workspace's windows at their previous locations,
        // skipping any that died while stashed (belt-and-suspenders alongside
        // toplevel_destroyed reaping).
        let mut restore = std::mem::take(&mut self.workspaces[target].stashed);
        restore.retain(|(w, _)| w.alive());
        let front = self.workspaces[target].front.take();
        let came: Vec<Window> = restore.iter().map(|(w, _)| w.clone()).collect();
        for (w, loc) in restore {
            self.space.map_element(w, loc, false);
        }

        // Let the target workspace's layout reflow on entry. Floating places the
        // windows that drew for the first time while hidden.
        self.active_workspace = target;
        for (window, floats) in sent.into_iter().filter(|(w, _)| w.alive()) {
            self.hand_back(&window, Some(floats), None);
        }
        let renewed = std::mem::take(&mut self.workspaces[target].renewed);
        let stack = renewed.then(|| self.space.elements().cloned().collect::<Vec<_>>());
        self.arrange_all();
        // It can have got another layout while it was hidden.
        self.hold_tiles();
        if let Some(mut stack) = stack {
            // The first time, a layout raises its tiles in its own order.
            self.lift_tabs(&mut stack);
            for window in &stack {
                self.space.raise_element(window, false);
            }
            self.arrange_all();
        }

        // Activate the topmost restored window (space.elements() yields
        // back-to-front z-order, so the last element is on top), or the one that is
        // to come first (`Workspace::front`), and give it
        // keyboard focus; configure the rest inactive. Mirrors input.rs
        // click-to-focus. When the target workspace is empty, `top` is None and
        // focus is set to None — preserving the old clear-on-empty behaviour.
        // Clone `top` + the focus surface up front so the &mut self in
        // keyboard.set_focus does not conflict with borrowing self.space.
        let first = front.and_then(|id| {
            let is = |w: &Window| layout::window_state(w).is_some_and(|s| s.id == id);
            // Only now: a screen can have moved, and its windows with it.
            self.typed_in(&came, came.iter().find(|w| is(w))?)
        });
        if let Some(first) = &first {
            self.raise_in_layout(first);
        }
        // The windows on a screen without workspaces have been there all the time.
        let top = first
            .or_else(|| {
                let mut stack = self.space.elements().rev();
                let drawn = crate::switcher::window_has_buffer;
                stack.find(|w| came.contains(w) && drawn(w)).cloned()
            })
            .or_else(|| self.space.elements().last().cloned())
            .map(|top| self.answering(&top));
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
        // the window that just came up behind it. That window takes over when the
        // layer goes (refresh_layer_keyboard_focus), also when the workspace
        // the layer opened on had none.
        if self.focused_layer.is_some() {
            self.focus_before_layer = focus;
            self.refresh_layer_keyboard_focus();
        }

        // The pointer may now be over a different surface (windows moved/hid);
        // re-evaluate at the current cursor so a stationary cursor's next
        // click/scroll doesn't land on the pre-switch surface.
        self.refresh_pointer_focus();

        // A window or drag can reach a side screen even when only the main
        // screen switches. Limit redraws to the main screen after this frame.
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
    /// live in [`WorkspaceCore::space`]) or inactive (its windows are in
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

    /// `window` is back where it was on the open workspace, and no layout has it: give
    /// it to the one of its screen. `floats` says what it was, if that is known, and `spot`
    /// where it had its place. A float keeps its place and size. The next arrange sets the
    /// mark.
    fn hand_back(&mut self, window: &Window, floats: Option<bool>, spot: Option<&layout::Spot>) {
        let Some(st) = layout::window_state(window) else {
            return;
        };
        let loc = self.space.element_location(window).unwrap_or_default();
        let on = self.stash_screen(window, loc);
        if let Some(spot) = spot {
            if self.with_layout_on(&on, |layout, _, _| layout.put_back(st.id, spot, false)) {
                return;
            }
        }
        let kind = self.screen_kind(&on);
        let floats = kind.floats_everything()
            || floats.unwrap_or_else(|| layout::window_rule_floats(window));
        if kind == LayoutKind::Chill {
            // Its group makes room for it like for a new window.
            let window = window.clone();
            self.with_layout_on(&on, |layout, space, area| {
                layout.map_new(space, area, window)
            });
        } else if !floats || !self.with_layout_on(&on, |layout, _, _| layout.keep_float(st.id)) {
            self.hand_window_to_output_as(window, &on, Some(false));
        }
    }

    /// Moves each tab in front above the others of its tile, in a stacking order from bottom to
    /// top: those had tiles of their own while their monitor was gone.
    fn lift_tabs(&self, stack: &mut Vec<Window>) {
        let layouts = self.workspaces[self.active_workspace].layouts.values();
        for bar in layouts.flat_map(|l| l.tab_bars()) {
            let is = |w: &Window, active| {
                let id = layout::window_state(w).map(|s| s.id);
                let mut tabs = bar.tabs.iter().filter(|tab| tab.active == active);
                tabs.any(|tab| Some(tab.win) == id)
            };
            layout::tiled::lift_above(stack, |w| is(w, false), |w| is(w, true), |_| false);
        }
    }

    /// Raises `window`: a tile over the other tiles of its layout, below what floats over
    /// them, any other window to the top.
    fn raise_in_layout(&mut self, window: &Window) {
        let tile_in = |w: &Window, layout: &dyn layout::Layout| {
            layout::window_state(w).is_some_and(|s| layout.tracks(s.id) && !layout.floats(s.id))
        };
        let mut layouts = self.workspaces[self.active_workspace].layouts.values();
        let layout = layouts.find(|l| tile_in(window, l.as_ref()));
        let stack: Vec<Window> = self.space.elements().cloned().collect();
        let tile = layout.and_then(|l| stack.iter().rposition(|w| tile_in(w, l.as_ref())));
        let over = tile.map_or(stack.len(), |top| top + 1);
        self.space.raise_element(window, false);
        for window in &stack[over..] {
            self.space.raise_element(window, false);
        }
    }

    /// Whether `window` is a tile of a layout on the open workspace.
    pub(crate) fn is_tile(&self, window: &Window) -> bool {
        let mut layouts = self.workspaces[self.active_workspace].layouts.values();
        layout::window_state(window)
            .is_some_and(|s| layouts.any(|l| l.tracks(s.id) && !l.floats(s.id)))
    }

    /// Holds each tile that [`Self::hold_picture`] is for.
    pub(crate) fn hold_tiles(&mut self) {
        let mut windows: Vec<Window> = self.space.elements().cloned().collect();
        windows.retain(|w| self.is_tile(w));
        for window in &windows {
            self.hold_picture(window);
        }
    }

    /// A window whose app has not drawn the size of a tile yet can reach over the next
    /// screen with its picture. It stays on its own screen until the app draws, as after a
    /// move to it. A lane can be out of view: what counts is where [`layout::unscroll`] would
    /// put it.
    fn hold_picture(&mut self, window: &Window) {
        let drawn = window.geometry().size;
        if layout::asked_size(window).is_none_or(|asked| asked == drawn) {
            return;
        }
        let name = self.layout_output_for_window(window);
        let screen = self.space.outputs().find(|o| o.name() == name);
        let screen = screen.and_then(|o| self.space.output_geometry(o));
        let (Some(screen), Some(loc)) = (screen, self.space.element_location(window)) else {
            return;
        };
        let mut picture = Rectangle::new(loc, drawn);
        if self.strip_screen(window, loc).is_some() {
            picture = crate::screenfit::moved_inside(picture, screen);
        }
        if screen.contains(crate::udev::rect_center(picture)) {
            return;
        }
        if let Some(id) = layout::window_state(window).map(|s| s.id) {
            let held = layout::Held {
                drawn,
                sized: true,
                old_picture: false,
            };
            self.reconcile_exempt.insert(id, held);
        }
    }

    /// Brings each dialog that is behind its window to right in front of it. A click, a drag or
    /// a layout raises only the window itself. Runs before each frame. A dialog that fills the
    /// screen stays where it is, and so does one that is a tile: it can hide the window, and
    /// then the user could not choose that. Only the tiles of `filled`, a window that has just
    /// gone fullscreen over them, come in front once.
    /// [`layout::to_raise`] limits how many windows move.
    pub(crate) fn keep_dialogs_in_front(&mut self, filled: Option<&Window>) {
        let has_parent = |w: &Window| w.toplevel().is_some_and(|t| t.parent().is_some());
        if !self.space.elements().any(has_parent) {
            return;
        }
        let stack: Vec<Window> = self.space.elements().cloned().collect();
        let mut parent_of = layout::parents(&stack);
        let fills = |i: usize| crate::screenfit::fill_of(&stack[i]).is_some();
        let tile = |i: usize| self.is_tile(&stack[i]);
        // The tiles that come in front with `filled`: not a tab that is covered, and nothing
        // over a dialog that stays.
        let mut comes = vec![false; stack.len()];
        if let Some(at) = filled.and_then(|f| stack.iter().position(|w| w == f)) {
            let covered = |i: usize| layout::is_covered(&stack[i]) && tile(i);
            let stay: Vec<_> = (0..stack.len()).map(|i| fills(i) || covered(i)).collect();
            for (i, _) in layout::chill::dialog_tree(&parent_of, &stay, &[at], usize::MAX) {
                comes[i] = true;
            }
        }
        let stays = |i: usize| fills(i) || (tile(i) && !comes[i]);
        // First those behind their window. Then the ones already in front, so that a tile does
        // not go along when its window comes forward.
        for behind in [true, false] {
            for (i, parent) in parent_of.iter_mut().enumerate() {
                if parent.is_some_and(|p| (p > i) == behind) && stays(i) {
                    *parent = None;
                }
            }
            let moves = |(i, parent): (usize, &Option<usize>)| parent.is_some_and(|p| p > i);
            if !parent_of.iter().enumerate().any(moves) {
                return;
            }
        }
        let raise = layout::to_raise(&parent_of, layout::RESTACK_CAP);
        if raise.is_empty() {
            return;
        }
        for i in raise {
            self.space.raise_element(&stack[i], false);
        }
        self.queue_redraw();
        // The next click goes to the dialog. A grab has the pointer until it ends, for example
        // while the button that chose the window is held.
        if self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
            self.needs_pointer_refresh = true;
        } else {
            self.refresh_pointer_focus();
        }
    }

    /// The app of `window` has changed it, which brought it and its dialogs to the front. When
    /// one of them covers the window the user works in now, they go behind that one. They stay
    /// in front while `window` is fullscreen, when it floats over a tile, and when it is a
    /// dialog of the window in use.
    pub(crate) fn keep_behind_focused(&mut self, window: &Window) {
        let Some(focused) = self.focused_window() else {
            return;
        };
        let belongs = |stack: &[Window], child: &Window, to: &Window| {
            let parent_of = layout::parents(stack);
            let up = stack.iter().position(|w| w == child);
            let up = std::iter::successors(up, |i| parent_of[*i]);
            let mut up = up.take(stack.len()).skip(1);
            up.any(|i| stack[i] == *to)
        };
        // The user works in a dialog of the window: the others keep their places.
        let elements: Vec<Window> = self.space.elements().cloned().collect();
        let alone = belongs(&elements, &focused, window);
        if !alone {
            self.keep_dialogs_in_front(None);
        }
        let on_a_tile = self.is_tile(&focused) && !layout::is_fullscreen(&focused);
        let stays = |w: &Window| layout::is_fullscreen(w) || (on_a_tile && !self.is_tile(w));
        let mut stack: Vec<Window> = self.space.elements().cloned().collect();
        let number = |window: &Window| stack.iter().position(|w| w == window);
        let (Some(front), Some(at)) = (number(&focused), number(window)) else {
            return;
        };
        if front == at || stays(window) {
            return;
        }
        if belongs(&stack, window, &focused) {
            return;
        }
        let mut going = vec![window.clone()];
        if !alone {
            // Its dialogs, and theirs.
            let blocked: Vec<bool> = stack.iter().map(stays).collect();
            let parent_of = layout::parents(&stack);
            let cap = layout::RESTACK_CAP;
            let tree = layout::chill::dialog_tree(&parent_of, &blocked, &[at], cap);
            going.extend(tree.into_iter().map(|(i, _)| stack[i].clone()));
        }
        let goes = |w: &Window| going.contains(w);
        let rect = |w: &Window| {
            let loc = self.space.element_location(w).unwrap_or_default();
            Rectangle::new(loc, layout::planned_size(w))
        };
        let used = rect(&focused);
        let covers = |w: &Window| goes(w) && rect(w).overlaps(used);
        if !stack[front..].iter().any(covers) {
            return;
        }
        stack[front..].sort_by_key(|w| (!goes(w), w != window));
        layout::restore_stacking(&mut self.space, &stack, |_| false);
        // The next click goes to the one in front, also when the pointer has not moved.
        self.refresh_pointer_focus();
    }

    /// `window` is back in the stash of the hidden workspace `idx`, at `loc`. Its layout
    /// takes it in where it had its place (`spot`), or as the float it was, and leaves the
    /// other windows as they are. Returns false when that layout cannot.
    fn put_back_hidden(
        &mut self,
        idx: usize,
        window: &Window,
        loc: Point<i32, Logical>,
        spot: Option<&layout::Spot>,
    ) -> bool {
        let Some(st) = layout::window_state(window) else {
            return false;
        };
        let on = self.stash_screen(window, loc);
        let Some(layout) = self.workspaces[idx].layouts.get_mut(&on) else {
            return false;
        };
        match (spot, st.placement) {
            (Some(spot), _) => layout.put_back(st.id, spot, true),
            (None, layout::Placement::Floating) => layout.keep_float(st.id),
            _ => false,
        }
    }

    /// `window` has come into the stash of the hidden workspace `idx`, at `loc`. The layout of
    /// its screen takes it in and leaves the others as they are: tab groups, the sizes of tiles
    /// and how far a strip has scrolled. `decided`: whether its mark says if it floats (see
    /// [`layout::mark_is_decision`]). Else that is decided as for a new window.
    fn join_hidden(
        &mut self,
        idx: usize,
        window: &Window,
        loc: Point<i32, Logical>,
        decided: bool,
    ) {
        // If the user dragged it to another screen while they switched, a layout here still has it.
        for layout in self.workspaces[idx].layouts.values_mut() {
            layout.forget(window);
        }
        if self.take_in_hidden(idx, window, loc, decided).is_none() {
            let imported = layout::window_state(window).map(|s| s.id);
            let kind = self.workspaces[idx].kind;
            self.set_workspace_layout_importing(idx, kind, imported.filter(|_| !decided));
        }
    }

    /// [`Self::join_hidden`], or None when the workspace has to build its layouts again.
    fn take_in_hidden(
        &mut self,
        idx: usize,
        window: &Window,
        loc: Point<i32, Logical>,
        decided: bool,
    ) -> Option<()> {
        // One without a picture is centred later, which a new layout sees to.
        let size = window.geometry().size;
        let st = layout::window_state(window).filter(|_| size.w > 0 && size.h > 0)?;
        let on = self.stash_screen(window, loc);
        let ws = &self.workspaces[idx];
        let kind = self.kind_for_output(idx, ws.kind, &on);
        // With `layout.workspacesOnlyOnPrimary` a hidden workspace has no layout for side screens.
        let has = ws.layout(&on).is_some();
        if has && ws.kinds.get(&on) != Some(&kind) {
            return None;
        }
        let parked = self.fullscreen_origins.contains_key(&st.id);
        let floats = match kind {
            LayoutKind::Mixed(_) | LayoutKind::Smeary(_) if decided => {
                matches!(st.placement, layout::Placement::Floating)
            }
            LayoutKind::Mixed(_) | LayoutKind::Smeary(_) => {
                layout::undecided_floats(parked, Some(window))
            }
            _ => kind.floats_everything(),
        };
        // No other window has this one, which would put both in one lane of a strip.
        let nodes = ws.stashed.iter().filter_map(|(w, _)| {
            let layout::Placement::Tiled(node) = layout::window_state(w)?.placement else {
                return None;
            };
            Some(node)
        });
        let node = nodes.max().map_or(0, |node| node.wrapping_add(1));
        let mark = match floats {
            true => layout::Placement::Floating,
            false => layout::Placement::Tiled(node),
        };
        let taken = if !has || !kind.tracks_windows() {
            // One that goes by where the windows are has nothing that this would lose but the
            // place of one that fills the screen. An old one would move those that come back.
            let items = ws.stashed.iter().filter_map(|(w, loc)| {
                let st = layout::window_state(w).filter(|_| self.stash_screen(w, *loc) == on)?;
                let geo = Rectangle::new(*loc, w.geometry().size);
                let mark = if w == window { mark } else { st.placement };
                Some((st.id, geo, mark))
            });
            let items = items.collect();
            let waiting = ws.layout(&on).map_or(Vec::new(), |l| l.incoming());
            let area = self.work_area_for(&on);
            let mut layout = layout::build(kind, LayoutSnapshot { items }, area);
            waiting.into_iter().for_each(|id| layout.note_incoming(id));
            self.workspaces[idx].install_layout(&on, kind, layout);
            true
        } else {
            let layout = self.workspaces[idx].layouts.get_mut(&on)?;
            match floats {
                true => layout.keep_float(st.id),
                false => layout.take_tile(st.id),
            }
        };
        // One that waits in its fullscreen home keeps the mark it goes back with.
        if taken && !parked {
            layout::set_placement(window, mark);
        }
        taken.then_some(())
    }

    /// `window` of a hidden workspace is back on screen `name`: the layout of that screen
    /// has it, and no other. The workspace has none for the screen if it was open while that
    /// was gone. It gets a new one, from the places and the marks of the windows in it. A tile
    /// goes to the `spot` it had there. Without `decided` the mark of the window is only that
    /// of a layout that floats every window, and does not count.
    pub(crate) fn file_hidden(
        &mut self,
        window: &Window,
        name: &str,
        spot: Option<&layout::Spot>,
        decided: bool,
    ) {
        let Some(id) = layout::window_state(window).map(|s| s.id) else {
            return;
        };
        let Some(idx) = self.workspace_of(window) else {
            return;
        };
        let layouts = &mut self.workspaces[idx].layouts;
        for (_, layout) in layouts.iter_mut().filter(|(on, _)| *on != name) {
            layout.forget(window);
        }
        let ws = &self.workspaces[idx];
        let kind = ws.kinds.get(name).copied();
        let kind = kind.unwrap_or_else(|| self.kind_for_output(idx, ws.kind, name));
        let has = |id| ws.layout(name).is_some_and(|l| l.tracks(id));
        if has(id) || !kind.tracks_windows() {
            return;
        }
        let floats = layout::window_state(window)
            .is_some_and(|st| matches!(st.placement, layout::Placement::Floating));
        let layout = self.workspaces[idx].layout_mut_with(name, kind);
        let filed = match spot.filter(|_| !floats) {
            Some(spot) => layout.put_back(id, spot, true),
            None => decided && floats && layout.keep_float(id),
        };
        if filed {
            self.workspaces[idx].renewed = true;
            return;
        }
        let ws = &self.workspaces[idx];
        let has = |id| ws.layout(name).is_some_and(|l| l.tracks(id));
        let items = ws.stashed.iter().filter_map(|(w, loc)| {
            let st = layout::window_state(w)?;
            let geo = Rectangle::new(*loc, w.geometry().size);
            (st.id == id || has(st.id)).then_some((st.id, geo, st.placement))
        });
        let mut items: Vec<_> = items.collect();
        // A layout puts each tile after the last one. The mark of a tile in a strip has its
        // lane: those that were out of view all lie at the edge of the screen now.
        let lane = |mark| match (kind, mark) {
            (LayoutKind::Smeary(_), layout::Placement::Tiled(lane)) => lane,
            _ => 0,
        };
        items.sort_by_key(|(_, geo, mark)| (lane(*mark), geo.loc.x, geo.loc.y));
        if !decided {
            let items_of = items.into_iter();
            let own = items_of.map(|item| (item, item.0 == id)).collect();
            let parked = self.fullscreen_origins.contains_key(&id);
            items =
                layout::redecide_snapshot(own, |_| layout::undecided_floats(parked, Some(window)));
            let mark = items.iter().find(|item| item.0 == id).map(|item| item.2);
            if let Some(mark) = mark.filter(|_| !parked) {
                layout::set_placement(window, mark);
            }
        }
        let area = self.work_area_for(name);
        let layout = layout::build(kind, LayoutSnapshot { items }, area);
        self.workspaces[idx].install_layout(name, kind, layout);
        self.workspaces[idx].renewed = true;
    }

    pub fn set_workspace_layout(&mut self, idx: usize, kind: LayoutKind) {
        self.set_workspace_layout_importing(idx, kind, None);
    }

    /// [`Self::set_workspace_layout`], for an inactive workspace whose stash just
    /// received `imported`: a window whose placement mark no layout decided at the
    /// workspace it came from (one that floats every window marks everything
    /// floating). The rebuild decides that window like a newly opened one instead of
    /// keeping the mark, which floated a window the overview moved from a floating
    /// workspace into an inactive tiling one.
    fn set_workspace_layout_importing(
        &mut self,
        idx: usize,
        kind: LayoutKind,
        imported: Option<layout::WinId>,
    ) {
        if idx >= self.workspaces.len() {
            tracing::warn!(idx, "SetLayout: workspace index out of range");
            return;
        }
        // A new mode decides afresh what floats: no edge snap carries over (a
        // Monocle tile sits exactly where a left snap did, and would revive it on
        // the way back to Floating). A rebuild in the same mode keeps its floats.
        let mode_changes = self.workspaces[idx].kind != kind;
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
            // The new layout places every window: a resize that just ended must
            // not pull one back out of its new place.
            for w in self.space.elements() {
                crate::grabs::resize_grab::cancel(w);
            }
            // Only screens whose own mode changes lose their snaps: a secondary
            // screen configured as Floating stays Floating when the main one
            // changes.
            if mode_changes {
                let old = self.workspaces[idx].kind;
                let changed: Vec<(String, Rectangle<i32, Logical>)> = self
                    .layout_outputs()
                    .iter()
                    .filter(|o| {
                        self.kind_for_output(idx, old, &o.name())
                            != self.kind_for_output(idx, kind, &o.name())
                    })
                    .filter_map(|o| self.space.output_geometry(o).map(|g| (o.name(), g)))
                    .collect();
                for (name, geo) in &changed {
                    self.snap_forget_all(Some((name, *geo)));
                }
            }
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
            // Partition by window centre, as the inactive branch below does, and
            // de-duplicate so one window lands in exactly one tree.
            let outputs: Vec<String> = self.layout_outputs().iter().map(|o| o.name()).collect();
            let old_kind = self.workspaces[idx].kind;
            let mut snaps: Vec<(bool, Vec<layout::SnapshotItem>)> = Vec::new();
            for name in &outputs {
                let snap = self.with_layout_on(name, |layout, space, _area| layout.snapshot(space));
                let floats_all = self.workspaces[idx]
                    .kinds
                    .get(name)
                    .copied()
                    .unwrap_or(old_kind)
                    .floats_everything();
                snaps.push((floats_all, snap.items));
            }
            // Tiling layouts first. A floating layout's snapshot lists every window in
            // the Space, marked floating, and `partition_by_output` keeps the FIRST copy
            // of a window: listed first, a floating screen overwrote the real tile
            // decisions of the windows on the tiling screens. A window that only a
            // floating layout lists has no decision at all and is re-decided below.
            snaps.sort_by_key(|(floats_all, _)| *floats_all);
            let decided: std::collections::HashSet<layout::WinId> = snaps
                .iter()
                .filter(|(floats_all, _)| !floats_all)
                .flat_map(|(_, items)| items.iter().map(|(id, _, _)| *id))
                .collect();
            let all: Vec<_> = snaps.into_iter().flat_map(|(_, items)| items).collect();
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
            self.unscroll(idx, |_, _| true);
            let by_id = self.mapped_windows_by_id();
            let mut per_output = layout::partition_by_output(all, &outputs, |id, centre| {
                let window = by_id.get(&id);
                // Its app may not have drawn the size it was given with its place. The place can
                // also be for the size it has drawn, so the smaller one counts.
                let given = window.and_then(|w| {
                    let (size, drawn) = (self.size_to_come(w), w.geometry().size);
                    let size = (size.w.min(drawn.w), size.h.min(drawn.h));
                    let place = Rectangle::new(self.space.element_location(w)?, size.into());
                    Some(crate::udev::rect_center(place).to_f64())
                });
                let centre = given.unwrap_or(centre).to_i32_floor();
                // A window that no layout has would not follow its screen any more.
                owners
                    .iter()
                    .find(|(_, g)| g.contains(centre))
                    .map(|(n, _)| n.clone())
                    .or_else(|| self.screen_to_join(window?))
                    .unwrap_or_else(|| self.layout_output_name())
            });
            // Cleared before inserting, as the inactive branch below already does. An
            // output that has gone since the last rebuild is not in `outputs`, so its
            // layout would survive here and go on tracking windows — windows that
            // partition_by_output has already handed to a screen that still exists. Two
            // layouts claiming the same window is how one of them silently stops
            // arranging it.
            // Each screen's new kind, read while the old layouts are still in place:
            // a home's side screen keeps the kind it has (see `kind_for_output`).
            let screen_kinds: Vec<(String, LayoutKind)> = outputs
                .iter()
                .map(|n| (n.clone(), self.kind_for_output(idx, kind, n)))
                .collect();
            // Windows parked in their fullscreen or maximise home: they float there.
            let parked = &self.fullscreen_origins;
            self.workspaces[idx].clear_layouts();
            for (name, screen_kind) in screen_kinds {
                let items = per_output.remove(&name).unwrap_or_default();
                let items = layout::redecide_snapshot(
                    items
                        .into_iter()
                        .map(|item| {
                            let from_floating = !decided.contains(&item.0);
                            (item, from_floating)
                        })
                        .collect(),
                    |id| layout::undecided_floats(parked.contains_key(&id), by_id.get(&id)),
                );
                let out_area = self.work_area_for(&name);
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
            self.hold_tiles();
            self.queue_redraw();
            // Tiles moved under a possibly-stationary cursor — refresh focus.
            self.refresh_pointer_focus();
        } else {
            if mode_changes {
                let old = self.workspaces[idx].kind;
                let stashed: Vec<Window> = self.workspaces[idx]
                    .stashed
                    .iter()
                    .filter(|(w, loc)| {
                        // A snap goes by the screen it was made on while that
                        // screen can hold it; a stash's place may lie on
                        // another screen since outputs moved.
                        let out = crate::snap::record(w)
                            .and_then(|r| r.output)
                            .filter(|name| self.snap_screen_ok(name))
                            .unwrap_or_else(|| self.stash_screen(w, *loc));
                        self.kind_for_output(idx, old, &out)
                            != self.kind_for_output(idx, kind, &out)
                    })
                    .map(|(w, _)| w.clone())
                    .collect();
                for window in &stashed {
                    self.snap_forget(window);
                }
            }
            // The windows of a strip stay where it has scrolled them, for the next strip
            // and for the picture in the overview. Any other layout needs them on the
            // screen.
            self.unscroll(idx, |state, name| {
                !matches!(
                    state.kind_for_output(idx, kind, name),
                    LayoutKind::Smeary(_)
                )
            });
            // Inactive: windows are stashed (in no Space). Build the snapshot from
            // the stash + each window's per-window WinId.
            let items: Vec<_> = self.workspaces[idx]
                .stashed
                .iter()
                .filter_map(|(w, loc)| {
                    let st = layout::window_state(w)?;
                    let geo = Rectangle::new(*loc, w.geometry().size);
                    Some(((st.id, geo, st.placement), self.stash_screen(w, *loc)))
                })
                .collect();
            // Split the stash by the screen each window was last on, so every output
            // gets a layout that tracks its own windows.
            let mut per_output: std::collections::BTreeMap<String, Vec<_>> =
                std::collections::BTreeMap::new();
            for (item, on) in items {
                per_output.entry(on).or_default().push(item);
            }
            let outputs: Vec<String> = self.layout_outputs().iter().map(|o| o.name()).collect();
            // Read before the layouts are cleared: the kind each screen had (a floating
            // one's marks are re-decided below) and the kind it gets (a home's side
            // screen keeps its own, see `kind_for_output`).
            let old_kind = self.workspaces[idx].kind;
            let screen_kinds: Vec<(String, LayoutKind, bool)> = outputs
                .iter()
                .map(|n| {
                    let had = self.workspaces[idx]
                        .kinds
                        .get(n)
                        .copied()
                        .unwrap_or(old_kind);
                    (
                        n.clone(),
                        self.kind_for_output(idx, kind, n),
                        had.floats_everything(),
                    )
                })
                .collect();
            let by_id: std::collections::HashMap<layout::WinId, Window> = self.workspaces[idx]
                .stashed
                .iter()
                .filter_map(|(w, _)| Some((layout::window_state(w)?.id, w.clone())))
                .collect();
            // Windows parked in their fullscreen or maximise home: they float there.
            let parked = &self.fullscreen_origins;
            // Windows moved in earlier and not placed yet stay new to the rebuilt
            // layouts (a second move used to forget the first).
            let incoming: Vec<layout::WinId> = self.workspaces[idx]
                .layouts
                .values()
                .flat_map(|l| l.incoming())
                .collect();
            self.workspaces[idx].clear_layouts();
            let mut marks_changed = false;
            for (name, screen_kind, floats_all) in screen_kinds {
                let items = per_output.remove(&name).unwrap_or_default();
                let items = layout::redecide_snapshot(
                    items
                        .into_iter()
                        .map(|item| {
                            let undecided = floats_all || imported == Some(item.0);
                            (item, undecided)
                        })
                        .collect(),
                    |id| layout::undecided_floats(parked.contains_key(&id), by_id.get(&id)),
                );
                // No arrange runs for these windows until the workspace is activated,
                // and the next rebuild from the stash reads their marks: write back what
                // the new layout does with each one. Left as they were, a workspace
                // switched from Floating to Mixed while inactive still carried every
                // window's Floating mark, and the next rebuild (a window moved in from
                // the overview) floated them all again.
                for (id, _, mark) in layout::marks_under(screen_kind, &items) {
                    // A window parked in its fullscreen or maximise home keeps the mark
                    // its origin gave it, as in `arrange_all`.
                    if self.fullscreen_origins.contains_key(&id) {
                        continue;
                    }
                    if let Some(w) = by_id.get(&id) {
                        if layout::window_state(w).is_some_and(|s| s.placement != mark) {
                            layout::set_placement(w, mark);
                            marks_changed = true;
                        }
                    }
                }
                let out_area = self.work_area_for(&name);
                self.workspaces[idx].install_layout(
                    &name,
                    screen_kind,
                    layout::build(screen_kind, LayoutSnapshot { items }, out_area),
                );
            }
            if marks_changed {
                // Windows1 reports the marks; refreshed from an idle, as arrange_all
                // does, so it never runs in the middle of a caller's operation.
                let _ = self.loop_handle.insert_idle(|data| {
                    data.state.refresh_windows_snapshot();
                });
            }
            for id in incoming {
                self.note_incoming_id(idx, id);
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
        // A former maximise home is Floating already, but Super+G there is still the
        // user choosing that mode, which ends the home rule: let it through so the side
        // screens follow.
        let ws = &self.workspaces[self.active_workspace];
        let former_home = ws.opened_as_home
            && !ws.fullscreen_home
            && crate::state::layout_config().workspaces_only_on_primary;
        if already && !former_home {
            return;
        }
        self.set_workspace_layout_by_user(self.active_workspace, kind);
    }

    /// [`Self::set_workspace_layout`] for a mode the USER chose (`Workspaces1.SetLayout`,
    /// Super+T/M/G). A former maximise home, made ordinary by dragging its window out,
    /// is an ordinary workspace from the moment the user gives it a mode: the side
    /// screens follow it again, as "Same as the main screen" says. A live home
    /// keeps the rule, and internal rebuilds (a window moved in) never clear it.
    pub fn set_workspace_layout_by_user(&mut self, idx: usize, kind: LayoutKind) {
        let was = self.workspaces.get(idx).map(|ws| ws.kind);
        if let Some(ws) = self.workspaces.get_mut(idx) {
            if !ws.fullscreen_home {
                ws.opened_as_home = false;
            }
        }
        self.set_workspace_layout(idx, kind);
        if was.is_none_or(|was| was == kind) {
            return;
        }
        let shown = (idx == self.active_workspace).then(|| self.space.elements());
        let hidden = self.workspaces[idx].stashed.iter().map(|(w, _)| w);
        let windows = shown.into_iter().flatten().chain(hidden);
        let ids = windows.filter_map(|w| Some(layout::window_state(w)?.id));
        let ids: Vec<_> = ids.collect();
        self.note_anew(&ids);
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
        // A snapped float that tiles loses its snap in the arrange below, which
        // drops the record of every tile. A window whose role does not change
        // (Floating mode) keeps it.
        let floats_before = self.window_floats(&window);
        // The layout that holds the window toggles it (see `layout_output_for_window`).
        let out = self.layout_output_for_window(&window);
        self.with_layout_on(&out, |layout, space, area| {
            layout.toggle_float(space, area, &window)
        });
        // Remember the choice, but only when the layout made one: Floating, Rio and
        // pure Tiled ignore Super+F, and recording that would invent a choice.
        let floats_after = self.window_floats(&window);
        if floats_after != floats_before {
            layout::set_user_float(&window, Some(floats_after));
        }
        if floats_after && !floats_before {
            self.hold_picture(&window);
        }
        self.arrange_all();
        if let Some(state) = layout::window_state(&window) {
            if floats_after != floats_before {
                self.note_anew(&[state.id]);
            }
        }
        // Keep force_float consistent with this manual per-window choice: a window the
        // user just tiled is no longer force-floating (even if its app is pinned), so
        // the (frozen, now is_user_decided) flag matches reality.
        let pinned =
            layout::app_id_of(&window).is_some_and(|id| self.always_float_apps.contains(&id));
        let out = self.layout_output_for_window(&window);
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
        // The pin decides from now on, over any Super+F choice made before it, for
        // this app's windows everywhere. The stashed and minimised ones are re-decided
        // by the pin the next time their workspace is rebuilt from a floating layout,
        // which reads `force_float`: it has to follow the pin here, or a pinned app's
        // window would come back tiled.
        let elsewhere = self
            .workspaces
            .iter()
            .flat_map(|ws| ws.stashed.iter().map(|(w, _)| w))
            .chain(self.minimized.iter().map(|m| &m.window));
        for w in elsewhere {
            if layout::app_id_of(w).as_deref() == Some(app_id.as_str()) {
                layout::set_user_float(w, None);
                layout::set_force_float(w, now_float);
            }
        }
        let (mut floated, mut toggled) = (Vec::new(), Vec::new());
        for w in &matching {
            layout::set_user_float(w, None);
            layout::set_force_float(w, now_float);
            let Some(id) = layout::window_state(w).map(|s| s.id) else {
                continue;
            };
            // Target = what the layout WANTS now that force_float changed. On unpin this
            // is should_float, so a dialog / fixed-size window stays floating instead of
            // being wrongly tiled; on pin it's true.
            let out = self.layout_output_for_window(w);
            let ws = &self.workspaces[self.active_workspace];
            let desired = ws.layout(&out).is_some_and(|l| l.wants_float(w));
            let floats = ws.layout(&out).is_some_and(|l| l.floats(id));
            if floats != desired {
                self.with_layout_on(&out, |layout, space, area| {
                    layout.toggle_float(space, area, w)
                });
                toggled.push(id);
                if desired {
                    self.hold_picture(w);
                    floated.push(w.clone());
                }
            }
        }
        self.arrange_all();
        self.note_anew(&toggled);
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
        // pinned instead of moving it back.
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
        self.arrange_all_in_callback();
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
        // straight back (a 2560-wide browser dropped on a 1080-wide portrait
        // screen bounced to the primary). The hand-over above set `reconcile_exempt`
        // for exactly this; a same-screen drop needs none.
        self.arrange_all_in_callback();
        self.queue_redraw();
        // Tiles moved under a possibly-stationary cursor, but we're inside the grab's
        // pointer dispatch — defer the focus refresh to after it returns.
        self.needs_pointer_refresh = true;
    }

    /// A free move ended (a `MoveSurfaceGrab` released or cancelled): hand the window
    /// to the layout of the screen it now sits on. Until this, a float dropped on
    /// another screen stayed with the old screen's layout until some later arrange
    /// noticed, and a window dragged off a floating screen (whose layout tracks
    /// nothing) was adopted by nobody at all.
    ///
    /// Runs from an idle callback, never inside the grab: `arrange_all` can reach
    /// `refresh_pointer_focus` and `cancel_pointer_grab`, and touching the pointer
    /// from inside its own dispatch freezes the event loop.
    ///
    /// `from` is the screen the move started on, when known. A float dropped on a
    /// screen whose layout floats everything, or one that stays a float of its own
    /// screen's layout, does not hang over onto a neighbouring screen. Past a free
    /// edge it may, with part of it left to grab. Moved from another screen it is
    /// also shrunk to fit, the rule a hand-over follows.
    ///
    /// `to_snap` says that a snap follows right away. In its own Chill group the window then
    /// keeps the place from before the move.
    pub fn end_floating_move(&mut self, window: &Window, from: Option<&str>, to_snap: bool) {
        // A switch or close may have come first: only a live window still in the
        // active workspace's Space is handed over.
        if !window.alive() || !self.space.elements().any(|w| w == window) {
            return;
        }
        self.hand_over_float(window, from, to_snap);
        // The bar, the dock and Voice read where windows are from this list.
        self.refresh_windows_snapshot();
    }

    fn hand_over_float(&mut self, window: &Window, from: Option<&str>, to_snap: bool) {
        let Some(id) = layout::window_state(window).map(|s| s.id) else {
            return;
        };
        let Some(out) = self.output_under_window(window) else {
            return; // dropped between screens: reconcile picks it up later
        };
        let idx = self.active_workspace;
        // A workspace switch can come between the drop and this idle. Under
        // `layout.workspacesOnlyOnPrimary` a window on a side screen stays mapped,
        // while the layout that held it, the main screen's, stays with the workspace
        // that was left: a claim nothing would remove, so switching back left two
        // layouts owning the window. A mapped window belongs to the active
        // workspace only; drop such claims, keeping whether it floated there.
        let mut stale_floats = None;
        for (i, ws) in self.workspaces.iter_mut().enumerate() {
            if i == idx {
                continue;
            }
            for layout in ws.layouts.values_mut() {
                if layout.tracks(id) {
                    stale_floats.get_or_insert(layout.floats(id));
                    layout.forget(window);
                }
            }
        }
        let ws = &self.workspaces[idx];
        let target_kind = ws
            .kinds
            .get(&out)
            .copied()
            .unwrap_or_else(|| self.kind_for_output(idx, ws.kind, &out));
        if to_snap && target_kind == layout::LayoutKind::Chill && from == Some(&out) {
            return;
        }
        if let Some(floats) = ws
            .layout(&out)
            .filter(|l| l.tracks(id))
            .map(|l| l.floats(id))
        {
            // Already this screen's window. A float stays inside the screen; Chill
            // places its own windows when the drop makes room.
            if floats && target_kind != layout::LayoutKind::Chill {
                self.keep_dropped_float_on_screen(window, &out, false);
            }
            return;
        }
        let held_elsewhere = ws.layouts.values().any(|l| l.tracks(id)) || stale_floats.is_some();
        if !held_elsewhere && target_kind.floats_everything() {
            // A float from nowhere onto a screen where everything floats: no layout
            // takes it over, so nothing else keeps it off the neighbour.
            let moved_screens = from.is_some_and(|f| f != out);
            self.keep_dropped_float_on_screen(window, &out, moved_screens);
            return;
        }
        let dropped_at = self.space.element_location(window);
        if !self.hand_window_to_output_as(window, &out, stale_floats) {
            return;
        }
        // The user put this window somewhere, so it goes back there, moved just far
        // enough to lie inside the screen's work area at the size the adoption capped
        // it to. Restored as it was, a window wider than its new screen could have its
        // centre back on the old one once the client shrank, owned by no layout.
        if target_kind.floats_everything() {
            if let Some(loc) = dropped_at {
                let area = self.work_area_for(&out).rect;
                let size = layout::fit_within(layout::chill::size_ahead(window), area.size);
                let at = layout::clamp_into(loc, size, area);
                self.space.map_element(window.clone(), at, false);
            }
        }
        // The hand-over set this window's reconcile exemption: until its
        // client commits the size the hand-over asked for, reconcile must not file it
        // by its centre. A TILE always needs that, since its tile size is not committed
        // yet and on a narrow screen the old width can put its centre back on the
        // screen it came from. So does a float whose centre is not on its new
        // screen yet: one too big for that screen was clamped into it and still has
        // its old size, and one whose app has not drawn its new size: Chill can still move
        // it in its group, and with that the centre of the old picture. Any other float
        // already sits where reconcile would file it, so its entry goes (other windows keep
        // theirs).
        let now_tile = self.workspaces[idx]
            .layout(&out)
            .is_some_and(|l| l.tracks(id) && !l.floats(id));
        let settled = self.output_under_window(window).as_deref() == Some(out.as_str());
        let drawn = layout::chill::size_ahead(window) == window.geometry().size;
        if !now_tile && settled && drawn {
            self.reconcile_exempt.remove(&id);
        }
        self.arrange_all();
        self.queue_redraw();
        self.refresh_pointer_focus();
    }

    /// Keep a float that was just dropped on screen `out` off the other screens,
    /// and reachable past a free edge (`crate::screenfit::dropped_float_rect`).
    /// `resize` shrinks one larger than the work area; without it such a window
    /// keeps its size.
    fn keep_dropped_float_on_screen(&mut self, window: &Window, out: &str, resize: bool) {
        let Some(loc) = self.space.element_location(window) else {
            return;
        };
        // Its app can still have to draw the size from before it filled its screen.
        let size = layout::chill::size_ahead(window);
        if size.w <= 0 || size.h <= 0 {
            return;
        }
        let area = self.work_area_for(out).rect;
        let mut screen = None;
        let mut others = Vec::new();
        for o in self.layout_outputs() {
            let Some(geo) = self.space.output_geometry(&o) else {
                continue;
            };
            if o.name() == out {
                screen = Some(geo);
            } else {
                others.push(geo);
            }
        }
        let Some(screen) = screen else {
            return;
        };
        let fit = crate::screenfit::dropped_float_rect(loc, size, screen, area, &others, resize);
        if fit.size != size {
            if let Some(t) = window.toplevel() {
                t.with_pending_state(|st| {
                    layout::set_tiled_states(st, false); // a float owns its size
                    st.size = Some(fit.size);
                });
                t.send_pending_configure();
            }
        }
        if fit.loc != loc {
            self.space.map_element(window.clone(), fit.loc, false);
            self.queue_redraw();
        }
    }

    /// Move ONE window to workspace `target` (the overview drag's drop action; the
    /// future Windows1.MoveToWorkspace shares it). Handles every pairing of
    /// active/stashed source and target; a same-workspace drop is a no-op. The window
    /// keeps its current location. The overview stays as-is (the caller decides).
    pub fn move_window_to_workspace(&mut self, window: &Window, target: usize) {
        self.move_window_to(window, target, None);
    }

    /// [`Self::move_window_to_workspace`], a hidden one, on the screen `name`.
    pub(crate) fn move_window_to(&mut self, window: &Window, target: usize, name: Option<&str>) {
        let minimised = self.minimized.iter().find(|m| m.window == *window);
        let on = match minimised {
            Some(m) => Some(m.workspace_id),
            None => self
                .workspace_of(window)
                .map(|i| self.workspaces[i].stable_id),
        };
        let Some(chosen) = self.workspaces.get(target).map(|ws| ws.stable_id) else {
            tracing::warn!(target, "move_window_to: workspace out of range");
            return;
        };
        // The user chose its workspace: it stays there when its old screen returns, and when it
        // had one to itself so far.
        self.forget_away(window);
        if on != Some(chosen) {
            self.forget_home(window);
        }
        let on = self.screen_of_window(window);
        let name = name.filter(|name| on.as_ref().is_some_and(|on| on != name));
        if name.is_some() {
            self.forget_home_spot(window);
        }
        self.put_on_workspace(window, target, name, true);
    }

    /// The screen of a window that is open or on a hidden workspace.
    fn screen_of_window(&self, window: &Window) -> Option<String> {
        if self.space.elements().any(|w| w == window) {
            return Some(self.shown_screen(window));
        }
        let mut hidden = self.workspaces.iter().flat_map(|ws| &ws.stashed);
        let (_, loc) = hidden.find(|(w, _)| w == window)?;
        Some(self.stash_screen(window, *loc))
    }

    /// `window` gets the keyboard when the hidden workspace that it is on opens.
    pub(crate) fn comes_first(&mut self, window: &Window) {
        let has = |ws: &&mut layout::Workspace| ws.stashed.iter().any(|(w, _)| w == window);
        if let Some(ws) = self.workspaces.iter_mut().find(has) {
            ws.front = layout::window_state(window).map(|s| s.id);
        }
    }

    /// Move ONE window to the screen `name` (the overview drag's drop action). One from a
    /// hidden workspace leaves that and comes to the open one, unless it is on that screen
    /// already. Returns whether it moved. The caller arranges.
    pub(crate) fn move_window_to_screen(&mut self, window: &Window, name: &str) -> bool {
        let hidden = self.workspaces.iter().enumerate().find_map(|(i, ws)| {
            let stash = &ws.stashed;
            Some((i, stash.iter().position(|(w, _)| w == window)?))
        });
        // Without one it has closed or is minimised since the drag began.
        let Some(on) = self.screen_of_window(window) else {
            return false;
        };
        let Some(id) = layout::window_state(window).map(|s| s.id) else {
            return false;
        };
        if on == name {
            return false;
        }
        // The user chose its screen: it stays there when its old one returns. A snap and a
        // place in a layout are for the old one.
        self.forget_away(window);
        self.snap_forget(window);
        self.forget_home_spot(window);
        let mut floats = None;
        if let Some((i, j)) = hidden {
            // It stays on the open workspace, also when the hidden one was its own.
            self.forget_home(window);
            let ws = &mut self.workspaces[i];
            let (_, loc) = ws.stashed.remove(j);
            floats = layout::tracked_floats(ws.layouts.values().map(|l| &**l), id);
            for layout in ws.layouts.values_mut() {
                layout.forget(window);
            }
            self.space.map_element(window.clone(), loc, false);
        }
        let moved = self.hand_window_to_output_as(window, name, floats);
        if moved {
            self.fill_new_screen(window, name);
        }
        moved
    }

    /// [`Self::move_window_to_workspace`], when it was not the user who chose the workspace.
    pub(crate) fn send_to_workspace(&mut self, window: &Window, target: usize) {
        self.put_on_workspace(window, target, None, false);
    }

    /// `name`: the screen it goes to, if that is another one. `target` is hidden then. `first`:
    /// it gets the keyboard when `target` opens.
    fn put_on_workspace(
        &mut self,
        window: &Window,
        target: usize,
        name: Option<&str>,
        first: bool,
    ) {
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
        // where it will be restored. Nothing to map or unmap.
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
        if from == target && name.is_none() {
            return;
        }

        self.cancel_pointer_grab();
        // Another workspace places it afresh (a Floating one leaves it where a snap
        // put it): the snap does not follow.
        self.snap_forget(window);

        // If the departing window holds keyboard focus, it must not keep it while
        // hidden — typing would land on an invisible surface.
        let had_focus = in_active
            && self.seat.get_keyboard().and_then(|k| k.current_focus())
                == window.toplevel().map(|t| t.wl_surface().clone());

        // Whether its placement mark is a decision (see `layout::mark_is_decision`):
        // a layout where it is now tracks it, or the mark says tile. A window on its
        // fullscreen or maximise home is tracked by nothing there, and
        // its tile mark is what makes it a tile again. Read
        // before the detach forgets it.
        let decided = layout::window_state(window).is_some_and(|s| {
            layout::mark_is_decision(
                s.placement,
                self.workspaces[from]
                    .layouts
                    .values()
                    .any(|l| l.tracks(s.id)),
            )
        });

        // Detach from the source…
        let loc = if in_active {
            let loc = self.space.element_location(window).unwrap_or_default();
            let loc = self.unscrolled(window, loc);
            crate::grabs::resize_grab::cancel(window);
            self.forget_window_everywhere(window);
            self.space.unmap_elem(window);
            self.arrange_all();
            loc
        } else {
            let (i, j) = stash_pos.expect("checked above");
            let loc = self.unscrolled(window, self.workspaces[i].stashed[j].1);
            let (w, _) = self.workspaces[i].stashed.remove(j);
            for layout in self.workspaces[i].layouts.values_mut() {
                layout.forget(&w);
            }
            loc
        };

        let loc = match name {
            Some(name) => self.place_on_screen(window, loc, name),
            None => loc,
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
            // It is no longer the one that gets the keyboard when the overview closes.
            self.pending_map_focus.take_if(|new| new == window);
            if first {
                // Before the end of this, which can open `target`.
                self.comes_first(window);
            }
            // Deactivate while stashed, mirroring activate_workspace's stash path.
            window.set_activated(false);
            if let Some(t) = window.toplevel() {
                t.send_pending_configure();
            }
            self.join_hidden(target, window, loc, decided);
            self.note_incoming(target, window);
        }

        // Re-anchor keyboard focus if the moved window had it: the new top window on
        // the ACTIVE workspace (or nothing), mirroring a workspace switch.
        if had_focus {
            let top = self.space.elements().last().map(|w| self.answering(w));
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
        // No button event has to follow: Escape can end a grab too.
        if self.needs_pointer_refresh {
            self.snap_refresh_pointer_soon();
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

    /// Before a press goes out: the refresh that still waits for its idle. The event loop can
    /// hand over a key that ends a grab, or a new picture, and this press in one turn. An open
    /// menu goes by it too: smithay asks whose window the press is for.
    pub(crate) fn refresh_pointer_before_press(&mut self) {
        let waits = self.needs_pointer_refresh || self.snap.refresh_pointer;
        let pointer = self.seat.get_pointer();
        let held = pointer.is_some_and(|p| p.is_grabbed() && !crate::popupfocus::menu_has(&p));
        self.needs_pointer_refresh = waits && held;
        if waits && !held {
            self.refresh_pointer_focus();
        }
    }

    /// After a button event: the refresh that could not be done while a grab had the
    /// pointer, unless one still has it.
    pub(crate) fn refresh_pointer_after_button(&mut self) {
        let grabbed = self.seat.get_pointer().is_some_and(|p| p.is_grabbed());
        if self.needs_pointer_refresh && !grabbed {
            self.needs_pointer_refresh = false;
            self.refresh_pointer_focus();
        }
        self.dialog_after_press();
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
            // A locked pointer must not get wl_pointer.motion. If the same
            // surface is still under it there is nothing to refresh.
            if self.constraint_lock_holds(under.as_ref().map(|(s, _)| s)) {
                return;
            }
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
            // The window under a locked pointer may have moved or gone.
            self.constraint_queue_refresh();
        }
    }

    /// A GPU loss froze the screens. Release held repeating keys (see
    /// `release_held_keys`) and hold the keyboard with a [`FreezeGrab`], so
    /// no focus change, say onto a window mapped meanwhile, happens while the
    /// user cannot see it. A focus change also tells the new client which
    /// keys are down.
    pub(crate) fn start_input_freeze(&mut self) {
        if self.locked() {
            return;
        }
        self.interrupt_voice();
        self.release_held_keys();
        // A touchpad gesture in flight stops where the freeze begins: a shell
        // swipe springs back instead of switching behind the frozen picture on
        // release, and an app's gesture gets a cancelled end.
        self.gesture_abort();
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        if !self.freeze_grab {
            // An open menu holds the keyboard with its own grab, and Smithay
            // has no way to hand that grab back after this one. Close the
            // menu, as a system modal taking the seat does.
            self.dismiss_popup_grab();
            self.cancel_switcher();
            self.focus_after_freeze = None;
            self.freeze_grab = true;
            let start = smithay::input::keyboard::GrabStartData {
                focus: keyboard.current_focus(),
            };
            keyboard.set_grab(self, FreezeGrab { start }, SERIAL_COUNTER.next_serial());
        }
    }

    /// The screens show new pixels again: release the keyboard and apply the
    /// last focus change asked for meanwhile.
    pub(crate) fn end_input_freeze(&mut self) {
        if self.panel_shows() || crate::udev::frozen_now(self) {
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
            let target = self
                .focus_after_freeze
                .clone()
                .unwrap_or_else(|| keyboard.current_focus());
            let drawable =
                target.is_none_or(|surface| crate::udev::surface_drawable(self, &surface));
            // The check lost a context again: the freeze holds until that
            // GPU rebuilds.
            if crate::udev::frozen_now(self) {
                return;
            }
            keyboard.unset_grab(self);
            self.freeze_grab = false;
            let asked = self.focus_after_freeze.take();
            let drawable = if asked.is_none() && self.popup_focus_return.is_some() {
                // A menu closed meanwhile.
                self.popup_closed();
                let now = keyboard.current_focus();
                now.is_none_or(|surface| crate::udev::surface_drawable(self, &surface))
            } else {
                drawable
            };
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
            smithay::input::keyboard::KeyboardTarget::modifiers(
                &surface,
                &seat,
                self,
                mods,
                SERIAL_COUNTER.next_serial(),
            );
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
        let serial = SERIAL_COUNTER.next_serial();
        let time = self.start_time.elapsed().as_millis() as u32;
        for key in self.held_repeating_keys() {
            keyboard.input_forward(
                self,
                key,
                smithay::backend::input::KeyState::Released,
                serial,
                time,
                false,
            );
        }
    }

    /// The held keys that a client may repeat. It never got the press of a frozen key,
    /// and that may be a letter of a password for the memory warning.
    pub(crate) fn held_repeating_keys(&mut self) -> Vec<smithay::input::keyboard::Keycode> {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return Vec::new();
        };
        let mut held = keyboard.pressed_keys();
        held.retain(|key| {
            let code = key.raw();
            !self.voice.owns_code(code) && !self.frozen_keys.iter().any(|(_, c)| *c == code)
        });
        keyboard.with_xkb_state(self, |ctx| {
            let Ok(xkb) = ctx.xkb().lock() else {
                return Vec::new();
            };
            // SAFETY: the keymap is only read.
            let keymap = unsafe { xkb.keymap() };
            held.iter()
                .copied()
                .filter(|key| keymap.key_repeats(*key))
                .collect()
        })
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
        // A locked pointer that did not move gets no wl_pointer.motion.
        if location == pos && self.constraint_lock_holds(under.as_ref().map(|(s, _)| s)) {
            return;
        }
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
        if location != pos {
            self.screencopy_cursor_moved(pos, location);
            self.queue_redraw();
        }
    }

    /// Remove a destroyed toplevel's window from the active space and from every
    /// inactive-workspace stash, matched by its surface.
    pub fn remove_window(&mut self, surface: &WlSurface) {
        self.forget_away_surface(surface);
        // The window's last picture shrinks away, when it was on screen: a window
        // closed on another workspace has no picture worth showing here.
        let mapped = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .cloned();
        let had_focus = self
            .seat
            .get_keyboard()
            .and_then(|k| k.current_focus())
            .is_some_and(|f| f == *surface);
        let parent = mapped.as_ref().and_then(|w| w.toplevel()?.parent());
        let screen = mapped.as_ref().and_then(|w| self.output_under_window(w));
        if let Some(id) = mapped
            .as_ref()
            .and_then(|w| crate::layout::window_state(w).map(|s| s.id))
        {
            self.note_window_removed(id);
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
        let was_mapped = window.is_some();
        if let Some(window) = window {
            // Let the active layout forget it, then unmap from the
            // authoritative Space, then re-arrange so the survivors fill the freed
            // space.
            self.forget_window_everywhere(&window);
            self.space.unmap_elem(&window);
            self.arrange_all();
            self.queue_redraw();
            // The survivors may have moved under a pointer that did not (a
            // tiled reflow, Chill closing the gap): hit-test again, or the next
            // click goes to the window that used to be there. This runs
            // from the client's destroy request, never inside a grab callback.
            self.refresh_pointer_focus();
        }
        // A minimised window is in neither the Space nor a stash; every caller of
        // this reaper must drop its record too, or closes would grow the list
        // forever. toplevel_destroyed also clears its fullscreen origin.
        let mut removed_ids = Vec::new();
        self.minimized.retain(|m| {
            let dead = m
                .window
                .toplevel()
                .is_some_and(|t| t.wl_surface() == surface);
            if dead {
                if let Some(st) = crate::layout::window_state(&m.window) {
                    removed_ids.push(st.id);
                }
            }
            !dead
        });
        // Reap from every inactive workspace's stash too (Space::refresh only reaps
        // the active space). Each reaped window is
        // forgotten by ITS workspace's layout first, so a non-floating layout
        // doesn't retain dead per-window state.
        for ws in &mut self.workspaces {
            let stashed = std::mem::take(&mut ws.stashed);
            for (w, loc) in stashed {
                if w.toplevel().is_some_and(|t| t.wl_surface() == surface) {
                    if let Some(st) = crate::layout::window_state(&w) {
                        removed_ids.push(st.id);
                    }
                    for layout in ws.layouts.values_mut() {
                        layout.forget(&w);
                    }
                } else {
                    ws.stashed.push((w, loc));
                }
            }
        }
        if !was_mapped && removed_ids.is_empty() {
            crate::layout::chill::window_gone();
        }
        for id in removed_ids {
            self.note_window_removed(id);
        }
        if had_focus {
            self.focus_after_close(parent, screen);
        }
        self.refresh_windows_snapshot(); // a window is gone (Windows1)
    }

    /// The window that had the keyboard is gone. Its parent takes over if it was
    /// a dialog, then the top window of the same screen, then the top of all.
    fn focus_after_close(&mut self, parent: Option<WlSurface>, screen: Option<String>) {
        // Clear it first. `focus_new_window` refuses under a modal and waits
        // while the overview or a keyboard layer is up.
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
        }
        let next = {
            let windows = || self.space.elements().rev().filter(|w| w.alive());
            let is_parent = |w: &&Window| {
                w.toplevel()
                    .is_some_and(|t| Some(t.wl_surface()) == parent.as_ref())
            };
            windows()
                .find(is_parent)
                .or_else(|| {
                    windows().find(|w| screen.is_some() && self.output_under_window(w) == screen)
                })
                .or_else(|| windows().next())
                .cloned()
        };
        if let Some(window) = next {
            self.focus_new_window(&window);
        }
    }

    /// The workspace made for window `id`, while the window is on it, minimised or not.
    fn home_index(&self, id: layout::WinId) -> Option<usize> {
        let is = |w: &Window| layout::window_state(w).is_some_and(|s| s.id == id);
        self.workspaces.iter().enumerate().position(|(i, ws)| {
            ws.fullscreen_home
                && (ws.stashed.iter().any(|(w, _)| is(w))
                    || i == self.active_workspace && self.space.elements().any(is)
                    || self
                        .minimized
                        .iter()
                        .any(|m| m.workspace_id == ws.stable_id && is(&m.window)))
        })
    }

    /// Put the empty workspace window `id` came from back in the row and tell the
    /// bar. The window returns to it or is about to close.
    pub(crate) fn unpark_origin(&mut self, id: layout::WinId) {
        let (len, index) = (self.workspaces.len(), self.active_workspace);
        self.insert_parked_origin(id);
        if self.workspaces.len() == len {
            return;
        }
        // [`Self::ensure_workspace_invariant`] reports what it changes, and the row
        // may be right already when it looks.
        let (count, active) = (self.workspaces.len() as u32, self.active_workspace as u32);
        self.shared.set_workspace_count(count);
        self.shared.set_active(active);
        if let Some(tx) = &self.bus_signal_tx {
            let _ = tx.send(crate::bus::BusSignal::WorkspacesChanged(count));
            if self.active_workspace != index {
                let _ = tx.send(crate::bus::BusSignal::ActiveChanged(active));
            }
        }
        self.publish_layouts();
    }

    /// The change to the row alone: the empty workspace goes just before the
    /// window's own one.
    fn insert_parked_origin(&mut self, id: layout::WinId) {
        let Some(origin) = self.fullscreen_origins.get(&id) else {
            return;
        };
        let parked = |w: &layout::Workspace| w.stable_id == *origin;
        let Some(at) = self.parked_origins.iter().position(parked) else {
            return;
        };
        let origin = self.parked_origins.remove(at);
        let at = self.home_index(id).unwrap_or(self.active_workspace);
        self.workspaces.insert(at, origin);
        self.active_workspace += usize::from(at <= self.active_workspace);
    }

    /// Enforce the workspace-counting policy. Idempotent and cheap; called
    /// after anything that changes the window population or the active index.
    ///
    /// Dynamic: empty workspaces collapse, except the ACTIVE one (it collapses
    /// when left) and one trailing empty. While the active one is empty it is
    /// that one, and the next appears once a window opens on it. The empty origin
    /// of a maximised or fullscreen window waits outside the row. A
    /// [`Workspace::fullscreen_home`] that lost its window collapses even at
    /// the tail. Fixed(n): exactly n workspaces, and the homes on top of them;
    /// shrinking folds the removed workspaces' windows into the last kept one.
    pub fn ensure_workspace_invariant(&mut self) {
        if self.workspace_invariant_running {
            return; // activate_workspace inside the FIXED branch re-enters
        }
        self.workspace_invariant_running = true;
        let before = self.workspaces.len();
        let index_before = self.active_workspace;
        // Composition, not just count: the Dynamic branch can drop the emptied
        // active workspace AND append a fresh spare in one pass — same length,
        // different workspaces — and the published layout list must follow.
        let ids_before: Vec<u64> = self.workspaces.iter().map(|w| w.stable_id).collect();
        // An ACTIVE but emptied fullscreen home (its window died) must not
        // linger as a ghost: step off it first so compaction can take it.
        if self.workspaces[self.active_workspace].fullscreen_home
            && !self.workspace_occupied(self.active_workspace)
        {
            if let Some(fallback) =
                emptied_home_fallback(self.active_workspace, self.workspaces.len())
            {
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
                // Workspaces of a maximised or fullscreen window come and go on
                // top of the number the user chose.
                let count = count.clamp(1, 16);
                // Every origin counts here, and none comes back later on top.
                if !self.parked_origins.is_empty() {
                    let away: Vec<_> = self.fullscreen_origins.keys().copied().collect();
                    for id in away {
                        self.insert_parked_origin(id);
                    }
                }
                let pinned: std::collections::HashSet<u64> =
                    self.fullscreen_origins.values().copied().collect();
                for i in (0..self.workspaces.len()).rev() {
                    let ws = &self.workspaces[i];
                    if ws.fullscreen_home
                        && i != self.active_workspace
                        && !pinned.contains(&ws.stable_id)
                        && !self.workspace_occupied(i)
                    {
                        self.workspaces.remove(i);
                        self.active_workspace -= usize::from(i < self.active_workspace);
                    }
                }
                let ordinary = |all: &[crate::layout::Workspace]| -> Vec<usize> {
                    (0..all.len())
                        .filter(|&i| !all[i].fullscreen_home)
                        .collect()
                };
                let row = ordinary(&self.workspaces);
                if row.iter().skip(count).any(|&i| i == self.active_workspace) {
                    self.activate_workspace(row[count - 1] as u32);
                }
                // A prompt or the lock screen can hold it there. Its windows are in the
                // space, not in its stash, so none goes until it is over.
                let row = ordinary(&self.workspaces);
                let held = row.iter().skip(count).any(|&i| i == self.active_workspace);
                for &gone in row.iter().skip(count).rev().filter(|_| !held) {
                    self.unscroll(gone, |_, _| true);
                    let ws = self.workspaces.remove(gone);
                    self.active_workspace -= usize::from(gone < self.active_workspace);
                    // Its minimised windows fold like its stashed ones: they restore
                    // into the last workspace kept, not whichever is active by then.
                    let last = row[count - 1];
                    let keep = self.workspaces[last].stable_id;
                    for m in &mut self.minimized {
                        if m.workspace_id == ws.stable_id {
                            m.workspace_id = keep;
                        }
                    }
                    for origin in self.fullscreen_origins.values_mut() {
                        if *origin == ws.stable_id {
                            *origin = keep;
                        }
                    }
                    // Fold the removed workspace's windows into the last kept
                    // one (GNOME's static-workspace behaviour on shrink).
                    for (w, loc) in ws.stashed {
                        if w.alive() {
                            let decided = layout::window_state(&w).is_some_and(|s| {
                                layout::mark_is_decision(
                                    s.placement,
                                    ws.layouts.values().any(|l| l.tracks(s.id)),
                                )
                            });
                            self.adopt_window_into(last, w, loc, decided);
                        }
                    }
                }
                for _ in ordinary(&self.workspaces).len()..count {
                    self.workspaces.push(crate::layout::Workspace::new_of(
                        crate::state::layout_config().new_workspaces,
                    ));
                }
            }
            crate::workspace::WorkspacePolicy::Dynamic => {
                // A fullscreened window must be able to come HOME. Its empty origin
                // leaves the row and waits for it, or stays while the window is on no
                // home that could show its place.
                let origins: std::collections::HashSet<u64> =
                    self.fullscreen_origins.values().copied().collect();
                let pinned: std::collections::HashSet<u64> = self
                    .fullscreen_origins
                    .iter()
                    .filter(|(id, _)| self.home_index(**id).is_none())
                    .map(|(_, origin)| *origin)
                    .collect();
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
                self.parked_origins
                    .retain(|w| origins.contains(&w.stable_id));
                for (ws, keep) in std::mem::take(&mut self.workspaces).into_iter().zip(keep) {
                    if keep {
                        self.workspaces.push(ws);
                    } else if origins.contains(&ws.stable_id) {
                        self.parked_origins.push(ws);
                    }
                }
                if self.workspaces.is_empty() {
                    self.workspaces.push(crate::layout::Workspace::new_of(
                        crate::state::layout_config().new_workspaces,
                    ));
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
                    self.workspaces.push(crate::layout::Workspace::new_of(
                        crate::state::layout_config().new_workspaces,
                    ));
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
        let composition_changed = now != before
            || self
                .workspaces
                .iter()
                .map(|w| w.stable_id)
                .ne(ids_before.iter().copied());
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
            if self.overview.showing {
                // Cleanup only removes slots or appends a spare. The first
                // mismatch marks the removed card in the previous frame.
                let removed = ids_before
                    .iter()
                    .enumerate()
                    .find(|(i, id)| self.workspaces.get(*i).is_none_or(|w| w.stable_id != **id));
                if let Some((index, &id)) = removed {
                    let screens = &mut self.overview.spread.screens;
                    for screen in screens.values_mut() {
                        screen.row_stale = true;
                    }
                    if let Some(slide) = &mut self.ws_slide {
                        let sampled = screens
                            .values()
                            .map(|s| s.sampled())
                            .max()
                            .unwrap_or_default();
                        slide.picker_slot_removed(index, id, self.start_time + sampled);
                    }
                }
            }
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
    ///
    /// With `layout.workspacesOnlyOnPrimary` the windows on the other screens
    /// stay through every switch and belong to no workspace. Counting them made
    /// an empty workspace look used, so a second empty one appeared beside it.
    fn workspace_occupied(&self, idx: usize) -> bool {
        self.workspace_occupied_as(
            idx,
            crate::state::layout_config().workspaces_only_on_primary,
        )
    }

    pub(crate) fn workspace_occupied_as(&self, idx: usize, only_primary: bool) -> bool {
        let primary = self.layout_output_name();
        // A minimised window still belongs to its workspace; collapsing that
        // workspace would leave it nowhere to be restored to.
        let stable = self.workspaces[idx].stable_id;
        let minimised_here = self.minimized.iter().any(|m| {
            m.workspace_id == stable && m.window.alive() && (!only_primary || m.output == primary)
        });
        if minimised_here {
            return true;
        }
        if idx != self.active_workspace {
            return self.workspaces[idx].stashed.iter().any(|(w, _)| w.alive());
        }
        self.space.elements().any(|w| {
            if !only_primary || self.lives_on_main(w) {
                return true;
            }
            // Until its client draws the new size, a window can have its centre on
            // the next screen. Its tile says it lives here.
            layout::window_state(w).is_some_and(|st| {
                self.workspaces[idx]
                    .layout(&primary)
                    .is_some_and(|l| l.tracks(st.id))
            })
        })
    }

    /// Attach `window` to workspace `target` at `loc` — into the live Space
    /// when `target` is active, else into its stash and the layout there.
    fn adopt_window_into(
        &mut self,
        target: usize,
        window: smithay::desktop::Window,
        loc: smithay::utils::Point<i32, smithay::utils::Logical>,
        decided: bool,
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
            // `decided`: whether a layout where it came from decided its placement
            // (see `join_hidden`).
            self.workspaces[target].stashed.push((window.clone(), loc));
            self.join_hidden(target, &window, loc, decided);
            self.note_incoming(target, &window);
        }
    }

    /// The layouts of inactive workspace `target` were just rebuilt from its
    /// stash and see `window` as one they already had: say it is new there, so a
    /// layout that places arrivals (Chill) does so on activation.
    fn note_incoming(&mut self, target: usize, window: &smithay::desktop::Window) {
        if let Some(id) = layout::window_state(window).map(|s| s.id) {
            self.note_incoming_id(target, id);
        }
    }

    fn note_incoming_id(&mut self, target: usize, id: layout::WinId) {
        for l in self.workspaces[target].layouts.values_mut() {
            l.note_incoming(id);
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

    /// The stable id of the workspace window `id` is on.
    fn workspace_id_of(&self, id: layout::WinId) -> Option<u64> {
        let is = |w: &Window| layout::window_state(w).is_some_and(|s| s.id == id);
        if self.space.elements().any(is) {
            return self
                .workspaces
                .get(self.active_workspace)
                .map(|w| w.stable_id);
        }
        self.workspaces
            .iter()
            .find(|ws| ws.stashed.iter().any(|(w, _)| is(w)))
            .map(|w| w.stable_id)
    }

    /// How far a workspace `offset` screens away is drawn from its place on the
    /// screen named `output`.
    fn slide_shift(&self, output: &str, offset: f64) -> Point<i32, Logical> {
        let Some(output) = self.space.outputs().find(|o| o.name() == output) else {
            return Point::default();
        };
        let size = self.space.output_geometry(output).unwrap_or_default().size;
        crate::overview::slide_tile(self.strip_edge_for(output), size, offset).loc
    }

    /// Another switch came in while a window moved along with the slide. It goes
    /// on from where it is drawn: off the screen with its workspace, or back.
    fn carry_home(&mut self, mut home: crate::home_move::HomeMove, progress: f64) {
        let Some(side) = self
            .workspace_id_of(home.id)
            .and_then(|ws| self.ws_slide.as_ref()?.side_of(ws))
        else {
            return;
        };
        let mut to = home.rest;
        to.loc += self.slide_shift(&home.output, side as f64);
        home.turn(to, progress);
        if let Some(slide) = self.ws_slide.as_mut() {
            slide.home = Some(home);
        }
    }

    /// Where `window` is drawn on `output` now, and its last picture. Taken
    /// before the activation, which moves the window and aims the slide anew.
    /// None when it is not on screen, which then shows no move either.
    fn home_source(
        &mut self,
        window: &Window,
        id: layout::WinId,
        output: &str,
    ) -> Option<(
        Rectangle<i32, Logical>,
        Option<crate::home_move::OldPicture>,
    )> {
        let picture = self
            .polish
            .snapshots
            .remove(&(id, output.to_string()))
            .map(crate::home_move::OldPicture::new);
        let actual = self.space.element_geometry(window)?;
        let now = std::time::Instant::now();
        let mut rect = self.polish.peek_rect(id, actual, now);
        if let Some(slide) = self.ws_slide.as_ref().filter(|s| s.shows_on(output, now)) {
            if slide.home.as_ref().is_some_and(|h| h.id == id) {
                return Some((slide.home_rect(now)?, picture));
            }
            let active = self.workspaces.get(self.active_workspace)?.stable_id;
            let (_, offset) = slide
                .visible(now)
                .into_iter()
                .find(|(ws, _)| *ws == active)?;
            rect.loc += self.slide_shift(output, offset);
        }
        Some((rect, picture))
    }

    /// Let `window` travel from `source` to its place with the slide that
    /// [`Self::activate_workspace`] just started.
    fn move_with_slide(
        &mut self,
        window: &Window,
        id: layout::WinId,
        source: Option<(
            Rectangle<i32, Logical>,
            Option<crate::home_move::OldPicture>,
        )>,
        output: String,
    ) {
        // The slide owns this move. A later desktop frame must not replay
        // the old layout glide or the tail of an open animation.
        self.polish.forget(id);
        let (Some((from, picture)), Some(mut to)) = (source, self.space.element_geometry(window))
        else {
            return;
        };
        if self.overview.showing {
            return;
        }
        if let Some(size) = window
            .toplevel()
            .and_then(|t| t.with_pending_state(|s| s.size))
        {
            if size.w > 0 && size.h > 0 && size != to.size {
                to.size = size;
                self.polish.home_resize = Some((id, to));
            }
        }
        if !self.window_animations() {
            // The window jumps, so its workspace does too.
            self.ws_slide = None;
        }
        if from.is_empty() {
            return;
        }
        if let Some(slide) = self.ws_slide.as_mut() {
            slide.home = Some(crate::home_move::HomeMove {
                id,
                output,
                from,
                to,
                rest: to,
                picture,
            });
        }
    }

    /// macOS-style fullscreen: move `window` into a NEW workspace of its own
    /// (inserted right after the active one) and switch to it. Returns whether
    /// the window moved.
    pub fn fullscreen_to_new_workspace(
        &mut self,
        window: &Window,
        home_output: &smithay::output::Output,
        destination: Rectangle<i32, Logical>,
    ) -> bool {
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
        // window's centre (`WorkspaceCore::home_output_for`) BEFORE this move, since the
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
        // The others that are away can be back before it is. The neighbours of those from
        // another workspace are not here.
        let stays = |(_, spot): &(_, &layout::Spot)| !matches!(spot, layout::Spot::Moved);
        let away = self.home_spots.iter().filter(stays);
        let mut away: Vec<_> = away.map(|(id, spot)| (*id, spot)).collect();
        away.sort_by_key(|(id, _)| *id);
        let mut layouts = self.workspaces[self.active_workspace].layouts.values_mut();
        if let Some(spot) = layouts.find_map(|l| l.spot(&self.space, st.id, &away)) {
            self.home_spots.insert(st.id, spot);
        }
        // The placement it leaves with, and whether that was a decision here,
        // restored on the way back (see `WindowState::home_placement`).
        let tracked = self.workspaces[self.active_workspace]
            .layouts
            .values()
            .any(|l| l.tracks(st.id));
        layout::set_home_placement(
            window,
            Some((
                st.placement,
                layout::mark_is_decision(st.placement, tracked),
            )),
        );

        let insert_at = self.active_workspace + 1;
        let mut home = crate::layout::Workspace::new_floating();
        home.fullscreen_home = true;
        home.opened_as_home = true;
        let home_id = home.stable_id;
        let source = self.home_source(window, st.id, &home_output.name());
        let drawn = window.geometry().size;
        if drawn != destination.size {
            let held = layout::Held {
                drawn,
                sized: true,
                old_picture: false,
            };
            self.reconcile_exempt.insert(st.id, held);
        }
        self.forget_window_everywhere(window);
        self.space.unmap_elem(window);
        home.stashed.push((window.clone(), destination.loc));
        self.workspaces.insert(insert_at, home);
        self.shared
            .set_workspace_count(self.workspaces.len() as u32);
        if let Some(tx) = &self.bus_signal_tx {
            let _ = tx.send(crate::bus::BusSignal::WorkspacesChanged(
                self.workspaces.len() as u32,
            ));
        }
        self.activate_workspace(insert_at as u32);
        self.move_with_slide(window, st.id, source, home_output.name());
        // A live system modal can refuse the switch; in that case the old
        // workspace stays visible and needs its remaining windows arranged.
        if self.workspaces[self.active_workspace].stable_id != home_id
            && self.space.elements().next().is_some()
        {
            self.arrange_all();
        }
        true
    }

    /// `window` is on a screen that has no workspaces now, so it no longer has one
    /// of its own to come back from. The one it had is an ordinary workspace from
    /// here on, which goes once it is empty and left. A fixed number of workspaces
    /// has no room for one more, so there it stays temporary.
    pub(crate) fn leave_home(&mut self, window: &Window) {
        let Some(id) = layout::window_state(window).map(|s| s.id) else {
            return;
        };
        if self.forget_home(window) && self.workspace_policy == WorkspacePolicy::Dynamic {
            if let Some(home) = self.home_index(id) {
                self.workspaces[home].fullscreen_home = false;
            }
        }
    }

    /// The user moved `window` to another screen. If it has a workspace to itself, it still goes
    /// back to the one before, but not to its place in the layout there.
    fn forget_home_spot(&mut self, window: &Window) {
        let id = layout::window_state(window).map(|s| s.id);
        if let Some(id) = id.filter(|id| self.fullscreen_origins.contains_key(id)) {
            self.home_spots.insert(id, layout::Spot::Moved);
        }
    }

    /// `window` does not go back to where it was before it had a workspace to itself. Returns
    /// whether it had one.
    fn forget_home(&mut self, window: &Window) -> bool {
        let Some(id) = layout::window_state(window).map(|s| s.id) else {
            return false;
        };
        self.home_spots.remove(&id);
        if self.fullscreen_origins.remove(&id).is_none() {
            return false;
        }
        self.maximize_homes.remove(&id);
        layout::take_home_placement(window);
        true
    }

    /// [`Self::leave_home`] for every window that reached a screen without
    /// workspaces another way: the user chose another main screen. One whose own
    /// screen is gone for now goes back to it, so it keeps its home.
    pub(crate) fn leave_side_screen_homes(&mut self) {
        if self.fullscreen_origins.is_empty()
            || !crate::state::layout_config().workspaces_only_on_primary
            || self.unconfirmed.is_some()
        {
            return;
        }
        let moved: Vec<Window> = self
            .space
            .elements()
            .filter(|w| {
                layout::window_state(w).is_some_and(|s| {
                    self.fullscreen_origins.contains_key(&s.id)
                        && !self.reconcile_exempt.contains_key(&s.id)
                        && !self.away.contains_key(&s.id)
                }) && !self.lives_on_main(w)
            })
            .cloned()
            .collect();
        for window in moved {
            self.leave_home(&window);
        }
    }

    /// Bring `window` back to the workspace it came from and activate it.
    /// When `restore` holds a pre-fullscreen placement, apply its location,
    /// snap record, and reconcile exemption before activating so the target
    /// workspace arranges once with the final geometry. Returns whether the
    /// workspace switch already arranged, redrew, and refreshed the snapshot.
    pub(crate) fn return_from_fullscreen_workspace_with(
        &mut self,
        window: &Window,
        restore: Option<(Rectangle<i32, Logical>, Option<crate::snap::SnapRecord>)>,
    ) -> bool {
        let Some(st) = layout::window_state(window) else {
            return false;
        };
        self.maximize_homes.remove(&st.id);
        self.unpark_origin(st.id);
        let spot = self.home_spots.remove(&st.id);
        let joins = matches!(spot, Some(layout::Spot::Moved));
        let spot = spot.filter(|_| !joins);
        let Some(origin_id) = self.fullscreen_origins.remove(&st.id) else {
            return false;
        };
        if !window.alive() {
            self.ensure_workspace_invariant();
            return false;
        }
        let target = self
            .workspaces
            .iter()
            .position(|w| w.stable_id == origin_id)
            .unwrap_or(0); // origins are pinned or parked; 0 is a never-panic fallback
                           // Back as the tile or float it left as, whatever its home made of it; decided
                           // again if that was only the mark of a workspace that floated everything.
        let left_as = layout::take_home_placement(window);
        if let Some((placement, _)) = left_as {
            layout::set_placement(window, placement);
        }
        let recorded = left_as.map(|(_, decided)| decided);

        if self.minimized.iter().any(|m| &m.window == window) {
            self.send_to_workspace(window, target);
            self.activate_workspace(target as u32);
            self.ensure_workspace_invariant();
            return false;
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
                None => return false,
            }
        };
        if from == target {
            if self.active_workspace != target {
                self.activate_workspace(target as u32);
            }
            return false;
        }

        self.cancel_pointer_grab();
        self.snap_forget(window);

        let decided = layout::window_state(window).is_some_and(|s| {
            layout::move_keeps_mark(
                recorded,
                s.placement,
                self.workspaces[from]
                    .layouts
                    .values()
                    .any(|l| l.tracks(s.id)),
            )
        });

        let output = self.output_name_for_window(window);
        let source = self.home_source(window, st.id, &output);
        let cur_loc = if in_active {
            let loc = self.space.element_location(window).unwrap_or_default();
            crate::grabs::resize_grab::cancel(window);
            self.forget_window_everywhere(window);
            self.space.unmap_elem(window);
            loc
        } else {
            let (i, j) = stash_pos.expect("checked above");
            let (w, loc) = self.workspaces[i].stashed.remove(j);
            for layout in self.workspaces[i].layouts.values_mut() {
                layout.forget(&w);
            }
            loc
        };

        let has_restore = restore.is_some();
        let restore_snap = restore.as_ref().is_some_and(|(_, s)| s.is_some());
        let loc = match restore {
            Some((rect, snap)) => {
                if snap.is_some() {
                    crate::snap::set_snap_record(window, snap);
                }
                self.hold_on_screen(window, rect.size);
                rect.loc
            }
            None => cur_loc,
        };

        if target == self.active_workspace {
            self.space.map_element(window.clone(), loc, false);
            if has_restore {
                let floats = layout::window_state(window)
                    .filter(|_| decided)
                    .map(|s| matches!(s.placement, layout::Placement::Floating));
                self.hand_back(window, floats, spot.as_ref());
            } else {
                let (out, at) = self.layout_target_at(window, loc);
                self.with_layout_in(&out, at, |layout, space, area| {
                    layout.map_new(space, area, window.clone())
                });
            }
            if restore_snap {
                self.cancel_pending_centre(window);
            }
            self.arrange_all();
            self.keep_behind_focused(window);
            self.queue_redraw();
            self.refresh_pointer_focus();
            self.refresh_windows_snapshot();
            self.ensure_workspace_invariant();
            return true;
        }

        // Put `window` in `target`'s stash at its restored location without
        // sending a transient deactivated configure before activating `target`.
        self.workspaces[target].stashed.push((window.clone(), loc));
        let known = decided || spot.is_some();
        if !known || !self.put_back_hidden(target, window, loc, spot.as_ref()) {
            self.join_hidden(target, window, loc, decided);
        }
        if !has_restore || joins {
            self.note_incoming(target, window);
        }
        // Let stack and scrolling layouts select the returning window before
        // `activate_workspace` runs its single arrange pass.
        for layout in self.workspaces[target].layouts.values_mut() {
            layout.focus(st.id);
        }
        // That pass can raise the tiles that move above it.
        self.workspaces[target].front = Some(st.id);
        if self.workspace_held() {
            // The workspace opens when the prompt or the lock screen is gone.
            window.set_activated(false);
            if let Some(t) = window.toplevel() {
                t.send_pending_configure();
            }
            self.queue_redraw();
            self.refresh_windows_snapshot();
            return true;
        }
        self.activate_workspace(target as u32);
        self.move_with_slide(window, st.id, source, output);
        true
    }
}

/// The keyboard grab held during Watch or a GPU freeze (see
/// [`WorkspaceCore::start_input_freeze`]). Focus changes are recorded, not made.
/// Key presses were already held back by the input filter; releases still go
/// to the focused client, so keys held from before the loss do not stick.
pub(crate) struct FreezeGrab {
    start: smithay::input::keyboard::GrabStartData<WorkspaceCore>,
}

impl smithay::input::keyboard::KeyboardGrab<WorkspaceCore> for FreezeGrab {
    fn input(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut smithay::input::keyboard::KeyboardInnerHandle<'_, WorkspaceCore>,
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
        data: &mut WorkspaceCore,
        _handle: &mut smithay::input::keyboard::KeyboardInnerHandle<'_, WorkspaceCore>,
        focus: Option<WlSurface>,
        _serial: smithay::utils::Serial,
    ) {
        data.focus_after_freeze = Some(focus);
    }

    fn start_data(&self) -> &smithay::input::keyboard::GrabStartData<WorkspaceCore> {
        &self.start
    }

    fn unset(&mut self, data: &mut WorkspaceCore) {
        data.freeze_grab = false;
    }
}

#[cfg(test)]
mod tests {
    use super::{fullscreen_gets_own_workspace, unfullscreen_leaves_home, unmaximize_leaves_home};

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

    #[test]
    fn fullscreen_on_a_screen_without_workspaces_stays_in_place() {
        // A side screen under workspacesOnlyOnPrimary: no home, so the main
        // screen does not switch.
        assert!(!fullscreen_gets_own_workspace(true, false));
        // Turned off in Settings: in place everywhere.
        assert!(!fullscreen_gets_own_workspace(false, true));
        assert!(fullscreen_gets_own_workspace(true, true));
    }
}
