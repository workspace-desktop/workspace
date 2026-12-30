//! Smeary layout: a niri-style scrollable strip.
//!
//! A workspace is an endless strip of **lanes**. Along the strip's main axis each
//! lane has its own length (a share of the view or a fixed pixel size); across it a
//! lane's windows split the full height (or width) between them. Opening a window
//! adds a lane after the active one and never shrinks the others: the view scrolls
//! instead. The strip runs left-to-right ([`Axis::Horizontal`], niri's model) or
//! top-to-bottom ([`Axis::Vertical`], the same engine with x and y swapped), so
//! there is one code path for both.
//!
//! The view is stored as an offset RELATIVE to the active lane, the way niri does
//! it: resizing a lane further back in the strip then moves nothing on screen, and
//! the fit rule ("bring the focused lane into view with the least motion") is a
//! pure function of lane and view lengths. Dialogs and fixed-size windows float
//! above the strip exactly as in the Mixed layout.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use smithay::desktop::{Space, Window};
use smithay::utils::{Logical, Point, Rectangle, Size};

use super::mixed::Mixed;
use super::{
    set_placement, window_state, DropZone, Gutter, Layout, LayoutArea, LayoutSnapshot, NodeId,
    Orientation, Placement, PointerAction, RowPlace, Spot, WinId,
};

/// Which way the strip runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Axis {
    /// Lanes side by side; the view scrolls left and right (niri).
    #[default]
    Horizontal,
    /// Lanes stacked; the view scrolls up and down.
    Vertical,
}

impl Axis {
    /// The strip's own axis as a split orientation, for gutters between lanes.
    pub fn main_orientation(self) -> Orientation {
        match self {
            Axis::Horizontal => Orientation::Horizontal,
            Axis::Vertical => Orientation::Vertical,
        }
    }

    /// The orientation windows inside one lane split along.
    pub fn cross_orientation(self) -> Orientation {
        match self {
            Axis::Horizontal => Orientation::Vertical,
            Axis::Vertical => Orientation::Horizontal,
        }
    }

    fn main_len(self, s: Size<i32, Logical>) -> i32 {
        match self {
            Axis::Horizontal => s.w,
            Axis::Vertical => s.h,
        }
    }

    fn cross_len(self, s: Size<i32, Logical>) -> i32 {
        match self {
            Axis::Horizontal => s.h,
            Axis::Vertical => s.w,
        }
    }

    fn main_pos(self, p: Point<i32, Logical>) -> i32 {
        match self {
            Axis::Horizontal => p.x,
            Axis::Vertical => p.y,
        }
    }

    fn cross_pos(self, p: Point<i32, Logical>) -> i32 {
        match self {
            Axis::Horizontal => p.y,
            Axis::Vertical => p.x,
        }
    }

    fn main_f(self, p: Point<f64, Logical>) -> f64 {
        match self {
            Axis::Horizontal => p.x,
            Axis::Vertical => p.y,
        }
    }

    fn cross_f(self, p: Point<f64, Logical>) -> f64 {
        match self {
            Axis::Horizontal => p.y,
            Axis::Vertical => p.x,
        }
    }

    /// A rect from strip coordinates: `main`/`cross` position and extent.
    fn rect(self, main: i32, cross: i32, main_len: i32, cross_len: i32) -> Rectangle<i32, Logical> {
        match self {
            Axis::Horizontal => Rectangle::new((main, cross).into(), (main_len, cross_len).into()),
            Axis::Vertical => Rectangle::new((cross, main).into(), (cross_len, main_len).into()),
        }
    }
}

/// How long a lane is along the strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum LaneSize {
    /// A share of the view's length (niri's `proportion`): `0.5` is half the screen.
    Proportion(f64),
    /// Logical pixels, the result of a gutter drag.
    Fixed(i32),
}

/// Gaps between lanes and between the windows of a lane: `layout.gap`, the
/// same knob the tiled layouts use.
static GAP_PX: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(super::tiled::DEFAULT_GAP);

/// The margin between the strip and the screen edges: `layout.edgeMargin`,
/// which falls back to `layout.gap`.
static EDGE_PX: std::sync::atomic::AtomicI32 =
    std::sync::atomic::AtomicI32::new(super::tiled::DEFAULT_GAP);

/// Set the gap (px) from `layout.gap`; the next arrange uses it.
pub fn set_gap(px: i32) {
    GAP_PX.store(px.clamp(0, 128), std::sync::atomic::Ordering::Relaxed);
}

/// Set the edge margin (px) from `layout.edgeMargin`, already resolved to the
/// gap when unset; the next arrange uses it.
pub fn set_edge_margin(px: i32) {
    EDGE_PX.store(px.clamp(0, 128), std::sync::atomic::Ordering::Relaxed);
}

#[cfg(test)]
thread_local! {
    /// Per-test edge margin, so a test can use another one without racing the
    /// tests that read the global on other threads.
    static TEST_EDGE: std::cell::Cell<Option<i32>> = const { std::cell::Cell::new(None) };
}

fn gap() -> i32 {
    GAP_PX.load(std::sync::atomic::Ordering::Relaxed)
}

fn edge() -> i32 {
    #[cfg(test)]
    if let Some(e) = TEST_EDGE.with(|s| s.get()) {
        return e;
    }
    EDGE_PX.load(std::sync::atomic::Ordering::Relaxed)
}

/// Windows of lanes that are entirely out of view are parked here, far below
/// every screen, so they overlap no other output (which would render them there
/// and hand them to that screen's layout). A lane with any part in view sits at
/// its real position so it can slide in.
const PARK_Y: i32 = -(1 << 28);
/// A lane can never be shorter than this along the strip, whatever the drag.
const MIN_LANE: i32 = 120;
/// A window inside a lane keeps at least this much across the strip.
const MIN_TILE: i32 = 80;
/// The view glides to a newly focused lane over this long (ease-out cubic, the
/// project's one easing).
const SCROLL_MS: u64 = 220;
/// Half-width of the hit strip a gutter gets on each side of its gap.
const GUTTER_SLOP: i32 = 4;
/// Extra slop a press gets when it lands near a gutter.
const GRAB_SLOP: i32 = 6;
/// How close (as a share of a lane's length) to a lane's edge a drop must be to
/// mean "a new lane here" rather than "into this lane".
const EDGE_SHARE: f64 = 0.25;
/// The thin bar drawn where a drop would insert a new lane or a new tile.
const INSERT_BAR: i32 = 6;
/// The size a brand-new lane starts with.
const DEFAULT_LANE: LaneSize = LaneSize::Proportion(0.5);

/// One lane of the strip: its windows across the strip, in order, and its length.
#[derive(Clone, Debug)]
struct Lane {
    wins: Vec<WinId>,
    size: LaneSize,
}

/// Where a window has its place in the strip, for [`Layout::put_back`].
#[derive(Clone, Debug)]
pub struct LaneSpot {
    place: RowPlace,
    size: LaneSize,
    /// Its own extent across the strip, if the user gave it one.
    cross: Option<i32>,
    /// The view, relative to its lane, if that was the active one.
    view: Option<f64>,
}

/// The lane of `win`, and its number in that.
fn lane_of(lanes: &[Lane], win: WinId) -> Option<(usize, usize)> {
    lanes
        .iter()
        .enumerate()
        .find_map(|(i, l)| l.wins.iter().position(|w| *w == win).map(|j| (i, j)))
}

/// Puts `win` back to `spot`. Returns its lane, and whether that is a new one. None when
/// other windows are there, but none of those that were around it, or it is there already.
fn put_back(lanes: &mut Vec<Lane>, win: WinId, spot: &LaneSpot) -> Option<(usize, bool)> {
    if lane_of(lanes, win).is_some() {
        return None;
    }
    let (lane, at) = match spot.place.now(|w| lane_of(lanes, *w)) {
        Some(place) => place,
        None if lanes.is_empty() => (0, None),
        None => return None,
    };
    match at {
        Some(at) => lanes[lane].wins.insert(at, win),
        None => {
            let back = Lane {
                wins: vec![win],
                size: spot.size,
            };
            lanes.insert(lane, back);
        }
    }
    Some((lane, at.is_none()))
}

/// An in-flight glide of the view offset.
#[derive(Clone, Copy, Debug)]
struct Glide {
    from: f64,
    to: f64,
    since: Instant,
    /// The motion curve, as the config had it when the glide started.
    curve: crate::easing::Curve,
}

impl Glide {
    /// How much of the glide's time is over, in `[0, 1]`.
    fn progress(&self) -> f64 {
        (self.since.elapsed().as_secs_f64() * 1000.0 / (SCROLL_MS as f64 * self.curve.stretch()))
            .min(1.0)
    }
}

/// The pure geometry of one arrange: where every lane and tile sits, in the
/// output's coordinates, plus the strip's total length.
#[derive(Clone, Debug, Default)]
pub struct Geometry {
    /// Per lane: its position along the strip (strip coordinates, lane 0 at 0) and
    /// its length.
    pub lanes: Vec<(i32, i32)>,
    /// Every tile's rect on screen (offscreen ones included), in lane order.
    pub tiles: Vec<(WinId, Rectangle<i32, Logical>)>,
    /// Per tile: whether any part of its lane is inside the view.
    pub visible: Vec<bool>,
    /// Total strip length including the gaps between lanes.
    pub total: i32,
}

pub struct Smeary {
    axis: Axis,
    lanes: Vec<Lane>,
    /// The lane the view is anchored to (clamped to the lane count when empty).
    active: usize,
    /// View offset relative to the active lane's start: `view_pos = lane_pos +
    /// view_off`. Negative means the lane starts inside the view.
    view_off: f64,
    glide: Option<Glide>,
    /// Windows with a user-fixed extent across the strip.
    fixed_cross: HashMap<WinId, i32>,
    /// Windows floating above the strip (dialogs, fixed-size apps, Super+F).
    floating: HashSet<WinId>,
    /// Windows whose float decision was made (auto or by hand).
    auto_handled: HashSet<WinId>,
    /// Freshly floated dialogs awaiting one centring over their parent.
    needs_recenter: HashSet<WinId>,
    /// Geometry each tile was last configured to, for the configure diff.
    configured: HashMap<WinId, Rectangle<i32, Logical>>,
    /// Where each tile's window was put, for [`Layout::lane_place`]. One that has left its
    /// lane goes with the next arrange.
    placed: HashMap<WinId, Point<i32, Logical>>,
    gutters: Vec<Gutter>,
    tiles: Vec<(WinId, Rectangle<i32, Logical>)>,
    /// The last view length seen by `arrange`, so a focus change between arranges
    /// can run the fit rule.
    view_len: i32,
    /// The working area `arrange` last laid the strip out in. A snapshot pulls
    /// every tile back inside it: a parked or scrolled-out lane sits outside every
    /// screen, and the workspace's mode swap keeps only windows whose centre is on
    /// a live screen.
    working: Rectangle<i32, Logical>,
}

impl Smeary {
    pub fn new(axis: Axis) -> Self {
        Self {
            axis,
            lanes: Vec::new(),
            active: 0,
            view_off: 0.0,
            glide: None,
            fixed_cross: HashMap::new(),
            floating: HashSet::new(),
            auto_handled: HashSet::new(),
            needs_recenter: HashSet::new(),
            configured: HashMap::new(),
            placed: HashMap::new(),
            gutters: Vec::new(),
            tiles: Vec::new(),
            working: Rectangle::default(),
            view_len: 0,
        }
    }

    /// Re-absorb a snapshot: floating items float; tiled items are grouped into
    /// lanes by the node id they carry, in snapshot order. Items coming from a BSP
    /// tree carry distinct leaf ids, so each gets a lane of its own, which is the
    /// honest reading of "I do not know how you were grouped".
    pub fn from_snapshot(snap: &LayoutSnapshot, axis: Axis) -> Self {
        let mut s = Self::new(axis);
        let mut by_node: Vec<(NodeId, Vec<WinId>)> = Vec::new();
        for (id, rect, placement) in &snap.items {
            match placement {
                Placement::Floating => {
                    s.floating.insert(*id);
                }
                Placement::Tiled(node) => {
                    // A hidden workspace's windows stay there until it is shown.
                    s.placed.insert(*id, rect.loc);
                    match by_node.iter_mut().find(|(n, _)| n == node) {
                        Some((_, wins)) => wins.push(*id),
                        None => by_node.push((*node, vec![*id])),
                    }
                }
            }
            s.auto_handled.insert(*id);
        }
        s.needs_recenter = &s.floating & &snap.undrawn();
        s.lanes = by_node
            .into_iter()
            .map(|(_, wins)| Lane {
                wins,
                size: DEFAULT_LANE,
            })
            .collect();
        s
    }

    fn lane_of(&self, win: WinId) -> Option<(usize, usize)> {
        lane_of(&self.lanes, win)
    }

    /// The place of `win` in `lanes`, which are the lanes here with those that are away.
    fn spot_in(&self, lanes: Vec<Lane>, win: WinId) -> Option<Spot> {
        let (own, _) = self.lane_of(win)?;
        let (lane, at) = lane_of(&lanes, win)?;
        Some(Spot::Lane(LaneSpot {
            size: lanes[lane].size,
            place: RowPlace::of(lanes.into_iter().map(|lane| lane.wins).collect(), lane, at),
            cross: self.fixed_cross.get(&win).copied(),
            view: (own == self.active).then_some(self.view_off),
        }))
    }

    fn remove_tile(&mut self, win: WinId) {
        if let Some((i, j)) = self.lane_of(win) {
            self.lanes[i].wins.remove(j);
            if self.lanes[i].wins.is_empty() {
                self.lanes.remove(i);
                if self.active > i || self.active >= self.lanes.len() {
                    self.active = self.active.saturating_sub(1);
                }
            }
        }
        self.fixed_cross.remove(&win);
        self.configured.remove(&win);
    }

    /// `rect` moved the shortest way to lie inside `area` (aligned to the area's
    /// origin when it does not fit). An empty area, before the first arrange, leaves
    /// the rect where it is.
    fn inside(
        rect: Rectangle<i32, Logical>,
        area: Rectangle<i32, Logical>,
    ) -> Rectangle<i32, Logical> {
        if area.size.w <= 0 || area.size.h <= 0 {
            return rect;
        }
        let x = rect.loc.x.clamp(
            area.loc.x,
            (area.loc.x + area.size.w - rect.size.w).max(area.loc.x),
        );
        let y = rect.loc.y.clamp(
            area.loc.y,
            (area.loc.y + area.size.h - rect.size.h).max(area.loc.y),
        );
        Rectangle::new((x, y).into(), rect.size)
    }

    /// The working area: the layout rect inset by the edge margin all round.
    fn working(area: LayoutArea) -> Rectangle<i32, Logical> {
        let r = area.rect;
        let e = edge();
        Rectangle::new(
            (r.loc.x + e, r.loc.y + e).into(),
            ((r.size.w - 2 * e).max(1), (r.size.h - 2 * e).max(1)).into(),
        )
    }

    /// A lane's length on screen for a view of `view_len`.
    fn lane_len(size: LaneSize, view_len: i32) -> i32 {
        let len = match size {
            LaneSize::Proportion(p) => {
                ((view_len + gap()) as f64 * p.clamp(0.05, 1.0)).round() as i32 - gap()
            }
            LaneSize::Fixed(px) => px,
        };
        len.clamp(MIN_LANE.min(view_len.max(1)), view_len.max(1))
    }

    /// Where the view's start sits in strip coordinates.
    fn view_pos(&self, lanes: &[(i32, i32)]) -> f64 {
        let anchor = lanes.get(self.active).map(|(p, _)| *p).unwrap_or(0) as f64;
        anchor + self.current_off()
    }

    fn current_off(&self) -> f64 {
        match self.glide {
            Some(g) => {
                let e = g.curve.ease(g.progress());
                g.from + (g.to - g.from) * e
            }
            None => self.view_off,
        }
    }

    /// Start a glide of the view offset to `to` (no-op when already there).
    fn glide_to(&mut self, to: f64) {
        let from = self.current_off();
        if (from - to).abs() < 0.5 {
            self.view_off = to;
            self.glide = None;
            return;
        }
        self.view_off = to;
        self.glide = Some(Glide {
            from,
            to,
            since: Instant::now(),
            curve: crate::scene::curve(),
        });
    }

    /// Make lane `idx` the active one without moving the view: the offset is
    /// re-based so the same strip position stays on screen.
    fn rebase_active(&mut self, idx: usize, lanes: &[(i32, i32)]) {
        if idx == self.active || idx >= lanes.len() {
            self.active = idx.min(lanes.len().saturating_sub(1));
            return;
        }
        let pos = self.view_pos(lanes);
        self.glide = None;
        self.active = idx;
        self.view_off = pos - lanes[idx].0 as f64;
    }

    /// Pure lane geometry for the current lanes and a view of `view_len`.
    fn lane_positions(&self, view_len: i32) -> Vec<(i32, i32)> {
        let mut out = Vec::with_capacity(self.lanes.len());
        let mut pos = 0;
        for lane in &self.lanes {
            let len = Self::lane_len(lane.size, view_len);
            out.push((pos, len));
            pos += len + gap();
        }
        out
    }

    /// The whole geometry for `area`, given the current view offset.
    pub fn geometry(&self, area: LayoutArea) -> Geometry {
        let working = Self::working(area);
        let view_len = self.axis.main_len(working.size);
        let cross_len = self.axis.cross_len(working.size);
        let lanes = self.lane_positions(view_len);
        let total = lanes.last().map(|(p, l)| p + l).unwrap_or(0);
        let view_pos = self.view_pos(&lanes).round() as i32;
        let main0 = self.axis.main_pos(working.loc);
        let cross0 = self.axis.cross_pos(working.loc);
        let mut tiles = Vec::new();
        let mut visible = Vec::new();
        for (lane, (pos, len)) in self.lanes.iter().zip(&lanes) {
            let n = lane.wins.len() as i32;
            if n == 0 {
                continue;
            }
            let in_view = pos + len > view_pos && *pos < view_pos + view_len;
            let avail = (cross_len - gap() * (n - 1))
                .max(n * MIN_TILE.min(cross_len.max(1) / n.max(1)).max(1));
            // Fixed windows take their size, each clamped against what is still free
            // after the fixed windows before it and a minimum for every window after
            // it; the rest share what is left. Two oversized fixed windows in one lane
            // then shrink in order instead of pushing the last window off the edge.
            let mut extents: Vec<Option<i32>> = Vec::with_capacity(lane.wins.len());
            let mut used = 0;
            for (j, win) in lane.wins.iter().enumerate() {
                let after = (n - 1 - j as i32).max(0);
                match self.fixed_cross.get(win).copied() {
                    Some(px) => {
                        let room = (avail - used - after * MIN_TILE).max(MIN_TILE);
                        let e = px.clamp(MIN_TILE, room);
                        used += e;
                        extents.push(Some(e));
                    }
                    None => {
                        used += MIN_TILE;
                        extents.push(None);
                    }
                }
            }
            let fixed_sum: i32 = extents.iter().flatten().sum();
            let auto_n = extents.iter().filter(|e| e.is_none()).count() as i32;
            let auto_each = if auto_n > 0 {
                ((avail - fixed_sum).max(auto_n * MIN_TILE)) / auto_n
            } else {
                0
            };
            let mut cross = cross0;
            for (j, win) in lane.wins.iter().enumerate() {
                let mut extent = extents[j].unwrap_or(auto_each);
                if j as i32 == n - 1 {
                    // The last window absorbs rounding so the lane ends on the edge.
                    extent = (cross0 + cross_len - cross).max(MIN_TILE);
                }
                let rect = self
                    .axis
                    .rect(main0 + pos - view_pos, cross, *len, extent.max(1));
                tiles.push((*win, rect));
                visible.push(in_view);
                cross += extent + gap();
            }
        }
        Geometry {
            lanes,
            tiles,
            visible,
            total,
        }
    }

    /// niri's fit rule: the offset (relative to lane `idx`) that shows the lane with
    /// the least motion from `current`. A lane longer than the view aligns its
    /// start; otherwise up to one gap of padding is kept on the near side.
    pub fn fit_offset(current: f64, lane_len: i32, view_len: i32) -> f64 {
        if lane_len >= view_len {
            return 0.0;
        }
        let padding = ((view_len - lane_len) / 2).clamp(0, gap()) as f64;
        let start = -padding;
        let end = -((view_len - lane_len) as f64 - padding);
        // Already fully visible (with padding on both sides): stay put.
        if current <= start && current >= end {
            return current;
        }
        if (current - start).abs() <= (current - end).abs() {
            start
        } else {
            end
        }
    }

    /// Bring lane `idx` into view: make it active and glide the view to it.
    fn show_lane(&mut self, idx: usize, view_len: i32) {
        let lanes = self.lane_positions(view_len);
        if lanes.is_empty() {
            self.active = 0;
            self.view_off = 0.0;
            self.glide = None;
            return;
        }
        let idx = idx.min(lanes.len() - 1);
        self.rebase_active(idx, &lanes);
        let to = Self::fit_offset(self.current_off(), lanes[idx].1, view_len);
        // Not past an end of the strip: the next arrange would jump back from there.
        self.glide_to(Self::clamp_off(to, lanes[idx].0, &lanes, view_len));
    }

    /// The offset `off` from a lane at `anchor`, held so that the strip never leaves
    /// the view behind: the view's start stays within `[0, total - view_len]`, or at 0
    /// when the strip is shorter than the view.
    fn clamp_off(off: f64, anchor: i32, lanes: &[(i32, i32)], view_len: i32) -> f64 {
        let total = lanes.last().map(|(p, l)| p + l).unwrap_or(0);
        let max_pos = (total - view_len).max(0) as f64;
        (anchor as f64 + off).clamp(0.0, max_pos) - anchor as f64
    }

    fn clamp_view(&mut self, view_len: i32) {
        let lanes = self.lane_positions(view_len);
        if let Some(&(anchor, _)) = lanes.get(self.active) {
            let to = Self::clamp_off(self.view_off, anchor, &lanes, view_len);
            // The strip got shorter on the way: from here on to its new end.
            if self.glide.is_some_and(|g| (g.to - to).abs() >= 0.5) {
                self.glide_to(to);
            }
            self.view_off = to;
        }
    }

    fn recompute_gutters(&mut self, area: LayoutArea, geo: &Geometry) {
        let working = Self::working(area);
        let view_len = self.axis.main_len(working.size);
        let cross_len = self.axis.cross_len(working.size);
        let view_pos = self.view_pos(&geo.lanes).round() as i32;
        let main0 = self.axis.main_pos(working.loc);
        let cross0 = self.axis.cross_pos(working.loc);
        let mut out = Vec::new();
        // Between lanes: the gap after lane i, spanning the strip's cross extent.
        for i in 0..geo.lanes.len().saturating_sub(1) {
            let (pos, len) = geo.lanes[i];
            let gap_start = main0 + pos + len - view_pos;
            out.push(Gutter {
                rect: self.axis.rect(
                    gap_start - GUTTER_SLOP,
                    cross0,
                    gap() + 2 * GUTTER_SLOP,
                    cross_len,
                ),
                axis: self.axis.main_orientation(),
                node: i as NodeId,
                boundary: 0,
                between: [self.lanes[i].wins[0], self.lanes[i + 1].wins[0]],
                span: view_len,
            });
        }
        // Between the windows of one lane: the gap after tile j.
        let mut k = 0;
        for (i, lane) in self.lanes.iter().enumerate() {
            let n = lane.wins.len();
            for j in 0..n.saturating_sub(1) {
                let Some((_, r)) = geo.tiles.get(k + j) else {
                    continue;
                };
                let gap_start = self.axis.cross_pos(r.loc) + self.axis.cross_len(r.size);
                let main = self.axis.main_pos(r.loc);
                out.push(Gutter {
                    rect: self.axis.rect(
                        main,
                        gap_start - GUTTER_SLOP,
                        self.axis.main_len(r.size),
                        gap() + 2 * GUTTER_SLOP,
                    ),
                    axis: self.axis.cross_orientation(),
                    node: i as NodeId,
                    boundary: j + 1,
                    between: [lane.wins[j], lane.wins[j + 1]],
                    span: cross_len,
                });
            }
            k += n;
        }
        self.gutters = out;
    }

    fn gutter_under(&self, pos: Point<f64, Logical>, slop: i32) -> Option<Gutter> {
        let p: Point<i32, Logical> = (pos.x.round() as i32, pos.y.round() as i32).into();
        self.gutters
            .iter()
            .find(|g| {
                let mut r = g.rect;
                r.loc.x -= slop;
                r.loc.y -= slop;
                r.size.w += 2 * slop;
                r.size.h += 2 * slop;
                r.contains(p)
            })
            .copied()
    }

    /// Where a drop at `pos` would go, with the bar to draw there. Pure over the
    /// last arrange's geometry.
    pub fn classify_drop(
        &self,
        area: LayoutArea,
        pos: Point<f64, Logical>,
    ) -> Option<(DropZone, Rectangle<i32, Logical>)> {
        let working = Self::working(area);
        let outer = area.rect;
        let p: Point<i32, Logical> = (pos.x.round() as i32, pos.y.round() as i32).into();
        if !outer.contains(p) {
            return None;
        }
        let geo = self.geometry(area);
        let view_pos = self.view_pos(&geo.lanes).round() as i32;
        let main0 = self.axis.main_pos(working.loc);
        let cross0 = self.axis.cross_pos(working.loc);
        let cross_len = self.axis.cross_len(working.size);
        let pm = self.axis.main_f(pos);
        let pc = self.axis.cross_f(pos);
        let bar_between_lanes = |strip_pos: i32| {
            self.axis.rect(
                main0 + strip_pos - view_pos - INSERT_BAR / 2,
                cross0,
                INSERT_BAR,
                cross_len,
            )
        };
        if geo.lanes.is_empty() {
            return Some((DropZone::NewLane { index: 0 }, bar_between_lanes(0)));
        }
        for (i, (lpos, llen)) in geo.lanes.iter().enumerate() {
            let start = (main0 + lpos - view_pos) as f64;
            let end = start + *llen as f64;
            if pm < start {
                // In the gap before this lane (or before the first): a new lane here.
                let at = if i == 0 { 0 } else { lpos - gap() / 2 };
                return Some((DropZone::NewLane { index: i }, bar_between_lanes(at)));
            }
            if pm > end {
                continue;
            }
            let edge = (*llen as f64 * EDGE_SHARE).max(24.0);
            if pm - start < edge {
                let at = if i == 0 { 0 } else { lpos - gap() / 2 };
                return Some((DropZone::NewLane { index: i }, bar_between_lanes(at)));
            }
            if end - pm < edge {
                return Some((
                    DropZone::NewLane { index: i + 1 },
                    bar_between_lanes(lpos + llen + gap() / 2),
                ));
            }
            // Into this lane: before the tile whose midpoint the pointer is above.
            let first = geo
                .tiles
                .iter()
                .position(|(w, _)| self.lanes[i].wins.first() == Some(w))
                .unwrap_or(0);
            let n = self.lanes[i].wins.len();
            let mut index = n;
            for j in 0..n {
                let Some((_, r)) = geo.tiles.get(first + j) else {
                    break;
                };
                let mid = (self.axis.cross_pos(r.loc) + self.axis.cross_len(r.size) / 2) as f64;
                if pc < mid {
                    index = j;
                    break;
                }
            }
            let bar_cross = if index == n {
                cross0 + cross_len - INSERT_BAR
            } else {
                geo.tiles
                    .get(first + index)
                    .map(|(_, r)| self.axis.cross_pos(r.loc) - gap() / 2 - INSERT_BAR / 2)
                    .unwrap_or(cross0)
            };
            let bar = self.axis.rect(
                main0 + lpos - view_pos,
                bar_cross.max(cross0),
                *llen,
                INSERT_BAR,
            );
            return Some((DropZone::InLane { lane: i, index }, bar));
        }
        // Past the last lane: append.
        let total = geo.total;
        Some((
            DropZone::NewLane {
                index: geo.lanes.len(),
            },
            bar_between_lanes(total + gap() / 2),
        ))
    }

    fn apply_drop(&mut self, dragged: WinId, zone: DropZone) {
        // Where the dragged window was, so an insert index can be corrected once it
        // has left its old lane.
        let was = self.lane_of(dragged);
        match zone {
            DropZone::NewLane { index } => {
                let mut index = index;
                if let Some((i, _)) = was {
                    if self.lanes[i].wins.len() == 1 {
                        if i == index || i + 1 == index {
                            return; // a lane of its own dropped next to itself: no change
                        }
                        if i < index {
                            index -= 1;
                        }
                    }
                }
                self.remove_tile(dragged);
                let index = index.min(self.lanes.len());
                self.lanes.insert(
                    index,
                    Lane {
                        wins: vec![dragged],
                        size: DEFAULT_LANE,
                    },
                );
                self.active = index;
            }
            DropZone::InLane { lane, index } => {
                let mut lane = lane;
                let mut index = index;
                if let Some((i, j)) = was {
                    if i == lane {
                        if j == index || j + 1 == index {
                            return;
                        }
                        if j < index {
                            index -= 1;
                        }
                    } else if self.lanes[i].wins.len() == 1 && i < lane {
                        lane -= 1;
                    }
                }
                self.remove_tile(dragged);
                if lane >= self.lanes.len() {
                    self.lanes.push(Lane {
                        wins: vec![dragged],
                        size: DEFAULT_LANE,
                    });
                    self.active = self.lanes.len() - 1;
                } else {
                    let index = index.min(self.lanes[lane].wins.len());
                    self.lanes[lane].wins.insert(index, dragged);
                    self.active = lane;
                }
            }
            _ => {}
        }
    }

    /// Insert `win` as a lane of its own after the active lane and bring it into view.
    fn insert_new_lane(&mut self, win: WinId, view_len: i32) {
        let at = if self.lanes.is_empty() {
            0
        } else {
            (self.active + 1).min(self.lanes.len())
        };
        self.lanes.insert(
            at,
            Lane {
                wins: vec![win],
                size: DEFAULT_LANE,
            },
        );
        self.show_lane(at, view_len);
    }
}

impl Layout for Smeary {
    #[cfg(test)]
    fn name(&self) -> &'static str {
        match self.axis {
            Axis::Horizontal => "smeary",
            Axis::Vertical => "smeary-vertical",
        }
    }

    fn map_new(&mut self, space: &mut Space<Window>, area: LayoutArea, window: Window) {
        let Some(id) = window_state(&window).map(|s| s.id) else {
            return;
        };
        if Mixed::should_float(&window) {
            self.floating.insert(id);
            self.auto_handled.insert(id);
            self.needs_recenter.insert(id);
            Mixed::map_floating(space, area, window);
            return;
        }
        let view_len = self.axis.main_len(Self::working(area).size);
        self.insert_new_lane(id, view_len);
        // Map first so the window is in the Space, then place it. A fullscreen
        // window moved here stays where it is.
        if !super::keeps_fullscreen_place(space, &window) {
            space.map_element(window, area.rect.loc, false);
        }
        self.arrange(space, area);
    }

    fn adopt(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: Window,
        floating: bool,
    ) {
        let Some(id) = window_state(&window).map(|s| s.id) else {
            return;
        };
        if floating {
            self.floating.insert(id);
            self.auto_handled.insert(id);
            // Fullscreen: tracked here from now on, but not resized or moved.
            if super::keeps_fullscreen_place(space, &window) {
                return;
            }
            let at = space.element_location(&window);
            Mixed::map_floating(space, area, window.clone());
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
            self.auto_handled.insert(id);
            let view_len = self.axis.main_len(Self::working(area).size);
            self.insert_new_lane(id, view_len);
            if !super::keeps_fullscreen_place(space, &window) {
                space.map_element(window, area.rect.loc, false);
            }
        }
    }

    fn spot(
        &mut self,
        _space: &Space<Window>,
        win: WinId,
        away: &[(WinId, &Spot)],
    ) -> Option<Spot> {
        let mut lanes = self.lanes.clone();
        for (other, spot) in away {
            if let Spot::Lane(spot) = spot {
                put_back(&mut lanes, *other, spot);
            }
        }
        self.spot_in(lanes, win)
    }

    fn tile_spot(&self, win: WinId) -> Option<Spot> {
        let tiles = self.lanes.iter().map(|lane| lane.wins.len());
        let few = tiles.sum::<usize>() <= crate::layout::MAX_SPOTS;
        few.then(|| self.spot_in(self.lanes.clone(), win)).flatten()
    }

    fn put_back(&mut self, win: WinId, spot: &Spot, view: bool) -> bool {
        let Spot::Lane(spot) = spot else {
            return false;
        };
        let empty = self.lanes.is_empty();
        let Some((lane, new)) = put_back(&mut self.lanes, win, spot) else {
            return false;
        };
        if new && lane <= self.active && !empty {
            self.active += 1;
        }
        if let Some(cross) = spot.cross {
            self.fixed_cross.insert(win, cross);
        }
        if let Some(view) = spot.view.filter(|_| view) {
            self.active = lane;
            self.view_off = view;
            self.glide = None;
        }
        self.auto_handled.insert(win);
        true
    }

    fn take_tile(&mut self, win: WinId) -> bool {
        let lane = Lane {
            wins: vec![win],
            size: DEFAULT_LANE,
        };
        let at = (self.active + 1).min(self.lanes.len());
        self.lanes.insert(at, lane);
        self.auto_handled.insert(win);
        true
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
            self.remove_tile(id);
        }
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
        // The placement travels with the slot, as in Mixed: a floating placeholder
        // hands over its rect, a lane member its place in the lane. Either way the
        // decision counts as made for the newcomer.
        if self.floating.remove(&o) {
            self.remove_tile(n);
            self.auto_handled.remove(&o);
            self.needs_recenter.remove(&o);
            self.floating.insert(n);
            self.auto_handled.insert(n);
            self.needs_recenter.remove(&n);
            super::place_like(space, area, old, new);
            return true;
        }
        // A placeholder this layout does not hold (handed to another screen
        // meanwhile) changes nothing here, the newcomer keeps its own lane.
        if self.lane_of(o).is_none() {
            return false;
        }
        // Drop whatever lane the newcomer got on its own before looking the old
        // one up again: removing it can drop an empty lane and shift the indices.
        self.floating.remove(&n);
        self.remove_tile(n);
        let Some((i, j)) = self.lane_of(o) else {
            return false;
        };
        self.lanes[i].wins[j] = n;
        if let Some(cross) = self.fixed_cross.remove(&o) {
            self.fixed_cross.insert(n, cross);
        }
        self.configured.remove(&o);
        self.configured.remove(&n);
        self.auto_handled.remove(&o);
        self.needs_recenter.remove(&o);
        self.auto_handled.insert(n);
        self.needs_recenter.remove(&n);
        set_placement(new, Placement::Tiled(i as NodeId));
        true
    }

    fn arrange(&mut self, space: &mut Space<Window>, area: LayoutArea) {
        // Drop tiles whose window is gone, so a vanished window keeps no lane.
        let live: HashSet<WinId> = space
            .elements()
            .filter_map(|w| Some(window_state(w)?.id))
            .collect();
        let gone: Vec<WinId> = self
            .lanes
            .iter()
            .flat_map(|l| l.wins.iter().copied())
            .filter(|w| !live.contains(w))
            .collect();
        for w in gone {
            self.remove_tile(w);
        }
        self.floating.retain(|w| live.contains(w));
        self.placed
            .retain(|w, _| self.lanes.iter().any(|l| l.wins.contains(w)));

        let working = Self::working(area);
        self.working = working;
        self.view_len = self.axis.main_len(working.size);
        if self.active >= self.lanes.len() {
            self.active = self.lanes.len().saturating_sub(1);
        }
        // A settled glide collapses to its target.
        if let Some(g) = self.glide {
            if g.progress() >= 1.0 {
                self.view_off = g.to;
                self.glide = None;
            }
        }
        self.clamp_view(self.view_len);

        let geo = self.geometry(area);
        self.recompute_gutters(area, &geo);
        self.tiles = geo.tiles.clone();

        let by_id: HashMap<WinId, Window> = space
            .elements()
            .filter_map(|w| Some((window_state(w)?.id, w.clone())))
            .collect();

        // A window of this layout (in a lane or floating) that is fullscreen in
        // place covers the screen: no lane gutters while it lasts, and the stacking
        // from before the arrange comes back after the re-maps below (see Tiled's
        // arrange).
        let covered_by_fullscreen = space
            .elements()
            .any(|w| super::is_fullscreen(w) && window_state(w).is_some_and(|s| self.tracks(s.id)));
        if covered_by_fullscreen {
            self.gutters.clear();
        }
        let order_before: Vec<Window> = if covered_by_fullscreen {
            space.elements().cloned().collect()
        } else {
            Vec::new()
        };
        let mut remapped = false;

        for ((id, rect), in_view) in geo.tiles.iter().zip(&geo.visible) {
            let Some(window) = by_id.get(id) else {
                continue;
            };
            // With company it gets its lane, as in a tree (see Tiled's arrange).
            if geo.tiles.len() > 1 && super::end_maximise(window) {
                self.configured.remove(id);
            }
            set_placement(
                window,
                Placement::Tiled(self.lane_of(*id).map(|(i, _)| i as NodeId).unwrap_or(0)),
            );
            // A lone maximised window keeps its maximise rectangle when it
            // leaves fullscreen. Forget the lane so unmaximising restores it.
            if super::is_fullscreen(window)
                || (geo.tiles.len() == 1 && super::premaximize_geometry(window).is_some())
            {
                self.configured.remove(id);
                continue;
            }
            let target = if *in_view {
                rect.loc
            } else {
                (rect.loc.x, PARK_Y).into()
            };
            self.placed.insert(*id, target);
            let unchanged = self.configured.get(id) == Some(rect);
            if unchanged && space.element_location(window) == Some(target) {
                if let Some(toplevel) = window.toplevel() {
                    toplevel.with_pending_state(|state| super::set_tiled_states(state, true));
                    toplevel.send_pending_configure();
                }
                continue;
            }
            // A glide only moves windows: re-map without a configure unless the
            // size changed, so a scroll never storms the client with configures.
            let size_changed = self.configured.get(id).map(|r| r.size) != Some(rect.size);
            space.map_element(window.clone(), target, false);
            remapped = true;
            if let Some(toplevel) = window.toplevel() {
                toplevel.with_pending_state(|state| {
                    if size_changed {
                        state.size = Some(rect.size);
                    }
                    super::set_tiled_states(state, true);
                });
                toplevel.send_pending_configure();
            }
            self.configured.insert(*id, *rect);
        }

        // Floats stay above the strip, as in Mixed.
        let floats: Vec<Window> = space
            .elements()
            .filter(|w| window_state(w).is_some_and(|s| self.floating.contains(&s.id)))
            .cloned()
            .collect();
        for window in &floats {
            set_placement(window, Placement::Floating);
            super::shed_tiled_states(window);
        }
        // A window of this layout is fullscreen in place: the stacking from before
        // the arrange (every screen's windows) comes back if a lane window was
        // re-mapped, and the floats are not raised over the fullscreen app (its own
        // dialogs were above it already). Otherwise the floats go back on top.
        if !covered_by_fullscreen {
            for window in &floats {
                space.raise_element(window, false);
            }
        } else if remapped {
            crate::layout::restore_stacking(space, &order_before, |w| {
                window_state(w).is_some_and(|s| self.tracks(s.id))
            });
        }
    }

    fn anim_active(&self) -> bool {
        self.glide.is_some()
    }

    fn focus(&mut self, win: WinId) -> bool {
        let Some((i, _)) = self.lane_of(win) else {
            return false;
        };
        if self.view_len <= 0 {
            if self.active != i {
                // The view is still the one of the other lane ([`Self::put_back`]).
                (self.active, self.view_off) = (i, 0.0);
                self.glide = None;
            }
            return false;
        }
        let before = (self.active, self.current_off());
        self.show_lane(i, self.view_len);
        (self.active, self.view_off) != before
    }

    fn scroll(&mut self, delta: f64) -> bool {
        if self.lanes.is_empty() || self.view_len <= 0 {
            return false;
        }
        let cur = self.current_off();
        self.glide = None;
        self.view_off = cur + delta;
        self.clamp_view(self.view_len);
        // A strip that fits the view never moves; the event then belongs to
        // whoever is next in line (the workspace walk, the client).
        (self.view_off - cur).abs() >= 0.5
    }

    fn tiles(&self) -> Vec<(WinId, Rectangle<i32, Logical>)> {
        self.tiles.clone()
    }

    fn pointer_action(
        &mut self,
        space: &Space<Window>,
        _area: LayoutArea,
        pos: Point<f64, Logical>,
    ) -> PointerAction {
        if let Some((window, _)) = space.element_under(pos) {
            if window_state(window).is_some_and(|s| self.floating.contains(&s.id)) {
                return PointerAction::None;
            }
        }
        match self.gutter_under(pos, GRAB_SLOP) {
            Some(gutter) => PointerAction::ResizeGutter { gutter },
            None => PointerAction::None,
        }
    }

    fn gutter_axis_at(&self, pos: Point<f64, Logical>, slop: i32) -> Option<Orientation> {
        self.gutter_under(pos, slop).map(|g| g.axis)
    }

    fn drop_target(
        &self,
        _space: &Space<Window>,
        area: LayoutArea,
        pos: Point<f64, Logical>,
    ) -> Option<(DropZone, Rectangle<i32, Logical>)> {
        self.classify_drop(area, pos)
    }

    fn drag_end(
        &mut self,
        space: &mut Space<Window>,
        area: LayoutArea,
        window: &Window,
        pos: Point<f64, Logical>,
    ) {
        let Some(dragged) = window_state(window).map(|s| s.id) else {
            return;
        };
        if let Some((zone, _)) = self.classify_drop(area, pos) {
            self.apply_drop(dragged, zone);
            for w in space.elements() {
                if let Some(id) = window_state(w).map(|s| s.id) {
                    if let Some((i, _)) = self.lane_of(id) {
                        set_placement(w, Placement::Tiled(i as NodeId));
                    }
                }
            }
            let view_len = self.axis.main_len(Self::working(area).size);
            let active = self.active;
            self.show_lane(active, view_len);
        }
    }

    fn resize_gutter(&mut self, gutter: &Gutter, delta_fraction: f32) {
        let [win, after] = gutter.between;
        let place = |win| lane_of(&self.lanes, win).filter(|_| gutter.span > 0);
        let (Some((i, j)), Some(after)) = (place(win), place(after)) else {
            return;
        };
        let between_lanes = gutter.axis == self.axis.main_orientation();
        // One of the two can have gone to another place since the drag started.
        let beside = if between_lanes {
            after.0 == i + 1
        } else {
            after == (i, j + 1)
        };
        if !beside {
            return;
        }
        let delta = (delta_fraction as f64 * gutter.span as f64).round() as i32;
        if between_lanes {
            // A view can be shorter than the shortest lane.
            let view_len = self.view_len.max(gutter.span);
            let cur = Self::lane_len(self.lanes[i].size, view_len);
            let len = cur.saturating_add(delta);
            self.lanes[i].size = LaneSize::Fixed(len.clamp(MIN_LANE.min(view_len), view_len));
        } else {
            let cur = self
                .tiles
                .iter()
                .find(|(w, _)| *w == win)
                .map(|(_, r)| self.axis.cross_len(r.size))
                .unwrap_or(MIN_TILE);
            let max = (gutter.span - gap() * (self.lanes[i].wins.len() as i32 - 1)).max(MIN_TILE);
            self.fixed_cross
                .insert(win, (cur + delta).clamp(MIN_TILE, max));
        }
    }

    fn allows_floating(&self) -> bool {
        true
    }

    fn floats(&self, win: WinId) -> bool {
        self.floating.contains(&win)
    }

    fn wants_float(&self, window: &Window) -> bool {
        Mixed::should_float(window)
    }

    fn is_user_decided(&self, id: WinId) -> bool {
        self.auto_handled.contains(&id)
    }

    fn tracks(&self, win: WinId) -> bool {
        self.floating.contains(&win) || self.lane_of(win).is_some()
    }

    fn lane_place(&self, win: WinId) -> Option<Point<i32, Logical>> {
        self.lane_of(win).and(self.placed.get(&win).copied())
    }

    fn shift_lanes(&mut self, by: Point<i32, Logical>) {
        for at in self.placed.values_mut() {
            *at += by;
        }
    }

    fn toggle_float(&mut self, space: &mut Space<Window>, area: LayoutArea, window: &Window) {
        let Some(id) = window_state(window).map(|s| s.id) else {
            return;
        };
        self.auto_handled.insert(id);
        self.needs_recenter.remove(&id);
        if self.floating.remove(&id) {
            let view_len = self.axis.main_len(Self::working(area).size);
            self.insert_new_lane(id, view_len);
        } else {
            let lane = self.lane_place(id);
            self.remove_tile(id);
            self.floating.insert(id);
            set_placement(window, Placement::Floating);
            super::shed_tiled_states(window);
            // The strip can have scrolled it past the edge of the screen, or out of view.
            if let Some(at) = lane {
                let rect = Rectangle::new(at, super::larger_size(window));
                let inside = Self::inside(rect, Self::working(area)).loc;
                if inside != at {
                    space.map_element(window.clone(), inside, false);
                }
            }
        }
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
        if self.floating.contains(&id)
            || self.auto_handled.contains(&id)
            || !Mixed::should_float(window)
        {
            return false;
        }
        self.remove_tile(id);
        self.floating.insert(id);
        self.auto_handled.insert(id);
        self.needs_recenter.insert(id);
        set_placement(window, Placement::Floating);
        if let Some(toplevel) = window.toplevel() {
            toplevel.with_pending_state(|state| {
                super::set_tiled_states(state, false);
                state.bounds = Some(area.rect.size);
                state.size = None;
            });
            toplevel.send_pending_configure();
        }
        Mixed::center_float(space, area, window);
        true
    }

    fn cancel_recenter(&mut self, id: WinId) {
        self.needs_recenter.remove(&id);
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
        // A window without its geometry yet keeps the flag for a later commit.
        if !self.needs_recenter.contains(&id) || !Mixed::center_float(space, area, window) {
            return false;
        }
        self.needs_recenter.remove(&id);
        true
    }

    fn snapshot(&self, space: &Space<Window>) -> LayoutSnapshot {
        let geo_of = |win: WinId| {
            space
                .elements()
                .find(|w| window_state(w).is_some_and(|s| s.id == win))
                .map(|w| {
                    Rectangle::new(
                        space.element_location(w).unwrap_or_default(),
                        w.geometry().size,
                    )
                })
                .unwrap_or_default()
        };
        // A tile's rect is the one the strip chose for it, not where the Space has
        // it: a hidden lane is parked far off-screen. Either can lie outside the
        // screen once the strip has scrolled, so the rect is moved back inside the
        // working area, which is what the next layout needs from it anyway.
        let tile_of = |win: WinId| {
            let rect = self
                .tiles
                .iter()
                .find(|(w, _)| *w == win)
                .map(|(_, r)| *r)
                .unwrap_or_else(|| geo_of(win));
            Self::inside(rect, self.working)
        };
        let mut items = Vec::new();
        for (i, lane) in self.lanes.iter().enumerate() {
            for win in &lane.wins {
                items.push((*win, tile_of(*win), Placement::Tiled(i as NodeId)));
            }
        }
        for w in space.elements() {
            if let Some(s) = window_state(w) {
                if self.floating.contains(&s.id) {
                    let loc = space.element_location(w).unwrap_or_default();
                    items.push((
                        s.id,
                        Rectangle::new(loc, w.geometry().size),
                        Placement::Floating,
                    ));
                }
            }
        }
        LayoutSnapshot { items }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(w: i32, h: i32) -> LayoutArea {
        LayoutArea::new(Rectangle::new((0, 0).into(), (w, h).into()))
    }

    fn strip(axis: Axis, lanes: &[&[WinId]]) -> Smeary {
        let mut s = Smeary::new(axis);
        for wins in lanes {
            s.lanes.push(Lane {
                wins: wins.to_vec(),
                size: DEFAULT_LANE,
            });
        }
        s
    }

    /// Up to three of five windows leave the strip one after the other and are put back in any
    /// order. Then the lanes are as they were, and the active one is the same all the time.
    #[test]
    fn windows_that_are_put_back_have_their_old_lanes() {
        let strips: [&[&[WinId]]; 3] = [
            &[&[1], &[2], &[3], &[4], &[5]],
            &[&[1], &[2, 3, 4], &[5]],
            &[&[1, 2], &[3], &[4, 5]],
        ];
        for lanes in strips {
            for (leave, back) in crate::layout::ways_to_leave() {
                let case = format!("{lanes:?}, leave {leave:?}, back {back:?}");
                let mut s = strip(Axis::Horizontal, lanes);
                for (i, lane) in s.lanes.iter_mut().enumerate() {
                    lane.size = LaneSize::Fixed(300 + i as i32);
                }
                let sizes = |s: &Smeary| {
                    let lanes = s.lanes.iter();
                    lanes.map(|l| (l.wins.clone(), l.size)).collect::<Vec<_>>()
                };
                let before = sizes(&s);
                let stays = (1..=5).find(|win| !leave.contains(win)).unwrap();
                s.active = s.lane_of(stays).unwrap().0;
                let mut away: Vec<(WinId, Spot)> = Vec::new();
                for win in &leave {
                    let mut others: Vec<_> = away.iter().map(|(w, spot)| (*w, spot)).collect();
                    others.sort_by_key(|(win, _)| *win);
                    let spot = s.spot(&Space::default(), *win, &others).unwrap();
                    s.remove_tile(*win);
                    away.push((*win, spot));
                }
                for win in &back {
                    let (_, spot) = away.iter().find(|(w, _)| w == win).unwrap();
                    assert!(s.put_back(*win, spot, false), "{case}");
                    assert_eq!(s.active, s.lane_of(stays).unwrap().0, "{case}");
                }
                let (win, spot) = &away[0];
                assert!(!s.put_back(*win, spot, false), "it is there already");
                assert_eq!(sizes(&s), before, "{case}");
            }
        }
        // The only one.
        let mut s = strip(Axis::Horizontal, &[&[1]]);
        let spot = s.spot(&Space::default(), 1, &[]).unwrap();
        s.remove_tile(1);
        assert!(s.put_back(1, &spot, false));
        assert_eq!((s.lanes.len(), s.active), (1, 0));
    }

    #[test]
    fn lanes_never_shrink_to_make_room() {
        let a = area(1000, 600);
        let mut s = strip(Axis::Horizontal, &[&[1], &[2], &[3], &[4]]);
        s.view_len = 1000 - 2 * edge();
        let geo = s.geometry(a);
        let len = geo.lanes[0].1;
        assert!(
            geo.lanes.iter().all(|(_, l)| *l == len),
            "every half-lane is the same length"
        );
        assert!(
            geo.total > 1000,
            "four half-lanes overflow the view: {}",
            geo.total
        );
        // Windows keep the lane's full cross extent.
        for (_, r) in &geo.tiles {
            assert_eq!(r.size.h, 600 - 2 * edge());
        }
    }

    #[test]
    fn the_edge_margin_insets_the_strip_and_the_gap_stays_between_windows() {
        TEST_EDGE.with(|e| e.set(Some(24)));
        let a = area(1000, 600);
        let mut s = strip(Axis::Horizontal, &[&[1, 2], &[3]]);
        s.view_len = 1000 - 2 * edge();
        let geo = s.geometry(a);
        TEST_EDGE.with(|e| e.set(None));
        let tile = |w: WinId| geo.tiles.iter().find(|(id, _)| *id == w).unwrap().1;
        let (one, two, three) = (tile(1), tile(2), tile(3));
        assert_eq!(
            (one.loc.x, one.loc.y),
            (24, 24),
            "the strip starts one edge margin in"
        );
        assert_eq!(
            two.loc.y + two.size.h,
            600 - 24,
            "and ends one edge margin before the bottom"
        );
        assert_eq!(
            two.loc.y - (one.loc.y + one.size.h),
            gap(),
            "windows of a lane are a gap apart"
        );
        assert_eq!(
            three.loc.x - (one.loc.x + one.size.w),
            gap(),
            "lanes are a gap apart"
        );
        assert_eq!(
            three.loc.x + three.size.w,
            1000 - 24,
            "two half lanes fill the view"
        );
    }

    #[test]
    fn vertical_is_the_same_strip_transposed() {
        let h = strip(Axis::Horizontal, &[&[1, 2], &[3]]);
        let v = strip(Axis::Vertical, &[&[1, 2], &[3]]);
        let gh = h.geometry(area(1000, 600));
        let gv = v.geometry(area(600, 1000));
        assert_eq!(gh.lanes, gv.lanes);
        for ((_, rh), (_, rv)) in gh.tiles.iter().zip(&gv.tiles) {
            assert_eq!(
                (rh.loc.x, rh.loc.y, rh.size.w, rh.size.h),
                (rv.loc.y, rv.loc.x, rv.size.h, rv.size.w)
            );
        }
    }

    #[test]
    fn fit_rule_moves_the_least() {
        // Fully visible already: stay.
        assert_eq!(Smeary::fit_offset(-100.0, 300, 1000), -100.0);
        // Lane starts before the view: align its start (with padding).
        assert_eq!(Smeary::fit_offset(50.0, 300, 1000), -(gap() as f64));
        // Lane ends past the view: align its end.
        let end = -((1000 - 300) as f64 - gap() as f64);
        assert_eq!(Smeary::fit_offset(-900.0, 300, 1000), end);
        // Longer than the view: start-aligned, no padding.
        assert_eq!(Smeary::fit_offset(-50.0, 1500, 1000), 0.0);
    }

    #[test]
    fn a_glide_ends_where_the_next_arrange_leaves_the_view() {
        for axis in [Axis::Horizontal, Axis::Vertical] {
            let mut s = strip(axis, &[&[1], &[2], &[3], &[4]]);
            s.view_len = 1000 - 2 * edge();
            for win in [2, 4, 3, 1, 4, 1] {
                s.focus(win);
                let to = s.view_off;
                s.glide = None;
                s.clamp_view(s.view_len);
                assert_eq!(s.view_off, to, "{axis:?} {win}");
            }
            // A strip that fits the view does not move at all.
            let mut t = strip(axis, &[]);
            t.view_len = s.view_len;
            t.insert_new_lane(1, t.view_len);
            assert!(!t.focus(1));
            assert!(!t.anim_active());
        }
    }

    /// The last picture of a glide comes a little before its end. One more arrange puts the
    /// windows there.
    #[test]
    fn a_glide_lasts_until_an_arrange_has_seen_its_end() {
        let mut s = strip(Axis::Horizontal, &[&[1], &[2], &[3]]);
        s.view_len = 1000 - 2 * edge();
        s.focus(3);
        let long_ago = Instant::now() - std::time::Duration::from_secs(60);
        s.glide.as_mut().unwrap().since = long_ago;
        assert!(s.anim_active());
        s.arrange(&mut Space::default(), area(1000, 600));
        assert!(!s.anim_active());
    }

    #[test]
    fn a_glide_ends_inside_a_strip_that_got_shorter() {
        let mut s = strip(Axis::Horizontal, &[&[1], &[2], &[3]]);
        s.view_len = 1000 - 2 * edge();
        s.focus(3);
        s.remove_tile(1);
        s.remove_tile(2);
        s.clamp_view(s.view_len);
        assert_eq!((s.glide.unwrap().to, s.view_off), (0.0, 0.0));
    }

    #[test]
    fn a_window_has_its_place_in_the_strip_until_it_leaves_the_lanes() {
        let mut s = strip(Axis::Horizontal, &[&[1], &[2]]);
        s.placed.insert(1, (8, 8).into());
        s.apply_drop(1, DropZone::NewLane { index: 2 });
        assert_eq!(s.lane_place(1), Some((8, 8).into()));
        s.remove_tile(1);
        assert_eq!(s.lane_place(1), None);
    }

    #[test]
    fn a_new_lane_lands_after_the_active_one_and_comes_into_view() {
        let a = area(1000, 600);
        let mut s = strip(Axis::Horizontal, &[&[1], &[2], &[3]]);
        s.active = 0;
        s.view_len = a.rect.size.w - 2 * edge();
        s.insert_new_lane(9, s.view_len);
        assert_eq!(
            s.lanes.iter().map(|l| l.wins[0]).collect::<Vec<_>>(),
            vec![1, 9, 2, 3]
        );
        assert_eq!(s.active, 1);
        // Force the glide to settle, then check it is on screen.
        s.view_off = s.glide.map(|g| g.to).unwrap_or(s.view_off);
        s.glide = None;
        let geo = s.geometry(a);
        let (_, r) = geo.tiles.iter().find(|(w, _)| *w == 9).unwrap();
        assert!(
            r.loc.x >= 0 && r.loc.x + r.size.w <= 1000,
            "new lane visible: {r:?}"
        );
    }

    #[test]
    fn drops_classify_edges_gaps_and_lane_interiors() {
        let a = area(1000, 600);
        let mut s = strip(Axis::Horizontal, &[&[1], &[2, 3]]);
        s.view_len = 1000 - 2 * edge();
        let geo = s.geometry(a);
        let (l0, l1) = (geo.lanes[0], geo.lanes[1]);
        let x0 = (edge() + l0.0) as f64;
        // Near the start edge of lane 0: a new lane before it.
        let (z, _) = s.classify_drop(a, (x0 + 5.0, 300.0).into()).unwrap();
        assert_eq!(z, DropZone::NewLane { index: 0 });
        // Middle of lane 0 → into it, after its only window (pointer below the mid).
        let (z, _) = s
            .classify_drop(a, (x0 + l0.1 as f64 / 2.0, 500.0).into())
            .unwrap();
        assert_eq!(z, DropZone::InLane { lane: 0, index: 1 });
        // Middle of lane 1, upper half → before window 2.
        let x1 = (edge() + l1.0) as f64 + l1.1 as f64 / 2.0;
        let (z, _) = s.classify_drop(a, (x1, 40.0).into()).unwrap();
        assert_eq!(z, DropZone::InLane { lane: 1, index: 0 });
        // Outside the area: nothing.
        assert!(s.classify_drop(a, (-5.0, 10.0).into()).is_none());
        // Applying: moving window 1 into lane 1 between 2 and 3 empties lane 0.
        s.apply_drop(1, DropZone::InLane { lane: 1, index: 1 });
        assert_eq!(s.lanes.len(), 1);
        assert_eq!(s.lanes[0].wins, vec![2, 1, 3]);
        // Dropping a lone lane next to itself changes nothing.
        let mut t = strip(Axis::Horizontal, &[&[1], &[2]]);
        t.apply_drop(1, DropZone::NewLane { index: 1 });
        assert_eq!(
            t.lanes.iter().map(|l| l.wins.clone()).collect::<Vec<_>>(),
            vec![vec![1], vec![2]]
        );
        t.apply_drop(1, DropZone::NewLane { index: 2 });
        assert_eq!(
            t.lanes.iter().map(|l| l.wins.clone()).collect::<Vec<_>>(),
            vec![vec![2], vec![1]]
        );
    }

    /// The border after the second lane is dragged while the first lane closes.
    #[test]
    fn a_drag_stays_with_its_border_when_a_lane_closes() {
        let a = area(1000, 600);
        let mut s = strip(Axis::Horizontal, &[&[1], &[2], &[3]]);
        s.view_len = 1000 - 2 * edge();
        let geo = s.geometry(a);
        s.recompute_gutters(a, &geo);
        let gutter = s.gutters[1];
        s.lanes.remove(0);
        let len = |s: &Smeary| -> Vec<i32> {
            let lens = s.lanes.iter();
            lens.map(|l| Smeary::lane_len(l.size, s.view_len)).collect()
        };
        let before = len(&s);
        s.resize_gutter(&gutter, 0.1);
        let after = len(&s);
        assert!(after[0] > before[0], "{before:?} {after:?}");
        assert_eq!(after[1], before[1]);
        // Its own lane closes: nothing is left to resize.
        s.lanes.remove(0);
        s.resize_gutter(&gutter, 0.1);
        assert_eq!(len(&s), before[1..]);
    }

    /// A border is dragged, and one of the two windows on its sides closes, or takes the place of
    /// another one in the first lane.
    #[test]
    fn a_drag_ends_when_the_two_are_not_beside_each_other() {
        let a = area(1000, 600);
        let play = |lanes: &[&[WinId]], between: [WinId; 2], then: &[&[WinId]]| {
            let mut s = strip(Axis::Horizontal, lanes);
            s.view_len = 1000 - 2 * edge();
            let geo = s.geometry(a);
            s.recompute_gutters(a, &geo);
            let gutter = s.gutters.iter().find(|g| g.between == between).copied();
            s.lanes = strip(Axis::Horizontal, then).lanes;
            s.tiles = s.geometry(a).tiles;
            let before = s.tiles.clone();
            s.resize_gutter(&gutter.unwrap(), 0.1);
            assert_eq!(s.geometry(a).tiles, before, "{lanes:?} {between:?}");
        };
        play(&[&[1, 2, 3, 4]], [2, 3], &[&[1, 2, 4]]);
        play(&[&[1, 2, 3]], [2, 3], &[&[1, 3]]);
        play(&[&[1], &[2], &[3]], [1, 2], &[&[1], &[3]]);
        play(&[&[9], &[1, 2], &[3]], [1, 3], &[&[1], &[2], &[3]]);
        play(&[&[9, 8], &[1, 2]], [1, 2], &[&[1, 8], &[2]]);
    }

    #[test]
    fn gutter_drags_fix_lane_and_tile_sizes() {
        let a = area(1000, 600);
        let mut s = strip(Axis::Horizontal, &[&[1, 2], &[3]]);
        s.view_len = 1000 - 2 * edge();
        let geo = s.geometry(a);
        s.recompute_gutters(a, &geo);
        assert_eq!(s.gutters.len(), 2, "one lane gutter and one tile gutter");
        s.tiles = geo.tiles.clone();
        let lane_gutter = s
            .gutters
            .iter()
            .find(|g| g.axis == Orientation::Horizontal)
            .copied()
            .unwrap();
        let before = geo.lanes[0].1;
        s.resize_gutter(&lane_gutter, 0.1);
        let after = Smeary::lane_len(s.lanes[0].size, s.view_len);
        assert_eq!(
            after,
            before + (0.1 * lane_gutter.span as f64).round() as i32
        );
        let tile_gutter = s
            .gutters
            .iter()
            .find(|g| g.axis == Orientation::Vertical)
            .copied()
            .unwrap();
        s.resize_gutter(&tile_gutter, -0.5);
        assert_eq!(
            s.fixed_cross.get(&1),
            Some(&MIN_TILE),
            "clamped at the minimum"
        );
        // A fixed window can never push the windows after it off the edge.
        s.resize_gutter(&tile_gutter, 5.0);
        let geo = s.geometry(a);
        let last = geo.tiles.iter().find(|(w, _)| *w == 2).unwrap().1;
        assert!(
            last.loc.y + last.size.h <= 600 - edge(),
            "last tile stays inside: {last:?}"
        );
        assert!(last.size.h >= MIN_TILE);
        // Two oversized fixed windows in a three-window lane shrink in order; the
        // third still fits inside the lane.
        let mut t = strip(Axis::Horizontal, &[&[1, 2, 3]]);
        t.view_len = 1000 - 2 * edge();
        t.fixed_cross.insert(1, 100_000);
        t.fixed_cross.insert(2, 100_000);
        let geo = t.geometry(a);
        let lane_end = 600 - edge();
        for (w, r) in &geo.tiles {
            assert!(
                r.loc.y >= edge() && r.loc.y + r.size.h <= lane_end,
                "window {w} inside the lane: {r:?}"
            );
            assert!(r.size.h >= MIN_TILE, "window {w} keeps its minimum: {r:?}");
        }
        let (_, r2) = geo.tiles.iter().find(|(w, _)| *w == 2).unwrap();
        let (_, r3) = geo.tiles.iter().find(|(w, _)| *w == 3).unwrap();
        assert!(
            r2.loc.y + r2.size.h + gap() <= r3.loc.y,
            "windows 2 and 3 do not overlap"
        );
        // A drag through the whole span cannot push a lane past the view.
        s.resize_gutter(&lane_gutter, 5.0);
        assert_eq!(Smeary::lane_len(s.lanes[0].size, s.view_len), s.view_len);
        // A view shorter than the shortest lane has one length to offer.
        s.view_len = MIN_LANE / 2;
        let narrow = Gutter {
            span: s.view_len,
            ..lane_gutter
        };
        for way in [-0.5, 0.5] {
            s.resize_gutter(&narrow, way);
            assert_eq!(Smeary::lane_len(s.lanes[0].size, s.view_len), s.view_len);
        }
    }

    #[test]
    fn scrolling_stays_within_the_strip() {
        let a = area(1000, 600);
        let mut s = strip(Axis::Horizontal, &[&[1], &[2], &[3], &[4]]);
        s.view_len = 1000 - 2 * edge();
        // At the start already: a scroll further back moves nothing and says so.
        assert!(!s.scroll(-10_000.0));
        let geo = s.geometry(a);
        assert_eq!(
            geo.tiles[0].1.loc.x,
            edge(),
            "cannot scroll before the first lane"
        );
        assert!(s.scroll(10_000.0));
        let geo = s.geometry(a);
        let last = geo.tiles.last().unwrap().1;
        assert_eq!(
            last.loc.x + last.size.w,
            1000 - edge(),
            "cannot scroll past the last lane"
        );
        // A strip shorter than the view never scrolls, and says so.
        let mut t = strip(Axis::Horizontal, &[&[1]]);
        t.view_len = s.view_len;
        assert!(!t.scroll(500.0));
        assert_eq!(t.geometry(a).tiles[0].1.loc.x, edge());
        // Lanes wholly out of view are marked so `arrange` can park them; lanes
        // with any part in view are not.
        let geo = s.geometry(a);
        assert_eq!(geo.visible.len(), geo.tiles.len());
        assert!(
            geo.visible.iter().any(|v| !*v),
            "some lane is out of view: {:?}",
            geo.visible
        );
        assert!(geo.visible.iter().any(|v| *v));
        assert!(
            *geo.visible.last().unwrap(),
            "the lane scrolled to is in view"
        );
        // Nothing to scroll: not consumed.
        let mut e = Smeary::new(Axis::Horizontal);
        e.view_len = 900;
        assert!(!e.scroll(10.0));
    }

    #[test]
    fn each_retiled_window_gets_a_lane_of_its_own() {
        // A Floating source: every item floats. 5 is a dialog, the rest tile again.
        let items = (1..=5)
            .map(|id| ((id, Rectangle::default(), Placement::Floating), true))
            .collect();
        let snap = crate::layout::redecide_snapshot(items, |id| id == 5);
        let s = Smeary::from_snapshot(&LayoutSnapshot { items: snap }, Axis::Horizontal);
        assert_eq!(
            s.lanes.iter().map(|l| l.wins.clone()).collect::<Vec<_>>(),
            vec![vec![1], vec![2], vec![3], vec![4]]
        );
        assert!(s.floats(5));
    }

    #[test]
    fn snapshot_round_trips_lanes_and_floats() {
        let s = strip(Axis::Vertical, &[&[1, 2], &[3]]);
        let items = vec![
            (1, Rectangle::default(), Placement::Tiled(0)),
            (2, Rectangle::default(), Placement::Tiled(0)),
            (3, Rectangle::default(), Placement::Tiled(1)),
            (4, Rectangle::default(), Placement::Floating),
        ];
        let back = Smeary::from_snapshot(&LayoutSnapshot { items }, s.axis);
        assert_eq!(
            back.lanes
                .iter()
                .map(|l| l.wins.clone())
                .collect::<Vec<_>>(),
            vec![vec![1, 2], vec![3]]
        );
        assert!(back.floats(4));
        assert!(back.tracks(3) && back.tracks(4) && !back.tracks(5));
    }

    #[test]
    fn snapshot_pulls_parked_and_scrolled_tiles_back_on_screen() {
        let mut s = strip(Axis::Horizontal, &[&[1], &[2]]);
        s.working = Rectangle::new((0, 0).into(), (1000, 600).into());
        // Lane 1 scrolled past the right edge, lane 2 parked far above the screen.
        s.tiles = vec![
            (1, Rectangle::new((1400, 0).into(), (500, 600).into())),
            (2, Rectangle::new((200, PARK_Y).into(), (500, 600).into())),
        ];
        let snap = s.snapshot(&Space::default());
        for (id, rect, _) in &snap.items {
            let centre = (rect.loc.x + rect.size.w / 2, rect.loc.y + rect.size.h / 2);
            assert!(
                s.working.contains(centre),
                "window {id} snapshotted at {rect:?}"
            );
        }
        assert_eq!(snap.items[0].1.loc.x, 500);
        assert_eq!(snap.items[1].1.loc, (200, 0).into());
    }

    #[test]
    fn a_rect_bigger_than_the_area_sits_at_its_origin() {
        let area = Rectangle::new((10, 20).into(), (100, 100).into());
        let big = Smeary::inside(Rectangle::new((-50, 500).into(), (300, 300).into()), area);
        assert_eq!(big.loc, (10, 20).into());
        let untouched = Smeary::inside(
            Rectangle::new((5, 5).into(), (10, 10).into()),
            Rectangle::default(),
        );
        assert_eq!(untouched.loc, (5, 5).into());
    }

    #[test]
    fn removing_the_active_lane_keeps_the_anchor_valid() {
        let mut s = strip(Axis::Horizontal, &[&[1], &[2], &[3]]);
        s.active = 2;
        s.remove_tile(3);
        assert_eq!(s.active, 1);
        s.remove_tile(1);
        assert_eq!(s.active, 0);
        s.remove_tile(2);
        assert_eq!(s.active, 0);
        assert!(s.lanes.is_empty());
    }
}
