//! Edge snapping and the snap assist.
//!
//! While a floating window is moved by pointer drag, the pointer near a screen
//! edge or corner arms a snap zone: the top edge maximises, the left and right
//! edges take that half, a corner takes that quarter, the bottom edge does
//! nothing. On an outer edge a zone arms at once when the pointer is held
//! against it (the outermost logical pixel, where the pointer clamp stops it)
//! and after a short dwell anywhere else in the few pixels next to it. An edge
//! that a neighbouring screen continues arms only when the pointer pauses in
//! the thin band at it ([`PAUSE`], [`PAUSE_DEPTH`], [`PAUSE_TRAVEL`]), so a
//! window dragged across without stopping still crosses. A corner with a
//! shared edge arms only from that edge's band, so the outer edge next to it
//! keeps its own zone.
//!
//! While a zone is armed the compositor draws a rounded, accent-tinted
//! rectangle that grows from the pointer to the target. Releasing the button
//! there gives the window that rectangle with the xdg tiled states of the edges
//! it touches, and remembers the size it had, which a later drag gives back.
//!
//! Halves and quarters split the work area less a floating dock's band
//! ([`crate::layout::LayoutArea::clear`]), so a snapped window never sits under
//! the dock. The top edge is the ordinary maximise, which fills the whole work
//! area.
//!
//! On a Chill screen the snapped window leaves the group, and the group moves
//! into the space the snaps leave free ([`crate::layout::chill::free_room`]).
//! Chill shows no assist: its group already fills that space.
//!
//! After a half or quarter snap on any other screen, the space the snapped
//! windows leave over on that screen shows the snap assist: a grid of the other floating windows on
//! that screen and workspace, plus a search tile that opens the "New window"
//! placeholder there. Picking a window snaps it into that space; the
//! placeholder hands the space to the app launched from it. The assist never
//! takes the keyboard. Escape, a click outside it, or a focus change to
//! anything but the window that opened it dismisses it.
//!
//! The grab side is two calls: [`WorkspaceCore::snap_motion`] on every motion of a
//! free move and [`WorkspaceCore::snap_grab_end`] when it ends. Which layouts snap is
//! decided by [`snaps_in`] alone, so a new floating layout only has to be added
//! there.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, Uniform, UniformName, UniformType,
};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet};
use smithay::desktop::Window;
use smithay::input::pointer::CursorImageStatus;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{
    Buffer as BufferCoords, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size, Transform,
};
use smithay::wayland::compositor::with_states;

use crate::layout::{LayoutKind, WinId};
use crate::overview::ReId;
use crate::state::WorkspaceCore;

// ---------------------------------------------------------------------------
// Tuning

/// How deep the band next to an edge is, in logical pixels.
pub const EDGE_DEPTH: f64 = 6.0;
/// The band is never thinner than this many physical pixels.
const MIN_DEPTH_PX: f64 = 3.0;
/// How far from a corner, along either edge, the corner zone reaches.
pub const CORNER_SPAN: f64 = 56.0;
/// How long the pointer stays in a band before the zone arms, when it is not
/// held against the edge.
pub const DWELL: Duration = Duration::from_millis(120);
/// How long the pointer has to pause at an edge another screen continues
/// before its zone arms.
pub const PAUSE: Duration = Duration::from_millis(400);
/// How deep the band at such an edge is, in logical pixels.
pub const PAUSE_DEPTH: f64 = 2.0;
/// The pointer still counts as paused when it moved less than this many
/// logical pixels in all since the pause began; more starts the pause again.
pub const PAUSE_TRAVEL: f64 = 8.0;
/// An armed zone stays armed while the pointer is within this many band depths
/// of its edge, so a hand that wobbles does not flicker the preview.
const HOLD_FACTOR: f64 = 3.0;
/// How long the preview takes to grow to its target or shrink away.
const PREVIEW_MS: u64 = 180;
/// The preview sits this far inside the target.
const PREVIEW_INSET: i32 = 8;
/// The square the preview grows from, centred on the pointer.
const PREVIEW_SEED: i32 = 32;
const PREVIEW_RADIUS: f32 = 14.0;
const PREVIEW_BORDER: f32 = 2.0;
const PREVIEW_FILL_ALPHA: f32 = 0.22;
const PREVIEW_BORDER_ALPHA: f32 = 0.75;
/// How long the assist fades in.
const ASSIST_FADE_MS: u64 = 140;
/// How long the search tile's placeholder may take to map.
const PLACEHOLDER_WAIT: Duration = Duration::from_secs(20);
/// The app id of the "New window" placeholder (`workspace-placeholder`).
const PLACEHOLDER_APP_ID: &str = "org.workspacedesktop.Placeholder";

// Assist geometry, logical pixels.
const PANEL_INSET: i32 = 8;
const PANEL_PAD: i32 = 20;
const PANEL_RADIUS: f32 = 18.0;
const CARD_GAP: i32 = 16;
const CARD_RADIUS: f32 = 12.0;
const CARD_PAD: i32 = 8;
const LABEL_H: i32 = 30;
const ICON: i32 = 20;
const LABEL_FONT: f32 = 13.0;
const THUMB_ASPECT: f64 = 1.6;
const MAX_CARD_W: i32 = 340;
const MIN_CARD_W: i32 = 120;
/// At most this many windows are considered for cards (bounds the grid search).
const MAX_OFFERED: usize = 64;
/// Windows at the top of the stack that the assist looks at for them.
const LOOKED_AT: usize = 256;
/// What the search tile says, and the glyph above it.
const SEARCH_LABEL: &str = "Search apps";
const SEARCH_GLYPH: &str = "+";
const SEARCH_GLYPH_FONT: f32 = 40.0;

// ---------------------------------------------------------------------------
// Zones

/// Where a release snaps the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnapZone {
    Maximize,
    Left,
    Right,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Which edges of a snapped rectangle lie on the work area's border.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Edges {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

/// How a zone arms. The order is from quickest to slowest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Arm {
    /// Held against an outer edge by the pointer clamp: at once.
    Now,
    /// In the band next to an outer edge: after [`DWELL`].
    Dwell,
    /// In the thin band at an edge another screen continues: after the
    /// pointer pauses there for [`PAUSE`].
    Pause,
}

impl Arm {
    /// How long the pointer waits before a zone armed this way arms.
    pub fn wait(self) -> Duration {
        match self {
            Arm::Now => Duration::ZERO,
            Arm::Dwell => DWELL,
            Arm::Pause => PAUSE,
        }
    }
}

/// The zone the pointer at `pos` is in on the screen `output`, and how it
/// arms. `others` are the other screens that are not mirrors. An outer edge
/// has a band [`EDGE_DEPTH`] deep, at least [`MIN_DEPTH_PX`] physical pixels at
/// `scale`; an edge one of `others` continues has a band [`PAUSE_DEPTH`] deep.
/// `factor` widens both bands (an armed zone holds over a wider band). Pure.
pub fn zone_at(
    pos: Point<f64, Logical>,
    output: Rectangle<i32, Logical>,
    others: &[Rectangle<i32, Logical>],
    scale: f64,
    factor: f64,
) -> Option<(SnapZone, Arm)> {
    if output.size.w <= 0 || output.size.h <= 0 || !output.to_f64().contains(pos) {
        return None;
    }
    let outer = EDGE_DEPTH.max(MIN_DEPTH_PX / scale.max(0.1)) * factor;
    let pause = PAUSE_DEPTH * factor;
    let (x0, y0) = (output.loc.x, output.loc.y);
    let (x1, y1) = (x0 + output.size.w, y0 + output.size.h);
    let dl = pos.x - x0 as f64;
    let dr = x1 as f64 - pos.x;
    let dt = pos.y - y0 as f64;
    let db = y1 as f64 - pos.y;
    let reach = outer.max(pause);
    if dl >= reach && dr >= reach && dt >= reach && db >= reach {
        return None;
    }
    let free = |r: Rectangle<i32, Logical>| !others.iter().any(|o| o.overlaps(r));
    let strip = |x: i32, y: i32, w: i32, h: i32| {
        Rectangle::<i32, Logical>::new((x, y).into(), (w.max(1), h.max(1)).into())
    };
    // How the pointer `d` from an edge arms, if it is in that edge's band. An
    // outer edge is `open`; the pointer clamp stops the pointer on its
    // outermost logical pixel.
    let arm = |d: f64, open: bool| -> Option<Arm> {
        match open {
            true if d <= 1.0 => Some(Arm::Now),
            true if d < outer => Some(Arm::Dwell),
            false if d < pause => Some(Arm::Pause),
            _ => None,
        }
    };
    let span = CORNER_SPAN
        .min(output.size.w as f64 / 4.0)
        .min(output.size.h as f64 / 4.0);
    let s = span.ceil() as i32;
    let (px, py) = (pos.x.floor() as i32, pos.y.floor() as i32);

    // Each corner: its zone, the pointer's distance from its side edge and
    // from its top or bottom edge, and whether each of those is open along
    // the corner's span. A corner edge with any neighbour along it counts as
    // shared, so it never stops a crossing. A corner with both edges open arms
    // the way outer edges do. A corner with a shared edge arms only from that
    // edge's thin band, so an outer edge next to it keeps its own zone.
    let corners = [
        (
            SnapZone::TopLeft,
            dl,
            dt,
            free(strip(x0 - 1, y0, 1, s)),
            free(strip(x0, y0 - 1, s, 1)),
        ),
        (
            SnapZone::TopRight,
            dr,
            dt,
            free(strip(x1, y0, 1, s)),
            free(strip(x1 - s, y0 - 1, s, 1)),
        ),
        (
            SnapZone::BottomLeft,
            dl,
            db,
            free(strip(x0 - 1, y1 - s, 1, s)),
            free(strip(x0, y1, s, 1)),
        ),
        (
            SnapZone::BottomRight,
            dr,
            db,
            free(strip(x1, y1 - s, 1, s)),
            free(strip(x1 - s, y1, s, 1)),
        ),
    ];
    let mut corner = None;
    for (zone, dside, dend, side_open, end_open) in corners {
        let both_open = side_open && end_open;
        let by_side = arm(dside, side_open).filter(|_| dend < span && (both_open || !side_open));
        let by_end = arm(dend, end_open).filter(|_| dside < span && (both_open || !end_open));
        if let Some(a) = by_side.into_iter().chain(by_end).min() {
            if both_open {
                return Some((zone, a));
            }
            corner = Some((zone, a));
            break;
        }
    }
    let edge = None
        .or_else(|| arm(dt, free(strip(px, y0 - 1, 1, 1))).map(|a| (SnapZone::Maximize, a)))
        .or_else(|| arm(dl, free(strip(x0 - 1, py, 1, 1))).map(|a| (SnapZone::Left, a)))
        .or_else(|| arm(dr, free(strip(x1, py, 1, 1))).map(|a| (SnapZone::Right, a)));
    match (corner, edge) {
        // An outer edge the pointer is held against or near arms first.
        (Some(c), Some(e)) if e.1 < c.1 => Some(e),
        (Some(c), _) => Some(c),
        (None, e) => e,
    }
}

/// The rectangle `zone` gives a window in the work area `area`. Halves and
/// quarters split odd sizes so that they still cover the area exactly. Pure.
pub fn target_rect(zone: SnapZone, area: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let (x, y, w, h) = (area.loc.x, area.loc.y, area.size.w, area.size.h);
    let (lw, th) = (w / 2, h / 2);
    let (rw, bh) = (w - lw, h - th);
    let r = |x: i32, y: i32, w: i32, h: i32| Rectangle::new((x, y).into(), (w, h).into());
    match zone {
        SnapZone::Maximize => area,
        SnapZone::Left => r(x, y, lw, h),
        SnapZone::Right => r(x + lw, y, rw, h),
        SnapZone::TopLeft => r(x, y, lw, th),
        SnapZone::TopRight => r(x + lw, y, rw, th),
        SnapZone::BottomLeft => r(x, y + th, lw, bh),
        SnapZone::BottomRight => r(x + lw, y + th, rw, bh),
    }
}

/// Where a snap that touches `edges` of its work area goes in the work area
/// `area`: the same half or quarter, recomputed the way [`target_rect`] and
/// [`leftover`] split it. `None` for edges that name no half or quarter (a
/// rect touching neither the left nor the right border, or neither the top
/// nor the bottom one). Pure.
pub fn refit_rect(edges: Edges, area: Rectangle<i32, Logical>) -> Option<Rectangle<i32, Logical>> {
    let (x, y, w, h) = (area.loc.x, area.loc.y, area.size.w, area.size.h);
    let (lw, th) = (w / 2, h / 2);
    // A 1 px side has no halves: its split would come back as the whole side
    // and lose the edge it was split at.
    if (edges.left != edges.right && lw == 0) || (edges.top != edges.bottom && th == 0) {
        return None;
    }
    let (x, w) = match (edges.left, edges.right) {
        (true, true) => (x, w),
        (true, false) => (x, lw),
        (false, true) => (x + lw, w - lw),
        (false, false) => return None,
    };
    let (y, h) = match (edges.top, edges.bottom) {
        (true, true) => (y, h),
        (true, false) => (y, th),
        (false, true) => (y + th, h - th),
        (false, false) => return None,
    };
    (w > 0 && h > 0).then(|| Rectangle::new((x, y).into(), (w, h).into()))
}

/// Where the snap `rec` belongs in the work area `area`: a snap the user
/// resized keeps its rectangle while that still lies in `area` and touches the
/// same border edges; any other snap, or one a screen change broke, gets the
/// half or quarter its edges name ([`refit_rect`]). Pure.
pub fn refit_target(
    rec: &SnapRecord,
    area: Rectangle<i32, Logical>,
) -> Option<Rectangle<i32, Logical>> {
    let fits = area.contains_rect(rec.rect) && edges_of(rec.rect, area) == rec.edges;
    if rec.resized && fits {
        return Some(rec.rect);
    }
    refit_rect(rec.edges, area)
}

/// The space a snapped window keeps inside its cell (a half or quarter of the
/// work area, or the rectangle a Chill resize left it): `edge` px on each side
/// that lies on the work area's border and half of `gap` on each side it
/// shares with a neighbouring cell, so two snapped neighbours are `gap` apart
/// and the screen edge keeps the same margin as the tiled grid. Both are 0 with
/// `layout.snapGap` off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapGap {
    pub edge: i32,
    pub gap: i32,
}

/// The px a window keeps inside each side of a cell whose border sides are
/// `edges`: left, top, right, bottom. An odd gap gives the extra pixel to the
/// right or lower cell.
fn gap_insets(edges: Edges, g: SnapGap) -> (i32, i32, i32, i32) {
    let side = |border: bool, inner: i32| if border { g.edge.max(0) } else { inner.max(0) };
    (
        side(edges.left, g.gap - g.gap / 2),
        side(edges.top, g.gap - g.gap / 2),
        side(edges.right, g.gap / 2),
        side(edges.bottom, g.gap / 2),
    )
}

/// The rectangle a window snapped into `cell` of `area` gets: `cell` less the
/// [`SnapGap`]. A cell too small to keep the gap gives the cell itself. Pure.
pub fn placed_rect(
    cell: Rectangle<i32, Logical>,
    area: Rectangle<i32, Logical>,
    g: SnapGap,
) -> Rectangle<i32, Logical> {
    let (l, t, r, b) = gap_insets(edges_of(cell, area), g);
    let (w, h) = (cell.size.w - l - r, cell.size.h - t - b);
    if w < 1 || h < 1 {
        return cell;
    }
    Rectangle::new((cell.loc.x + l, cell.loc.y + t).into(), (w, h).into())
}

/// The cell a window at `placed` fills when it keeps the [`SnapGap`] `g` and
/// its cell's border sides are `edges`: the inverse of [`placed_rect`]. A Chill
/// resize from an inner edge moves the window, and this gives the cell the
/// record keeps. Pure.
pub fn cell_of(
    placed: Rectangle<i32, Logical>,
    edges: Edges,
    g: SnapGap,
) -> Rectangle<i32, Logical> {
    let (l, t, r, b) = gap_insets(edges, g);
    Rectangle::new(
        (placed.loc.x - l, placed.loc.y - t).into(),
        (placed.size.w + l + r, placed.size.h + t + b).into(),
    )
}

/// The edges of `rect` that lie on the border of `area`. Pure.
pub fn edges_of(rect: Rectangle<i32, Logical>, area: Rectangle<i32, Logical>) -> Edges {
    Edges {
        left: rect.loc.x == area.loc.x,
        right: rect.loc.x + rect.size.w == area.loc.x + area.size.w,
        top: rect.loc.y == area.loc.y,
        bottom: rect.loc.y + rect.size.h == area.loc.y + area.size.h,
    }
}

/// What the snapped windows of one screen cover: each snap rect lying in
/// `area`, grown to the client's minimum size when that is bigger. A window
/// belongs to the screen its snap rect is on, never to where its centre sits
/// while a new size is still pending. Pure.
pub fn snap_covers(
    area: Rectangle<i32, Logical>,
    snapped: impl IntoIterator<Item = (Rectangle<i32, Logical>, Size<i32, Logical>)>,
) -> Vec<Rectangle<i32, Logical>> {
    snapped
        .into_iter()
        .filter(|(rect, _)| area.contains_rect(*rect))
        .map(|(rect, min)| {
            Rectangle::new(
                rect.loc,
                (rect.size.w.max(min.w), rect.size.h.max(min.h)).into(),
            )
        })
        .collect()
}

/// Whether `rect` is still free of `covers` and of every tile but `own`'s
/// (a Mixed layout tiles a new window before it can float). Pure.
pub fn space_free(
    rect: Rectangle<i32, Logical>,
    covers: &[Rectangle<i32, Logical>],
    tiles: &[(WinId, Rectangle<i32, Logical>)],
    own: Option<WinId>,
) -> bool {
    !covers.iter().any(|c| c.overlaps(rect))
        && !tiles
            .iter()
            .any(|(id, t)| Some(*id) != own && t.overlaps(rect))
}

/// The space snapped windows (`taken`) leave over in `area`, as one half or
/// quarter: the halves first (side by side before stacked), then the
/// quarters. `None` when no half or quarter is free. Pure.
pub fn leftover(
    area: Rectangle<i32, Logical>,
    taken: &[Rectangle<i32, Logical>],
) -> Option<Rectangle<i32, Logical>> {
    let (x, y, w, h) = (area.loc.x, area.loc.y, area.size.w, area.size.h);
    let th = h / 2;
    let r = |x: i32, y: i32, w: i32, h: i32| {
        Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into())
    };
    let candidates = [
        target_rect(SnapZone::Right, area),
        target_rect(SnapZone::Left, area),
        r(x, y + th, w, h - th),
        r(x, y, w, th),
        target_rect(SnapZone::TopLeft, area),
        target_rect(SnapZone::TopRight, area),
        target_rect(SnapZone::BottomLeft, area),
        target_rect(SnapZone::BottomRight, area),
    ];
    candidates
        .into_iter()
        .filter(|c| c.size.w > 0 && c.size.h > 0)
        .find(|c| !taken.iter().any(|t| t.overlaps(*c)))
}

/// Whether windows on a screen whose layout is `kind` snap. Tiled layouts keep
/// their own drag-to-retile; Mixed snaps its floating windows (the free move
/// only runs for those). A Chill window that snaps leaves its group.
pub fn snaps_in(kind: LayoutKind) -> bool {
    matches!(
        kind,
        LayoutKind::Floating | LayoutKind::Mixed(_) | LayoutKind::Chill
    )
}

/// Whether a resize that drags the window's `resize` edges keeps a snap whose
/// rectangle lies on the work area's `border` edges: it drags at least one
/// edge, and only edges that face the open screen, not the border. A left half
/// keeps its snap for its right edge; a top-left quarter for its right edge,
/// its bottom edge and the corner between them. Any other edge or corner
/// leaves the border, which ends the snap. Pure.
pub fn resize_keeps_snap(border: Edges, resize: Edges) -> bool {
    let any = resize.left || resize.right || resize.top || resize.bottom;
    any && !(resize.left && border.left)
        && !(resize.right && border.right)
        && !(resize.top && border.top)
        && !(resize.bottom && border.bottom)
}

/// Whether a half or quarter snap on a screen whose layout is `kind` opens the
/// snap assist. Chill's group already moves into the space that is left.
pub fn assists_in(kind: LayoutKind) -> bool {
    snaps_in(kind) && !matches!(kind, LayoutKind::Chill)
}

/// The rectangle `zone` snaps to on a screen whose work area is `area`: the
/// maximise fills the work area, as an ordinary maximise does; a half or
/// quarter splits the part a floating dock leaves clear. Pure.
pub fn zone_rect(zone: SnapZone, area: crate::layout::LayoutArea) -> Rectangle<i32, Logical> {
    match zone {
        SnapZone::Maximize => target_rect(zone, area.rect),
        _ => target_rect(zone, area.clear),
    }
}

// ---------------------------------------------------------------------------
// Assist grid

/// The assist's panel, its cards (the window cards first, the search tile
/// last), and how many windows got a card.
#[derive(Clone, Debug, PartialEq)]
pub struct Grid {
    pub panel: Rectangle<i32, Logical>,
    pub cards: Vec<Rectangle<i32, Logical>>,
    pub windows: usize,
}

/// Lay out `windows` window cards plus the search tile inside `leftover`.
/// Cards keep one size, are at most [`MAX_CARD_W`] wide and are centred. When
/// they would get narrower than [`MIN_CARD_W`], the last windows get no card;
/// the search tile always has one. Pure.
pub fn assist_grid(leftover: Rectangle<i32, Logical>, windows: usize) -> Grid {
    let panel = inset(leftover, PANEL_INSET);
    let inner = inset(panel, PANEL_PAD);
    let mut shown = windows;
    loop {
        let n = shown + 1;
        let mut best: Option<(i32, i32)> = None; // (card width, columns)
        for cols in 1..=n as i32 {
            let rows = (n as i32 + cols - 1) / cols;
            let cw = (inner.size.w - (cols - 1) * CARD_GAP) / cols;
            let ch = (inner.size.h - (rows - 1) * CARD_GAP) / rows;
            let by_h = ((ch - LABEL_H - 2 * CARD_PAD) as f64 * THUMB_ASPECT) as i32 + 2 * CARD_PAD;
            let w = cw.min(by_h).min(MAX_CARD_W);
            // On a tie the wider grid wins: a 2x2 reads better than a column.
            if best.is_none_or(|(bw, _)| w >= bw) {
                best = Some((w, cols));
            }
        }
        let (w, cols) = best.unwrap_or((0, 1));
        if w >= MIN_CARD_W || shown == 0 {
            let w = w.max(1);
            let h = card_height(w);
            let rows = (n as i32 + cols - 1) / cols;
            let grid_h = rows * h + (rows - 1) * CARD_GAP;
            let top = inner.loc.y + ((inner.size.h - grid_h) / 2).max(0);
            let mut cards = Vec::with_capacity(n);
            for i in 0..n as i32 {
                let (row, col) = (i / cols, i % cols);
                let in_row = (n as i32 - row * cols).min(cols);
                let row_w = in_row * w + (in_row - 1) * CARD_GAP;
                let left = inner.loc.x + ((inner.size.w - row_w) / 2).max(0);
                cards.push(Rectangle::new(
                    (left + col * (w + CARD_GAP), top + row * (h + CARD_GAP)).into(),
                    (w, h).into(),
                ));
            }
            return Grid {
                panel,
                cards,
                windows: shown,
            };
        }
        shown -= 1;
    }
}

fn card_height(w: i32) -> i32 {
    (((w - 2 * CARD_PAD).max(1) as f64) / THUMB_ASPECT).round() as i32 + 2 * CARD_PAD + LABEL_H
}

/// The picture area of a card.
fn thumb_area(card: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (card.loc.x + CARD_PAD, card.loc.y + CARD_PAD).into(),
        (
            (card.size.w - 2 * CARD_PAD).max(1),
            (card.size.h - 2 * CARD_PAD - LABEL_H).max(1),
        )
            .into(),
    )
}

/// The label row of a card.
fn label_area(card: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (
            card.loc.x + CARD_PAD,
            card.loc.y + card.size.h - CARD_PAD - LABEL_H,
        )
            .into(),
        ((card.size.w - 2 * CARD_PAD).max(1), LABEL_H).into(),
    )
}

/// `size` scaled down (never up) to fit `area`, centred in it. Pure.
pub fn fit_centred(
    size: Size<i32, Logical>,
    area: Rectangle<i32, Logical>,
) -> Rectangle<i32, Logical> {
    if size.w <= 0 || size.h <= 0 {
        return area;
    }
    let k = (area.size.w as f64 / size.w as f64)
        .min(area.size.h as f64 / size.h as f64)
        .min(1.0);
    let w = ((size.w as f64 * k).round() as i32).max(1);
    let h = ((size.h as f64 * k).round() as i32).max(1);
    Rectangle::new(
        (
            area.loc.x + (area.size.w - w) / 2,
            area.loc.y + (area.size.h - h) / 2,
        )
            .into(),
        (w, h).into(),
    )
}

fn inset(r: Rectangle<i32, Logical>, by: i32) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (r.loc.x + by, r.loc.y + by).into(),
        ((r.size.w - 2 * by).max(1), (r.size.h - 2 * by).max(1)).into(),
    )
}

// ---------------------------------------------------------------------------
// Per-window record

/// Where a refit puts a snapped window: its location now, the work area of
/// its screen, the half or quarter there, and that screen's name.
type RefitTarget = (
    Point<i32, Logical>,
    Rectangle<i32, Logical>,
    Rectangle<i32, Logical>,
    String,
);

/// A snapped window: the cell it was snapped into, the rectangle it was given
/// there, and the size it had before.
///
/// `rect` is always the cell, the part of the work area the snap owns. Edges,
/// refits, the assist and Chill's room beside the snap go by it. `placed` is
/// where the window is: the cell less the [`SnapGap`]. A Chill resize from an
/// inner edge changes the window, and the record turns the window's new
/// rectangle back into a cell with [`cell_of`], so the gap stays the same
/// through the resize and every refit after it.
#[derive(Clone, Debug, PartialEq)]
pub struct SnapRecord {
    /// The cell: a half or quarter of the work area, or what a Chill resize
    /// made of one.
    pub rect: Rectangle<i32, Logical>,
    /// What the window was given: `rect` less the snap gap ([`placed_rect`]).
    pub placed: Rectangle<i32, Logical>,
    pub edges: Edges,
    /// What a drag away gives back; `None` keeps the snapped size.
    pub restore: Option<Size<i32, Logical>>,
    /// The screen the window was snapped on. A refit keeps the snap there
    /// while that screen exists, whatever its new size or position.
    pub output: Option<String>,
    /// The user resized the snap from an edge that faces the open screen (on
    /// Chill, see [`resize_keeps_snap`]): `rect` is no longer the exact half or
    /// quarter its `edges` name, and holds while it still touches them.
    pub resized: bool,
}

struct SnapCell(RefCell<Option<SnapRecord>>);

fn set_record(window: &Window, record: Option<SnapRecord>) {
    let Some(toplevel) = window.toplevel() else {
        return;
    };
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .insert_if_missing(|| SnapCell(RefCell::new(None)));
        if let Some(cell) = states.data_map.get::<SnapCell>() {
            *cell.0.borrow_mut() = record;
        }
    });
}

/// Give `window` the snap `record` (or none). For a window going back to a
/// screen that returned (`crate::screenreturn`); the next refit fits it.
pub(crate) fn set_snap_record(window: &Window, record: Option<SnapRecord>) {
    set_record(window, record);
}

/// The window's snap record, if it was snapped.
pub fn record(window: &Window) -> Option<SnapRecord> {
    let toplevel = window.toplevel()?;
    with_states(toplevel.wl_surface(), |states| {
        states
            .data_map
            .get::<SnapCell>()
            .and_then(|c| c.0.borrow().clone())
    })
}

/// Whether `window` sits at the origin its snap gave it in `space`. A layout's
/// arrange leaves such a float's tiled states alone: the snap owns them, and
/// shedding them only for `arrange_all` to set them again is two configures,
/// each a relayout for GTK4.
pub fn snapped_at(space: &smithay::desktop::Space<Window>, window: &Window) -> bool {
    record(window).is_some_and(|r| space.element_location(window) == Some(r.placed.loc))
}

/// Whether `window`, whose origin is `loc`, is snapped: what Windows1 lists as
/// the state `snapped`. A maximised or fullscreen window is not.
pub fn is_snapped(window: &Window, loc: Point<i32, Logical>) -> bool {
    record(window).is_some_and(|r| r.placed.loc == loc) && !full_or_max(window)
}

/// Drop the window's record and its tiled states (on the pending state; the
/// next configure carries them). Returns whether there was a record.
fn clear_record(window: &Window) -> bool {
    if record(window).is_none() {
        return false;
    }
    set_record(window, None);
    if let Some(t) = window.toplevel() {
        t.with_pending_state(|st| crate::layout::set_tiled_states(st, false));
    }
    true
}

/// Whether the window is, or was just asked to be, maximised or fullscreen.
/// Such a window is not snapped, nor offered by the assist: its geometry and
/// the bookkeeping to restore it belong to maximise and fullscreen.
pub(crate) fn full_or_max(window: &Window) -> bool {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
    window.toplevel().is_some_and(|t| {
        t.with_pending_state(|st| {
            st.states.contains(XdgState::Maximized) || st.states.contains(XdgState::Fullscreen)
        })
    })
}

/// Whether a snap recorded at `rect` still holds: the window is at its
/// origin, its screen still snaps, and the window floats there. Pure.
pub fn snap_holds(
    at: Option<Point<i32, Logical>>,
    rect: Rectangle<i32, Logical>,
    screen_snaps: bool,
    floats: bool,
) -> bool {
    at == Some(rect.loc) && screen_snaps && floats
}

/// Whether an assist opened over `rect` in the work area `opened_in` still
/// fits a screen whose work area is now `area_now`: the work area is the same,
/// the rect lies in it, and no snapped window (`covers`) or tile has moved into
/// it. Pure.
pub fn assist_fits(
    area_now: Rectangle<i32, Logical>,
    opened_in: Rectangle<i32, Logical>,
    rect: Rectangle<i32, Logical>,
    covers: &[Rectangle<i32, Logical>],
    tiles: &[(WinId, Rectangle<i32, Logical>)],
) -> bool {
    area_now == opened_in && opened_in.contains_rect(rect) && space_free(rect, covers, tiles, None)
}

/// Set exactly the tiled states of `edges` on a pending toplevel state.
fn set_edge_states(state: &mut smithay::wayland::shell::xdg::ToplevelState, edges: Edges) {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
    for (s, on) in [
        (State::TiledLeft, edges.left),
        (State::TiledRight, edges.right),
        (State::TiledTop, edges.top),
        (State::TiledBottom, edges.bottom),
    ] {
        if on {
            state.states.set(s);
        } else {
            state.states.unset(s);
        }
    }
}

// ---------------------------------------------------------------------------
// State

#[derive(Clone, Debug, PartialEq)]
struct Target {
    zone: SnapZone,
    output: String,
    rect: Rectangle<i32, Logical>,
}

/// The zone the pointer waits in before it arms.
#[derive(Clone, Debug)]
struct Candidate {
    target: Target,
    arm: Arm,
    /// When the wait began. A pause that moved too far starts again here.
    since: Instant,
    /// How far the pointer moved since `since`, in logical pixels.
    travel: f64,
}

/// What one step of the arming asks of the compositor.
#[derive(Clone, Debug, Default, PartialEq)]
struct Step {
    /// The armed zone went: shrink the preview away.
    hide: bool,
    /// A zone armed: grow the preview to this rectangle.
    show: Option<Rectangle<i32, Logical>>,
    /// The candidate's wait began: check it again at this time.
    wake: Option<Instant>,
}

/// The preview's animation: from one rectangle and alpha to another.
#[derive(Clone, Copy, Debug)]
struct Anim {
    from: (Rectangle<f64, Logical>, f32),
    to: (Rectangle<f64, Logical>, f32),
    since: Instant,
    ms: u64,
    /// The motion curve, as the config had it when the animation started.
    curve: crate::easing::Curve,
}

impl Anim {
    fn progress(&self, now: Instant) -> f64 {
        let ms = self.ms as f64 * crate::scene::time_scale();
        if ms <= 0.0 {
            return 1.0;
        }
        (now.saturating_duration_since(self.since).as_secs_f64() * 1000.0 / ms).clamp(0.0, 1.0)
    }

    /// The rectangle and alpha at `now`. On the springy curve the motion goes
    /// past the target for a moment: the rectangle follows it, but never to a
    /// negative size, and the alpha stays in `[0, 1]`.
    fn at(&self, now: Instant) -> (Rectangle<f64, Logical>, f32) {
        let t = self.curve.ease(self.progress(now));
        let l = |a: f64, b: f64| a + (b - a) * t;
        let (fr, fa) = self.from;
        let (tr, ta) = self.to;
        let rect = Rectangle::new(
            (l(fr.loc.x, tr.loc.x), l(fr.loc.y, tr.loc.y)).into(),
            (
                l(fr.size.w, tr.size.w).max(0.0),
                l(fr.size.h, tr.size.h).max(0.0),
            )
                .into(),
        );
        (rect, (fa + (ta - fa) * t as f32).clamp(0.0, 1.0))
    }

    fn running(&self, now: Instant) -> bool {
        self.progress(now) < 1.0
    }

    /// After a frame at `now`: whether another frame is needed, and whether the
    /// preview is done and goes. A fade-out that ended after the last frame was
    /// drawn left a faint preview on screen, so it goes and asks for one more
    /// frame, drawn without it. A grown preview stays and needs none.
    fn after_frame(&self, now: Instant) -> (bool, bool) {
        if self.running(now) {
            (true, false)
        } else if self.to.1 <= 0.0 {
            (true, true)
        } else {
            (false, false)
        }
    }
}

/// The snap assist on screen.
pub struct Assist {
    output: String,
    rect: Rectangle<i32, Logical>,
    /// The work area of `output` when the assist opened; any change closes it.
    area: Rectangle<i32, Logical>,
    /// The window whose snap opened it; focus moving away from it dismisses.
    owner: Window,
    workspace: u64,
    hovered: Option<usize>,
    pointer_in: bool,
    since: Instant,
}

struct PendingPlaceholder {
    pid: u32,
    output: String,
    workspace: u64,
    rect: Rectangle<i32, Logical>,
    area: Rectangle<i32, Logical>,
    since: Instant,
}

/// One drawn rounded rectangle's identity across frames.
#[derive(Default)]
pub(crate) struct Slot {
    id: Option<Id>,
    commit: CommitCounter,
    sig: u64,
}

impl Slot {
    fn take(&mut self, sig: u64) -> (Id, CommitCounter) {
        let id = self.id.get_or_insert_with(Id::new).clone();
        if sig != self.sig {
            self.sig = sig;
            self.commit.increment();
        }
        (id, self.commit)
    }
}

/// Everything snapping keeps in the compositor state.
#[derive(Default)]
pub struct SnapState {
    candidate: Option<Candidate>,
    armed: Option<Target>,
    /// The timer that ends the candidate's wait. It only exists while a drag
    /// waits in a band, and goes with the candidate.
    wait_timer: Option<smithay::reexports::calloop::RegistrationToken>,
    last_pos: Point<f64, Logical>,
    preview: Option<Anim>,
    /// The time the last drawn frame sampled the animations at. The redraw
    /// decision uses it, so a frame drawn just before a deadline asks for the
    /// final one.
    sampled: Option<Instant>,
    preview_slot: Slot,
    pub assist: Option<Assist>,
    pending: Option<PendingPlaceholder>,
    /// Panel, search tile, then one per window card.
    slots: Vec<Slot>,
    labels: HashMap<WinId, (String, i32, i32, MemoryRenderBuffer)>,
    search_text: Option<(i32, i32, MemoryRenderBuffer, MemoryRenderBuffer)>,
    /// The theme (dark or not) the cached label and search tile rasters were
    /// drawn in; a theme switch redraws them in the new text colour.
    theme_dark: Option<bool>,
    icons: crate::overlay::TabChromeCache,
    reids: HashMap<Id, Id>,
    /// Buttons whose press the assist took: their releases are swallowed too.
    pub held: std::collections::HashSet<u32>,
    /// A look under the pointer is queued on an idle, see
    /// [`WorkspaceCore::snap_refresh_pointer_soon`].
    pub refresh_pointer: bool,
    /// A Chill snap being resized from an inner edge: its record follows the
    /// window's commits until the resize ends ([`WorkspaceCore::snap_follow_resize`]).
    resizing: Option<Window>,
}

impl SnapState {
    pub fn has_pending_placeholder(&self) -> bool {
        self.pending.is_some()
    }

    /// The pointer of a free move is at `pos` at time `now`. `holds` says the
    /// armed zone is still under it in the wider hold band; `found` is the
    /// zone under it in the plain band, if any. Pure.
    fn step_motion(
        &mut self,
        now: Instant,
        pos: Point<f64, Logical>,
        holds: bool,
        found: Option<(Target, Arm)>,
    ) -> Step {
        let moved = (pos.x - self.last_pos.x).hypot(pos.y - self.last_pos.y);
        self.last_pos = pos;
        if holds && self.armed.is_some() {
            return Step::default();
        }
        let mut step = Step::default();
        let Some((target, arm)) = found else {
            self.candidate = None;
            step.hide = self.armed.take().is_some();
            return step;
        };
        match self.candidate.as_mut() {
            Some(c) if c.target == target && c.arm == arm => {
                c.travel += moved;
                // A pointer that keeps moving along a shared edge has not
                // paused: the pause starts again from here.
                if arm == Arm::Pause && c.travel >= PAUSE_TRAVEL {
                    c.since = now;
                    c.travel = 0.0;
                }
            }
            _ => {
                self.candidate = Some(Candidate {
                    target: target.clone(),
                    arm,
                    since: now,
                    travel: 0.0,
                });
                if arm != Arm::Now {
                    // Something else may have been armed: it goes, this one waits.
                    step.hide = self.armed.take().is_some();
                    step.wake = Some(now + arm.wait());
                }
            }
        }
        step.show = self.arm_if_due(now);
        step
    }

    /// The candidate's wait may have ended at `now`; `found` is the zone under
    /// the last pointer position. Gives the step and when to check again, if
    /// the candidate still waits. Pure.
    fn step_wake(&mut self, now: Instant, found: Option<(Target, Arm)>) -> (Step, Option<Instant>) {
        let Some(c) = self.candidate.as_ref() else {
            return (Step::default(), None);
        };
        if self.armed.as_ref() == Some(&c.target) {
            return (Step::default(), None);
        }
        if found.is_none_or(|(t, a)| t != c.target || a != c.arm) {
            // The screen or its work area changed under a still pointer: the
            // next motion starts a new wait.
            self.candidate = None;
            return (Step::default(), None);
        }
        let due = c.since + c.arm.wait();
        match self.arm_if_due(now) {
            Some(rect) => (
                Step {
                    show: Some(rect),
                    ..Step::default()
                },
                None,
            ),
            None => (Step::default(), Some(due)),
        }
    }

    /// Arm the candidate if its wait is over. Gives its rectangle when it newly armed.
    fn arm_if_due(&mut self, now: Instant) -> Option<Rectangle<i32, Logical>> {
        let c = self.candidate.as_ref()?;
        if self.armed.as_ref() == Some(&c.target)
            || now.saturating_duration_since(c.since) < c.arm.wait()
        {
            return None;
        }
        self.armed = Some(c.target.clone());
        Some(c.target.rect)
    }

    /// The drag ended: drop the candidate and give the armed zone, if any.
    fn step_release(&mut self) -> Option<Target> {
        self.candidate = None;
        self.armed.take()
    }

    fn forget_assist_caches(&mut self) {
        self.labels.clear();
        self.search_text = None;
        self.reids.clear();
        self.slots.clear();
        self.icons = crate::overlay::TabChromeCache::default();
    }
}

// ---------------------------------------------------------------------------
// The move grab's side

impl WorkspaceCore {
    /// The gap snapped windows keep: `layout.edgeMargin` at the screen edges
    /// and `layout.gap` between neighbours while `layout.snapGap` is on (the
    /// default), rounded as the tiled layouts round them, else none. Read from
    /// the config here, not from the layouts' copies, because a refit runs
    /// before the layouts take a changed value.
    fn snap_gap(&self) -> SnapGap {
        let cfg = crate::state::layout_config();
        if !cfg.snap_gap {
            return SnapGap::default();
        }
        SnapGap {
            edge: crate::layout::tiled::even_px(cfg.edge_margin),
            gap: crate::layout::tiled::even_px(cfg.gap),
        }
    }

    /// Whether screen `name` is live and not part of a mirror (a mirror shows
    /// another screen's pixels; a mirror source is shown twice). Snaps and the
    /// assist only happen on such a screen.
    pub(crate) fn snap_screen_ok(&self, name: &str) -> bool {
        self.space.outputs().any(|o| o.name() == name)
            && !self.displays.mirrors.contains_key(name)
            && !self.displays.mirrors.values().any(|src| src == name)
    }

    /// The non-mirror screen under `pos`, with its geometry, unless it is a
    /// mirror source (mirrored screens do not snap).
    fn snap_screen_at(
        &self,
        pos: Point<f64, Logical>,
    ) -> Option<(String, Rectangle<i32, Logical>, f64)> {
        let p = Point::<i32, Logical>::from((pos.x.floor() as i32, pos.y.floor() as i32));
        let output = self.space.outputs().find(|o| {
            !self.displays.mirrors.contains_key(&o.name())
                && self.space.output_geometry(o).is_some_and(|g| g.contains(p))
        })?;
        let name = output.name();
        if !self.snap_screen_ok(&name) {
            return None;
        }
        let geo = self.space.output_geometry(output)?;
        Some((name, geo, output.current_scale().fractional_scale()))
    }

    /// The layout kind screen `output` runs in the active workspace.
    pub(crate) fn screen_kind(&self, output: &str) -> LayoutKind {
        let ws = &self.workspaces[self.active_workspace];
        ws.kinds
            .get(output)
            .copied()
            .unwrap_or_else(|| self.kind_for_output(self.active_workspace, ws.kind, output))
    }

    /// Whether windows on screen `output` snap in the active workspace.
    pub(crate) fn snaps_on(&self, output: &str) -> bool {
        snaps_in(self.screen_kind(output))
    }

    /// The area halves and quarters on screen `output` split: its work area
    /// less a floating dock's band.
    fn snap_area(&self, output: &str) -> Rectangle<i32, Logical> {
        self.work_area_for(output).clear
    }

    /// Whether a system modal is up. It owns all input, so nothing snaps and
    /// the assist closes.
    fn snap_modal_up(&self) -> bool {
        self.modal.as_ref().is_some_and(|s| s.alive())
    }

    /// The screen a snap rectangle lies on: the live, unmirrored screen whose
    /// geometry contains it.
    fn snap_screen_of(&self, rect: Rectangle<i32, Logical>) -> Option<String> {
        self.space
            .outputs()
            .find(|o| {
                self.space
                    .output_geometry(o)
                    .is_some_and(|g| g.contains_rect(rect))
                    && self.snap_screen_ok(&o.name())
            })
            .map(|o| o.name())
    }

    /// Whether `window` floats in the layout of screen `output`. A screen with
    /// no layout yet goes by its kind.
    fn floats_on(&self, window: &Window, output: &str) -> bool {
        match self.workspaces[self.active_workspace].layout(output) {
            Some(layout) => {
                crate::layout::window_state(window).is_some_and(|s| layout.floats(s.id))
            }
            None => matches!(self.screen_kind(output), LayoutKind::Floating),
        }
    }

    /// The window's snap record, while it still holds (see [`snap_holds`]). The
    /// screen is the one the snap rectangle lies on, not the one the window's
    /// centre is on, which can differ until the client commits its new size.
    fn snap_live(&self, window: &Window) -> Option<SnapRecord> {
        let rec = record(window)?;
        let at = self.space.element_location(window);
        if at != Some(rec.placed.loc) || full_or_max(window) {
            return None;
        }
        let out = self.snap_screen_of(rec.rect)?;
        // A screen whose work area changed under the snap (a new resolution, a
        // bar's exclusive zone) no longer holds it where it was snapped.
        // A resolution that grew to the right keeps a left half's edges but makes
        // it narrower than a half: the rect must still be the one its edges give,
        // or, after a resize from an inner edge, still touch those edges.
        let area = self.snap_area(&out);
        if !area.contains_rect(rec.rect)
            || edges_of(rec.rect, area) != rec.edges
            || refit_target(&rec, area) != Some(rec.rect)
        {
            return None;
        }
        snap_holds(
            at,
            rec.placed,
            self.snaps_on(&out),
            self.floats_on(window, &out),
        )
        .then_some(rec)
    }

    /// Whether `window` is a snapped float right now: at its snap, on a screen
    /// that snaps and where it floats.
    pub(crate) fn snap_holds_now(&self, window: &Window) -> bool {
        self.snap_live(window).is_some()
    }

    /// The screen a snap that still holds was made on, while that screen can
    /// hold a snap. Minimise and an inactive workspace's mode change go by it,
    /// not by the window's centre, which a size the client has not committed
    /// yet can put on the next screen.
    pub(crate) fn snap_home_screen(&self, window: &Window) -> Option<String> {
        self.snap_live(window)?
            .output
            .filter(|name| self.snap_screen_ok(name))
    }

    /// `window` stops being a snapped float: it tiles, its screen or workspace
    /// changes mode, it moves to another workspace, or it is resized, maximised
    /// or made fullscreen. Drops its record and tiled states (on the pending
    /// state, for the caller's or the next arrange's configure) and closes the
    /// assist it opened.
    pub(crate) fn snap_forget(&mut self, window: &Window) {
        clear_record(window);
        if self.snap.resizing.as_ref() == Some(window) {
            self.snap.resizing = None;
        }
        if self
            .snap
            .assist
            .as_ref()
            .is_some_and(|a| &a.owner == window)
        {
            self.snap_assist_dismiss();
        }
    }

    /// A window that is a tile now (any layout's): drop its snap record and the
    /// assist it opened, but leave its tiled states, which are the tile's.
    pub(crate) fn snap_forget_tile(&mut self, window: &Window) {
        if record(window).is_none() {
            return;
        }
        set_record(window, None);
        if self
            .snap
            .assist
            .as_ref()
            .is_some_and(|a| &a.owner == window)
        {
            self.snap_assist_dismiss();
        }
    }

    /// [`Self::snap_forget`] for the mapped windows snapped on screen `on`
    /// (its name and geometry), or for every mapped window when `on` is
    /// `None`. A record belongs to `on` when it names that screen, or when it
    /// names no screen that can hold a snap (gone or mirrored) and its
    /// rectangle overlaps `on`'s: a snap whose home is another live screen
    /// keeps its record, so the refit puts it back there. Closes the assist too when it is on `on` or its
    /// window lost its record. For a screen or workspace whose layout is
    /// rebuilt.
    pub(crate) fn snap_forget_all(&mut self, on: Option<(&str, Rectangle<i32, Logical>)>) {
        // The same "home exists" as the refit's: a mirror is gone.
        let live: Vec<String> = self
            .space
            .outputs()
            .map(|o| o.name())
            .filter(|name| self.snap_screen_ok(name))
            .collect();
        let mut owner_cleared = false;
        for window in self.space.elements() {
            let hit = on.is_none_or(|(name, geo)| {
                record(window).is_some_and(|rec| match rec.output.as_deref() {
                    Some(home) if live.iter().any(|n| n == home) => home == name,
                    _ => rec.rect.overlaps(geo),
                })
            });
            if hit {
                clear_record(window);
                owner_cleared |= self
                    .snap
                    .assist
                    .as_ref()
                    .is_some_and(|a| &a.owner == window);
            }
        }
        let assist_hit = self
            .snap
            .assist
            .as_ref()
            .is_some_and(|a| on.is_none_or(|(_, geo)| a.rect.overlaps(geo)));
        if owner_cleared || assist_hit {
            self.snap_assist_dismiss();
        }
    }

    /// Fit every snapped window again after its screen changed: a new
    /// resolution, scale or position, a bar that came, went or moved (a
    /// profile switch), or an unplug that moved the window to another screen.
    /// Each keeps its half or quarter on the screen its centre is on now. A
    /// window whose new screen does not snap, or where it does not float, loses
    /// its snap instead. Fullscreen and maximised windows are left alone; their
    /// own bookkeeping restores them. `arrange_all` runs this before its layouts
    /// arrange, so every caller of it refits. Returns whether a window moved.
    pub(crate) fn snap_refit_all(&mut self) -> bool {
        let snapped: Vec<(Window, SnapRecord)> = self
            .space
            .elements()
            .filter_map(|w| record(w).map(|r| (w.clone(), r)))
            .collect();
        let mut moved = false;
        let mut order: Option<Vec<Window>> = None;
        for (window, rec) in snapped {
            if full_or_max(&window) {
                continue;
            }
            let Some((at, area, want, out)) = self.snap_refit_target(&window, &rec) else {
                self.snap_forget(&window);
                continue;
            };
            let placed = placed_rect(want, area, self.snap_gap());
            if want == rec.rect && placed == rec.placed && at == placed.loc {
                // Another screen took over the gone one's exact place: the snap
                // stays put but now belongs to that screen.
                if rec.output.as_deref() != Some(out.as_str()) {
                    set_record(
                        &window,
                        Some(SnapRecord {
                            output: Some(out),
                            ..rec
                        }),
                    );
                }
                continue;
            }
            order.get_or_insert_with(|| self.space.elements().cloned().collect());
            self.snap_place(&window, want, area, None, false);
            // The same cell with another gap is still the one the user resized.
            if rec.resized && want == rec.rect {
                if let Some(now) = record(&window) {
                    let resized = true;
                    set_record(&window, Some(SnapRecord { resized, ..now }));
                }
            }
            moved = true;
        }
        // `map_element` puts the window it maps on top of the stack, whatever
        // its `activate` says. A refit must not restack: raise every window
        // again, back to front, as they were.
        for window in order.iter().flatten() {
            self.space.raise_element(window, false);
        }
        if moved {
            // This runs inside client dispatches (a bar's commit) and under
            // grabs: refresh the pointer from an idle.
            self.snap_refresh_pointer_soon();
        }
        moved
    }

    /// Whether the refit will put snapped `window` back on the screen it was
    /// snapped on: that screen exists, is not mirrored, snaps and floats the
    /// window, and the window is still at its snap's origin. The same home
    /// case as [`Self::snap_refit_target`], on a screen whose layout kind is
    /// not about to change. `reconcile_window_outputs` leaves such a window
    /// with its home screen.
    pub(crate) fn snap_stays_home(&self, window: &Window) -> bool {
        let Some(home) = record(window).and_then(|rec| rec.output) else {
            return false;
        };
        let Some(at) = self.space.element_location(window) else {
            return false;
        };
        // Only a window no other screen's layout holds: one that another
        // screen still tracks is misfiled, and the reconcile must fix that.
        !self.held_elsewhere(window, &home)
            && self.snap_home_at(window, &home, at)
            && self.floats_on(window, &home)
    }

    /// Whether a layout of a screen other than `output` tracks `window` on the
    /// active workspace.
    pub(crate) fn held_elsewhere(&self, window: &Window, output: &str) -> bool {
        let ws = &self.workspaces[self.active_workspace];
        crate::layout::window_state(window).is_some_and(|st| {
            ws.layouts
                .iter()
                .any(|(name, l)| name.as_str() != output && l.tracks(st.id))
        })
    }

    /// A layout just adopted `window` back onto a screen (a minimised window
    /// restored, a stash reclaimed) and may have moved it: a float is clamped
    /// into the work area. A snapped window that was at
    /// its snap's origin before goes back there, so the refit in the next
    /// arrange finds its snap and fits it to the screen as it is now.
    /// Only when that refit will place it: `output`, the screen that adopted
    /// it, is the one it was snapped on, still snaps, and the window floats
    /// there. Otherwise it stays where the layout put it, on screen, and the
    /// arrange drops its record.
    pub(crate) fn snap_keep_origin(
        &mut self,
        window: &Window,
        output: &str,
        before: Point<i32, Logical>,
    ) {
        let refits = self.snap_home_at(window, output, before) && self.floats_on(window, output);
        if refits && self.space.element_location(window) != Some(before) {
            self.space.map_element(window.clone(), before, false);
        }
    }

    /// Whether `window`, at `at`, is at the origin of a snap made on `output`,
    /// and a refit there would place it: that screen still snaps and the snap's
    /// edges name a zone in its work area, and its layout kind is not about to
    /// change. A minimised snap restores to that screen even when another
    /// screen now covers its old place.
    pub(crate) fn snap_home_at(
        &self,
        window: &Window,
        output: &str,
        at: Point<i32, Logical>,
    ) -> bool {
        // The arrange rebuilds a screen whose layout kind changed, and no snap
        // carries over into the new layout: such a window goes to the screen
        // under it, as any other.
        let ws = &self.workspaces[self.active_workspace];
        let settled = ws.kinds.get(output).is_none_or(|&have| {
            have == self.kind_for_output(self.active_workspace, ws.kind, output)
        });
        settled
            && record(window).is_some_and(|rec| {
                rec.placed.loc == at
                    && rec.output.as_deref() == Some(output)
                    && !full_or_max(window)
                    && self.snap_screen_ok(output)
                    && self.snaps_on(output)
                    && refit_rect(rec.edges, self.snap_area(output)).is_some()
            })
    }

    /// Where a refit puts `window`, snapped as `rec`: its location now, the
    /// work area of its screen, and the half or quarter its edges name there.
    /// Its screen is the one it was snapped on while that one exists, even
    /// after a new size, scale or position. A window moved off its
    /// snap by anything but a screen change is not refitted. When the screen
    /// is gone (an unplug moved the window), it is the screen under the
    /// window's centre by the snapped size, since the committed one can lag
    /// behind, or else under its top-left corner, which a rehome clamps onto
    /// the new screen. `None` when that screen does not snap, the window does
    /// not float there, another screen's layout holds it, or the edges name no
    /// zone.
    fn snap_refit_target(&self, window: &Window, rec: &SnapRecord) -> Option<RefitTarget> {
        let at = self.space.element_location(window)?;
        let home = rec
            .output
            .as_deref()
            .filter(|name| self.snap_screen_ok(name));
        let out = match home {
            Some(name) => (at == rec.placed.loc).then(|| name.to_string())?,
            None => {
                let centre = at + Point::from((rec.placed.size.w / 2, rec.placed.size.h / 2));
                // A mirror shares its source's place: skip it in the search, or
                // it would hide the real screen there.
                let under = |p: Point<i32, Logical>| {
                    self.space
                        .outputs()
                        .find(|o| {
                            self.snap_screen_ok(&o.name())
                                && self.space.output_geometry(o).is_some_and(|g| g.contains(p))
                        })
                        .map(|o| o.name())
                };
                under(centre).or_else(|| under(at))?
            }
        };
        // Never move a window out from under another screen's layout: it would
        // have two owners until the next reconcile, which drops the snap anyway.
        if !(self.snaps_on(&out) && self.floats_on(window, &out))
            || self.held_elsewhere(window, &out)
        {
            return None;
        }
        let area = self.snap_area(&out);
        let want = refit_target(rec, area)?;
        Some((at, area, want, out))
    }

    /// The zone under `pos`, with the bands widened by `factor`. None anywhere
    /// while `layout.edgeSnap` is off.
    fn snap_target_at(&self, pos: Point<f64, Logical>, factor: f64) -> Option<(Target, Arm)> {
        if !crate::state::layout_config().edge_snap {
            return None;
        }
        let (name, geo, scale) = self.snap_screen_at(pos)?;
        if !self.snaps_on(&name) {
            return None;
        }
        let others: Vec<Rectangle<i32, Logical>> = self
            .space
            .outputs()
            .filter(|o| o.name() != name && !self.displays.mirrors.contains_key(&o.name()))
            .filter_map(|o| self.space.output_geometry(o))
            .collect();
        let (zone, arm) = zone_at(pos, geo, &others, scale, factor)?;
        let rect = zone_rect(zone, self.work_area_for(&name));
        Some((
            Target {
                zone,
                output: name,
                rect,
            },
            arm,
        ))
    }

    /// A free move moved the pointer to `pos`. Arms, keeps or drops a zone and
    /// starts the preview's animations. Runs inside the pointer grab: it never
    /// touches the pointer.
    pub fn snap_motion(&mut self, window: &Window, pos: Point<f64, Logical>) {
        // A fullscreen window dragged with Super does not snap.
        let snappable = !full_or_max(window) && !self.snap_modal_up();
        // An armed zone holds over a wider band.
        let holds = snappable
            && self.snap.armed.as_ref().is_some_and(|armed| {
                self.snap_target_at(pos, HOLD_FACTOR)
                    .is_some_and(|(t, _)| &t == armed)
            });
        let found = if snappable && !holds {
            self.snap_target_at(pos, 1.0)
        } else {
            None
        };
        let step = self.snap.step_motion(Instant::now(), pos, holds, found);
        // The timer only lives while a candidate waits.
        if self
            .snap
            .candidate
            .as_ref()
            .is_none_or(|c| c.arm == Arm::Now)
        {
            self.snap_stop_wait();
        }
        if let Some(at) = step.wake {
            self.snap_wait_until(at);
        }
        self.snap_apply(step);
    }

    /// Show or hide the preview as `step` says.
    fn snap_apply(&mut self, step: Step) {
        let pos = self.snap.last_pos;
        if step.hide {
            self.snap_preview_away(pos);
        }
        if let Some(rect) = step.show {
            self.snap_preview_to(rect, pos);
        }
    }

    /// (Re)start the wait timer for the candidate, to fire at `at`.
    fn snap_wait_until(&mut self, at: Instant) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        self.snap_stop_wait();
        let timer = Timer::from_deadline(at);
        let token =
            self.loop_handle
                .insert_source(timer, |_, _, data| match data.state.snap_wait_over() {
                    Some(next) => TimeoutAction::ToInstant(next),
                    None => {
                        data.state.snap.wait_timer = None;
                        TimeoutAction::Drop
                    }
                });
        self.snap.wait_timer = token.ok();
    }

    fn snap_stop_wait(&mut self) {
        if let Some(token) = self.snap.wait_timer.take() {
            self.loop_handle.remove(token);
        }
    }

    /// The candidate's wait timer fired: arm it if the pointer is still there
    /// and the wait is over. Gives when to check again.
    fn snap_wait_over(&mut self) -> Option<Instant> {
        if !self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) || self.snap_modal_up() {
            self.snap.candidate = None;
            return None;
        }
        self.snap.candidate.as_ref()?;
        let found = self.snap_target_at(self.snap.last_pos, 1.0);
        let (step, next) = self.snap.step_wake(Instant::now(), found);
        self.snap_apply(step);
        next
    }

    /// A zone armed: grow the preview from where it is (or from the pointer)
    /// to `rect`.
    fn snap_preview_to(&mut self, rect: Rectangle<i32, Logical>, pos: Point<f64, Logical>) {
        let now = Instant::now();
        let to = (inset(rect, PREVIEW_INSET).to_f64(), 1.0);
        let from = match self.snap.preview {
            Some(a) => a.at(now),
            None => (seed_at(pos), 0.0),
        };
        let ms = if self.reduced_animations {
            0
        } else {
            PREVIEW_MS
        };
        self.snap.preview = Some(Anim {
            from,
            to,
            since: now,
            ms,
            curve: crate::scene::curve(),
        });
        self.queue_redraw();
    }

    /// The armed zone went: shrink the preview back to the pointer.
    fn snap_preview_away(&mut self, pos: Point<f64, Logical>) {
        let now = Instant::now();
        let Some(a) = self.snap.preview else {
            return;
        };
        if self.reduced_animations {
            self.snap.preview = None;
        } else {
            self.snap.preview = Some(Anim {
                from: a.at(now),
                to: (seed_at(pos), 0.0),
                since: now,
                ms: PREVIEW_MS,
                curve: crate::scene::curve(),
            });
        }
        self.queue_redraw();
    }

    /// A free move ended. `released` is a real button release (a cancel never
    /// snaps); `start` is where the window was when the move began. The snap
    /// itself runs from an idle: this is called inside the pointer dispatch.
    /// `restore_size` is the size the move's start asked the window for (an
    /// unsnap or an unmaximise): a snap made before the client commits it
    /// records that as its restore size, not the old size.
    ///
    /// Returns whether a snap is coming. The drop is then the snap's: the
    /// caller does not also make room around the window.
    pub fn snap_grab_end(
        &mut self,
        window: &Window,
        released: bool,
        start: Point<i32, Logical>,
        restore_size: Option<Size<i32, Logical>>,
    ) -> bool {
        let armed = self.snap.step_release();
        self.snap_stop_wait();
        // The preview fades where it is; the window glides into the rectangle.
        if let Some(a) = self.snap.preview {
            let now = Instant::now();
            let (rect, alpha) = a.at(now);
            self.snap.preview = (!self.reduced_animations && alpha > 0.0).then_some(Anim {
                from: (rect, alpha),
                to: (rect, 0.0),
                since: now,
                ms: PREVIEW_MS / 2,
                ..a
            });
            self.queue_redraw();
        }
        let Some(target) = armed.filter(|_| released && !self.snap_modal_up()) else {
            return false;
        };
        let restore = Rectangle::new(
            start,
            restore_size.unwrap_or_else(|| window.geometry().size),
        );
        let w = window.clone();
        let _ = self.loop_handle.insert_idle(move |data| {
            if !data.state.snap_drop(&w, target, restore) {
                // No snap after all: the drop makes room as any other does. The
                // grab is gone, so it runs now; a queued idle would wait for
                // the next event.
                data.state
                    .make_room_around(&w, crate::layout::Settled::Dropped);
            }
        });
        true
    }

    pub(crate) fn snap_focused(&mut self, zone: SnapZone) -> bool {
        self.focused_window()
            .is_some_and(|window| self.snap_to_zone(&window, zone))
    }

    pub(crate) fn snap_to_zone(&mut self, window: &Window, zone: SnapZone) -> bool {
        let Some(loc) = self.space.element_location(window) else {
            return false;
        };
        let restore = Rectangle::new(loc, window.geometry().size);
        // A float may hang over an edge, so the screen that owns it counts.
        let output = self.layout_output_for_window(window);
        if !self.snap_screen_ok(&output) {
            return false;
        }
        let rect = zone_rect(zone, self.work_area_for(&output));
        self.cancel_pointer_grab();
        if self.snap_drop(window, Target { zone, output, rect }, restore) {
            self.queue_redraw();
            return true;
        }
        false
    }

    /// Snap `window` as the drop on `target` asked. Returns whether it did;
    /// the caller lets the layout make room for a drop that did not snap.
    fn snap_drop(
        &mut self,
        window: &Window,
        target: Target,
        restore: Rectangle<i32, Logical>,
    ) -> bool {
        // Anything may have changed since the release: a modal opened, the
        // screen went or joined a mirror, its mode changed, the window went
        // fullscreen.
        if !window.alive()
            || !self.space.elements().any(|w| w == window)
            || self.snap_modal_up()
            || !self.snap_screen_ok(&target.output)
            || !self.snaps_on(&target.output)
            || full_or_max(window)
        {
            return false;
        }
        let Some(id) = crate::layout::window_state(window).map(|s| s.id) else {
            return false;
        };
        // The user put it here, so a screen that comes back does not take it.
        self.forget_away(window);
        // The target screen's layout must own the window as a float, or a later
        // arrange files it back by its old centre (a float another screen's Mixed
        // layout still holds) or tiles it (a float from a Floating screen, which
        // tracks nothing, that a Mixed screen never adopted).
        let idx = self.active_workspace;
        let floats_there = self.workspaces[idx]
            .layout(&target.output)
            .is_some_and(|l| l.tracks(id) && l.floats(id));
        crate::usage::count("snap");
        if !floats_there {
            // Chill tracks no window either: its group is whatever is on the
            // screen and not snapped, so the snap below is all it needs. Adopting
            // would place the window in the group first and move everyone twice.
            let kind = self.screen_kind(&target.output);
            // The snap below gives it its size.
            let held = crate::layout::Held {
                drawn: window.geometry().size,
                sized: false,
                old_picture: false,
            };
            if matches!(kind, LayoutKind::Floating | LayoutKind::Chill) {
                let held_elsewhere = self.workspaces[idx].layouts.values().any(|l| l.tracks(id));
                if held_elsewhere && kind == LayoutKind::Chill {
                    // Chill's adopt would place it in the group first. It only
                    // has to leave the layout that holds it, and the reconcile
                    // must not file it back by its old centre.
                    self.forget_window_everywhere(window);
                    self.reconcile_exempt.insert(id, held);
                } else if held_elsewhere {
                    self.hand_window_to_output(window, &target.output);
                }
            } else {
                self.forget_window_everywhere(window);
                let w = window.clone();
                self.with_layout_on(&target.output, |layout, space, area| {
                    layout.adopt(space, area, w, true)
                });
                self.reconcile_exempt.insert(id, held);
            }
        }
        // A Chill group on another screen that held the window closes the gap
        // it left, as after any drop there (`make_room_around`).
        for (_, layout) in self.workspaces[idx]
            .layouts
            .iter_mut()
            .filter(|(name, _)| **name != target.output)
        {
            layout.release(id);
        }
        let work = self.work_area_for(&target.output);
        if target.zone == SnapZone::Maximize {
            let restore = self.place_after_drop(window, restore, &target.output);
            let max = self.maximize_area_for(&target.output);
            self.snap_maximize(window, max, restore);
            return true;
        }
        let area = work.clear;
        let rect = target_rect(target.zone, area);
        self.snap_window(window, rect, area, Some(restore.size));
        self.arrange_all();
        self.snap_window(window, rect, area, Some(restore.size));
        self.refresh_windows_snapshot();
        if assists_in(self.screen_kind(&target.output)) {
            self.snap_open_assist(window, &target.output);
        } else {
            self.snap_assist_dismiss();
        }
        true
    }

    /// The top edge: the ordinary in-place maximise, remembering the size and
    /// place the window had before the drag.
    fn snap_maximize(
        &mut self,
        window: &Window,
        area: Rectangle<i32, Logical>,
        restore: Rectangle<i32, Logical>,
    ) {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
        self.snap_forget(window);
        if crate::layout::premaximize_geometry(window).is_none() {
            crate::layout::set_premaximize_geometry(window, Some(restore));
        }
        self.cancel_pending_centre(window);
        if let Some(t) = window.toplevel() {
            t.with_pending_state(|st| {
                st.states.set(XdgState::Maximized);
                st.size = Some(area.size);
            });
            t.send_pending_configure();
        }
        self.space
            .map_element(window.clone(), area.loc, self.leads(window));
        self.update_preferred_scale_of(window);
        self.hold_on_screen(window, area.size);
        self.arrange_all();
        self.queue_redraw();
        self.refresh_windows_snapshot();
    }

    /// Until the client commits `size` its old one may put its centre on
    /// another screen; the snap decided where it lives.
    pub(crate) fn hold_on_screen(&mut self, window: &Window, size: Size<i32, Logical>) {
        // A hidden one can have drawn without its box being updated.
        crate::layout::chill::on_commit(window);
        let drawn = window.geometry().size;
        if let Some(id) = crate::layout::window_state(window).map(|s| s.id) {
            if drawn != size {
                let held = crate::layout::Held {
                    drawn,
                    sized: true,
                    old_picture: false,
                };
                self.reconcile_exempt.insert(id, held);
            } else {
                // No commit will change the size, so an older entry would never end.
                self.reconcile_exempt.remove(&id);
            }
        }
    }

    /// Put `window` into `rect` (a half or quarter of `area`), less the snap
    /// gap, with the tiled states of the edges `rect` shares with the area's
    /// border.
    pub(crate) fn snap_window(
        &mut self,
        window: &Window,
        rect: Rectangle<i32, Logical>,
        area: Rectangle<i32, Logical>,
        restore: Option<Size<i32, Logical>>,
    ) {
        self.snap_place(window, rect, area, restore, true);
    }

    /// [`Self::snap_window`], activating the window only when `raise` is set.
    /// Either way the window ends on top of the stack; a refit after a screen
    /// change puts the stack back itself.
    fn snap_place(
        &mut self,
        window: &Window,
        rect: Rectangle<i32, Logical>,
        area: Rectangle<i32, Logical>,
        restore: Option<Size<i32, Logical>>,
        raise: bool,
    ) {
        use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
        let edges = edges_of(rect, area);
        let placed = placed_rect(rect, area, self.snap_gap());
        // A window snapped again keeps the size from before its first snap.
        let restore = record(window).and_then(|r| r.restore).or(restore);
        let output = self.snap_screen_of(rect);
        set_record(
            window,
            Some(SnapRecord {
                rect,
                placed,
                edges,
                restore,
                output,
                resized: false,
            }),
        );
        crate::layout::set_premaximize_geometry(window, None);
        self.cancel_pending_centre(window);
        if let Some(t) = window.toplevel() {
            t.with_pending_state(|st| {
                st.states.unset(XdgState::Maximized);
                st.states.unset(XdgState::Fullscreen);
                set_edge_states(st, edges);
                st.size = Some(placed.size);
            });
            t.send_pending_configure();
        }
        let activate = raise && self.leads(window);
        self.space.map_element(window.clone(), placed.loc, activate);
        self.update_preferred_scale_of(window);
        self.hold_on_screen(window, placed.size);
        self.queue_redraw();
    }

    /// `start_window_move` is dragging a snapped window away: give back the
    /// size it had before, under the pointer at the same relative spot. Returns
    /// the new location and the size it asked for, or `None` when the window
    /// was not snapped. A record
    /// that no longer holds (the window tiles now, or moved) is dropped and
    /// gives nothing back, so a tile drag never resizes the tile.
    pub(crate) fn snap_unsnap_for_drag(
        &mut self,
        window: &Window,
        pointer: Point<f64, Logical>,
    ) -> Option<(Point<i32, Logical>, Size<i32, Logical>)> {
        let live = self.snap_live(window);
        record(window)?;
        set_record(window, None);
        // A Chill group beside the snap gets its space back once the drag ends,
        // wherever the window is dropped.
        crate::layout::chill::snaps_changed();
        let rec = live?;
        let at = rec.placed.loc;
        let cur = Rectangle::new(at, window.geometry().size);
        let size = rec.restore.unwrap_or(cur.size);
        let frac = |along: f64, from: i32, span: i32| {
            if span > 0 {
                ((along - from as f64) / span as f64).clamp(0.0, 1.0)
            } else {
                0.5
            }
        };
        let fx = frac(pointer.x, cur.loc.x, cur.size.w);
        let fy = frac(pointer.y, cur.loc.y, cur.size.h);
        let loc = Point::<i32, Logical>::from((
            (pointer.x - fx * size.w as f64).round() as i32,
            (pointer.y - fy * size.h as f64).round() as i32,
        ));
        if let Some(t) = window.toplevel() {
            t.with_pending_state(|st| {
                crate::layout::set_tiled_states(st, false);
                st.size = Some(size);
            });
            t.send_pending_configure();
        }
        self.space
            .map_element(window.clone(), loc, self.leads(window));
        if self
            .snap
            .assist
            .as_ref()
            .is_some_and(|a| &a.owner == window)
        {
            self.snap_assist_dismiss();
        }
        Some((loc, size))
    }

    /// A user resize of `window` that drags its `resize` edges starts. On a
    /// Chill screen a snap whose resize keeps it ([`resize_keeps_snap`]) stays,
    /// and its record follows the window until the resize ends. Every other
    /// snap ends here, and the window rejoins the layout as any other float
    /// (Chill's group takes it in when the resize ends).
    pub(crate) fn snap_resize_start(&mut self, window: &Window, resize: Edges) {
        let keep = self.snap_live(window).filter(|rec| {
            let chill = self
                .snap_screen_of(rec.rect)
                .is_some_and(|o| self.screen_kind(&o) == LayoutKind::Chill);
            chill && resize_keeps_snap(rec.edges, resize)
        });
        match keep {
            Some(rec) => {
                set_record(
                    window,
                    Some(SnapRecord {
                        resized: true,
                        ..rec
                    }),
                );
                self.snap.resizing = Some(window.clone());
            }
            None => self.snap_forget(window),
        }
    }

    /// A commit of `surface` while a Chill snap is being resized: the record
    /// takes the window's place and size (a resize from the left or top moves
    /// it). When `finished` (the resize's last commit), the group beside it
    /// re-centres in the space that is left. Cheap when nothing is resized.
    pub(crate) fn snap_follow_resize(&mut self, surface: &WlSurface, finished: bool) {
        let Some(window) = self.snap.resizing.clone() else {
            return;
        };
        if !window.alive() {
            self.snap.resizing = None;
            return;
        }
        if !window.toplevel().is_some_and(|t| t.wl_surface() == surface) {
            return;
        }
        // Something else can have ended it before its last commit.
        let ended = !finished && !crate::grabs::resize_grab::goes_on(&window);
        if finished || ended {
            self.snap.resizing = None;
        }
        if ended {
            return;
        }
        let (Some(mut rec), Some(loc)) = (record(&window), self.space.element_location(&window))
        else {
            self.snap.resizing = None;
            return;
        };
        // The window keeps the snap gap inside its cell, so the cell is the
        // window's rectangle grown by that gap again. A window too small for
        // the gap got its whole cell (see `placed_rect`).
        let placed = Rectangle::new(loc, window.geometry().size);
        if placed != rec.placed {
            let g = self.snap_gap();
            let cell = cell_of(placed, rec.edges, g);
            let area = self.snap_screen_of(cell).map(|o| self.snap_area(&o));
            rec.rect = match area {
                Some(area) if placed_rect(cell, area, g) == placed => cell,
                _ => placed,
            };
            rec.placed = placed;
            set_record(&window, Some(rec));
        }
        if finished {
            crate::layout::chill::snaps_changed();
        }
    }

    /// For `arrange_all`'s sweep of floating windows: a window whose snap still
    /// holds keeps its tiled states (sent again, a no-op when unchanged) and is
    /// skipped by the shed. Any other record is dropped.
    pub(crate) fn snap_keep_states(&mut self, window: &Window) -> bool {
        if record(window).is_none() {
            return false;
        }
        // The refit at the start of `arrange_all` already placed every snap a
        // screen change moved, so a record that does not hold here is stale.
        let Some(rec) = self.snap_live(window) else {
            self.snap_forget(window);
            return false;
        };
        if let Some(t) = window.toplevel() {
            t.with_pending_state(|st| set_edge_states(st, rec.edges));
            t.send_pending_configure();
        }
        true
    }

    /// What the windows whose snap holds inside `area` cover (see
    /// [`snap_covers`]), leaving out `except`.
    fn snapped_covers_on(
        &self,
        area: Rectangle<i32, Logical>,
        except: Option<&Window>,
    ) -> Vec<Rectangle<i32, Logical>> {
        let snapped: Vec<_> = self
            .space
            .elements()
            .filter(|w| w.alive() && Some(*w) != except)
            .filter_map(|w| self.snap_live(w).map(|r| (r.rect, min_size_of(w))))
            .collect();
        snap_covers(area, snapped)
    }
    // -----------------------------------------------------------------------
    // The assist

    /// Show the assist in what the snapped windows on `output` leave over,
    /// if anything.
    fn snap_open_assist(&mut self, owner: &Window, output: &str) {
        if !assists_in(self.screen_kind(output)) {
            self.snap_assist_dismiss();
            return;
        }
        let area = self.snap_area(output);
        let mut taken = self.snapped_covers_on(area, None);
        if taken.is_empty() {
            self.snap_assist_dismiss();
            return;
        }
        // The tiled zone of a mixed screen is taken too: the assist never
        // covers tiles.
        if let Some(layout) = self.workspaces[self.active_workspace].layout(output) {
            taken.extend(layout.tiles().into_iter().map(|(_, r)| r));
        }
        let Some(rect) = leftover(area, &taken) else {
            self.snap_assist_dismiss();
            return;
        };
        let workspace = self.workspaces[self.active_workspace].stable_id;
        let fresh = self.snap.assist.is_none();
        self.snap.assist = Some(Assist {
            output: output.to_string(),
            rect,
            area,
            owner: owner.clone(),
            workspace,
            hovered: None,
            pointer_in: false,
            since: if fresh {
                Instant::now()
            } else {
                self.snap
                    .assist
                    .as_ref()
                    .map(|a| a.since)
                    .unwrap_or_else(Instant::now)
            },
        });
        self.snap.slots.truncate(2);
        self.snap_refresh_pointer_soon();
        self.queue_redraw();
        if let Some((grid, windows)) = self.assist_layout() {
            let cards: Vec<(i32, i32, i32, i32)> = grid
                .cards
                .iter()
                .map(|c| (c.loc.x, c.loc.y, c.size.w, c.size.h))
                .collect();
            tracing::info!(
                output,
                ?rect,
                windows = windows.len(),
                ?cards,
                "snap: assist opened"
            );
        }
    }

    /// Whether the assist is still meaningful: its window is alive and its snap
    /// holds, the workspace is the one it opened on, its screen is live,
    /// unmirrored and still snaps with the same work area, its space is still
    /// free of snapped windows and tiles, and no overview or modal is up.
    fn assist_live(&self) -> bool {
        let Some(a) = self.snap.assist.as_ref() else {
            return false;
        };
        if !a.owner.alive()
            || !self.space.elements().any(|w| w == &a.owner)
            || self.workspaces[self.active_workspace].stable_id != a.workspace
            || self.overview_render_active()
            || self.snap_modal_up()
            || !self.snap_screen_ok(&a.output)
            || !self.snaps_on(&a.output)
            || self.snap_live(&a.owner).is_none()
        {
            return false;
        }
        let tiles = self.workspaces[self.active_workspace]
            .layout(&a.output)
            .map(|l| l.tiles())
            .unwrap_or_default();
        let covers = self.snapped_covers_on(a.area, None);
        assist_fits(self.snap_area(&a.output), a.area, a.rect, &covers, &tiles)
    }

    /// The assist's rectangle while it is up (for pointer focus, which it blocks).
    pub fn snap_assist_rect(&self) -> Option<Rectangle<i32, Logical>> {
        if !self.assist_live() {
            return None;
        }
        self.snap.assist.as_ref().map(|a| a.rect)
    }

    pub fn snap_assist_dismiss(&mut self) {
        if self.snap.assist.take().is_some() {
            self.snap.forget_assist_caches();
            self.snap_refresh_pointer_soon();
            self.queue_redraw();
        }
    }

    /// The assist opened or closed, or a window drew another size, under a pointer that
    /// may not move: refresh pointer focus from an idle, outside any input dispatch or grab callback
    /// (this runs from both). A grab still in flight refreshes when it ends.
    pub(crate) fn snap_refresh_pointer_soon(&mut self) {
        if std::mem::replace(&mut self.snap.refresh_pointer, true) {
            return;
        }
        self.loop_handle.insert_idle(|data| {
            data.state.snap.refresh_pointer = false;
            if data
                .state
                .seat
                .get_pointer()
                .is_some_and(|p| p.is_grabbed())
            {
                data.state.needs_pointer_refresh = true;
            } else {
                data.state.needs_pointer_refresh = false;
                data.state.refresh_pointer_focus();
            }
        });
    }

    /// The windows the assist offers, from the top [`LOOKED_AT`] of the stack: the other
    /// floating toplevels on its screen that are not dialogs, not snapped, and
    /// not maximised or fullscreen.
    fn assist_windows(&self) -> Vec<Window> {
        let Some(a) = self.snap.assist.as_ref() else {
            return Vec::new();
        };
        let layout = self.workspaces[self.active_workspace].layout(&a.output);
        self.space
            .elements()
            .rev()
            // This runs for each frame and motion, and finding a window's place
            // goes through the whole stack.
            .take(LOOKED_AT)
            .filter(|w| *w != &a.owner && w.alive())
            .filter(|w| w.toplevel().is_some_and(|t| t.parent().is_none()))
            .filter(|w| self.output_name_for_window(w) == a.output)
            .filter(|w| self.snap_live(w).is_none() && !full_or_max(w))
            .filter(|w| {
                let id = crate::layout::window_state(w).map(|s| s.id);
                match (layout, id) {
                    (Some(l), Some(id)) => l.floats(id),
                    _ => true,
                }
            })
            .cloned()
            .collect()
    }

    /// The assist's layout this frame: the grid and the windows on its cards.
    fn assist_layout(&self) -> Option<(Grid, Vec<Window>)> {
        let a = self.snap.assist.as_ref()?;
        let mut windows = self.assist_windows();
        windows.truncate(MAX_OFFERED);
        let grid = assist_grid(a.rect, windows.len());
        windows.truncate(grid.windows);
        Some((grid, windows))
    }

    /// Escape while the assist is up: dismiss it. Returns whether it was up.
    pub fn snap_assist_escape(&mut self) -> bool {
        let live = self.assist_live();
        self.snap_assist_dismiss();
        live
    }

    /// Keyboard focus moved to `focused`: anything but the window that opened
    /// the assist dismisses it.
    pub fn snap_focus_changed(&mut self, focused: Option<&WlSurface>) {
        let Some(a) = self.snap.assist.as_ref() else {
            return;
        };
        let owner = a.owner.toplevel().map(|t| t.wl_surface().clone());
        if focused.is_none() || focused != owner.as_ref() {
            self.snap_assist_dismiss();
        }
    }

    /// Pointer motion while the assist may be up: track the card under it.
    pub fn snap_assist_motion(&mut self, pos: Point<f64, Logical>) {
        if self.snap.assist.is_none() {
            return;
        }
        if !self.assist_live() {
            self.snap_assist_dismiss();
            return;
        }
        let inside = self
            .snap
            .assist
            .as_ref()
            .is_some_and(|a| a.rect.to_f64().contains(pos));
        let hovered = if inside {
            self.assist_layout()
                .and_then(|(g, _)| g.cards.iter().position(|c| c.to_f64().contains(pos)))
        } else {
            None
        };
        let entered = self
            .snap
            .assist
            .as_ref()
            .is_some_and(|a| inside && !a.pointer_in);
        if let Some(a) = self.snap.assist.as_mut() {
            a.pointer_in = inside;
            if a.hovered != hovered {
                a.hovered = hovered;
                self.queue_redraw();
            }
        }
        if entered {
            // No client has the pointer here: show the plain arrow.
            self.cursor_status = CursorImageStatus::default_named();
            self.screencopy_cursor_image_changed();
        }
    }

    /// A pointer button while the assist may be up. A press inside it is the
    /// assist's (a card picks, the rest does nothing) and goes into `held`,
    /// whose release the input path swallows first; a press outside dismisses
    /// it and goes on. Returns whether the event was consumed. Called from the
    /// input path, outside any grab.
    pub fn snap_assist_button(
        &mut self,
        pos: Point<f64, Logical>,
        button: u32,
        pressed: bool,
    ) -> bool {
        const BTN_LEFT: u32 = 0x110;
        if !pressed {
            return false;
        }
        // A new press of a held button: its release went elsewhere (a modal or
        // a frozen screen took it), so stop waiting for it.
        self.snap.held.remove(&button);
        if self.snap.assist.is_none() {
            return false;
        }
        if !self.assist_live() {
            self.snap_assist_dismiss();
            return false;
        }
        let Some(rect) = self.snap.assist.as_ref().map(|a| a.rect) else {
            return false;
        };
        if !rect.to_f64().contains(pos) {
            self.snap_assist_dismiss();
            return false;
        }
        self.dismiss_popup_grab();
        self.snap.held.insert(button);
        if button != BTN_LEFT {
            return true;
        }
        let Some((grid, windows)) = self.assist_layout() else {
            return true;
        };
        let Some(i) = grid.cards.iter().position(|c| c.to_f64().contains(pos)) else {
            return true;
        };
        let Some(a) = self.snap.assist.as_ref() else {
            return true;
        };
        let (output, rect, area) = (a.output.clone(), a.rect, a.area);
        match windows.get(i) {
            Some(window) => {
                let window = window.clone();
                let restore = window.geometry().size;
                self.forget_away(&window);
                self.snap_window(&window, rect, area, Some(restore));
                self.arrange_all();
                self.snap_window(&window, rect, area, Some(restore));
                // The next free space, if any, opens for the window just placed,
                // before the focus moves to it (which would dismiss it).
                self.snap_open_assist(&window, &output);
                if let Some(id) = crate::layout::window_state(&window).map(|s| s.id as u32) {
                    self.focus_window_by_id(id);
                }
                self.refresh_windows_snapshot();
            }
            None => {
                // The search tile: the "New window" placeholder opens in the space.
                self.snap_assist_dismiss();
                if let Some(pid) = self.spawn_placeholder(None) {
                    let workspace = self.workspaces[self.active_workspace].stable_id;
                    self.snap.pending = Some(PendingPlaceholder {
                        pid,
                        output,
                        workspace,
                        rect,
                        area,
                        since: Instant::now(),
                    });
                }
            }
        }
        true
    }

    /// The screen a new toplevel from the placeholder the search tile opened
    /// goes to: the one the tile was on, even if the pointer has moved to
    /// another screen since. `None` for every other window, which
    /// keeps the usual new-window target.
    pub(crate) fn snap_placeholder_output(&self, window: &Window) -> Option<String> {
        let p = self.snap.pending.as_ref()?;
        if p.since.elapsed() > PLACEHOLDER_WAIT
            || self.workspaces[self.active_workspace].stable_id != p.workspace
            || !self.snap_screen_ok(&p.output)
        {
            return None;
        }
        let dh = &self.display_handle;
        let pid = window
            .toplevel()
            .and_then(|t| dh.get_client(t.wl_surface().id()).ok())
            .and_then(|c| c.get_credentials(dh).ok())
            .map(|c| c.pid as u32)?;
        (pid == p.pid).then(|| p.output.clone())
    }

    /// A toplevel just mapped: if it is the placeholder the search tile opened,
    /// snap it into the space it was opened for.
    pub fn try_place_snap_placeholder(&mut self, window: &Window) {
        let Some(p) = self.snap.pending.as_ref() else {
            return;
        };
        if p.since.elapsed() > PLACEHOLDER_WAIT {
            self.snap.pending = None;
            return;
        }
        if !window.alive()
            || !self.space.elements().any(|w| w == window)
            || crate::layout::app_id_of(window).as_deref() != Some(PLACEHOLDER_APP_ID)
        {
            return;
        }
        let dh = self.display_handle.clone();
        let pid = window
            .toplevel()
            .and_then(|t| dh.get_client(t.wl_surface().id()).ok())
            .and_then(|c| c.get_credentials(&dh).ok())
            .map(|c| c.pid as u32);
        if pid != Some(p.pid) {
            return;
        }
        let Some(p) = self.snap.pending.take() else {
            return;
        };
        // The space must still be free: same workspace, same screen size, the
        // screen still snaps and is not mirrored, and nothing snapped or tiled
        // into it since.
        let out = self.output_name_for_window(window);
        let still_free = self.workspaces[self.active_workspace].stable_id == p.workspace
            && out == p.output
            && !self.snap_modal_up()
            && self.snap_screen_ok(&out)
            && self.snaps_on(&out)
            && self.snap_area(&out) == p.area
            && space_free(
                p.rect,
                &self.snapped_covers_on(p.area, Some(window)),
                &self.workspaces[self.active_workspace]
                    .layout(&out)
                    .map(|l| l.tiles())
                    .unwrap_or_default(),
                crate::layout::window_state(window).map(|s| s.id),
            );
        if !still_free {
            return;
        }
        // It floats wherever its layout put it, then takes the space.
        let floats = self.workspaces[self.active_workspace]
            .layout(&out)
            .zip(crate::layout::window_state(window))
            .is_none_or(|(l, s)| l.floats(s.id));
        if !floats {
            let w = window.clone();
            self.with_layout_on(&out, |layout, space, area| {
                layout.toggle_float(space, area, &w)
            });
            // A layout that cannot float it (a lone tile kept tiled) gets no snap.
            if !self.floats_on(window, &out) {
                return;
            }
        }
        self.snap_window(window, p.rect, p.area, None);
        self.arrange_all();
        self.snap_window(window, p.rect, p.area, None);
        self.refresh_windows_snapshot();
    }

    /// The placeholder `old` hands its place to `new`: a snapped placeholder
    /// hands over its snap as well.
    ///
    /// Runs after the layout's `replace_window`, which has already moved the
    /// float from `old` to `new`: `old` is checked for its record and place,
    /// and `new` for being the screen's float.
    pub fn snap_inherit(&mut self, old: &Window, new: &Window) {
        let Some(rec) = record(old) else {
            return;
        };
        set_record(old, None);
        if self.space.element_location(old) != Some(rec.placed.loc)
            || full_or_max(old)
            || full_or_max(new)
        {
            return;
        }
        let Some(out) = self.snap_screen_of(rec.rect) else {
            return;
        };
        let area = self.snap_area(&out);
        if !self.snaps_on(&out) || !self.floats_on(new, &out) || !area.contains_rect(rec.rect) {
            return;
        }
        self.snap_window(new, rec.rect, area, None);
    }

    /// Whether a snap animation still needs frames, judged at the time the
    /// last frame sampled them. A fade-out that finished after its last frame
    /// was drawn (at a faint, not a zero alpha) ends here and asks for one more
    /// frame, which draws without it.
    pub fn snap_anim_active(&mut self) -> bool {
        let now = self.snap.sampled.take().unwrap_or_else(Instant::now);
        let flash = self.flash_running();
        if let Some(a) = self.snap.preview {
            let (more, done) = a.after_frame(now);
            if done {
                self.snap.preview = None;
            }
            if more {
                return true;
            }
        }
        flash
            || self.snap.assist.as_ref().is_some_and(|a| {
                !self.reduced_animations
                    && now.saturating_duration_since(a.since).as_secs_f64() * 1000.0
                        < ASSIST_FADE_MS as f64 * crate::scene::time_scale()
            })
    }
}

/// The seed square the preview grows from, centred on `pos`.
fn seed_at(pos: Point<f64, Logical>) -> Rectangle<f64, Logical> {
    let s = PREVIEW_SEED as f64;
    Rectangle::new((pos.x - s / 2.0, pos.y - s / 2.0).into(), (s, s).into())
}

// ---------------------------------------------------------------------------
// Drawing

const ROUND_FRAG: &str = r#"
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif

uniform float alpha;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
uniform vec2 size;
varying vec2 v_coords;

uniform vec4 fill;
uniform vec4 border;
uniform float radius;
uniform float border_w;

void main() {
    vec2 p = v_coords * size;
    vec2 half_size = size * 0.5;
    vec2 q = abs(p - half_size) - (half_size - vec2(radius));
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    float outer = clamp(0.5 - d, 0.0, 1.0);
    float inner = clamp(0.5 - (d + border_w), 0.0, 1.0);
    vec4 c = mix(border, fill, inner);
    float a = c.a * outer * alpha;
    gl_FragColor = vec4(c.rgb * a, a);

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        gl_FragColor = vec4(0.0, 0.2, 0.0, 0.2) + gl_FragColor * 0.8;
#endif
}
"#;

struct RoundProgram(Option<GlesPixelProgram>);

fn round_program(renderer: &mut GlesRenderer) -> Option<GlesPixelProgram> {
    if let Some(p) = renderer.egl_context().user_data().get::<RoundProgram>() {
        return p.0.clone();
    }
    let compiled = renderer
        .compile_custom_pixel_shader(
            ROUND_FRAG,
            &[
                UniformName::new("fill", UniformType::_4f),
                UniformName::new("border", UniformType::_4f),
                UniformName::new("radius", UniformType::_1f),
                UniformName::new("border_w", UniformType::_1f),
            ],
        )
        .map_err(|e| tracing::warn!(error = ?e, "snap: the rounded rectangle shader failed to compile; no snap preview"))
        .ok();
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| RoundProgram(compiled.clone()));
    compiled
}

/// A filled rounded rectangle with an optional border, drawn by a shader.
pub struct RoundRect {
    id: Id,
    commit: CommitCounter,
    geo: Rectangle<i32, Physical>,
    program: GlesPixelProgram,
    fill: [f32; 4],
    border: [f32; 4],
    border_w: f32,
    radius: f32,
    alpha: f32,
}

#[allow(clippy::too_many_arguments)]
fn round_rect(
    slot: &mut Slot,
    program: &GlesPixelProgram,
    rect: Rectangle<f64, Logical>,
    scale: f64,
    fill: [f32; 4],
    border: [f32; 4],
    border_w: f32,
    radius: f32,
    alpha: f32,
) -> Option<RoundRect> {
    let geo = Rectangle::<f64, Physical>::new(
        (rect.loc.x * scale, rect.loc.y * scale).into(),
        (rect.size.w * scale, rect.size.h * scale).into(),
    )
    .to_i32_round();
    if geo.size.w <= 0 || geo.size.h <= 0 || alpha <= 0.0 {
        return None;
    }
    let radius = (radius * scale as f32)
        .min(geo.size.w as f32 / 2.0)
        .min(geo.size.h as f32 / 2.0)
        .max(0.0);
    let border_w = border_w * scale as f32;
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (geo.loc.x, geo.loc.y, geo.size.w, geo.size.h).hash(&mut h);
    for v in fill
        .iter()
        .chain(border.iter())
        .chain([border_w, radius, alpha].iter())
    {
        v.to_bits().hash(&mut h);
    }
    let (id, commit) = slot.take(h.finish());
    Some(RoundRect {
        id,
        commit,
        geo,
        program: program.clone(),
        fill,
        border,
        border_w,
        radius,
        alpha,
    })
}

/// A rounded rectangle with a border.
#[allow(clippy::too_many_arguments)]
pub(crate) fn bordered_round(
    slot: &mut Slot,
    renderer: &mut GlesRenderer,
    rect: Rectangle<i32, Logical>,
    scale: f64,
    fill: [f32; 4],
    border: [f32; 4],
    border_w: f32,
    radius: f32,
) -> Option<RoundRect> {
    let program = round_program(renderer)?;
    round_rect(
        slot,
        &program,
        rect.to_f64(),
        scale,
        fill,
        border,
        border_w,
        radius,
        1.0,
    )
}

/// A rounded rectangle in one colour.
pub(crate) fn filled_round(
    slot: &mut Slot,
    renderer: &mut GlesRenderer,
    rect: Rectangle<i32, Logical>,
    scale: f64,
    color: [f32; 4],
    radius: f32,
    alpha: f32,
) -> Option<RoundRect> {
    let program = round_program(renderer)?;
    round_rect(
        slot,
        &program,
        rect.to_f64(),
        scale,
        color,
        [0.0; 4],
        0.0,
        radius,
        alpha,
    )
}

impl Element for RoundRect {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        Rectangle::from_size((self.geo.size.w as f64, self.geo.size.h as f64).into())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geo
    }

    fn damage_since(
        &self,
        _scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if commit == Some(self.commit) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.geo.size)])
        }
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for RoundRect {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        _src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let size =
            Size::<i32, BufferCoords>::from((self.geo.size.w.max(1), self.geo.size.h.max(1)));
        frame.render_pixel_shader_to(
            &self.program,
            Rectangle::from_size((size.w as f64, size.h as f64).into()),
            dst,
            size,
            Some(damage),
            self.alpha,
            &[
                Uniform::new(
                    "fill",
                    (self.fill[0], self.fill[1], self.fill[2], self.fill[3]),
                ),
                Uniform::new(
                    "border",
                    (
                        self.border[0],
                        self.border[1],
                        self.border[2],
                        self.border[3],
                    ),
                ),
                Uniform::new("radius", self.radius),
                Uniform::new("border_w", self.border_w),
            ],
        )
    }
}

type Wrapped = crate::overview::Wrapped;

smithay::backend::renderer::element::render_elements! {
    /// What snapping draws over the 1:1 scene, in global logical space.
    pub SnapElement<=GlesRenderer>;
    Round = RoundRect,
    Text = MemoryRenderBufferRenderElement<GlesRenderer>,
    Preview = ReId<Wrapped>,
}

/// A label raster at the integer buffer scale nearest above `scale`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn label_buffer(
    text: &mut crate::text::TextRenderer,
    s: &str,
    w: i32,
    h: i32,
    font: f32,
    rgb: [u8; 3],
    center: bool,
    scale: f64,
) -> MemoryRenderBuffer {
    let bs = (scale.ceil() as i32).clamp(1, 4);
    let rgba = text.rasterize(s, w * bs, h * bs, font * bs as f32, rgb, center);
    MemoryRenderBuffer::from_slice(
        &rgba,
        Fourcc::Abgr8888,
        (w * bs, h * bs),
        bs,
        Transform::Normal,
        None,
    )
}

/// Shorten `s` so that it fits about `w` logical pixels at `font`. The text
/// renderer clips without an ellipsis; this keeps whole characters and adds one.
pub(crate) fn fit_label(s: &str, w: i32, font: f32) -> String {
    let max = ((w as f32) / (font * 0.55)).floor().max(1.0) as usize;
    let n = s.chars().count();
    if n <= max {
        return s.to_string();
    }
    let keep: String = s.chars().take(max.saturating_sub(1)).collect();
    format!("{}\u{2026}", keep.trim_end())
}

/// The smallest size the client accepts (zero when it set none).
pub(crate) fn min_size_of(window: &Window) -> Size<i32, Logical> {
    window.toplevel().map_or_else(Size::default, |t| {
        with_states(t.wl_surface(), |states| {
            states
                .cached_state
                .get::<smithay::wayland::shell::xdg::SurfaceCachedState>()
                .current()
                .min_size
        })
    })
}

/// The most title characters a card looks at.
const MAX_TITLE: usize = 256;

pub(crate) fn title_of(window: &Window) -> String {
    let Some(surface) = window.toplevel().map(|t| t.wl_surface().clone()) else {
        return String::new();
    };
    // Clients pick the title, so only its first MAX_TITLE characters are
    // copied or looked at, every frame.
    let bounded = |s: &str| -> String { s.chars().take(MAX_TITLE).collect() };
    with_states(&surface, |states| {
        states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            .and_then(|d| {
                let g = d.lock().unwrap_or_else(|e| e.into_inner());
                g.title
                    .as_deref()
                    .map(bounded)
                    .filter(|t| !t.trim().is_empty())
                    .or_else(|| g.app_id.as_deref().map(bounded))
            })
            .unwrap_or_default()
    })
}

/// Everything snapping draws on `output` this frame, front to back, in global
/// coordinates at the output scale `oscale`. The assist is drawn only on its
/// own screen: its label rasters are cached at one scale, and a pass for a
/// screen of another scale would redo them every frame.
pub fn snap_elements(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &smithay::output::Output,
    oscale: f64,
) -> Vec<SnapElement> {
    let mut out = crate::forceclose::elements(state, renderer, output, oscale);
    out.extend(crate::dialogs::elements(state, renderer, output, oscale));
    let output_geo = state.space.output_geometry(output).unwrap_or_default();
    if state.snap.assist.is_some() && !state.assist_live() {
        state.snap_assist_dismiss();
    }
    let now = Instant::now();
    state.snap.sampled = Some(now);
    if state
        .snap
        .preview
        .is_some_and(|a| !a.running(now) && a.to.1 <= 0.0)
    {
        state.snap.preview = None;
    }
    if state.snap.preview.is_none() && state.snap.assist.is_none() {
        return out;
    }
    let Some(program) = round_program(renderer) else {
        // Nothing can be drawn: an invisible assist must not keep taking clicks.
        state.snap.preview = None;
        state.snap_assist_dismiss();
        return out;
    };
    let [ar, ag, ab] = crate::accent::rgb();

    // The preview, in front of the assist.
    if let Some(a) = state
        .snap
        .preview
        .filter(|a| output_geo.to_f64().overlaps(a.at(now).0))
    {
        let (rect, alpha) = a.at(now);
        if let Some(e) = round_rect(
            &mut state.snap.preview_slot,
            &program,
            rect,
            oscale,
            [ar, ag, ab, PREVIEW_FILL_ALPHA],
            [ar, ag, ab, PREVIEW_BORDER_ALPHA],
            PREVIEW_BORDER,
            PREVIEW_RADIUS,
            alpha,
        ) {
            out.push(SnapElement::Round(e));
        }
    }

    if state
        .snap
        .assist
        .as_ref()
        .is_none_or(|a| a.output != output.name())
    {
        return out;
    }
    let Some((grid, windows)) = state.assist_layout() else {
        return out;
    };
    let Some(a) = state.snap.assist.as_ref() else {
        return out;
    };
    let hovered = a.hovered;
    let fade = if state.reduced_animations {
        1.0
    } else {
        let ms = ASSIST_FADE_MS as f64 * crate::scene::time_scale();
        let t = now.saturating_duration_since(a.since).as_secs_f64() * 1000.0 / ms.max(1.0);
        state.polish.curve.ease_unit(t) as f32
    };
    let dark = state.overview.dark;
    if state.snap.theme_dark != Some(dark) {
        state.snap.theme_dark = Some(dark);
        state.snap.labels.clear();
        state.snap.search_text = None;
    }
    // The panel dims what is behind it; the cards are solid, so no window
    // shows through a picture or a label.
    let (panel_fill, card_fill, text_rgb) = if dark {
        (
            [0.09, 0.10, 0.12, 0.90],
            [0.15, 0.16, 0.18, 1.0],
            [236u8, 238, 241],
        )
    } else {
        (
            [0.93, 0.94, 0.96, 0.92],
            [0.87, 0.88, 0.90, 1.0],
            [28u8, 30, 34],
        )
    };
    let mix = |c: f32, a: f32| c * 0.7 + a * 0.3;
    let hover_fill = [
        mix(card_fill[0], ar),
        mix(card_fill[1], ag),
        mix(card_fill[2], ab),
        1.0,
    ];
    let hover_border = [ar, ag, ab, 0.90];
    let none = [0.0; 4];
    let ss = Scale::from(oscale);
    while state.snap.slots.len() < 2 + grid.cards.len() {
        state.snap.slots.push(Slot::default());
    }

    // The window cards: label, icon, picture, then the card behind them.
    let live: std::collections::HashSet<WinId> = windows
        .iter()
        .filter_map(|w| crate::layout::window_state(w).map(|s| s.id))
        .collect();
    state.snap.labels.retain(|id, _| live.contains(id));
    state.snap.icons.begin_icon_pass();
    let mut used_ids = std::collections::HashSet::new();
    for (i, (card, window)) in grid.cards.iter().zip(windows.iter()).enumerate() {
        let Some(id) = crate::layout::window_state(window).map(|s| s.id) else {
            continue;
        };
        let label = label_area(*card);
        let app_id = crate::layout::app_id_of(window).unwrap_or_default();
        let icon = if app_id.is_empty() {
            None
        } else {
            crate::overlay::tab_icon(
                id,
                &app_id,
                ICON,
                oscale,
                &mut state.icons,
                &mut |key| state.icon_worker.request(key, &state.loop_handle),
                &mut state.snap.icons,
                now,
            )
        };
        let text_x = if icon.is_some() {
            label.loc.x + ICON + 8
        } else {
            label.loc.x
        };
        let text_w = (label.loc.x + label.size.w - text_x).max(1);
        let title = fit_label(&title_of(window), text_w, LABEL_FONT);
        let fresh = !matches!(state.snap.labels.get(&id), Some((t, w, s, _)) if *t == title && *w == text_w && *s == (oscale.ceil() as i32));
        if fresh {
            let buf = label_buffer(
                &mut state.text_renderer,
                &title,
                text_w,
                LABEL_H,
                LABEL_FONT,
                text_rgb,
                false,
                oscale,
            );
            state
                .snap
                .labels
                .insert(id, (title, text_w, oscale.ceil() as i32, buf));
        }
        if let Some((_, _, _, buf)) = state.snap.labels.get(&id) {
            let loc =
                Point::<i32, Logical>::from((text_x, label.loc.y)).to_physical_precise_round(ss);
            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                loc,
                buf,
                Some(fade),
                None,
                None,
                Kind::Unspecified,
            ) {
                out.push(SnapElement::Text(e));
            }
        }
        if let Some(buf) = icon {
            let loc =
                Point::<i32, Logical>::from((label.loc.x, label.loc.y + (LABEL_H - ICON) / 2))
                    .to_physical_precise_round(ss);
            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                loc,
                &buf,
                Some(fade),
                None,
                None,
                Kind::Unspecified,
            ) {
                out.push(SnapElement::Text(e));
            }
        }
        // The window's picture, scaled into the card.
        let dest = fit_centred(window.geometry().size, thumb_area(*card));
        let mut surf = Vec::new();
        crate::overview::window_elements(renderer, window, (0, 0).into(), fade, oscale, &mut surf);
        for e in crate::overview::wrapped(surf, window.geometry().size, dest, Some(dest), oscale) {
            used_ids.insert(e.id().clone());
            let rid = state
                .snap
                .reids
                .entry(e.id().clone())
                .or_insert_with(Id::new)
                .clone();
            out.push(SnapElement::Preview(ReId::new(rid, e)));
        }
        let hot = hovered == Some(i);
        if let Some(e) = round_rect(
            &mut state.snap.slots[2 + i],
            &program,
            card.to_f64(),
            oscale,
            if hot { hover_fill } else { card_fill },
            if hot { hover_border } else { none },
            if hot { 2.0 } else { 0.0 },
            CARD_RADIUS,
            fade,
        ) {
            out.push(SnapElement::Round(e));
        }
    }
    // Keep the stand-in ids of the pictures drawn this frame only.
    state.snap.reids.retain(|id, _| used_ids.contains(id));
    // A throttled icon request needs a later frame (see `chrome_elements`).
    if !state.icon_retry_armed {
        if let Some(at) = state.snap.icons.icon_retry_at() {
            let wait = at
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1));
            let timer = smithay::reexports::calloop::timer::Timer::from_duration(wait);
            if state
                .loop_handle
                .insert_source(timer, |_, _, data| {
                    data.state.icon_retry_armed = false;
                    data.state.queue_redraw();
                    smithay::reexports::calloop::timer::TimeoutAction::Drop
                })
                .is_ok()
            {
                state.icon_retry_armed = true;
            }
        }
    }

    // The search tile: glyph and label over its card.
    if let Some(card) = grid.cards.get(grid.windows).copied() {
        let label = label_area(card);
        let thumb = thumb_area(card);
        let bs = oscale.ceil() as i32;
        let stale = !matches!(&state.snap.search_text, Some((s, w, _, _)) if *s == bs && *w == label.size.w);
        if stale {
            let glyph = label_buffer(
                &mut state.text_renderer,
                SEARCH_GLYPH,
                thumb.size.w,
                thumb.size.h,
                SEARCH_GLYPH_FONT,
                text_rgb,
                true,
                oscale,
            );
            let text = label_buffer(
                &mut state.text_renderer,
                SEARCH_LABEL,
                label.size.w,
                LABEL_H,
                LABEL_FONT,
                text_rgb,
                true,
                oscale,
            );
            state.snap.search_text = Some((bs, label.size.w, glyph, text));
        }
        if let Some((_, _, glyph, text)) = state.snap.search_text.as_ref() {
            for (buf, at) in [(text, label.loc), (glyph, thumb.loc)] {
                let loc = at.to_physical_precise_round(ss);
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    loc,
                    buf,
                    Some(fade),
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(SnapElement::Text(e));
                }
            }
        }
        let hot = hovered == Some(grid.windows);
        if let Some(e) = round_rect(
            &mut state.snap.slots[1],
            &program,
            card.to_f64(),
            oscale,
            if hot { hover_fill } else { card_fill },
            if hot {
                hover_border
            } else {
                [
                    text_rgb[0] as f32 / 255.0,
                    text_rgb[1] as f32 / 255.0,
                    text_rgb[2] as f32 / 255.0,
                    0.25,
                ]
            },
            if hot { 2.0 } else { 1.0 },
            CARD_RADIUS,
            fade,
        ) {
            out.push(SnapElement::Round(e));
        }
    }

    // The panel behind everything.
    if let Some(e) = round_rect(
        &mut state.snap.slots[0],
        &program,
        grid.panel.to_f64(),
        oscale,
        panel_fill,
        [ar, ag, ab, 0.45],
        1.0,
        PANEL_RADIUS,
        fade,
    ) {
        out.push(SnapElement::Round(e));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    fn p(x: f64, y: f64) -> Point<f64, Logical> {
        (x, y).into()
    }

    const SCREEN: (i32, i32, i32, i32) = (0, 0, 1920, 1080);

    fn screen() -> Rectangle<i32, Logical> {
        r(SCREEN.0, SCREEN.1, SCREEN.2, SCREEN.3)
    }

    fn zone(pos: Point<f64, Logical>, others: &[Rectangle<i32, Logical>]) -> Option<SnapZone> {
        zone_at(pos, screen(), others, 1.0, 1.0).map(|(z, _)| z)
    }

    #[test]
    fn every_half_and_quarter_refits_to_itself() {
        // Odd sizes and an offset work area, as on a second screen under a bar.
        for area in [screen(), r(1920, 37, 1281, 1023), r(-1080, 0, 1080, 1919)] {
            let zones = [
                SnapZone::Left,
                SnapZone::Right,
                SnapZone::TopLeft,
                SnapZone::TopRight,
                SnapZone::BottomLeft,
                SnapZone::BottomRight,
            ];
            let mut rects: Vec<Rectangle<i32, Logical>> =
                zones.iter().map(|z| target_rect(*z, area)).collect();
            // The assist's full-width halves.
            let th = area.size.h / 2;
            rects.push(r(area.loc.x, area.loc.y, area.size.w, th));
            rects.push(r(
                area.loc.x,
                area.loc.y + th,
                area.size.w,
                area.size.h - th,
            ));
            for rect in rects {
                assert_eq!(
                    refit_rect(edges_of(rect, area), area),
                    Some(rect),
                    "{rect:?} in {area:?}"
                );
            }
        }
    }

    #[test]
    fn a_snap_keeps_its_zone_on_a_new_screen_size() {
        let old = screen();
        let new = r(0, 32, 2560, 1408);
        for zone in [
            SnapZone::Left,
            SnapZone::Right,
            SnapZone::TopLeft,
            SnapZone::BottomRight,
        ] {
            let edges = edges_of(target_rect(zone, old), old);
            assert_eq!(
                refit_rect(edges, new),
                Some(target_rect(zone, new)),
                "{zone:?}"
            );
        }
        // Moved to another screen by an unplug: the same zone there.
        let other = r(1920, 0, 1080, 1920);
        let edges = edges_of(target_rect(SnapZone::Right, old), old);
        assert_eq!(
            refit_rect(edges, other),
            Some(target_rect(SnapZone::Right, other))
        );
    }

    #[test]
    fn edges_that_name_no_zone_refit_to_nothing() {
        let none = Edges {
            left: false,
            right: false,
            top: true,
            bottom: true,
        };
        assert_eq!(refit_rect(none, screen()), None);
        let none = Edges {
            left: true,
            right: false,
            top: false,
            bottom: false,
        };
        assert_eq!(refit_rect(none, screen()), None);
        // A work area too small to split.
        let edges = Edges {
            left: true,
            right: false,
            top: true,
            bottom: true,
        };
        assert_eq!(refit_rect(edges, r(0, 0, 1, 100)), None);
        // A right half of a 1 px wide area would come back as the whole width.
        let right = Edges {
            left: false,
            right: true,
            top: true,
            bottom: true,
        };
        assert_eq!(refit_rect(right, r(0, 0, 1, 100)), None);
        let bottom = Edges {
            left: true,
            right: true,
            top: false,
            bottom: true,
        };
        assert_eq!(refit_rect(bottom, r(0, 0, 100, 1)), None);
    }

    #[test]
    fn each_free_edge_and_corner_has_its_zone() {
        assert_eq!(zone(p(900.0, 0.0), &[]), Some(SnapZone::Maximize));
        assert_eq!(zone(p(0.0, 500.0), &[]), Some(SnapZone::Left));
        assert_eq!(zone(p(1919.0, 500.0), &[]), Some(SnapZone::Right));
        assert_eq!(zone(p(0.0, 10.0), &[]), Some(SnapZone::TopLeft));
        assert_eq!(zone(p(30.0, 0.0), &[]), Some(SnapZone::TopLeft));
        assert_eq!(zone(p(1919.0, 0.0), &[]), Some(SnapZone::TopRight));
        assert_eq!(zone(p(0.0, 1079.0), &[]), Some(SnapZone::BottomLeft));
        assert_eq!(zone(p(1900.0, 1079.0), &[]), Some(SnapZone::BottomRight));
    }

    #[test]
    fn the_bottom_edge_and_the_middle_do_nothing() {
        assert_eq!(zone(p(900.0, 1079.0), &[]), None);
        assert_eq!(zone(p(900.0, 500.0), &[]), None);
        assert_eq!(zone(p(20.0, 500.0), &[]), None, "outside the band");
        assert_eq!(zone(p(-5.0, 500.0), &[]), None, "off the screen");
    }

    #[test]
    fn holding_against_the_edge_arms_at_once_and_the_band_waits() {
        let arm = |pos| zone_at(pos, screen(), &[], 1.0, 1.0).map(|(_, a)| a);
        assert_eq!(arm(p(0.0, 500.0)), Some(Arm::Now));
        assert_eq!(
            arm(p(1919.0, 500.0)),
            Some(Arm::Now),
            "the clamp stops one pixel short of the right edge"
        );
        assert_eq!(arm(p(4.0, 500.0)), Some(Arm::Dwell));
        assert_eq!(arm(p(900.0, 3.0)), Some(Arm::Dwell));
    }

    #[test]
    fn a_shared_edge_only_arms_on_a_pause_in_its_thin_band() {
        // A second screen to the right, and one above the left half.
        let right = r(1920, 0, 1920, 1080);
        let above = r(0, -1080, 960, 1080);
        let others = [right, above];
        let at = |pos| zone_at(pos, screen(), &others, 1.0, 1.0);
        assert_eq!(at(p(1919.0, 500.0)), Some((SnapZone::Right, Arm::Pause)));
        assert_eq!(
            at(p(1917.5, 500.0)),
            None,
            "the band at a shared edge is 2 px"
        );
        assert_eq!(
            at(p(1919.0, 0.0)),
            Some((SnapZone::Maximize, Arm::Now)),
            "the free top keeps its zone"
        );
        assert_eq!(
            at(p(1919.0, 30.0)),
            Some((SnapZone::TopRight, Arm::Pause)),
            "only the shared side is near"
        );
        assert_eq!(
            at(p(1919.0, 1079.0)),
            Some((SnapZone::BottomRight, Arm::Pause)),
            "the bottom has no zone of its own"
        );
        assert_eq!(
            at(p(1900.0, 1079.0)),
            None,
            "a corner with a shared side does not arm from the free bottom"
        );
        assert_eq!(
            at(p(400.0, 0.0)),
            Some((SnapZone::Maximize, Arm::Pause)),
            "a screen continues above"
        );
        assert_eq!(at(p(400.0, 3.0)), None);
        assert_eq!(
            at(p(1500.0, 0.0)),
            Some((SnapZone::Maximize, Arm::Now)),
            "nothing above this part"
        );
        assert_eq!(
            at(p(0.0, 10.0)),
            Some((SnapZone::Left, Arm::Now)),
            "the free left edge keeps its zone"
        );
        assert_eq!(
            at(p(10.0, 0.0)),
            Some((SnapZone::TopLeft, Arm::Pause)),
            "from the shared top's band"
        );
        assert_eq!(at(p(0.0, 1079.0)), Some((SnapZone::BottomLeft, Arm::Now)));
    }

    #[test]
    fn a_neighbour_off_to_the_side_of_the_corner_does_not_block_it() {
        // A screen to the left, lower down: it touches the left edge only far
        // from the top corner.
        let lower_left = r(-1080, 600, 1080, 1920);
        let at = |pos| zone_at(pos, screen(), &[lower_left], 1.0, 1.0);
        assert_eq!(at(p(0.0, 10.0)), Some((SnapZone::TopLeft, Arm::Now)));
        assert_eq!(at(p(0.0, 800.0)), Some((SnapZone::Left, Arm::Pause)));
        assert_eq!(
            at(p(1.0, 1050.0)),
            Some((SnapZone::BottomLeft, Arm::Pause)),
            "its corner is shared"
        );
        assert_eq!(
            at(p(0.0, 1079.0)),
            Some((SnapZone::BottomLeft, Arm::Pause)),
            "only from the shared side"
        );
        assert_eq!(
            at(p(20.0, 1079.0)),
            None,
            "the free bottom does nothing, as before"
        );
    }

    /// Three screens in logical pixels: a portrait screen on the left, one
    /// above the primary, and the primary at scale 1.25 (2560x1440 is
    /// 2048x1152 logical).
    fn desk() -> [(&'static str, Rectangle<i32, Logical>, f64); 3] {
        [
            ("DP-1", r(0, 800, 1080, 1920), 1.0),
            ("DP-2", r(1080, 0, 1920, 1080), 1.0),
            ("DP-3", r(1080, 1080, 2048, 1152), 1.25),
        ]
    }

    /// `WorkspaceCore::snap_target_at` on [`desk`], with the whole screen as the work area.
    fn desk_target(pos: Point<f64, Logical>, factor: f64) -> Option<(Target, Arm)> {
        let screens = desk();
        let at = Point::<i32, Logical>::from((pos.x.floor() as i32, pos.y.floor() as i32));
        let (name, geo, scale) = screens.iter().find(|(_, g, _)| g.contains(at))?;
        let others: Vec<_> = screens
            .iter()
            .filter(|(n, _, _)| n != name)
            .map(|(_, g, _)| *g)
            .collect();
        let (zone, arm) = zone_at(pos, *geo, &others, *scale, factor)?;
        Some((
            Target {
                zone,
                output: (*name).into(),
                rect: target_rect(zone, *geo),
            },
            arm,
        ))
    }

    /// `WorkspaceCore::snap_motion` on [`desk`].
    fn drag(snap: &mut SnapState, now: Instant, pos: Point<f64, Logical>) -> Step {
        let holds = snap
            .armed
            .as_ref()
            .is_some_and(|a| desk_target(pos, HOLD_FACTOR).is_some_and(|(t, _)| &t == a));
        let found = if holds { None } else { desk_target(pos, 1.0) };
        snap.step_motion(now, pos, holds, found)
    }

    /// The wait timer firing at `now`.
    fn wake(snap: &mut SnapState, now: Instant) -> (Step, Option<Instant>) {
        let found = desk_target(snap.last_pos, 1.0);
        snap.step_wake(now, found)
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn released(snap: &mut SnapState) -> Option<(SnapZone, String)> {
        snap.step_release().map(|t| (t.zone, t.output))
    }

    #[test]
    fn a_pause_at_a_shared_edge_shows_the_preview_and_snaps_on_release() {
        let t0 = Instant::now();
        let mut snap = SnapState::default();
        assert_eq!(drag(&mut snap, t0, p(2000.0, 1300.0)), Step::default());
        // The primary's top edge, which the screen above continues.
        let step = drag(&mut snap, t0, p(2000.0, 1081.0));
        assert_eq!(
            step,
            Step {
                wake: Some(t0 + PAUSE),
                ..Step::default()
            },
            "it waits, no preview yet"
        );
        assert_eq!(
            wake(&mut snap, t0 + ms(399)),
            (Step::default(), Some(t0 + PAUSE)),
            "too early"
        );
        let (step, again) = wake(&mut snap, t0 + PAUSE);
        assert_eq!(
            step.show,
            Some(r(1080, 1080, 2048, 1152)),
            "the maximise preview"
        );
        assert_eq!(again, None, "the timer goes");
        // A small wobble inside the band keeps it.
        assert_eq!(
            drag(&mut snap, t0 + ms(450), p(2003.0, 1082.5)),
            Step::default()
        );
        assert_eq!(
            released(&mut snap),
            Some((SnapZone::Maximize, "DP-3".into()))
        );
    }

    #[test]
    fn passing_through_a_shared_edge_crosses() {
        let t0 = Instant::now();
        let mut snap = SnapState::default();
        drag(&mut snap, t0, p(2000.0, 1100.0));
        drag(&mut snap, t0 + ms(8), p(2000.0, 1081.0));
        // The other side is the upper screen's bottom edge, which does nothing.
        assert_eq!(
            drag(&mut snap, t0 + ms(16), p(2000.0, 1079.0)),
            Step::default()
        );
        assert!(snap.candidate.is_none(), "the wait ended with the band");
        drag(&mut snap, t0 + ms(24), p(2000.0, 1050.0));
        assert_eq!(wake(&mut snap, t0 + PAUSE), (Step::default(), None));
        assert_eq!(released(&mut snap), None);
    }

    #[test]
    fn a_pause_shorter_than_the_wait_crosses() {
        let t0 = Instant::now();
        let mut snap = SnapState::default();
        drag(&mut snap, t0, p(1081.0, 1600.0));
        assert_eq!(
            snap.candidate.as_ref().map(|c| (c.target.zone, c.arm)),
            Some((SnapZone::Left, Arm::Pause))
        );
        assert_eq!(
            drag(&mut snap, t0 + ms(300), p(1081.0, 1600.0)),
            Step::default()
        );
        assert_eq!(
            drag(&mut snap, t0 + ms(350), p(1070.0, 1600.0)),
            Step::default(),
            "onto the portrait screen"
        );
        assert_eq!(wake(&mut snap, t0 + PAUSE), (Step::default(), None));
        assert_eq!(released(&mut snap), None);
    }

    #[test]
    fn moving_on_after_the_preview_shows_crosses_and_hides_it() {
        let t0 = Instant::now();
        let mut snap = SnapState::default();
        drag(&mut snap, t0, p(2000.0, 1080.5));
        assert!(wake(&mut snap, t0 + PAUSE).0.show.is_some());
        assert_eq!(
            drag(&mut snap, t0 + ms(500), p(2000.0, 1075.0)),
            Step {
                hide: true,
                ..Step::default()
            }
        );
        assert_eq!(released(&mut snap), None);
        // Leaving the band inwards hides it too, once past the hold band.
        let mut snap = SnapState::default();
        drag(&mut snap, t0, p(2000.0, 1080.5));
        wake(&mut snap, t0 + PAUSE);
        assert_eq!(
            drag(&mut snap, t0 + ms(500), p(2000.0, 1085.0)),
            Step::default(),
            "held within 3 bands"
        );
        assert!(drag(&mut snap, t0 + ms(520), p(2000.0, 1087.0)).hide);
        assert_eq!(released(&mut snap), None);
    }

    #[test]
    fn sliding_along_a_shared_edge_waits_until_the_pointer_stops() {
        let t0 = Instant::now();
        let mut snap = SnapState::default();
        let mut timer = drag(&mut snap, t0, p(1500.0, 1081.0)).wake.unwrap();
        // 3 px every 100 ms: the 8 px of travel run out before the 400 ms do.
        // The timer fires in between and moves to the restarted deadline.
        let mut fired = 0;
        for i in 1..=9 {
            let now = t0 + ms(100 * i);
            if timer <= now {
                let (step, again) = wake(&mut snap, timer);
                assert_eq!(step.show, None, "no preview while it moves ({i})");
                timer = again.expect("the pause goes on");
                fired += 1;
            }
            let step = drag(&mut snap, now, p(1500.0 + 3.0 * i as f64, 1081.0));
            assert_eq!(step.show, None, "no preview while it moves ({i})");
        }
        assert_eq!(fired, 2, "at 400 and 700 ms");
        let since = snap.candidate.as_ref().map(|c| c.since).unwrap();
        assert_eq!(since, t0 + ms(900), "the ninth step restarted the pause");
        // The pointer stopped: the timer catches up with the last restart.
        let (step, again) = wake(&mut snap, timer);
        assert_eq!((step.show, again), (None, Some(since + PAUSE)));
        assert!(
            wake(&mut snap, since + PAUSE).0.show.is_some(),
            "the preview shows"
        );
        assert_eq!(
            released(&mut snap),
            Some((SnapZone::Maximize, "DP-3".into()))
        );
    }

    #[test]
    fn a_shared_corner_gives_its_quarter_after_a_pause() {
        let t0 = Instant::now();
        // The primary's top-left corner: both of its edges continue onto
        // other screens.
        let mut snap = SnapState::default();
        drag(&mut snap, t0, p(1081.0, 1081.0));
        let (step, _) = wake(&mut snap, t0 + PAUSE);
        assert_eq!(step.show, Some(r(1080, 1080, 1024, 576)));
        assert_eq!(
            released(&mut snap),
            Some((SnapZone::TopLeft, "DP-3".into()))
        );
        // The upper screen's bottom-left corner, and the portrait screen's right edge.
        let at = |pos| desk_target(pos, 1.0).map(|(t, a)| (t.zone, t.output, a));
        assert_eq!(
            at(p(1081.0, 1079.0)),
            Some((SnapZone::BottomLeft, "DP-2".into(), Arm::Pause))
        );
        assert_eq!(
            at(p(1079.0, 1500.0)),
            Some((SnapZone::Right, "DP-1".into(), Arm::Pause))
        );
        assert_eq!(
            at(p(1079.0, 900.0)),
            Some((SnapZone::Right, "DP-1".into(), Arm::Pause))
        );
        // The primary's bottom-left corner: the left edge is shared, the bottom is not.
        assert_eq!(
            at(p(1080.0, 2231.0)),
            Some((SnapZone::BottomLeft, "DP-3".into(), Arm::Pause))
        );
        assert_eq!(
            at(p(1081.0, 2200.0)),
            Some((SnapZone::BottomLeft, "DP-3".into(), Arm::Pause))
        );
        assert_eq!(
            at(p(1100.0, 2231.0)),
            None,
            "the free bottom next to it does nothing, as before"
        );
        // The upper screen's bottom-right corner: its right edge is outer, so
        // the right half wins there at once.
        assert_eq!(
            at(p(2999.0, 1079.0)),
            Some((SnapZone::Right, "DP-2".into(), Arm::Now))
        );
        assert_eq!(
            at(p(2960.0, 1079.0)),
            Some((SnapZone::BottomRight, "DP-2".into(), Arm::Pause))
        );
    }

    #[test]
    fn outer_edges_of_three_screens_snap_as_before() {
        let at = |pos| desk_target(pos, 1.0).map(|(t, a)| (t.zone, t.output, a));
        let now = |z, o: &str| Some((z, o.to_string(), Arm::Now));
        // Where the pointer clamp stops the pointer on each outer edge.
        assert_eq!(at(p(0.0, 1700.0)), now(SnapZone::Left, "DP-1"));
        assert_eq!(at(p(500.0, 800.0)), now(SnapZone::Maximize, "DP-1"));
        assert_eq!(at(p(0.0, 2719.0)), now(SnapZone::BottomLeft, "DP-1"));
        assert_eq!(
            at(p(1079.0, 2719.0)),
            now(SnapZone::BottomRight, "DP-1"),
            "the primary ends above this corner"
        );
        assert_eq!(at(p(2000.0, 0.0)), now(SnapZone::Maximize, "DP-2"));
        assert_eq!(
            at(p(1080.0, 0.0)),
            now(SnapZone::TopLeft, "DP-2"),
            "the portrait screen starts lower"
        );
        assert_eq!(at(p(2999.0, 500.0)), now(SnapZone::Right, "DP-2"));
        assert_eq!(at(p(3127.0, 1600.0)), now(SnapZone::Right, "DP-3"));
        assert_eq!(
            at(p(3050.0, 1080.0)),
            now(SnapZone::Maximize, "DP-3"),
            "nothing above past the upper screen"
        );
        assert_eq!(at(p(3127.0, 1080.0)), now(SnapZone::TopRight, "DP-3"));
        assert_eq!(at(p(3127.0, 2231.0)), now(SnapZone::BottomRight, "DP-3"));
        assert_eq!(at(p(2000.0, 2231.0)), None, "the bottom edge does nothing");
        assert_eq!(
            at(p(3124.0, 1600.0)),
            Some((SnapZone::Right, "DP-3".into(), Arm::Dwell))
        );

        // Held against an outer edge arms on the motion itself; the band next
        // to it waits the short dwell.
        let t0 = Instant::now();
        let mut snap = SnapState::default();
        assert_eq!(
            drag(&mut snap, t0, p(3127.0, 1600.0)).show,
            Some(r(2104, 1080, 1024, 1152))
        );
        assert_eq!(released(&mut snap), Some((SnapZone::Right, "DP-3".into())));
        let mut snap = SnapState::default();
        assert_eq!(
            drag(&mut snap, t0, p(3124.0, 1600.0)).wake,
            Some(t0 + DWELL)
        );
        assert!(wake(&mut snap, t0 + DWELL).0.show.is_some());
        assert_eq!(released(&mut snap), Some((SnapZone::Right, "DP-3".into())));
    }

    #[test]
    fn the_band_scales_with_the_screen() {
        // At scale 1.25 the 6 px band is 7.5 physical pixels; at 0.5 it would be
        // 3, so the floor of three physical pixels makes it 6 logical.
        let at = |pos, scale| zone_at(pos, screen(), &[], scale, 1.0).map(|(z, _)| z);
        assert_eq!(at(p(5.5, 500.0), 1.25), Some(SnapZone::Left));
        assert_eq!(at(p(6.5, 500.0), 1.25), None);
        assert_eq!(
            at(p(6.5, 500.0), 0.4),
            Some(SnapZone::Left),
            "3 px / 0.4 = 7.5 logical"
        );
        // A screen with an offset origin works the same.
        let moved = r(2560, 360, 1080, 1920);
        assert_eq!(
            zone_at(p(2560.0, 1200.0), moved, &[], 1.25, 1.0).map(|(z, _)| z),
            Some(SnapZone::Left)
        );
        assert_eq!(
            zone_at(p(3639.0, 360.0), moved, &[], 1.25, 1.0).map(|(z, _)| z),
            Some(SnapZone::TopRight)
        );
    }

    #[test]
    fn with_the_snap_gap_on_halves_keep_it_from_the_edges_and_each_other() {
        let area = r(0, 32, 1920, 1048);
        let g = SnapGap { edge: 8, gap: 8 };
        let left = placed_rect(target_rect(SnapZone::Left, area), area, g);
        let right = placed_rect(target_rect(SnapZone::Right, area), area, g);
        assert_eq!(left, r(8, 40, 948, 1032));
        assert_eq!(right, r(964, 40, 948, 1032));
        assert_eq!(
            right.loc.x - (left.loc.x + left.size.w),
            8,
            "the gap between them"
        );
        assert_eq!(
            area.loc.x + area.size.w - (right.loc.x + right.size.w),
            8,
            "the gap at the right edge"
        );
        // Quarters keep it on all four sides; an odd gap still adds up.
        let g = SnapGap { edge: 5, gap: 5 };
        let tl = placed_rect(target_rect(SnapZone::TopLeft, area), area, g);
        let br = placed_rect(target_rect(SnapZone::BottomRight, area), area, g);
        assert_eq!((tl.loc.x, tl.loc.y), (area.loc.x + 5, area.loc.y + 5));
        assert_eq!(br.loc.x - (tl.loc.x + tl.size.w), 5);
        assert_eq!(br.loc.y - (tl.loc.y + tl.size.h), 5);
        assert_eq!(area.loc.y + area.size.h - (br.loc.y + br.size.h), 5);
        // A cell too small for the gap keeps its full size.
        let tiny = r(0, 0, 10, 10);
        assert_eq!(
            placed_rect(
                target_rect(SnapZone::Left, tiny),
                tiny,
                SnapGap { edge: 8, gap: 8 }
            ),
            target_rect(SnapZone::Left, tiny)
        );
    }

    #[test]
    fn the_snap_gap_uses_the_edge_margin_at_the_edges_and_the_gap_between() {
        // `layout.edgeMargin` 24, `layout.gap` 8: the tiled grid's spacing.
        let area = r(0, 32, 1920, 1048);
        let g = SnapGap { edge: 24, gap: 8 };
        let left = placed_rect(target_rect(SnapZone::Left, area), area, g);
        let right = placed_rect(target_rect(SnapZone::Right, area), area, g);
        assert_eq!(left, r(24, 56, 960 - 24 - 4, 1048 - 48));
        assert_eq!(
            right.loc.x - (left.loc.x + left.size.w),
            8,
            "neighbours are the gap apart"
        );
        assert_eq!(
            area.size.w - (right.loc.x + right.size.w),
            24,
            "the edge margin at the right"
        );
    }

    #[test]
    fn a_window_rect_turns_back_into_its_cell() {
        let area = r(0, 32, 1920, 1048);
        let g = SnapGap { edge: 24, gap: 8 };
        for zone in [
            SnapZone::Left,
            SnapZone::Right,
            SnapZone::TopLeft,
            SnapZone::BottomRight,
        ] {
            let cell = target_rect(zone, area);
            let placed = placed_rect(cell, area, g);
            assert_eq!(cell_of(placed, edges_of(cell, area), g), cell, "{zone:?}");
        }
        // A Chill resize drags a left half's inner edge 200 px to the right:
        // the window keeps 24 px at the left edge, and the cell grows with it,
        // so the window still keeps the same gap from the cell's sides.
        let half = target_rect(SnapZone::Left, area);
        let edges = edges_of(half, area);
        let placed = placed_rect(half, area, g);
        let wider = Rectangle::new(placed.loc, (placed.size.w + 200, placed.size.h).into());
        let cell = cell_of(wider, edges, g);
        assert_eq!(cell, r(0, 32, 960 + 200, 1048));
        assert_eq!(
            edges_of(cell, area),
            edges,
            "still on the same border edges"
        );
        assert_eq!(
            placed_rect(cell, area, g),
            wider,
            "placing the cell again gives the window's rect"
        );
        // The refit keeps such a resized cell, so the window stays put.
        let rec = SnapRecord {
            rect: cell,
            placed: wider,
            edges,
            restore: None,
            output: None,
            resized: true,
        };
        assert_eq!(refit_target(&rec, area), Some(cell));
        // A right half resized from its inner (left) edge moves its window.
        let right = target_rect(SnapZone::Right, area);
        let placed = placed_rect(right, area, g);
        let moved = Rectangle::new(
            (placed.loc.x - 150, placed.loc.y).into(),
            (placed.size.w + 150, placed.size.h).into(),
        );
        let cell = cell_of(moved, edges_of(right, area), g);
        assert_eq!(cell, r(960 - 150, 32, 960 + 150, 1048));
        assert_eq!(placed_rect(cell, area, g), moved);
        // With the gap off the cell is the window's rect.
        assert_eq!(
            cell_of(moved, edges_of(right, area), SnapGap::default()),
            moved
        );
    }

    #[test]
    fn with_the_snap_gap_off_halves_and_quarters_go_edge_to_edge() {
        let area = r(0, 32, 1920, 1048);
        for zone in [
            SnapZone::Left,
            SnapZone::Right,
            SnapZone::TopLeft,
            SnapZone::TopRight,
            SnapZone::BottomLeft,
            SnapZone::BottomRight,
        ] {
            let cell = target_rect(zone, area);
            assert_eq!(
                placed_rect(cell, area, SnapGap::default()),
                cell,
                "{zone:?}"
            );
        }
        let left = placed_rect(target_rect(SnapZone::Left, area), area, SnapGap::default());
        let right = placed_rect(target_rect(SnapZone::Right, area), area, SnapGap::default());
        assert_eq!(left.loc.x + left.size.w, right.loc.x, "no gap between them");
        assert_eq!(
            (left.loc.x, right.loc.x + right.size.w),
            (0, 1920),
            "none at the edges"
        );
    }

    #[test]
    fn targets_split_the_work_area_exactly() {
        let area = r(0, 32, 1921, 1047);
        let l = target_rect(SnapZone::Left, area);
        let rr = target_rect(SnapZone::Right, area);
        assert_eq!(l.size.w + rr.size.w, 1921);
        assert_eq!(rr.loc.x, l.loc.x + l.size.w);
        let tl = target_rect(SnapZone::TopLeft, area);
        let bl = target_rect(SnapZone::BottomLeft, area);
        assert_eq!(tl.size.h + bl.size.h, 1047);
        assert_eq!(bl.loc.y, 32 + tl.size.h);
        assert_eq!(target_rect(SnapZone::Maximize, area), area);
        assert_eq!(
            edges_of(l, area),
            Edges {
                left: true,
                right: false,
                top: true,
                bottom: true
            }
        );
        assert_eq!(
            edges_of(target_rect(SnapZone::BottomRight, area), area),
            Edges {
                left: false,
                right: true,
                top: false,
                bottom: true
            }
        );
    }

    #[test]
    fn leftover_is_the_free_half_or_quarter() {
        let area = r(0, 0, 1000, 800);
        let left = target_rect(SnapZone::Left, area);
        assert_eq!(
            leftover(area, &[left]),
            Some(target_rect(SnapZone::Right, area))
        );
        let right = target_rect(SnapZone::Right, area);
        assert_eq!(leftover(area, &[right]), Some(left));
        assert_eq!(
            leftover(area, &[left, right]),
            None,
            "the screen is covered"
        );
        // One quarter: the side-by-side half next to it is free first.
        let tl = target_rect(SnapZone::TopLeft, area);
        assert_eq!(leftover(area, &[tl]), Some(right));
        // Then the quarter under it.
        assert_eq!(
            leftover(area, &[tl, right]),
            Some(target_rect(SnapZone::BottomLeft, area))
        );
        // Two quarters on top: the bottom half.
        let tr = target_rect(SnapZone::TopRight, area);
        assert_eq!(leftover(area, &[tl, tr]), Some(r(0, 400, 1000, 400)));
        // Three quarters: the last one.
        let bl = target_rect(SnapZone::BottomLeft, area);
        assert_eq!(
            leftover(area, &[tl, tr, bl]),
            Some(target_rect(SnapZone::BottomRight, area))
        );
    }

    #[test]
    fn a_snap_belongs_to_the_screen_its_rect_is_on() {
        let side = r(1920, 0, 1080, 1920);
        let main = r(0, 0, 1920, 1080);
        // Snapped onto the side screen; the client still has its big old size,
        // which only the centre test would see.
        let half = target_rect(SnapZone::Left, side);
        let snapped = [(half, Size::default())];
        assert_eq!(snap_covers(side, snapped), vec![half]);
        assert!(
            snap_covers(main, snapped).is_empty(),
            "it is not the main screen's"
        );
        // A minimum size bigger than the rect grows the cover; a smaller one does not.
        let wide = (half, Size::from((800, 10)));
        assert_eq!(snap_covers(side, [wide])[0].size, (800, half.size.h).into());
        let small = (half, Size::from((100, 100)));
        assert_eq!(snap_covers(side, [small]), vec![half]);
    }

    #[test]
    fn the_placeholder_is_not_blocked_by_its_own_tile() {
        let area = r(0, 0, 1000, 800);
        let space = target_rect(SnapZone::Right, area);
        let own: WinId = 7;
        let other: WinId = 8;
        // A Mixed layout tiled the new placeholder across the whole area.
        assert!(space_free(space, &[], &[(own, area)], Some(own)));
        assert!(
            !space_free(space, &[], &[(other, area)], Some(own)),
            "another tile blocks it"
        );
        assert!(
            !space_free(space, &[space], &[], Some(own)),
            "a snapped window blocks it"
        );
        assert!(space_free(
            space,
            &[target_rect(SnapZone::Left, area)],
            &[],
            None
        ));
    }

    #[test]
    fn the_grid_fits_its_panel_and_keeps_the_search_tile() {
        let space = r(960, 32, 960, 1048);
        for n in [0usize, 1, 2, 5, 9, 40, MAX_OFFERED] {
            let g = assist_grid(space, n);
            assert_eq!(g.cards.len(), g.windows + 1, "n = {n}");
            assert!(g.windows <= n);
            for (i, c) in g.cards.iter().enumerate() {
                assert!(
                    g.panel.contains_rect(*c),
                    "card {i} of {n} inside the panel"
                );
                assert!(c.size.w <= MAX_CARD_W);
                for d in &g.cards[i + 1..] {
                    assert!(!c.overlaps(*d), "cards do not overlap");
                }
            }
            if g.windows < n {
                assert!(
                    g.cards[0].size.w >= MIN_CARD_W,
                    "cards stay usable when some windows are left out"
                );
            }
        }
        assert_eq!(assist_grid(space, 3).windows, 3);
        assert!(assist_grid(space, MAX_OFFERED).windows < MAX_OFFERED);
    }

    #[test]
    fn a_quarter_still_gets_a_grid() {
        let g = assist_grid(r(0, 0, 640, 360), 4);
        assert!(!g.cards.is_empty());
        for c in &g.cards {
            assert!(g.panel.contains_rect(*c));
        }
    }

    #[test]
    fn pictures_shrink_to_fit_and_never_grow() {
        let area = r(0, 0, 200, 100);
        assert_eq!(fit_centred((400, 400).into(), area), r(50, 0, 100, 100));
        assert_eq!(fit_centred((50, 20).into(), area), r(75, 40, 50, 20));
    }

    #[test]
    fn long_titles_end_in_an_ellipsis() {
        assert_eq!(fit_label("Files", 200, 13.0), "Files");
        let s = fit_label("A very long window title that will not fit", 100, 13.0);
        assert!(s.ends_with('\u{2026}'));
        assert!(s.chars().count() <= 14);
    }

    #[test]
    fn only_floating_layouts_snap() {
        assert!(snaps_in(LayoutKind::Floating));
        assert!(snaps_in(LayoutKind::Mixed(
            crate::layout::tiled::TilingStrategy::Bsp
        )));
        assert!(snaps_in(LayoutKind::Chill));
        assert!(!snaps_in(LayoutKind::Tiled));
        assert!(!snaps_in(LayoutKind::Rio));
        assert!(!snaps_in(LayoutKind::Smeary(
            crate::layout::smeary::Axis::Horizontal
        )));
    }

    #[test]
    fn chill_snaps_without_the_assist() {
        assert!(
            !assists_in(LayoutKind::Chill),
            "the group fills the free space"
        );
        assert!(assists_in(LayoutKind::Floating));
        assert!(assists_in(LayoutKind::Mixed(
            crate::layout::tiled::TilingStrategy::Rows
        )));
        assert!(!assists_in(LayoutKind::Tiled), "no snap, no assist");
    }

    fn edges(left: bool, right: bool, top: bool, bottom: bool) -> Edges {
        Edges {
            left,
            right,
            top,
            bottom,
        }
    }

    #[test]
    fn only_edges_facing_the_open_screen_keep_a_snap_through_a_resize() {
        let (l, r, t, b) = (
            edges(true, false, false, false),
            edges(false, true, false, false),
            edges(false, false, true, false),
            edges(false, false, false, true),
        );
        let or = |a: Edges, c: Edges| {
            edges(
                a.left || c.left,
                a.right || c.right,
                a.top || c.top,
                a.bottom || c.bottom,
            )
        };
        let area = screen();
        // A left half: only its right edge faces the open screen.
        let left = edges_of(target_rect(SnapZone::Left, area), area);
        assert!(resize_keeps_snap(left, r));
        for other in [l, t, b, or(t, r), or(b, r), or(t, l), or(b, l)] {
            assert!(!resize_keeps_snap(left, other), "{other:?}");
        }
        // A right half: its left edge.
        let right = edges_of(target_rect(SnapZone::Right, area), area);
        assert!(resize_keeps_snap(right, l));
        assert!(
            !resize_keeps_snap(right, r)
                && !resize_keeps_snap(right, or(t, l))
                && !resize_keeps_snap(right, or(b, l))
        );
        // A top-left quarter: its right edge, its bottom edge and their corner.
        let quarter = edges_of(target_rect(SnapZone::TopLeft, area), area);
        assert!(
            resize_keeps_snap(quarter, r)
                && resize_keeps_snap(quarter, b)
                && resize_keeps_snap(quarter, or(b, r))
        );
        for other in [l, t, or(t, r), or(b, l), or(t, l)] {
            assert!(!resize_keeps_snap(quarter, other), "{other:?}");
        }
        // A bottom-right quarter: its left edge, its top edge and their corner.
        let quarter = edges_of(target_rect(SnapZone::BottomRight, area), area);
        assert!(resize_keeps_snap(quarter, or(t, l)));
        assert!(!resize_keeps_snap(quarter, or(b, l)) && !resize_keeps_snap(quarter, r));
        // Dragging no edge is no resize.
        assert!(!resize_keeps_snap(left, Edges::default()));
    }

    #[test]
    fn a_resized_snap_keeps_its_rect_until_a_screen_change_breaks_it() {
        let area = screen();
        let half = target_rect(SnapZone::Left, area);
        let wider = r(half.loc.x, half.loc.y, half.size.w + 300, half.size.h);
        let rec = |rect, resized| SnapRecord {
            rect,
            placed: rect,
            edges: edges_of(half, area),
            restore: None,
            output: None,
            resized,
        };
        // Resized from its inner edge: it stays as the user made it.
        assert_eq!(refit_target(&rec(wider, true), area), Some(wider));
        // A snap nobody resized always goes back to its half.
        assert_eq!(refit_target(&rec(wider, false), area), Some(half));
        // A taller bar leaves the resized rect off the border: it gets the half
        // of the new area again.
        let shorter = r(area.loc.x, area.loc.y + 40, area.size.w, area.size.h - 40);
        assert_eq!(
            refit_target(&rec(wider, true), shorter),
            Some(target_rect(SnapZone::Left, shorter))
        );
    }

    /// A primary screen, DP-3 at scale 1.25: 2048x1152 at (1080,1080), a
    /// 26 px menu bar that reserves its space, and a 70 px floating dock 8 px
    /// above the bottom edge that reserves none. Gives the work area and the dock.
    fn dp3() -> (crate::layout::LayoutArea, Rectangle<i32, Logical>) {
        use crate::layout::{clear_of_bars, BarEdge, LayoutArea};
        let menu = r(1080, 1080, 2048, 26);
        let dock = r(1080 + 1024 - 300, 1080 + 1152 - 8 - 70, 600, 70);
        let work = r(1080, 1106, 2048, 1126);
        let clear = clear_of_bars(work, &[(menu, BarEdge::Top), (dock, BarEdge::Bottom)]);
        (LayoutArea { rect: work, clear }, dock)
    }

    #[test]
    fn halves_and_quarters_stay_off_the_floating_dock() {
        let (area, dock) = dp3();
        assert_eq!(area.clear, r(1080, 1106, 2048, dock.loc.y - 1106));
        for zone in [
            SnapZone::Left,
            SnapZone::Right,
            SnapZone::TopLeft,
            SnapZone::TopRight,
            SnapZone::BottomLeft,
            SnapZone::BottomRight,
        ] {
            let t = zone_rect(zone, area);
            assert!(!t.overlaps(dock), "{zone:?} {t:?} covers the dock");
            assert!(area.clear.contains_rect(t), "{zone:?} {t:?}");
            // The snap still refits to itself in the area it was split from.
            assert_eq!(
                refit_rect(edges_of(t, area.clear), area.clear),
                Some(t),
                "{zone:?}"
            );
        }
        assert_eq!(
            zone_rect(SnapZone::Left, area),
            r(1080, 1106, 1024, dock.loc.y - 1106)
        );
        assert_eq!(
            zone_rect(SnapZone::BottomRight, area).loc.y
                + zone_rect(SnapZone::BottomRight, area).size.h,
            dock.loc.y
        );
        // The maximise is the ordinary one and fills the work area.
        assert_eq!(zone_rect(SnapZone::Maximize, area), area.rect);
    }

    #[test]
    fn a_screen_without_a_floating_dock_snaps_as_before() {
        // DP-1 and DP-2 have no dock: the clear area is the work area, and each
        // zone's rect is what `target_rect` gave before.
        for work in [r(0, 800, 1080, 1920), r(1080, 0, 1920, 1080)] {
            let area = crate::layout::LayoutArea::new(work);
            for zone in [
                SnapZone::Maximize,
                SnapZone::Left,
                SnapZone::Right,
                SnapZone::TopLeft,
                SnapZone::TopRight,
                SnapZone::BottomLeft,
                SnapZone::BottomRight,
            ] {
                assert_eq!(
                    zone_rect(zone, area),
                    target_rect(zone, work),
                    "{zone:?} on {work:?}"
                );
            }
        }
    }

    #[test]
    fn a_slot_keeps_its_id_and_bumps_only_on_change() {
        let mut slot = Slot::default();
        let (id1, c1) = slot.take(7);
        let (id2, c2) = slot.take(7);
        assert_eq!(id1, id2);
        assert_eq!(c1, c2, "nothing changed: no damage");
        let (id3, c3) = slot.take(8);
        assert_eq!(id1, id3);
        assert_ne!(c2, c3);
    }

    fn headless_renderer() -> Option<GlesRenderer> {
        use smithay::backend::allocator::gbm::GbmDevice;
        use smithay::backend::egl::{EGLContext, EGLDisplay};
        let node = std::fs::read_dir("/dev/dri")
            .ok()?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
            })?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(node)
            .ok()?;
        let gbm = GbmDevice::new(file).ok()?;
        // SAFETY: this test owns the device; nothing else drives it.
        let display = unsafe { EGLDisplay::new(gbm) }.ok()?;
        let context = EGLContext::new(&display).ok()?;
        unsafe { GlesRenderer::new(context) }.ok()
    }

    /// The rounded rectangle on a real GPU: filled inside, clear in the corner,
    /// the border drawn, and the colour premultiplied by its alpha.
    #[test]
    fn the_gl_round_rect_is_rounded_bordered_and_premultiplied() {
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::gles::GlesTexture;
        use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
        let Some(mut renderer) = headless_renderer() else {
            eprintln!("no GPU render node; skipping the GL rounded rectangle test");
            return;
        };
        let program = round_program(&mut renderer).expect("the shader compiles");
        let mut slot = Slot::default();
        let e = round_rect(
            &mut slot,
            &program,
            Rectangle::new((0.0, 0.0).into(), (64.0, 64.0).into()),
            1.0,
            [1.0, 0.0, 0.0, 0.5],
            [0.0, 0.0, 1.0, 1.0],
            4.0,
            16.0,
            1.0,
        )
        .expect("a visible rectangle");
        let mut out: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, (64, 64).into())
            .unwrap();
        {
            let mut target = renderer.bind(&mut out).unwrap();
            let mut tracker = OutputDamageTracker::new((64, 64), 1.0, Transform::Normal);
            tracker
                .render_output(&mut renderer, &mut target, 0, &[e], [0.0, 0.0, 0.0, 0.0])
                .unwrap();
        }
        let mapping = renderer
            .copy_texture(
                &out,
                Rectangle::from_size((64, 64).into()),
                Fourcc::Abgr8888,
            )
            .unwrap();
        let px: Vec<[u8; 4]> = renderer
            .map_texture(&mapping)
            .unwrap()
            .chunks_exact(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect();
        let at = |x: usize, y: usize| px[y * 64 + x];
        assert_eq!(at(0, 0)[3], 0, "the corner is clear");
        let mid = at(32, 32);
        assert!(
            (mid[3] as i32 - 128).abs() <= 2 && (mid[0] as i32 - 128).abs() <= 2 && mid[2] == 0,
            "half-alpha red, premultiplied: {mid:?}"
        );
        let edge = at(32, 1);
        assert!(
            edge[2] > 200 && edge[3] > 200 && edge[0] < 30,
            "the border is blue: {edge:?}"
        );
    }

    #[test]
    fn a_snap_holds_only_in_place_on_a_snapping_screen_and_floating() {
        let rect = r(0, 32, 960, 1048);
        assert!(snap_holds(Some(rect.loc), rect, true, true));
        assert!(
            !snap_holds(Some((5, 32).into()), rect, true, true),
            "moved since"
        );
        assert!(!snap_holds(None, rect, true, true), "not mapped");
        assert!(
            !snap_holds(Some(rect.loc), rect, false, true),
            "the screen went Tiled or Monocle"
        );
        assert!(
            !snap_holds(Some(rect.loc), rect, true, false),
            "a Mixed tile at the same origin"
        );
    }

    #[test]
    fn the_assist_closes_when_its_space_changes() {
        let area = r(0, 32, 1920, 1048);
        let left = target_rect(SnapZone::Left, area);
        let space = target_rect(SnapZone::Right, area);
        assert!(assist_fits(area, area, space, &[left], &[]));
        // A new exclusive bar on the right, or a resolution change.
        let narrower = r(0, 32, 1880, 1048);
        assert!(!assist_fits(narrower, area, space, &[left], &[]));
        // The assist's rect left its work area.
        assert!(!assist_fits(
            area,
            area,
            r(1500, 32, 960, 1048),
            &[left],
            &[]
        ));
        // A tile or another snapped window moved into the space.
        assert!(!assist_fits(area, area, space, &[left], &[(3, area)]));
        assert!(!assist_fits(area, area, space, &[left, space], &[]));
    }

    #[test]
    fn a_finished_fade_out_gets_one_frame_without_the_preview() {
        let now = Instant::now();
        let fade = Anim {
            from: (r(0, 0, 100, 100).to_f64(), 0.6),
            to: (r(0, 0, 100, 100).to_f64(), 0.0),
            since: now,
            ms: 90,
            curve: crate::easing::Curve::Smooth,
        };
        assert_eq!(fade.after_frame(now), (true, false), "still fading");
        let later = now + Duration::from_secs(10);
        assert_eq!(
            fade.after_frame(later),
            (true, true),
            "faded: it goes, and one more frame clears it"
        );
        let grown = Anim {
            to: (r(0, 0, 100, 100).to_f64(), 1.0),
            ..fade
        };
        assert_eq!(
            grown.after_frame(later),
            (false, false),
            "an armed preview stays and needs no frames"
        );
    }

    #[test]
    fn the_preview_eases_from_the_seed_to_the_target() {
        let now = Instant::now();
        let a = Anim {
            from: (seed_at(p(100.0, 100.0)), 0.0),
            to: (r(0, 0, 960, 1080).to_f64(), 1.0),
            since: now,
            ms: 180,
            curve: crate::easing::Curve::Smooth,
        };
        let (start, alpha0) = a.at(now);
        assert_eq!(start, seed_at(p(100.0, 100.0)));
        assert_eq!(alpha0, 0.0);
        let (end, alpha1) = a.at(now + Duration::from_secs(10));
        assert_eq!(end, r(0, 0, 960, 1080).to_f64());
        assert_eq!(alpha1, 1.0);
        assert!(!a.running(now + Duration::from_secs(10)));
    }
}
