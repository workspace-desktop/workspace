//! Floating layout. The [`Space`] is the model: apps choose their size, and a
//! window stays where the user puts it. A new window opens in the middle of its
//! screen, a dialog in the middle of its parent.

use std::collections::HashSet;

use smithay::desktop::{Space, Window};
use smithay::utils::{Logical, Point, Rectangle};

use super::mixed::Mixed;
use super::{
    set_placement, window_state, DropZone, Layout, LayoutArea, LayoutSnapshot, Placement,
    PointerAction, WinId,
};

#[derive(Default)]
pub struct Floating {
    /// New windows without a place: they get one on their first commit with a
    /// size.
    awaiting_size: HashSet<WinId>,
    /// Windows in the middle of the screen that may turn out to be dialogs: an
    /// app can name the parent after the first buffer.
    awaiting_parent: HashSet<WinId>,
}

/// Whether `window` is on the screen that `area` belongs to.
fn on_screen_of(space: &Space<Window>, area: LayoutArea, window: &Window) -> bool {
    let Some(at) = space.element_location(window) else {
        return false;
    };
    space
        .outputs()
        .filter_map(|o| space.output_geometry(o))
        .any(|screen| screen.contains(area.rect.loc) && screen.contains(at))
}

/// Where a window that is open already goes: it stays where the user had it, moved only
/// as far as the screen of `area` needs. It may hang over an edge, but its title bar is
/// never under a bar at the top.
fn kept_place(
    space: &Space<Window>,
    area: LayoutArea,
    window: &Window,
) -> Option<Point<i32, Logical>> {
    let at = space.element_location(window)?;
    let size = window.geometry().size;
    if size.is_empty() {
        return None;
    }
    let fitted = super::fit_within(size, area.rect.size);
    let centre = at + Point::from((size.w / 2, size.h / 2));
    let here = space
        .outputs()
        .filter_map(|o| space.output_geometry(o))
        .any(|screen| screen.contains(area.rect.loc) && screen.contains(centre));
    Some(if here && fitted == size {
        Point::from((at.x, at.y.max(area.rect.loc.y)))
    } else {
        super::clamp_into(at, fitted, area.rect)
    })
}

impl Floating {
    pub fn from_snapshot(snap: &LayoutSnapshot) -> Self {
        Self {
            awaiting_size: snap.undrawn(),
            ..Self::default()
        }
    }

    /// Place the windows that got their size while nothing here could place
    /// them: on a hidden workspace, or while the user dragged something.
    fn place_waiting(&mut self, space: &mut Space<Window>, area: LayoutArea) {
        let waits =
            |w: &&Window| window_state(w).is_some_and(|s| self.awaiting_size.contains(&s.id));
        let waiting: Vec<Window> = space.elements().filter(waits).cloned().collect();
        for w in waiting {
            self.settle_recenter(space, area, &w);
        }
    }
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
        // Its app can still have to draw that.
        let size = super::chill::size_ahead(&window);
        let capped = super::capped(&window, size, area);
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
        // Advertise the non-exclusive area as bounds (so the window does not overlap the
        // bar) and map a new window at its origin.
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
        // A brand-new toplevel has not committed yet, so its size is unknown, and
        // its parent if it is a dialog. settle_recenter centres it on the commit
        // that brings its first buffer.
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
            let at = kept_place(space, area, &window).unwrap_or(area.rect.loc);
            space.map_element(window, at, false);
        }
    }

    fn forget(&mut self, window: &Window) {
        // The Space unmap (and inactive-workspace stash reaping) is done by the
        // caller, see WorkspaceCore::remove_window.
        if let Some(id) = window_state(window).map(|s| s.id) {
            self.cancel_recenter(id);
        }
    }

    fn cancel_recenter(&mut self, id: WinId) {
        self.awaiting_size.remove(&id);
        self.awaiting_parent.remove(&id);
    }

    fn awaits_placement(&self, id: WinId) -> bool {
        self.awaiting_size.contains(&id)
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
        // Once for a new window, and once more when the app names its parent. A
        // window that opened maximised or fullscreen waits until it is a normal
        // one. A user move or resize ends the wait (cancel_recenter).
        let new = self.awaiting_size.contains(&id);
        let dialog = window.toplevel().is_some_and(|t| t.parent().is_some());
        let waits = new || dialog && self.awaiting_parent.contains(&id);
        if waits && !on_screen_of(space, area, window) {
            // It went to another screen while it was maximised.
            self.cancel_recenter(id);
            return false;
        }
        if !waits || !Mixed::has_size(window) || Mixed::is_fullscreen_or_maximized(window) {
            return false;
        }
        self.cancel_recenter(id);
        if !dialog {
            self.awaiting_parent.insert(id);
        } else if !new && Mixed::parent_window(space, window).is_none() {
            // The parent is on a hidden workspace: stay in the middle.
            return false;
        }
        let before = space.element_location(window);
        Mixed::center_float(space, area, window);
        space.element_location(window) != before
    }

    fn arrange(&mut self, space: &mut Space<Window>, area: LayoutArea) {
        if !self.awaiting_size.is_empty() && !crate::grabs::interactive_grab_held() {
            self.place_waiting(space, area);
        }
        // Floating windows are user-positioned; nothing to recompute. The tiled states
        // a window may still wear from a tiled tree (a layout switched to floating, a
        // tile unstashed here, the maximise home) are shed by `WorkspaceCore::arrange_all`,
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
