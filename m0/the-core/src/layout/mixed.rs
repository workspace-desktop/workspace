//! Mixed layout — COSMIC-style float + tile on the SAME workspace (the project's
//! end-goal default).
//!
//! Each window is either **tiled** (managed by an embedded [`Tiled`] tree) or
//! **floating** (the client owns its geometry, like [`Floating`](super::floating)).
//! New toplevels tile by default, but **dialogs** (a toplevel with a parent, e.g. a
//! file picker) and **fixed-size** apps (min == max size) auto-float so they aren't
//! crammed into a tile they can't fit — which is exactly the size-constraint problem
//! the tiled-only layout hits.
//!
//! Floating windows are simply never inserted into the [`Tiled`] tree, so
//! `Tiled::arrange` (which tiles its tree) leaves them alone; we position them at map
//! time and the move/resize grabs own them thereafter — the same division of labour
//! [`Floating`](super::floating) uses.

use std::collections::HashSet;

use smithay::desktop::{Space, Window};
use smithay::utils::{Logical, Point, Rectangle};

use super::tiled::{Tiled, TilingStrategy};
use super::{
    set_placement, window_state, DropZone, Gutter, Layout, LayoutArea, LayoutSnapshot, Orientation,
    Placement, PointerAction, TabBar, WinId,
};

/// Float + tile coexistence: a [`Tiled`] tree for the tiled windows, plus the set of
/// windows that float on top of it.
pub struct Mixed {
    tiled: Tiled,
    floating: HashSet<WinId>,
    /// Windows whose auto-float decision has already been made (at map or on commit),
    /// so the per-commit dialog check never re-floats a window the user manually tiled
    /// with Super+F.
    auto_handled: HashSet<WinId>,
    /// Freshly-floated dialogs awaiting a one-shot centre over their parent, once they
    /// settle the natural size they take after we drop their forced tile size. Cleared
    /// after centring, so the dialog is then freely user-movable (no snap-back).
    needs_recenter: HashSet<WinId>,
}

impl Default for Mixed {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixed {
    /// An empty Mixed workspace, BSP tiling for the tiled subset (the default).
    pub fn new() -> Self {
        Self::with_strategy(TilingStrategy::Bsp)
    }

    /// An empty Mixed workspace whose tiled subset uses `strategy` (BSP or Rows).
    pub fn with_strategy(strategy: TilingStrategy) -> Self {
        Self {
            tiled: Tiled::with_strategy(strategy),
            floating: HashSet::new(),
            auto_handled: HashSet::new(),
            needs_recenter: HashSet::new(),
        }
    }

    /// Re-absorb a snapshot: items marked [`Placement::Floating`] float, the rest tile
    /// (with `strategy`). NOTE: the snapshot carries no strategy, so the caller passes
    /// the desired one — a mode-swap round-trip uses whatever `build` was told.
    pub fn from_snapshot(snap: &LayoutSnapshot, strategy: TilingStrategy) -> Self {
        let floating: HashSet<WinId> = snap
            .items
            .iter()
            .filter(|(_, _, p)| matches!(p, Placement::Floating))
            .map(|(id, _, _)| *id)
            .collect();
        let tiled_snap = LayoutSnapshot {
            items: snap
                .items
                .iter()
                .filter(|(id, _, _)| !floating.contains(id))
                .cloned()
                .collect(),
        };
        Self {
            tiled: Tiled::from_snapshot_with(&tiled_snap, strategy),
            // EVERY snapshot placement is already-decided — including dialogs the user
            // manually tiled — so the auto-float check must not re-evaluate any of them.
            auto_handled: snap.items.iter().map(|(id, _, _)| *id).collect(),
            needs_recenter: HashSet::new(),
            floating,
        }
    }

    /// The window `dialog`'s parent toplevel, if it has one mapped in `space`.
    pub(super) fn parent_window<'a>(space: &'a Space<Window>, dialog: &Window) -> Option<&'a Window> {
        let parent = dialog.toplevel()?.parent()?;
        space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| *t.wl_surface() == parent))
    }

    /// Centre a floating `dialog` over its parent window (or, with no parent, over the
    /// work `area`), using the dialog's current size. Transient dialogs follow their
    /// parent; free-floated windows (no parent) are left where the user put them.
    pub(super) fn center_over_parent(space: &mut Space<Window>, area: LayoutArea, dialog: &Window) {
        // A window that went fullscreen or maximised (even before its first buffer)
        // sits where that placed it; centring would pull it off the screen's origin.
        if Self::is_fullscreen_or_maximized(dialog) {
            return;
        }
        let over = match Self::parent_window(space, dialog) {
            Some(p) => Rectangle::new(
                space.element_location(p).unwrap_or(area.rect.loc),
                p.geometry().size,
            ),
            None => return, // no parent → user-positioned, don't move it
        };
        let size = dialog.geometry().size;
        // Centre over the parent, then clamp into the work area so a dialog WIDER or
        // TALLER than its parent near a screen edge can't land partly off-screen.
        let r = area.rect;
        let max_x = (r.loc.x + r.size.w - size.w).max(r.loc.x);
        let max_y = (r.loc.y + r.size.h - size.h).max(r.loc.y);
        let loc = Point::from((
            (over.loc.x + (over.size.w - size.w) / 2).clamp(r.loc.x, max_x),
            (over.loc.y + (over.size.h - size.h) / 2).clamp(r.loc.y, max_y),
        ));
        space.map_element(dialog.clone(), loc, false);
    }

    /// Whether `window` is fullscreen or maximised, in its current or its pending
    /// (not yet acked) state.
    fn is_fullscreen_or_maximized(window: &Window) -> bool {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
        let Some(t) = window.toplevel() else {
            return false;
        };
        let has = |states: &smithay::wayland::shell::xdg::ToplevelState| {
            states.states.contains(XdgState::Fullscreen) || states.states.contains(XdgState::Maximized)
        };
        let pending = t.with_pending_state(|s| has(s));
        pending || has(&t.current_state())
    }

    /// Whether `window` has drawn a buffer with a real size yet. Centring a window
    /// before that uses a 0x0 size.
    pub(super) fn has_size(window: &Window) -> bool {
        let size = window.geometry().size;
        size.w > 0 && size.h > 0
    }

    /// Whether a freshly mapped `window` should float rather than tile: it has a
    /// parent (a dialog/file-picker), or it advertises a fixed size (min == max,
    /// both set) so it can never be resized into a tile.
    pub(super) fn should_float(window: &Window) -> bool {
        let Some(toplevel) = window.toplevel() else {
            return false;
        };
        // The user pinned this window's app to always-float.
        if window_state(window).is_some_and(|s| s.force_float) {
            return true;
        }
        if toplevel.parent().is_some() {
            return true;
        }
        smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
            let mut cached = states
                .cached_state
                .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
            let c = cached.current();
            let fixed = |a: i32, b: i32| a > 0 && b > 0 && a == b;
            let float = fixed(c.min_size.w, c.max_size.w) && fixed(c.min_size.h, c.max_size.h);
            if float {
                // Why a window ended up floating is otherwise invisible from a
                // session log — and "this app tiled, that one didn't" is a
                // recurring dogfooding question.
                tracing::info!(
                    min = ?c.min_size,
                    max = ?c.max_size,
                    "layout: auto-floating a fixed-size window"
                );
            }
            float
        })
    }

    /// Map `window` as floating (client owns its geometry): advertise the work area
    /// as bounds and map at its origin, exactly as [`Floating`](super::floating) does.
    pub(super) fn map_floating(space: &mut Space<Window>, area: LayoutArea, window: Window) {
        // A window arriving from another screen carries that screen's size, and screens
        // are not the same size. Landing a 1276px-wide window on a 1080px monitor and
        // calling it floating is not the client owning its geometry, it is us handing
        // over a window that does not fit. Bound it by the work area; anything smaller
        // is left exactly as the client wants it.
        let size = window.geometry().size;
        let capped = super::fit_within(size, area.rect.size);
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                crate::layout::set_tiled_states(state, false); // a float owns its size
                state.bounds = Some(area.rect.size);
                if capped != size && capped.w > 0 && capped.h > 0 {
                    state.size = Some(capped);
                }
            });
            toplevel.send_pending_configure();
        }
        space.map_element(window, area.rect.loc, false);
    }
}

impl Layout for Mixed {
    fn name(&self) -> &'static str {
        "mixed"
    }

    fn map_new(&mut self, space: &mut Space<Window>, area: LayoutArea, window: Window) {
        if Self::should_float(&window) {
            if let Some(id) = window_state(&window).map(|s| s.id) {
                self.floating.insert(id);
                self.auto_handled.insert(id); // decision made; don't re-float later
                self.needs_recenter.insert(id); // centre it once it settles
            }
            Self::map_floating(space, area, window);
        } else {
            self.tiled.map_new(space, area, window);
        }
    }

    fn adopt(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: Window,
        floating: bool,
    ) {
        if floating {
            if let Some(id) = window_state(&window).map(|s| s.id) {
                self.floating.insert(id);
                // The decision travelled with the window; do not re-make it here.
                self.auto_handled.insert(id);
            }
            // KEEP WHERE IT IS, clamped into the new screen. map_floating puts a
            // window at the work-area origin, which is right for one appearing for the
            // first time and wrong for one that is already somewhere: dragging a
            // floating window across a monitor boundary would snap it to that screen's
            // top-left corner, away from the pointer that just put it down.
            let at = space.element_location(&window);
            Self::map_floating(space, area, window.clone());
            if let Some(loc) = at {
                let size = window.geometry().size;
                let max_x = area.rect.loc.x + (area.rect.size.w - size.w).max(0);
                let max_y = area.rect.loc.y + (area.rect.size.h - size.h).max(0);
                let clamped = Point::<i32, Logical>::from((
                    loc.x.clamp(area.rect.loc.x, max_x.max(area.rect.loc.x)),
                    loc.y.clamp(area.rect.loc.y, max_y.max(area.rect.loc.y)),
                ));
                space.map_element(window, clamped, false);
            }
        } else {
            self.tiled.map_new(space, area, window);
        }
    }

    fn forget(&mut self, window: &Window) {
        if let Some(id) = window_state(window).map(|s| s.id) {
            self.floating.remove(&id);
            self.auto_handled.remove(&id);
            self.needs_recenter.remove(&id);
        }
        self.tiled.forget(window);
    }

    fn arrange(&mut self, space: &mut Space<Window>, area: LayoutArea) {
        // Tile the tiled subset; floating windows aren't in the tree, so the tiled
        // arrange leaves them where the user (or map_new) put them.
        self.tiled.arrange(space, area);

        // Collect the floating windows in their current bottom-to-top z-order.
        let floats: Vec<Window> = space
            .elements()
            .filter(|w| window_state(w).is_some_and(|s| self.floating.contains(&s.id)))
            .cloned()
            .collect();
        for window in &floats {
            // Keep each floating window's WindowState.placement authoritative: the
            // tiled arrange marked the tiled ones Placement::Tiled, but nothing else
            // marks the floating ones, and `workspace.rs` snapshots stashed windows
            // from `placement` — a stale Tiled value would silently lose a float.
            set_placement(window, Placement::Floating);
            // And no tiled states on a float (a no-op once shed).
            super::shed_tiled_states(window);
        }
        // Floating windows stay ABOVE the tiled ones: `Tiled::arrange` re-maps changed
        // tiles with `map_element`, which re-inserts them at the top of the stack, so
        // a tiled reflow would otherwise cover a floating dialog. Re-raise the floats
        // (in their existing relative order) back on top.
        for window in &floats {
            space.raise_element(window, false);
        }
    }

    fn allows_floating(&self) -> bool {
        true
    }

    fn floats(&self, win: WinId) -> bool {
        self.floating.contains(&win)
    }

    fn autofloat_dialog(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
    ) -> bool {
        let Some(id) = window_state(window).map(|s| s.id) else {
            return false;
        };
        // Skip if already floating, already auto-decided (so Super+F can keep a dialog
        // tiled — we don't re-float it), or not (yet) a dialog/fixed-size window.
        if self.floating.contains(&id)
            || self.auto_handled.contains(&id)
            || !Self::should_float(window)
        {
            return false;
        }
        // It became a dialog after mapping (parent set late): pop it out to float.
        self.tiled.forget(window);
        self.floating.insert(id);
        self.auto_handled.insert(id);
        self.needs_recenter.insert(id); // centre once it settles its natural size
        set_placement(window, Placement::Floating);
        // Drop the forced tile size so the dialog takes its own natural size, and give
        // it the work area as bounds (matching map_floating for a fresh float).
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                crate::layout::set_tiled_states(state, false); // a float owns its size
                state.bounds = Some(area.rect.size);
                state.size = None;
            });
            toplevel.send_pending_configure();
        }
        Self::center_over_parent(space, area, window);
        true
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
        // One-shot: consume the pending-centre flag and centre once. Removing it here
        // means later commits (and user drags) leave the dialog where it sits. A
        // dialog's first commit carries no buffer yet, so it has no size; centring
        // then would put its corner on the parent's centre. Keep the flag until the
        // commit that gives it a size.
        if !Self::has_size(window) || !self.needs_recenter.remove(&id) {
            return false;
        }
        Self::center_over_parent(space, area, window);
        true
    }

    fn wants_float(&self, window: &Window) -> bool {
        Self::should_float(window)
    }

    fn cancel_recenter(&mut self, id: WinId) {
        self.needs_recenter.remove(&id);
    }

    fn is_user_decided(&self, id: WinId) -> bool {
        self.auto_handled.contains(&id)
    }

    fn toggle_float(&mut self, space: &mut Space<Window>, area: LayoutArea, window: &Window) {
        let Some(id) = window_state(window).map(|s| s.id) else {
            return;
        };
        // A manual toggle is a deliberate decision: mark it handled so the per-commit
        // auto-float check never overrides it (e.g. a dialog the user tiled by hand),
        // and drop any pending auto-centre so it can't re-centre a now-tiled window.
        self.auto_handled.insert(id);
        self.needs_recenter.remove(&id);
        if self.floating.remove(&id) {
            // float -> tile: hand it back to the tiled layout, which inserts it into
            // the tree (and marks it Placement::Tiled). The next arrange sizes it.
            self.tiled.map_new(space, area, window.clone());
        } else {
            // tile -> float: drop it from the tree; it keeps its current on-screen
            // geometry and is now user-positioned (the next arrange leaves it be).
            self.tiled.forget(window);
            self.floating.insert(id);
            set_placement(window, Placement::Floating);
            // Tile -> float: the states go now, not at the next arrange (Sol review).
            super::shed_tiled_states(window);
        }
    }

    // --- chrome + drag: delegate to the tiled subset (floating windows have none) ---

    fn gutter_axis_at(&self, pos: Point<f64, Logical>, slop: i32) -> Option<Orientation> {
        self.tiled.gutter_axis_at(pos, slop)
    }

    fn tracks(&self, win: WinId) -> bool {
        self.floating.contains(&win) || self.tiled.tracks(win)
    }

    fn replace_window(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        old: &Window,
        new: &Window,
    ) -> bool {
        let (Some(o), Some(n)) = (
            window_state(old).map(|s| s.id),
            window_state(new).map(|s| s.id),
        ) else {
            return false;
        };
        // The placement travels with the slot: a floating placeholder hands over
        // its rect, a tiled one its tile. The decision counts as made for the new
        // window, so the per-commit dialog check does not re-float it, but only
        // once the hand-over has happened: a placeholder this layout does not
        // hold (handed to another screen meanwhile) changes nothing here.
        if self.floating.remove(&o) {
            self.auto_handled.insert(n);
            self.needs_recenter.remove(&n);
            self.tiled.forget(new);
            self.floating.insert(n);
            super::place_like(space, area, old, new);
            return true;
        }
        let was_floating = self.floating.remove(&n);
        if self.tiled.replace_window(space, area, old, new) {
            self.auto_handled.insert(n);
            self.needs_recenter.remove(&n);
            return true;
        }
        if was_floating {
            self.floating.insert(n);
        }
        false
    }

    fn gutters(&self) -> &[Gutter] {
        self.tiled.gutters()
    }

    fn tab_bars(&self) -> &[TabBar] {
        self.tiled.tab_bars()
    }

    fn tiles(&self) -> Vec<(WinId, Rectangle<i32, Logical>)> {
        self.tiled.tiles()
    }

    fn click_tab(&mut self, pos: Point<f64, Logical>) -> Option<WinId> {
        self.tiled.click_tab(pos)
    }

    fn tab_detach(&mut self, pos: Point<f64, Logical>) -> Option<WinId> {
        self.tiled.tab_detach(pos)
    }

    fn pointer_action(
        &mut self,
        space: &Space<Window>,
        area: LayoutArea,
        pos: Point<f64, Logical>,
    ) -> PointerAction {
        // A press over a floating window starts a free move; otherwise fall through
        // to the tiled hit-test (gutter resize, else nothing).
        if let Some((window, _)) = space.element_under(pos) {
            if window_state(window).is_some_and(|s| self.floating.contains(&s.id)) {
                return PointerAction::Move {
                    window: window.clone(),
                };
            }
        }
        self.tiled.pointer_action(space, area, pos)
    }

    fn drop_target(
        &self,
        space: &Space<Window>,
        area: LayoutArea,
        pos: Point<f64, Logical>,
    ) -> Option<(DropZone, Rectangle<i32, Logical>)> {
        self.tiled.drop_target(space, area, pos)
    }

    fn drag_end(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
        pos: Point<f64, Logical>,
    ) {
        // Only tiled windows drag through DragTileGrab (which calls this); floating
        // windows use MoveSurfaceGrab and never reach here.
        self.tiled.drag_end(space, area, window, pos);
    }

    fn snapshot(&self, space: &Space<Window>) -> LayoutSnapshot {
        // Tiled subset: delegate so each window carries its real tile geometry +
        // Placement::Tiled(node) (the tiled snapshot only covers tree windows, so it
        // excludes the floating ones). NOTE: like Tiled's own snapshot, the tree
        // topology (splits/tabs/order) isn't carried by the snapshot type, so a
        // mode-swap round-trip rebuilds a fresh tree — a pre-existing limitation.
        let mut items = self.tiled.snapshot(space).items;
        // Floating subset: their live geometry, marked Floating.
        for w in space.elements() {
            if window_state(w).is_some_and(|s| self.floating.contains(&s.id)) {
                let id = window_state(w).map(|s| s.id).unwrap_or_default();
                let loc = space.element_location(w).unwrap_or_default();
                let geo = Rectangle::new(loc, w.geometry().size);
                items.push((id, geo, Placement::Floating));
            }
        }
        LayoutSnapshot { items }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect() -> Rectangle<i32, Logical> {
        Rectangle::new((0, 0).into(), (100, 100).into())
    }

    #[test]
    fn from_snapshot_partitions_float_and_tile() {
        let snap = LayoutSnapshot {
            items: vec![
                (1, rect(), Placement::Tiled(0)),
                (2, rect(), Placement::Floating),
                (3, rect(), Placement::Tiled(0)),
            ],
        };
        let m = Mixed::from_snapshot(&snap, TilingStrategy::Bsp);
        assert!(m.floats(2), "win2 floats");
        assert!(!m.floats(1), "win1 tiles");
        assert!(!m.floats(3), "win3 tiles");
        // The tiled subset went into the tree (so it has tiles); floats() is the
        // per-window source of truth move_request consults.
        assert!(m.allows_floating(), "mixed permits floating");
    }

    #[test]
    fn a_manual_move_cancels_the_pending_centre() {
        let mut m = Mixed::from_snapshot(&LayoutSnapshot { items: vec![] }, TilingStrategy::Bsp);
        m.needs_recenter.insert(4);
        m.needs_recenter.insert(5);
        m.cancel_recenter(4);
        assert!(!m.needs_recenter.contains(&4), "the dragged dialog no longer waits");
        assert!(m.needs_recenter.contains(&5), "other dialogs keep their centre");
    }
}
