//! Window-placement **policy**, layered over the authoritative
//! [`Space<Window>`](smithay::desktop::Space).
//!
//! The compositor keeps `Space<Window>` as the single source of truth for what is
//! mapped, where, and in what z-order — rendering, hit-testing
//! ([`WorkspaceCore::surface_under`](crate::state::WorkspaceCore::surface_under)), popup root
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

pub mod chill;
pub mod floating;
pub mod mixed;
pub mod smeary;
pub mod tiled;

use std::cell::RefCell;
use std::collections::BTreeMap;

use smithay::desktop::{Space, Window};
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
    /// Its layout there floated every window, so `floating` was nobody's choice.
    pub undecided: bool,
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
    for s in [
        State::TiledLeft,
        State::TiledRight,
        State::TiledTop,
        State::TiledBottom,
    ] {
        if tiled {
            state.states.set(s);
        } else {
            state.states.unset(s);
        }
    }
}

/// Whether the compositor has `window` fullscreen: its pending state, which is the
/// compositor's latest decision. The acked state lags: right after an unfullscreen
/// it still says fullscreen, and the arrange that gives the tile back would skip
/// the window. The tiling arranges leave a fullscreen window where it is: one that goes
/// fullscreen without a workspace of its own (`layout.fullscreenToNewWorkspace` off,
/// or a screen without workspaces) must not shrink back into its tile when a
/// neighbour opens, and stays in front of the tiles. A window the compositor holds
/// full screen without telling the app ([`crate::compositor_fullscreen`]) counts too.
pub fn is_fullscreen(window: &Window) -> bool {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
    let Some(t) = window.toplevel() else {
        return false;
    };
    t.with_pending_state(|s| s.states.contains(XdgState::Fullscreen))
        || crate::compositor_fullscreen::is_on(window)
}

/// Whether a layout taking `window` over must leave it where it is: it is
/// fullscreen and already mapped. A fullscreen window handed to the layout of its
/// screen (reconcile after a drag across screens, a workspace move) keeps its
/// screen-sized buffer at the output origin. Fitting it into the work area would
/// send it a smaller size, and mapping it at the work-area origin would put it
/// under the bar, where the arranges leave it from then on.
pub fn keeps_fullscreen_place(space: &Space<Window>, window: &Window) -> bool {
    is_fullscreen(window) && space.element_location(window).is_some()
}

/// The most windows a stacking restore raises. Each `Space::raise_element` scans the
/// whole stack, so the restore costs this many scans at most, however many windows
/// a client opens.
pub const RESTACK_CAP: usize = 64;

/// Over the cap, the restore raises this many of the layout's fullscreen windows.
pub(super) const RESTACK_FALLBACK_FULLSCREEN: usize = 4;

/// What a stacking restore does, from the stack as it is (`now`) and as it should be
/// (`want`), both bottom to top and holding the same windows.
#[derive(Debug, PartialEq, Eq)]
pub enum Restack {
    /// The stack is right already.
    Nothing,
    /// Raise `want[i..]`, in order. Everything below `i` is in place already.
    From(usize),
    /// More than `cap` windows would move: use the cheap rule instead.
    OverCap,
}

/// Plan a stacking restore. A re-mapped window goes to the top of the stack, so
/// after the re-maps of an arrange the stack is `want` minus the re-mapped windows,
/// followed by them. The windows below the first place where `now` and `want`
/// differ are already right; raising the rest of `want` in order puts back the
/// rest. One pass over the stack.
pub fn plan_restack<T: PartialEq>(now: &[T], want: &[T], cap: usize) -> Restack {
    let lo = now.iter().zip(want).take_while(|(a, b)| a == b).count();
    match want.len().saturating_sub(lo) {
        0 => Restack::Nothing,
        n if n > cap => Restack::OverCap,
        _ => Restack::From(lo),
    }
}

/// The number of each window's parent in the stack `order`, if that is in it too.
pub fn parents(order: &[Window]) -> Vec<Option<usize>> {
    use smithay::reexports::wayland_server::Resource;
    // Each surface is indexed once, so finding a parent is a lookup.
    let index: std::collections::HashMap<_, usize> = order
        .iter()
        .enumerate()
        .filter_map(|(i, w)| Some((w.toplevel()?.wl_surface().id(), i)))
        .collect();
    let parent = |w: &Window| w.toplevel()?.parent();
    let number = |w: &Window| index.get(&parent(w)?.id()).copied();
    order.iter().map(number).collect()
}

/// The order of a stack in which each window that is below its parent comes right above it,
/// and the others stay as they are. A window in a circle of parents, which Smithay refuses, is
/// left out.
pub fn above_parents(parent_of: &[Option<usize>]) -> Vec<usize> {
    let mut waiting: Vec<Vec<usize>> = vec![Vec::new(); parent_of.len()];
    let mut done = vec![false; parent_of.len()];
    let mut order = Vec::with_capacity(parent_of.len());
    let mut next = Vec::new();
    for (i, parent) in parent_of.iter().enumerate() {
        if let Some(parent) = parent.filter(|p| !done[*p]) {
            waiting[parent].push(i);
            continue;
        }
        next.push(i);
        while let Some(at) = next.pop() {
            done[at] = true;
            order.push(at);
            next.extend(waiting[at].drain(..).rev());
        }
    }
    order
}

/// The windows to raise, in this order, for the stack of [`above_parents`]. Each raise looks
/// through the whole stack, so a window with `cap` others in front of it is left as it is, and
/// at most `cap` windows with their own dialogs come above their parents, those in front first.
/// The others stay behind until their parent is raised again. That makes less than twice `cap`
/// raises, and one such window does not hold up the others.
pub fn to_raise(parent_of: &[Option<usize>], cap: usize) -> Vec<usize> {
    let behind = |(i, parent): (usize, &Option<usize>)| parent.is_some_and(|p| p > i);
    if !parent_of.iter().enumerate().any(behind) {
        return Vec::new();
    }
    let order = above_parents(parent_of);
    if order.len() < parent_of.len() {
        return Vec::new(); // a circle
    }
    let mut parent_of = parent_of.to_vec();
    // How many windows move with each one. A parent comes before its dialogs in the order.
    let mut group = vec![1; parent_of.len()];
    for i in order.into_iter().rev() {
        if let Some(parent) = parent_of[i] {
            group[parent] += group[i];
        }
    }
    let mut left = cap;
    for (i, parent) in parent_of.iter_mut().enumerate().rev() {
        let Some(p) = parent.filter(|p| *p > i) else {
            continue;
        };
        if group.len() - 1 - p < cap && group[i] <= left {
            left -= group[i];
        } else {
            *parent = None;
        }
    }
    let mut order = above_parents(&parent_of);
    // The first ones are in their order already.
    let right = order.windows(2).take_while(|w| w[0] < w[1]).count() + 1;
    order.split_off(right.min(order.len()))
}

/// Put the stacking order `want` (bottom to top, taken before an arrange's re-maps)
/// back. `ours` names the windows of the layout that arranged, for the bounded rule
/// over [`RESTACK_CAP`]: raise only its fullscreen windows (a few), then their own
/// dialogs, so the fullscreen app stays in front of the tiles it covers.
pub fn restore_stacking(
    space: &mut Space<Window>,
    want: &[Window],
    ours: impl Fn(&Window) -> bool,
) {
    let now: Vec<Window> = space.elements().cloned().collect();
    match plan_restack(&now, want, RESTACK_CAP) {
        Restack::Nothing => {}
        Restack::From(lo) => {
            for window in &want[lo..] {
                space.raise_element(window, false);
            }
        }
        Restack::OverCap => {
            static LOGGED: std::sync::atomic::AtomicBool =
                std::sync::atomic::AtomicBool::new(false);
            if !LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                tracing::debug!(
                    windows = want.len(),
                    cap = RESTACK_CAP,
                    "stacking restore over its cap: raising the fullscreen windows only"
                );
            }
            // The highest few, raised in their bottom-to-top order, so the
            // frontmost fullscreen window ends on top.
            let mut fullscreen: Vec<Window> = want
                .iter()
                .rev()
                .filter(|w| is_fullscreen(w) && ours(w))
                .take(RESTACK_FALLBACK_FULLSCREEN)
                .cloned()
                .collect();
            fullscreen.reverse();
            let parents: Vec<_> = fullscreen
                .iter()
                .filter_map(|w| w.toplevel().map(|t| t.wl_surface().clone()))
                .collect();
            // The frontmost dialogs, raised in their bottom-to-top order.
            let mut dialogs: Vec<Window> = want
                .iter()
                .rev()
                .filter(|w| {
                    w.toplevel()
                        .and_then(|t| t.parent())
                        .is_some_and(|p| parents.contains(&p))
                })
                .take(RESTACK_CAP - fullscreen.len())
                .cloned()
                .collect();
            dialogs.reverse();
            for window in fullscreen.iter().chain(&dialogs) {
                space.raise_element(window, false);
            }
        }
    }
}

/// Clear the tiled states on a window that floats, and SEND it — a no-op configure
/// when they were already clear (smithay only sends a changed pending state). The
/// floating layouts sweep their windows with this on every arrange: a window can
/// become a float without passing a map path — Super+F, a workspace whose layout
/// switched to floating, a stashed tile unstashed into a floating workspace, the
/// maximise home — and a float that still wears Tiled* is size-fixed to GTK.
pub fn shed_tiled_states(window: &Window) {
    // A window full screen in this compositor's own mode wears them on purpose.
    if crate::compositor_fullscreen::is_on(window) {
        return;
    }
    if let Some(toplevel) = window.toplevel() {
        toplevel.with_pending_state(|state| set_tiled_states(state, false));
        toplevel.send_pending_configure();
    }
}

/// How a user move or resize that just ended left a window, for
/// [`Layout::make_room`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Settled {
    /// A move ended: the window is where the user dropped it.
    Dropped,
    /// A resize ended. The rectangle is where the window was before it.
    Resized(Rectangle<i32, Logical>),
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
    /// The user pinned this window's app to always-float (per-app permanent float).
    /// Set by `WorkspaceCore` from its `always_float_apps` set; read by `Mixed::should_float`.
    pub force_float: bool,
    /// What the user last chose for this window with Super+F: `Some(true)` floated it,
    /// `Some(false)` tiled it, `None` never chose. A layout that floats every window
    /// (Floating, Rio) keeps no per-window decisions, so this is what brings a window
    /// back as a float or a tile when tiling is switched on again. Pinning or
    /// unpinning the app (Super+Shift+F) resets it, so the pin decides.
    pub user_float: Option<bool>,
    /// The placement the window had on the workspace it left for its fullscreen or
    /// maximise home, and whether that placement was a decision there (see
    /// [`mark_is_decision`]), restored when it goes back. Whatever the home does with
    /// the window meanwhile (a mode key there makes it a Mixed float, whose arrange
    /// marks it floating), it returns as the tile or float it was; a floating mark it
    /// only had because its workspace floated everything is decided again.
    /// Read only on the return leg, which needs a fresh entry in `fullscreen_origins`,
    /// so a stale value (the home ended by a drag) is never used: the next home
    /// overwrites it.
    pub home_placement: Option<(Placement, bool)>,
}

/// Where a window has its place, told by the windows around it: the ids of the nodes and the
/// numbers of the lanes change while it is away ([`Layout::spot`], [`Layout::put_back`]).
#[derive(Clone, Debug)]
pub enum Spot {
    Tile(tiled::TileSpot),
    Lane(smeary::LaneSpot),
    Group(chill::GroupSpot),
    /// No place any more: it went to another screen meanwhile, and joins the windows there.
    Moved,
}

/// What lies before and after something in a row, the nearest first.
#[derive(Clone, Debug, Default)]
struct Beside<T> {
    before: Vec<T>,
    after: Vec<T>,
}

impl<T> Beside<T> {
    /// What lies beside number `at` of `row`.
    fn of(mut row: Vec<T>, at: usize) -> Self {
        let after = row.split_off((at + 1).min(row.len()));
        row.pop();
        row.reverse();
        Self { before: row, after }
    }

    fn iter(&self) -> impl Iterator<Item = &T> {
        self.before.iter().chain(&self.after)
    }

    /// The nearest one that `find` finds something for, and whether it lies after.
    fn nearest<F>(&self, find: impl Fn(&T, bool) -> Option<F>) -> Option<(F, bool)> {
        (0..self.before.len().max(self.after.len())).find_map(|i| {
            let look = |row: &[T], after| Some((find(row.get(i)?, after)?, after));
            look(&self.before, false).or_else(|| look(&self.after, true))
        })
    }
}

/// The place of a window among rows of windows. The lanes of a strip are such rows too.
#[derive(Clone, Debug)]
struct RowPlace {
    /// The others in its row.
    mates: Beside<WinId>,
    /// The other rows.
    rows: Beside<Vec<WinId>>,
}

impl RowPlace {
    /// The place of window number `at` in row number `row`.
    fn of(rows: Vec<Vec<WinId>>, row: usize, at: usize) -> Self {
        Self {
            mates: Beside::of(rows[row].clone(), at),
            rows: Beside::of(rows, row),
        }
    }

    /// Where that is now, by `find`, which gives the row of a window and its number in that:
    /// the row and the number in it, or no number for a new row there. None when none of the
    /// windows that were around it is left.
    fn now(
        &self,
        find: impl Fn(&WinId) -> Option<(usize, usize)>,
    ) -> Option<(usize, Option<usize>)> {
        if let Some(((row, at), after)) = self.mates.nearest(|w, _| find(w)) {
            return Some((row, Some(if after { at } else { at + 1 })));
        }
        let ((row, _), after) = self.rows.nearest(|wins, _| wins.iter().find_map(&find))?;
        Some((if after { row } else { row + 1 }, None))
    }
}

/// The bounded area a layout may use.
#[derive(Clone, Copy, Debug)]
pub struct LayoutArea {
    /// Output area minus exclusive layer-shell zones (the bar), global logical.
    pub rect: Rectangle<i32, Logical>,
    /// `rect` less the edge bands of the shell's bars that reserve no space, such
    /// as a floating dock (see [`clear_of_bars`]). Chill keeps windows inside it;
    /// the other layouts use `rect`.
    pub clear: Rectangle<i32, Logical>,
}

impl LayoutArea {
    /// An area with no bars that float over it: `clear` is `rect`.
    pub fn new(rect: Rectangle<i32, Logical>) -> Self {
        LayoutArea { rect, clear: rect }
    }
}

/// The screen edge a bar sits on, read from its layer-shell anchor: anchored to
/// the top and not the bottom is the top edge, and so on. A bar anchored to both
/// or neither of a pair of opposite edges is on neither of them; one that names
/// no single edge is on none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BarEdge {
    Top,
    Bottom,
    Left,
    Right,
}

impl BarEdge {
    pub fn of_anchor(top: bool, bottom: bool, left: bool, right: bool) -> Option<Self> {
        match (top, bottom, left, right) {
            (true, false, _, _) => Some(BarEdge::Top),
            (false, true, _, _) => Some(BarEdge::Bottom),
            (_, _, true, false) => Some(BarEdge::Left),
            (_, _, false, true) => Some(BarEdge::Right),
            _ => None,
        }
    }
}

/// `work` less, for each bar in `bars` (its rectangle and the edge it sits on,
/// global logical), the band from that screen edge to the bar's far side. A bar
/// that reserves space is already outside `work` and changes nothing; a floating
/// dock, which reserves none, takes its band, its margin to the edge included.
///
/// Bars are clients, so their rectangles are not trusted: an axis the bands
/// would leave narrower than 320 by 200 px, or smaller than `work` allows, keeps
/// `work`'s extent on that axis.
pub fn clear_of_bars(
    work: Rectangle<i32, Logical>,
    bars: &[(Rectangle<i32, Logical>, BarEdge)],
) -> Rectangle<i32, Logical> {
    let e = i64::from;
    let (mut top, mut bottom) = (e(work.loc.y), e(work.loc.y) + e(work.size.h));
    let (mut left, mut right) = (e(work.loc.x), e(work.loc.x) + e(work.size.w));
    for (r, edge) in bars {
        let (rl, rt) = (e(r.loc.x), e(r.loc.y));
        let (rr, rb) = (rl + e(r.size.w), rt + e(r.size.h));
        // A bar beside the work area, not over it, takes nothing.
        if rr <= left || right <= rl || rb <= top || bottom <= rt {
            continue;
        }
        match edge {
            BarEdge::Top => top = top.max(rb),
            BarEdge::Bottom => bottom = bottom.min(rt),
            BarEdge::Left => left = left.max(rr),
            BarEdge::Right => right = right.min(rl),
        }
    }
    let axis = |lo: i64, hi: i64, wlo: i32, wlen: i32, min: i64| {
        if hi - lo >= min.min(e(wlen)) && hi > lo {
            (lo, hi - lo)
        } else {
            (e(wlo), e(wlen))
        }
    };
    let (x, w) = axis(left, right, work.loc.x, work.size.w, 320);
    let (y, h) = axis(top, bottom, work.loc.y, work.size.h, 200);
    let narrow = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    Rectangle::new((narrow(x), narrow(y)).into(), (narrow(w), narrow(h)).into())
}

/// What a non-client pointer press should start. A closed funnel: grabs never call
/// `space.map_element` directly for tiled windows. (graft: Design 3 discipline)
pub enum PointerAction {
    /// Tiling split-ratio drag: the [`Gutter`] (split + boundary + span) the press
    /// landed on, enough for a grab to resize it without re-querying the layout.
    ResizeGutter { gutter: Gutter },
    /// Fall through to the caller's existing raise + focus behaviour.
    None,
}

/// Which side of a tile a drag is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
    Top,
    Bottom,
}

/// Resolved drop intent for a live drag. (graft: Design 2)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropZone {
    /// Quarter of a leaf: split that leaf on `side`.
    SplitLeaf { leaf: NodeId, side: Side },
    /// Center of a leaf: swap the two windows.
    Swap { leaf: NodeId },
    /// First tiled window into an empty tree.
    IntoEmpty,
    /// Smeary: a new lane at `index` (before the lane now at that index).
    NewLane { index: usize },
    /// Smeary: into lane `lane`, before its window at `index`.
    InLane { lane: usize, index: usize },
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
    /// and `children[boundary + 1]` when the drag started.
    pub boundary: usize,
    /// The two children on its sides, in a strip a window of each. A drag goes by these: others
    /// can come or go meanwhile, which moves the numbers.
    pub between: [NodeId; 2],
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

impl LayoutSnapshot {
    /// The windows that have not drawn yet. A layout built from this places them once
    /// they do, as the one before would have.
    fn undrawn(&self) -> std::collections::HashSet<WinId> {
        let undrawn = self.items.iter().filter(|(_, rect, _)| rect.is_empty());
        undrawn.map(|(id, _, _)| *id).collect()
    }
}

/// One entry of a [`LayoutSnapshot`]: which window, where it was, and how it was placed.
pub type SnapshotItem = (WinId, Rectangle<i32, Logical>, Placement);

/// Bucket snapshot items by the output each one belongs to, keyed by window CENTRE.
///
/// Pulled out of `set_workspace_layout` so it can be tested without a compositor. A window
/// straddling two screens belongs to the one its middle is on, and it must land in exactly
/// ONE bucket, or the same window ends up tracked by two layouts and gets mapped twice per
/// arrange.
///
/// `owner` resolves a window and its centre to an output name. Items it gives a name not in
/// `outputs` are dropped.
pub fn partition_by_output<F>(
    items: Vec<SnapshotItem>,
    outputs: &[String],
    owner: F,
) -> std::collections::BTreeMap<String, Vec<SnapshotItem>>
where
    F: Fn(WinId, Point<f64, Logical>) -> String,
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
        let name = owner(id, centre);
        if !outputs.contains(&name) {
            continue;
        }
        per_output
            .entry(name)
            .or_default()
            .push((id, geo, placement));
    }
    per_output
}

/// The screen whose strip has `win` in a lane at `at` ([`Layout::lane_place`]), on any
/// workspace.
pub(crate) fn strip_of(
    workspaces: &[Workspace],
    win: WinId,
    at: Point<i32, Logical>,
) -> Option<&str> {
    let mut layouts = workspaces.iter().flat_map(|ws| &ws.layouts);
    let (name, _) = layouts.find(|(_, layout)| layout.lane_place(win) == Some(at))?;
    Some(name)
}

/// Put the windows in the lanes of the strips on `screen`, which is at `geo`, inside it, or
/// only those that reach over `over`. For a strip or a screen that is about to go: after
/// that, the place of a window says which screen it is on. `space` has the windows of the
/// workspace `open`.
pub(crate) fn unscroll(
    workspaces: &mut [Workspace],
    space: &mut Space<Window>,
    open: Option<usize>,
    screen: &str,
    geo: Rectangle<i32, Logical>,
    over: Option<Rectangle<i32, Logical>>,
) {
    for (i, ws) in workspaces.iter_mut().enumerate() {
        let Some(strip) = ws.layouts.get(screen) else {
            continue;
        };
        let inside = |window: &Window, loc, size| {
            let rect = Rectangle::new(loc, size);
            let lane = strip.lane_place(window_state(window)?.id) == Some(loc)
                && over.is_none_or(|over| over.overlaps(rect));
            lane.then(|| crate::screenfit::moved_inside(rect, geo).loc)
        };
        for (window, loc) in &mut ws.stashed {
            *loc = inside(window, *loc, larger_size(window)).unwrap_or(*loc);
        }
        if open != Some(i) {
            continue;
        }
        let place = |w: &Window| inside(w, space.element_location(w)?, larger_size(w));
        let windows: Vec<_> = space.elements().map(|w| (w.clone(), place(w))).collect();
        if windows.iter().all(|(_, place)| place.is_none()) {
            continue;
        }
        // Mapping a window raises it: raise the others too, to keep the order.
        for (window, place) in windows {
            match place {
                Some(loc) => space.map_element(window, loc, false),
                None => space.raise_element(&window, false),
            }
        }
    }
}

/// Before the screen `gone` at `geo` goes: the windows of its strips are put inside it, and
/// those that another strip has scrolled over it inside their own screen. The next arrange
/// scrolls the strips that stay to where they were. `space` has the windows of the
/// workspace `open`.
pub(crate) fn unscroll_from(
    workspaces: &mut [Workspace],
    space: &mut Space<Window>,
    open: usize,
    gone: &str,
    geo: Rectangle<i32, Logical>,
) {
    let screens = space.outputs();
    let screens = screens.filter_map(|o| Some((o.name(), space.output_geometry(o)?)));
    let others = screens.filter(|(name, _)| name != gone);
    let others: Vec<_> = others.map(|(name, at)| (name, at, Some(geo))).collect();
    let all = others.into_iter().chain([(gone.to_string(), geo, None)]);
    for (name, at, over) in all {
        unscroll(workspaces, space, Some(open), &name, at, over);
    }
}

/// Re-decide the snapshot items that came from a layout which floats EVERY window.
///
/// `items` pairs each snapshot item with whether its source was such a layout
/// (Floating, Rio). Those marks say nothing about the window: `Floating::snapshot`
/// marks every window floating, and `arrange_all` stamps the mark on every window no
/// tiled tree tracks. A Mixed or Smeary layout honours the mark, so rebuilding one
/// from it floated every window, which is how switching tiling off and on again left
/// nothing tiled (report). Each such item now floats only if `floats(id)` says so
/// (see [`rule_floats`]); the rest come back as tiles. Items from a tiling source keep
/// their marks, which are real decisions.
///
/// Every re-tiled item gets a node id of its own that no kept item uses: Smeary groups
/// tiles into lanes by node id, so each re-tiled window gets a lane of its own, and
/// Mixed and Tiled ignore the ids. Pure.
pub fn redecide_snapshot(
    items: Vec<(SnapshotItem, bool)>,
    floats: impl Fn(WinId) -> bool,
) -> Vec<SnapshotItem> {
    let used: std::collections::HashSet<NodeId> = items
        .iter()
        .filter(|(_, from_floating)| !from_floating)
        .filter_map(|((_, _, p), _)| match p {
            Placement::Tiled(node) => Some(*node),
            Placement::Floating => None,
        })
        .collect();
    let mut next: NodeId = used.iter().copied().max().map_or(0, |m| m.wrapping_add(1));
    items
        .into_iter()
        .map(|((id, geo, placement), from_floating)| {
            if !from_floating {
                return (id, geo, placement);
            }
            if floats(id) {
                return (id, geo, Placement::Floating);
            }
            // Wraps only past u64::MAX node ids; the skip keeps it collision-free anyway.
            while used.contains(&next) {
                next = next.wrapping_add(1);
            }
            let node = next;
            next = next.wrapping_add(1);
            (id, geo, Placement::Tiled(node))
        })
        .collect()
}

/// Whether a window's placement mark is a decision a rebuild should keep, for a window
/// moved into another workspace: `tracked` says a layout where it was tracks it. A
/// tile mark always is one, since only tiling layouts set it, including the mark a
/// window keeps while parked in its fullscreen or maximise home, which tracks
/// nothing. A floating mark from a layout that floats every window is not. Pure.
pub fn mark_is_decision(placement: Placement, tracked: bool) -> bool {
    tracked || matches!(placement, Placement::Tiled(_))
}

/// Whether a window moved into another workspace keeps its placement mark as a
/// decision. `recorded` is the answer saved when it left for its fullscreen or
/// maximise home (the return leg); otherwise [`mark_is_decision`] decides from the
/// mark and whether a layout where it was tracks it. Pure.
pub fn move_keeps_mark(recorded: Option<bool>, placement: Placement, tracked: bool) -> bool {
    recorded.unwrap_or_else(|| mark_is_decision(placement, tracked))
}

/// The placement marks the windows in `items` get from a layout of `kind` built from
/// them: what that layout does with each one. Floating and Rio float every window;
/// Mixed and Smeary follow the items; the other kinds tile every window, and an item
/// marked floating gets a node id of its own (see [`redecide_snapshot`]). Used for
/// windows rebuilt while their workspace is inactive, which no arrange re-marks until
/// it is activated. Pure.
pub fn marks_under(kind: LayoutKind, items: &[SnapshotItem]) -> Vec<SnapshotItem> {
    if kind.floats_everything() {
        return items
            .iter()
            .map(|(id, geo, _)| (*id, *geo, Placement::Floating))
            .collect();
    }
    if matches!(kind, LayoutKind::Mixed(_) | LayoutKind::Smeary(_)) {
        return items.to_vec();
    }
    redecide_snapshot(
        items
            .iter()
            .map(|item| (*item, matches!(item.2, Placement::Floating)))
            .collect(),
        |_| false,
    )
}

/// Whether window `id` floats, asked of the layout that TRACKS it; `None` when no
/// layout does. A window's own layout is the authority: the screen under its centre
/// can be a different one mid-hand-over (a float dropped on another screen), and its
/// layout, not tracking the window, answered "tiled", so the next drag started a tile
/// drag that snapped the window back. Pure.
pub fn tracked_floats<'a>(
    layouts: impl IntoIterator<Item = &'a dyn Layout>,
    id: WinId,
) -> Option<bool> {
    layouts
        .into_iter()
        .find(|l| l.tracks(id))
        .map(|l| l.floats(id))
}

/// Placement strategy for one workspace. Object-safe, so it lives behind a
/// `Box<dyn Layout>` and can be hot-swapped per workspace.
/// Slop (px) around a gutter that counts as a HOVER for cursor feedback. Matches the
/// grab slop so the shape appears exactly where a press would take hold.
pub const GUTTER_HOVER_SLOP: i32 = 6;

/// The most tiles that keep their places while their screen is gone. Each place names all the
/// windows around it, so they take the square of the number of tiles.
pub const MAX_SPOTS: usize = 64;

pub trait Layout {
    /// Stable human-readable mode name (`"floating"`, `"tiled"`, …).
    #[cfg(test)]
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

    /// `win` is back on this screen and floats at the place and size it has, which
    /// [`Self::adopt`] would fit to the screen first. Returns false when nothing can
    /// float here.
    fn keep_float(&mut self, _win: WinId) -> bool {
        self.allows_floating()
    }

    /// `win` comes to this workspace while it is hidden, and gets a tile where a new window
    /// would get one. The others keep theirs. The next arrange places it. Returns false when
    /// this layout has to be built again for that.
    fn take_tile(&mut self, _win: WinId) -> bool {
        false
    }

    /// Where `win` has its tile or its place in the group, for [`Self::put_back`]. None for
    /// any other window. It is still in `space` and leaves the workspace next. `away` are the
    /// others that have a workspace of their own, with their spots.
    fn spot(
        &mut self,
        _space: &Space<Window>,
        _win: WinId,
        _away: &[(WinId, &Spot)],
    ) -> Option<Spot> {
        None
    }

    /// The tile of `win` as in [`Self::spot`], for when the whole screen goes and comes back.
    /// None without a tile, and with more than [`MAX_SPOTS`] of them.
    fn tile_spot(&self, _win: WinId) -> Option<Spot> {
        None
    }

    /// `win` had its place at `spot`, left the workspace for one of its own and is back: gives
    /// it that place among the windows around it again, a tile its size too. What the user
    /// looks at stays in view, a tab in front of it too. With `view` it is as it was then: a
    /// strip scrolls to that place, and the tab that was in front is there again. Returns
    /// false when the layout has no such place any more, or is another one by now. The next
    /// arrange places the window.
    fn put_back(&mut self, _win: WinId, _spot: &Spot, _view: bool) -> bool {
        false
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

    /// The tile of `win`, an inactive tab's too, in a layout whose [`Self::arrange`]
    /// maps a window only when its tile changed. The others report nothing.
    fn tile_of(&self, _win: WinId) -> Option<Rectangle<i32, Logical>> {
        None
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

    /// One-shot: if `window` just began to float and still waits for its place,
    /// centre it over its parent, or on the screen without one, now that it has
    /// settled its natural size, and return `true`. Cleared afterwards, so the user
    /// can move it freely. Chill places a new window in its group instead, and
    /// returns `true` when that placement mapped anything, even if only the other
    /// windows moved. The caller redraws and
    /// hit-tests the pointer on `true`. Default: no-op.
    fn settle_recenter(
        &mut self,
        _space: &mut Space<Window>,
        _area: LayoutArea,
        _window: &Window,
    ) -> bool {
        false
    }

    /// A user move or resize of `window` just ended, as `why` says: make room
    /// around it. Returns whether any window moved. Chill fits the window back
    /// into its group and centres the group again; every other layout leaves the
    /// windows alone.
    fn make_room(
        &mut self,
        _space: &mut Space<Window>,
        _area: LayoutArea,
        _window: &Window,
        _why: Settled,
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

    /// Where this layout's strip has put `win`, if it is in a lane. A strip scrolls its
    /// lanes past the edge of its screen, over the next one or out of view, so where such a
    /// window lies does not say whose it is. Defaults to none: the other layouts keep their
    /// windows on their screen.
    fn lane_place(&self, _win: WinId) -> Option<Point<i32, Logical>> {
        None
    }

    /// The screen of a hidden workspace moved by `by`, and the windows in the lanes of
    /// this layout's strip with it.
    fn shift_lanes(&mut self, _by: Point<i32, Logical>) {}

    /// Whether `win` opened on this screen and waits for its first placement
    /// there, so its first sized commit must come here even when its centre lies
    /// on another screen. Defaults to false.
    fn awaits_placement(&self, _win: WinId) -> bool {
        false
    }

    /// `win` was moved into this workspace while it was not shown, and is
    /// stashed at the place it had on its old workspace. A layout that places
    /// windows on arrival (Chill) does so on the first arrange that finds it
    /// mapped. Defaults to nothing.
    fn note_incoming(&mut self, _win: WinId) {}

    /// `win` was dragged onto another screen, whose layout now has it: stop
    /// counting it as this screen's. Chill closes the gap it left; this
    /// defaults to nothing.
    fn release(&mut self, _win: WinId) {}

    /// The windows [`Self::note_incoming`] named that are not placed yet, so a
    /// rebuild of the layout can name them again.
    fn incoming(&self) -> Vec<WinId> {
        Vec::new()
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
/// in [`WorkspaceCore::space`](crate::state::WorkspaceCore::space) instead, so the `Space`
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
    /// The workspace was created as a fullscreen or maximise home. Unlike
    /// `fullscreen_home` this stays set when dragging the maximised window turns the
    /// home into an ordinary workspace: that workspace is still Floating only because
    /// it was a home, so the side screens keep their kind on it (see
    /// [`screen_kind`]). Cleared once the user gives that workspace a mode
    /// (`WorkspaceCore::set_workspace_layout_by_user`).
    pub opened_as_home: bool,
    /// A screen's layout was made anew while the workspace was hidden
    /// (`WorkspaceCore::file_hidden`), and has not placed its windows yet.
    pub renewed: bool,
    /// The window that gets the keyboard when the workspace opens the next time, or a fullscreen
    /// one in front of it. Without one it is the topmost.
    pub front: Option<WinId>,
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
            opened_as_home: false,
            renewed: false,
            front: None,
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
            opened_as_home: false,
            renewed: false,
            front: None,
            kind,
        }
    }

    /// A fresh Mixed workspace (the end-goal default): new windows tile, dialogs and
    /// fixed-size apps auto-float, and any window can be toggled with Super+F.
    #[cfg(test)]
    pub fn new_mixed() -> Self {
        Self {
            layouts: BTreeMap::new(),
            kinds: BTreeMap::new(),
            stashed: Vec::new(),
            stable_id: next_workspace_id(),
            fullscreen_home: false,
            opened_as_home: false,
            renewed: false,
            front: None,
            kind: LayoutKind::Mixed(tiled::TilingStrategy::Bsp),
        }
    }
}

impl Workspace {
    /// A placeholder area for a layout built before its output's real work area is
    /// known. Every caller passes the real rect to `arrange` immediately after, and
    /// `build` only uses the area to seed geometry it then recomputes.
    fn seed_area() -> LayoutArea {
        LayoutArea::new(smithay::utils::Rectangle::from_size((800, 600).into()))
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
            build(
                kind,
                LayoutSnapshot { items: Vec::new() },
                Self::seed_area(),
            )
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
    /// them would leak one layout per connector name ever seen. The windows they still had to
    /// place are on another screen by now, whose layout does that.
    pub fn retain_outputs(&mut self, live: &std::collections::HashSet<String>) {
        let gone = self
            .layouts
            .iter()
            .filter(|(name, _)| !live.contains(*name));
        let unplaced: Vec<WinId> = gone.flat_map(|(_, l)| l.incoming()).collect();
        self.layouts.retain(|name, _| live.contains(name));
        self.kinds.retain(|name, _| live.contains(name));
        unplaced.into_iter().for_each(|id| self.note_incoming(id));
    }

    /// Say that window `id` is new here ([`Layout::note_incoming`]). The layout of its screen
    /// places it. One that has not drawn yet opens here, and that layout waits for it already.
    pub fn note_incoming(&mut self, id: WinId) {
        if self.layouts.values().any(|l| l.awaits_placement(id)) {
            return;
        }
        for layout in self.layouts.values_mut() {
            layout.note_incoming(id);
        }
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

/// Every order in which up to three of the windows 1 to 5 can leave a layout, each with every
/// order in which they can come back.
#[cfg(test)]
fn ways_to_leave() -> impl Iterator<Item = (Vec<WinId>, Vec<WinId>)> {
    let mut orders: Vec<Vec<WinId>> = Vec::new();
    for a in 1..=5 {
        orders.push(vec![a]);
        for b in (1..=5).filter(|b| *b != a) {
            orders.push(vec![a, b]);
            let more = (1..=5).filter(|c| *c != a && *c != b);
            orders.extend(more.map(|c| vec![a, b, c]));
        }
    }
    orders.clone().into_iter().flat_map(move |leave| {
        let mut backs = orders.clone();
        backs
            .retain(|back| back.len() == leave.len() && back.iter().all(|win| leave.contains(win)));
        backs.into_iter().map(move |back| (leave.clone(), back))
    })
}

#[cfg(test)]
mod restack_tests {
    use super::{above_parents, plan_restack, to_raise, Restack, RESTACK_CAP};

    /// Every stack of five windows and every tree of parents among them.
    #[test]
    fn a_window_comes_right_above_its_parent() {
        assert_eq!(above_parents(&[Some(2), Some(2), None, None]), [2, 0, 1, 3]);
        assert_eq!(above_parents(&[None, Some(0), None]), [0, 1, 2]);
        assert_eq!(above_parents(&[None, None, Some(0)]), [0, 1, 2]);
        assert_eq!(above_parents(&[Some(1), Some(2), None]), [2, 1, 0]);
        assert_eq!(above_parents(&[Some(1), Some(0), None]), [2], "a circle");
        for code in 0..6usize.pow(5) {
            let parent_of: Vec<Option<usize>> = (0..5)
                .map(|i| Some(code / 6usize.pow(i) % 6).filter(|p| *p < 5))
                .collect();
            let order = above_parents(&parent_of);
            let at = |i: usize| order.iter().position(|o| *o == i);
            let circle = |i: usize| {
                let up = std::iter::successors(Some(i), |i| parent_of[*i]);
                up.take(7).count() == 7
            };
            for (i, parent) in parent_of.iter().enumerate() {
                assert_eq!(at(i).is_none(), circle(i), "{parent_of:?}");
                if let Some(parent) = parent.filter(|_| !circle(i)) {
                    assert!(at(parent) < at(i), "{parent_of:?}");
                }
            }
            if parent_of
                .iter()
                .enumerate()
                .all(|(i, p)| p.is_none_or(|p| p < i))
            {
                assert!(order.is_sorted(), "nobody moves: {parent_of:?}");
            }
        }
    }

    /// The order after the raises is that of `above_parents`, and only what has to move does.
    #[test]
    fn few_windows_are_raised() {
        let mut many = vec![None; 300];
        many[0] = Some(299);
        assert_eq!(to_raise(&many, 64), [0], "one dialog under all the others");
        assert!(to_raise(&[None, Some(0), None], 64).is_empty());
        assert!(to_raise(&[], 64).is_empty());
        assert!(
            to_raise(&[Some(1), Some(0), Some(3), None], 64).is_empty(),
            "a circle"
        );
        // One window is too far below, another one is not.
        many[0] = Some(1);
        assert!(to_raise(&many, 64).is_empty());
        many[250] = Some(298);
        assert_eq!(to_raise(&many, 64), [250, 299]);
        // More dialogs than may move, and one with too many of its own.
        let mut dialogs = vec![Some(100); 100];
        dialogs.push(None);
        let raised: Vec<usize> = (36..100).collect();
        assert_eq!(to_raise(&dialogs, 64), raised);
        let mut own = vec![Some(101), None];
        own.extend(vec![Some(0); 98]);
        own.extend([Some(101), None]);
        assert_eq!(to_raise(&own, 64), [100]);

        for code in 0..6usize.pow(5) {
            let parent_of: Vec<Option<usize>> = (0..5)
                .map(|i| Some(code / 6usize.pow(i) % 6).filter(|p| *p < 5))
                .collect();
            let order = above_parents(&parent_of);
            if order.len() < 5 {
                continue; // a circle
            }
            let raised = to_raise(&parent_of, 64);
            let mut stack: Vec<usize> = (0..5).filter(|i| !raised.contains(i)).collect();
            stack.extend(raised);
            assert_eq!(stack, order, "{parent_of:?}");
        }
    }

    /// What `Space::raise_element` and `map_element` do to the stack: move the
    /// window to the top.
    fn raise(stack: &mut Vec<u32>, id: u32) {
        stack.retain(|x| *x != id);
        stack.push(id);
    }

    /// Re-map `remapped` (to the top, in order), plan the restore, apply it, and
    /// return the stack after it with the windows the restore raised.
    fn remap_and_restore(
        want: &[u32],
        remapped: &[u32],
        cap: usize,
    ) -> (Vec<u32>, Vec<u32>, Restack) {
        let mut stack = want.to_vec();
        for id in remapped {
            raise(&mut stack, *id);
        }
        let plan = plan_restack(&stack, want, cap);
        let mut raised = Vec::new();
        if let Restack::From(lo) = plan {
            for id in &want[lo..] {
                raise(&mut stack, *id);
                raised.push(*id);
            }
        }
        (stack, raised, plan)
    }

    #[test]
    fn restore_raises_only_the_displaced_windows() {
        // 1..=10 bottom to top; the fullscreen window is 7, tile 5 is re-mapped.
        let want: Vec<u32> = (1..=10).collect();
        let (stack, raised, _) = remap_and_restore(&want, &[5], RESTACK_CAP);
        assert_eq!(stack, want, "the order from before comes back");
        assert_eq!(
            raised,
            vec![5, 6, 7, 8, 9, 10],
            "nothing below the lowest re-mapped window moves"
        );
        // Two re-mapped tiles: the lower one decides where the restore starts.
        let (stack, raised, _) = remap_and_restore(&want, &[8, 3], RESTACK_CAP);
        assert_eq!(stack, want);
        assert_eq!(raised.first(), Some(&3));
        assert_eq!(raised.len(), 8);
    }

    #[test]
    fn restore_does_nothing_when_the_top_window_was_re_mapped() {
        let want: Vec<u32> = (1..=6).collect();
        let (stack, raised, plan) = remap_and_restore(&want, &[6], RESTACK_CAP);
        assert_eq!(plan, Restack::Nothing);
        assert!(raised.is_empty());
        assert_eq!(stack, want);
        assert_eq!(plan_restack::<u32>(&[], &[], RESTACK_CAP), Restack::Nothing);
    }

    #[test]
    fn restore_over_the_cap_falls_back() {
        // Thousands of windows over a re-mapped tile near the bottom: the full
        // restore would raise them all, so the plan says to use the bounded rule.
        let want: Vec<u32> = (1..=5000).collect();
        let (_, raised, plan) = remap_and_restore(&want, &[2], RESTACK_CAP);
        assert_eq!(plan, Restack::OverCap);
        assert!(raised.is_empty());
        // Right at the cap the full restore still runs.
        let (stack, raised, plan) =
            remap_and_restore(&want, &[5000 - RESTACK_CAP as u32 + 1], RESTACK_CAP);
        assert_eq!(plan, Restack::From(5000 - RESTACK_CAP));
        assert_eq!(raised.len(), RESTACK_CAP);
        assert_eq!(stack, want);
    }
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
        assert_eq!(
            mode_for_output(ws, true, "DP-1", &modes),
            ws,
            "the main screen"
        );
        assert_eq!(
            mode_for_output(ws, true, "DP-3", &modes),
            ws,
            "the main screen, even if named"
        );
        assert_eq!(
            mode_for_output(ws, false, "DP-2", &modes),
            LayoutKind::Floating,
            "secondary"
        );
        assert_eq!(
            mode_for_output(ws, false, "DP-3", &modes),
            LayoutKind::Tiled,
            "its own entry"
        );
        assert_eq!(
            mode_for_output(ws, false, "DP-2", &[]),
            ws,
            "no entries: the workspace's kind"
        );
    }

    /// A screen's layout remembers the kind it was built in.
    #[test]
    fn layouts_remember_the_kind_they_were_built_in() {
        let mut ws = Workspace::new_mixed();
        ws.layout_mut_with("DP-2", LayoutKind::Floating);
        assert_eq!(ws.kinds.get("DP-2"), Some(&LayoutKind::Floating));
        assert_eq!(
            ws.layout_mut("DP-2").name(),
            "floating",
            "an existing layout keeps its kind"
        );
        ws.install_layout(
            "DP-2",
            LayoutKind::Tiled,
            build(
                LayoutKind::Tiled,
                LayoutSnapshot { items: Vec::new() },
                Workspace::seed_area(),
            ),
        );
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
        assert!(
            ws.layout("DP-2").is_none(),
            "untouched output has no layout"
        );
    }

    /// A monitor that is unplugged must not leak its layout (and the per-window state
    /// inside it) for the rest of the session.
    #[test]
    fn unplugged_outputs_drop_their_layout() {
        let mut ws = Workspace::new_mixed();
        ws.layout_mut("DP-1");
        ws.layout_mut("DP-2");
        ws.layout_mut("DP-3");
        let live: std::collections::HashSet<String> = ["DP-1".to_string(), "DP-3".to_string()]
            .into_iter()
            .collect();
        ws.retain_outputs(&live);
        assert_eq!(ws.layouts.len(), 2);
        assert!(
            ws.layout("DP-2").is_none(),
            "unplugged monitor's layout was kept"
        );
        assert!(ws.layout("DP-1").is_some());
    }

    /// A layout built on demand follows the workspace's CURRENT mode, so a screen that
    /// is first used after a mode switch does not come up in the old mode.
    #[test]
    fn on_demand_layout_uses_the_workspace_mode() {
        let mut ws = Workspace::new_floating();
        assert_eq!(ws.layout_mut("DP-1").name(), "floating");
        ws.kind = LayoutKind::Tiled;
        assert_eq!(
            ws.layout_mut("DP-9").name(),
            "tiled",
            "new screen uses the new mode"
        );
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
    /// Windows that keep their size, kept centred on the screen as a group
    /// (see [`chill`]).
    Chill,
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
            Self::Chill => "chill",
        }
    }

    /// Whether this kind builds a layout that floats every window and keeps no
    /// per-window decisions (`build` makes a `floating::Floating` for both).
    pub fn floats_everything(&self) -> bool {
        matches!(self, Self::Floating | Self::Rio)
    }

    /// Whether a layout of this kind keeps a list of its windows ([`Layout::tracks`]). The
    /// others go by what is on their screen.
    pub fn tracks_windows(&self) -> bool {
        !self.floats_everything() && *self != Self::Chill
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
            "chill" => Some(Self::Chill),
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

/// [`mode_for_output`], plus the rule for a fullscreen or maximise home.
///
/// A home is a workspace of its own for one window, and under
/// `layout.workspacesOnlyOnPrimary` the side screens' layouts travel with the active
/// workspace. A home is always built Floating, so the side screens used to be rebuilt
/// as Floating each time a home opened and back when it closed, with every window
/// floating (report). `in_home` is true while the workspace was opened as such a
/// home (also after a drag made it an ordinary workspace) and that setting is on: a
/// side screen then keeps `held`, the kind it had before, unless `layout.outputs`
/// names a kind for it. Pure.
pub fn screen_kind(
    ws_kind: LayoutKind,
    is_primary: bool,
    output: &str,
    modes: &[(String, LayoutKind)],
    in_home: bool,
    held: LayoutKind,
) -> LayoutKind {
    let named = modes.iter().any(|(n, _)| n == output || n == "secondary");
    if in_home && !is_primary && !named {
        return held;
    }
    mode_for_output(ws_kind, is_primary, output, modes)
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
    if kind == LayoutKind::Chill {
        return Box::new(chill::Chill::from_snapshot(&snap));
    }
    let strategy = match kind {
        LayoutKind::Tiled => Some(S::Bsp),
        LayoutKind::Rows => Some(S::Rows),
        LayoutKind::Monocle => Some(S::Monocle),
        LayoutKind::Spiral => Some(S::Spiral),
        LayoutKind::Dwindle => Some(S::Dwindle),
        LayoutKind::Floating
        | LayoutKind::Mixed(_)
        | LayoutKind::Rio
        | LayoutKind::Chill
        | LayoutKind::Smeary(_) => None,
    };
    match strategy {
        Some(strategy) => Box::new(tiled::Tiled::from_snapshot_with(&snap, strategy)),
        None => Box::new(floating::Floating::from_snapshot(&snap)),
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
/// has none yet. Mirrors `ResizeSurfaceState::with`.
pub fn init_window_state(window: &Window, id: WinId) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        states.data_map.insert_if_missing(|| {
            RefCell::new(WindowState {
                id,
                placement: Placement::Floating,
                force_float: false,
                user_float: None,
                home_placement: None,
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

/// Record the user's own float/tile choice for a window (see
/// [`WindowState::user_float`]). No-op if no [`WindowState`] has been minted yet.
pub fn set_user_float(window: &Window, choice: Option<bool>) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        if let Some(cell) = states.data_map.get::<RefCell<WindowState>>() {
            cell.borrow_mut().user_float = choice;
        }
    });
}

/// Remember the placement a window leaves for its fullscreen or maximise home with
/// (see [`WindowState::home_placement`]). No-op if no [`WindowState`] exists yet.
pub fn set_home_placement(window: &Window, placement: Option<(Placement, bool)>) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        if let Some(cell) = states.data_map.get::<RefCell<WindowState>>() {
            cell.borrow_mut().home_placement = placement;
        }
    });
}

/// Take the placement remembered by [`set_home_placement`], clearing it.
pub fn take_home_placement(window: &Window) -> Option<(Placement, bool)> {
    let toplevel = window.toplevel()?;
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<RefCell<WindowState>>()
            .and_then(|cell| cell.borrow_mut().home_placement.take())
    })
}

/// Which of the screens rebuilt together gets each window their snapshots list.
///
/// `screens` holds each rebuilt screen's name, geometry and snapshot. A window goes to
/// the screen whose OLD layout tracks it (`tracks`), else to the screen its listed
/// rectangle's centre lies on; a window a layout outside the rebuild tracks
/// (`held_elsewhere`) goes to none, since it stays with that layout. Snapshots measure
/// a window differently (a Smeary tile by its intended rectangle, a floating layout by
/// the committed geometry), so deciding per screen put one window into two rebuilt
/// layouts, or into none. Pure.
pub fn assign_owners(
    screens: &[(String, Rectangle<i32, Logical>, Vec<SnapshotItem>)],
    tracks: impl Fn(&str, WinId) -> bool,
    held_elsewhere: impl Fn(WinId) -> bool,
) -> std::collections::HashMap<WinId, String> {
    let mut owner = std::collections::HashMap::new();
    for (name, _, items) in screens {
        for (id, _, _) in items {
            if !owner.contains_key(id) && tracks(name, *id) {
                owner.insert(*id, name.clone());
            }
        }
    }
    for (name, geo, items) in screens {
        for (id, r, _) in items {
            if !owner.contains_key(id)
                && geo.contains((r.loc.x + r.size.w / 2, r.loc.y + r.size.h / 2))
            {
                owner.insert(*id, name.clone());
            }
        }
    }
    owner.retain(|id, _| !held_elsewhere(*id));
    owner
}

/// Whether a window with no placement decision of its own should float: the user's
/// Super+F choice when there is one, else `should_float` (a dialog, a fixed-size
/// window, or an app pinned to always float). Pure.
pub fn rule_floats(user_float: Option<bool>, should_float: impl FnOnce() -> bool) -> bool {
    match user_float {
        Some(choice) => choice,
        None => should_float(),
    }
}

/// [`rule_floats`] for a live window. Asks `Mixed::should_float` only when the user
/// never chose, since that check reads the client's cached state and logs.
pub fn window_rule_floats(window: &Window) -> bool {
    rule_floats(window_state(window).and_then(|s| s.user_float), || {
        mixed::Mixed::should_float(window)
    })
}

/// Whether a window whose placement a rebuild decides again floats (the `floats`
/// argument of [`redecide_snapshot`]). A window parked in its fullscreen or maximise
/// home floats there until it returns, as it did before rebuilds decided again: a
/// mode key pressed on a live home must not pull it into a tiled tree. An
/// unknown window floats. Otherwise [`window_rule_floats`].
pub fn undecided_floats(parked: bool, window: Option<&Window>) -> bool {
    parked || window.is_none_or(window_rule_floats)
}

/// Placement restored when the window leaves either fullscreen mode.
#[derive(Clone, Debug)]
pub(crate) struct PreFullscreen {
    pub rect: Rectangle<i32, Logical>,
    pub snap: Option<crate::snap::SnapRecord>,
}

type FullscreenCell = RefCell<Option<PreFullscreen>>;

pub(crate) fn remember_prefullscreen(window: &Window, rect: Rectangle<i32, Logical>) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    let snap = crate::snap::record(window).filter(|r| r.placed.loc == rect.loc);
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .insert_if_missing(|| FullscreenCell::new(None));
        if let Some(cell) = states.data_map.get::<FullscreenCell>() {
            // Repeated requests and a handover from compositor fullscreen
            // keep the original placement.
            cell.borrow_mut()
                .get_or_insert(PreFullscreen { rect, snap });
        }
    });
}

/// `window` was maximised, or is not any more, while it is fullscreen: it goes to `rect`
/// when that ends. Nothing for one that did not go fullscreen.
pub(crate) fn set_prefullscreen_geometry(window: &Window, rect: Rectangle<i32, Logical>) {
    let Some(toplevel) = window.toplevel().filter(|_| is_fullscreen(window)) else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        if let Some(cell) = states.data_map.get::<FullscreenCell>() {
            if let Some(prev) = cell.borrow_mut().as_mut() {
                prev.rect = rect;
            }
        }
    });
}

/// Where `window` was before it went fullscreen, while it is. The note itself can be older:
/// nobody takes it from a minimised window that leaves fullscreen.
pub(crate) fn prefullscreen_geometry(window: &Window) -> Option<Rectangle<i32, Logical>> {
    prefullscreen(window).map(|p| p.rect)
}

/// Where a fullscreen window goes back to, and its edge snap there.
pub(crate) fn prefullscreen(window: &Window) -> Option<PreFullscreen> {
    let toplevel = window.toplevel().filter(|_| is_fullscreen(window))?;
    with_states(toplevel.wl_surface(), |states| {
        let cell = states.data_map.get::<FullscreenCell>()?;
        cell.borrow().clone()
    })
}

pub(crate) fn take_prefullscreen(window: &Window) -> Option<PreFullscreen> {
    let toplevel = window.toplevel()?;
    with_states(toplevel.wl_surface(), |states| {
        states.data_map.get::<FullscreenCell>()?.take()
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
    // an i32 is a geometry no real window has, so "not opaque".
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
pub fn fit_within(size: Size<i32, Logical>, area: Size<i32, Logical>) -> Size<i32, Logical> {
    Size::from((size.w.min(area.w), size.h.min(area.h)))
}

/// The size a window that opens with `size` gets on a screen with this `room`, and never less
/// than `least`, the smallest one its app allows. An app that draws less than that by itself is
/// left alone. Pure.
fn opening_size(
    size: Size<i32, Logical>,
    least: Size<i32, Logical>,
    room: Size<i32, Logical>,
) -> Size<i32, Logical> {
    if size.w < least.w || size.h < least.h {
        return size;
    }
    let fitted = fit_within(size, room);
    Size::from((fitted.w.max(least.w), fitted.h.max(least.h)))
}

/// Ask `window`, which just opened with `size`, to fit into `room`, and return the size it is
/// about to have. Many apps pick their first size without looking at the screen, and on a small
/// one the lower end of the window would be out of reach. A window is asked once at most. One
/// that opened maximised can still have that size, so it is left to its app.
pub(crate) fn fit_opened(
    window: &Window,
    size: Size<i32, Logical>,
    room: Size<i32, Logical>,
) -> Size<i32, Logical> {
    let fitted = opening_size(size, crate::snap::min_size_of(window), room);
    let nothing = fitted == size || fitted.w <= 0 || fitted.h <= 0;
    let asked = window.user_data().get::<OpeningSize>().is_some();
    if nothing || asked || chill::has_filled(window) {
        return size;
    }
    let Some(toplevel) = window.toplevel() else {
        return size;
    };
    toplevel.with_pending_state(|state| {
        set_tiled_states(state, false); // a float owns its size
        state.size = Some(fitted);
    });
    toplevel.send_pending_configure();
    let asked = || OpeningSize(std::cell::Cell::new(Some(fitted)));
    window.user_data().insert_if_missing(asked);
    fitted
}

/// The size that [`fit_opened`] asked the app of a window for, while that holds.
struct OpeningSize(std::cell::Cell<Option<Size<i32, Logical>>>);

/// The app of `window` has committed, in sight or not. Once it draws another size than
/// [`fit_opened`] asked for, that is its own choice, as in any other window: the next configure
/// does not take it back. A tile, a snap or a maximise can ask for the very same size. That one
/// stays.
pub(crate) fn forget_opening_size(window: &Window) {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
    let Some(asked) = window.user_data().get::<OpeningSize>() else {
        return;
    };
    let (Some(size), Some(toplevel)) = (asked.0.get(), window.toplevel()) else {
        return;
    };
    let given = [
        State::Maximized,
        State::Fullscreen,
        State::Resizing,
        State::TiledLeft,
        State::TiledRight,
        State::TiledTop,
        State::TiledBottom,
    ];
    let ours = toplevel.with_pending_state(|state| {
        state.size == Some(size) && !given.iter().any(|given| state.states.contains(*given))
    });
    if ours {
        let answered = toplevel.current_state().size == Some(size);
        if !answered || drawn_size(toplevel) == size {
            return;
        }
        toplevel.with_pending_state(|state| state.size = None);
    }
    asked.0.set(None);
}

/// The size of the last picture of `toplevel`. Its window can still count as large as before
/// that, see `committed_out_of_sight`.
fn drawn_size(toplevel: &smithay::wayland::shell::xdg::ToplevelSurface) -> Size<i32, Logical> {
    use smithay::wayland::shell::xdg::SurfaceCachedState;
    let surface = toplevel.wl_surface();
    let whole = smithay::desktop::utils::bbox_from_surface_tree(surface, (0, 0));
    let inside = with_states(surface, |states| {
        let mut cached = states.cached_state.get::<SurfaceCachedState>();
        cached.current().geometry
    });
    let inside = inside.and_then(|inside| inside.intersection(whole));
    inside.unwrap_or(whole).size
}

/// `loc` moved the shortest way so that a window of `size` at it lies inside `area`
/// (aligned to the area's origin on an axis where it does not fit). Pure.
pub fn clamp_into(
    loc: Point<i32, Logical>,
    size: Size<i32, Logical>,
    area: Rectangle<i32, Logical>,
) -> Point<i32, Logical> {
    let max_x = area.loc.x + (area.size.w - size.w).max(0);
    let max_y = area.loc.y + (area.size.h - size.h).max(0);
    Point::from((
        loc.x.clamp(area.loc.x, max_x),
        loc.y.clamp(area.loc.y, max_y),
    ))
}

/// `window` shares its screen with another tile from now on: it is no longer maximised, and
/// its layout gives it its place. Returns whether it was. One in fullscreen stays as it is.
pub(crate) fn end_maximise(window: &Window) -> bool {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
    if premaximize_geometry(window).is_none() || is_fullscreen(window) {
        return false;
    }
    set_premaximize_geometry(window, None);
    if let Some(toplevel) = window.toplevel() {
        toplevel.with_pending_state(|state| state.states.unset(State::Maximized));
    }
    true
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

/// The size `window` was asked for last, whatever its app has made of it.
pub fn asked_size(window: &Window) -> Option<Size<i32, Logical>> {
    let size = window.toplevel()?.with_pending_state(|state| state.size)?;
    (size.w > 0 && size.h > 0).then_some(size)
}

/// The larger of the size `window` has drawn and the one it was asked for, per side. Until its
/// app draws, either one can say which screen the window is on.
fn larger_size(window: &Window) -> Size<i32, Logical> {
    let drawn = window.geometry().size;
    let asked = asked_size(window).unwrap_or(drawn);
    Size::from((drawn.w.max(asked.w), drawn.h.max(asked.h)))
}

/// `size`, cut to what `area` has room for. A window that fills its screen keeps its size: it
/// gets that of its room here from `refit_screen_filling`, which goes by the size it had.
fn capped(window: &Window, size: Size<i32, Logical>, area: LayoutArea) -> Size<i32, Logical> {
    if crate::screenfit::fill_of(window).is_some() {
        return size;
    }
    fit_within(size, area.rect.size)
}

/// The size `window` is about to have: the last one it was asked for, until its app has
/// drawn with it.
pub fn planned_size(window: &Window) -> Size<i32, Logical> {
    let drawn_with = window.toplevel().and_then(|t| t.current_state().size);
    asked_size(window)
        .filter(|size| drawn_with != Some(*size))
        .unwrap_or_else(|| window.geometry().size)
}

/// A window that keeps the screen it was put on, see `WorkspaceCore::reconcile_exempt`.
#[derive(Clone, Copy)]
pub struct Held {
    /// The size its app had drawn by then.
    pub drawn: Size<i32, Logical>,
    /// Whether it was given a size with its place.
    pub sized: bool,
    /// Whether it is about its app's old picture alone. A new one ends it at any size.
    pub old_picture: bool,
}

impl Held {
    /// Whether the app of `window` has drawn what this waited for.
    pub fn ends(&self, window: &Window) -> bool {
        window.geometry().size != self.drawn
            || self.old_picture && !chill::shows_old_picture(window)
    }
}

/// The size `window` was given with its place, while `held` has it: its app has not drawn
/// another one since. That it took note of the size does not count, it can do so long
/// before its next picture.
pub fn held_size(
    held: &std::collections::HashMap<WinId, Held>,
    window: &Window,
) -> Option<Size<i32, Logical>> {
    let sized = held.get(&window_state(window)?.id)?.sized;
    asked_size(window).filter(|_| sized)
}

/// The size `window` is about to have. `held` as for [`held_size`].
pub fn size_to_come(
    held: &std::collections::HashMap<WinId, Held>,
    window: &Window,
) -> Size<i32, Logical> {
    held_size(held, window).unwrap_or_else(|| planned_size(window))
}

/// Read the per-window [`WindowState`], if one has been minted for `window`.
pub fn window_state(window: &Window) -> Option<WindowState> {
    surface_state(window.toplevel()?.wl_surface())
}

/// [`window_state`] by the window's surface. It also answers once the surface is
/// destroyed.
pub fn surface_state(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> Option<WindowState> {
    with_states(surface, |states| {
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
        assert_eq!(
            fitted.h, 1404,
            "it already fits vertically; leave that alone"
        );
    }

    #[test]
    fn a_window_that_already_fits_is_left_exactly_as_it_is() {
        let dp3 = Size::<i32, Logical>::from((DP3.2, DP3.3));
        let small = Size::<i32, Logical>::from((800, 600));
        assert_eq!(fit_within(small, dp3), small);
    }

    #[test]
    fn a_new_window_opens_no_larger_than_its_screen_or_its_app_allows() {
        let size = |w, h| Size::<i32, Logical>::from((w, h));
        let laptop = size(1366, 716);
        let none = size(0, 0);
        assert_eq!(opening_size(size(1200, 760), none, laptop), size(1200, 716));
        assert_eq!(
            opening_size(size(1200, 760), size(400, 740), laptop),
            size(1200, 740),
            "its app cannot draw it any smaller"
        );
        let fixed = size(900, 900);
        assert_eq!(opening_size(fixed, fixed, laptop), fixed);
        assert_eq!(opening_size(size(640, 480), none, laptop), size(640, 480));
        assert_eq!(
            opening_size(size(640, 480), size(800, 600), laptop),
            size(640, 480),
            "it is never made larger"
        );
        let narrow = size(600, 900);
        assert_eq!(opening_size(narrow, size(700, 400), laptop), narrow);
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
        let per = partition_by_output(items, &outputs(), |_, c| owner_of(c.x, c.y));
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
        let per = partition_by_output(items, &outputs(), |_, c| owner_of(c.x, c.y));
        assert_eq!(per.values().map(Vec::len).sum::<usize>(), 1);
    }

    /// Ownership is by CENTRE. This window's top-left is on DP-1 and its middle is on
    /// DP-3, so DP-3 owns it, matching output_name_for_window.
    #[test]
    fn a_straddling_window_follows_its_centre() {
        let items = vec![item(4, 900, 1500, 800, 400)];
        let per = partition_by_output(items, &outputs(), |_, c| owner_of(c.x, c.y));
        assert!(!per.contains_key("DP-1"));
        assert_eq!(per.get("DP-3").map(Vec::len), Some(1));
    }

    /// A window whose centre is on a monitor that is no longer present is dropped
    /// rather than assigned to an arbitrary survivor.
    #[test]
    fn a_window_on_an_unplugged_output_is_dropped() {
        let items = vec![item(5, 100, 900, 400, 300)];
        let per = partition_by_output(items, &["DP-3".to_string()], |_, c| owner_of(c.x, c.y));
        assert!(per.is_empty());
    }
}

#[cfg(test)]
mod redecide_tests {
    use super::*;

    fn r() -> Rectangle<i32, Logical> {
        Rectangle::new((0, 0).into(), (100, 100).into())
    }

    /// The user's own Super+F choice wins; without one, `should_float` decides.
    #[test]
    fn the_user_choice_wins_over_the_window_rule() {
        assert!(
            rule_floats(Some(true), || false),
            "floated by hand, tiles by rule"
        );
        assert!(rule_floats(Some(true), || true));
        assert!(
            !rule_floats(Some(false), || true),
            "tiled by hand, a dialog by rule"
        );
        assert!(!rule_floats(Some(false), || false));
        assert!(rule_floats(None, || true), "never chosen: a dialog floats");
        assert!(
            !rule_floats(None, || false),
            "never chosen: a normal window tiles"
        );
    }

    /// Re-tiled items get node ids of their own, distinct from each other and from
    /// every node id a kept tile carries; floats and kept items are left alone.
    #[test]
    fn retiled_items_get_fresh_distinct_node_ids() {
        let items = vec![
            ((1, r(), Placement::Tiled(4)), false),
            ((2, r(), Placement::Floating), false),
            ((3, r(), Placement::Floating), true),
            ((4, r(), Placement::Floating), true),
            ((5, r(), Placement::Floating), true),
            ((6, r(), Placement::Tiled(5)), false),
        ];
        let out = redecide_snapshot(items, |id| id == 4);
        assert_eq!(out[0].2, Placement::Tiled(4), "a kept tile keeps its node");
        assert_eq!(out[1].2, Placement::Floating, "a kept float stays a float");
        assert_eq!(out[3].2, Placement::Floating, "the rule floats window 4");
        assert_eq!(out[5].2, Placement::Tiled(5));
        let fresh: Vec<NodeId> = [&out[2], &out[4]]
            .iter()
            .map(|(_, _, p)| match p {
                Placement::Tiled(n) => *n,
                Placement::Floating => panic!("windows 3 and 5 tile again"),
            })
            .collect();
        assert_ne!(fresh[0], fresh[1], "each re-tiled window gets its own node");
        assert!(
            fresh.iter().all(|n| *n != 4 && *n != 5),
            "no collision with a real node"
        );
        assert_eq!(
            out.iter().map(|(id, _, _)| *id).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5, 6]
        );
    }

    /// Items from a tiling source keep their marks even when the rule disagrees.
    #[test]
    fn items_from_a_tiling_source_are_untouched() {
        let items = vec![
            ((1, r(), Placement::Floating), false),
            ((2, r(), Placement::Tiled(0)), false),
        ];
        let out = redecide_snapshot(items, |id| id == 2);
        assert_eq!(out[0].2, Placement::Floating);
        assert_eq!(out[1].2, Placement::Tiled(0));
    }

    /// The reported case: Mixed rebuilt from a Floating layout's snapshot (every item
    /// marked floating) floats exactly the windows the rule floats.
    #[test]
    fn mixed_from_a_floating_snapshot_floats_only_the_expected_windows() {
        let items = (1..=4)
            .map(|id| ((id, r(), Placement::Floating), true))
            .collect();
        // 2: floated with Super+F; 4: a dialog. 1 and 3 tile.
        let out = redecide_snapshot(items, |id| id == 2 || id == 4);
        let m =
            mixed::Mixed::from_snapshot(&LayoutSnapshot { items: out }, tiled::TilingStrategy::Bsp);
        assert!(!m.floats(1) && !m.floats(3), "plain windows tile again");
        assert!(m.floats(2) && m.floats(4));
        assert!((1..=4).all(|id| m.tracks(id)));
    }

    /// The layout that tracks a window answers for it, wherever its centre is; a
    /// window nobody tracks gets no answer, so the caller falls back to the screen.
    #[test]
    fn the_owning_layout_answers_whether_a_window_floats() {
        let floating: Box<dyn Layout> = Box::new(floating::Floating::default());
        let mixed: Box<dyn Layout> = Box::new(mixed::Mixed::from_snapshot(
            &LayoutSnapshot {
                items: vec![(1, r(), Placement::Floating), (2, r(), Placement::Tiled(0))],
            },
            tiled::TilingStrategy::Bsp,
        ));
        let layouts = [floating, mixed];
        let all = || layouts.iter().map(|l| l.as_ref());
        assert_eq!(
            tracked_floats(all(), 1),
            Some(true),
            "a float in the Mixed layout"
        );
        assert_eq!(
            tracked_floats(all(), 2),
            Some(false),
            "a tile in the Mixed layout"
        );
        assert_eq!(tracked_floats(all(), 3), None, "tracked by nobody");
    }

    #[test]
    fn floating_and_rio_float_everything() {
        assert!(LayoutKind::Floating.floats_everything());
        assert!(LayoutKind::Rio.floats_everything());
        assert!(!LayoutKind::Tiled.floats_everything());
        assert!(!LayoutKind::Mixed(tiled::TilingStrategy::Bsp).floats_everything());
        assert!(!LayoutKind::Smeary(smeary::Axis::Horizontal).floats_everything());
    }
}

#[cfg(test)]
mod decision_tests {
    use super::*;

    /// A window back from its home (tracked by nothing there) keeps its tile mark; a
    /// floating mark counts only when a layout tracked the window.
    #[test]
    fn a_tile_mark_is_a_decision_a_floating_layouts_mark_is_not() {
        assert!(
            mark_is_decision(Placement::Tiled(3), false),
            "parked tile coming home"
        );
        assert!(mark_is_decision(Placement::Tiled(3), true));
        assert!(mark_is_decision(Placement::Floating, true), "a Mixed float");
        assert!(
            !mark_is_decision(Placement::Floating, false),
            "from a floating layout"
        );
    }

    /// The return leg uses the answer recorded when the window left: a tile from a
    /// Mixed workspace keeps its mark even if its home made it a float, and a floating
    /// mark it had only because its workspace floated everything is decided again.
    #[test]
    fn the_return_leg_keeps_what_was_decided_when_the_window_left() {
        let tile = Placement::Tiled(4);
        assert!(
            move_keeps_mark(Some(true), Placement::Floating, true),
            "home made it a float"
        );
        assert!(move_keeps_mark(Some(true), tile, false));
        assert!(
            !move_keeps_mark(Some(false), Placement::Floating, false),
            "left a floating workspace"
        );
        assert!(
            !move_keeps_mark(Some(false), tile, false),
            "the recorded answer wins"
        );
        // Without a record: the ordinary rule.
        assert!(move_keeps_mark(None, tile, false));
        assert!(!move_keeps_mark(None, Placement::Floating, false));
        assert!(move_keeps_mark(None, Placement::Floating, true));
    }

    /// A window parked in its home floats in any rebuild until it returns; a window the
    /// rebuild cannot find floats too (the same answer as before for both).
    #[test]
    fn parked_and_unknown_windows_float() {
        assert!(undecided_floats(true, None), "parked");
        assert!(undecided_floats(false, None), "unknown");
    }
}

#[cfg(test)]
mod owner_tests {
    use super::*;

    fn rect(x: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, 0).into(), (100, 100).into())
    }
    fn screen(x: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, 0).into(), (1000, 1000).into())
    }

    /// A Smeary screen S tracks window 1 (its intended tile on S) while its committed
    /// geometry lies on the floating screen F: one owner, the tracking screen.
    #[test]
    fn the_tracking_screen_wins_over_another_screens_listing() {
        let screens = vec![
            (
                "F".to_string(),
                screen(1000),
                vec![(1, rect(1400), Placement::Floating)],
            ),
            (
                "S".to_string(),
                screen(0),
                vec![(1, rect(400), Placement::Tiled(0))],
            ),
        ];
        let owners = assign_owners(&screens, |n, id| n == "S" && id == 1, |_| false);
        assert_eq!(owners.get(&1).map(String::as_str), Some("S"));
        assert_eq!(owners.len(), 1);
    }

    /// Screen B tracks window 1 while it sits on screen A, both rebuilt: it stays with
    /// B instead of falling out of both.
    #[test]
    fn a_misfiled_window_is_not_lost_when_both_screens_rebuild() {
        let screens = vec![
            (
                "A".to_string(),
                screen(0),
                vec![(1, rect(400), Placement::Floating)],
            ),
            (
                "B".to_string(),
                screen(1000),
                vec![(1, rect(400), Placement::Tiled(2))],
            ),
        ];
        let owners = assign_owners(&screens, |n, id| n == "B" && id == 1, |_| false);
        assert_eq!(owners.get(&1).map(String::as_str), Some("B"));
    }

    /// Untracked windows go by centre; one held by a layout outside the rebuild, or
    /// centred on no rebuilt screen, goes to none.
    #[test]
    fn untracked_windows_go_by_centre_and_held_ones_stay_out() {
        let screens = vec![(
            "F".to_string(),
            screen(1000),
            vec![
                (1, rect(1400), Placement::Floating),
                (2, rect(3000), Placement::Floating),
                (3, rect(1500), Placement::Floating),
            ],
        )];
        let owners = assign_owners(&screens, |_, _| false, |id| id == 3);
        assert_eq!(owners.get(&1).map(String::as_str), Some("F"));
        assert!(!owners.contains_key(&2), "centred on no rebuilt screen");
        assert!(
            !owners.contains_key(&3),
            "held by a layout outside the rebuild"
        );
    }
}

#[cfg(test)]
mod clamp_tests {
    use super::*;

    /// The reported case: an 1800 px window dropped at x=1100 onto a 1000 px Floating
    /// screen at x=1920 is capped to 1000 px and must end up inside that screen, so its
    /// centre stays there once the client has shrunk.
    #[test]
    fn a_capped_float_is_pulled_inside_its_new_screen() {
        let area = Rectangle::new((1920, 0).into(), (1000, 1000).into());
        let size = fit_within((1800, 600).into(), area.size);
        assert_eq!(size, Size::from((1000, 600)));
        let at = clamp_into((1100, 50).into(), size, area);
        assert_eq!(at, Point::from((1920, 50)));
        let centre_x = at.x + size.w / 2;
        assert!(
            (1920..2920).contains(&centre_x),
            "the centre stays on the new screen"
        );
    }

    /// A window that already fits keeps the place it was dropped at.
    #[test]
    fn a_window_that_fits_stays_where_it_was_dropped() {
        let area = Rectangle::new((1920, 0).into(), (1000, 1000).into());
        let at = clamp_into((2100, 300).into(), (400, 300).into(), area);
        assert_eq!(at, Point::from((2100, 300)));
        let past_edge = clamp_into((2800, 900).into(), (400, 300).into(), area);
        assert_eq!(
            past_edge,
            Point::from((2520, 700)),
            "moved just inside the edges"
        );
    }
}

#[cfg(test)]
mod marks_tests {
    use super::*;

    fn r() -> Rectangle<i32, Logical> {
        Rectangle::new((0, 0).into(), (100, 100).into())
    }

    /// The marks written back for an inactive rebuild say what the new layout does.
    #[test]
    fn marks_follow_what_the_new_layout_does() {
        let items = vec![
            (1, r(), Placement::Tiled(7)),
            (2, r(), Placement::Floating),
            (3, r(), Placement::Floating),
        ];
        let floating = marks_under(LayoutKind::Floating, &items);
        assert!(
            floating.iter().all(|(_, _, p)| *p == Placement::Floating),
            "Floating floats all"
        );
        let rio = marks_under(LayoutKind::Rio, &items);
        assert!(
            rio.iter().all(|(_, _, p)| *p == Placement::Floating),
            "Rio floats all"
        );
        let mixed = marks_under(LayoutKind::Mixed(tiled::TilingStrategy::Bsp), &items);
        assert_eq!(mixed, items, "Mixed follows the items");
        let smeary = marks_under(LayoutKind::Smeary(smeary::Axis::Horizontal), &items);
        assert_eq!(smeary, items, "Smeary follows the items");
        // Pure tiling tiles every window; the floating items get fresh, distinct nodes.
        let tiled = marks_under(LayoutKind::Tiled, &items);
        assert_eq!(tiled[0].2, Placement::Tiled(7), "a tile keeps its node");
        let nodes: Vec<NodeId> = tiled[1..]
            .iter()
            .map(|(_, _, p)| match p {
                Placement::Tiled(n) => *n,
                Placement::Floating => panic!("pure tiling tiles every window"),
            })
            .collect();
        assert_ne!(nodes[0], nodes[1]);
        assert!(nodes.iter().all(|n| *n != 7));
    }
}

#[cfg(test)]
mod home_kind_tests {
    use super::*;

    /// During a home, a side screen keeps the kind it has unless `layout.outputs`
    /// names one for it; the main screen always takes the workspace's kind.
    #[test]
    fn a_home_keeps_the_side_screens_kind() {
        let mixed = LayoutKind::Mixed(tiled::TilingStrategy::Bsp);
        let home = LayoutKind::Floating;
        let held = mixed;
        assert_eq!(
            screen_kind(home, false, "DP-1", &[], true, held),
            mixed,
            "kept"
        );
        assert_eq!(
            screen_kind(home, true, "DP-3", &[], true, held),
            home,
            "the main screen"
        );
        let own = vec![("DP-1".to_string(), LayoutKind::Tiled)];
        assert_eq!(
            screen_kind(home, false, "DP-1", &own, true, held),
            LayoutKind::Tiled,
            "own entry"
        );
        assert_eq!(
            screen_kind(home, false, "DP-2", &own, true, held),
            mixed,
            "another screen's entry"
        );
        let secondary = vec![("secondary".to_string(), LayoutKind::Rows)];
        assert_eq!(
            screen_kind(home, false, "DP-2", &secondary, true, held),
            LayoutKind::Rows
        );
        // Not a home, or workspacesOnlyOnPrimary off (the caller passes false): the
        // workspace's kind, as before.
        assert_eq!(screen_kind(home, false, "DP-1", &[], false, held), home);
        assert_eq!(screen_kind(mixed, false, "DP-1", &[], false, home), mixed);
    }
}
