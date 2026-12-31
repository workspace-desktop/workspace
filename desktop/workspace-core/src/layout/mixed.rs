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
use smithay::utils::{Logical, Point, Rectangle, Size};

use super::tiled::{Tiled, TilingStrategy};
use super::{
    set_placement, window_state, DropZone, Gutter, Layout, LayoutArea, LayoutSnapshot, Orientation,
    Placement, PointerAction, Spot, TabBar, WinId,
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
    /// Freshly auto-floated windows awaiting a one-shot centre (over their parent, or
    /// over the work area), once they settle the natural size they take after we drop
    /// their forced tile size. Cleared after centring, so the window is then freely
    /// user-movable (no snap-back).
    needs_recenter: HashSet<WinId>,
}

impl Default for Mixed {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixed {
    /// Tell the tiled subset whether one of the floats is fullscreen, before any
    /// call into it that arranges (an arrange, a new or adopted tile, a float handed
    /// back to the tree). Its arrange then drops the gutters and tab strips under
    /// that float and keeps the reflowed tiles behind it (`Tiled::cover_outside`).
    fn sync_cover(&mut self, space: &Space<Window>) {
        let floating = &self.floating;
        self.tiled.cover_outside = space
            .elements()
            // Front to back, so a cap keeps the frontmost floats.
            .rev()
            .filter_map(|w| window_state(w).map(|s| (s.id, w)))
            .filter(|(id, w)| floating.contains(id) && super::is_fullscreen(w))
            .map(|(id, _)| id)
            .take(super::RESTACK_FALLBACK_FULLSCREEN)
            .collect();
    }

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
            needs_recenter: &floating & &snap.undrawn(),
            floating,
        }
    }

    /// The window `dialog`'s parent toplevel, if it has one mapped in `space`.
    pub(super) fn parent_window<'a>(
        space: &'a Space<Window>,
        dialog: &Window,
    ) -> Option<&'a Window> {
        let parent = dialog.toplevel()?.parent()?;
        space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| *t.wl_surface() == parent))
    }

    /// The size a floating window will show at: its geometry once it has one, else
    /// the fixed size it asked for (min == max), else nothing yet (zero). A window
    /// floated at its first commit has no buffer, but a fixed-size one already said
    /// how big it will be.
    fn expected_size(window: &Window) -> Size<i32, Logical> {
        let size = window.geometry().size;
        if size.w > 0 && size.h > 0 {
            return size;
        }
        let Some(toplevel) = window.toplevel() else {
            return size;
        };
        smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
            let mut cached = states
                .cached_state
                .get::<smithay::wayland::shell::xdg::SurfaceCachedState>();
            let c = cached.current();
            if c.min_size.w > 0 && c.min_size == c.max_size && c.min_size.h > 0 {
                c.min_size
            } else {
                size
            }
        })
    }

    /// Centre an auto-floated window over its parent (a dialog), or over the work
    /// `area` of its screen when it has none (a fixed-size app such as the screencast
    /// picker), at its expected size. With no size known yet it stays where it is.
    /// True only when it was centred at the size it really has: a centre at the size
    /// it asked for is not final, so the settle centre keeps trying until the window
    /// has its geometry. A fullscreen or maximised window is left where that placed
    /// it and counts as done once it has a size.
    pub(super) fn center_float(
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
    ) -> bool {
        let real = window.geometry().size;
        // A window that went fullscreen or maximised (even before its first buffer)
        // sits where that placed it; centring would pull it off the screen's origin.
        if Self::is_fullscreen_or_maximized(window) {
            return real.w > 0 && real.h > 0;
        }
        let size = Self::expected_size(window);
        if size.w <= 0 || size.h <= 0 {
            return false;
        }
        let drawn = real.w > 0 && real.h > 0;
        let size = if drawn {
            super::fit_opened(window, size, area.rect.size)
        } else {
            size
        };
        let over = match Self::parent_window(space, window) {
            Some(p) => Rectangle::new(
                space.element_location(p).unwrap_or(area.rect.loc),
                p.geometry().size,
            ),
            None => area.rect,
        };
        space.map_element(window.clone(), centred_in(over, size, area.rect), false);
        drawn
    }

    /// Whether `window` is fullscreen or maximised, in its current or its pending
    /// (not yet acked) state.
    pub(super) fn is_fullscreen_or_maximized(window: &Window) -> bool {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
        let Some(t) = window.toplevel() else {
            return false;
        };
        let has = |states: &smithay::wayland::shell::xdg::ToplevelState| {
            states.states.contains(XdgState::Fullscreen)
                || states.states.contains(XdgState::Maximized)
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
    /// as bounds and map it centred on the work area, or on its parent. A window with
    /// no size yet maps at the area's origin; the settle centre places it once it
    /// has one.
    pub(super) fn map_floating(space: &mut Space<Window>, area: LayoutArea, window: Window) {
        // A window arriving from another screen carries that screen's size, and screens
        // are not the same size. Landing a 1276px-wide window on a 1080px monitor and
        // calling it floating is not the client owning its geometry, it is us handing
        // over a window that does not fit. Bound it by the work area; anything smaller
        // is left exactly as the client wants it.
        // A fullscreen window keeps its screen-sized buffer at the output origin.
        if super::keeps_fullscreen_place(space, &window) {
            return;
        }
        // Its app can still have to draw that.
        let size = super::chill::size_ahead(&window);
        let capped = super::capped(&window, size, area);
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
        space.map_element(window.clone(), area.rect.loc, false);
        // Centred at the capped size: that is the size it is told to take.
        // A fullscreen or maximised window keeps the area's origin.
        let expected = Self::expected_size(&window);
        if expected.w > 0 && expected.h > 0 && !Self::is_fullscreen_or_maximized(&window) {
            let size = super::fit_within(expected, area.rect.size);
            let over = Self::parent_window(space, &window)
                .map(|p| {
                    Rectangle::new(
                        space.element_location(p).unwrap_or(area.rect.loc),
                        p.geometry().size,
                    )
                })
                .unwrap_or(area.rect);
            space.map_element(window, centred_in(over, size, area.rect), false);
        }
    }
}

/// Where a floating window of `size` goes centred over `over`, kept inside `area`.
/// One larger than the area keeps the area's top-left corner, so its title bar
/// stays on screen.
fn centred_in(
    over: Rectangle<i32, Logical>,
    size: Size<i32, Logical>,
    area: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let max_x = (area.loc.x + area.size.w - size.w).max(area.loc.x);
    let max_y = (area.loc.y + area.size.h - size.h).max(area.loc.y);
    Point::from((
        (over.loc.x + (over.size.w - size.w) / 2).clamp(area.loc.x, max_x),
        (over.loc.y + (over.size.h - size.h) / 2).clamp(area.loc.y, max_y),
    ))
}

impl Layout for Mixed {
    #[cfg(test)]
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
            self.sync_cover(space);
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
            // Fullscreen: tracked here from now on, but not resized or moved.
            if super::keeps_fullscreen_place(space, &window) {
                return;
            }
            // KEEP WHERE IT IS, clamped into the new screen. map_floating puts a
            // window at the work-area origin, which is right for one appearing for the
            // first time and wrong for one that is already somewhere: dragging a
            // floating window across a monitor boundary would snap it to that screen's
            // top-left corner, away from the pointer that just put it down.
            let at = space.element_location(&window);
            Self::map_floating(space, area, window.clone());
            if let Some(loc) = at {
                let size = super::chill::size_ahead(&window);
                let max_x = area.rect.loc.x + (area.rect.size.w - size.w).max(0);
                let max_y = area.rect.loc.y + (area.rect.size.h - size.h).max(0);
                let clamped = Point::<i32, Logical>::from((
                    loc.x.clamp(area.rect.loc.x, max_x.max(area.rect.loc.x)),
                    loc.y.clamp(area.rect.loc.y, max_y.max(area.rect.loc.y)),
                ));
                space.map_element(window, clamped, false);
            }
        } else {
            self.sync_cover(space);
            self.tiled.map_new(space, area, window);
        }
    }

    fn spot(&mut self, space: &Space<Window>, win: WinId, away: &[(WinId, &Spot)]) -> Option<Spot> {
        self.tiled.spot(space, win, away)
    }

    fn tile_spot(&self, win: WinId) -> Option<Spot> {
        self.tiled.tile_spot(win)
    }

    fn put_back(&mut self, win: WinId, spot: &Spot, view: bool) -> bool {
        let back = self.tiled.put_back(win, spot, view);
        if back {
            self.auto_handled.insert(win);
        }
        back
    }

    fn take_tile(&mut self, win: WinId) -> bool {
        self.auto_handled.insert(win);
        self.tiled.take_tile(win)
    }

    fn keep_float(&mut self, win: WinId) -> bool {
        self.floating.insert(win);
        self.auto_handled.insert(win);
        true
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
        self.sync_cover(space);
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
            // And no tiled states on a float (a no-op once shed), except on one
            // an edge snap placed, whose states `arrange_all` keeps.
            if !crate::snap::snapped_at(space, window) {
                super::shed_tiled_states(window);
            }
        }
        // Floating windows stay ABOVE the tiled ones: `Tiled::arrange` re-maps changed
        // tiles with `map_element`, which re-inserts them at the top of the stack, so
        // a tiled reflow would otherwise cover a floating dialog. Re-raise the floats
        // (in their existing relative order) back on top.
        // Not while a tile or a float is fullscreen in place: the tiled arrange has
        // already put the stacking from before back, so the fullscreen app stays over
        // what it covers and a float raised over it (clicked, new) stays in front.
        // Re-raising here would put every float over a fullscreen tile, and every
        // float opened before a fullscreen float back over it, on every arrange.
        let fullscreen = !self.tiled.cover_outside.is_empty()
            || space.elements().any(|w| {
                super::is_fullscreen(w) && window_state(w).is_some_and(|s| self.tiled.tracks(s.id))
            });
        if !fullscreen {
            for window in &floats {
                space.raise_element(window, false);
            }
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
        // Centred now if its size is known (a fixed-size window says it up front);
        // the settle centre on a later commit corrects it once the size is real.
        Self::center_float(space, area, window);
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
        // means later commits (and user drags) leave the window where it sits. A
        // window without its geometry yet keeps the flag for a later commit.
        if !self.needs_recenter.contains(&id) || !Self::center_float(space, area, window) {
            return false;
        }
        self.needs_recenter.remove(&id);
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
            self.sync_cover(space);
            self.tiled.map_new(space, area, window.clone());
        } else {
            // tile -> float: drop it from the tree; it keeps its current on-screen
            // geometry and is now user-positioned (the next arrange leaves it be).
            self.tiled.forget(window);
            self.floating.insert(id);
            set_placement(window, Placement::Floating);
            // Tile -> float: the states go now, not at the next arrange.
            super::shed_tiled_states(window);
        }
    }

    // --- chrome + drag: delegate to the tiled subset (floating windows have none) ---

    fn resize_gutter(&mut self, gutter: &Gutter, delta_fraction: f32) {
        self.tiled.resize_gutter(gutter, delta_fraction)
    }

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

    fn tab_bars(&self) -> &[TabBar] {
        self.tiled.tab_bars()
    }

    fn tiles(&self) -> Vec<(WinId, Rectangle<i32, Logical>)> {
        self.tiled.tiles()
    }

    fn tile_of(&self, win: WinId) -> Option<Rectangle<i32, Logical>> {
        self.tiled.tile_of(win)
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
        // A press over a floating window stays with the window instead of
        // hitting a tiled gutter underneath it.
        if let Some((window, _)) = space.element_under(pos) {
            if window_state(window).is_some_and(|s| self.floating.contains(&s.id)) {
                return PointerAction::None;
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

    fn focus(&mut self, win: WinId) -> bool {
        self.tiled.focus(win)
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

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn a_window_without_a_parent_centres_on_the_work_area() {
        // The screencast picker: 658x435 on a 1920x1080 screen whose bar takes the
        // top 32 pixels. Centred in what is left, not at its corner.
        let area = r(0, 32, 1920, 1048);
        let at = centred_in(area, (658, 435).into(), area);
        assert_eq!(at, Point::from((631, 338)));
        // The same on a second screen to the right: its own work area.
        let right = r(1920, 0, 2560, 1440);
        assert_eq!(
            centred_in(right, (658, 435).into(), right),
            Point::from((2871, 502))
        );
    }

    #[test]
    fn a_dialog_centres_on_its_parent_but_stays_in_the_work_area() {
        let area = r(0, 0, 1920, 1080);
        // Over its parent.
        let parent = r(100, 100, 800, 600);
        assert_eq!(
            centred_in(parent, (400, 200).into(), area),
            Point::from((300, 300))
        );
        // A parent near the right edge: the dialog is pushed back on screen.
        let parent = r(1700, 900, 200, 150);
        assert_eq!(
            centred_in(parent, (400, 300).into(), area),
            Point::from((1520, 780))
        );
    }

    #[test]
    fn a_window_larger_than_the_work_area_keeps_its_top_left_corner() {
        let area = r(0, 32, 1280, 688);
        assert_eq!(
            centred_in(area, (1500, 900).into(), area),
            Point::from((0, 32))
        );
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
        assert!(
            !m.needs_recenter.contains(&4),
            "the dragged dialog no longer waits"
        );
        assert!(
            m.needs_recenter.contains(&5),
            "other dialogs keep their centre"
        );
    }
}
