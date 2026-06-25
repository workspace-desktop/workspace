//! Minimal in-memory workspace model for M0.
//!
//! There is no dynamic-workspace policy (plan §5): a fixed set of
//! [`WORKSPACE_COUNT`] workspaces, exactly one active at a time. The active
//! workspace's windows live in [`TheCore::space`]; switching stashes the active
//! set and restores the target set, which is the observable effect behind
//! acceptance criterion 6.

use smithay::desktop::Window;
use smithay::input::pointer::MotionEvent;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER};

use crate::bus;
use crate::layout::{self, LayoutKind, LayoutSnapshot};
use crate::state::TheCore;

/// Fixed number of workspaces in M0 (plan §5: "a fixed set of, say, 4").
pub const WORKSPACE_COUNT: usize = 4;

impl TheCore {
    /// Switch to workspace `requested` (wrapped into `0..WORKSPACE_COUNT`).
    ///
    /// Unmaps the active workspace's windows, restores the target's, mirrors the
    /// new active into the shared snapshot (so `GetSnapshot`/`ActiveWorkspace`
    /// read it), and emits `ActiveChanged`. No-op if already active.
    pub fn activate_workspace(&mut self, requested: u32) {
        let target = (requested as usize) % WORKSPACE_COUNT;
        if target == self.active_workspace {
            return;
        }

        // Cancel any in-flight pointer grab (interactive move/resize) so the
        // dragged window can't "follow" the pointer into the new workspace.
        self.cancel_pointer_grab();

        // Stash the current active workspace's windows with their locations into
        // its Workspace. The active workspace keeps its windows in `space`; an
        // inactive one keeps them in `stashed`.
        let windows: Vec<Window> = self.space.elements().cloned().collect();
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
        self.with_layout(|layout, space, area| layout.arrange(space, area));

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
        if let Some(keyboard) = self.seat.get_keyboard() {
            let focus = top
                .as_ref()
                .and_then(|w| w.toplevel())
                .map(|t| t.wl_surface().clone());
            keyboard.set_focus(self, focus, serial);
        }

        // The pointer may still target a now-hidden surface; re-evaluate what it
        // is over (at its current location) so a stationary cursor's next
        // click/scroll doesn't land on an unmapped window.
        if let Some(pointer) = self.seat.get_pointer() {
            let location = pointer.current_location();
            let under = self.surface_under(location);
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

        // The visible window set changed (stash swapped) without any client
        // commit: schedule a repaint under the on-demand redraw scheme.
        self.queue_redraw();

        self.shared.set_active(target as u32);
        tracing::info!(active = target, "workspace activated");

        if let Some(conn) = &self.dbus_conn {
            if let Err(e) = bus::emit_active_changed(conn, target as u32) {
                tracing::warn!(error = %e, "failed to emit ActiveChanged");
            }
        }
    }

    /// Swap workspace `idx`'s layout to `kind`, re-absorbing its existing windows.
    /// The live D-Bus hook behind `Workspaces1.SetLayout`.
    ///
    /// Snapshot windows -> [`build`](crate::layout::build) the new layout ->
    /// re-absorb -> arrange. To keep a `floating -> tiled -> floating` round-trip
    /// from scrambling positions, each window's current geometry is saved to its
    /// `WindowState.floating_geo` when leaving a floating layout and restored from
    /// it when entering `Floating`. Works whether the workspace is active (its
    /// windows live in [`TheCore::space`]) or inactive (its windows are in
    /// [`Workspace::stashed`](crate::layout::Workspace::stashed)):
    ///
    /// - **Inactive**: snapshot from the stash directly (the old layout can't read
    ///   them — they're in no `Space`), build, install. The next
    ///   [`activate_workspace`](Self::activate_workspace) already arranges on
    ///   entry, so no immediate arrange is needed.
    /// - **Active**: snapshot via the live layout (it reads `space`), build,
    ///   install, then arrange immediately so the change is visible.
    ///
    /// Out-of-range `idx` is ignored (no panic on a stray bus call).
    pub fn set_workspace_layout(&mut self, idx: usize, kind: LayoutKind) {
        if idx >= WORKSPACE_COUNT {
            tracing::warn!(idx, "SetLayout: workspace index out of range");
            return;
        }
        let area = self.area();

        let entering_floating = matches!(kind, LayoutKind::Floating);
        // Whether the OUTGOING layout is one where windows are user-positioned, so
        // their current geometry is worth remembering as the "floating" geometry.
        let leaving_floating = self.workspaces[idx].layout.allows_floating();

        if idx == self.active_workspace {
            // Cancel any in-flight grab first: rebuilding + arranging the active
            // layout while a MoveSurfaceGrab is live would let the grab keep
            // map_element'ing the window out of its newly-assigned tile.
            self.cancel_pointer_grab();

            // Remember where each window is before leaving a floating layout, so a
            // later switch back to Floating restores it (not its tiled position).
            if leaving_floating {
                let positions: Vec<(Window, Rectangle<i32, Logical>)> = self
                    .space
                    .elements()
                    .map(|w| {
                        let loc = self.space.element_location(w).unwrap_or_default();
                        (w.clone(), Rectangle::new(loc, w.geometry().size))
                    })
                    .collect();
                for (w, geo) in &positions {
                    layout::set_floating_geo(w, *geo);
                }
            }

            // Snapshot the live layout (reads self.space), then build + install.
            let snap = self.with_layout(|layout, space, _area| layout.snapshot(space));
            self.workspaces[idx].layout = layout::build(kind, snap, area);

            // Entering Floating: restore each window to its remembered floating geo
            // (Floating's arrange is a no-op, so place them here).
            if entering_floating {
                let restore: Vec<(Window, Point<i32, Logical>)> = self
                    .space
                    .elements()
                    .filter_map(|w| Some((w.clone(), layout::window_state(w)?.floating_geo.loc)))
                    .collect();
                for (w, loc) in restore {
                    self.space.map_element(w, loc, false);
                }
            }

            self.with_layout(|layout, space, area| layout.arrange(space, area));
            self.queue_redraw();
        } else {
            // Inactive: windows are stashed (in no Space). Remember/restore floating
            // positions on the stash directly.
            if leaving_floating {
                let stashed = self.workspaces[idx].stashed.clone();
                for (w, loc) in &stashed {
                    layout::set_floating_geo(w, Rectangle::new(*loc, w.geometry().size));
                }
            }
            let items = self.workspaces[idx]
                .stashed
                .iter()
                .filter_map(|(w, loc)| {
                    let st = layout::window_state(w)?;
                    let geo = Rectangle::new(*loc, w.geometry().size);
                    Some((st.id, geo, st.placement))
                })
                .collect();
            let snap = LayoutSnapshot { items };
            self.workspaces[idx].layout = layout::build(kind, snap, area);
            if entering_floating {
                for (w, loc) in &mut self.workspaces[idx].stashed {
                    if let Some(st) = layout::window_state(w) {
                        *loc = st.floating_geo.loc;
                    }
                }
            }
            // No arrange now: activate_workspace arranges the target on entry.
        }

        tracing::info!(idx, mode = self.workspaces[idx].layout.name(), "layout set");
    }

    /// Cancel any in-flight interactive pointer grab (move/resize). `unset_grab`
    /// runs the grab's `unset` (which finishes a resize cleanly) and clears pointer
    /// focus. `get_pointer()` returns a cheap `Arc`-backed clone, so holding it
    /// across `unset_grab(self, ..)` doesn't conflict with the `&mut self` borrow.
    fn cancel_pointer_grab(&mut self) {
        if let Some(pointer) = self.seat.get_pointer() {
            if pointer.is_grabbed() {
                let serial = SERIAL_COUNTER.next_serial();
                let time = self.start_time.elapsed().as_millis() as u32;
                pointer.unset_grab(self, serial, time);
            }
        }
    }

    /// Remove a destroyed toplevel's window from the active space and from every
    /// inactive-workspace stash, matched by its surface.
    pub fn remove_window(&mut self, surface: &WlSurface) {
        let window = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .cloned();
        if let Some(window) = window {
            // Let the active layout forget it (Floating: no-op), then unmap from the
            // authoritative Space exactly as before.
            self.with_layout(|layout, _space, _area| layout.forget(&window));
            self.space.unmap_elem(&window);
        }
        // Reap from every inactive workspace's stash too (Space::refresh only reaps
        // the active space — M0.6 stashed-window reaping). Each reaped window is
        // forgotten by ITS workspace's layout first, so a non-floating layout
        // doesn't retain dead per-window state.
        for ws in &mut self.workspaces {
            let stashed = std::mem::take(&mut ws.stashed);
            for (w, loc) in stashed {
                if w.toplevel().is_some_and(|t| t.wl_surface() == surface) {
                    ws.layout.forget(&w);
                } else {
                    ws.stashed.push((w, loc));
                }
            }
        }
    }
}
