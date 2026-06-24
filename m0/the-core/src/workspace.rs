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

        // Keyboard focus may have pointed at a now-unmapped window; clear it.
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, Option::<WlSurface>::None, serial);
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
        // the active space — M0.6 stashed-window reaping).
        for ws in &mut self.workspaces {
            ws.stashed
                .retain(|(w, _)| w.toplevel().is_some_and(|t| t.wl_surface() != surface));
        }
    }
}
