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

use smithay::desktop::{Space, Window};
use smithay::utils::{Logical, Point, Rectangle};

use super::{DropZone, Layout, LayoutArea, LayoutSnapshot, Placement, PointerAction, set_placement};

/// Today's behaviour behind the trait. Zero-sized; the `Space` is the model.
#[derive(Default)]
pub struct Floating;

impl Layout for Floating {
    fn name(&self) -> &'static str {
        "floating"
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
            // initial configure to carry this: send it (review). A fresh toplevel's
            // initial configure follows on its own.
            if toplevel.is_initial_configure_sent() {
                toplevel.send_pending_configure();
            }
        }
        // Placement authoritative (the tiled layouts assert theirs the same way):
        // the arrange sweep above recognises this layout's windows by it.
        set_placement(&window, Placement::Floating);
        space.map_element(window, area.rect.loc, false);
    }

    fn forget(&mut self, _window: &Window) {
        // The Space unmap (and inactive-workspace stash reaping) is done by the
        // caller — see TheCore::remove_window — exactly as before.
    }

    fn arrange(&mut self, space: &mut Space<Window>, area: LayoutArea) {
        // Floating windows are user-positioned; nothing to recompute — but a window
        // that arrived here without a map still wears the tiled states: a layout
        // switched to floating rebuilds from a snapshot that still says
        // Placement::Tiled, a tile unstashed into this workspace, the maximise home.
        // This layout owns every window on its screen, so ownership is GEOMETRY —
        // the window's centre in this work area, the compositor's own "screen it is
        // ON" rule — not the placement mark those paths leave stale (review). The
        // mark is repaired on the way; the shed is a no-op once clear.
        let mine: Vec<Window> = space
            .elements()
            .filter(|w| {
                let Some(loc) = space.element_location(w) else {
                    return false;
                };
                let size = w.geometry().size;
                area.rect.contains(loc + Point::from((size.w / 2, size.h / 2)))
            })
            .cloned()
            .collect();
        for window in &mine {
            set_placement(window, Placement::Floating);
            super::shed_tiled_states(window);
        }
    }

    fn pointer_action(
        &mut self,
        space: &Space<Window>,
        _area: LayoutArea,
        pos: Point<f64, Logical>,
    ) -> PointerAction {
        // Floating move/resize is client-initiated (xdg move_request /
        // resize_request → the existing grabs), so we only resolve the window
        // under the cursor here. The caller decides whether to act on it; today it
        // does not, preserving behaviour.
        match space.element_under(pos) {
            Some((window, _loc)) => PointerAction::Move {
                window: window.clone(),
            },
            None => PointerAction::None,
        }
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
