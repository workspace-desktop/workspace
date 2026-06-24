//! Minimal in-memory workspace model for M0.
//!
//! There is no dynamic-workspace policy (plan §5): a fixed set of
//! [`WORKSPACE_COUNT`] workspaces, exactly one active at a time. The active
//! workspace's windows live in [`TheCore::space`]; switching stashes the active
//! set and restores the target set, which is the observable effect behind
//! acceptance criterion 6.

use smithay::desktop::Window;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};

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

        // Stash the current active workspace's windows with their locations.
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
        self.stash[self.active_workspace] = current;

        // Restore the target workspace's windows at their previous locations.
        let restore = std::mem::take(&mut self.stash[target]);
        for (w, loc) in restore {
            self.space.map_element(w, loc, false);
        }

        // Keyboard focus may have pointed at a now-unmapped window; clear it.
        let serial = SERIAL_COUNTER.next_serial();
        if let Some(keyboard) = self.seat.get_keyboard() {
            keyboard.set_focus(self, Option::<WlSurface>::None, serial);
        }

        self.active_workspace = target;
        self.shared.set_active(target as u32);
        tracing::info!(active = target, "workspace activated");

        if let Some(conn) = &self.dbus_conn {
            if let Err(e) = bus::emit_active_changed(conn, target as u32) {
                tracing::warn!(error = %e, "failed to emit ActiveChanged");
            }
        }
    }
}
