//! Floating layout — today's behaviour, behind the [`Layout`] trait.
//!
//! This is a pure refactor: it holds no extra state (the `Space` *is* the floating
//! model), and every method reproduces what the compositor did directly before the
//! trait existed:
//!
//! - [`map_new`](Floating::map_new) == the old `handlers::new_toplevel`: advertise
//!   the non-exclusive area as the toplevel `bounds`, then `map_element` at the
//!   area's origin.
//! - [`arrange`](Floating::arrange) is a no-op — floating clients own their
//!   geometry.
//! - [`forget`](Floating::forget) is a no-op — the caller already unmaps from the
//!   `Space` (and reaps stashes) exactly as `toplevel_destroyed` did before.
//! - Move/resize keep flowing through the existing xdg `move_request`/
//!   `resize_request` grabs; [`pointer_action`](Floating::pointer_action) just
//!   resolves the window under the cursor so the input seam can exist without
//!   changing observable behaviour.

use std::collections::HashSet;

use smithay::desktop::{Space, Window};
use smithay::utils::{Logical, Point, Rectangle};

use super::mixed::Mixed;
use super::{
    set_placement, window_state, DropZone, Layout, LayoutArea, LayoutSnapshot, Placement,
    PointerAction, WinId,
};

/// Today's behaviour behind the trait. The `Space` is the model; the only state
/// kept here is which new windows still wait for their first sized commit, so a
/// dialog among them can be centred over its parent then.
#[derive(Default)]
pub struct Floating {
    awaiting_size: HashSet<WinId>,
}

impl Layout for Floating {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        "floating"
    }

    fn replace_window(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        old: &Window,
        new: &Window,
    ) -> bool {
        super::place_like(space, area, old, new);
        true
    }

    fn adopt(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: Window,
        _floating: bool,
    ) {
        // Everything here floats, so there is no placement to carry over — but a window
        // arriving from another screen still has to FIT this one, which map_new does
        // not do for a window that already has a size.
        // A fullscreen window keeps its screen-sized buffer at the output origin.
        if super::keeps_fullscreen_place(space, &window) {
            set_placement(&window, Placement::Floating);
            return;
        }
        let size = window.geometry().size;
        let capped = super::fit_within(size, area.rect.size);
        let toplevel = window.toplevel().cloned();
        if capped != size && capped.w > 0 && capped.h > 0 {
            if let Some(t) = &toplevel {
                t.with_pending_state(|state| {
                    crate::layout::set_tiled_states(state, false); // a float owns its size
                    state.size = Some(capped);
                });
            }
        }
        self.map_new(space, area, window);
        // SENT, not just staged. map_new only writes pending state, which is enough for
        // a brand-new toplevel because the initial xdg configure follows it. An adopted
        // window is already mapped and configured, so nothing else is coming and the cap
        // would sit in the pending state forever — the window stays its old size, which
        // is the whole thing this was meant to prevent.
        if let Some(t) = &toplevel {
            t.send_pending_configure();
        }
    }

    fn map_new(&mut self, space: &mut Space<Window>, area: LayoutArea, window: Window) {
        // Bit-for-bit the old new_toplevel: advertise the non-exclusive area as
        // bounds (so the window does not overlap the bar) and map at its origin.
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                crate::layout::set_tiled_states(state, false); // a float owns its size
                state.bounds = Some(area.rect.size);
            });
            // A window that is already configured — moved here from another workspace
            // by move_window_to_workspace, which maps rather than adopts — gets no
            // initial configure to carry this: send it. A fresh toplevel's
            // initial configure follows on its own.
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }
        // A brand-new toplevel has not committed yet, so its parent (if it is a
        // dialog) and its size are unknown. Remember it; settle_recenter centres it
        // over its parent on the commit that brings its first buffer.
        if window
            .toplevel()
            .is_some_and(|t| !t.is_initial_configure_sent())
        {
            if let Some(id) = window_state(&window).map(|s| s.id) {
                self.awaiting_size.insert(id);
            }
        }
        // Placement authoritative (the tiled layouts assert theirs the same way):
        // the arrange sweep above recognises this layout's windows by it.
        set_placement(&window, Placement::Floating);
        // A fullscreen window moved here (another workspace) stays on the output origin.
        if !super::keeps_fullscreen_place(space, &window) {
            space.map_element(window, area.rect.loc, false);
        }
    }

    fn forget(&mut self, window: &Window) {
        // The Space unmap (and inactive-workspace stash reaping) is done by the
        // caller, see TheCore::remove_window.
        if let Some(id) = window_state(window).map(|s| s.id) {
            self.awaiting_size.remove(&id);
        }
    }

    fn cancel_recenter(&mut self, id: WinId) {
        self.awaiting_size.remove(&id);
    }

    fn settle_recenter(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
    ) -> bool {
        let Some(id) = window_state(window).map(|s| s.id) else {
            return false;
        };
        // One-shot, on the first commit that has a size and a parent mapped on this
        // screen: a dialog moves over its parent then. A client may set the parent a
        // commit after its first buffer, and the parent may sit on a hidden
        // workspace, so until both hold the window keeps waiting; it never moves on
        // its own. A user move or resize ends the wait (cancel_recenter).
        if !Mixed::has_size(window)
            || Mixed::parent_window(space, window).is_none()
            || !self.awaiting_size.remove(&id)
        {
            return false;
        }
        let before = space.element_location(window);
        Mixed::center_float(space, area, window);
        space.element_location(window) != before
    }

    fn arrange(&mut self, _space: &mut Space<Window>, _area: LayoutArea) {
        // Floating windows are user-positioned; nothing to recompute. The tiled states
        // a window may still wear from a tiled tree (a layout switched to floating, a
        // tile unstashed here, the maximise home) are shed by `TheCore::arrange_all`,
        // which alone can tell a window this layout owns from one a tiled tree on
        // another screen still tracks.
    }

    fn pointer_action(
        &mut self,
        _space: &Space<Window>,
        _area: LayoutArea,
        _pos: Point<f64, Logical>,
    ) -> PointerAction {
        PointerAction::None
    }

    fn drop_target(
        &self,
        _space: &Space<Window>,
        _area: LayoutArea,
        _pos: Point<f64, Logical>,
    ) -> Option<(DropZone, Rectangle<i32, Logical>)> {
        // No drop zones when floating.
        None
    }

    fn drag_end(
        &mut self,
        _space: &mut Space<Window>,
        _area: LayoutArea,
        _window: &Window,
        _pos: Point<f64, Logical>,
    ) {
        // The window was already positioned live by MoveSurfaceGrab; leave it where
        // it was dropped (today's behaviour).
    }

    fn snapshot(&self, space: &Space<Window>) -> LayoutSnapshot {
        let items = space
            .elements()
            .filter_map(|w| {
                let id = super::window_state(w)?.id;
                let loc = space.element_location(w).unwrap_or_default();
                let geo = Rectangle::new(loc, w.geometry().size);
                Some((id, geo, Placement::Floating))
            })
            .collect();
        LayoutSnapshot { items }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manual_move_cancels_the_pending_centre() {
        let mut f = Floating::default();
        f.awaiting_size.insert(7);
        f.awaiting_size.insert(8);
        f.cancel_recenter(7);
        assert!(
            !f.awaiting_size.contains(&7),
            "the dragged window no longer waits"
        );
        assert!(
            f.awaiting_size.contains(&8),
            "other windows keep their centre"
        );
    }
}
