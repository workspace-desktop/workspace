//! Window-placement **policy**, layered over the authoritative
//! [`Space<Window>`](smithay::desktop::Space).
//!
//! The compositor keeps `Space<Window>` as the single source of truth for what is
//! mapped, where, and in what z-order — rendering, hit-testing
//! ([`TheCore::surface_under`](crate::state::TheCore::surface_under)), popup root
//! lookups and the commit-handler root walk all read it directly. This module adds
//! a thin [`Layout`] trait that owns *placement policy only*: it decides where a
//! window goes and pushes that decision onto the `Space` via `map_element` (and,
//! for engine-authoritative modes, an xdg `configure`). It never becomes a second
//! source of truth.
//!
//! Phase 0 lands the full trait + type surface (no behaviour change). Phase 1
//! lands [`floating::Floating`], a behaviour-identical re-expression of today's
//! direct `new_toplevel`/move/resize handling. Later phases add tiling, mixed and
//! rows behind the same seam; their hooks (`gutters`, `drop_target`,
//! `resize_gutter`, …) exist here now so the trait is stable, but only Floating
//! is wired in this milestone.

pub mod floating;
pub mod mixed;
pub mod smeary;
pub mod tiled;

use std::cell::RefCell;
use std::collections::BTreeMap;

use smithay::desktop::{Space, Window};
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::ResizeEdge;
use smithay::utils::{Logical, Point, Rectangle, Size};
use smithay::wayland::compositor::with_states;

/// Stable id minted at map time ([`handlers::new_toplevel`](crate::handlers)).
/// Survives workspace and mode switches; keys window identity for snapshot/restore
/// and the configure-diff cache that prevents configure storms once `arrange()`
/// runs frequently. (graft: Design 3)
pub type WinId = u64;

/// A window the user minimised. Gone from the Space and from every layout, kept
/// with everything needed to put it back: where it was, on which workspace (by
/// stable id, so dynamic workspaces coming and going cannot misfile it), on which
/// screen, and whether it floated — so restoring adopts it into the right layout
/// the same way a cross-screen drag does.
#[derive(Debug, Clone)]
pub struct Minimized {
    pub window: Window,
    pub loc: Point<i32, Logical>,
    pub workspace_id: u64,
    pub output: String,
    pub floating: bool,
}

/// Internal split-boundary / node id inside a tiling tree.
pub type NodeId = u64;

/// Split axis for a tiling node.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Orientation {
    Horizontal,
    Vertical,
}

/// The four `xdg_toplevel` tiled states: set on every tile configure, cleared on
/// every float. Not decoration — size ownership. GTK4 applies a configure size that
/// comes with none of maximised/fullscreen/tiled exactly ONCE and then forgets it
/// (`gdk_wayland_toplevel_compute_size` zeroes `configured_width/height` unless
/// `size_is_fixed`), so at first map it recomputed from its own remembered default:
/// a lone Nautilus configured to the full 2552×1400 work area came up at last
/// night's 1274×1400 half tile (report). With the tiled states the size is fixed.
pub fn set_tiled_states(state: &mut smithay::wayland::shell::xdg::ToplevelState, tiled: bool) {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
    for s in [State::TiledLeft, State::TiledRight, State::TiledTop, State::TiledBottom] {
        if tiled {
            state.states.set(s);
        } else {
            state.states.unset(s);
        }
    }
}

/// Clear the tiled states on a window that floats, and SEND it — a no-op configure
/// when they were already clear (smithay only sends a changed pending state). The
/// floating layouts sweep their windows with this on every arrange: a window can
/// become a float without passing a map path — Super+F, a workspace whose layout
/// switched to floating, a stashed tile unstashed into a floating workspace, the
/// maximise home — and a float that still wears Tiled* is size-fixed to GTK
/// (review).
pub fn shed_tiled_states(window: &Window) {
    if let Some(toplevel) = window.toplevel() {
        toplevel.with_pending_state(|state| set_tiled_states(state, false));
        toplevel.send_pending_configure();
    }
}

/// How a window is currently placed by its workspace's layout.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Placement {
    /// Client owns its geometry; the layout never reconfigures it.
    Floating,
    /// Engine-authoritative; the window is the leaf `NodeId` of the tiling tree.
    Tiled(NodeId),
}

/// Per-window state stored in the toplevel surface's Smithay
/// [`UserDataMap`](smithay::utils::user_data::UserDataMap) via `with_states` +
/// `RefCell` — the exact mechanism `grabs/resize_grab.rs` uses for its resize
/// state. (graft: Design 2)
#[derive(Clone, Copy, Debug)]
pub struct WindowState {
    pub id: WinId,
    pub placement: Placement,
    /// Last floating rect, so tiled<->floating toggles & drag-out don't jump.
    pub floating_geo: Rectangle<i32, Logical>,
    /// The user pinned this window's app to always-float (per-app permanent float).
    /// Set by `TheCore` from its `always_float_apps` set; read by `Mixed::should_float`.
    pub force_float: bool,
}

/// The bounded area a layout may use, with a baked-in scroll offset so niri Rows
/// is "the same arrange minus a horizontal scroll". (graft: Design 3)
#[derive(Clone, Copy, Debug)]
pub struct LayoutArea {
    /// Output area minus exclusive layer-shell zones (the bar), global logical.
    pub rect: Rectangle<i32, Logical>,
    /// `0,0` for static layouts; Rows pans this.
    pub scroll: Point<f64, Logical>,
}

/// What a non-client pointer press should start. A closed funnel: grabs never call
/// `space.map_element` directly for tiled windows. (graft: Design 3 discipline)
pub enum PointerAction {
    /// Floating drag / tear-out.
    Move { window: Window },
    /// Floating edge resize.
    ResizeWindow { window: Window, edges: ResizeEdge },
    /// Tiling split-ratio drag: the [`Gutter`] (split + boundary + span) the press
    /// landed on, enough for a grab to resize it without re-querying the layout.
    ResizeGutter { gutter: Gutter },
    /// Fall through to the caller's existing raise + focus behaviour.
    None,
}

/// Which side/quadrant of a tile a drag is over. (graft: Design 2 5-zone model)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
    Center,
}

/// Resolved drop intent for a live drag. (graft: Design 2)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropZone {
    /// Quarter of a leaf: split that leaf on `side`.
    SplitLeaf { leaf: NodeId, side: Side },
    /// Center of a leaf: swap the two windows.
    Swap { leaf: NodeId },
    /// Drag-out / floating drop.
    Float,
    /// First tiled window into an empty tree.
    IntoEmpty,
    /// Smeary: a new lane at `index` (before the lane now at that index).
    NewLane { index: usize },
    /// Smeary: into lane `lane`, before its window at `index`.
    InLane { lane: usize, index: usize },
}

/// Where the layout wants a window to be this frame. The integration layer turns
/// this into `space.map_element(loc)` + (for tiled) `with_pending_state(size)`.
#[derive(Clone, Copy, Debug)]
pub struct Placed {
    pub id: WinId,
    pub geo: Rectangle<i32, Logical>,
    pub z: i32,
}

/// Chrome the layout wants drawn + hit-tested this frame (gutters, drop pill).
#[derive(Clone, Copy, Debug)]
pub struct Gutter {
    /// The hit-test strip between two adjacent tiles.
    pub rect: Rectangle<i32, Logical>,
    /// Axis the parent split lays its children along (the gutter resizes along it).
    pub axis: Orientation,
    /// The parent `Split` node this gutter belongs to.
    pub node: NodeId,
    /// Index of the gap within the split: the boundary between `children[boundary]`
    /// and `children[boundary + 1]`. Identifies which split ratio a drag adjusts.
    pub boundary: usize,
    /// Length (px) of the parent split along [`Self::axis`], so a pointer pixel
    /// delta can be converted to a fraction of the split when resizing.
    pub span: i32,
}

/// Width (px) of the detach ("pop out of the stack") button at the right of each tab
/// segment.
pub const TAB_DETACH_W: i32 = 22;
/// Minimum label room (px) a segment must have IN ADDITION to the button before the
/// button is shown — otherwise a narrow tab would be almost all button.
const TAB_DETACH_MIN_LABEL: i32 = 10;

/// The detach-button rect within a tab `seg`, or `None` if the segment is too narrow
/// to show one. The single source of truth shared by the renderer
/// ([`crate::overlay`]) and the hit-test ([`Layout::tab_detach`]) so the drawn button
/// and its click target always coincide (no invisible hitbox, no undrawn target).
pub fn tab_detach_button(seg: Rectangle<i32, Logical>) -> Option<Rectangle<i32, Logical>> {
    if seg.size.w <= TAB_DETACH_W + TAB_DETACH_MIN_LABEL {
        return None;
    }
    Some(Rectangle::new(
        (seg.loc.x + seg.size.w - TAB_DETACH_W, seg.loc.y).into(),
        (TAB_DETACH_W, seg.size.h).into(),
    ))
}

/// A stack's tab strip (drawn as chrome + hit-tested for tab clicks).
#[derive(Clone, Debug)]
pub struct TabBar {
    /// The stack tree node this strip belongs to.
    pub node: NodeId,
    /// One segment per stacked window, left to right.
    pub tabs: Vec<TabSegment>,
}

/// One tab within a [`TabBar`].
#[derive(Clone, Copy, Debug)]
pub struct TabSegment {
    pub rect: Rectangle<i32, Logical>,
    pub win: WinId,
    /// True for the currently-shown window of the stack.
    pub active: bool,
}

/// Snapshot for lossless workspace-migration / mode-swap. (graft: Design 3 WinId)
pub struct LayoutSnapshot {
    pub items: Vec<(WinId, Rectangle<i32, Logical>, Placement)>,
}

/// One entry of a [`LayoutSnapshot`]: which window, where it was, and how it was placed.
pub type SnapshotItem = (WinId, Rectangle<i32, Logical>, Placement);

/// Bucket snapshot items by the output each one belongs to, keyed by window CENTRE.
///
/// Pulled out of `set_workspace_layout` so it can be tested without a compositor. The
/// rule has to match `output_name_for_window`: a window straddling two screens belongs
/// to the one its middle is on, and it must land in exactly ONE bucket, or the same
/// window ends up tracked by two layouts and gets mapped twice per arrange.
///
/// `owner` resolves a point to an output name. Items whose centre resolves to a name not
/// in `outputs` are dropped, which is what should happen to a window on a monitor that
/// has just been unplugged.
pub fn partition_by_output<F>(
    items: Vec<SnapshotItem>,
    outputs: &[String],
    owner: F,
) -> std::collections::BTreeMap<String, Vec<SnapshotItem>>
where
    F: Fn(Point<f64, Logical>) -> String,
{
    let mut per_output: std::collections::BTreeMap<String, Vec<_>> =
        std::collections::BTreeMap::new();
    let mut seen: std::collections::HashSet<WinId> = std::collections::HashSet::new();
    for (id, geo, placement) in items {
        if !seen.insert(id) {
            continue;
        }
        let centre = Point::<f64, Logical>::from((
            (geo.loc.x + geo.size.w / 2) as f64,
            (geo.loc.y + geo.size.h / 2) as f64,
        ));
        let name = owner(centre);
        if !outputs.contains(&name) {
            continue;
        }
        per_output.entry(name).or_default().push((id, geo, placement));
    }
    per_output
}

/// Placement strategy for one workspace. Object-safe, so it lives behind a
/// `Box<dyn Layout>` and can be hot-swapped per workspace.
/// Slop (px) around a gutter that counts as a HOVER for cursor feedback. Matches the
/// grab slop so the shape appears exactly where a press would take hold.
pub const GUTTER_HOVER_SLOP: i32 = 6;

pub trait Layout {
    /// Stable human-readable mode name (`"floating"`, `"tiled"`, …).
    fn name(&self) -> &'static str;

    /// A new toplevel appeared: decide its slot, record it, map it onto `space`.
    /// Floating reproduces today's `new_toplevel` exactly.
    fn map_new(&mut self, space: &mut Space<Window>, area: LayoutArea, window: Window);

    /// Take over a window that is ALREADY open, arriving from another screen's layout.
    ///
    /// Distinct from [`Self::map_new`] because "should this float?" is a question about
    /// a window appearing for the FIRST time — a dialog, a fixed-size palette. Re-asking
    /// it when a window merely crosses a monitor boundary answers about the wrong
    /// moment: a tiled terminal dragged to the next screen came out floating at that
    /// screen's origin, still wearing the tile size it had on the old one, which is how
    /// a window ends up wider than the monitor it is sitting on.
    ///
    /// `floating` is what the window was doing on the screen it came from.
    fn adopt(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: Window,
        floating: bool,
    ) {
        let _ = floating;
        self.map_new(space, area, window);
    }

    /// Forget a window (closed / migrated). For tiling: remove the leaf, collapse a
    /// now-single-child split into its parent, and renormalize sizes. (graft:
    /// Design 2) The caller still owns `Space::unmap_elem`.
    fn forget(&mut self, window: &Window);

    /// Recompute geometry for `area` and apply it: `space.map_element(loc)` for
    /// every managed window, and for **tiled** windows push an xdg size via
    /// `with_pending_state` + `send_pending_configure` ONLY when the target geo
    /// changed vs the configure cache (graft: Design 3 diff). Tiled =
    /// engine-authoritative; floating = no-op.
    fn arrange(&mut self, space: &mut Space<Window>, area: LayoutArea);

    /// Gutter hit-rects derived from the last `arrange` (for `ResizeGutter` and the
    /// cursor shape). Empty for layouts without gutters.
    fn gutters(&self) -> &[Gutter] {
        &[]
    }

    /// Stack tab strips from the last `arrange` (drawn as chrome). Empty for layouts
    /// without stacks.
    fn tab_bars(&self) -> &[TabBar] {
        &[]
    }

    /// The tile rect each window was last placed in (engine-authoritative layouts
    /// only). Used to detect when a window's size constraints (min/max) can't be met
    /// by its tile, so the shell can flag it. Floating layouts own their geometry, so
    /// they report nothing.
    fn tiles(&self) -> Vec<(WinId, Rectangle<i32, Logical>)> {
        Vec::new()
    }

    /// A press at `pos` landed on a tab: switch that stack's active window. Returns
    /// the now-active `WinId` (so the caller can re-arrange + focus it), or `None` if
    /// no tab was hit. Default: no tabs.
    fn click_tab(&mut self, _pos: Point<f64, Logical>) -> Option<WinId> {
        None
    }

    /// A press at `pos` landed on a tab's detach button: pop that window out of its
    /// stack into its own tile. Returns the detached `WinId` (so the caller can
    /// re-arrange + focus it), or `None` if no detach button was hit. Checked BEFORE
    /// [`Self::click_tab`] (the button sits inside the tab). Default: no tabs.
    fn tab_detach(&mut self, _pos: Point<f64, Logical>) -> Option<WinId> {
        None
    }

    /// Hit-test a press: gutter? window-edge? window? -> [`PointerAction`].
    fn pointer_action(
        &mut self,
        space: &Space<Window>,
        area: LayoutArea,
        pos: Point<f64, Logical>,
    ) -> PointerAction;

    /// Live drop-zone during a `Move` drag (the translucent pill rect to render).
    fn drop_target(
        &self,
        _space: &Space<Window>,
        _area: LayoutArea,
        _pos: Point<f64, Logical>,
    ) -> Option<(DropZone, Rectangle<i32, Logical>)> {
        None
    }

    /// A `Move` grab ended at `pos`: re-tile into a drop zone, swap, or float. The
    /// caller calls `arrange()` afterwards.
    fn drag_end(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
        pos: Point<f64, Logical>,
    );

    /// Adjust a split ratio from a gutter drag by `delta_fraction` (a fraction of
    /// the gutter's parent-split span, signed along [`Gutter::axis`]); the next
    /// `arrange` re-flows. No-op for layouts without gutters.
    fn resize_gutter(&mut self, _gutter: &Gutter, _delta_fraction: f32) {}

    /// Whether this mode permits free-floating windows (pure Tiled = false).
    /// (graft: Design 2)
    fn allows_floating(&self) -> bool {
        true
    }

    /// Whether the SPECIFIC window `win` floats (so its drag uses the free-move grab
    /// rather than the tiling drag-grab). In single-mode layouts this is the whole
    /// layout's `allows_floating`; Mixed overrides it per window.
    fn floats(&self, _win: WinId) -> bool {
        self.allows_floating()
    }

    /// Toggle whether `window` floats or tiles (Mixed mode). A floating window joins
    /// the tiling tree; a tiled window pops out to float at its current geometry. The
    /// caller `arrange`s afterwards. Default: no-op (single-mode layouts don't mix).
    fn toggle_float(&mut self, _space: &mut Space<Window>, _area: LayoutArea, _window: &Window) {}

    /// If `window` is currently TILED but now qualifies as a dialog / fixed-size app,
    /// float it and return `true` (so the caller re-arranges). Called on each commit
    /// to catch dialogs that set their parent AFTER the initial map. Default: no-op.
    fn autofloat_dialog(
        &mut self,
        _space: &mut Space<Window>,
        _area: LayoutArea,
        _window: &Window,
    ) -> bool {
        false
    }

    /// One-shot: if `window` is a freshly-floated dialog still awaiting its centre,
    /// centre it over its parent now that it has settled its natural size, and return
    /// `true`. Cleared afterwards, so the dialog is then freely movable. Default: no-op.
    fn settle_recenter(
        &mut self,
        _space: &mut Space<Window>,
        _area: LayoutArea,
        _window: &Window,
    ) -> bool {
        false
    }

    /// Drop a pending one-shot centre for window `id`: the user started moving or
    /// resizing it, and a centre arriving after that would undo their placement.
    /// Default: no-op (layouts that never centre keep nothing to drop).
    fn cancel_recenter(&mut self, _id: WinId) {}

    /// Whether `window` SHOULD float under this layout's rules right now (dialog,
    /// fixed-size, or pinned-to-float). The authoritative target the per-app-float
    /// toggle flips windows to. Default: the layout's blanket `allows_floating`.
    fn wants_float(&self, _window: &Window) -> bool {
        self.allows_floating()
    }

    /// Whether the float/tile placement of window `id` was already decided (auto at
    /// map/commit, or a manual toggle), so a per-commit re-sync must not override it.
    /// Default: false. (Mixed tracks this; single-mode layouts don't mix.)
    /// The axis of the gutter under `pos`, if any — a READ-ONLY query used to show a
    /// resize cursor on hover. Without it the grab strips are invisible, which is the
    /// whole reason a mouse-driven tiler can feel like it has no grab points.
    fn gutter_axis_at(&self, _pos: Point<f64, Logical>, _slop: i32) -> Option<Orientation> {
        None
    }

    /// Whether this layout currently TRACKS `win`.
    ///
    /// Per-output layouts need it to hand a window over when a drag crosses screens:
    /// the source layout must forget the window and the target must ADOPT it, which
    /// `drag_end`'s relocate cannot do for a window it has never seen (it would drop
    /// the window on the floor). Defaults to false — a layout that tracks nothing per
    /// window (Floating) always lets the target adopt, which for it is just a map.
    fn tracks(&self, _win: WinId) -> bool {
        false
    }

    /// `new` takes `old`'s place: its tile, its stack slot, or its floating rect.
    /// The caller has already made every layout forget `new`, and closes `old`
    /// afterwards. Returns false when `old` is not this layout's to give away.
    /// Default: not supported.
    fn replace_window(
        &mut self,
        _space: &mut Space<Window>,
        _area: LayoutArea,
        _old: &Window,
        _new: &Window,
    ) -> bool {
        false
    }

    /// Whether the layout is mid-animation (a Smeary view glide) and wants another
    /// arrange and frame. Default: never.
    fn anim_active(&self) -> bool {
        false
    }

    /// Keyboard focus moved to `win`. Returns true when the layout changed its view
    /// in response, so the caller re-arranges. Default: nothing to do.
    fn focus(&mut self, _win: WinId) -> bool {
        false
    }

    /// Pan the layout by `delta` logical pixels along its scroll axis (Smeary).
    /// Returns whether the scroll was consumed. Default: not scrollable.
    fn scroll(&mut self, _delta: f64) -> bool {
        false
    }


    fn is_user_decided(&self, _id: WinId) -> bool {
        false
    }

    /// Lossless migration / mode-swap.
    fn snapshot(&self, space: &Space<Window>) -> LayoutSnapshot;
}

/// One workspace: its placement strategy plus, while it is INACTIVE, the windows
/// it owns with their last-known location. The ACTIVE workspace keeps its windows
/// in [`TheCore::space`](crate::state::TheCore::space) instead, so the `Space`
/// stays authoritative for everything on screen.
pub struct Workspace {
    /// One layout PER OUTPUT, keyed by output name. Tiling used to be a single
    /// layout computed over a single rect (the primary output's work area), so
    /// windows only ever tiled on one screen: on any other monitor nothing tiled,
    /// a tiled window could not be resized (its gutters live inside the layout's
    /// own rect), moving a window across did not re-tile it, and the tiling modes
    /// looked inert. Each screen now owns its own layout of the same `kind`.
    ///
    /// Entries are created on demand by [`Self::layout_mut`] — an output that has
    /// never been laid out on has no entry, and a monitor that is unplugged keeps
    /// its layout until [`Self::retain_outputs`] drops it.
    pub layouts: BTreeMap<String, Box<dyn Layout>>,
    /// The kind each entry of `layouts` was built in. A screen other than the main
    /// one may run a different kind (`layout.outputs`), and a layout whose kind no
    /// longer matches the setting is rebuilt on its next use.
    pub kinds: BTreeMap<String, LayoutKind>,
    /// Windows of this workspace while it is INACTIVE, with last-known location.
    pub stashed: Vec<(Window, Point<i32, Logical>)>,
    /// Stable identity, unique for the session. Dynamic workspaces insert and
    /// collapse — INDEXES shift, so anything that must survive a reshuffle
    /// (the active marker, a fullscreen window's way home) tracks this id.
    pub stable_id: u64,
    /// A workspace created solely to host one macOS-style fullscreen window.
    /// Collapsed when the window unfullscreens or dies (whatever the policy).
    pub fullscreen_home: bool,
    /// The CURRENT layout mode — kept in lockstep with `layout` so the bus can
    /// report per-workspace modes (`Workspaces1.Layouts`) without asking the
    /// boxed layout.
    pub kind: LayoutKind,
}

impl Workspace {
    /// A fresh Floating workspace with no stashed windows.
    pub fn new_floating() -> Self {
        Self {
            layouts: BTreeMap::new(),
            kinds: BTreeMap::new(),
            stashed: Vec::new(),
            stable_id: next_workspace_id(),
            fullscreen_home: false,
            kind: LayoutKind::Floating,
        }
    }

    /// A fresh EMPTY workspace in an arbitrary mode (config
    /// `layout.newWorkspaces`): built from an empty snapshot, so every layout
    /// kind is constructible.
    pub fn new_of(kind: LayoutKind) -> Self {
        Self {
            layouts: BTreeMap::new(),
            kinds: BTreeMap::new(),
            stashed: Vec::new(),
            stable_id: next_workspace_id(),
            fullscreen_home: false,
            kind,
        }
    }

    /// A fresh Mixed workspace (the end-goal default): new windows tile, dialogs and
    /// fixed-size apps auto-float, and any window can be toggled with Super+F.
    pub fn new_mixed() -> Self {
        Self {
            layouts: BTreeMap::new(),
            kinds: BTreeMap::new(),
            stashed: Vec::new(),
            stable_id: next_workspace_id(),
            fullscreen_home: false,
            kind: LayoutKind::Mixed(tiled::TilingStrategy::Bsp),
        }
    }
}

impl Workspace {
    /// A placeholder area for a layout built before its output's real work area is
    /// known. Every caller passes the real rect to `arrange` immediately after, and
    /// `build` only uses the area to seed geometry it then recomputes.
    fn seed_area() -> LayoutArea {
        LayoutArea {
            rect: smithay::utils::Rectangle::from_size((800, 600).into()),
            scroll: (0.0, 0.0).into(),
        }
    }

    /// This workspace's layout for `output`, created on demand in the workspace's
    /// current [`kind`](Self::kind).
    pub fn layout_mut(&mut self, output: &str) -> &mut Box<dyn Layout> {
        let kind = self.kind;
        self.layout_mut_with(output, kind)
    }

    /// This workspace's layout for `output`, created on demand in `kind` (the
    /// screen's own kind, which may differ from the workspace's; see
    /// [`mode_for_output`]).
    pub fn layout_mut_with(&mut self, output: &str, kind: LayoutKind) -> &mut Box<dyn Layout> {
        self.kinds.entry(output.to_string()).or_insert(kind);
        self.layouts.entry(output.to_string()).or_insert_with(|| {
            build(kind, LayoutSnapshot { items: Vec::new() }, Self::seed_area())
        })
    }

    /// Put a freshly built layout of `kind` in place for `output`.
    pub fn install_layout(&mut self, output: &str, kind: LayoutKind, layout: Box<dyn Layout>) {
        self.kinds.insert(output.to_string(), kind);
        self.layouts.insert(output.to_string(), layout);
    }

    /// Drop every screen's layout (a mode change rebuilds them).
    pub fn clear_layouts(&mut self) {
        self.layouts.clear();
        self.kinds.clear();
    }

    /// This workspace's layout for `output`, if one has been built.
    pub fn layout(&self, output: &str) -> Option<&dyn Layout> {
        self.layouts.get(output).map(|b| b.as_ref())
    }

    /// Drop layouts for outputs that no longer exist (monitor unplugged). Keeping
    /// them would leak one layout per connector name ever seen.
    pub fn retain_outputs(&mut self, live: &std::collections::HashSet<String>) {
        self.layouts.retain(|name, _| live.contains(name));
        self.kinds.retain(|name, _| live.contains(name));
    }
}

/// Map `new` floating exactly where `old` is, at `old`'s size (the "New window"
/// placeholder hand-over on a floating placement).
pub fn place_like(space: &mut Space<Window>, area: LayoutArea, old: &Window, new: &Window) {
    let loc = space.element_location(old).unwrap_or(area.rect.loc);
    let size = old.geometry().size;
    set_placement(new, Placement::Floating);
    if let Some(toplevel) = new.toplevel() {
        toplevel.with_pending_state(|state| {
            set_tiled_states(state, false);
            state.bounds = Some(area.rect.size);
            if size.w > 0 && size.h > 0 {
                state.size = Some(size);
            }
        });
        toplevel.send_pending_configure();
    }
    space.map_element(new.clone(), loc, true);
}

#[cfg(test)]
mod workspace_layout_tests {
    use super::*;

    /// The main screen keeps the workspace's kind; other screens follow their
    /// connector entry, then `secondary`, then the workspace.
    #[test]
    fn other_screens_take_their_own_mode() {
        let modes = vec![
            ("secondary".to_string(), LayoutKind::Floating),
            ("DP-3".to_string(), LayoutKind::Tiled),
        ];
        let ws = LayoutKind::Mixed(tiled::TilingStrategy::Bsp);
        assert_eq!(mode_for_output(ws, true, "DP-1", &modes), ws, "the main screen");
        assert_eq!(mode_for_output(ws, true, "DP-3", &modes), ws, "the main screen, even if named");
        assert_eq!(mode_for_output(ws, false, "DP-2", &modes), LayoutKind::Floating, "secondary");
        assert_eq!(mode_for_output(ws, false, "DP-3", &modes), LayoutKind::Tiled, "its own entry");
        assert_eq!(mode_for_output(ws, false, "DP-2", &[]), ws, "no entries: the workspace's kind");
    }

    /// A screen's layout remembers the kind it was built in.
    #[test]
    fn layouts_remember_the_kind_they_were_built_in() {
        let mut ws = Workspace::new_mixed();
        ws.layout_mut_with("DP-2", LayoutKind::Floating);
        assert_eq!(ws.kinds.get("DP-2"), Some(&LayoutKind::Floating));
        assert_eq!(ws.layout_mut("DP-2").name(), "floating", "an existing layout keeps its kind");
        ws.install_layout("DP-2", LayoutKind::Tiled, build(LayoutKind::Tiled, LayoutSnapshot { items: Vec::new() }, Workspace::seed_area()));
        assert_eq!(ws.kinds.get("DP-2"), Some(&LayoutKind::Tiled));
        ws.clear_layouts();
        assert!(ws.kinds.is_empty() && ws.layouts.is_empty());
    }

    /// Each screen gets its OWN layout, created on demand in the workspace's mode.
    /// Tiling used to be one layout over one rect, so only one monitor ever tiled.
    #[test]
    fn every_output_gets_its_own_layout() {
        let mut ws = Workspace::new_mixed();
        assert!(ws.layouts.is_empty(), "layouts are built lazily");
        assert_eq!(ws.layout_mut("DP-1").name(), "mixed");
        assert_eq!(ws.layout_mut("DP-3").name(), "mixed");
        assert_eq!(ws.layouts.len(), 2, "one layout per output");
        assert!(ws.layout("DP-2").is_none(), "untouched output has no layout");
    }

    /// A monitor that is unplugged must not leak its layout (and the per-window state
    /// inside it) for the rest of the session.
    #[test]
    fn unplugged_outputs_drop_their_layout() {
        let mut ws = Workspace::new_mixed();
        ws.layout_mut("DP-1");
        ws.layout_mut("DP-2");
        ws.layout_mut("DP-3");
        let live: std::collections::HashSet<String> =
            ["DP-1".to_string(), "DP-3".to_string()].into_iter().collect();
        ws.retain_outputs(&live);
        assert_eq!(ws.layouts.len(), 2);
        assert!(ws.layout("DP-2").is_none(), "unplugged monitor's layout was kept");
        assert!(ws.layout("DP-1").is_some());
    }

    /// A layout built on demand follows the workspace's CURRENT mode, so a screen that
    /// is first used after a mode switch does not come up in the old mode.
    #[test]
    fn on_demand_layout_uses_the_workspace_mode() {
        let mut ws = Workspace::new_floating();
        assert_eq!(ws.layout_mut("DP-1").name(), "floating");
        ws.kind = LayoutKind::Tiled;
        assert_eq!(ws.layout_mut("DP-9").name(), "tiled", "new screen uses the new mode");
    }
}

/// Session-unique workspace ids (see [`Workspace::stable_id`]).
fn next_workspace_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The layout modes a workspace can be in. [`Floating`](LayoutKind::Floating) and
/// [`Tiled`](LayoutKind::Tiled) are constructible; `Mixed`/`Rows` land in later
/// phases (and currently degrade to Floating in [`build`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutKind {
    Floating,
    /// Editable BSP tiling (the resizable n-ary tree).
    Tiled,
    /// Equal cells along the wider axis ("all in a row").
    Rows,
    /// Every window fills the work area; topmost visible (monocle / "all in a stack").
    Monocle,
    /// Fibonacci spiral.
    Spiral,
    /// Fibonacci dwindle (cascades to a corner).
    Dwindle,
    /// Float + tile coexistence; the inner strategy tiles its tiled subset (BSP or Rows).
    Mixed(tiled::TilingStrategy),
    /// niri-style scrollable strip of lanes along `Axis`; dialogs float above it.
    Smeary(smeary::Axis),
    /// Plan 9 rio: floating placement plus the Super + right-button menu that
    /// sweeps new windows into place (see [`crate::rio`]).
    Rio,
}

impl LayoutKind {
    /// Parse the D-Bus `SetLayout` mode string, case-insensitively. Accepts the
    /// implemented modes — `"floating"`, `"tiled"`/`"bsp"`, `"rows"`/`"row"`,
    /// `"monocle"`/`"stack"`, `"spiral"`, `"dwindle"` — and returns `None` for
    /// anything else so the bus handler rejects it (→ `InvalidArgs`) rather than
    /// silently picking a default. `"mixed"`/`"mixed-bsp"` and `"mixed-rows"` select
    /// the Mixed layout with the respective tiled-subset strategy.
    /// Canonical mode string (the inverse of [`from_mode`](Self::from_mode)).
    pub fn mode_str(&self) -> &'static str {
        match self {
            Self::Floating => "floating",
            Self::Tiled => "tiled",
            Self::Rows => "rows",
            Self::Monocle => "monocle",
            Self::Spiral => "spiral",
            Self::Dwindle => "dwindle",
            Self::Mixed(tiled::TilingStrategy::Rows) => "mixed-rows",
            Self::Mixed(_) => "mixed",
            Self::Smeary(smeary::Axis::Horizontal) => "smeary",
            Self::Smeary(smeary::Axis::Vertical) => "smeary-vertical",
            Self::Rio => "rio",
        }
    }

    pub fn from_mode(mode: &str) -> Option<Self> {
        match mode.to_ascii_lowercase().as_str() {
            "floating" => Some(Self::Floating),
            "tiled" | "bsp" => Some(Self::Tiled),
            "rows" | "row" => Some(Self::Rows),
            "monocle" | "stack" => Some(Self::Monocle),
            "spiral" => Some(Self::Spiral),
            "dwindle" => Some(Self::Dwindle),
            "mixed" | "mixed-bsp" => Some(Self::Mixed(tiled::TilingStrategy::Bsp)),
            "mixed-rows" | "mixed-row" => Some(Self::Mixed(tiled::TilingStrategy::Rows)),
            "smeary" | "smeary-horizontal" => Some(Self::Smeary(smeary::Axis::Horizontal)),
            "smeary-vertical" => Some(Self::Smeary(smeary::Axis::Vertical)),
            "rio" => Some(Self::Rio),
            _ => None,
        }
    }
}

/// The layout kind screen `output` runs for a workspace of kind `ws_kind`. The main
/// screen always runs the workspace's own kind. Another screen runs the entry
/// `layout.outputs` names for its connector, else the `secondary` entry, else the
/// workspace's kind. Pure.
pub fn mode_for_output(
    ws_kind: LayoutKind,
    is_primary: bool,
    output: &str,
    modes: &[(String, LayoutKind)],
) -> LayoutKind {
    if is_primary {
        return ws_kind;
    }
    if let Some((_, k)) = modes.iter().find(|(n, _)| n == output) {
        return *k;
    }
    if let Some((_, k)) = modes.iter().find(|(n, _)| n == "secondary") {
        return *k;
    }
    ws_kind
}

/// Build a boxed layout of `kind`, re-absorbing the windows described by `snap`
/// into `area`. Floating and Tiled are implemented; Mixed/Rows fall back to
/// Floating so a mis-set kind degrades to today's behaviour rather than
/// panicking. The caller `arrange`s the result on the active workspace.
pub fn build(kind: LayoutKind, snap: LayoutSnapshot, _area: LayoutArea) -> Box<dyn Layout> {
    use tiled::TilingStrategy as S;
    if let LayoutKind::Mixed(strategy) = kind {
        return Box::new(mixed::Mixed::from_snapshot(&snap, strategy));
    }
    if let LayoutKind::Smeary(axis) = kind {
        return Box::new(smeary::Smeary::from_snapshot(&snap, axis));
    }
    let strategy = match kind {
        LayoutKind::Tiled => Some(S::Bsp),
        LayoutKind::Rows => Some(S::Rows),
        LayoutKind::Monocle => Some(S::Monocle),
        LayoutKind::Spiral => Some(S::Spiral),
        LayoutKind::Dwindle => Some(S::Dwindle),
        LayoutKind::Floating | LayoutKind::Mixed(_) | LayoutKind::Rio | LayoutKind::Smeary(_) => None,
    };
    match strategy {
        Some(strategy) => Box::new(tiled::Tiled::from_snapshot_with(&snap, strategy)),
        None => Box::new(floating::Floating::default()),
    }
}

//
// Per-window state, stored on the toplevel surface's UserDataMap.
//
// Same `with_states` + `RefCell` mechanism `grabs/resize_grab.rs` uses for its
// resize state — no new `unsafe`, no separate registry to keep in sync with the
// Space.
//

/// A monotonic source of [`WinId`]s. The compositor owns one of these.
#[derive(Debug, Default)]
pub struct WinIdAllocator(u64);

impl WinIdAllocator {
    /// Mint the next stable window id.
    pub fn mint(&mut self) -> WinId {
        self.0 += 1;
        self.0
    }
}

/// Initialise the per-window [`WindowState`] on `window`'s toplevel surface if it
/// has none yet, then return a copy. Mirrors `ResizeSurfaceState::with`.
pub fn init_window_state(window: &Window, id: WinId, floating_geo: Rectangle<i32, Logical>) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        states.data_map.insert_if_missing(|| {
            RefCell::new(WindowState {
                id,
                placement: Placement::Floating,
                floating_geo,
                force_float: false,
            })
        });
    });
}

/// The window's `app_id` (xdg-toplevel), if set. Used to match a window against the
/// user's per-app always-float set.
pub fn app_id_of(window: &Window) -> Option<String> {
    let toplevel = window.toplevel()?;
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            .and_then(|d| d.lock().unwrap().app_id.clone())
    })
}

/// Set a window's `force_float` flag (per-app permanent float). No-op if no
/// [`WindowState`] has been minted yet.
pub fn set_force_float(window: &Window, force: bool) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        if let Some(cell) = states.data_map.get::<RefCell<WindowState>>() {
            cell.borrow_mut().force_float = force;
        }
    });
}

/// Pre-fullscreen placement memory (macOS-style fullscreen return leg): the
/// window's location+size before `fullscreen_request`, cleared on the way
/// back. Same `with_states`/`RefCell` userdata mechanism as [`WindowState`].
struct PreFullscreen(RefCell<Option<Rectangle<i32, Logical>>>);

pub fn set_prefullscreen_geometry(window: &Window, geo: Option<Rectangle<i32, Logical>>) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .insert_if_missing(|| PreFullscreen(RefCell::new(None)));
        if let Some(cell) = states.data_map.get::<PreFullscreen>() {
            *cell.0.borrow_mut() = geo;
        }
    });
}

pub fn prefullscreen_geometry(window: &Window) -> Option<Rectangle<i32, Logical>> {
    let toplevel = window.toplevel()?;
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<PreFullscreen>()
            .and_then(|cell| *cell.0.borrow())
    })
}

/// Whether the window is a stack member fully covered by the stack's active tab.
/// Set by the tiled arrange, cleared by `arrange_all` before every arrange (so a
/// layout switch cannot leave it stuck). The render loops skip frame callbacks
/// for a covered window: it stays mapped (so the tab strip and `retain_leaves`
/// still see it) but its client stops being told "now is a good time to draw",
/// and so stops drawing at full rate for a surface nobody can see. The next
/// arrange that uncovers it resumes the callbacks.
struct Covered(RefCell<bool>);

pub fn set_covered(window: &Window, covered: bool) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .insert_if_missing(|| Covered(RefCell::new(false)));
        if let Some(cell) = states.data_map.get::<Covered>() {
            *cell.0.borrow_mut() = covered;
        }
    });
}

/// Whether the client declared its window opaque where it matters: the opaque
/// region (`wl_surface.set_opaque_region`) covers the centre and the four inner
/// quarter points of the window's geometry. GTK excludes its rounded corners
/// from the region, so the corners are deliberately not asked; a client that
/// set no region at all, or a region that leaves the middle out, is translucent
/// as far as covering anything behind it goes.
pub fn window_is_opaque(window: &Window) -> bool {
    let Some(toplevel) = window.toplevel() else {
        return false;
    };
    let geo = window.geometry();
    if geo.size.w <= 0 || geo.size.h <= 0 {
        return false;
    }
    // The geometry is the client's: computed wide, and a probe that does not fit
    // an i32 is a geometry no real window has, so "not opaque" (review).
    let (x, y, w, h) = (
        i64::from(geo.loc.x),
        i64::from(geo.loc.y),
        i64::from(geo.size.w),
        i64::from(geo.size.h),
    );
    let mut probes = [(0i32, 0i32); 5];
    for (slot, (px, py)) in probes.iter_mut().zip([
        (x + w / 2, y + h / 2),
        (x + w / 4, y + h / 4),
        (x + w * 3 / 4, y + h / 4),
        (x + w / 4, y + h * 3 / 4),
        (x + w * 3 / 4, y + h * 3 / 4),
    ]) {
        let (Ok(px), Ok(py)) = (i32::try_from(px), i32::try_from(py)) else {
            return false;
        };
        *slot = (px, py);
    }
    smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
        let mut attrs = states
            .cached_state
            .get::<smithay::wayland::compositor::SurfaceAttributes>();
        match &attrs.current().opaque_region {
            Some(region) => probes
                .iter()
                .all(|&(px, py)| region.contains(smithay::utils::Point::from((px, py)))),
            None => false,
        }
    })
}

pub fn is_covered(window: &Window) -> bool {
    let Some(toplevel) = window.toplevel() else {
        return false;
    };
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<Covered>()
            .is_some_and(|cell| *cell.0.borrow())
    })
}

/// The window's location+size before `maximize_request`, cleared on the way back.
/// Separate from [`PreFullscreen`] because xdg lets a window be maximized AND
/// fullscreen at once — sharing one slot would make whichever came back first
/// restore the other's geometry.
struct PreMaximize(RefCell<Option<Rectangle<i32, Logical>>>);

pub fn set_premaximize_geometry(window: &Window, geo: Option<Rectangle<i32, Logical>>) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .insert_if_missing(|| PreMaximize(RefCell::new(None)));
        if let Some(cell) = states.data_map.get::<PreMaximize>() {
            *cell.0.borrow_mut() = geo;
        }
    });
}

/// Bound `size` by `area`, keeping whichever axes already fit.
///
/// A floating window that crossed a monitor boundary carries the size it had on the
/// old screen, and screens differ. On this desk a terminal tiled to half of a 2560-wide
/// monitor (1276px) landed on a 1080-wide portrait one and stayed 1276px: wider than
/// the screen it was sitting on.
pub fn fit_within(
    size: Size<i32, Logical>,
    area: Size<i32, Logical>,
) -> Size<i32, Logical> {
    Size::from((size.w.min(area.w), size.h.min(area.h)))
}

pub fn premaximize_geometry(window: &Window) -> Option<Rectangle<i32, Logical>> {
    let toplevel = window.toplevel()?;
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<PreMaximize>()
            .and_then(|cell| *cell.0.borrow())
    })
}

/// Read the per-window [`WindowState`], if one has been minted for `window`.
pub fn window_state(window: &Window) -> Option<WindowState> {
    let toplevel = window.toplevel()?;
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<RefCell<WindowState>>()
            .map(|cell| *cell.borrow())
    })
}

/// Update a window's [`Placement`] in place. Used by the tiling layout to record
/// `Placement::Tiled(node)` (or to restore `Floating` on a mode swap). No-op if
/// no [`WindowState`] has been minted yet (same `with_states`/`RefCell` path as
/// [`window_state`]).
pub fn set_placement(window: &Window, placement: Placement) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        if let Some(cell) = states.data_map.get::<RefCell<WindowState>>() {
            cell.borrow_mut().placement = placement;
        }
    });
}

#[cfg(test)]
mod partition_tests {
    use super::*;

    /// The user's real desk: a portrait panel left, a landscape one above, and the
    /// primary bottom-right. These exact rects are what the bug was reported on.
    const DP1: (i32, i32, i32, i32) = (0, 800, 1080, 1920);
    const DP2: (i32, i32, i32, i32) = (1380, 0, 1920, 1080);
    const DP3: (i32, i32, i32, i32) = (1080, 1080, 2560, 1440);

    /// Reported on that same desk: a terminal tiled to half of DP3 was moved onto the
    /// portrait DP1 and stayed 1276px wide on a 1080px screen, hanging off the side.
    #[test]
    fn a_window_never_stays_wider_than_the_screen_it_landed_on() {
        let portrait = Size::<i32, Logical>::from((DP1.2, DP1.3));
        let half_of_dp3 = Size::<i32, Logical>::from((1276, 1404));
        let fitted = fit_within(half_of_dp3, portrait);
        assert_eq!(fitted.w, 1080, "must not be wider than the screen it is on");
        assert_eq!(fitted.h, 1404, "it already fits vertically; leave that alone");
    }

    #[test]
    fn a_window_that_already_fits_is_left_exactly_as_it_is() {
        let dp3 = Size::<i32, Logical>::from((DP3.2, DP3.3));
        let small = Size::<i32, Logical>::from((800, 600));
        assert_eq!(fit_within(small, dp3), small);
    }

    #[test]
    fn both_axes_clamp_when_both_overflow() {
        let portrait = Size::<i32, Logical>::from((DP1.2, DP1.3));
        let huge = Size::<i32, Logical>::from((4000, 4000));
        assert_eq!(fit_within(huge, portrait), portrait);
    }

    fn owner_of(x: f64, y: f64) -> String {
        for (name, (ox, oy, ow, oh)) in [("DP-1", DP1), ("DP-2", DP2), ("DP-3", DP3)] {
            if x >= ox as f64 && x < (ox + ow) as f64 && y >= oy as f64 && y < (oy + oh) as f64 {
                return name.to_string();
            }
        }
        String::new()
    }

    fn item(id: WinId, x: i32, y: i32, w: i32, h: i32) -> SnapshotItem {
        (
            id,
            Rectangle::new((x, y).into(), (w, h).into()),
            Placement::Floating,
        )
    }

    fn outputs() -> Vec<String> {
        vec!["DP-1".into(), "DP-2".into(), "DP-3".into()]
    }

    /// The actual bug: one unpartitioned list fed to every output put every window in
    /// every tree. Each window must land in exactly one.
    #[test]
    fn every_window_lands_on_exactly_one_output() {
        let items = vec![
            item(1, 100, 900, 400, 300),   // DP-1
            item(2, 1500, 100, 600, 400),  // DP-2
            item(3, 1200, 1200, 800, 600), // DP-3
        ];
        let per = partition_by_output(items, &outputs(), |c| owner_of(c.x, c.y));
        assert_eq!(per.get("DP-1").map(Vec::len), Some(1));
        assert_eq!(per.get("DP-2").map(Vec::len), Some(1));
        assert_eq!(per.get("DP-3").map(Vec::len), Some(1));
        let total: usize = per.values().map(Vec::len).sum();
        assert_eq!(total, 3, "a window must not be tracked by two layouts");
    }

    /// The same id arriving from several snapshots (Floating returns the whole Space
    /// once per output) must not be duplicated.
    #[test]
    fn a_repeated_id_is_kept_once() {
        let items = vec![
            item(7, 1200, 1200, 800, 600),
            item(7, 1200, 1200, 800, 600),
            item(7, 1200, 1200, 800, 600),
        ];
        let per = partition_by_output(items, &outputs(), |c| owner_of(c.x, c.y));
        assert_eq!(per.values().map(Vec::len).sum::<usize>(), 1);
    }

    /// Ownership is by CENTRE. This window's top-left is on DP-1 and its middle is on
    /// DP-3, so DP-3 owns it, matching output_name_for_window.
    #[test]
    fn a_straddling_window_follows_its_centre() {
        let items = vec![item(4, 900, 1500, 800, 400)];
        let per = partition_by_output(items, &outputs(), |c| owner_of(c.x, c.y));
        assert!(!per.contains_key("DP-1"));
        assert_eq!(per.get("DP-3").map(Vec::len), Some(1));
    }

    /// A window whose centre is on a monitor that is no longer present is dropped
    /// rather than assigned to an arbitrary survivor.
    #[test]
    fn a_window_on_an_unplugged_output_is_dropped() {
        let items = vec![item(5, 100, 900, 400, 300)];
        let per = partition_by_output(items, &["DP-3".to_string()], |c| owner_of(c.x, c.y));
        assert!(per.is_empty());
    }
}
