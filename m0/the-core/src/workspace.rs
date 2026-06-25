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
use smithay::utils::{IsAlive, Logical, Point, SERIAL_COUNTER};

use crate::bus;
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

        // Cancel any in-flight pointer grab (interactive move/resize). Otherwise
        // the grab keeps map_element'ing the dragged window on the next motion and
        // it would "follow" the pointer into the new workspace. unset_grab runs the
        // grab's `unset` and clears pointer focus; the dragged window is already in
        // `space`, so the stash loop below captures it normally. get_pointer()
        // returns a cheap Arc-backed clone, so holding it across unset_grab(self,..)
        // does not conflict with the &mut self borrow.
        if let Some(pointer) = self.seat.get_pointer() {
            if pointer.is_grabbed() {
                let serial = SERIAL_COUNTER.next_serial();
                let time = self.start_time.elapsed().as_millis() as u32;
                pointer.unset_grab(self, serial, time);
            }
        }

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
