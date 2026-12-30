//! The overview, GNOME's way: the window picker (stage 1) and the app grid
//! (stage 2) over a backdrop, with one continuous motion between them and the
//! desktop (stage 0).
//!
//! The compositor stops compositing the scene 1:1 while the overview shows and
//! draws, per output:
//!  - the backdrop: the wallpaper blurred once and dimmed by theme
//!    ([`crate::backdrop`]), or a flat grey while blur is off;
//!  - one CARD per workspace: the sharp wallpaper with that workspace's windows,
//!    rounded (GNOME's 30 px at full size, scaled with the card) with a soft
//!    shadow. In the window picker the current workspace is the big card under
//!    the strip with its windows spread out (the exposé), and its neighbours
//!    hang beside it at GNOME's spacing, scaled to 0.94. In the app grid all
//!    cards shrink into a row under the search field, 15% of the work area
//!    tall (GNOME's SMALL_WORKSPACE_RATIO), windows back where they are;
//!  - the strip of workspace thumbnails under the search field, which in the
//!    app grid fades out, shrinks to half and moves up by half its height;
//!  - the search field (type-to-search) in the picker; in the app grid the grid
//!    client's own field sits in the same place;
//!  - the Top/Overlay layers unscaled on top, the bars over the app grid client.
//!    The app grid client fades in and slides up from the bottom of the screen
//!    with the stage motion, drawn here so it never drifts from the cards.
//!
//! Every stage has a pose (where each card and thumbnail is, how far windows are
//! spread, what fades in). What is on screen is a blend of the three poses with
//! weights that sum to one; a stage change eases the weights from wherever they
//! are to the new stage in 250 ms with ease-out-quad (GNOME's
//! SIDE_CONTROLS_ANIMATION_TIME), so a change mid-way reverses from the current
//! picture and the desktop goes to the app grid directly, as in GNOME. Reduced
//! animations jump. Only the output the app grid client is on shows stage 2;
//! the others stay in the picker.
//!
//! Clicking a spread window focuses it and leaves; a thumbnail or a neighbour
//! switches workspaces; the backdrop, Esc or a Super tap leaves. In the app grid
//! the grid client owns the pointer below the bars; [`WorkspaceCore::grid_layout_info`]
//! tells it where the row's cards are, so it knows what a click or a dropped app
//! lands on.
//!
//! Driven via `org.workspacedesktop.Overview1` (Toggle / SetState / StateChanged /
//! GridLayout, see shell-bus-api.md) and a bare Super tap.

use std::sync::Arc;
use std::time::Duration;

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::{
    memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
    render_elements,
    solid::{SolidColorBuffer, SolidColorRenderElement},
    surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
    utils::{CropRenderElement, Relocate, RelocateRenderElement, RescaleRenderElement},
    Element, Id, Kind, RenderElement,
};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::{ImportAll, Renderer};
use smithay::desktop::{layer_map_for_output, Window};
use smithay::output::Output;
use smithay::utils::{
    Buffer as BufferCoords, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size, Transform,
};
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;

use crate::scene::Clipped;
use crate::state::WorkspaceCore;
#[cfg(test)]
use crate::workspace::WORKSPACE_COUNT;
use crate::ws_slide::DepartingSlot;

/// How long a stage change takes: GNOME's SIDE_CONTROLS_ANIMATION_TIME, used for
/// the desktop to picker zoom as well (overview.js ANIMATION_TIME is the same).
pub const ANIM: Duration = Duration::from_millis(250);

/// The app grid client's layer-surface namespace (workspace-grid sets it).
pub const GRID_NAMESPACE: &str = "workspace-grid";

/// Outer margin around everything, and the gap between workspace thumbnails.
const MARGIN: i32 = 24;

/// Which edge of the overview the workspace strip takes. `Top` is the GNOME row of
/// thumbnails. `Left` and `Right` stack them into a column beside a side bar, and the
/// workspace-switch slide then moves vertically so the motion matches the strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum StripEdge {
    #[default]
    Top,
    Left,
    Right,
}

impl StripEdge {
    pub fn vertical(self) -> bool {
        !matches!(self, StripEdge::Top)
    }

    /// `layout.workspaceStrip` values. `auto` (and anything unknown) is `None`:
    /// follow the bar.
    pub fn from_config(s: &str) -> Option<Self> {
        match s {
            "top" => Some(Self::Top),
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            _ => None,
        }
    }
}

/// `layout.workspaceStrip: "auto"`: a bar on a side edge puts the strip beside it
/// (left wins when both sides have one); otherwise the strip stays on top. Pure.
pub fn resolve_strip_edge(
    configured: Option<StripEdge>,
    bar_left: bool,
    bar_right: bool,
) -> StripEdge {
    if let Some(edge) = configured {
        return edge;
    }
    if bar_left {
        StripEdge::Left
    } else if bar_right {
        StripEdge::Right
    } else {
        StripEdge::Top
    }
}

/// Which corner of a screen a hot corner sits in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HotCorner {
    #[default]
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl HotCorner {
    pub const ALL: [HotCorner; 4] = [
        HotCorner::TopLeft,
        HotCorner::TopRight,
        HotCorner::BottomLeft,
        HotCorner::BottomRight,
    ];

    pub fn from_config(s: &str) -> Option<Self> {
        match s {
            "top-left" => Some(Self::TopLeft),
            "top-right" => Some(Self::TopRight),
            "bottom-left" => Some(Self::BottomLeft),
            "bottom-right" => Some(Self::BottomRight),
            _ => None,
        }
    }

    /// The key this corner has in `config.json`.
    pub fn config_name(self) -> &'static str {
        match self {
            Self::TopLeft => "top-left",
            Self::TopRight => "top-right",
            Self::BottomLeft => "bottom-left",
            Self::BottomRight => "bottom-right",
        }
    }

    /// Position in [`HotCorner::ALL`] and in [`HotCornerScreen::actions`].
    pub fn index(self) -> usize {
        self as usize
    }

    fn left(self) -> bool {
        matches!(self, Self::TopLeft | Self::BottomLeft)
    }

    fn top(self) -> bool {
        matches!(self, Self::TopLeft | Self::TopRight)
    }
}

/// Action run when the pointer enters the configured hot corner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HotCornerAction {
    #[default]
    Overview,
    AppGrid,
    ShowDesktop,
    Off,
}

impl HotCornerAction {
    pub fn from_config(s: &str) -> Option<Self> {
        match s {
            "overview" => Some(Self::Overview),
            "app-grid" => Some(Self::AppGrid),
            "show-desktop" => Some(Self::ShowDesktop),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// The `hotCorner` section of `config.json`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct HotCornerCfg {
    pub corner: HotCorner,
    pub action: HotCornerAction,
}

/// Parse the `hotCorner` object of a config document. Missing or unknown values
/// fall back to the defaults (`top-left`, `overview`).
pub fn parse_hot_corner_cfg(doc: &serde_json::Value) -> HotCornerCfg {
    let d = HotCornerCfg::default();
    let Some(hc) = doc.get("hotCorner").and_then(|v| v.as_object()) else {
        return d;
    };
    HotCornerCfg {
        corner: hc
            .get("corner")
            .and_then(|v| v.as_str())
            .and_then(HotCorner::from_config)
            .unwrap_or(d.corner),
        action: hc
            .get("action")
            .and_then(|v| v.as_str())
            .and_then(HotCornerAction::from_config)
            .unwrap_or(d.action),
    }
}

/// How many screens `hotCorner.screens` may list. Later entries are ignored.
pub const HOT_CORNER_MAX_SCREENS: usize = 16;
/// The longest connector name `hotCorner.screens` accepts.
pub const HOT_CORNER_MAX_NAME: usize = 64;

/// One screen's entry in `hotCorner.screens`: an action for each corner, in
/// [`HotCorner::ALL`] order. A corner the entry leaves out is off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HotCornerScreen {
    pub name: Box<str>,
    pub actions: [HotCornerAction; 4],
}

/// The whole `hotCorner` section: `corner` and `action` for the main screen,
/// and the per-screen maps.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HotCornersCfg {
    pub main: HotCornerCfg,
    pub screens: Vec<HotCornerScreen>,
}

impl HotCornersCfg {
    /// The action of each corner of the screen `name`. A listed screen uses only
    /// its own map. An unlisted main screen uses `corner` and `action`. Any other
    /// unlisted screen has no hot corners.
    pub fn actions_for(&self, name: &str, is_main: bool) -> [HotCornerAction; 4] {
        if let Some(screen) = self.screens.iter().find(|s| &*s.name == name) {
            return screen.actions;
        }
        let mut actions = [HotCornerAction::Off; 4];
        if is_main {
            actions[self.main.corner.index()] = self.main.action;
        }
        actions
    }
}

/// Parse the `hotCorner` section, `screens` included. A `screens` value that is
/// not an object, an entry that is not an object, and a connector name that is
/// empty or longer than [`HOT_CORNER_MAX_NAME`] are ignored. Unknown corner keys
/// are ignored, and a corner whose action is unknown is off. At most
/// [`HOT_CORNER_MAX_SCREENS`] entries are read.
pub fn parse_hot_corners(doc: &serde_json::Value) -> HotCornersCfg {
    let main = parse_hot_corner_cfg(doc);
    let mut screens = Vec::new();
    let map = doc
        .get("hotCorner")
        .and_then(|v| v.as_object())
        .and_then(|hc| hc.get("screens"))
        .and_then(|v| v.as_object());
    for (name, entry) in map.into_iter().flatten() {
        if screens.len() >= HOT_CORNER_MAX_SCREENS {
            break;
        }
        if name.is_empty() || name.len() > HOT_CORNER_MAX_NAME {
            continue;
        }
        let Some(corners) = entry.as_object() else {
            continue;
        };
        let mut actions = [HotCornerAction::Off; 4];
        for corner in HotCorner::ALL {
            if let Some(action) = corners
                .get(corner.config_name())
                .and_then(|v| v.as_str())
                .and_then(HotCornerAction::from_config)
            {
                actions[corner.index()] = action;
            }
        }
        screens.push(HotCornerScreen {
            name: name.as_str().into(),
            actions,
        });
    }
    HotCornersCfg { main, screens }
}

/// Read the `hotCorner` section, cached against `cfgwatch::generation`. An
/// `Arc`, so the read on every pointer motion copies nothing.
pub fn hot_corners_config() -> Arc<HotCornersCfg> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<Arc<HotCornersCfg>>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, |doc| {
        Arc::new(doc.map(parse_hot_corners).unwrap_or_default())
    })
}

const HOT_CORNER_TRIGGER: f64 = 2.0; // pointer pressed into the corner zone
const HOT_CORNER_REARM: f64 = 48.0; // retreat distance before the next trigger
/// Size of the square at a corner where motion onto another screen is held.
pub const HOT_CORNER_BARRIER_ZONE: i32 = 8;
/// Motion pushed toward the other screen that lets the pointer through.
pub const HOT_CORNER_PRESSURE: f64 = 100.0;
/// The pressure has to build up within this many milliseconds.
pub const HOT_CORNER_PRESSURE_MS: u32 = 1000;
/// A corner with another screen on one side fires along this share of the
/// real edge: 1/8 of the screen's width for the top or bottom edge, 1/8 of its
/// height for a side edge.
pub const HOT_CORNER_EDGE_SHARE: f64 = 1.0 / 8.0;

/// Where a hot corner fires.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HotCornerZone {
    /// The corner itself, within [`HOT_CORNER_TRIGGER`] px of both edges. For
    /// a corner on two real edges, and for one where screens meet on both
    /// sides.
    Corner,
    /// Another screen meets one side of the corner, so the pointer can cross
    /// there. The corner also fires while the pointer pushes against the real
    /// edge within `len` px of the corner. `along_x` is true for the top or
    /// bottom edge, false for a side edge.
    Edge { along_x: bool, len: f64 },
}

/// One live hot corner: a corner of a connected, non-mirror screen whose action
/// is not off. [`WorkspaceCore`] keeps a list of these and rebuilds it when the config
/// or the screens change, so pointer motion only walks this list.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveCorner {
    pub output: Arc<str>,
    pub geo: Rectangle<i32, Logical>,
    pub corner: HotCorner,
    pub action: HotCornerAction,
    /// Another screen touches this corner, so motion onto it is held here.
    pub barrier: bool,
    /// Where the corner fires.
    pub zone: HotCornerZone,
    /// The corner fired and the pointer has not left the re-arm zone yet.
    pub inside: bool,
    /// Pressure let the pointer through, and it has not left the re-arm zone
    /// yet. The barrier holds nothing until then.
    pub passed: bool,
    pressure: f64,
    pressure_since: Option<u32>,
}

impl ActiveCorner {
    pub fn new(
        output: Arc<str>,
        geo: Rectangle<i32, Logical>,
        corner: HotCorner,
        action: HotCornerAction,
        barrier: bool,
        zone: HotCornerZone,
    ) -> Self {
        Self {
            output,
            geo,
            corner,
            action,
            barrier,
            zone,
            inside: false,
            passed: false,
            pressure: 0.0,
            pressure_since: None,
        }
    }

    /// The corner's own pixel, in global coordinates.
    pub fn pixel(&self) -> Point<f64, Logical> {
        let x = if self.corner.left() {
            self.geo.loc.x
        } else {
            self.geo.loc.x + self.geo.size.w - 1
        };
        let y = if self.corner.top() {
            self.geo.loc.y
        } else {
            self.geo.loc.y + self.geo.size.h - 1
        };
        Point::from((x as f64, y as f64))
    }

    fn on_screen(&self, p: Point<f64, Logical>) -> bool {
        let g = self.geo.to_f64();
        (g.loc.x..g.loc.x + g.size.w).contains(&p.x) && (g.loc.y..g.loc.y + g.size.h).contains(&p.y)
    }

    fn in_zone(&self, p: Point<f64, Logical>) -> bool {
        let c = self.pixel();
        let zone = HOT_CORNER_BARRIER_ZONE as f64;
        (p.x - c.x).abs() < zone && (p.y - c.y).abs() < zone
    }

    fn reset_pressure(&mut self) {
        self.pressure = 0.0;
        self.pressure_since = None;
    }
}

/// The live hot corners on [`WorkspaceCore`] and the config they were built from.
#[derive(Debug)]
pub struct HotCorners {
    pub cfg: Option<Arc<HotCornersCfg>>,
    pub list: Vec<ActiveCorner>,
    /// The screens changed since the list was built. Set by
    /// `refresh_outputs_snapshot`, which runs after every change of screens.
    pub outputs_dirty: bool,
}

impl Default for HotCorners {
    fn default() -> Self {
        Self {
            cfg: None,
            list: Vec::new(),
            outputs_dirty: true,
        }
    }
}

/// One screen as [`effective_hot_corners`] sees it.
pub struct HotCornerScreenGeo<'a> {
    pub name: &'a str,
    pub geo: Rectangle<i32, Logical>,
    pub mirror: bool,
}

fn rects_overlap(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>) -> bool {
    a.loc.x < b.loc.x + b.size.w
        && b.loc.x < a.loc.x + a.size.w
        && a.loc.y < b.loc.y + b.size.h
        && b.loc.y < a.loc.y + a.size.h
}

/// Where `other` touches `corner` of `geo`: past the side edge at the corner
/// (`beside`, so the pointer can cross the left or right side there), past the
/// top or bottom edge (`beyond`), or only diagonally out. Each test is on the
/// barrier square just outside the corner. Pure.
pub fn hot_corner_neighbours(
    geo: Rectangle<i32, Logical>,
    corner: HotCorner,
    other: Rectangle<i32, Logical>,
) -> (bool, bool, bool) {
    let z = HOT_CORNER_BARRIER_ZONE;
    let (inside_x, outside_x) = if corner.left() {
        (geo.loc.x, geo.loc.x - z)
    } else {
        (geo.loc.x + geo.size.w - z, geo.loc.x + geo.size.w)
    };
    let (inside_y, outside_y) = if corner.top() {
        (geo.loc.y, geo.loc.y - z)
    } else {
        (geo.loc.y + geo.size.h - z, geo.loc.y + geo.size.h)
    };
    let square = |x: i32, y: i32| Rectangle::<i32, Logical>::new((x, y).into(), (z, z).into());
    (
        rects_overlap(square(outside_x, inside_y), other),
        rects_overlap(square(inside_x, outside_y), other),
        rects_overlap(square(outside_x, outside_y), other),
    )
}

/// Where a corner of `geo` fires, given whether another screen meets it
/// `beside` (past the side edge) and `beyond` (past the top or bottom edge).
/// One open side leaves the other edge real: the corner then fires along the
/// first [`HOT_CORNER_EDGE_SHARE`] of that edge. Pure.
pub fn hot_corner_zone(geo: Rectangle<i32, Logical>, beside: bool, beyond: bool) -> HotCornerZone {
    match (beside, beyond) {
        (true, false) => HotCornerZone::Edge {
            along_x: true,
            len: f64::from(geo.size.w) * HOT_CORNER_EDGE_SHARE,
        },
        (false, true) => HotCornerZone::Edge {
            along_x: false,
            len: f64::from(geo.size.h) * HOT_CORNER_EDGE_SHARE,
        },
        _ => HotCornerZone::Corner,
    }
}

/// The live hot corners for `screens` under `cfg`. `main` names the screen the
/// top-level `corner` and `action` apply to when `screens` does not list it.
/// Mirrors have no hot corners and are no one's neighbour: they show their
/// source's pixels.
pub fn effective_hot_corners(
    cfg: &HotCornersCfg,
    screens: &[HotCornerScreenGeo<'_>],
    main: Option<&str>,
) -> Vec<ActiveCorner> {
    let mut list = Vec::new();
    for screen in screens.iter().filter(|s| !s.mirror) {
        if screen.geo.size.w <= 0 || screen.geo.size.h <= 0 {
            continue;
        }
        let actions = cfg.actions_for(screen.name, main == Some(screen.name));
        for corner in HotCorner::ALL {
            let action = actions[corner.index()];
            if action == HotCornerAction::Off {
                continue;
            }
            let (mut beside, mut beyond, mut diagonal) = (false, false, false);
            for o in screens
                .iter()
                .filter(|o| !o.mirror && o.name != screen.name)
            {
                let (b, e, d) = hot_corner_neighbours(screen.geo, corner, o.geo);
                beside |= b;
                beyond |= e;
                diagonal |= d;
            }
            let barrier = beside || beyond || diagonal;
            let zone = hot_corner_zone(screen.geo, beside, beyond);
            list.push(ActiveCorner::new(
                screen.name.into(),
                screen.geo,
                corner,
                action,
                barrier,
                zone,
            ));
        }
    }
    list
}

/// Where motion from `from` by `delta` leaves `geo`, clamped onto its last
/// pixel row and column, and the share of `delta` used up getting there.
/// `from` must be on `geo`.
pub(crate) fn hot_corner_exit(
    geo: Rectangle<i32, Logical>,
    from: Point<f64, Logical>,
    delta: Point<f64, Logical>,
) -> (Point<f64, Logical>, f64) {
    let g = geo.to_f64();
    let (x0, y0) = (g.loc.x, g.loc.y);
    let (x1, y1) = (g.loc.x + g.size.w, g.loc.y + g.size.h);
    let mut t: f64 = 1.0;
    if delta.x < 0.0 {
        t = t.min((x0 - from.x) / delta.x);
    } else if delta.x > 0.0 {
        t = t.min((x1 - from.x) / delta.x);
    }
    if delta.y < 0.0 {
        t = t.min((y0 - from.y) / delta.y);
    } else if delta.y > 0.0 {
        t = t.min((y1 - from.y) / delta.y);
    }
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let exit = Point::from((
        (from.x + delta.x * t).clamp(x0, (x1 - 1.0).max(x0)),
        (from.y + delta.y * t).clamp(y0, (y1 - 1.0).max(y0)),
    ));
    (exit, t)
}

/// The barrier at one corner for a relative motion from `from` by `delta`,
/// where `to` is where the pointer would land. Returns the corner pixel when the
/// pointer is held there. The pointer is held when it moves off this screen onto
/// another one through the barrier square. The motion past the screen edge,
/// toward the other screen, adds up, and [`HOT_CORNER_PRESSURE`] of it within
/// [`HOT_CORNER_PRESSURE_MS`] lets it through. After that the barrier holds
/// nothing until the pointer is more than the re-arm distance from the corner.
pub fn hot_corner_barrier_step(
    c: &mut ActiveCorner,
    from: Point<f64, Logical>,
    delta: Point<f64, Logical>,
    to: Point<f64, Logical>,
    now_ms: u32,
) -> Option<Point<f64, Logical>> {
    let pixel = c.pixel();
    if c.passed {
        let far =
            (to.x - pixel.x).abs() > HOT_CORNER_REARM || (to.y - pixel.y).abs() > HOT_CORNER_REARM;
        // NaN compares false either way, so it keeps the barrier open.
        if !far {
            return None;
        }
        c.passed = false;
    }
    if !c.barrier || c.action == HotCornerAction::Off {
        return None;
    }
    if !delta.x.is_finite() || !delta.y.is_finite() || !c.on_screen(from) || c.on_screen(to) {
        if !c.in_zone(to) {
            c.reset_pressure();
        }
        return None;
    }
    let (exit, used) = hot_corner_exit(c.geo, from, delta);
    if !c.in_zone(exit) {
        c.reset_pressure();
        return None;
    }
    let fresh = c
        .pressure_since
        .is_some_and(|since| now_ms.wrapping_sub(since) <= HOT_CORNER_PRESSURE_MS);
    if !fresh {
        c.pressure = 0.0;
        c.pressure_since = Some(now_ms);
    }
    // Only the part of the motion past the edge pushes on the barrier, so a
    // fast move into the corner is held too.
    let past = 1.0 - used;
    let out_x = if c.corner.left() { -delta.x } else { delta.x };
    let out_y = if c.corner.top() { -delta.y } else { delta.y };
    c.pressure += (out_x.max(0.0) + out_y.max(0.0)) * past;
    if c.pressure >= HOT_CORNER_PRESSURE {
        c.passed = true;
        c.reset_pressure();
        return None;
    }
    Some(pixel)
}

/// Run every live corner for one pointer motion to `to`. `relative` is the
/// position before the motion and its delta, for relative pointers; the barrier
/// applies to those only, since an absolute device puts the pointer where the
/// user points. `guarded` is a pointer grab or a system modal: no barrier and no
/// action then, though the trigger hysteresis still follows the pointer.
/// Returns where the pointer goes and the index of the corner that fired.
pub fn hot_corner_motion(
    corners: &mut [ActiveCorner],
    to: Point<f64, Logical>,
    relative: Option<(Point<f64, Logical>, Point<f64, Logical>)>,
    now_ms: u32,
    guarded: bool,
) -> (Point<f64, Logical>, Option<usize>) {
    let mut pos = to;
    if let Some((from, delta)) = relative.filter(|_| !guarded) {
        for c in corners.iter_mut() {
            if let Some(held) = hot_corner_barrier_step(c, from, delta, to, now_ms) {
                pos = held;
                break;
            }
        }
    }
    let mut fired = None;
    for (i, c) in corners.iter_mut().enumerate() {
        // Along a real edge the motion has to push against it. An absolute
        // device cannot push past an edge, so reaching it is enough.
        let pushing = match (c.zone, relative) {
            (HotCornerZone::Edge { along_x, .. }, Some((_, d))) => {
                let out = match (along_x, c.corner.top(), c.corner.left()) {
                    (true, true, _) => -d.y,
                    (true, false, _) => d.y,
                    (false, _, true) => -d.x,
                    (false, _, false) => d.x,
                };
                out > 0.0
            }
            _ => true,
        };
        if hot_corner_step_in(pos, c.geo, c.corner, c.zone, pushing, &mut c.inside)
            && fired.is_none()
        {
            fired = Some(i);
        }
    }
    (pos, fired.filter(|_| !guarded))
}

/// Advance hot-corner hysteresis for `pos` against `geo` and `corner`.
/// Returns `true` only on entering the trigger zone. Points outside `geo`
/// (including another output) never trigger and re-arm `inside`.
#[cfg(test)]
pub fn hot_corner_step(
    pos: Point<f64, Logical>,
    geo: Rectangle<i32, Logical>,
    corner: HotCorner,
    inside: &mut bool,
) -> bool {
    hot_corner_step_in(pos, geo, corner, HotCornerZone::Corner, true, inside)
}

/// [`hot_corner_step`] for a corner that fires in `zone`. The corner square
/// fires as always. The rest of an [`HotCornerZone::Edge`] fires only while
/// `pushing` (the motion presses against that real edge), so a pointer that
/// slides along the edge or passes near the corner does not set it off. The
/// pointer re-arms once it is more than [`HOT_CORNER_REARM`] px past the zone.
pub fn hot_corner_step_in(
    pos: Point<f64, Logical>,
    geo: Rectangle<i32, Logical>,
    corner: HotCorner,
    zone: HotCornerZone,
    pushing: bool,
    inside: &mut bool,
) -> bool {
    let w = geo.size.w as f64;
    let h = geo.size.h as f64;
    if w <= 0.0 || h <= 0.0 {
        *inside = false;
        return false;
    }
    let lx = pos.x - geo.loc.x as f64;
    let ly = pos.y - geo.loc.y as f64;
    let on_output = (0.0..w).contains(&lx) && (0.0..h).contains(&ly);
    if !on_output {
        *inside = false;
        return false;
    }
    let (dx, dy) = match corner {
        HotCorner::TopLeft => (lx, ly),
        HotCorner::TopRight => (w - lx, ly),
        HotCorner::BottomLeft => (lx, h - ly),
        HotCorner::BottomRight => (w - lx, h - ly),
    };
    // How far the zone reaches from the corner along x and along y.
    let (reach_x, reach_y) = match zone {
        HotCornerZone::Corner => (HOT_CORNER_TRIGGER, HOT_CORNER_TRIGGER),
        HotCornerZone::Edge { along_x: true, len } => {
            (len.max(HOT_CORNER_TRIGGER), HOT_CORNER_TRIGGER)
        }
        HotCornerZone::Edge {
            along_x: false,
            len,
        } => (HOT_CORNER_TRIGGER, len.max(HOT_CORNER_TRIGGER)),
    };
    if *inside {
        let past = |d: f64, reach: f64| d > reach - HOT_CORNER_TRIGGER + HOT_CORNER_REARM;
        if past(dx, reach_x) || past(dy, reach_y) {
            *inside = false;
        }
        return false;
    }
    let in_corner = dx <= HOT_CORNER_TRIGGER && dy <= HOT_CORNER_TRIGGER;
    let on_edge = pushing && dx <= reach_x && dy <= reach_y;
    if in_corner || on_edge {
        *inside = true;
        return true;
    }
    false
}

/// Target Overview1 stage for stage-based hot-corner actions.
pub fn hot_corner_stage_target(action: HotCornerAction, current_stage: u32) -> Option<u32> {
    match action {
        HotCornerAction::Overview => Some(if current_stage != 0 { 0 } else { 1 }),
        HotCornerAction::AppGrid => Some(if current_stage == 2 { 0 } else { 2 }),
        HotCornerAction::ShowDesktop | HotCornerAction::Off => None,
    }
}

/// Windows the Show desktop hot-corner action hid, with the screen and the
/// workspace (stable id) it hid them on. The next corner visit on that same
/// screen and workspace restores them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShowDesktopBatch {
    pub output: String,
    pub workspace: u64,
    pub ids: Vec<u32>,
}

impl ShowDesktopBatch {
    /// Drop `id` from the batch, for a window restored some other way (the dock,
    /// the taskbar, `Windows1`). Returns true once no id is left.
    pub fn forget(&mut self, id: u32) -> bool {
        self.ids.retain(|&i| i != id);
        self.ids.is_empty()
    }
}

/// The window ids a Show desktop corner visit on `output` should restore.
/// Empty, so the visit hides instead, when the batch belongs to another screen
/// or workspace, when any window is still mapped on that screen's active
/// workspace (`any_visible`: Show desktop shows the desktop first), or when none
/// of the batch is still minimised.
pub fn show_desktop_restore_ids(
    saved: Option<&ShowDesktopBatch>,
    output: &str,
    active_ws: u64,
    any_visible: bool,
    still_minimized: impl Fn(u32) -> bool,
) -> Vec<u32> {
    match saved {
        Some(b) if !any_visible && b.output == output && b.workspace == active_ws => b
            .ids
            .iter()
            .copied()
            .filter(|&id| still_minimized(id))
            .collect(),
        _ => Vec::new(),
    }
}

/// A shell bar or dash, including bars that hide at the edge.
fn is_shell_bar(namespace: &str) -> bool {
    namespace.starts_with("workspace-bar:")
        || namespace.starts_with("workspace-dash:")
        || crate::reveal::parse(namespace).is_some()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarSide {
    Left,
    Right,
}

/// Which side edge a layer surface hangs on, from its anchor: left without right
/// is a left bar, right without left a right bar, provided the surface either
/// spans the height (top and bottom too) or floats free of both. A bar anchored
/// to one corner (top and left) is a horizontal bar sitting at that corner, not
/// a side bar. Anything else (top, bottom, all edges, none) is not a side bar.
fn side_anchor(layer: &smithay::desktop::LayerSurface) -> Option<BarSide> {
    use smithay::wayland::shell::wlr_layer::LayerSurfaceCachedState;
    if let Some((_, edge, _)) = crate::reveal::parse(layer.namespace()) {
        return side_of_anchor(edge);
    }
    let anchor = smithay::wayland::compositor::with_states(layer.wl_surface(), |states| {
        states
            .cached_state
            .get::<LayerSurfaceCachedState>()
            .current()
            .anchor
    });
    side_of_anchor(anchor)
}

/// The anchor rule behind [`side_anchor`], on the raw anchor so it can be tested.
fn side_of_anchor(anchor: smithay::wayland::shell::wlr_layer::Anchor) -> Option<BarSide> {
    use smithay::wayland::shell::wlr_layer::Anchor;
    let vertical_ok = anchor.contains(Anchor::TOP) == anchor.contains(Anchor::BOTTOM);
    if !vertical_ok {
        return None;
    }
    match (
        anchor.contains(Anchor::LEFT),
        anchor.contains(Anchor::RIGHT),
    ) {
        (true, false) => Some(BarSide::Left),
        (false, true) => Some(BarSide::Right),
        _ => None,
    }
}

/// The chrome around one output's overview scene: how far each edge is covered by
/// a bar or dash the scene must stay clear of, and which edge the strip takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Chrome {
    pub top: i32,
    pub bottom: i32,
    pub left: i32,
    pub right: i32,
    pub strip: StripEdge,
}

#[cfg(test)]
impl Chrome {
    /// A strip on `edge` with nothing else in the way (tests).
    pub fn on(edge: StripEdge) -> Self {
        Self {
            strip: edge,
            ..Self::default()
        }
    }
}
const THUMB_GAP: i32 = 16;
/// Gap between spread windows (and to the spread area's edges).
const SPREAD_GAP: i32 = 24;
/// Diameter of a miniature's close button (GNOME puts one on every overview
/// window; user request). Kept small enough not to cover tiny previews.
const CLOSE_BTN: i32 = 26;
/// Logical size of each window preview's app icon in the overview picker.
const WIN_ICON: i32 = 36;
/// How far the app icon hangs below the preview's bottom edge.
const WIN_ICON_OVERHANG: i32 = WIN_ICON / 3;
/// Extra padding around the app icon for its soft drop shadow.
const WIN_ICON_SHADOW_PAD: i32 = 6;
/// Vertical gap between the bottom of the app icon and the name pill.
const WIN_LABEL_GAP: i32 = 4;
/// Logical height of the rounded window name pill.
const WIN_LABEL_H: i32 = 24;
/// Horizontal padding inside each side of the window name pill.
const WIN_LABEL_PAD_X: i32 = 10;
/// Minimum logical width of the window name pill when space permits.
const WIN_LABEL_MIN_W: i32 = 48;
/// Maximum logical width of the window name pill.
const WIN_LABEL_MAX_W: i32 = 240;
/// Font size in logical pixels for the window name pill.
const WIN_LABEL_FONT: f32 = 13.0;
/// Total height reserved below a preview for its icon overhang and name pill.
const WIN_CHROME_BELOW: i32 = WIN_ICON_OVERHANG + WIN_LABEL_GAP + WIN_LABEL_H;
/// Minimum preview width and height required to draw its icon and name pill.
const WIN_CHROME_MIN_PREVIEW: i32 = WIN_ICON * 2;
/// Maximum characters kept from a window title or app name before shaping.
const MAX_WIN_LABEL_CHARS: usize = 160;
/// Hard bound on cached per-window overview label rasters.
const MAX_WIN_LABELS: usize = 64;
/// The time that new name pills may take in one picture while the overview moves.
const PILL_TIME: Duration = Duration::from_millis(2);
/// Name pills and small shapes stay this long after the overview has closed, for the next
/// time it opens.
const CHROME_KEEP: Duration = Duration::from_secs(300);
/// Most distinct window icons looked up in one overview frame, strictly below
/// `IconCache`'s 128-entry cap so huge window counts cannot thrash the cache.
const MAX_OVERVIEW_WINDOW_ICONS: usize = 64;
/// Per-window element tags for stable `ThumbIds` re-identification.
const WIN_TAG_ICON: u8 = 1;
const WIN_TAG_SHADOW: u8 = 2;
/// Ring width around a workspace thumbnail.
const RING_W: i32 = 2;

/// The flat backdrop per theme, used while blur is off (software GL, `shell.blur`
/// false, or the frame-time guard): close to the wallpaper's fallback fills, dark
/// `#1b1d22` / light `#d7dade`, a step apart so the card edge reads.
const BACKDROP_DARK: [f32; 3] = [0.13, 0.14, 0.16];
const BACKDROP_LIGHT: [f32; 3] = [0.78, 0.80, 0.83];
/// How much the blurred backdrop keeps of the wallpaper's brightness per theme.
/// The dark theme dims it more, like GNOME's dark overview; the light one less.
const BACKDROP_DIM_DARK: f32 = 0.55;
const BACKDROP_DIM_LIGHT: f32 = 0.72;
/// The desktop without a wallpaper: the wallpaper program's own fallback colours,
/// `#1b1d22` and `#d7dade`. The overview's cards and the bare screen both show it,
/// so that a missing wallpaper does not change its colour on the way in and out.
const FILL_DARK: [f32; 4] = [0.106, 0.114, 0.133, 1.0];
const FILL_LIGHT: [f32; 4] = [0.843, 0.855, 0.871, 1.0];
/// Thumbnail ring colours: the active workspace gets the shell accent
/// (crate::accent, like the active stack tab), the rest a low-contrast outline.
/// Ring while a dragged window hovers the thumbnail (drop target feedback).
const RING_DROP: [f32; 4] = [0.25, 0.85, 0.45, 1.0];
const RING_IDLE_DARK: [f32; 4] = [0.32, 0.34, 0.38, 1.0];
const RING_IDLE_LIGHT: [f32; 4] = [0.58, 0.60, 0.64, 1.0];

// --- GNOME proportions ----------------------------------------------------------------
// From gnome-shell js/ui/overviewControls.js, workspacesView.js and workspace.js.

/// The app grid's row of workspaces: this share of the work area's height.
const SMALL_WORKSPACE_RATIO: f32 = 0.15;
/// The vertical spacing between the overview's parts: this share of the work area's height.
const VERTICAL_SPACING_RATIO: f32 = 0.02;
/// Room kept free under the picker's card when no dash is there. GNOME's dash
/// takes up to 16% of the screen (DASH_MAX_HEIGHT_RATIO) and about half that with
/// its default icons; the user's own bars stay where they are, so the card keeps
/// that half clear with or without a dash.
const DASH_STANDIN_RATIO: f32 = 0.08;
/// The gap between neighbouring workspaces, smallest and largest.
const WORKSPACE_MIN_SPACING: f32 = 24.0;
const WORKSPACE_MAX_SPACING: f32 = 80.0;
/// Workspaces other than the current one are drawn this much smaller.
const WORKSPACE_INACTIVE_SCALE: f32 = 0.94;
/// A card's corner radius at full size (BACKGROUND_CORNER_RADIUS_PIXELS); a card
/// shrinks it with itself.
const CARD_RADIUS: f32 = 30.0;
/// The smallest radius a card gets, so the app grid's small cards stay rounded.
const CARD_RADIUS_MIN: f32 = 8.0;
/// The thumbnail strip in the app grid shrinks to this (and fades out).
const GRID_STRIP_SCALE: f32 = 0.5;

// --- type-to-search ------------------------------------------------------------------
/// Accent ring width around the keyboard-selected search match.
const SEARCH_RING_W: i32 = 3;
/// App result label colour per theme.
const SEARCH_TEXT_DARK: [u8; 3] = [236, 238, 241];
const SEARCH_TEXT_LIGHT: [u8; 3] = [28, 30, 34];
/// The card behind all search results (RGBA, straight alpha).
const RESULTS_CARD_DARK: [f32; 4] = [0.11, 0.11, 0.13, 0.88];
const RESULTS_CARD_LIGHT: [f32; 4] = [0.97, 0.97, 0.98, 0.92];
/// Text opacity on the results card: the group headers and the subtitles are
/// fainter than the titles, but still WCAG AA on the card over any wallpaper
/// (`results_card_contrast`).
const SEARCH_HEADER_ALPHA: f32 = 0.75;
const SEARCH_SUBTITLE_ALPHA: f32 = 0.7;
/// The search field's nominal width (clamped to the output). Its height and
/// look come from workspace-theme/search-field.json (crate::searchfield), which the
/// app grid's field reads too.
const SEARCH_PILL_W: i32 = 360;

// The app-results row under the search pill (GNOME's overview search): icon
// tiles with labels, first/selected one highlighted.
const APP_TILE_W: i32 = 104;
const APP_ICON: i32 = 48;
const APP_LABEL_H: i32 = 18;
const APP_LABEL_FONT: f32 = 13.0;
const APP_GAP: i32 = 12;
const APP_TILE_PAD: i32 = 8;

render_elements! {
    /// Everything an overview frame is made of. Ordered front-to-back by the builder.
    pub OverviewElement<=GlesRenderer>;
    /// A piece of the workspace scene (a window or wallpaper surface), scaled and
    /// cropped into a card or a thumbnail.
    Scene = Wrapped,
    /// Backdrop + thumbnail rings.
    Chrome = SolidColorRenderElement,
    /// An unscaled 1:1 surface: Top/Overlay layer chrome (the bar).
    Layer = WaylandSurfaceRenderElement<GlesRenderer>,
    /// Rasterized text and small rasters (the search pill, icons, buttons).
    Text = MemoryRenderBufferRenderElement<GlesRenderer>,
    /// A COPY of a surface that also renders elsewhere this frame (a card or a
    /// thumbnail): re-identified so the damage tracker sees two distinct elements
    /// instead of one element flip-flopping between rects.
    Thumb = ReId<Wrapped>,
    /// A flat corner patch of a card, one raster shared by every card.
    Patch = ReId<MemoryRenderBufferRenderElement<GlesRenderer>>,
    /// The blurred backdrop, or one of its corner patches.
    Backdrop = crate::backdrop::BackdropElement,
    /// One band of a card's shadow.
    Shadow = crate::backdrop::ShadowElement,
    /// The window that moves along with a workspace slide.
    Moving = crate::scene::SceneElement,
    /// A per-workspace wallpaper's copy in its card.
    Snapshot = crate::backdrop::SnapshotElement,
    /// The ring around the search's selected window.
    Round = crate::snap::RoundRect,
    /// The live picture of an AI workspace.
    Picture = crate::agent_watch::Picture,
}

/// Wraps a render element under a DIFFERENT stable [`Id`]. The whole point of the
/// overview's "one render per surface per frame" rule was that duplicate ids make
/// damage attribution ambiguous — this removes the ambiguity instead of the
/// duplicate, so workspace thumbnails can always show their content even while the
/// same surface renders in the tile or as a neighbor peek (user report: neighbor
/// thumbs rendered as empty panels). Commit counters forward, so real surface
/// damage still propagates to the copy.
#[derive(Debug)]
pub struct ReId<E> {
    id: Id,
    inner: E,
}

impl<E> ReId<E> {
    pub fn new(id: Id, inner: E) -> Self {
        Self { id, inner }
    }
}

impl<E: Element> Element for ReId<E> {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }
    fn location(&self, scale: Scale<f64>) -> Point<i32, Physical> {
        self.inner.location(scale)
    }
    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.inner.src()
    }
    fn transform(&self) -> Transform {
        self.inner.transform()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
    }
    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        self.inner.opaque_regions(scale)
    }
    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }
    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl<R, E> RenderElement<R> for ReId<E>
where
    R: Renderer,
    E: RenderElement<R>,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        self.inner.draw(frame, src, dst, damage, opaque_regions)
    }
    fn underlying_storage(
        &self,
        renderer: &mut R,
    ) -> Option<smithay::backend::renderer::element::UnderlyingStorage<'_>> {
        self.inner.underlying_storage(renderer)
    }
}

// --- state ---------------------------------------------------------------------------

/// What a set of flat corner patches was drawn for: radius, colour bits, buffer scale.
type PatchKey = (i32, [u32; 3], i32);

/// The selection card's cache key: width, height, dark theme, accent.
type SelCardKey = (i32, i32, bool, crate::accent::Key);

/// The flat pieces of one screen's overview. A buffer that changes its size counts
/// as changed, so screens of different sizes would redraw each other all the time
/// if they shared one.
#[derive(Default)]
struct Solids {
    backdrop: SolidColorBuffer,
    /// Full-screen dim while a query is live (GNOME darkens behind results).
    search_dim: SolidColorBuffer,
    /// A ring and a fill for each workspace of the strip.
    rings: Vec<SolidColorBuffer>,
    fills: Vec<SolidColorBuffer>,
    /// Base fills behind each card's wallpaper.
    card_fills: Vec<SolidColorBuffer>,
}

/// Persistent buffers so every chrome render element keeps a STABLE id across frames
/// (correct damage tracking).
#[derive(Default)]
pub struct OverviewChrome {
    /// The flat pieces by screen.
    solids: std::collections::HashMap<String, Solids>,
    /// Type-to-search chrome: the accent ring behind the selected match.
    /// Persistent so its render-element id stays stable per frame.
    search_ring: crate::snap::Slot,
    /// Rounded selection card raster, keyed by (w, h, dark, accent).
    sel_round: Option<(SelCardKey, MemoryRenderBuffer)>,
    /// The rounded square an app tile shows while its icon is still loading,
    /// keyed by (theme, buffer scale) so it is as sharp as the icon after it.
    /// One per scale, so screens of different scales do not redraw it in
    /// turn every frame; entries for the other theme are dropped.
    icon_placeholder: Vec<((bool, i32), MemoryRenderBuffer)>,
    /// Flat inverse-rounded corner patches (TL, TR, BL, BR) in the backdrop
    /// colour, for the flat backdrop. Keyed by (radius, colour, buffer scale);
    /// a card's radius changes with its size, so a few are kept.
    corner_rasters: Vec<(PatchKey, [MemoryRenderBuffer; 4])>,
    /// Stable ids for the flat patches, four per card (one raster serves every
    /// card, so each drawn copy needs its own id).
    patch_ids: Vec<Id>,
    /// Close-button rasters (circle + glyph), one slot per on-screen button so
    /// each render element keeps a stable id. A slot holds the rest look and,
    /// once a pointer has been over it, the hover look. A hover change switches
    /// which buffer the slot draws, so only that button's square is damaged,
    /// and two screens drawing the same slot index never rebuild it.
    close_btns: Vec<CloseSlot>,
    /// Rounded square placeholder for a window preview icon while loading,
    /// keyed by theme and buffer scale.
    win_icon_placeholder: Vec<((bool, i32), MemoryRenderBuffer)>,
    /// Soft drop shadow drawn behind each window preview icon, keyed by theme
    /// and buffer scale.
    win_icon_shadow: Vec<((bool, i32), MemoryRenderBuffer)>,
}

impl OverviewChrome {
    /// Drop raster buffers cached only while the overview is visible so an
    /// idle desktop does not retain overview corner patches and button rasters.
    pub(crate) fn clear_idle_rasters(&mut self) {
        self.sel_round = None;
        self.icon_placeholder.clear();
        self.corner_rasters.clear();
        self.close_btns.clear();
        self.win_icon_placeholder.clear();
        self.win_icon_shadow.clear();
        self.solids.clear();
    }
}

/// What an overview drag carries.
#[derive(Clone)]
pub enum Dragged {
    Window(Window),
    /// A window of an AI workspace, out of its picture in the row.
    Agent(crate::agent_desk::AgentPick),
}

/// A live window drag inside the overview: press on a window miniature (tile or a
/// thumbnail), cross the slop threshold, drop on a workspace to move it there.
#[derive(Clone)]
pub struct OverviewDrag {
    pub what: Dragged,
    /// Where the press landed (drag starts only past DRAG_SLOP from here).
    pub press: Point<f64, Logical>,
    /// Current cursor position (the ghost follows it).
    pub pos: Point<f64, Logical>,
    /// The frame `press`/`pos` live in: global origin + size of the output the
    /// cursor is on (re-based when the cursor crosses outputs mid-drag). Every
    /// consumer (ghost, drop feedback, release hit-test) uses THIS frame — the
    /// press stored output-local while motion wrote global before (bot review).
    pub origin: Point<i32, Logical>,
    pub out_size: Size<i32, Logical>,
    /// Name of the output `origin`/`out_size` describe, i.e. the one the cursor is on.
    /// `pos` is only meaningful there, so anything drawn FROM it — the ghost, the drop
    /// ring — must be emitted for this output alone. Without it every output rendered
    /// its own copy at the same output-LOCAL coordinates, so a three-monitor session
    /// drew three ghosts moving in lockstep (user report: "duplicates of the tiny
    /// thumbnail"). Re-based together with the geometry when the cursor crosses.
    pub output: String,
    /// True once the slop threshold was crossed — before that a release is a CLICK
    /// (thumb switch / tile-or-backdrop close), after it a release is a DROP.
    pub started: bool,
    /// What the press landed on (drives the release-as-click action).
    pub hit: OverviewHit,
}

/// Pointer travel (px) that turns a press into a drag instead of a click.
pub const DRAG_SLOP: f64 = 6.0;

/// One output's thumbnail-copy ids: (workspace index, original element id) to
/// the id its thumb copy renders under. Kept across frames so the damage tracker
/// sees quiescent thumbs as unchanged.
#[derive(Default)]
pub struct ThumbIds {
    ids: std::collections::HashMap<(usize, Id), Id>,
    /// The keys touched this frame, for pruning at [`Self::end_frame`]. Kept as a
    /// field so the set is not reallocated every frame.
    used: std::collections::HashSet<(usize, Id)>,
    /// Stable ids for shared window chrome buffers such as app icons and shadows,
    /// keyed by tag, window id, and underlying buffer id.
    win_ids: std::collections::HashMap<(u8, u64, Id), Id>,
    win_used: std::collections::HashSet<(u8, u64, Id)>,
}

impl ThumbIds {
    /// The id the thumb copy of `orig` on workspace `ws` renders under: the same
    /// one every frame while the element keeps rendering.
    pub fn id_for(&mut self, ws: usize, orig: &Id) -> Id {
        let key = (ws, orig.clone());
        self.used.insert(key.clone());
        self.ids.entry(key).or_insert_with(Id::new).clone()
    }

    /// Stable element id for a shared buffer drawn for `win` under `tag`, so two
    /// windows of the same app never reuse the same Smithay element id in one frame.
    pub fn id_for_win(&mut self, tag: u8, win: u64, orig: &Id) -> Id {
        let key = (tag, win, orig.clone());
        self.win_used.insert(key.clone());
        self.win_ids.entry(key).or_insert_with(Id::new).clone()
    }

    /// End of this output's pass: forget ids whose surfaces did not render.
    /// Retains the live ones; clearing everything once a cap is hit would re-id
    /// every thumb each frame, which is permanent full-strip damage.
    #[cfg(test)]
    pub fn end_frame(&mut self) {
        self.end_frame_keeping(false);
    }

    /// [`Self::end_frame`], but with `keep_thumbs` the thumbnail strip's ids
    /// (keys below [`KEY_CARD`]) survive a pass that did not draw the strip, so
    /// the strip coming back is not a full repaint of every thumbnail.
    pub fn end_frame_keeping(&mut self, keep_thumbs: bool) {
        let used = &self.used;
        self.ids
            .retain(|k, _| used.contains(k) || (keep_thumbs && k.0 < KEY_CARD));
        self.used.clear();
        let win_used = &self.win_used;
        self.win_ids.retain(|k, _| win_used.contains(k));
        self.win_used.clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }
}

// --- stages --------------------------------------------------------------------------

/// GNOME's overview stages (overviewControls.js ControlsState), as indices into
/// [`Weights`].
pub const HIDDEN: usize = 0;
pub const WINDOW_PICKER: usize = 1;
pub const APP_GRID: usize = 2;

/// How much of each stage's pose is in the picture, indexed by stage. They sum
/// to one; a settled overview has a single 1.
pub type Weights = [f32; 3];

/// The weights of a settled `stage`.
pub fn settled(stage: usize) -> Weights {
    let mut w = [0.0; 3];
    w[stage.min(APP_GRID)] = 1.0;
    w
}

/// `w` on a screen without the app grid client: the app grid's share goes to
/// the window picker, which the other screens keep showing.
pub fn without_grid(w: Weights) -> Weights {
    [w[HIDDEN], w[WINDOW_PICKER] + w[APP_GRID], 0.0]
}

/// Clutter's EASE_OUT_QUAD on `t` in `[0, 1]`.
pub fn ease_out_quad(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u
}

/// The stage motion: the weights ease from `from` to the target stage's.
/// Starting from the weights on screen keeps every change continuous: a stage
/// change mid-way turns around from the current picture, and the desktop goes
/// to the app grid directly (GNOME animates HIDDEN to APP_GRID in one step).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StageAnim {
    from: Weights,
    to: usize,
    /// `start_time`-relative start; `None` when settled.
    start: Option<Duration>,
    dur: Duration,
    /// A touchpad swipe holds the picture at `from`: the weights follow the
    /// fingers and no frames are owed until they move again.
    held: bool,
    /// The motion curve. `None` is the ease-out quad a swipe's release uses:
    /// [`crate::gesture::ease_duration`] picks the length so that curve starts
    /// at the fingers' speed, so the release keeps it whatever the setting.
    curve: Option<crate::easing::Curve>,
}

impl Default for StageAnim {
    fn default() -> Self {
        Self::settled(HIDDEN)
    }
}

impl StageAnim {
    pub fn settled(stage: usize) -> Self {
        let to = stage.min(APP_GRID);
        Self {
            from: settled(to),
            to,
            start: None,
            dur: Duration::ZERO,
            held: false,
            curve: None,
        }
    }

    /// Hold the picture at `w` (a touchpad swipe drives it). The target stage
    /// stays; [`Self::release`] or a retarget animates on from `w`.
    pub fn hold(&mut self, w: Weights) {
        *self = Self {
            from: w,
            to: self.to,
            start: None,
            dur: Duration::ZERO,
            held: true,
            curve: None,
        };
    }

    /// Whether a touchpad swipe holds the picture.
    pub fn held(&self) -> bool {
        self.held
    }

    /// Animate from the picture at `now` to the target stage in `time` (the
    /// swipe's release picks it from the finger speed). Jumps when `time` is
    /// zero or the picture is already there.
    pub fn release(&mut self, now: Duration, time: Duration) {
        let w = self.weights(now);
        let distance = (1.0 - w[self.to]).clamp(0.0, 1.0);
        if time.is_zero() || distance < 1e-3 {
            *self = Self::settled(self.to);
            return;
        }
        *self = Self {
            from: w,
            to: self.to,
            start: Some(now),
            dur: time,
            held: false,
            curve: None,
        };
    }

    /// The stage this motion ends in.
    #[cfg(test)]
    pub fn target(&self) -> usize {
        self.to
    }

    fn progress(&self, now: Duration) -> f32 {
        match self.start {
            Some(s) if !self.dur.is_zero() => {
                (now.saturating_sub(s).as_secs_f32() / self.dur.as_secs_f32()).min(1.0)
            }
            _ => 1.0,
        }
    }

    /// The weights at `now`. They always sum to 1, but on the springy curve
    /// one may go a little past 1 and another below 0 mid-motion: use them for
    /// geometry through [`layout`], which clamps what is an alpha.
    pub fn weights(&self, now: Duration) -> Weights {
        if self.held {
            return self.from;
        }
        let t = self.progress(now);
        let e = match self.curve {
            Some(c) => c.ease_f32(t),
            None => ease_out_quad(t),
        };
        let goal = settled(self.to);
        [0, 1, 2].map(|i| self.from[i] + (goal[i] - self.from[i]) * e)
    }

    /// How long until the motion is over (zero when settled).
    pub fn remaining(&self, now: Duration) -> Duration {
        match self.start {
            Some(s) => (s + self.dur).saturating_sub(now),
            None => Duration::ZERO,
        }
    }

    /// True while frames are still needed.
    pub fn running(&self, now: Duration) -> bool {
        self.start.is_some() && self.progress(now) < 1.0
    }

    /// Head for `to` from the picture at `now`. A full change takes `time`; a
    /// change that turns around part way takes the share of `time` it has left
    /// to cover, on `curve`. Without `animate` it jumps.
    pub fn retarget(
        &mut self,
        to: usize,
        now: Duration,
        animate: bool,
        time: Duration,
        curve: crate::easing::Curve,
    ) {
        let to = to.min(APP_GRID);
        let w = self.weights(now);
        let distance = (1.0 - w[to]).clamp(0.0, 1.0);
        if !animate || time.is_zero() || distance < 1e-3 {
            *self = Self::settled(to);
            return;
        }
        *self = Self {
            from: w,
            to,
            start: Some(now),
            dur: time.mul_f32(distance),
            held: false,
            curve: Some(curve),
        };
    }
}

/// The app grid row as drawn, with everything its layout depends on: a new
/// screen size, bar or dash inset, workspace count or current workspace makes
/// it stale.
#[derive(Debug, Clone, PartialEq)]
pub struct DrawnRow {
    pub output: String,
    pub size: Size<i32, Logical>,
    pub chrome: Chrome,
    pub count: usize,
    pub active: usize,
    pub cards: Vec<Rectangle<i32, Logical>>,
}

impl DrawnRow {
    /// Whether this row was drawn for these inputs.
    pub fn is_for(
        &self,
        output: &str,
        size: Size<i32, Logical>,
        chrome: Chrome,
        count: usize,
        active: usize,
    ) -> bool {
        self.output == output
            && self.size == size
            && self.chrome == chrome
            && self.count == count
            && self.active == active
    }
}

/// Cache key for a window preview's rounded name pill raster.
#[derive(Clone, PartialEq, Eq)]
struct WinLabelKey {
    text: String,
    max_w: i32,
    dark: bool,
    scale: i32,
}

/// Cached pill raster and logical width for one overview window.
struct CachedWinLabel {
    key: WinLabelKey,
    pill_w: i32,
    buf: MemoryRenderBuffer,
}

/// The overview state machine (HIDDEN, WINDOW_PICKER, APP_GRID).
pub struct OverviewMode {
    /// Target stage is not HIDDEN. What is on screen comes from [`Self::anim`].
    pub showing: bool,
    /// The stage motion (see [`StageAnim`]).
    pub anim: StageAnim,
    /// Stable re-identification ids for thumbnail COPIES, one table per output
    /// (keyed by connector name). Each output's pass prunes only its own table:
    /// a shared table let one screen's pass delete the ids another screen had
    /// just used, so every screen re-damaged all its thumbnails every frame.
    pub thumb_ids: std::collections::HashMap<String, ThumbIds>,
    /// Backdrop theme. Seeded dark, refined by the desktop color-scheme read on the
    /// bus thread ([`crate::bus::detect_dark_theme`] → `DbusCmd::ThemeDetected`).
    pub dark: bool,
    pub chrome: OverviewChrome,
    /// In-flight window drag (input.rs drives it; the renderer draws its ghost).
    pub drag: Option<OverviewDrag>,
    /// Target stage is APP_GRID (2): the grid CLIENT draws the app grid as an
    /// overlay layer surface over the row of cards and owns pointer and keyboard.
    pub app_grid: bool,
    /// Type-to-search query (empty = not searching). While the WINDOW_PICKER owns the
    /// keyboard, typed characters build this; the exposé filters to windows whose
    /// title or app_id contains it (case-insensitive). Cleared on leave.
    pub search: String,
    /// Index of the keyboard-selected match among the CURRENT matches (slot order);
    /// clamped when the query changes. Meaningless when `search` is empty, unless
    /// `browsing` is set.
    pub search_sel: usize,
    /// An arrow key picked a window without a query, so `search_sel` counts
    /// among all of them. Cleared by typing and on leave.
    pub browsing: bool,
    /// The search field's rasters (see crate::searchfield), so the glyphs and the
    /// pill are drawn again only when the query, the width or the scale changes.
    pub search_field: crate::searchfield::Cache,
    /// Live APP results for the current query (top N, appsearch): drawn as an
    /// icon row under the search pill; when no window matches, they own the
    /// selection and Enter.
    pub search_apps: Vec<crate::appsearch::AppEntry>,
    /// The calculator, Settings and action results under the app row.
    pub search_panel: crate::search_panel::Panel,
    /// Label raster cache: app display name -> label buffer.
    pub app_label_cache: std::collections::HashMap<String, MemoryRenderBuffer>,
    /// Per-window rounded name pill rasters for open windows in the picker,
    /// keyed by window id so each window keeps a stable Smithay element id.
    win_labels: std::collections::HashMap<u64, CachedWinLabel>,
    /// When it last closed for good.
    closed: Option<std::time::Instant>,
    /// What each screen keeps for its row of AI workspaces.
    pub agent_row: crate::agent_row::AgentRow,
    /// Distinct window preview icon keys admitted into `IconCache` across all
    /// outputs combined, bounded below `IconCache`'s capacity so multi-monitor
    /// sessions with many windows cannot thrash the shared cache at idle.
    win_icon_admitted: std::collections::HashSet<crate::iconload::IconKey>,
    /// Last insets computed while the overview was SHOWING. `set_overview(false)`
    /// unmaps the dash layers before the first exit frame, so a live computation
    /// would snap the layout to no-dash geometry while the zoom-out still runs —
    /// exit frames read this cache instead (interior mutability: the render path
    /// computes insets through `&WorkspaceCore`).
    pub scene_chrome: std::cell::Cell<Chrome>,
    /// The app grid row's cards as last drawn settled, with the output, the
    /// workspace count and the current workspace they were drawn for:
    /// `GridLayout` serves these, so the grid's hit tests and drop outline match
    /// the picture exactly.
    pub grid_cards_drawn: Option<DrawnRow>,
    /// Which exposé slot each window holds and the glides between slots, per
    /// screen (see [`crate::spread_motion`]). Cleared when the overview opens
    /// and once it has fully closed.
    pub spread: crate::spread_motion::SpreadMotion<Window>,
    /// The window whose close button the pointer is over (it draws red then).
    /// Set from pointer motion by [`WorkspaceCore::update_overview_close_hover`]; an
    /// id rather than the window, so a closed window is not kept alive.
    pub close_hover: Option<crate::layout::WinId>,
}

impl Default for OverviewMode {
    fn default() -> Self {
        Self {
            showing: false,
            anim: StageAnim::default(),
            dark: true,
            chrome: OverviewChrome::default(),
            thumb_ids: std::collections::HashMap::new(),
            drag: None,
            app_grid: false,
            search: String::new(),
            search_sel: 0,
            browsing: false,
            search_field: crate::searchfield::Cache::default(),
            search_apps: Vec::new(),
            search_panel: crate::search_panel::Panel::default(),
            app_label_cache: std::collections::HashMap::new(),
            win_labels: std::collections::HashMap::new(),
            closed: None,
            agent_row: Default::default(),
            win_icon_admitted: std::collections::HashSet::new(),
            scene_chrome: std::cell::Cell::new(Chrome::default()),
            grid_cards_drawn: None,
            spread: crate::spread_motion::SpreadMotion::default(),
            close_hover: None,
        }
    }
}

impl WorkspaceCore {
    /// Target stage (ignores any animation still in flight).
    /// The colour of `output` if it has no wallpaper.
    pub(crate) fn bare_color(&self, output: &Output) -> Option<[f32; 4]> {
        smithay::desktop::layer_map_for_output(output)
            .layers_on(smithay::wayland::shell::wlr_layer::Layer::Background)
            .next()
            .is_none()
            .then_some(if self.overview.dark {
                FILL_DARK
            } else {
                FILL_LIGHT
            })
    }

    pub fn overview_showing(&self) -> bool {
        self.overview.showing
    }

    /// The screen whose overview a pointer at global `gloc` acts on.
    ///
    /// Keep the OUTPUT, not just its geometry: the overview spreads only that
    /// output's windows, so the hit tests need it too or a click would be matched
    /// against a different screen's spread. Mirrors are skipped, exactly as the
    /// renderer skips them. A mirror and its source cover the SAME global region,
    /// so a plain "which output contains this point" answers with whichever the
    /// iteration reached first. When that was the mirror, the click was matched
    /// against a spread computed for a different output than the one on screen,
    /// and clicks and close buttons landed on the wrong window or on nothing.
    pub fn overview_output_at(&self, gloc: Point<f64, Logical>) -> Option<Output> {
        let gp = Point::<i32, Logical>::from((gloc.x as i32, gloc.y as i32));
        let usable = |o: &&Output| !self.displays.mirrors.contains_key(&o.name());
        self.space
            .outputs()
            .filter(usable)
            .find(|o| {
                self.space
                    .output_geometry(o)
                    .is_some_and(|g| g.contains(gp))
            })
            .or_else(|| self.space.outputs().find(usable))
            .cloned()
    }

    /// Track which miniature's close button the pointer at global `gloc` is over,
    /// so that button draws in its hover colours. Runs on pointer motion and
    /// queues a redraw only when the answer changes: a still pointer, or one
    /// moving while the overview is closed, costs nothing.
    pub fn update_overview_close_hover(&mut self, gloc: Point<f64, Logical>) {
        let hot = if self.overview_showing() && self.chrome_surface_under(gloc).is_none() {
            self.overview_output_at(gloc).and_then(|o| {
                let g = self.space.output_geometry(&o)?;
                let loc =
                    Point::<f64, Logical>::from((gloc.x - g.loc.x as f64, gloc.y - g.loc.y as f64));
                let w = close_button_at(self, g.size, g.loc, loc, Some(&o))?;
                crate::layout::window_state(&w).map(|s| s.id)
            })
        } else {
            None
        };
        if self.overview.close_hover != hot {
            self.overview.close_hover = hot;
            self.queue_redraw();
        }
    }

    /// Which edge the workspace strip takes on `output`, and so which axis the
    /// switch slide moves along. Computed live (unlike [`Self::overview_chrome`]):
    /// the slide runs on the desktop, where no overview cache exists.
    pub fn strip_edge_for(&self, output: &smithay::output::Output) -> StripEdge {
        let configured = crate::state::layout_config().workspace_strip;
        if let Some(edge) = configured {
            return edge;
        }
        let geo = self.space.output_geometry(output).unwrap_or_default();
        let work = self.work_area_of(output).unwrap_or(geo);
        let mut bar_left = work.loc.x - geo.loc.x > 0;
        let mut bar_right = (geo.loc.x + geo.size.w) - (work.loc.x + work.size.w) > 0;
        // A side bar that reserves nothing (dock and floating modes) still says
        // where it is through its anchor; so does a `reveal: overview` dash.
        let map = smithay::desktop::layer_map_for_output(output);
        for l in map.layers().filter(|l| is_shell_bar(l.namespace())) {
            match side_anchor(l) {
                Some(BarSide::Left) => bar_left = true,
                Some(BarSide::Right) => bar_right = true,
                None => {}
            }
        }
        resolve_strip_edge(None, bar_left, bar_right)
    }

    /// Chrome around the overview scene on the layout (primary) output; every
    /// screen's overview follows the primary's bars and strip edge, as the insets
    /// always have. Top = the
    /// exclusive band (the bar) above the work area, plus any TOP-edge GNOME-dash
    /// layer; bottom = the tallest BOTTOM-edge dash layer (reveal: overview bars are
    /// exclusive -1, so the work area doesn't know about them); left/right = the
    /// exclusive bands of side bars. While the overview is showing this computes
    /// live (dash layers map a beat after entry) and caches; exit frames return the
    /// cache: `set_overview` unmapped the dash before the first exit frame, and a
    /// live read would snap the zoom-out to no-dash geometry.
    pub fn overview_chrome(&self) -> Chrome {
        if !self.overview.showing {
            return self.overview.scene_chrome.get();
        }
        let chrome = self.compute_chrome();
        self.overview.scene_chrome.set(chrome);
        chrome
    }

    /// [`Self::overview_chrome`] computed now, without the cache.
    pub fn compute_chrome(&self) -> Chrome {
        match self.layout_output() {
            Some(output) => self.chrome_of(&output),
            None => Chrome::default(),
        }
    }

    /// The bands `output`'s own bars and dashes take, for hit testing on that
    /// screen. Every screen lays the overview out with the layout output's
    /// [`Self::overview_chrome`], but a neighbour card drawn where only the
    /// primary has a bar must stay clickable on a screen without one.
    pub fn bar_bands_of(&self, output: Option<&Output>) -> Chrome {
        match output {
            Some(o) => self.chrome_of(o),
            None => self.overview_chrome(),
        }
    }

    /// The insets of `output`'s bars and dashes, and its strip edge. Takes the
    /// output's layer map: call it with no layer map held.
    fn chrome_of(&self, output: &Output) -> Chrome {
        // The geometry and the work area MUST come from the SAME output. Both used to
        // be "the first output"; once the layout moved to the configured PRIMARY,
        // reading `geo` from the first output while `work` came from the primary made
        // `top` the primary's GLOBAL y offset — a ~300px empty band above the overview
        // on a desk whose primary monitor does not sit at y=0 (user report: "too much
        // space above the overview").
        let geo = self.space.output_geometry(output).unwrap_or_default();
        let work = self.work_area_of(output).unwrap_or(geo);
        let mut top = (work.loc.y - geo.loc.y).max(0);
        // A bottom bar that reserves space keeps the cards clear of itself too.
        let mut bottom = ((geo.loc.y + geo.size.h) - (work.loc.y + work.size.h)).max(0);
        let mut left = (work.loc.x - geo.loc.x).max(0);
        let mut right = ((geo.loc.x + geo.size.w) - (work.loc.x + work.size.w)).max(0);
        // Resolved BEFORE the layer map is locked below: `layer_map_for_output` is
        // a mutex, and `strip_edge_for` takes it too. Taking it twice on one
        // thread wedged the compositor on the first overview frame (VM finding).
        let strip = self.strip_edge_for(output);
        let map = smithay::desktop::layer_map_for_output(output);
        // Side bars and side dashes inset the scene's width whether or not they
        // reserve space: a dock-mode bar keeps the work area whole, and the strip
        // would otherwise start underneath it.
        for l in map.layers().filter(|l| is_shell_bar(l.namespace())) {
            let Some(g) = map.layer_geometry(l) else {
                continue;
            };
            match side_anchor(l) {
                Some(BarSide::Left) => left = left.max(g.loc.x + g.size.w),
                Some(BarSide::Right) => right = right.max(geo.size.w - g.loc.x),
                None => {}
            }
        }
        for l in map.layers().filter(|l| {
            l.namespace().starts_with("workspace-dash:")
                || crate::reveal::parse(l.namespace()).is_some()
        }) {
            let Some(g) = map.layer_geometry(l) else {
                continue;
            };
            // A dash on a SIDE edge was handled above.
            if side_anchor(l).is_some() {
                continue;
            }
            // Horizontal dash: classify by which half its center sits in, so a
            // top-edge dash pads the strip band instead of producing a bogus
            // near-full-height bottom inset.
            if g.loc.y + g.size.h / 2 >= geo.size.h / 2 {
                bottom = bottom.max((geo.size.h - g.loc.y).max(0));
            } else {
                top = top.max(g.loc.y + g.size.h);
            }
        }
        drop(map);
        Chrome {
            top,
            bottom,
            left,
            right,
            strip,
        }
    }

    /// The stage weights on screen now (see [`StageAnim`]).
    pub fn overview_weights(&self) -> Weights {
        self.overview.anim.weights(self.start_time.elapsed())
    }

    /// The weights `output` shows: only the screen with the app grid client
    /// shows stage 2, the others stay in the picker.
    pub fn overview_weights_for(&self, output: &Output) -> Weights {
        let w = self.overview_weights();
        if w[APP_GRID] > 0.0 && self.grid_output().is_some_and(|g| g == *output) {
            w
        } else {
            without_grid(w)
        }
    }

    /// The output the app grid client lives on: where its layer surface is
    /// mapped, else the layout output, where an unplaced layer surface goes. The
    /// fallback covers the first frames of a show, before the client mapped.
    /// Takes each output's layer map in turn; never call it with one held.
    pub fn grid_output(&self) -> Option<Output> {
        for o in self.space.outputs() {
            let has_grid = layer_map_for_output(o)
                .layers()
                .any(|l| l.namespace() == GRID_NAMESPACE);
            if has_grid {
                return Some(o.clone());
            }
        }
        self.layout_output()
    }

    /// True when the target stage on `output` is the window picker: stage 1
    /// everywhere, and stage 2 on the screens without the app grid client. Hit
    /// testing asks this before it treats the neighbour cards as targets.
    pub fn picker_target_on(&self, output: Option<&Output>) -> bool {
        match self.overview_stage() {
            1 => true,
            2 => output.is_some_and(|o| self.grid_output().is_none_or(|g| g != *o)),
            _ => false,
        }
    }

    /// Visual progress toward the overview: 0 = plain scene, 1 = fully in it
    /// (window picker or app grid).
    pub fn overview_t(&self) -> f32 {
        (1.0 - self.overview_weights()[HIDDEN]).clamp(0.0, 1.0)
    }

    /// True while a stage change still needs frames (drives the bounded
    /// keep-painting burst in the render loop, like the drop pill).
    pub fn overview_anim_active(&self) -> bool {
        self.overview.anim.running(self.start_time.elapsed())
    }

    /// True while the overview picture moves: a stage motion runs, or a touchpad
    /// swipe holds it part way. Input asks this, the frame loop asks
    /// [`Self::overview_anim_active`] (a held picture owes no frames).
    pub fn overview_moving(&self) -> bool {
        self.overview.anim.held() || self.overview_anim_active()
    }

    /// Pointer input stays with the overview until its leave motion is over, and
    /// the app grid takes it only once its entry has settled (presses in between
    /// are swallowed). Hand the pointer to what is under it then, so a stationary
    /// cursor's first click lands. Waits for the motion's own length: a leave that
    /// turns a half-done entry around is shorter than a full one. A closed overview
    /// also drops its label, icon and raster caches then, and its exposé memory.
    pub(crate) fn schedule_overview_pointer_handoff(&mut self) {
        let now = self.start_time.elapsed();
        if let Err(e) = self.loop_handle.insert_source(
            smithay::reexports::calloop::timer::Timer::from_duration(
                self.overview.anim.remaining(now) + Duration::from_millis(20),
            ),
            |_, _, data| {
                if !data.state.overview_moving() {
                    data.state.refresh_pointer_focus();
                    if !data.state.overview.showing {
                        data.state.trim_overview_chrome();
                    }
                }
                if !data.state.overview_render_active() {
                    data.state.overview.spread.clear();
                }
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            },
        ) {
            tracing::warn!(error = %e, "overview: pointer handoff timer failed to arm");
        }
    }

    /// True whenever the overview (or its exit animation) should be composited
    /// instead of the plain 1:1 scene.
    pub fn overview_render_active(&self) -> bool {
        self.overview.showing || self.overview_t() > 0.0
    }

    /// Toggle HIDDEN <-> WINDOW_PICKER (bound to a bare Super tap + `Overview1.Toggle`).
    pub fn toggle_overview(&mut self) {
        self.set_overview(!self.overview.showing, true);
    }

    /// The current Overview1 stage (0 HIDDEN / 1 WINDOW_PICKER / 2 APP_GRID).
    pub fn overview_stage(&self) -> u32 {
        if !self.overview.showing {
            0
        } else if self.overview.app_grid {
            2
        } else {
            1
        }
    }

    /// Go to an Overview1 stage (0 HIDDEN / 1 WINDOW_PICKER / 2 APP_GRID), animated
    /// from the picture on screen unless `animate` is false or animations are
    /// reduced. Any stage reaches any other directly.
    pub fn set_overview_stage(&mut self, stage: u32, animate: bool) {
        let stage = stage.min(2);
        if stage == self.overview_stage() {
            return;
        }
        let show = stage != 0;
        if show {
            // The overview ends any pointer lock or confinement.
            self.constraint_queue_refresh();
            // Type-to-search reads the app index; build it now, off this thread,
            // so it is ready by the first keystroke.
            self.prewarm_app_index();
            // The app grid is the next likely step: have it running by then. Its start
            // takes this process and the processor some time, so it waits for the zoom.
            let zoom = Duration::from_millis(self.stage_motion_ms().max(0) as u64 + 50);
            let later = smithay::reexports::calloop::timer::Timer::from_duration(zoom);
            let armed = self.loop_handle.insert_source(later, |_, _, data| {
                if data.state.overview.showing {
                    data.state.prewarm_grid();
                }
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            });
            if let Err(e) = armed {
                tracing::debug!(error = %e, "overview: no timer for the app grid's early start");
            }
        }
        let show_changed = show != self.overview.showing;
        self.reveal.input_changed |= show_changed;
        // A context flip ends any accumulate-toward-a-switch wheel session:
        // sub-threshold residue from the overview must not combine with a later
        // desktop Super+scroll into a surprise switch.
        self.overview_scroll_accum = 0.0;
        // Reduced animations (virtual/software GPU): every zoom frame is a
        // full software composite, so jump between stages instead.
        let animate = animate && !self.reduced_animations;
        if show_changed {
            // A live move/resize drag cannot meaningfully continue into (or out of)
            // the shrunken scene; end it cleanly first, as a workspace switch does.
            self.cancel_pointer_grab();
        }
        self.overview.drag = None; // a stage change abandons any in-flight drag
        self.overview.close_hover = None; // the next motion finds it again
        self.clear_overview_search(); // a fresh stage starts with no query
                                      // A fresh overview hands the exposé slots out in reading order again. A
                                      // leave keeps them, so the zoom out starts from the cells on screen.
                                      // Reopening before a leave has finished keeps them too: the picker still
                                      // has weight, and fresh slots would jump the miniatures to new cells.
        if show_changed && show && !self.overview_render_active() {
            self.overview.spread.clear();
        }
        let grid_changed = self.overview.app_grid != (stage == 2);
        if grid_changed && stage == 2 {
            self.grid_retries = 0; // a fresh stage 2 gets its own grid respawn checks
        }
        self.overview.showing = show;
        self.overview.app_grid = stage == 2;
        if stage == 2 {
            crate::usage::count("app-grid");
        } else if show_changed && show {
            crate::usage::count("overview");
        }
        if show {
            // The snap assist does not survive the overview: it would come back
            // when the overview closes, with no frame in between to drop it.
            self.snap_assist_dismiss();
            // A desktop jump may skip cards that the picker already shows.
            // Keep picker slides across stage changes within the overview.
            if show_changed {
                self.ws_slide = None;
            }
            self.cancel_switcher();
            if show_changed {
                self.dismiss_magic();
            }
        }
        if grid_changed {
            // The app grid client owns the keyboard and the pointer only in stage 2
            // (see refresh_layer_keyboard_focus, chrome_surface_under); hand them
            // over or back now rather than on the next key or motion.
            self.refresh_layer_keyboard_focus();
            if !show_changed {
                self.refresh_pointer_focus();
            }
        }
        let now = self.start_time.elapsed();
        let time = Duration::from_millis(self.stage_motion_ms().max(0) as u64);
        self.overview
            .anim
            .retarget(stage as usize, now, animate, time, crate::scene::curve());
        if !show && !animate {
            self.overview.agent_row.clear();
        }
        if !self.overview_render_active() {
            // A jump to the desktop: nothing draws the exposé any more, and the
            // windows are already in their places, with no glide to them.
            self.overview.spread.clear();
            self.note_windows_drawn_in_place();
        }
        if animate && (!show || stage == 2) {
            self.schedule_overview_pointer_handoff();
        } else if !show {
            self.trim_overview_chrome();
        }
        // A state change from ANY source (bus, click, Esc) retires a half-done Super
        // tap: its release must not immediately re-toggle what just happened.
        self.pending_super_overview = false;
        self.shared.set_overview(self.overview_stage());
        if show_changed {
            // Map/unmap the GNOME-dash layers to match: shown only while the overview is.
            self.reconcile_dash_layers();
            // Leaving: a window that mapped BEHIND the overview (app-grid launch)
            // now takes the focus it was owed, unless the leave came from an
            // explicit window pick, which already cleared this.
            if !show {
                if let Some(win) = self.pending_map_focus.take() {
                    self.focus_new_window(&win);
                }
                self.bring_waiting_forward();
            }
            // Window hover focus is suppressed while the overview owns the scene
            // (pointer_surface_under); re-evaluate the pointer either way so a
            // stationary cursor's focus matches the new mode.
            self.refresh_pointer_focus();
        }
        self.queue_redraw();
        // One end-state emission per change (progress 1.0). The grid client does
        // not need streamed progress: the compositor draws its fade and slide.
        if let Some(tx) = &self.bus_signal_tx {
            if tx
                .send(crate::bus::BusSignal::OverviewChanged {
                    state: self.overview_stage(),
                    progress: 1.0,
                })
                .is_err()
            {
                tracing::warn!("bus-emit thread gone; dropped Overview1.StateChanged");
            }
        }
        if stage == 2 {
            self.ensure_grid_for_overview();
        }
        tracing::info!(stage, "overview stage");
    }

    /// The app grid client's layout for `Overview1.GridLayout`, from the settled
    /// app grid on its screen (see bus.rs for the keys).
    pub fn grid_layout_info(&self) -> std::collections::HashMap<String, i32> {
        let mut m = std::collections::HashMap::new();
        let Some(output) = self.grid_output() else {
            return m;
        };
        let Some(geo) = self.space.output_geometry(&output) else {
            return m;
        };
        let chrome = self.overview_chrome_for_grid();
        let n = self.workspaces_for_output(&output);
        let lay = layout(
            geo.size,
            chrome,
            n,
            self.active_workspace,
            settled(APP_GRID),
        );
        for (k, v) in [
            ("searchX", lay.search.loc.x),
            ("searchY", lay.search.loc.y),
            ("searchW", lay.search.size.w),
            ("searchH", lay.search.size.h),
            ("rowY", lay.row.loc.y),
            ("rowH", lay.row.size.h),
            ("bodyY", lay.body_top),
            ("left", chrome.left),
            ("right", chrome.right),
            ("bottom", chrome.bottom),
            ("width", geo.size.w),
            ("height", geo.size.h),
            ("cards", if n == 0 { 0 } else { lay.cards.len() as i32 }),
            ("animMs", self.stage_motion_ms()),
            ("dark", i32::from(self.overview.dark)),
        ] {
            m.insert(k.to_string(), v);
        }
        // The cards as drawn, when the last settled app grid frame on this screen
        // was for the same workspaces; else as laid out now.
        let drawn = self
            .overview
            .grid_cards_drawn
            .as_ref()
            .filter(|d| d.is_for(&output.name(), geo.size, chrome, n, self.active_workspace))
            .map(|d| &d.cards);
        let cards = drawn.unwrap_or(&lay.cards);
        if n > 0 {
            for (i, c) in cards.iter().enumerate() {
                m.insert(format!("cardX{i}"), c.loc.x);
                m.insert(format!("cardY{i}"), c.loc.y);
                m.insert(format!("cardW{i}"), c.size.w);
                m.insert(format!("cardH{i}"), c.size.h);
            }
        }
        m
    }

    /// How long a full stage change takes right now, in ms: 0 with reduced
    /// animations.
    pub fn stage_motion_ms(&self) -> i32 {
        if self.reduced_animations {
            return 0;
        }
        i32::try_from(ANIM.mul_f64(crate::scene::time_scale()).as_millis()).unwrap_or(i32::MAX)
    }

    /// The chrome the app grid row is laid out with: the cached one while the
    /// overview shows (what is on screen), else computed now.
    fn overview_chrome_for_grid(&self) -> Chrome {
        if self.overview.showing {
            self.overview_chrome()
        } else {
            self.compute_chrome()
        }
    }

    /// Rebuild the live hot corner list when the config or the screens changed
    /// since the last build. Hysteresis and barrier state carry over for corners
    /// that stay the same.
    fn refresh_hot_corners(&mut self) {
        let cfg = hot_corners_config();
        let same_cfg = self
            .hot_corners
            .cfg
            .as_ref()
            .map(|old| Arc::ptr_eq(old, &cfg) || **old == *cfg);
        if same_cfg == Some(true) && !self.hot_corners.outputs_dirty {
            // A poll that read the same config again: keep the new Arc so the
            // next call is a pointer compare.
            self.hot_corners.cfg = Some(cfg);
            return;
        }
        let main = self.layout_output().map(|o| o.name());
        let geos: Vec<(String, Rectangle<i32, Logical>, bool)> = self
            .space
            .outputs()
            .filter_map(|o| {
                let name = o.name();
                let geo = self.space.output_geometry(o)?;
                let mirror = self.displays.mirrors.contains_key(&name);
                Some((name, geo, mirror))
            })
            .collect();
        let screens: Vec<HotCornerScreenGeo<'_>> = geos
            .iter()
            .map(|(name, geo, mirror)| HotCornerScreenGeo {
                name,
                geo: *geo,
                mirror: *mirror,
            })
            .collect();
        let mut list = effective_hot_corners(&cfg, &screens, main.as_deref());
        for c in &mut list {
            if let Some(old) = self
                .hot_corners
                .list
                .iter()
                .find(|o| o.output == c.output && o.corner == c.corner && o.geo == c.geo)
            {
                c.inside = old.inside;
                c.passed = old.passed;
            }
        }
        self.hot_corners.list = list;
        self.hot_corners.cfg = Some(cfg);
        self.hot_corners.outputs_dirty = false;
    }

    /// Hot corners for one pointer motion to `to`. Each corner of each screen can
    /// have its own action (Overview, App grid, Show desktop, or Off). Pushing
    /// the pointer into a corner runs its action once, and the pointer must leave
    /// a 48 px re-arm zone before that corner fires again. A corner where another
    /// screen meets holds a relative pointer there, see
    /// [`hot_corner_barrier_step`]. `relative` is the position before the motion
    /// and its delta, `None` for absolute devices. Returns where the pointer
    /// goes, which is `to` unless a barrier holds it.
    pub fn hot_corner_motion(
        &mut self,
        to: smithay::utils::Point<f64, smithay::utils::Logical>,
        relative: Option<(Point<f64, Logical>, Point<f64, Logical>)>,
        time_ms: u32,
    ) -> Point<f64, Logical> {
        self.refresh_hot_corners();
        if self.hot_corners.list.is_empty() {
            return to;
        }
        let modal_alive = self.modal.as_ref().is_some_and(|s| s.alive());
        let pointer_grabbed = self.seat.get_pointer().is_some_and(|p| p.is_grabbed());
        // Dragging a window in the overview to another screen must not stop at
        // a corner either.
        let overview_drag = self.overview.drag.as_ref().is_some_and(|d| d.started);
        // A locked or confined pointer never gets here: the motion paths in
        // `crate::input` skip the hot corners for it.
        let guarded = modal_alive || pointer_grabbed || overview_drag;
        let (pos, fired) =
            hot_corner_motion(&mut self.hot_corners.list, to, relative, time_ms, guarded);
        let Some((action, output)) = fired.map(|i| {
            let c = &self.hot_corners.list[i];
            (c.action, c.output.clone())
        }) else {
            return pos;
        };
        match action {
            HotCornerAction::Off => {}
            HotCornerAction::Overview | HotCornerAction::AppGrid => {
                if let Some(target) = hot_corner_stage_target(action, self.overview_stage()) {
                    self.set_overview_stage(target, true);
                    self.queue_redraw();
                }
            }
            HotCornerAction::ShowDesktop => {
                self.toggle_show_desktop(&output);
            }
        }
        pos
    }

    /// Toggle Show desktop on `output_name`. A visit while any window is mapped
    /// on that screen's active workspace minimises all of them. A visit to an
    /// empty desktop restores whichever windows the last visit on this screen
    /// and workspace hid and are still minimised.
    pub fn toggle_show_desktop(&mut self, output_name: &str) {
        if self.overview_stage() != 0 {
            self.set_overview_stage(0, true);
        }
        let Some(ws_id) = self
            .workspaces
            .get(self.active_workspace)
            .map(|ws| ws.stable_id)
        else {
            return;
        };
        let targets: Vec<(Window, u32)> = self
            .space
            .elements()
            .filter(|w| self.output_name_for_window(w) == output_name)
            .filter_map(|w| {
                let id = crate::layout::window_state(w)?.id as u32;
                Some((w.clone(), id))
            })
            .collect();
        let to_restore = show_desktop_restore_ids(
            self.show_desktop.as_ref(),
            output_name,
            ws_id,
            !targets.is_empty(),
            |id| {
                self.minimized.iter().any(|m| {
                    m.workspace_id == ws_id
                        && m.window.alive()
                        && crate::layout::window_state(&m.window).is_some_and(|s| s.id as u32 == id)
                })
            },
        );
        // This visit uses up a batch saved for this screen and workspace, whether
        // it restores it or hides a new set. A batch from elsewhere stays.
        if self
            .show_desktop
            .as_ref()
            .is_some_and(|b| b.output == output_name && b.workspace == ws_id)
        {
            self.show_desktop = None;
        }
        if !to_restore.is_empty() {
            // One batch, so a fullscreen window restored early is refit after the
            // last restore's arrange and not re-tiled by it.
            self.restore_windows_by_id(&to_restore);
            return;
        }
        let mut hidden = Vec::new();
        for (window, id) in targets {
            if self.minimize_window(&window) {
                hidden.push(id);
            }
        }
        if !hidden.is_empty() {
            self.show_desktop = Some(ShowDesktopBatch {
                output: output_name.to_string(),
                workspace: ws_id,
                ids: hidden,
            });
        }
    }

    /// Keep an in-flight overview drag in the OUTPUT-LOCAL frame of whichever
    /// output the cursor is on: convert the global position, re-base when the
    /// cursor crosses outputs (slop re-arms in the new frame — it is a small
    /// radius check, not a path length), and run the slop test. Called from
    /// BOTH motion paths (absolute/winit and relative/libinput — the relative
    /// path never updated the drag before, freezing the ghost on real hardware).
    pub fn update_overview_drag(&mut self, global: Point<f64, Logical>) {
        if self.overview.drag.is_none() {
            return;
        }
        let gp: Point<i32, Logical> = (global.x as i32, global.y as i32).into();
        let geo = self
            .space
            .outputs()
            .filter(|o| !self.displays.mirrors.contains_key(&o.name()))
            .find_map(|o| self.space.output_geometry(o).filter(|g| g.contains(gp)))
            .or_else(|| {
                self.space
                    .outputs()
                    .next()
                    .and_then(|o| self.space.output_geometry(o))
            });
        let Some(geo) = geo else { return };
        let Some(drag) = self.overview.drag.as_mut() else {
            return;
        };
        let local = Point::from((global.x - geo.loc.x as f64, global.y - geo.loc.y as f64));
        if drag.origin != geo.loc {
            drag.press = local;
            drag.origin = geo.loc;
            drag.out_size = geo.size;
            // Re-based frame => new owning output. Resolved by NAME, not by comparing
            // origins: two outputs can share a global origin (a mirrored or overlapping
            // layout) and would then both claim the drag.
            drag.output = self
                .space
                .outputs()
                .filter(|o| !self.displays.mirrors.contains_key(&o.name()))
                .find(|o| self.space.output_geometry(o).is_some_and(|g| g == geo))
                .map(|o| o.name())
                .unwrap_or_default();
        }
        drag.pos = local;
        if !drag.started {
            let dx = local.x - drag.press.x;
            let dy = local.y - drag.press.y;
            drag.started = (dx * dx + dy * dy).sqrt() > DRAG_SLOP;
        }
        self.look_at_agent_pick();
    }

    fn look_at_agent_pick(&mut self) {
        if let Some(mut drag) = self.overview.drag.take() {
            if let Dragged::Agent(pick) = &mut drag.what {
                self.update_agent_pick(pick);
            }
            self.overview.drag = Some(drag);
        }
    }

    /// Picture `i` of the AI workspaces' row on `output`.
    pub(crate) fn overview_agent_tile(
        &self,
        full: Size<i32, Logical>,
        output: Option<&Output>,
        i: usize,
    ) -> Option<Rectangle<i32, Logical>> {
        let w = self.overview_weights_for(output?);
        self.card_layout(full, output, w).agents.get(i).copied()
    }

    /// Enter the WINDOW_PICKER (`true`) or leave to HIDDEN (`false`). Entering
    /// while the app grid shows, or leaving while hidden, changes nothing.
    pub fn set_overview(&mut self, show: bool, animate: bool) {
        if show == self.overview.showing {
            return;
        }
        self.set_overview_stage(u32::from(show), animate);
    }

    /// Releases the big pictures of the overview once it has closed, and the small ones when
    /// it stays closed for [`CHROME_KEEP`].
    pub(crate) fn trim_overview_chrome(&mut self) {
        self.overview.agent_row.clear();
        self.overview.search_field.clear_rasters();
        self.overview.search_panel.card.clear();
        self.overview.search_panel.sel.clear();
        let closed = std::time::Instant::now();
        self.overview.closed = Some(closed);
        if let Err(e) = self.loop_handle.insert_source(
            smithay::reexports::calloop::timer::Timer::from_duration(CHROME_KEEP),
            move |_, _, data| {
                let state = &mut data.state;
                // It has not opened again since.
                if state.overview.closed == Some(closed) && !state.overview_render_active() {
                    state.free_overview_chrome();
                }
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            },
        ) {
            tracing::warn!(error = %e, "overview: no timer, freeing its pictures now");
            self.free_overview_chrome();
        }
    }

    /// The names of windows and the small shapes.
    pub(crate) fn free_overview_chrome(&mut self) {
        self.overview.chrome.clear_idle_rasters();
        self.overview.win_labels.clear();
        self.overview.win_icon_admitted.clear();
        self.text_renderer.clear_cache();
    }

    /// Reset type-to-search to idle (no query, no selection, drop the cached pill).
    pub fn clear_overview_search(&mut self) {
        self.overview.search.clear();
        self.overview.search_sel = 0;
        self.overview.browsing = false;
        self.overview.search_field.clear_text();
        self.overview.search_apps.clear();
        self.overview.search_panel.reset();
        // Labels churn with every query, so they go each search session. Icons
        // repeat heavily and their cache has its own bound.
        self.overview.app_label_cache.clear();
    }

    /// Start building the app index in the background if it is stale.
    fn prewarm_app_index(&mut self) {
        self.ensure_app_index_waker();
        crate::appsearch::prewarm();
    }

    /// Have a finished index build wake this loop (once per process): a ping
    /// source whose callback is [`Self::app_index_ready`].
    fn ensure_app_index_waker(&mut self) {
        if crate::appsearch::has_index_waker() {
            return;
        }
        let Ok((ping, source)) = calloop::ping::make_ping() else {
            return;
        };
        let inserted = self
            .loop_handle
            .insert_source(source, |_, _, data| data.state.app_index_ready());
        if inserted.is_ok() {
            let ping = std::sync::Mutex::new(ping);
            crate::appsearch::set_index_waker(move || {
                if let Ok(p) = ping.lock() {
                    p.ping();
                }
            });
        }
    }

    /// A background index build finished (the desktop entries first, then
    /// with the AppImages). The results on screen came from an older list or
    /// none, so look again. A selected app that is still listed stays
    /// selected.
    pub fn app_index_ready(&mut self) {
        if !self.overview_showing() {
            return;
        }
        let q = self.overview.search.trim().to_string();
        if q.chars().count() < 2 {
            return;
        }
        let fresh = crate::appsearch::top_matches(&q, 5);
        let key = |a: &crate::appsearch::AppEntry| (a.path.clone(), a.appimage.clone());
        let old = &self.overview.search_apps;
        if old.len() == fresh.len() && old.iter().zip(&fresh).all(|(a, b)| key(a) == key(b)) {
            return;
        }
        // The selection indexes the apps, then the list rows, only while no
        // window matches. A selected list row keeps its place in the list.
        let (old_len, sel) = (old.len(), self.overview.search_sel);
        let picked = (sel < old_len).then(|| key(&old[sel]));
        let windows_own = !self.overview_match_windows().is_empty();
        let picked_at = picked
            .as_ref()
            .and_then(|p| fresh.iter().position(|a| key(a) == *p));
        self.overview.search_apps = fresh;
        self.refresh_search_panel();
        // The panel may have dropped typo-only apps.
        let fresh_len = self.overview.search_apps.len();
        let picked_at = picked_at.filter(|&i| i < fresh_len);
        if !windows_own {
            self.overview.search_sel = match picked_at {
                Some(i) => i,
                None if sel >= old_len && old_len + self.overview.search_panel.len() > sel => {
                    fresh_len + (sel - old_len)
                }
                None => self.search_first_selection(),
            };
        }
        self.queue_redraw();
    }

    /// Called after the query string changed: the selection snaps back to the first
    /// (top) result, GNOME-style, and the frame is redrawn.
    pub fn overview_search_changed(&mut self) {
        self.overview.search_sel = 0;
        self.overview.browsing = false;
        // Refresh the app results row from the app index, which is built on its
        // own thread (the first typed character starts it if it is stale), so a
        // keystroke never waits on the filesystem. Icon rasters are cached
        // separately.
        let q = self.overview.search.trim().to_string();
        self.overview.search_apps = if q.chars().count() >= 2 {
            // May start a rebuild, whose end refreshes these results.
            self.ensure_app_index_waker();
            crate::appsearch::top_matches(&q, 5)
        } else {
            if !q.is_empty() {
                self.prewarm_app_index();
            }
            Vec::new()
        };
        // The calculator, Settings and actions (crate::search_panel). While a
        // window matches, the windows own the selection and it starts at 0.
        self.refresh_search_panel();
        if self.overview_match_windows().is_empty() {
            self.overview.search_sel = self.search_first_selection();
        }
        self.queue_redraw();
    }

    /// The active-workspace windows matching the current query, screen by screen
    /// in exposé slot order (the order the cells are laid out in). An empty query
    /// yields no navigation set until an arrow key asks for one, then every window.
    ///
    /// One list for every screen, so the selection index names one window and
    /// the renderer rings exactly that one (each screen used to ring its own
    /// n-th match). The query filters on title/app_id only, never geometry.
    pub(crate) fn overview_match_windows(&self) -> Vec<Window> {
        if self.overview.search.is_empty() && !self.overview.browsing {
            return Vec::new();
        }
        let query = self.overview.search.to_lowercase();
        let mut out: Vec<Window> = Vec::new();
        for o in self
            .space
            .outputs()
            .filter(|o| !self.displays.mirrors.contains_key(&o.name()))
        {
            let origin = self
                .space
                .output_geometry(o)
                .map(|g| g.loc)
                .unwrap_or_default();
            let stacking = spread_stacking(self, origin, Some(o));
            let previous: &[Window] = self
                .overview
                .spread
                .screens
                .get(&o.name())
                .map(|m| m.order())
                .unwrap_or(&[]);
            let reading = crate::spread_motion::reading_order(&stacking);
            for w in crate::spread_motion::slot_order(previous, &reading) {
                if !out.contains(&w) {
                    out.push(w);
                }
            }
        }
        // Anything no screen owns (no outputs yet) keeps Space order at the end.
        for w in self
            .space
            .elements()
            .filter(|w| w.alive() && self.space.element_location(w).is_some())
        {
            if !out.contains(w) {
                out.push(w.clone());
            }
        }
        out.retain(|w| window_matches(w, &query));
        out
    }

    /// Move the search selection by `delta` (wrapping) among the current matches.
    pub fn overview_move_selection(&mut self, delta: i32) {
        if self.overview.search.is_empty() && !self.overview.browsing {
            // The first arrow key shows the selection at the end it comes from.
            self.overview.browsing = true;
            let n = self.overview_match_windows().len();
            self.overview.browsing = n > 0;
            self.overview.search_sel = if delta < 0 { n.saturating_sub(1) } else { 0 };
            self.queue_redraw();
            return;
        }
        // Windows own the selection when any match; otherwise the app row
        // and the results list below it do.
        let mut n = self.overview_match_windows().len();
        if n == 0 {
            n = self.overview.search_apps.len() + self.search_rows_shown();
        }
        if n == 0 {
            return;
        }
        self.overview.search_sel = wrap_sel(self.overview.search_sel, delta, n);
        self.queue_redraw();
    }

    /// Tab and Shift+Tab: the selection goes to the first result of the next
    /// or previous group (the app row is one group). Only while no window
    /// matches; windows have no groups.
    pub fn overview_jump_group(&mut self, forward: bool) {
        if !self.overview_match_windows().is_empty() {
            return;
        }
        let n_apps = self.overview.search_apps.len();
        // The first index of each group, top to bottom, as drawn.
        let mut starts = Vec::new();
        if n_apps > 0 {
            starts.push(0);
        }
        let end = n_apps + self.search_rows_shown();
        let mut i = n_apps;
        for g in &self.overview.search_panel.groups {
            if i >= end {
                break;
            }
            starts.push(i);
            i += g.items.len();
        }
        let i = i.min(end);
        if starts.is_empty() {
            return;
        }
        let sel = self.overview.search_sel.min(i.saturating_sub(1));
        let here = starts.iter().rposition(|&s| s <= sel).unwrap_or(0);
        self.overview.search_sel = if forward {
            starts[(here + 1) % starts.len()]
        } else if starts[here] < sel {
            starts[here]
        } else {
            starts[(here + starts.len() - 1) % starts.len()]
        };
        self.queue_redraw();
    }

    /// Focus the selected search match and leave the overview. No-op when the query is
    /// empty or nothing matches. The selection is clamped the same way the renderer
    /// clamps it, so Enter can't no-op on a stale index while a match is ringed.
    pub fn overview_activate_selection(&mut self) {
        let matches = self.overview_match_windows();
        if matches.is_empty() {
            // GNOME parity: no open window matches the query — Enter launches
            // the SELECTED app from the results row ("terminal⏎" starts one).
            // The new window takes keyboard focus when it maps (focus-on-map),
            // right after the overview we're leaving here has gone.
            let n_apps = self.overview.search_apps.len();
            let n_all = n_apps + self.search_rows_shown();
            let idx = self.overview.search_sel.min(n_all.saturating_sub(1));
            if idx >= n_apps && idx < n_all {
                // A calculator, Settings or action row.
                self.run_search_result(idx - n_apps);
                return;
            }
            if !self.overview.search_apps.is_empty() {
                let app = self.overview.search_apps[idx].clone();
                // Not during a logout (see input.rs: the teardown snapshot is final).
                if self.shutdown_fade_started.is_none() {
                    let launched = self.note_own_launch();
                    crate::appsearch::launch(&app, self.socket_name.as_os_str(), launched);
                }
                self.set_overview(false, true);
            }
            return;
        }
        let idx = self.overview.search_sel.min(matches.len() - 1);
        let window = matches[idx].clone();
        if let Some(id) = crate::layout::window_state(&window).map(|s| s.id as u32) {
            self.focus_window_by_id(id); // focuses + leaves (which clears the query)
        }
    }
}

// --- geometry ------------------------------------------------------------------------

/// A rectangle in float logical pixels, for blending poses without rounding
/// every step.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct RectF {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl RectF {
    fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    fn offset(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..self
        }
    }

    /// Scaled by `s` about its own centre.
    fn scaled(self, s: f32) -> Self {
        let (w, h) = (self.w * s, self.h * s);
        Self {
            x: self.x + (self.w - w) / 2.0,
            y: self.y + (self.h - h) / 2.0,
            w,
            h,
        }
    }

    /// Scaled by `s` about the point (`cx`, `cy`).
    fn scaled_about(self, s: f32, cx: f32, cy: f32) -> Self {
        Self {
            x: cx + (self.x - cx) * s,
            y: cy + (self.y - cy) * s,
            w: self.w * s,
            h: self.h * s,
        }
    }

    fn round(self) -> Rectangle<i32, Logical> {
        let x0 = self.x.round() as i32;
        let y0 = self.y.round() as i32;
        let x1 = (self.x + self.w).round() as i32;
        let y1 = (self.y + self.h).round() as i32;
        Rectangle::new((x0, y0).into(), ((x1 - x0).max(1), (y1 - y0).max(1)).into())
    }
}

/// The blend of one value per stage.
fn blend(w: Weights, v: [f32; 3]) -> f32 {
    w[0] * v[0] + w[1] * v[1] + w[2] * v[2]
}

fn blend_rect(w: Weights, r: [RectF; 3]) -> RectF {
    RectF::new(
        blend(w, [r[0].x, r[1].x, r[2].x]),
        blend(w, [r[0].y, r[1].y, r[2].y]),
        blend(w, [r[0].w, r[1].w, r[2].w]),
        blend(w, [r[0].h, r[1].h, r[2].h]),
    )
}

/// The overview's screen geometry for one output at stage weights `w`. Pure,
/// shared by the renderer and every hit test, so what you see is what you hit.
#[derive(Clone, Debug)]
pub struct OverviewLayout {
    /// One card per workspace on this screen (one, for the current workspace,
    /// on a screen without a strip), in workspace order.
    pub cards: Vec<Rectangle<i32, Logical>>,
    /// Fractional workspace index at the centre of the picker.
    centre: f32,
    gap: Option<DepartingSlot>,
    departing: Option<Rectangle<i32, Logical>>,
    /// Which card is the current workspace.
    pub active: usize,
    /// One thumbnail per workspace, in workspace order (empty without a strip).
    pub thumbs: Vec<Rectangle<i32, Logical>>,
    /// The AI workspaces before them (see [`crate::agent_row`]).
    pub agents: Vec<Rectangle<i32, Logical>>,
    /// The thumbnail strip's opacity.
    pub strip_alpha: f32,
    /// How far the current workspace's windows are spread out: 0 where they
    /// are on the desktop (scaled into the card), 1 the exposé. A position,
    /// so on the springy curve it may go a little past either end.
    pub spread: f32,
    /// The compositor's search field and its results.
    pub pill_alpha: f32,
    /// The app grid client's opacity, and how far below its place its body is drawn.
    pub grid_alpha: f32,
    pub grid_shift: i32,
    /// 0 = square cards (the desktop), 1 = rounded cards with a shadow.
    pub rounding: f32,
    /// 0 = the plain desktop, 1 = the overview is fully in (backdrop opacity and dim).
    pub visible: f32,
    /// The search field. The app grid client puts its own field here.
    pub search: Rectangle<i32, Logical>,
    /// The app grid's row of cards, and where the grid's icons start below it.
    pub row: Rectangle<i32, Logical>,
    pub body_top: i32,
    /// The current workspace's card in the settled window picker: the area the
    /// exposé spreads windows in.
    pub picker_card: Rectangle<i32, Logical>,
}

impl OverviewLayout {
    fn spread_for(&self, i: usize) -> f32 {
        let centre = self.centre + self.gap.map_or(0.0, |gap| gap.shift(self.active, i));
        self.spread * (1.0 - (i as f32 - centre).abs()).max(0.0)
    }

    /// The current workspace's card.
    pub fn tile(&self) -> Rectangle<i32, Logical> {
        self.cards[self.active]
    }

    fn visible_thumbs(&self) -> impl Iterator<Item = (usize, Rectangle<i32, Logical>)> + '_ {
        let thumbs = if self.strip_alpha > 0.01 {
            &self.thumbs[..]
        } else {
            &[]
        };
        thumbs
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, r)| r.size.w > 1 && r.size.h > 1)
    }

    /// The renderer draws cards in workspace order, front to back.
    fn front_card_at(&self, full: Size<i32, Logical>, p: Point<i32, Logical>) -> Option<usize> {
        self.cards
            .iter()
            .position(|&card| visible_card(card, full).is_some_and(|r| r.contains(p)))
    }

    fn can_hit_window(&self, full: Size<i32, Logical>, p: Point<i32, Logical>) -> bool {
        !self.search.contains(p) && self.front_card_at(full, p) == Some(self.active)
    }

    /// A card's corner radius: GNOME's 30 px scaled with the card, at least 8 px,
    /// none on the desktop.
    pub fn radius(&self, card: Rectangle<i32, Logical>, full: Size<i32, Logical>) -> i32 {
        if full.w <= 0 {
            return 0;
        }
        let r =
            (CARD_RADIUS * card.size.w as f32 / full.w as f32).max(CARD_RADIUS_MIN) * self.rounding;
        (r.round() as i32)
            .min(card.size.w / 2)
            .min(card.size.h / 2)
            .max(0)
    }
}

fn visible_card(
    card: Rectangle<i32, Logical>,
    full: Size<i32, Logical>,
) -> Option<Rectangle<i32, Logical>> {
    card.intersection(Rectangle::from_size(full))
}

/// The per-stage geometry of one output, before blending.
struct Geo {
    w: f32,
    h: f32,
    m: usize,
    active: usize,
    vertical: bool,
    on_left: bool,
    search: RectF,
    row: RectF,
    body_top: f32,
    /// The current workspace's card in the picker, and the step to a neighbour.
    picker: RectF,
    picker_step: f32,
    /// The app grid's first card and the step to the next.
    grid_first: RectF,
    grid_step: f32,
    /// The first thumbnail, the step to the next, the strip's centre and its depth.
    thumb_first: RectF,
    thumb_step: f32,
    strip_centre: (f32, f32),
    strip_depth: f32,
}

/// The largest `w`x`h` shape that fits `max_w`x`max_h`, as (w, h).
fn fit(w: f32, h: f32, max_w: f32, max_h: f32) -> (f32, f32) {
    let s = (max_w.max(1.0) / w).min(max_h.max(1.0) / h);
    ((w * s).max(1.0), (h * s).max(1.0))
}

impl Geo {
    fn new(full: Size<i32, Logical>, chrome: Chrome, n: usize, active: usize) -> Self {
        let (w, h) = (full.w.max(1) as f32, full.h.max(1) as f32);
        let m = n.max(1);
        let active = if n == 0 { 0 } else { active.min(n - 1) };
        let top = chrome.top.max(0) as f32;
        let left = chrome.left.max(0) as f32;
        let right = chrome.right.max(0) as f32;
        let work_h = (h - top).max(1.0);
        let sp = (work_h * VERTICAL_SPACING_RATIO).round().max(8.0);
        let min_sp = WORKSPACE_MIN_SPACING;
        // Search field, centred on the screen like GNOME's.
        let pill_w = (SEARCH_PILL_W.min(full.w - 2 * MARGIN).max(1)) as f32;
        let pill_h = crate::searchfield::sizes().height as f32;
        let search = RectF::new(((w - pill_w) / 2.0).floor(), top + sp, pill_w, pill_h);
        let search_bottom = search.y + search.h;
        // The bottom the picker's card keeps clear: a dash or bottom bar, or the
        // room GNOME's dash would take.
        let reserve = (chrome.bottom.max(0) as f32).max((h * DASH_STANDIN_RATIO).round());
        let box_bottom = (h - reserve - sp).max(search_bottom + sp + 1.0);
        let band = |extent: f32| {
            if n == 0 {
                0.0
            } else {
                (extent * 0.06).clamp(40.0, 88.0).floor()
            }
        };
        let inner_w = (w - left - right).max(1.0);
        let vertical = chrome.strip.vertical();
        let on_left = chrome.strip == StripEdge::Left;

        let (picker, picker_step, thumb_first, thumb_step, strip_centre, strip_depth);
        if !vertical {
            let strip_h = band(h);
            let strip_top = search_bottom + sp;
            let box_top = if n > 0 {
                strip_top + strip_h + sp
            } else {
                search_bottom + sp
            };
            let box_h = (box_bottom - box_top).max(1.0);
            let (cw, ch) = fit(w, h, inner_w - 2.0 * min_sp, box_h);
            picker = RectF::new(
                ((w - cw) / 2.0).clamp(left + min_sp, (w - right - min_sp - cw).max(left + min_sp)),
                box_top + (box_h - ch) / 2.0,
                cw,
                ch,
            );
            let spacing = ((inner_w - cw) / 2.0 - cw * 0.4).clamp(min_sp, WORKSPACE_MAX_SPACING);
            picker_step = cw + spacing;
            // Thumbnails: the screen's aspect at strip height, shrunk to fit.
            let avail_x = left + MARGIN as f32;
            let avail_w = (inner_w - 2.0 * MARGIN as f32).max(1.0);
            let nf = m as f32;
            let gap = THUMB_GAP as f32;
            let mut thh = strip_h.max(1.0);
            let mut thw = thh * w / h;
            let fit_w = ((avail_w - (nf - 1.0) * gap) / nf).max(1.0);
            if thw > fit_w {
                thw = fit_w;
                thh = thw * h / w;
            }
            let total = nf * thw + (nf - 1.0) * gap;
            thumb_first = RectF::new(
                // Under the search field, unless a side bar is in the way.
                ((w - total) / 2.0).clamp(avail_x, (avail_x + avail_w - total).max(avail_x)),
                strip_top + (strip_h - thh) / 2.0,
                thw,
                thh,
            );
            thumb_step = thw + gap;
            strip_centre = (thumb_first.x + total / 2.0, strip_top + strip_h / 2.0);
            strip_depth = strip_h;
        } else {
            let col_w = band(w);
            let col_x = if on_left {
                left + sp
            } else {
                w - right - sp - col_w
            };
            let box_top = search_bottom + sp;
            let box_h = (box_bottom - box_top).max(1.0);
            // The card leaves room for an equal sliver of the neighbour above
            // and the one below inside the box. Past the box they carry on up
            // to the screen edge, behind the search field and behind a dash,
            // so only the screen edge cuts them, as it cuts the side
            // neighbours of a horizontal strip.
            let peek = (box_h * 0.08).max(24.0);
            let share = if n > 0 { sp + col_w } else { 0.0 };
            let box_x = left + if on_left { share } else { 0.0 };
            let box_w = (inner_w - share).max(1.0);
            let (cw, ch) = fit(w, h, box_w - 2.0 * sp, box_h - 2.0 * (min_sp + peek));
            picker = RectF::new(
                box_x + (box_w - cw) / 2.0,
                box_top + (box_h - ch) / 2.0,
                cw,
                ch,
            );
            let spacing = ((box_h - ch) / 2.0 - ch * 0.4).clamp(min_sp, WORKSPACE_MAX_SPACING);
            picker_step = ch + spacing;
            let nf = m as f32;
            let gap = THUMB_GAP as f32;
            let mut thw = col_w.max(1.0);
            let mut thh = thw * h / w;
            let fit_h = ((box_h - (nf - 1.0) * gap) / nf).max(1.0);
            if thh > fit_h {
                thh = fit_h;
                thw = thh * w / h;
            }
            let total = nf * thh + (nf - 1.0) * gap;
            thumb_first = RectF::new(
                col_x + (col_w - thw) / 2.0,
                box_top + (box_h - total) / 2.0,
                thw,
                thh,
            );
            thumb_step = thh + gap;
            strip_centre = (col_x + col_w / 2.0, box_top + box_h / 2.0);
            strip_depth = col_w;
        }

        // The app grid's row: every card fits (GNOME's FitMode.ALL), as a group
        // centred under the search field.
        let row = RectF::new(
            left,
            search_bottom + sp,
            inner_w,
            (work_h * SMALL_WORKSPACE_RATIO).round().max(1.0),
        );
        let body_top = row.y + row.h + sp;
        let nf = m as f32;
        let avail = (row.w - min_sp * (nf + 1.0)).max(1.0);
        let mut cw = avail / nf;
        let mut ch = cw * h / w;
        if ch > row.h {
            ch = row.h;
            cw = ch * w / h;
        }
        let group = cw * nf + min_sp * (nf - 1.0);
        let x1 = ((w - group) / 2.0).clamp(
            row.x + min_sp,
            (row.x + row.w - min_sp - group).max(row.x + min_sp),
        );
        let grid_first = RectF::new(x1, row.y + (row.h - ch) / 2.0, cw, ch);
        let grid_step = cw + min_sp;

        Self {
            w,
            h,
            m,
            active,
            vertical,
            on_left,
            search,
            row,
            body_top,
            picker,
            picker_step,
            grid_first,
            grid_step,
            thumb_first,
            thumb_step,
            strip_centre,
            strip_depth,
        }
    }

    /// `r` moved `d` along the axis workspaces line up on in the picker.
    fn along(&self, r: RectF, d: f32) -> RectF {
        if self.vertical {
            r.offset(0.0, d)
        } else {
            r.offset(d, 0.0)
        }
    }

    /// Card `i` in `stage`.
    fn card(&self, stage: usize, i: usize, centre: f32) -> RectF {
        let d = i as f32
            - if stage == APP_GRID {
                self.active as f32
            } else {
                centre
            };
        let base = match stage {
            HIDDEN => {
                let step = if self.vertical { self.h } else { self.w } + WORKSPACE_MIN_SPACING;
                self.along(RectF::new(0.0, 0.0, self.w, self.h), d * step)
            }
            WINDOW_PICKER => self.along(self.picker, d * self.picker_step),
            _ => self.grid_first.offset(i as f32 * self.grid_step, 0.0),
        };
        base.scaled(1.0 - (1.0 - WORKSPACE_INACTIVE_SCALE) * d.abs().min(1.0))
    }

    /// Thumbnail `i` in `stage`: off beyond its edge on the desktop, in the strip
    /// in the picker, at half size and moved toward its edge in the app grid.
    fn thumb(&self, stage: usize, i: usize) -> RectF {
        let base = if self.vertical {
            self.thumb_first.offset(0.0, i as f32 * self.thumb_step)
        } else {
            self.thumb_first.offset(i as f32 * self.thumb_step, 0.0)
        };
        match stage {
            HIDDEN => {
                let ring = RING_W as f32;
                if !self.vertical {
                    RectF {
                        y: -(base.h + ring),
                        ..base
                    }
                } else if self.on_left {
                    RectF {
                        x: -(base.w + ring),
                        ..base
                    }
                } else {
                    RectF {
                        x: self.w + ring,
                        ..base
                    }
                }
            }
            WINDOW_PICKER => base,
            _ => {
                let (cx, cy) = self.strip_centre;
                let r = base.scaled_about(GRID_STRIP_SCALE, cx, cy);
                let d = self.strip_depth / 2.0;
                if !self.vertical {
                    r.offset(0.0, -d)
                } else if self.on_left {
                    r.offset(-d, 0.0)
                } else {
                    r.offset(d, 0.0)
                }
            }
        }
    }
}

/// The overview at stage weights `w` on an output of size `full`: `workspaces`
/// is how many workspaces THIS screen shows (0 = no strip, under
/// `layout.workspacesOnlyOnPrimary`), `active` the current one.
///
/// On the springy curve a weight goes a little past 0 or 1 mid-motion (see
/// [`StageAnim::weights`]). Rectangles, the spread and the grid's shift
/// follow it, so cards and windows bounce. Alphas, the rounding and the dim
/// are clamped to `[0, 1]`.
pub fn layout(
    full: Size<i32, Logical>,
    chrome: Chrome,
    workspaces: usize,
    active: usize,
    w: Weights,
) -> OverviewLayout {
    layout_at(full, chrome, workspaces, active, w, 0.0, None)
}

fn layout_at(
    full: Size<i32, Logical>,
    chrome: Chrome,
    workspaces: usize,
    active: usize,
    w: Weights,
    offset: f32,
    gap: Option<DepartingSlot>,
) -> OverviewLayout {
    let g = Geo::new(full, chrome, workspaces, active);
    let centre = g.active as f32 + if workspaces > 0 { offset } else { 0.0 };
    let cards = (0..g.m)
        .map(|i| {
            let at = centre + gap.map_or(0.0, |gap| gap.shift(g.active, i));
            blend_rect(
                w,
                [HIDDEN, WINDOW_PICKER, APP_GRID].map(|stage| g.card(stage, i, at)),
            )
            .round()
        })
        .collect();
    let departing = gap.map(|gap| {
        // The midpoint between the two neighbours on either side of the gap.
        let side = if g.active < gap.index { 1.0 } else { -1.0 };
        let at = centre + 0.5 - side * gap.size * 0.5;
        g.card(WINDOW_PICKER, gap.index, at)
            .scaled(gap.size)
            .round()
    });
    let thumbs = (0..workspaces)
        .map(|i| {
            blend_rect(
                w,
                [
                    g.thumb(HIDDEN, i),
                    g.thumb(WINDOW_PICKER, i),
                    g.thumb(APP_GRID, i),
                ],
            )
            .round()
        })
        .collect();
    let shift_away = (g.h - g.body_top).max(0.0);
    OverviewLayout {
        cards,
        centre,
        gap,
        departing,
        active: g.active,
        thumbs,
        agents: Vec::new(),
        strip_alpha: blend(w, [0.0, 1.0, 0.0]).clamp(0.0, 1.0),
        spread: blend(w, [0.0, 1.0, 0.0]),
        pill_alpha: blend(w, [0.0, 1.0, 0.0]).clamp(0.0, 1.0),
        grid_alpha: blend(w, [0.0, 0.0, 1.0]).clamp(0.0, 1.0),
        grid_shift: blend(w, [shift_away, shift_away, 0.0]).round() as i32,
        rounding: blend(w, [0.0, 1.0, 1.0]).clamp(0.0, 1.0),
        visible: blend(w, [0.0, 1.0, 1.0]).clamp(0.0, 1.0),
        search: g.search.round(),
        row: g.row.round(),
        body_top: g.body_top.round() as i32,
        picker_card: g.picker.round(),
    }
}

/// Justified exposé cells: place `sizes` windows inside `avail` in a near-square
/// grid, each scaled UNIFORMLY to fit its cell (never upscaled past 1.0 — miniatures
/// stay crisp) and centred in it; the last row is centred horizontally. Pure.
/// The column count that shows `n` windows largest, breaking ties toward fewer ROWS.
///
/// Fewer rows means MORE columns, which is the part that was wrong: the comparison
/// picked the smaller column count and therefore the taller grid, the opposite of what
/// its comment claimed, and at scale 1.0 — where several layouts score identically —
/// it could pick a single vertical column over a perfectly good wide one.
/// The column count that maximizes `score(cols)`, breaking ties toward wider
/// grids so fewer rows are used when scores match.
fn best_columns_by<T, F>(n: i32, score: F) -> i32
where
    F: Fn(i32) -> T,
    T: FnOrder,
{
    (1..=n)
        .max_by(|a, b| score(*a).cmp_order(&score(*b)).then(a.cmp(b)))
        .unwrap_or(1)
}

trait FnOrder {
    fn cmp_order(&self, other: &Self) -> std::cmp::Ordering;
}

impl FnOrder for f32 {
    fn cmp_order(&self, other: &Self) -> std::cmp::Ordering {
        self.partial_cmp(other).unwrap_or(std::cmp::Ordering::Equal)
    }
}

impl FnOrder for (usize, f32) {
    fn cmp_order(&self, other: &Self) -> std::cmp::Ordering {
        self.0
            .cmp(&other.0)
            .then_with(|| self.1.cmp_order(&other.1))
    }
}

#[cfg(test)]
fn best_columns(n: i32, score: impl Fn(i32) -> f32) -> i32 {
    best_columns_by(n, score)
}

/// One spread window slot inside the overview picker card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpreadCell {
    pub preview: Rectangle<i32, Logical>,
    /// True when the cell reserved space below `preview` for the app icon
    /// overhang and name pill and `preview` is large enough to carry them.
    pub has_chrome: bool,
}

/// Compute the overview spread cells inside `avail`, reserving room below each
/// preview for its app icon overhang and name pill whenever the cell height fits
/// both without crowding tiny previews.
pub fn spread_cells(
    avail: Rectangle<i32, Logical>,
    sizes: &[Size<i32, Logical>],
) -> Vec<SpreadCell> {
    let n = sizes.len() as i32;
    if n == 0 || avail.size.w <= 0 || avail.size.h <= 0 {
        return Vec::new();
    }
    let cell_metrics = |cols: i32| {
        let rows = (n + cols - 1) / cols;
        // Shrink gaps before shrinking cells so a tiny area never pushes cells
        // outside `avail`.
        let gap_x = SPREAD_GAP.min(avail.size.w / (cols + 1));
        let gap_y = SPREAD_GAP.min(avail.size.h / (rows + 1));
        let cell_w = ((avail.size.w - (cols + 1) * gap_x) / cols).max(1);
        let cell_h_total = ((avail.size.h - (rows + 1) * gap_y) / rows).max(1);
        let can_reserve_footer = cell_h_total >= WIN_CHROME_MIN_PREVIEW + WIN_CHROME_BELOW;
        let cell_h_with_footer = (cell_h_total - WIN_CHROME_BELOW).max(1);
        (
            rows,
            gap_x,
            gap_y,
            cell_w,
            cell_h_total,
            can_reserve_footer,
            cell_h_with_footer,
        )
    };
    let fit_in_cell =
        |sz: Size<i32, Logical>, cw: i32, ch_total: i32, can_reserve: bool, ch_footer: i32| {
            let (w, h) = (sz.w.max(1) as f32, sz.h.max(1) as f32);
            if can_reserve {
                let s = (cw as f32 / w).min(ch_footer as f32 / h).min(1.0);
                let dw = ((w * s) as i32).clamp(1, avail.size.w);
                let dh = ((h * s) as i32).clamp(1, avail.size.h);
                if dw >= WIN_CHROME_MIN_PREVIEW && dh >= WIN_CHROME_MIN_PREVIEW {
                    return (s, dw, dh, ch_footer, WIN_CHROME_BELOW, true);
                }
            }
            let s = (cw as f32 / w).min(ch_total as f32 / h).min(1.0);
            let dw = ((w * s) as i32).clamp(1, avail.size.w);
            let dh = ((h * s) as i32).clamp(1, avail.size.h);
            (s, dw, dh, ch_total, 0, false)
        };
    // Pick the column count that keeps the most windows eligible for icons and
    // labels, then keeps miniatures largest instead of always taking
    // ceil(sqrt(n)). On a wide output three windows fit one row at about 1/3
    // scale, where a square grid leaves a half-empty second row and tiny tiles.
    // Score is the mean per-window fit scale, with ties broken toward wider rows.
    let cols = best_columns_by(n, |c| {
        let (_, _, _, cw, ch_total, can_reserve, ch_footer) = cell_metrics(c);
        let mut labeled = 0usize;
        let mut total = 0.0f32;
        for &sz in sizes {
            let (s, _, _, _, _, has_chrome) = fit_in_cell(sz, cw, ch_total, can_reserve, ch_footer);
            if has_chrome {
                labeled += 1;
            }
            total += s;
        }
        (labeled, total / n as f32)
    });
    let (rows, gap_x, gap_y, cell_w, cell_h_total, can_reserve_footer, cell_h_with_footer) =
        cell_metrics(cols);

    sizes
        .iter()
        .enumerate()
        .map(|(i, &sz)| {
            let i = i as i32;
            let (row, col) = (i / cols, i % cols);
            // Center the last possibly short row horizontally inside `avail`.
            let in_row = if row == rows - 1 {
                n - row * cols
            } else {
                cols
            };
            let row_w = in_row * cell_w + (in_row - 1) * gap_x;
            let x0 = avail.loc.x + ((avail.size.w - row_w) / 2).max(0);
            let cell_x = x0 + col * (cell_w + gap_x);
            let cell_y = avail.loc.y + gap_y + row * (cell_h_total + gap_y);
            let (_, dw, dh, cell_h, footer, has_chrome) = fit_in_cell(
                sz,
                cell_w,
                cell_h_total,
                can_reserve_footer,
                cell_h_with_footer,
            );
            // Clamp inside `avail` regardless of rounding in the cell math.
            let x = (cell_x + (cell_w - dw) / 2).clamp(
                avail.loc.x,
                (avail.loc.x + avail.size.w - dw).max(avail.loc.x),
            );
            let max_y = (avail.loc.y + avail.size.h - dh - footer).max(avail.loc.y);
            let y = (cell_y + (cell_h - dh) / 2).clamp(avail.loc.y, max_y);
            let preview = Rectangle::new((x, y).into(), (dw, dh).into());
            SpreadCell {
                preview,
                has_chrome,
            }
        })
        .collect()
}

#[cfg(test)]
pub fn spread_rects(
    avail: Rectangle<i32, Logical>,
    sizes: &[Size<i32, Logical>],
) -> Vec<Rectangle<i32, Logical>> {
    spread_cells(avail, sizes)
        .into_iter()
        .map(|c| c.preview)
        .collect()
}

/// `r` (in the frame of `from`) at the same place in `to`.
fn map_rect(
    r: Rectangle<i32, Logical>,
    from: Rectangle<i32, Logical>,
    to: Rectangle<i32, Logical>,
) -> RectF {
    let sx = to.size.w as f32 / from.size.w.max(1) as f32;
    let sy = to.size.h as f32 / from.size.h.max(1) as f32;
    RectF::new(
        to.loc.x as f32 + (r.loc.x - from.loc.x) as f32 * sx,
        to.loc.y as f32 + (r.loc.y - from.loc.y) as f32 * sy,
        r.size.w as f32 * sx,
        r.size.h as f32 * sy,
    )
}

/// The current workspace's windows owned by `output` (all of them for `None`),
/// back to front (Space order), with their OUTPUT-LOCAL desktop rects.
fn spread_stacking(
    state: &WorkspaceCore,
    origin: Point<i32, Logical>,
    output: Option<&Output>,
) -> Vec<(Window, Rectangle<i32, Logical>)> {
    // ONLY this output's windows. The overview is drawn once per output, so
    // spreading the whole space here put a miniature of every window on every
    // screen — one terminal became three, one per monitor (triple-head report).
    let on_output: Vec<&Window> = match output {
        Some(o) => state
            .space
            .elements()
            .filter(|w| state.output_name_for_window(w) == o.name())
            .collect(),
        None => state.space.elements().collect(),
    };
    on_output
        .into_iter()
        .filter(|w| w.alive())
        .filter_map(|w| {
            // Convert element locations from global to output-local coordinates
            // so the zoom morph starts from the window's real position on this
            // screen instead of jumping down-right by the output origin first.
            let loc = state.space.element_location(w)? - origin;
            Some((w.clone(), Rectangle::new(loc, w.geometry().size)))
        })
        .collect()
}

impl WorkspaceCore {
    /// Use the same sample as the last live frame, including for hit tests
    /// and captures. The render pass advances it in refresh_spread.
    fn picker_motion(
        &self,
        output: Option<&Output>,
        count: usize,
        w: Weights,
    ) -> (f32, Option<DepartingSlot>) {
        let sample = self
            .ws_slide
            .as_ref()
            .filter(|_| count > 0)
            .and_then(|slide| {
                let name = output?.name();
                let screen = self.overview.spread.screens.get(&name)?;
                let at = self.start_time + screen.sampled();
                slide
                    .shows_on(&name, at)
                    .then(|| (slide, slide.offset(at).0 as f32))
            });
        let offset = sample.map_or(0.0, |(_, x)| x);
        let gap = sample.and_then(|(slide, x)| {
            let mut slot = slide.departing_slot(x)?;
            slot.size *= w[WINDOW_PICKER].clamp(0.0, 1.0);
            (slot.size > 0.0 && !self.workspaces.iter().any(|ws| ws.stable_id == slot.id))
                .then_some(slot)
        });
        (offset, gap)
    }

    fn card_layout(
        &self,
        full: Size<i32, Logical>,
        output: Option<&Output>,
        w: Weights,
    ) -> OverviewLayout {
        let count = output.map_or(self.workspaces.len(), |o| self.workspaces_for_output(o));
        let (offset, gap) = self.picker_motion(output, count, w);
        let chrome = self.overview_chrome();
        let mut lay = layout_at(full, chrome, count, self.active_workspace, w, offset, gap);
        if count > 0 {
            let vertical = chrome.strip.vertical();
            let start = if vertical {
                lay.search.loc.y + lay.search.size.h
            } else {
                chrome.left.max(0)
            };
            lay.agents = crate::agent_row::place(
                &lay.thumbs,
                vertical,
                THUMB_GAP,
                start + MARGIN,
                self.agent_screens().iter().map(|s| s.2),
            );
        }
        lay
    }

    /// How wide the drawn name of `window` is, when it has one.
    fn window_pill_w(&self, window: &Window) -> Option<i32> {
        let id = crate::layout::window_state(window)?.id;
        self.overview.win_labels.get(&id).map(|c| c.pill_w)
    }

    fn picker_row_stale(&self, output: Option<&Output>) -> bool {
        output.is_some_and(|o| {
            self.overview
                .spread
                .screens
                .get(&o.name())
                .is_some_and(|s| s.row_stale)
                && self.workspaces_for_output(o) > 0
        })
    }

    pub(crate) fn overview_hit(
        &self,
        full: Size<i32, Logical>,
        pos: Point<f64, Logical>,
        output: Option<&Output>,
    ) -> OverviewHit {
        let w = output.map_or_else(
            || without_grid(self.overview_weights()),
            |o| self.overview_weights_for(o),
        );
        let lay = self.card_layout(full, output, w);
        let hit = hit_layout(
            full,
            pos,
            &lay,
            self.bar_bands_of(output),
            self.picker_target_on(output),
        );
        if hit != OverviewHit::SearchClear && self.picker_row_stale(output) {
            return OverviewHit::Ignore;
        }
        hit
    }
}

/// The current workspace's windows on `output` with the rects they are drawn at
/// for `lay`, each one's exposé slot, and its settled `SpreadCell` so the
/// renderer keeps label pill widths fixed through the entry and exit motion.
///
/// The list is BACK TO FRONT in stacking order: iterate it reversed for front to
/// back element order.
fn spread_windows_with_settled(
    state: &WorkspaceCore,
    full: Size<i32, Logical>,
    origin: Point<i32, Logical>,
    lay: &OverviewLayout,
    output: Option<&Output>,
) -> Vec<(Window, Rectangle<i32, Logical>, usize, SpreadCell)> {
    let card = lay.tile();
    let picker = lay.picker_card;
    let screen = Rectangle::<i32, Logical>::from_size(full);
    let stacking = spread_stacking(state, origin, output);
    let memory = output.and_then(|o| state.overview.spread.screens.get(&o.name()));
    let previous: &[Window] = memory.map(|m| m.order()).unwrap_or(&[]);
    // The time the last frame was drawn at, so hit tests and captures see the
    // picture on screen.
    let now = memory
        .map(|m| m.sampled())
        .unwrap_or_else(|| state.start_time.elapsed());
    let s = lay.spread_for(lay.active);
    crate::spread_motion::place(&stacking, previous, picker)
        .into_iter()
        .map(|p| {
            let at_home = map_rect(p.scene, screen, card);
            // Where the miniature is drawn: its glide when one is remembered,
            // else its cell. As fractions of the picker card, carried into `card`.
            let f = memory
                .and_then(|m| m.shown(&p.key, now))
                .unwrap_or_else(|| crate::spread_motion::Frac::of(p.cell, picker));
            let r = spread_rect(card, at_home, f, s);
            (
                p.key,
                r.round(),
                p.slot,
                SpreadCell {
                    preview: p.cell,
                    has_chrome: p.chrome,
                },
            )
        })
        .collect()
}

fn spread_rect(
    card: Rectangle<i32, Logical>,
    at_home: RectF,
    f: crate::spread_motion::Frac,
    s: f32,
) -> RectF {
    let in_cell = RectF::new(
        card.loc.x as f32 + f.x * card.size.w as f32,
        card.loc.y as f32 + f.y * card.size.h as f32,
        f.w * card.size.w as f32,
        f.h * card.size.h as f32,
    );
    RectF::new(
        at_home.x + (in_cell.x - at_home.x) * s,
        at_home.y + (in_cell.y - at_home.y) * s,
        at_home.w + (in_cell.w - at_home.w) * s,
        at_home.h + (in_cell.h - at_home.h) * s,
    )
}

impl WorkspaceCore {
    /// Bring `output`'s exposé memory up to date for this frame: hand out the
    /// slots, and start a glide for every miniature whose cell moved. Called
    /// once per output frame while the overview is drawn.
    pub fn refresh_spread(&mut self, output: &Output) {
        let Some(geo) = self.space.output_geometry(output) else {
            return;
        };
        let ws_count = self.workspaces_for_output(output);
        let picker = layout(
            geo.size,
            self.overview_chrome(),
            ws_count,
            self.active_workspace,
            settled(WINDOW_PICKER),
        )
        .picker_card;
        let stacking = spread_stacking(self, geo.loc, Some(output));
        let now = self.start_time.elapsed();
        let dur = Duration::from_millis(self.stage_motion_ms().max(0) as u64);
        let name = output.name();
        // A screen that mirrors another draws the source's overview and never
        // samples its own again, so its memory goes: a glide it had in flight
        // would otherwise keep frames coming until the overview closed.
        let live: Vec<String> = self
            .space
            .outputs()
            .map(|o| o.name())
            .filter(|n| {
                self.displays
                    .mirror_source(n)
                    .is_none_or(|src| !self.space.outputs().any(|o| o.name() == *src))
            })
            .collect();
        let motion = &mut self.overview.spread;
        motion.retain_screens(|n| live.iter().any(|l| l == n));
        let screen = motion.screens.entry(name.clone()).or_default();
        let placed = crate::spread_motion::place(&stacking, screen.order(), picker);
        let arrival = motion.arrival.as_ref().filter(|a| a.output == name);
        screen.update(&placed, picker, now, dur, crate::scene::curve(), arrival);
        if arrival.is_some_and(|a| placed.iter().any(|p| p.key == a.key)) {
            motion.arrival = None;
        }
    }

    /// True while the last frame drew an exposé miniature short of its cell
    /// (keeps frames coming until one draws them all settled).
    pub fn overview_spread_gliding(&self) -> bool {
        self.overview_render_active() && self.overview.spread.needs_frame()
    }

    /// The user drops `window` at `hit`, on the screen `screen`.
    pub(crate) fn drop_in_overview(
        &mut self,
        drag: &OverviewDrag,
        window: &Window,
        hit: OverviewHit,
        screen: &str,
    ) {
        let thumb = match hit {
            OverviewHit::Thumb(i) => Some(i),
            _ => None,
        };
        let hidden = |i: &usize| *i != self.active_workspace;
        if let Some(i) = thumb.filter(hidden) {
            // The layouts of the open workspace have nothing to do with it.
            self.move_window_to(window, i, Some(screen));
        } else {
            if hit != OverviewHit::Ignore && self.move_window_to_screen(window, screen) {
                // Its miniature glides in from the ghost.
                self.note_overview_drop(drag, window);
                self.arrange_all();
                self.queue_redraw();
            }
            if let Some(i) = thumb {
                self.move_window_to_workspace(window, i);
            }
        }
        // Moved to another workspace: it is not in this exposé, so no glide in from
        // the ghost later.
        if thumb.is_some() && !self.space.elements().any(|w| w == window) {
            self.overview.spread.forget_arrival(window);
        }
        // A workspace that the drop has emptied goes now, and not when the overview closes.
        // That changes the numbers of the others, so `hit` has to be done with.
        self.refresh_windows_snapshot();
    }

    /// A window was dropped from the overview: remember where its ghost was, so
    /// its miniature glides into its new cell on the screen it landed on.
    pub fn note_overview_drop(&mut self, drag: &OverviewDrag, window: &Window) {
        let Some(output) = self
            .space
            .outputs()
            .find(|o| o.name() == drag.output)
            .cloned()
        else {
            return;
        };
        let lay = layout(
            drag.out_size,
            self.overview_chrome(),
            self.workspaces_for_output(&output),
            self.active_workspace,
            settled(WINDOW_PICKER),
        );
        let rect = ghost_rect(&lay, drag.out_size, window.geometry().size, drag.pos);
        self.overview.spread.arrival = Some(crate::spread_motion::Arrival {
            key: window.clone(),
            output: drag.output.clone(),
            rect,
            at: self.start_time.elapsed(),
        });
    }
}

/// The drag ghost: the dragged window at thumbnail scale, centred on the cursor
/// (`pos`, output-local).
fn ghost_rect(
    lay: &OverviewLayout,
    full: Size<i32, Logical>,
    gsize: Size<i32, Logical>,
    pos: Point<f64, Logical>,
) -> Rectangle<i32, Logical> {
    let gs = if full.w > 0 {
        (lay.thumbs.first().map(|t| t.size.w).unwrap_or(160) as f64 / full.w as f64).max(0.05)
    } else {
        0.1
    };
    Rectangle::new(
        (
            (pos.x - gsize.w as f64 * gs / 2.0) as i32,
            (pos.y - gsize.h as f64 * gs / 2.0) as i32,
        )
            .into(),
        (
            ((gsize.w as f64 * gs) as i32).max(1),
            ((gsize.h as f64 * gs) as i32).max(1),
        )
            .into(),
    )
}

/// Read `(title, app_id)` from a window's xdg toplevel state.
pub(crate) fn window_metadata(window: &Window) -> (String, String) {
    let toplevel = window.toplevel();
    toplevel.map_or_else(Default::default, |t| surface_metadata(t.wl_surface()))
}

/// The same for the toplevel's surface. Any thread may ask.
pub(crate) fn surface_metadata(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> (String, String) {
    smithay::wayland::compositor::with_states(surface, |states| {
        states
            .data_map
            .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
            .map(|d| {
                let g = d.lock().unwrap();
                (
                    g.title.clone().unwrap_or_default(),
                    g.app_id.clone().unwrap_or_default(),
                )
            })
            .unwrap_or_default()
    })
}

/// Collapse control characters and whitespace runs to single spaces and cap to
/// `MAX_WIN_LABEL_CHARS` characters so untrusted window titles stay bounded.
fn sanitize_window_label(raw: &str) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    let mut pending_space = false;
    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count >= MAX_WIN_LABEL_CHARS {
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= MAX_WIN_LABEL_CHARS {
            break;
        }
        out.push(ch);
        count += 1;
    }
    out
}

/// Pick the text shown in a window preview's name pill. Window title comes
/// first, then the `.desktop` app name, then the `app_id` without a `.desktop`
/// suffix.
fn window_display_label(title: &str, desktop_name: Option<&str>, app_id: &str) -> Option<String> {
    let clean_title = sanitize_window_label(title);
    if !clean_title.is_empty() {
        return Some(clean_title);
    }
    if let Some(name) = desktop_name {
        let clean_name = sanitize_window_label(name);
        if !clean_name.is_empty() {
            return Some(clean_name);
        }
    }
    let trimmed = app_id.trim();
    let stripped = trimmed
        .strip_suffix(".desktop")
        .or_else(|| trimmed.strip_suffix(".DESKTOP"))
        .unwrap_or(trimmed);
    let clean_id = sanitize_window_label(stripped);
    (!clean_id.is_empty()).then_some(clean_id)
}

/// The app icon rectangle for a window preview at `dest`, centred on and
/// straddling its bottom edge. Returns `None` when `dest` is too small.
pub fn window_icon_rect(dest: Rectangle<i32, Logical>) -> Option<Rectangle<i32, Logical>> {
    if dest.size.w < WIN_CHROME_MIN_PREVIEW || dest.size.h < WIN_CHROME_MIN_PREVIEW {
        return None;
    }
    let x = dest.loc.x + (dest.size.w - WIN_ICON) / 2;
    let y = dest.loc.y + dest.size.h - (WIN_ICON - WIN_ICON_OVERHANG);
    Some(Rectangle::new((x, y).into(), (WIN_ICON, WIN_ICON).into()))
}

/// The rounded name pill rectangle below a window preview at `dest`, centred
/// horizontally. Returns `None` when `dest` is too small or `pill_w` is zero.
pub fn window_label_rect(
    dest: Rectangle<i32, Logical>,
    pill_w: i32,
) -> Option<Rectangle<i32, Logical>> {
    if dest.size.w < WIN_CHROME_MIN_PREVIEW || dest.size.h < WIN_CHROME_MIN_PREVIEW || pill_w <= 0 {
        return None;
    }
    let x = dest.loc.x + (dest.size.w - pill_w) / 2;
    let y = dest.loc.y + dest.size.h + WIN_ICON_OVERHANG + WIN_LABEL_GAP;
    Some(Rectangle::new((x, y).into(), (pill_w, WIN_LABEL_H).into()))
}

/// A button, icon or name shows only while it fits on its card. Past the edge it
/// would cover a neighbour, which takes the clicks there.
fn on_card(
    card: Rectangle<i32, Logical>,
    r: Option<Rectangle<i32, Logical>>,
) -> Option<Rectangle<i32, Logical>> {
    r.filter(|r| card.contains_rect(*r))
}

/// Shared visibility predicate for window preview icons and name pills.
/// Returns the ramp alpha in `0.0..=1.0`, or `None` when decorations are hidden.
fn window_chrome_alpha(weights: Weights) -> Option<f32> {
    if weights[WINDOW_PICKER] < 0.5 {
        return None;
    }
    let alpha = ((weights[WINDOW_PICKER] - 0.5) * 2.0).clamp(0.0, 1.0);
    (alpha > 0.01).then_some(alpha)
}

/// Test whether `p` hits a window preview's overhanging app icon or drawn name
/// pill.
fn window_decoration_contains(
    card: Rectangle<i32, Logical>,
    dest: Rectangle<i32, Logical>,
    has_chrome: bool,
    pill_w: Option<i32>,
    p: Point<i32, Logical>,
) -> bool {
    has_chrome
        && [
            window_icon_rect(dest),
            pill_w.and_then(|w| window_label_rect(dest, w)),
        ]
        .into_iter()
        .any(|r| on_card(card, r).is_some_and(|r| r.contains(p)))
}

/// A window's lowercased search haystack: `"<title> <app_id>"`. Empty for a window
/// with no toplevel metadata. Read straight from the xdg toplevel state.
pub fn window_search_text(window: &Window) -> String {
    let (title, app_id) = window_metadata(window);
    if title.is_empty() && app_id.is_empty() {
        return String::new();
    }
    format!("{title} {app_id}").to_lowercase()
}

/// Does `window` match the already-lowercased `query`? An empty query matches
/// everything (no filter).
pub fn window_matches(window: &Window, query_lower: &str) -> bool {
    query_lower.is_empty() || window_search_text(window).contains(query_lower)
}

/// Wrap `cur + delta` into `0..n` (requires `n > 0`); `cur` is first clamped into
/// range in case the match set shrank under it. Pure — the search-nav arithmetic.
fn wrap_sel(cur: usize, delta: i32, n: usize) -> usize {
    let n = n as i32;
    let cur = (cur as i32).min(n - 1);
    (((cur + delta) % n + n) % n) as usize
}

/// Grow `scrims` so index `idx` exists, then hand back that buffer. Reused slots keep
/// a stable render-element id across frames (correct damage while the count holds).
fn ensure_scrim(scrims: &mut Vec<SolidColorBuffer>, idx: usize) -> &mut SolidColorBuffer {
    while scrims.len() <= idx {
        scrims.push(SolidColorBuffer::new((0, 0), [0.0; 4]));
    }
    &mut scrims[idx]
}

/// The close button for a miniature at `dest`: a circle straddling its top-right
/// corner. The overhang (a third of the button) always lands inside the spread's
/// own gap — cells are inset by `SPREAD_GAP`, which is larger — so it never
/// leaves the tile. Returns None for previews too small to carry one without
/// swallowing the thumbnail.
pub fn close_button_rect(dest: Rectangle<i32, Logical>) -> Option<Rectangle<i32, Logical>> {
    if dest.size.w < CLOSE_BTN * 2 || dest.size.h < CLOSE_BTN * 2 {
        return None;
    }
    let x = dest.loc.x + dest.size.w - CLOSE_BTN * 2 / 3;
    let y = dest.loc.y - CLOSE_BTN / 3;
    Some(Rectangle::new((x, y).into(), (CLOSE_BTN, CLOSE_BTN).into()))
}

/// The window whose overview close button sits under `pos`, if any. Checked BEFORE
/// [`window_at`] so the button wins over the miniature.
///
/// Only the front card takes clicks on its windows and buttons.
pub fn close_button_at(
    state: &WorkspaceCore,
    full: Size<i32, Logical>,
    origin: Point<i32, Logical>,
    pos: Point<f64, Logical>,
    output: Option<&Output>,
) -> Option<Window> {
    if full.w <= 0
        || full.h <= 0
        || !state.overview.search.is_empty()
        || state.picker_row_stale(output)
    {
        return None;
    }
    let w = match output {
        Some(o) => state.overview_weights_for(o),
        None => without_grid(state.overview_weights()),
    };
    // The buttons are drawn only while the picker is most of the picture.
    if w[WINDOW_PICKER] < 0.5 {
        return None;
    }
    let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
    let lay = state.card_layout(full, output, w);
    if !lay.can_hit_window(full, p) || lay.visible_thumbs().any(|(_, r)| r.contains(p)) {
        return None;
    }
    let front_to_back: Vec<_> = spread_windows_with_settled(state, full, origin, &lay, output)
        .into_iter()
        .rev()
        .map(|(window, dest, _, cell)| {
            let pill_w = state.window_pill_w(&window);
            let chrome = cell.has_chrome && window_chrome_alpha(w).is_some();
            (window, dest, chrome, pill_w)
        })
        .collect();
    close_target(&front_to_back, lay.tile(), p)
}

/// A window, its place, whether its icon and name show, and the name's width.
type Miniature<K> = (K, Rectangle<i32, Logical>, bool, Option<i32>);

/// Whose close button takes a click at `p`, given the miniatures front to
/// back, each with whether its icon and name show and how wide the name is.
/// Miniatures overlap while they glide: a button is only hit where it is
/// visible, so the scan stops at the first body, icon or name that covers `p`.
fn close_target<K: Clone>(
    front_to_back: &[Miniature<K>],
    card: Rectangle<i32, Logical>,
    p: Point<i32, Logical>,
) -> Option<K> {
    for (k, dest, has_chrome, pill_w) in front_to_back {
        if on_card(card, close_button_rect(*dest)).is_some_and(|r| r.contains(p)) {
            return Some(k.clone());
        }
        if dest.contains(p) || window_decoration_contains(card, *dest, *has_chrome, *pill_w, p) {
            return None;
        }
    }
    None
}

/// What a click in the window picker lands on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewHit {
    Thumb(usize),
    /// The picture of an AI workspace: a click there opens Watch.
    Agent(usize),
    Tile,
    Backdrop,
    /// The search field: a click there does nothing. It neither switches to a
    /// neighbour drawn behind it nor leaves the overview.
    Ignore,
    /// The clear icon at the search field's right end: empties the query.
    SearchClear,
}

/// `chrome` lays the overview out (the layout output's, on every screen);
/// `bands` are the bars of the screen the click is on (see
/// [`WorkspaceCore::bar_bands_of`]). `include_peeks`: the neighbour cards beside the
/// current one count as targets (they switch to their workspace, and take
/// dropped windows). Only while the picker is the stage on this screen, or a
/// hit maps to a card not drawn there.
#[cfg(test)]
pub fn hit(
    full: Size<i32, Logical>,
    pos: Point<f64, Logical>,
    workspaces: usize,
    active: usize,
    chrome: Chrome,
    bands: Chrome,
    include_peeks: bool,
) -> OverviewHit {
    let lay = layout(full, chrome, workspaces, active, settled(WINDOW_PICKER));
    hit_layout(full, pos, &lay, bands, include_peeks)
}

fn hit_layout(
    full: Size<i32, Logical>,
    pos: Point<f64, Logical>,
    lay: &OverviewLayout,
    bands: Chrome,
    include_peeks: bool,
) -> OverviewHit {
    let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
    for (i, r) in lay.visible_thumbs() {
        if r.contains(p) {
            return OverviewHit::Thumb(i);
        }
    }
    if lay.strip_alpha > 0.01 {
        if let Some(i) = crate::agent_row::at(&lay.agents, p) {
            return OverviewHit::Agent(i);
        }
    }
    if crate::searchfield::clear_rect(lay.search).contains(p) {
        return OverviewHit::SearchClear;
    }
    if lay.search.contains(p) {
        return OverviewHit::Ignore;
    }
    if let Some(i) = lay.front_card_at(full, p) {
        if i == lay.active {
            return OverviewHit::Tile;
        }
        if include_peeks && peek_target_at(full, bands, lay, p) {
            return OverviewHit::Thumb(i);
        }
    }
    if lay
        .departing
        .and_then(|r| visible_card(r, full))
        .is_some_and(|r| r.contains(p))
    {
        return OverviewHit::Ignore;
    }
    OverviewHit::Backdrop
}

/// Can a neighbour card take a click at `p`? Only where it is on screen and not
/// behind something drawn in front of it. With the strip on a side the
/// neighbours above and below run behind the search field and the bars, and a
/// click there belongs to those, never to the card. The bars' own surfaces take
/// their clicks before the overview sees them; the whole bands of this
/// screen's bars (`bands`) are left out here as well, so a click on a dock's
/// transparent edge does not switch workspaces.
fn peek_target_at(
    full: Size<i32, Logical>,
    bands: Chrome,
    lay: &OverviewLayout,
    p: Point<i32, Logical>,
) -> bool {
    let (top, bottom) = (bands.top.max(0), bands.bottom.max(0));
    let (left, right) = (bands.left.max(0), bands.right.max(0));
    let open_size = (
        (full.w - left - right).max(0),
        (full.h - top - bottom).max(0),
    );
    let open = Rectangle::<i32, Logical>::new((left, top).into(), open_size.into());
    open.contains(p) && !lay.search.contains(p)
}

/// Inverse of the tile/thumbnail mapping: a screen point inside `dest` (a miniature
/// of the `full` scene) back to SCENE coordinates; `None` outside `dest` or for
/// degenerate rects. Pure — unit-tested against the forward layout().
pub fn unmap_point(
    dest: Rectangle<i32, Logical>,
    full: Size<i32, Logical>,
    pos: Point<f64, Logical>,
) -> Option<Point<f64, Logical>> {
    let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
    if !dest.contains(p) || dest.size.w <= 0 || full.w <= 0 {
        return None;
    }
    let s = dest.size.w as f64 / full.w as f64;
    if s <= 0.0 {
        return None;
    }
    Some(
        (
            (pos.x - dest.loc.x as f64) / s,
            (pos.y - dest.loc.y as f64) / s,
        )
            .into(),
    )
}

/// The window whose miniature sits under `pos` in the overview, if any:
/// a spread cell (active workspace) or a point inside a thumbnail (any workspace;
/// stashed windows hit-test topmost-first against their stashed rects). Drives the
/// drag's grab and its drop feedback.
pub fn window_at(
    state: &WorkspaceCore,
    full: Size<i32, Logical>,
    origin: Point<i32, Logical>,
    pos: Point<f64, Logical>,
    output: Option<&Output>,
) -> Option<(Window, usize)> {
    if full.w <= 0 || full.h <= 0 || state.picker_row_stale(output) {
        return None;
    }
    let live_weights = match output {
        Some(o) => state.overview_weights_for(o),
        None => without_grid(state.overview_weights()),
    };
    let lay = state.card_layout(full, output, live_weights);

    // Thumbnails first (they sit above the spread in z, though they never overlap).
    for (i, th) in lay.visible_thumbs() {
        let Some(sp) = unmap_point(th, full, pos) else {
            continue;
        };
        if i == state.active_workspace {
            // Drag active windows from the spread, not the strip.
            return None;
        }
        // Stash order is back-to-front (it mirrors Space order): scan topmost-first.
        // Only this screen's stashed windows: the thumbnail draws the same subset, so
        // testing the rest would put invisible click targets over it.
        for (w, loc) in state.workspaces[i].stashed.iter().rev() {
            if !w.alive() {
                continue;
            }
            if let Some(o) = output {
                if !state.stash_belongs_to(w, *loc, &o.name()) {
                    continue;
                }
            }
            // Same output-local frame the thumbnail RENDERS in (stash locs are
            // global) — or clicks land on the wrong window off-origin outputs.
            let rect = Rectangle::new(*loc - origin, w.geometry().size);
            let spi: Point<i32, Logical> = (sp.x as i32, sp.y as i32).into();
            if rect.contains(spi) {
                return Some((w.clone(), i));
            }
        }
        return None;
    }

    // Hit-test previews and their visible app icons and name pills in paint
    // order (front to back), matching the live geometry `card_windows` draws so
    // a front preview cannot lose clicks to a rear window's covered icon while
    // exposed overhangs stay clickable.
    let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
    if !lay.can_hit_window(full, p) {
        return None;
    }
    let chrome_visible = window_chrome_alpha(live_weights).is_some();
    // A search draws only the windows that match.
    let query = state.overview.search.to_lowercase();
    if let Some((w, _, _, _)) = spread_windows_with_settled(state, full, origin, &lay, output)
        .into_iter()
        .rev()
        .filter(|(w, ..)| window_matches(w, &query))
        .find(|(w, r, _, cell)| {
            let deco_hit = chrome_visible && {
                let pill_w = state.window_pill_w(w);
                window_decoration_contains(lay.tile(), *r, cell.has_chrome, pill_w, p)
            };
            deco_hit
                || (r.contains(p)
                    && (lay.spread_for(lay.active) >= 0.999 || lay.tile().contains(p)))
        })
    {
        return Some((w, state.active_workspace));
    }
    None
}

// --- rendering -----------------------------------------------------------------------

/// Is `surface` the live system modal (workspace-prompt)? Frame builders leave it out of
/// their own layer passes because [`modal_elements`] draws it on top of everything.
pub(crate) fn is_live_modal(
    state: &WorkspaceCore,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> bool {
    state
        .modal
        .as_ref()
        .is_some_and(|m| m.alive() && m == surface)
}

/// Is a layer with `namespace` the app grid client while the overview is not
/// showing the app grid? It stays mapped for a moment after a hide while the
/// overview fades it out, and no other scene may draw it then.
pub(crate) fn grid_put_away(state: &WorkspaceCore, namespace: &str) -> bool {
    namespace == GRID_NAMESPACE && !state.overview.app_grid
}

/// The live system modal's surface tree and popups, if it is mapped on `output`.
///
/// Every frame builder (udev, winit, captures) puts these first, under only the
/// cursor, and every layer pass skips the modal via [`is_live_modal`]. So nothing
/// else can be drawn over the prompt while it is up: not another client's Overlay
/// layer or popup, not a fullscreen window, not the overview or the shell chrome.
pub(crate) fn modal_elements<R>(
    state: &WorkspaceCore,
    renderer: &mut R,
    output: &Output,
) -> Vec<WaylandSurfaceRenderElement<R>>
where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let mut out = Vec::new();
    let Some(modal) = state.modal.as_ref().filter(|m| m.alive()) else {
        return out;
    };
    let oscale = output.current_scale().fractional_scale();
    let map = layer_map_for_output(output);
    let Some(layer) = map.layer_for_surface(modal, smithay::desktop::WindowSurfaceType::TOPLEVEL)
    else {
        return out;
    };
    let Some(g) = map.layer_geometry(layer) else {
        return out;
    };
    surface_tree_with_popups(renderer, layer.wl_surface(), g.loc, 1.0, oscale, &mut out);
    out
}

/// Push one surface's rendered tree plus its xdg popups (when `include_popups`
/// is true) directly into `out`, converting each element with `wrap` so callers
/// do not allocate an intermediate `Vec`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn push_surface_tree_with_popups<R, C>(
    renderer: &mut R,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    loc: Point<i32, Logical>,
    alpha: f32,
    oscale: f64,
    include_popups: bool,
    out: &mut Vec<C>,
    mut wrap: impl FnMut(WaylandSurfaceRenderElement<R>) -> C,
) where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    if include_popups {
        push_popups(renderer, surface, loc, alpha, oscale, out, &mut wrap);
    }
    let elems: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
        renderer,
        surface,
        loc.to_physical_precise_round(oscale),
        oscale,
        alpha,
        Kind::Unspecified,
    );
    out.extend(elems.into_iter().map(wrap));
}

/// The xdg popups of `surface`, which is drawn at `loc`, front to back.
fn push_popups<R, C>(
    renderer: &mut R,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    loc: Point<i32, Logical>,
    alpha: f32,
    oscale: f64,
    out: &mut Vec<C>,
    mut wrap: impl FnMut(WaylandSurfaceRenderElement<R>) -> C,
) where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    for (popup, offset) in crate::popuporder::popups_front_first_iter(surface) {
        let ploc = loc + offset - popup.geometry().loc;
        let elems: Vec<WaylandSurfaceRenderElement<R>> = render_elements_from_surface_tree(
            renderer,
            popup.wl_surface(),
            ploc.to_physical_precise_round(oscale),
            oscale,
            alpha,
            Kind::Unspecified,
        );
        out.extend(elems.into_iter().map(&mut wrap));
    }
}

/// One surface's rendered tree PLUS its xdg popups, popups on top (front-to-back
/// element order). Without the popups an open menu would vanish from the shrunken
/// scene — and for chrome layers it would stay HIT-TESTABLE (chrome_surface_under
/// uses WindowSurfaceType::ALL) while invisible.
pub(crate) fn surface_tree_with_popups<R>(
    renderer: &mut R,
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    loc: Point<i32, Logical>,
    alpha: f32,
    oscale: f64,
    out: &mut Vec<WaylandSurfaceRenderElement<R>>,
) where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    push_surface_tree_with_popups(renderer, surface, loc, alpha, oscale, true, out, |e| e);
}

/// Collect one window's surface-tree elements at scene position `loc` (its Space /
/// stash location, geometry-adjusted). The window keeps the rounded corners it
/// has on the desktop, at the size it is drawn. Its popups, in front, stay whole.
pub(crate) fn window_elements(
    renderer: &mut GlesRenderer,
    window: &Window,
    loc: Point<i32, Logical>,
    alpha: f32,
    oscale: f64,
    out: &mut Vec<Clipped>,
) {
    let Some(surface) = window.toplevel().map(|t| t.wl_surface().clone()) else {
        return;
    };
    let geo = window.geometry();
    let radius = crate::scene::window_radius(window, oscale);
    let program = if radius > 0.0 {
        crate::scene::clip_program(renderer)
    } else {
        None
    };
    let rect = Rectangle::new(loc, geo.size).to_physical_precise_round(oscale);
    let origin = loc - geo.loc;
    push_popups(
        renderer,
        &surface,
        origin,
        alpha,
        oscale,
        out,
        Clipped::plain,
    );
    push_surface_tree_with_popups(renderer, &surface, origin, alpha, oscale, false, out, |e| {
        let e = std::rc::Rc::new(e);
        Clipped::new(e, program.clone(), oscale, rect, radius, 1.0, false)
    });
}

/// A stashed (inactive) workspace's WINDOWS — rudimentary, deliberately wallpaper-
/// free (GNOME's overview strip shows windows only; the wallpaper-rich treatment
/// belongs to the app grid). The stash keeps Space order (back-to-front), so iterate
/// reversed. Stashed surfaces are alive and keep their last-committed buffer; they
/// receive no frame callbacks while stashed, so the thumbnail shows the workspace as
/// it was left — exactly right for a preview.
/// `own` decides which stashed windows belong to the screen being drawn — stash
/// entries carry a GLOBAL location and no output, so without it every inactive
/// workspace thumbnail drew every stashed window on every monitor.
fn stashed_scene(
    renderer: &mut GlesRenderer,
    stashed: &[(Window, Point<i32, Logical>)],
    origin: Point<i32, Logical>,
    alpha: f32,
    oscale: f64,
    own: &dyn Fn(&Window, Point<i32, Logical>) -> bool,
) -> Vec<Clipped> {
    let mut v = Vec::new();
    for (w, loc) in stashed.iter().rev().filter(|(w, loc)| own(w, *loc)) {
        if w.alive() {
            // Stash locations are global Space coordinates; every consumer
            // (slide, thumbs, peeks) composes in an output-local frame.
            window_elements(renderer, w, *loc - origin, alpha, oscale, &mut v);
        }
    }
    v
}

/// Whether [`wallpaper_elements`] has something to draw, without building it.
pub(crate) fn wallpaper_shown(output: &Output) -> bool {
    let map = layer_map_for_output(output);
    let shown = map.layers().any(|l| {
        crate::popuporder::is_lower_layer(l.layer())
            && smithay::backend::renderer::utils::with_renderer_surface_state(l.wl_surface(), |s| {
                s.view().is_some()
            })
            .unwrap_or(false)
    });
    shown
}

/// The wallpaper: this output's Bottom + Background layer surfaces (front-to-back).
pub(crate) fn wallpaper_elements<R>(
    renderer: &mut R,
    output: &Output,
    alpha: f32,
    oscale: f64,
    out: &mut Vec<WaylandSurfaceRenderElement<R>>,
) where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let map = layer_map_for_output(output);
    let buckets = crate::popuporder::LayerBuckets::from_map_rev(&map, |_| true);
    for l in buckets.lower() {
        let Some(g) = map.layer_geometry(l) else {
            continue;
        };
        out.extend(render_elements_from_surface_tree(
            renderer,
            l.wl_surface(),
            g.loc.to_physical_precise_round(oscale),
            oscale,
            alpha,
            Kind::Unspecified,
        ));
    }
}

/// Wrap a full-output scene into `dest`: uniform-scale about the origin, translate to
/// the destination, crop to `dest` within `clip`. The destination keeps the output
/// aspect by construction ([`layout`]), so x/y scales are equal up to rounding.
fn wrap_into(
    elems: Vec<Clipped>,
    full: Size<i32, Logical>,
    dest: Rectangle<i32, Logical>,
    clip: Option<Rectangle<i32, Logical>>,
    oscale: f64,
    out: &mut Vec<OverviewElement>,
) {
    for e in wrapped(elems, full, dest, clip, oscale) {
        out.push(OverviewElement::Scene(e));
    }
}

pub(crate) type Wrapped = CropRenderElement<RelocateRenderElement<RescaleRenderElement<Clipped>>>;

pub(crate) fn wrapped(
    elems: Vec<Clipped>,
    full: Size<i32, Logical>,
    dest: Rectangle<i32, Logical>,
    clip: Option<Rectangle<i32, Logical>>,
    oscale: f64,
) -> impl Iterator<Item = Wrapped> {
    let ok = full.w > 0 && full.h > 0;
    let scale = smithay::utils::Scale {
        x: dest.size.w as f64 / full.w.max(1) as f64,
        y: dest.size.h as f64 / full.h.max(1) as f64,
    };
    let dest_phys = dest.to_physical_precise_round(oscale);
    let crop = match clip {
        Some(c) => c.to_physical_precise_round(oscale).intersection(dest_phys),
        None => Some(dest_phys),
    };
    elems.into_iter().filter(move |_| ok).filter_map(move |e| {
        let crop = crop?;
        let scaled = RescaleRenderElement::from_element(e, (0, 0).into(), scale);
        let moved = RelocateRenderElement::from_element(scaled, dest_phys.loc, Relocate::Relative);
        CropRenderElement::from_element(moved, oscale, crop)
    })
}

/// [`wrap_into`], but the result renders as a re-identified COPY (see [`ReId`]):
/// the same surface may legally render in a card and in a thumbnail within one
/// frame. `key` picks the copy's identity (a workspace index, with a tag for
/// cards and the app grid's moving half).
#[allow(clippy::too_many_arguments)]
fn wrap_into_reid(
    elems: Vec<Clipped>,
    full: Size<i32, Logical>,
    dest: Rectangle<i32, Logical>,
    clip: Option<Rectangle<i32, Logical>>,
    oscale: f64,
    key: usize,
    ids: &mut ThumbIds,
    out: &mut Vec<OverviewElement>,
) {
    for e in wrapped(elems, full, dest, clip, oscale) {
        let id = ids.id_for(key, e.id());
        out.push(OverviewElement::Thumb(ReId::new(id, e)));
    }
}

/// Copy keys for [`ThumbIds`]: a thumbnail uses its workspace index, a card the
/// index with this bit, the app grid's moving half [`KEY_GRID`], the dragged
/// window's ghost [`KEY_GHOST`].
const KEY_CARD: usize = 1 << 20;
const KEY_GRID: usize = 1 << 21;
const KEY_GHOST: usize = 1 << 22;

/// Tile rectangles for the app-results row under the search pill (pure —
/// shared by the renderer and the click hit-test, so what you see is exactly
/// what you hit). Row is centered; y sits below the pill.
pub fn app_row_rects(
    full: Size<i32, Logical>,
    row_top: i32,
    n: usize,
) -> Vec<Rectangle<i32, Logical>> {
    if n == 0 {
        return Vec::new();
    }
    let tile_h = APP_ICON + APP_LABEL_H + 2 * APP_TILE_PAD;
    let total_w = n as i32 * APP_TILE_W + (n as i32 - 1) * APP_GAP;
    let x0 = (full.w - total_w) / 2;
    let y = row_top;
    (0..n)
        .map(|i| {
            Rectangle::new(
                (x0 + i as i32 * (APP_TILE_W + APP_GAP), y).into(),
                (APP_TILE_W, tile_h).into(),
            )
        })
        .collect()
}

impl WorkspaceCore {
    /// The app-results tile under `pos`, if the row is showing (same pure
    /// geometry as the renderer). Used by the pointer path for click-to-launch.
    /// `output` decides the workspace count, so the app row is hit-tested at the same
    /// height the renderer drew it: a strip-less screen reclaims the strip band and
    /// everything below shifts up with it.
    pub fn overview_app_at(
        &self,
        full: Size<i32, Logical>,
        pos: Point<f64, Logical>,
        output: Option<&Output>,
    ) -> Option<usize> {
        if self.overview.search.is_empty() || self.overview.search_apps.is_empty() {
            return None;
        }
        // Same visibility gate as the renderer: during the zoom-in (t <= 0.35)
        // the row isn't drawn, so it must not be clickable either.
        if self.overview_t() <= 0.35 {
            return None;
        }
        let chrome = self.overview_chrome();
        let ws_count = output
            .map(|o| self.workspaces_for_output(o))
            .unwrap_or_else(|| self.workspaces.len());
        let lay = layout(
            full,
            chrome,
            ws_count,
            self.active_workspace,
            settled(WINDOW_PICKER),
        );
        let rects = app_row_rects(
            full,
            lay.picker_card.loc.y + 12,
            self.overview.search_apps.len(),
        );
        let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
        rects.iter().position(|r| r.contains(p))
    }

    /// The results list's card and lines on a screen of size `full`, as the
    /// renderer draws them settled (crate::search_panel). None while the list
    /// is not showing; same visibility rule as [`Self::overview_app_at`].
    fn overview_results_geometry(
        &self,
        full: Size<i32, Logical>,
        output: Option<&Output>,
    ) -> Option<crate::search_panel::PanelGeometry> {
        if self.overview.search.is_empty()
            || self.overview.search_panel.is_empty()
            || self.overview_t() <= 0.35
        {
            return None;
        }
        Some(self.results_geometry_settled(full, output))
    }

    /// The list's geometry on a screen of size `full`, settled, without the
    /// visibility gate.
    fn results_geometry_settled(
        &self,
        full: Size<i32, Logical>,
        output: Option<&Output>,
    ) -> crate::search_panel::PanelGeometry {
        let chrome = self.overview_chrome();
        let ws_count = output
            .map(|o| self.workspaces_for_output(o))
            .unwrap_or_else(|| self.workspaces.len());
        let lay = layout(
            full,
            chrome,
            ws_count,
            self.active_workspace,
            settled(WINDOW_PICKER),
        );
        let row_top = lay.picker_card.loc.y + 12;
        let top = if self.overview.search_apps.is_empty() {
            row_top
        } else {
            row_top + APP_ICON + APP_LABEL_H + 2 * APP_TILE_PAD + crate::search_panel::GAP
        };
        crate::search_panel::panel_lines(full, top, &self.overview.search_panel.groups)
    }

    /// How many list rows the keyboard can select: those every screen draws.
    /// A short screen drops the rows that would pass its bottom edge, and a
    /// row nobody sees must not be selected or run.
    pub(crate) fn search_rows_shown(&self) -> usize {
        let all = self.overview.search_panel.len();
        let shown = self
            .space
            .outputs()
            .filter(|o| !self.displays.mirrors.contains_key(&o.name()))
            .filter_map(|o| {
                let size = self.space.output_geometry(o)?.size;
                let (_, lines) = self.results_geometry_settled(size, Some(o));
                Some(
                    lines
                        .iter()
                        .filter(|(l, _)| matches!(l, crate::search_panel::Line::Row(_)))
                        .count(),
                )
            })
            .min();
        shown.unwrap_or(all).min(all)
    }

    /// The results list row under `pos`, if any.
    pub fn overview_result_at(
        &self,
        full: Size<i32, Logical>,
        pos: Point<f64, Logical>,
        output: Option<&Output>,
    ) -> Option<usize> {
        let (_, lines) = self.overview_results_geometry(full, output)?;
        let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
        lines.iter().find_map(|(line, r)| match line {
            crate::search_panel::Line::Row(i) if r.contains(p) => Some(*i),
            _ => None,
        })
    }

    /// Whether `pos` is on the results list's card, on a row or not: a click
    /// there must not reach a window under it.
    pub fn overview_on_results(
        &self,
        full: Size<i32, Logical>,
        pos: Point<f64, Logical>,
        output: Option<&Output>,
    ) -> bool {
        self.overview_results_geometry(full, output)
            .is_some_and(|(card, _)| card.contains((pos.x as i32, pos.y as i32)))
    }
}

/// One cached raster drawn at `loc` (logical), faded by `alpha`.
fn push_raster(
    renderer: &mut GlesRenderer,
    out: &mut Vec<OverviewElement>,
    loc: Point<i32, Logical>,
    buf: &MemoryRenderBuffer,
    alpha: f32,
    oscale: f64,
) {
    if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        loc.to_physical_precise_round(oscale),
        buf,
        Some(alpha),
        None,
        None,
        Kind::Unspecified,
    ) {
        out.push(OverviewElement::Text(e));
    }
}

/// A line of text as a buffer at integer scale `scale`, cut with an ellipsis
/// at `max_w`, cached in the panel's raster map. None for empty text.
fn panel_text(
    state: &mut WorkspaceCore,
    text: &str,
    max_w: i32,
    h: i32,
    font: f32,
    rgb: [u8; 3],
    scale: i32,
) -> Option<MemoryRenderBuffer> {
    if text.is_empty() || max_w <= 0 {
        return None;
    }
    let key = format!("{text}|{max_w}|{h}|{font}|{rgb:?}|{scale}");
    if let Some(b) = state.overview.search_panel.rasters.get(&key) {
        return Some(b.clone());
    }
    let (w, px) = state.text_renderer.rasterize_ellipsized(
        text,
        max_w * scale,
        h * scale,
        font * scale as f32,
        rgb,
    );
    if w <= 0 {
        return None;
    }
    let buf = MemoryRenderBuffer::from_slice(
        &px,
        Fourcc::Abgr8888,
        (w, h * scale),
        scale,
        Transform::Normal,
        None,
    );
    // A search session shows a few dozen lines; the cap only guards a very long one.
    if state.overview.search_panel.rasters.len() >= 256 {
        state.overview.search_panel.rasters.clear();
    }
    state.overview.search_panel.rasters.insert(key, buf.clone());
    Some(buf)
}

/// Draw the results list (crate::search_panel) with its card. Elements are
/// pushed front to back: text and icons, the selected row's card, then the
/// list's card behind everything.
#[allow(clippy::too_many_arguments)]
fn push_search_panel(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    full: Size<i32, Logical>,
    top: i32,
    oscale: f64,
    alpha: f32,
    dark: bool,
    selected: Option<usize>,
    out: &mut Vec<OverviewElement>,
) -> Option<Rectangle<i32, Logical>> {
    use crate::search_panel::{panel_lines, Line, ICON, ROW_H};
    let (card, lines) = panel_lines(full, top, &state.overview.search_panel.groups);
    if lines.is_empty() {
        return None;
    }
    let text_rgb = if dark {
        SEARCH_TEXT_DARK
    } else {
        SEARCH_TEXT_LIGHT
    };
    let scale = (oscale.ceil() as i32).clamp(1, 3);
    let mut sel_rect = None;
    for (line, rect) in &lines {
        match *line {
            Line::Header(kind) => {
                if let Some(b) = panel_text(
                    state,
                    kind.header(),
                    rect.size.w - 20,
                    18,
                    12.0,
                    text_rgb,
                    scale,
                ) {
                    push_raster(
                        renderer,
                        out,
                        (rect.loc.x + 10, rect.loc.y + 6).into(),
                        &b,
                        alpha * SEARCH_HEADER_ALPHA,
                        oscale,
                    );
                }
            }
            Line::Row(i) => {
                let Some(item) = state.overview.search_panel.item(i).cloned() else {
                    continue;
                };
                if selected == Some(i) {
                    sel_rect = Some(*rect);
                }
                // The icon, from the shared cache; a miss asks the icon worker
                // and the row draws without it until the reply lands.
                if !item.icon.is_empty() {
                    let mut key = crate::iconload::IconKey::new(&item.icon, ICON as u16, oscale)
                        .without_fallback();
                    if item.icon.ends_with("-symbolic") {
                        key = key.tinted(text_rgb);
                    }
                    let loc: Point<i32, Logical> =
                        (rect.loc.x + 12, rect.loc.y + (ROW_H - ICON) / 2).into();
                    match state.icons.lookup(&key) {
                        crate::iconload::IconLookup::Ready(buf) => {
                            push_raster(renderer, out, loc, buf, alpha, oscale)
                        }
                        crate::iconload::IconLookup::Missing => {}
                        crate::iconload::IconLookup::Unknown => {
                            if state.icons.may_request(&key, std::time::Instant::now()) {
                                use crate::iconload::Requested;
                                match state.icon_worker.request(&key, &state.loop_handle) {
                                    Requested::Queued => state.icons.mark_pending(key),
                                    Requested::Busy => {}
                                    Requested::Unavailable => state.icons.insert(key, None),
                                }
                            }
                        }
                    }
                }
                let text_x = rect.loc.x + 12 + ICON + 14;
                let text_w = rect.loc.x + rect.size.w - 12 - text_x;
                let has_sub = !item.subtitle.is_empty();
                let title_y = if has_sub {
                    rect.loc.y + 4
                } else {
                    rect.loc.y + (ROW_H - 22) / 2
                };
                if let Some(b) = panel_text(state, &item.title, text_w, 22, 15.0, text_rgb, scale) {
                    push_raster(renderer, out, (text_x, title_y).into(), &b, alpha, oscale);
                }
                if has_sub {
                    if let Some(b) =
                        panel_text(state, &item.subtitle, text_w, 18, 12.5, text_rgb, scale)
                    {
                        push_raster(
                            renderer,
                            out,
                            (text_x, rect.loc.y + 25).into(),
                            &b,
                            alpha * SEARCH_SUBTITLE_ALPHA,
                            oscale,
                        );
                    }
                }
            }
        }
    }
    // The selected row: an accent card, like the selection elsewhere.
    if let Some(r) = sel_rect {
        let accent = crate::accent::rgb();
        let [ar, ag, ab] = accent;
        let key = (r.size.w, r.size.h, dark, scale, crate::accent::key(accent));
        let screens = state.space.outputs().count();
        let buf = state.overview.search_panel.sel.get(key, screens, || {
            let rgba = rounded_rect_rgba(
                r.size.w * scale,
                r.size.h * scale,
                10.0 * scale as f32,
                [ar, ag, ab, 0.42],
            );
            MemoryRenderBuffer::from_slice(
                &rgba,
                Fourcc::Abgr8888,
                (r.size.w * scale, r.size.h * scale),
                scale,
                Transform::Normal,
                None,
            )
        });
        push_raster(renderer, out, r.loc, buf, alpha, oscale);
    }
    Some(card)
}

/// The card behind every search result: the app row and the list below it on
/// one card, so no result sits on the wallpaper. `apps` is the app row's
/// bounding box, `list` the list's card ([`crate::search_panel::panel_lines`]).
/// Pure.
pub fn results_card(
    apps: Option<Rectangle<i32, Logical>>,
    list: Option<Rectangle<i32, Logical>>,
) -> Option<Rectangle<i32, Logical>> {
    use crate::search_panel::PAD;
    let apps = apps.map(|r| {
        Rectangle::new(
            (r.loc.x - PAD, r.loc.y - PAD).into(),
            (r.size.w + 2 * PAD, r.size.h + 2 * PAD).into(),
        )
    });
    match (apps, list) {
        (Some(a), Some(l)) => Some(a.merge(l)),
        (a, l) => a.or(l),
    }
}

/// Draw the results card at `card`: the overview's surface colour, opaque
/// enough that dark text on it in light mode, and light text in dark mode,
/// keeps WCAG AA contrast over any wallpaper (tests: `results_card_contrast`).
fn push_results_card(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    card: Rectangle<i32, Logical>,
    oscale: f64,
    alpha: f32,
    dark: bool,
    out: &mut Vec<OverviewElement>,
) {
    let scale = (oscale.ceil() as i32).clamp(1, 3);
    let key = (card.size.w, card.size.h, dark, scale);
    let screens = state.space.outputs().count();
    let buf = state.overview.search_panel.card.get(key, screens, || {
        let col = if dark {
            RESULTS_CARD_DARK
        } else {
            RESULTS_CARD_LIGHT
        };
        let rgba = rounded_rect_rgba(
            card.size.w * scale,
            card.size.h * scale,
            16.0 * scale as f32,
            col,
        );
        MemoryRenderBuffer::from_slice(
            &rgba,
            Fourcc::Abgr8888,
            (card.size.w * scale, card.size.h * scale),
            scale,
            Transform::Normal,
            None,
        )
    });
    push_raster(renderer, out, card.loc, buf, alpha, oscale);
}

/// Rasterize a rounded rectangle into premultiplied RGBA (the same contract as
/// the text/icon buffers), with ~1px antialiased corners. Pure math — no
/// dependencies — and only run when a cached size/color goes stale.
/// How a close button is drawn: the backdrop theme, and whether the pointer is
/// over it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct CloseLook {
    dark: bool,
    hot: bool,
}

/// One close button's cached rasters: the rest look for the backdrop theme it
/// was built for, and the hover look, built the first time it is needed.
struct CloseSlot {
    dark: bool,
    rest: MemoryRenderBuffer,
    hot: Option<MemoryRenderBuffer>,
}

impl CloseSlot {
    fn new(dark: bool) -> Self {
        Self {
            dark,
            rest: close_button_buffer(CloseLook { dark, hot: false }),
            hot: None,
        }
    }

    fn buffer(&mut self, dark: bool, hot: bool) -> &MemoryRenderBuffer {
        if self.dark != dark {
            *self = Self::new(dark);
        }
        if hot {
            self.hot
                .get_or_insert_with(|| close_button_buffer(CloseLook { dark, hot: true }))
        } else {
            &self.rest
        }
    }
}

/// Red under the pointer, with a white ×: the same red as the shell apps'
/// header bar close buttons (workspace-settings, Workspace Monitor).
const CLOSE_HOT_BG: [f32; 4] = [0.84, 0.19, 0.23, 1.0];

/// A close button: filled circle with a centred ×, premultiplied RGBA. Drawn
/// rather than themed so it needs no icon lookup and reads on any wallpaper.
/// A neutral disc at rest, red while the pointer is over it.
fn close_button_rgba(d: i32, look: CloseLook) -> Vec<u8> {
    let bg = match look {
        CloseLook { hot: true, .. } => CLOSE_HOT_BG,
        CloseLook { dark: true, .. } => [0.16, 0.16, 0.18, 0.92],
        CloseLook { dark: false, .. } => [0.95, 0.95, 0.97, 0.94],
    };
    let fg: [f32; 3] = match look {
        CloseLook { hot: true, .. } => [1.0, 1.0, 1.0],
        CloseLook { dark: true, .. } => [0.93, 0.93, 0.95],
        CloseLook { dark: false, .. } => [0.15, 0.15, 0.17],
    };
    let mut out = rounded_rect_rgba(d, d, d as f32 / 2.0, bg);
    // Glyph: two diagonals through the centre, ~1/4 of the diameter each way.
    let c = d as f32 / 2.0;
    let arm = d as f32 * 0.22;
    let half = (d as f32 * 0.055).max(1.0); // stroke half-width
    for y in 0..d {
        for x in 0..d {
            let fx = x as f32 + 0.5 - c;
            let fy = y as f32 + 0.5 - c;
            if fx.abs() > arm + half || fy.abs() > arm + half {
                continue;
            }
            // Distance to each diagonal line (x=y and x=-y), antialiased.
            let d1 = (fx - fy).abs() / std::f32::consts::SQRT_2;
            let d2 = (fx + fy).abs() / std::f32::consts::SQRT_2;
            let cov = (1.0 - (d1.min(d2) - half + 0.5).clamp(0.0, 1.0)).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let i = ((y * d + x) * 4) as usize;
            let dst_a = out[i + 3] as f32 / 255.0;
            let a = cov * dst_a; // stay inside the circle's own alpha
            for ch in 0..3 {
                let dst = out[i + ch] as f32 / 255.0;
                out[i + ch] = (((fg[ch] * a) + dst * (1.0 - a)).clamp(0.0, 1.0) * 255.0) as u8;
            }
        }
    }
    out
}

pub(crate) fn rounded_rect_rgba(w: i32, h: i32, radius: f32, color: [f32; 4]) -> Vec<u8> {
    let mut out = vec![0u8; (w.max(1) * h.max(1) * 4) as usize];
    let r = radius.min(w as f32 / 2.0).min(h as f32 / 2.0).max(0.0);
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let dx = (r - fx).max(fx - (w as f32 - r)).max(0.0);
            let dy = (r - fy).max(fy - (h as f32 - r)).max(0.0);
            let d = (dx * dx + dy * dy).sqrt();
            let cov = if r > 0.0 {
                (r - d + 0.5).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let a = color[3] * cov;
            let px = ((y * w + x) * 4) as usize;
            out[px] = (color[0] * a * 255.0) as u8;
            out[px + 1] = (color[1] * a * 255.0) as u8;
            out[px + 2] = (color[2] * a * 255.0) as u8;
            out[px + 3] = (a * 255.0) as u8;
        }
    }
    out
}

/// One r×r inverse-corner patch: opaque `color` OUTSIDE the quarter-disc whose
/// center sits at the patch corner given by (`flip_x`, `flip_y`) — false/false =
/// top-left tile corner (disc center at the patch's bottom-right). Laid over a
/// tile corner on a solid backdrop of the same color, it reads as a rounded
/// corner. Premultiplied, ~1px AA.
fn corner_patch_rgba(r: i32, color: [f32; 3], flip_x: bool, flip_y: bool) -> Vec<u8> {
    let mut out = vec![0u8; (r.max(1) * r.max(1) * 4) as usize];
    let rf = r as f32;
    for y in 0..r {
        for x in 0..r {
            // Distance from the disc center (the tile-inward corner of the patch).
            let fx = if flip_x {
                x as f32 + 0.5
            } else {
                rf - (x as f32 + 0.5)
            };
            let fy = if flip_y {
                y as f32 + 0.5
            } else {
                rf - (y as f32 + 0.5)
            };
            let d = (fx * fx + fy * fy).sqrt();
            let a = (d - rf + 0.5).clamp(0.0, 1.0); // outside the disc → backdrop
            let px = ((y * r + x) * 4) as usize;
            out[px] = (color[0] * a * 255.0) as u8;
            out[px + 1] = (color[1] * a * 255.0) as u8;
            out[px + 2] = (color[2] * a * 255.0) as u8;
            out[px + 3] = (a * 255.0) as u8;
        }
    }
    out
}

/// Grow `r` by `d` on every side.
fn inflate(r: Rectangle<i32, Logical>, d: i32) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (r.loc.x - d, r.loc.y - d).into(),
        (r.size.w + 2 * d, r.size.h + 2 * d).into(),
    )
}

/// Where the tile `offset` screens away from its place is drawn.
pub(crate) fn slide_tile(
    edge: StripEdge,
    full: Size<i32, Logical>,
    offset: f64,
) -> Rectangle<i32, Logical> {
    let loc = if edge.vertical() {
        (0, (offset * full.h as f64).round() as i32)
    } else {
        ((offset * full.w as f64).round() as i32, 0)
    };
    Rectangle::new(loc.into(), full)
}

/// The workspace-switch SLIDE scene: the workspaces on screen glide along the strip
/// axis over a static wallpaper, under static bars, GNOME's switch feel. Reuses the
/// overview's composition toolkit (surface trees, stashed scenes, wrap_into's
/// scale-1 relocation) and renders through the same damage-tracked path.
///
/// The slide is a position along the workspace row ([`crate::ws_slide`]); usually
/// two workspaces are partly on screen. The active one draws from the live Space,
/// any other from its `stashed` list: those are the same live surfaces with their
/// last committed buffers, so a workspace passed through mid-burst costs no more
/// than the one being left and needs no snapshot. A workspace that collapsed during
/// the slide draws nothing (it was empty). The backends clear the settled slide
/// ([`WorkspaceCore::ws_slide_tick`]) before choosing the scene, so this never has to.
pub fn slide_elements(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    for_capture: bool,
) -> Vec<OverviewElement> {
    let Some(out_geo) = state.space.output_geometry(output) else {
        return Vec::new();
    };
    let Some(slide) = state.ws_slide.as_ref() else {
        return Vec::new();
    };
    let now = std::time::Instant::now();
    let (visible, progress, moving_to) = (
        slide.visible(now),
        slide.progress(now),
        slide.home_rect(now),
    );
    let moving_id = slide.home.as_ref().map(|h| h.id);
    let oscale = output.current_scale().fractional_scale();
    let full = out_geo.size;
    // Each screen slides along ITS OWN strip's axis: with per-output bars a side
    // screen may have a top strip while the primary has a column.
    let edge = state.strip_edge_for(output);
    // Window/stash locations are GLOBAL Space coordinates; the overview's
    // composition frame is OUTPUT-LOCAL — subtract the output origin at the
    // SOURCE (each element's location), never by shifting the dest rect: dest
    // doubles as wrap_into's crop target, and a shifted dest mis-clips the
    // scene on any output with a nonzero global position.
    let origin = out_geo.loc;
    // Along the strip's axis: sideways under a top strip, up/down under a side
    // strip, so the desktop moves the way the overview's thumbnails are laid out.
    // A higher workspace sits to the right (or below).
    let active_id = state
        .workspaces
        .get(state.active_workspace)
        .map(|w| w.stable_id);
    let own_name = output.name();

    let mut out: Vec<OverviewElement> = Vec::new();

    // 1. Bars/notifications (Top + Overlay layers) — static, above the glide. The
    //    bars slide out as a fullscreen workspace slides in, and back as it leaves.
    {
        let has_popups = state.has_popups();
        let bars_hidden = crate::barhide::hidden(state, output);
        let map = layer_map_for_output(output);
        // The modal is drawn on top by the frame builder (`modal_elements`).
        // A capture workspace-shot asked for leaves workspace-shot out (`take_screenshot_on`).
        let buckets = crate::popuporder::LayerBuckets::from_map_rev(&map, |l| {
            !(is_live_modal(state, l.wl_surface())
                || grid_put_away(state, l.namespace())
                || (for_capture && state.is_prompt_surface(l.wl_surface()))
                || (state.capture_hides_shot && state.is_shot_surface(l.wl_surface())))
        });
        for pass in buckets.chrome_passes(has_popups) {
            let kind = pass.layer();
            if (kind == WlrLayer::Top && bars_hidden >= 1.0)
                || (!has_popups && crate::popuporder::is_lower_layer(kind))
            {
                continue;
            }
            for l in buckets.on(pass) {
                if crate::popuporder::is_lower_layer(kind) {
                    out.extend(
                        crate::scene::lower_layer_popup_elements(renderer, &map, l, oscale)
                            .map(OverviewElement::Layer),
                    );
                    continue;
                }
                let Some(g) = map.layer_geometry(l) else {
                    continue;
                };
                let (loc, fade) = if kind == WlrLayer::Top {
                    if bars_hidden >= 1.0 || state.reveal.hidden(l) {
                        continue;
                    }
                    state.reveal.place(l, g, full, bars_hidden)
                } else {
                    (g.loc, state.magic_alpha(l, !for_capture))
                };
                push_surface_tree_with_popups(
                    renderer,
                    l.wl_surface(),
                    loc,
                    fade,
                    oscale,
                    has_popups,
                    &mut out,
                    OverviewElement::Layer,
                );
                if !for_capture && state.magic.takes_no_input(l.namespace()) {
                    out.extend(
                        state
                            .leaving_dim(output)
                            .into_iter()
                            .map(OverviewElement::Chrome),
                    );
                }
            }
        }
    }

    // A window that moves between the two workspaces is drawn once, above
    // both tiles and out of neither.
    let is_moving = |w: &Window| {
        moving_id.is_some() && crate::layout::window_state(w).map(|s| s.id) == moving_id
    };
    let moving = moving_id.and_then(|_| {
        let stashed = state
            .workspaces
            .iter()
            .flat_map(|ws| ws.stashed.iter().map(|(w, _)| w));
        state
            .space
            .elements()
            .chain(stashed)
            .find(|w| is_moving(w))
            .cloned()
    });
    if let (Some(window), Some(mut shown)) = (moving, moving_to) {
        shown.loc -= origin;
        // It is drawn whole on its way: it does not open again where it lands.
        if !for_capture {
            if let Some(id) = moving_id {
                state.polish.opened.remove(&id);
            }
        }
        let radius = crate::scene::window_radius(&window, oscale);
        if let Some(home) = state
            .ws_slide
            .as_mut()
            .and_then(|s| s.home.as_mut())
            .filter(|h| h.output == own_name)
        {
            let elems = home.elements(renderer, &window, shown, progress, radius, oscale);
            out.extend(elems.into_iter().map(OverviewElement::Moving));
        }
    }

    // 2. Each workspace on screen, shifted by its offset and cropped to its own
    //    screen-sized tile, so neighbours never overlap.
    for (id, off) in visible {
        let dest = slide_tile(edge, full, off);
        let elems = if Some(id) == active_id {
            // The live Space: back-to-front, the element list wants front-to-back.
            let mut elems = Vec::new();
            let windows: Vec<Window> = state
                .space
                .elements()
                .rev()
                .filter(|w| !is_moving(w) && state.shown_on(w, &own_name))
                .cloned()
                .collect();
            for w in &windows {
                let loc = state.space.element_location(w).unwrap_or_default() - origin;
                let (fade, k) = crate::scene::opening_look(state, w, !for_capture);
                if k == 1.0 {
                    window_elements(renderer, w, loc, fade, oscale, &mut elems);
                    continue;
                }
                // Opening: scaled about its own centre, in its place in the stack.
                wrap_into(
                    std::mem::take(&mut elems),
                    full,
                    dest,
                    None,
                    oscale,
                    &mut out,
                );
                let mut own = Vec::new();
                window_elements(renderer, w, (0, 0).into(), fade, oscale, &mut own);
                let size = w.geometry().size;
                let mut at = crate::scene::scaled_about_centre(Rectangle::new(loc, size), k);
                at.loc += dest.loc;
                wrap_into(own, size, at, Some(dest), oscale, &mut out);
            }
            elems
        } else if let Some(ws) = state.workspaces.iter().find(|w| w.stable_id == id) {
            stashed_scene(renderer, &ws.stashed, origin, 1.0, oscale, &|w, loc| {
                !is_moving(w) && state.stash_belongs_to(w, loc, &own_name)
            })
        } else {
            continue;
        };
        wrap_into(elems, full, dest, None, oscale, &mut out);
    }

    // 3. The wallpaper (Bottom + Background layers), static under everything.
    {
        let mut elems = Vec::new();
        wallpaper_elements(renderer, output, 1.0, oscale, &mut elems);
        out.extend(elems.into_iter().map(OverviewElement::Layer));
    }

    out
}

/// Build one output's overview frame, front-to-back: the bars and the app grid
/// client, the search field, the thumbnail strip, the workspace cards (shadow,
/// corner patches, windows, wallpaper, base fill), and the backdrop. Handed straight
/// to the damage tracker (bypasses `space::render_output`, which composites 1:1).
///
/// `for_capture` excludes the screenshot tool's own layer surface. It is a PARAMETER
/// rather than a blanket filter because this same function renders the LIVE screen: a
/// filter applied unconditionally would make the screenshot tool invisible to the user
/// while the overview is up.
pub fn overview_elements(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    for_capture: bool,
) -> Vec<OverviewElement> {
    let Some(out_geo) = state.space.output_geometry(output) else {
        return Vec::new();
    };
    // A capture draws the picture as the last live frame left it: refreshing
    // here would consume a drop's arrival or start glides the live frame never
    // shows.
    if !for_capture {
        state.refresh_spread(output);
        // This frame draws the windows, not the 1:1 scene: the scene's glides
        // pick up from the places the leave zooms them to.
        state.note_windows_drawn_in_place();
    }
    let oscale = output.current_scale().fractional_scale();
    let own_name = output.name();
    let full = out_geo.size;
    let screen = Rectangle::<i32, Logical>::from_size(full);
    // How many workspaces THIS screen follows. Bound once so every consumer below
    // (strip, cards, drop hit-test) agrees; a strip drawn from one number and
    // hit-tested with another leaves invisible click targets behind.
    let ws_count = state.workspaces_for_output(output);
    let chrome = state.overview_chrome();
    // Resolved before any layer map is locked below (grid_output takes them).
    let weights = state.overview_weights_for(output);
    let lay = state.card_layout(full, Some(output), weights);
    if weights == settled(APP_GRID) && ws_count > 0 {
        let fresh = state.overview.grid_cards_drawn.as_ref().is_some_and(|d| {
            d.is_for(&own_name, full, chrome, ws_count, state.active_workspace)
                && d.cards == lay.cards
        });
        if !fresh {
            state.overview.grid_cards_drawn = Some(DrawnRow {
                output: own_name.clone(),
                size: full,
                chrome,
                count: ws_count,
                active: state.active_workspace,
                cards: lay.cards.clone(),
            });
        }
    }
    let picker_here = state.picker_target_on(Some(output));
    let pill_alpha = lay.pill_alpha;
    let dark = state.overview.dark;
    let bg = if dark { BACKDROP_DARK } else { BACKDROP_LIGHT };
    let ring_idle = if dark {
        RING_IDLE_DARK
    } else {
        RING_IDLE_LIGHT
    };
    let fill = if dark { FILL_DARK } else { FILL_LIGHT };
    // The blurred backdrop, blurred again only when the wallpaper, the mode or the
    // strength changed; `None` draws the flat one.
    let backdrop = crate::backdrop::prepare(state, renderer, output);
    // Under the app grid the wallpaper reads as frosted glass: a stronger blur
    // fades in over the overview's with the grid's motion, on the grid's
    // screen only. Blurred once, then kept like the other.
    let grid_weight = weights[APP_GRID];
    let grid_backdrop = if grid_weight > 0.0 && backdrop.is_some() {
        crate::backdrop::prepare_grid(state, renderer, output)
    } else {
        None
    };
    let target_dim = if dark {
        BACKDROP_DIM_DARK
    } else {
        BACKDROP_DIM_LIGHT
    };
    let dim = 1.0 + (target_dim - 1.0) * lay.visible;

    let mut out: Vec<OverviewElement> = Vec::new();

    // This output's copy ids and flat pieces, out of the state for the frame and
    // back in after it. Tables of screens that are gone are dropped here as well.
    {
        let space = &state.space;
        let mode = &mut state.overview;
        let there = |name: &String| space.outputs().any(|o| o.name() == *name);
        mode.thumb_ids.retain(|name, _| there(name));
        mode.chrome.solids.retain(|name, _| there(name));
    }
    let mut solids = state
        .overview
        .chrome
        .solids
        .remove(&own_name)
        .unwrap_or_default();
    let mut ids = state
        .overview
        .thumb_ids
        .remove(&own_name)
        .unwrap_or_default();

    // 0. The drag ghost, above everything: the dragged window's miniature following
    //    the cursor at thumbnail scale (translucent — it's a proposal, not a window).
    if let Some(drag) = state.overview.drag.clone() {
        // `drag.pos` is output-LOCAL to `drag.output`; drawing it on any other output
        // puts a second ghost at the same local coordinates on a different screen.
        match &drag.what {
            _ if !drag.started || drag.output != own_name => {}
            Dragged::Window(window) if window.alive() => {
                let gsize = window.geometry().size;
                let dest = ghost_rect(&lay, full, gsize, drag.pos);
                let mut elems = Vec::new();
                window_elements(renderer, window, (0, 0).into(), 0.85, oscale, &mut elems);
                // The window tree renders at its own origin; wrap_into maps a FULL-scene
                // rect, so hand it a pseudo-full of the window's size. A copy: the same
                // window is also drawn in its card this frame.
                wrap_into_reid(
                    elems, gsize, dest, None, oscale, KEY_GHOST, &mut ids, &mut out,
                );
            }
            Dragged::Window(_) => {}
            Dragged::Agent(pick) => {
                if let Some(size) = pick.window_size() {
                    let dest = ghost_rect(&lay, full, size, drag.pos);
                    out.extend(crate::agent_row::ghost(
                        state, renderer, &own_name, pick, dest, oscale,
                    ));
                }
            }
        }
    }
    // The workspace a started drag currently hovers (its ring lights up as the drop target).
    // The bands take this output's layer map, which no one holds yet here.
    let dragging_here = state
        .overview
        .drag
        .as_ref()
        .is_some_and(|d| d.started && d.output == own_name);
    let bands = if dragging_here {
        state.bar_bands_of(Some(output))
    } else {
        chrome
    };
    let over = state
        .overview
        .drag
        .as_ref()
        .filter(|d| d.started && d.output == own_name)
        .map(|d| (d, hit_layout(full, d.pos, &lay, bands, picker_here)));
    let drop_target = match over {
        Some((_, OverviewHit::Thumb(i))) => Some(i),
        _ => None,
    };
    // Only the run a window came from takes it back.
    let return_target = match over {
        Some((drag, OverviewHit::Agent(i))) => match &drag.what {
            Dragged::Window(w) => crate::agent_desk::origin(w)
                .filter(|o| state.agent_screens().get(i).is_some_and(|s| s.0 == o.run))
                .map(|_| i),
            Dragged::Agent(_) => None,
        },
        _ => None,
    };

    // 1. The bar (Top/Overlay layer chrome), unscaled above everything — INCLUDING
    //    its open popovers, which stay hit-testable in the overview and so must stay
    //    visible too. The app grid client fades in and its body slides up from the
    //    bottom of the screen with the stage motion (GNOME moves the app display
    //    from below with its opacity); its top part, with the search field over
    //    the compositor's, only fades.
    {
        let has_popups = state.has_popups();
        // Over a fullscreen window the bars slide back in with the zoom-out.
        let bars_hidden = crate::barhide::hidden(state, output);
        // The app grid owns its screen: the side and bottom bars leave with it.
        let grid_w = crate::barhide::grid_weight(state, output);
        let map = layer_map_for_output(output);
        // The screenshot tool is never part of the picture it is taking. It maps as
        // an Overlay layer and its freeze is captured a few frames later, so now that
        // mapping no longer closes the overview (handlers::layer_mapped) it would
        // otherwise appear in its own capture. Live renders keep it, obviously.
        // workspace-shot is known by the process that drew the surface, not by its
        // namespace, which any layer-shell client could copy to hide itself.
        // The modal is drawn on top by the frame builder (`modal_elements`).
        let buckets = crate::popuporder::LayerBuckets::from_map_rev(&map, |l| {
            !(is_live_modal(state, l.wl_surface())
                || (for_capture
                    && (state.is_shot_surface(l.wl_surface())
                        || state.is_prompt_surface(l.wl_surface()))))
        });
        // The grid goes under the rest of the chrome, as it does for input.
        let passes = buckets
            .chrome_passes(has_popups)
            .map(|pass| (pass, false))
            .chain(std::iter::once((
                crate::popuporder::ChromePass::All(WlrLayer::Overlay),
                true,
            )));
        for (pass, grid_pass) in passes {
            let kind = pass.layer();
            if (kind == WlrLayer::Top && bars_hidden >= 1.0)
                || (!has_popups && crate::popuporder::is_lower_layer(kind))
                || (grid_pass && lay.grid_alpha <= 0.002)
            {
                continue;
            }
            for l in buckets
                .on(pass)
                .filter(|l| (l.namespace() == GRID_NAMESPACE) == grid_pass)
            {
                if crate::popuporder::is_lower_layer(kind) {
                    out.extend(
                        crate::scene::lower_layer_popup_elements(renderer, &map, l, oscale)
                            .map(OverviewElement::Layer),
                    );
                    continue;
                }
                let Some(g) = map.layer_geometry(l) else {
                    continue;
                };
                let is_grid = grid_pass;
                let moving = is_grid && (lay.grid_alpha < 0.998 || lay.grid_shift != 0);
                let (loc, fade) = if kind == WlrLayer::Top {
                    let away = crate::barhide::hidden_with_grid(l, bars_hidden, grid_w);
                    if away >= 1.0 || state.reveal.hidden(l) {
                        continue;
                    }
                    state.reveal.place(l, g, full, away)
                } else {
                    (g.loc, state.magic_alpha(l, !for_capture))
                };
                let alpha = if is_grid { lay.grid_alpha } else { fade };
                if !moving {
                    push_surface_tree_with_popups(
                        renderer,
                        l.wl_surface(),
                        loc,
                        alpha,
                        oscale,
                        has_popups,
                        &mut out,
                        OverviewElement::Layer,
                    );
                    if !for_capture && state.magic.takes_no_input(l.namespace()) {
                        out.extend(
                            state
                                .leaving_dim(output)
                                .into_iter()
                                .map(OverviewElement::Chrome),
                        );
                    }
                    continue;
                }
                let mut elems = Vec::new();
                push_surface_tree_with_popups(
                    renderer,
                    l.wl_surface(),
                    loc,
                    alpha,
                    oscale,
                    has_popups,
                    &mut elems,
                    Clipped::plain,
                );
                // Mid-motion: the part above the body stays put, the body moves.
                let split = lay.body_top.clamp(0, full.h);
                let top_part =
                    Rectangle::<i32, Logical>::new((0, 0).into(), (full.w, split).into());
                wrap_into(elems, full, screen, Some(top_part), oscale, &mut out);
                let mut body = Vec::new();
                push_surface_tree_with_popups(
                    renderer,
                    l.wl_surface(),
                    g.loc,
                    alpha,
                    oscale,
                    has_popups,
                    &mut body,
                    Clipped::plain,
                );
                let shifted = Rectangle::<i32, Logical>::new((0, lay.grid_shift).into(), full);
                let body_part = Rectangle::<i32, Logical>::new(
                    (0, split + lay.grid_shift).into(),
                    (full.w, full.h - split).into(),
                );
                wrap_into_reid(
                    body,
                    full,
                    shifted,
                    Some(body_part),
                    oscale,
                    KEY_GRID,
                    &mut ids,
                    &mut out,
                );
            }
        }
    }

    // 1b. The search FIELD: always visible while the picker owns the screen
    //     (GNOME's "Type to search" affordance — the launch-anything feature
    //     was invisible until you typed). Shows the live query, or a dimmed
    //     placeholder when empty. Fades with the overview so it never lingers
    //     through the exit zoom.
    // In the APP_GRID stage the grid CLIENT owns a REAL search field in the
    // same spot, so this one fades out as the grid's fades in.
    if pill_alpha > 0.01 {
        let placeholder = state.overview.search.is_empty();
        // While the app grid's own field is part of the picture its text is the
        // one shown: two cross-fading lines of text read as double text.
        let field = crate::searchfield::Field {
            rect: lay.search,
            query: &state.overview.search,
            show_text: lay.grid_alpha <= 0.002,
            alpha: pill_alpha,
            output_scale: oscale,
            dark,
        };
        crate::searchfield::push_elements(
            &mut state.overview.search_field,
            &mut state.text_renderer,
            renderer,
            field,
            &mut out,
        );

        // 1c. App results row (GNOME's overview search): icon tiles with
        //     labels; the SELECTED tile is highlighted whenever the app row
        //     owns Enter (i.e. no open window matched the query).
        let apps: Vec<crate::appsearch::AppEntry> = state.overview.search_apps.clone();
        if !apps.is_empty() {
            let rects = app_row_rects(full, lay.picker_card.loc.y + 12, apps.len());
            let apps_own_sel = state.overview_match_windows().is_empty();
            // The selection runs over the app row, then the list below it.
            let n_all = apps.len() + state.search_rows_shown();
            let sel = state.overview.search_sel.min(n_all.saturating_sub(1));
            let text_rgb = if dark {
                SEARCH_TEXT_DARK
            } else {
                SEARCH_TEXT_LIGHT
            };
            for (i, (app, rect)) in apps.iter().zip(rects.iter()).enumerate() {
                // Icon: looked up in the bounded cache. A miss goes to the icon
                // worker (theme walk, file read and SVG render stay off this
                // path) and the tile shows a placeholder until the reply lands.
                let accent_name = crate::accent::name();
                let mut icon_key = crate::iconload::IconKey::new(
                    app.icon.as_deref().unwrap_or(&app.name_c),
                    APP_ICON as u16,
                    oscale,
                );
                if app.accent_icons {
                    icon_key = icon_key.with_accent(accent_name);
                }
                let icon_scale = icon_key.scale as i32;
                let icon_loc = Point::<i32, Logical>::from((
                    rect.loc.x + (APP_TILE_W - APP_ICON) / 2,
                    rect.loc.y + APP_TILE_PAD,
                ))
                .to_physical_precise_round(oscale);
                let mut placeholder = false;
                match state.icons.lookup(&icon_key) {
                    crate::iconload::IconLookup::Ready(buf) => {
                        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                            renderer,
                            icon_loc,
                            buf,
                            Some(pill_alpha),
                            None,
                            None,
                            Kind::Unspecified,
                        ) {
                            out.push(OverviewElement::Text(e));
                        }
                    }
                    // Only a decoder failure gets here: the worker answers
                    // with the built-in icon when no theme has one.
                    crate::iconload::IconLookup::Missing => placeholder = true,
                    crate::iconload::IconLookup::Unknown => {
                        placeholder = true;
                        if state
                            .icons
                            .may_request(&icon_key, std::time::Instant::now())
                        {
                            use crate::iconload::Requested;
                            match state.icon_worker.request(&icon_key, &state.loop_handle) {
                                Requested::Queued => state.icons.mark_pending(icon_key),
                                // Asked again on a later frame; replies in flight bring one.
                                Requested::Busy => {}
                                // No worker can run: cache the miss, so the tile
                                // settles on the placeholder and stops asking.
                                Requested::Unavailable => state.icons.insert(icon_key, None),
                            }
                        }
                    }
                }
                if placeholder {
                    let key = (dark, icon_scale);
                    let cache = &mut state.overview.chrome.icon_placeholder;
                    if !cache.iter().any(|(k, _)| *k == key) {
                        cache.retain(|((d, _), _)| *d == dark);
                        if cache.len() >= 4 {
                            cache.remove(0);
                        }
                        let col = if dark {
                            [1.0, 1.0, 1.0, 0.10]
                        } else {
                            [0.0, 0.0, 0.0, 0.08]
                        };
                        let px = APP_ICON * icon_scale;
                        let rgba = rounded_rect_rgba(px, px, 10.0 * icon_scale as f32, col);
                        let buf = MemoryRenderBuffer::from_slice(
                            &rgba,
                            Fourcc::Abgr8888,
                            (px, px),
                            icon_scale,
                            Transform::Normal,
                            None,
                        );
                        cache.push((key, buf));
                    }
                    if let Some((_, buf)) = cache.iter().find(|(k, _)| *k == key) {
                        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                            renderer,
                            icon_loc,
                            buf,
                            Some(pill_alpha),
                            None,
                            None,
                            Kind::Unspecified,
                        ) {
                            out.push(OverviewElement::Text(e));
                        }
                    }
                }
                // Label (cached by display name).
                let label = state
                    .overview
                    .app_label_cache
                    .entry(format!("{}|{}", app.name, dark))
                    .or_insert_with(|| {
                        let rgba = state.text_renderer.rasterize(
                            &app.name,
                            APP_TILE_W,
                            APP_LABEL_H,
                            APP_LABEL_FONT,
                            text_rgb,
                            true, // centred under the icon (left-aligned read as misplaced)
                        );
                        MemoryRenderBuffer::from_slice(
                            &rgba,
                            Fourcc::Abgr8888,
                            (APP_TILE_W, APP_LABEL_H),
                            1,
                            Transform::Normal,
                            None,
                        )
                    })
                    .clone();
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    Point::<i32, Logical>::from((
                        rect.loc.x,
                        rect.loc.y + APP_TILE_PAD + APP_ICON + 2,
                    ))
                    .to_physical_precise_round(oscale),
                    &label,
                    Some(pill_alpha),
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(OverviewElement::Text(e));
                }
                // Selection highlight card behind the selected tile: the
                // accent, faint enough that the label keeps its theme colour,
                // rounded, and PREMULTIPLIED by rounded_rect_rgba (straight
                // alpha rendered as an opaque slab that swallowed the label).
                if apps_own_sel && i == sel {
                    let accent = crate::accent::rgb();
                    let col = [
                        accent[0],
                        accent[1],
                        accent[2],
                        if dark { 0.32 } else { 0.24 },
                    ];
                    let key = (rect.size.w, rect.size.h, dark, crate::accent::key(accent));
                    let stale_hl =
                        !matches!(&state.overview.chrome.sel_round, Some((k, _)) if *k == key);
                    if stale_hl {
                        let rgba = rounded_rect_rgba(rect.size.w, rect.size.h, 14.0, col);
                        let buf = MemoryRenderBuffer::from_slice(
                            &rgba,
                            Fourcc::Abgr8888,
                            (rect.size.w, rect.size.h),
                            1,
                            Transform::Normal,
                            None,
                        );
                        state.overview.chrome.sel_round = Some((key, buf));
                    }
                    if let Some((_, buf)) = &state.overview.chrome.sel_round {
                        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                            renderer,
                            rect.loc.to_physical_precise_round(oscale),
                            buf,
                            Some(pill_alpha),
                            None,
                            None,
                            Kind::Unspecified,
                        ) {
                            out.push(OverviewElement::Text(e));
                        }
                    }
                }
            }
        }
        // 1d. The calculator, Settings and action results: a list under the
        //     app row (crate::search_panel), on the same card as the apps.
        let mut list_card = None;
        if !state.overview.search_panel.is_empty() {
            let row_top = lay.picker_card.loc.y + 12;
            let top = if apps.is_empty() {
                row_top
            } else {
                row_top + APP_ICON + APP_LABEL_H + 2 * APP_TILE_PAD + crate::search_panel::GAP
            };
            let selected = state.overview_match_windows().is_empty().then(|| {
                let n_all = apps.len() + state.search_rows_shown();
                state.overview.search_sel.min(n_all.saturating_sub(1))
            });
            let selected = selected.and_then(|s| s.checked_sub(apps.len()));
            list_card = push_search_panel(
                state, renderer, full, top, oscale, pill_alpha, dark, selected, &mut out,
            );
        }
        let app_row = app_row_rects(full, lay.picker_card.loc.y + 12, apps.len())
            .into_iter()
            .reduce(|a, b| a.merge(b));
        if let Some(card) = results_card(app_row, list_card) {
            push_results_card(state, renderer, card, oscale, pill_alpha, dark, &mut out);
        }
        // GNOME darkens the shell behind live search results. Pushed LAST in
        // this block: the pill and result tiles (pushed above) stay in front,
        // the strip/tile/windows (pushed below) fall behind the dim.
        if !placeholder {
            let dim = &mut solids.search_dim;
            dim.update((full.w, full.h), [0.0, 0.0, 0.0, 0.35]);
            out.push(OverviewElement::Chrome(
                SolidColorRenderElement::from_buffer(
                    dim,
                    Point::<i32, Logical>::from((0, 0)).to_physical_precise_round(oscale),
                    oscale,
                    pill_alpha,
                    Kind::Unspecified,
                ),
            ));
        }
    }

    // 2. Workspace thumbnails: live content, ringed (ring sits BEHIND the content).
    //    They fade out, shrink and move up into the app grid.
    let strip_alpha = lay.strip_alpha;
    for (i, dest) in lay.visible_thumbs() {
        // EVERY workspace thumb shows its content, including the current one and
        // the neighbours. Their surfaces also render in the cards this frame, so the
        // thumb copies are re-identified (wrap_into_reid): the damage tracker stays
        // unambiguous, and no thumb is left an empty panel.
        if i == state.active_workspace {
            // This output's windows only. See spread_windows for why this is
            // ownership by centre rather than `elements_for_output`'s overlap.
            let owned: Vec<&Window> = state
                .space
                .elements()
                .filter(|w| state.output_name_for_window(w) == output.name())
                .collect();
            let windows: Vec<(Window, Point<i32, Logical>)> = owned
                .into_iter()
                .rev()
                .map(|w| {
                    let loc = state.space.element_location(w).unwrap_or_default() - out_geo.loc;
                    (w.clone(), loc)
                })
                .collect();
            let mut elems = Vec::new();
            for (w, loc) in windows {
                let (fade, _) = crate::scene::opening_look(state, &w, !for_capture);
                window_elements(renderer, &w, loc, strip_alpha * fade, oscale, &mut elems);
            }
            wrap_into_reid(elems, full, dest, None, oscale, i, &mut ids, &mut out);
        } else {
            let scene = stashed_scene(
                renderer,
                &state.workspaces[i].stashed,
                out_geo.loc,
                strip_alpha,
                oscale,
                &|w, loc| state.stash_belongs_to(w, loc, &own_name),
            );
            wrap_into_reid(scene, full, dest, None, oscale, i, &mut ids, &mut out);
        }

        // Base fill between the content and the ring: an empty workspace reads as a
        // framed panel, and the ring reads as a BORDER, not a slab.
        let fbuf = ensure_scrim(&mut solids.fills, i);
        fbuf.update(dest.size, fill);
        out.push(OverviewElement::Chrome(
            SolidColorRenderElement::from_buffer(
                fbuf,
                dest.loc.to_physical_precise_round(oscale),
                oscale,
                strip_alpha,
                Kind::Unspecified,
            ),
        ));

        let ring_rect = inflate(dest, RING_W);
        let color = if drop_target == Some(i) {
            RING_DROP
        } else if i == state.active_workspace {
            crate::accent::rgba(1.0)
        } else {
            ring_idle
        };
        let buf = ensure_scrim(&mut solids.rings, i);
        buf.update(ring_rect.size, color);
        out.push(OverviewElement::Chrome(
            SolidColorRenderElement::from_buffer(
                buf,
                ring_rect.loc.to_physical_precise_round(oscale),
                oscale,
                strip_alpha,
                Kind::Unspecified,
            ),
        ));
    }

    let look = crate::agent_row::Look {
        dark,
        fill,
        ring: ring_idle,
        ring_w: RING_W,
        alpha: strip_alpha,
        scale: oscale,
        target: return_target.map(|i| (i, RING_DROP, RING_W)),
    };
    crate::agent_row::elements(state, renderer, &own_name, &lay.agents, look, &mut out);

    // 3. The workspace cards. Each one, front to back: its shadow, its corner
    //    patches (in front of whatever reaches the corner, a maximized window
    //    included), its windows, its wallpaper, a base fill for a screen without
    //    a wallpaper client. Cards off the screen cost nothing.
    //    While a query is live the cards give way to the blurred, dimmed
    //    backdrop: only the current card's matching windows stay, so nothing
    //    sharp or bright sits behind the results.
    let query = state.overview.search.to_lowercase();
    let searching = !query.is_empty();
    let mut shadows = Vec::new();
    let mut patches = Vec::new();
    for (ci, card) in lay.cards.iter().copied().chain(lay.departing).enumerate() {
        let is_active = ci == lay.active;
        // Every card, the neighbours above and below a side strip's current
        // one included, is cut by the screen edge only. The search field, the
        // bars and the dash are drawn in front of the neighbours.
        let clip = screen;
        let Some(visible) = visible_card(card, full) else {
            continue;
        };
        let ws = if ws_count == 0 {
            state.active_workspace
        } else {
            ci
        };
        let radius = lay.radius(card, full);

        if searching {
            if is_active {
                card_windows(
                    state,
                    renderer,
                    output,
                    &lay,
                    weights,
                    card,
                    true,
                    &query,
                    dark,
                    for_capture,
                    oscale,
                    &mut ids,
                    &mut out,
                );
            }
            continue;
        }

        // Shadow and corner patches. With the blurred backdrop both come from its
        // texture and shader; the flat backdrop gets flat patches and no shadow.
        if let Some(bd) = backdrop.as_ref() {
            shadows.clear();
            bd.shadow(
                &mut state.backdrop,
                ci,
                card,
                clip,
                radius,
                oscale,
                lay.rounding,
                &mut shadows,
            );
            out.extend(shadows.drain(..).map(OverviewElement::Shadow));
            patches.clear();
            if let Some(gbd) = grid_backdrop.as_ref() {
                gbd.corners(
                    &mut state.backdrop,
                    ci,
                    card,
                    clip,
                    radius,
                    oscale,
                    dim,
                    lay.visible * grid_weight,
                    &mut patches,
                );
            }
            bd.corners(
                &mut state.backdrop,
                ci,
                card,
                clip,
                radius,
                oscale,
                dim,
                lay.visible,
                &mut patches,
            );
            out.extend(patches.drain(..).map(OverviewElement::Backdrop));
        } else if radius > 0 {
            flat_corners(
                state,
                renderer,
                ci,
                card,
                clip,
                radius,
                bg,
                lay.visible,
                oscale,
                &mut out,
            );
        }

        if is_active {
            card_windows(
                state,
                renderer,
                output,
                &lay,
                weights,
                card,
                searching,
                &query,
                dark,
                for_capture,
                oscale,
                &mut ids,
                &mut out,
            );
        } else if let Some(stash) = state.workspaces.get(ws).map(|w| &w.stashed) {
            let spread = lay.spread_for(ci);
            if spread > 0.0 {
                // A departing card's windows fold back into their desktop
                // positions at the same rate the incoming ones spread out.
                let stacking: Vec<_> = stash
                    .iter()
                    .filter(|(w, loc)| w.alive() && state.stash_belongs_to(w, *loc, &own_name))
                    .map(|(w, loc)| (w, Rectangle::new(*loc - out_geo.loc, w.geometry().size)))
                    .collect();
                for p in crate::spread_motion::place(&stacking, &[], lay.picker_card)
                    .into_iter()
                    .rev()
                {
                    let f = crate::spread_motion::Frac::of(p.cell, lay.picker_card);
                    let dest =
                        spread_rect(card, map_rect(p.scene, screen, card), f, spread).round();
                    let mut elems = Vec::new();
                    window_elements(renderer, p.key, (0, 0).into(), 1.0, oscale, &mut elems);
                    wrap_into_reid(
                        elems,
                        p.scene.size,
                        dest,
                        Some(visible),
                        oscale,
                        KEY_CARD | ws,
                        &mut ids,
                        &mut out,
                    );
                }
            } else {
                let scene = stashed_scene(renderer, stash, out_geo.loc, 1.0, oscale, &|w, loc| {
                    state.stash_belongs_to(w, loc, &own_name)
                });
                wrap_into_reid(
                    scene,
                    full,
                    card,
                    Some(visible),
                    oscale,
                    KEY_CARD | ws,
                    &mut ids,
                    &mut out,
                );
            }
        }

        // The sharp wallpaper, scaled with the card. The current card uses the
        // wallpaper's own element ids; every other card with the same picture a
        // re-identified copy, and one with a picture of its own (a per-workspace
        // wallpaper) the copy kept from when it was current.
        let picture = if is_active {
            crate::backdrop::CardPicture::Live
        } else {
            let picture_ws = lay
                .gap
                .filter(|_| ci == lay.cards.len())
                .map_or(ws, |gap| gap.index);
            crate::backdrop::card_picture(
                state, renderer, output, picture_ws, ci, card, visible, oscale,
            )
        };
        match picture {
            crate::backdrop::CardPicture::Live => {
                let mut wp = Vec::new();
                wallpaper_elements(renderer, output, 1.0, oscale, &mut wp);
                let wp = wp.into_iter().map(Clipped::plain).collect();
                if is_active {
                    wrap_into(wp, full, card, Some(card), oscale, &mut out);
                } else {
                    wrap_into_reid(
                        wp,
                        full,
                        card,
                        Some(visible),
                        oscale,
                        KEY_CARD | ws,
                        &mut ids,
                        &mut out,
                    );
                }
            }
            crate::backdrop::CardPicture::Copy(e) => out.push(OverviewElement::Snapshot(e)),
            crate::backdrop::CardPicture::Unknown => {}
        }

        let fbuf = ensure_scrim(&mut solids.card_fills, ci);
        fbuf.update(visible.size, fill);
        out.push(OverviewElement::Chrome(
            SolidColorRenderElement::from_buffer(
                fbuf,
                visible.loc.to_physical_precise_round(oscale),
                oscale,
                1.0,
                Kind::Unspecified,
            ),
        ));
    }
    // The strip's ids survive the passes that did not draw it (the app grid).
    ids.end_frame_keeping(strip_alpha <= 0.01);
    state.overview.thumb_ids.insert(own_name.clone(), ids);

    // 4. The backdrop, bottom-most: the blurred wallpaper dimmed by theme, or the
    //    flat grey, fading in with the overview either way (opaque once in).
    let frosted = grid_backdrop.as_ref().and_then(|bd| {
        bd.full(
            &mut state.backdrop,
            full,
            oscale,
            dim,
            lay.visible * grid_weight,
        )
    });
    out.extend(frosted.map(OverviewElement::Backdrop));
    let blurred = backdrop
        .as_ref()
        .and_then(|bd| bd.full(&mut state.backdrop, full, oscale, dim, lay.visible));
    if let Some(e) = blurred {
        out.push(OverviewElement::Backdrop(e));
    } else {
        let bd = &mut solids.backdrop;
        bd.update(full, [bg[0], bg[1], bg[2], 1.0]);
        out.push(OverviewElement::Chrome(
            SolidColorRenderElement::from_buffer(
                bd,
                Point::<i32, Logical>::from((0, 0)).to_physical_precise_round(oscale),
                oscale,
                lay.visible,
                Kind::Unspecified,
            ),
        ));
    }

    state.overview.chrome.solids.insert(own_name, solids);

    // The perf HUD stays visible through the overview (that's when you're
    // usually measuring), front-most, same builder as the chrome path.
    if let Some(e) = crate::overlay::hud_render_element(state, renderer, oscale) {
        out.insert(0, OverviewElement::Text(e));
    }
    out
}

/// The current workspace's windows in its card, front to back: the window
/// picker spread with close buttons, app icons, name pills, and search scrims,
/// or the desktop layout scaled into the card otherwise.
#[allow(clippy::too_many_arguments)]
fn card_windows(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    lay: &OverviewLayout,
    weights: Weights,
    card: Rectangle<i32, Logical>,
    searching: bool,
    query: &str,
    dark: bool,
    for_capture: bool,
    oscale: f64,
    ids: &mut ThumbIds,
    out: &mut Vec<OverviewElement>,
) {
    let Some(out_geo) = state.space.output_geometry(output) else {
        return;
    };
    let spread = spread_windows_with_settled(state, out_geo.size, out_geo.loc, lay, Some(output));
    // The selected match is ringed in accent; the rest are not drawn while a
    // query is live, so the blurred, dimmed backdrop shows behind the results.
    // The selection indexes every screen's matches together
    // (overview_match_windows), so only one window is ringed however many
    // screens there are.
    let selected = if searching || state.overview.browsing {
        let all = state.overview_match_windows();
        all.get(state.overview.search_sel.min(all.len().saturating_sub(1)))
            .cloned()
    } else {
        None
    };
    let buttons = lay.pill_alpha;
    let chrome_alpha = window_chrome_alpha(weights);
    let bscale = crate::iconload::IconKey::buffer_scale(oscale) as i32;
    let clip = (lay.spread_for(lay.active) < 0.999).then_some(card);

    // Drop the name pills and admitted icon keys of windows that are gone. A window on
    // another workspace keeps its pill while there is room: the next switch shows it again.
    if !state.overview.win_labels.is_empty() {
        let roomy = state.overview.win_labels.len() <= MAX_WIN_LABELS / 2;
        let hidden = state.workspaces.iter().filter(|_| roomy);
        let hidden = hidden.flat_map(|w| w.stashed.iter().map(|(w, _)| w));
        let live: std::collections::HashSet<u64> = state
            .space
            .elements()
            .chain(hidden)
            .filter_map(|w| crate::layout::window_state(w).map(|s| s.id))
            .collect();
        state.overview.win_labels.retain(|id, _| live.contains(id));
    }
    if !state.overview.win_icon_admitted.is_empty() {
        let output_scales: Vec<f64> = state
            .space
            .outputs()
            .map(|o| o.current_scale().fractional_scale())
            .collect();
        let accent_name = crate::accent::name();
        let mut live_keys = std::collections::HashSet::new();
        for w in state.space.elements() {
            let (_, app_id) = window_metadata(w);
            if output_scales.is_empty() {
                live_keys.insert(
                    crate::iconload::IconKey::for_app_id(&app_id, WIN_ICON as u16, oscale)
                        .with_accent(accent_name),
                );
            } else {
                for &sc in &output_scales {
                    live_keys.insert(
                        crate::iconload::IconKey::for_app_id(&app_id, WIN_ICON as u16, sc)
                            .with_accent(accent_name),
                    );
                }
            }
        }
        state
            .overview
            .win_icon_admitted
            .retain(|k| live_keys.contains(k));
    }
    // While the picture moves, also under fingers on the touchpad, new pills come a few at a
    // time, so that no picture is late.
    let mut pills_left = false;
    let mut pill_time = if state.overview_moving() {
        PILL_TIME
    } else {
        Duration::MAX
    };

    // Front-to-back element order, so iterate the back-to-front spread reversed.
    // The spread is in STACKING order: drawing it in slot order put a window that
    // is behind another in front of it while the overview zoomed in and out.
    for (w, dest, slot, settled_cell) in spread.iter().rev() {
        let i = *slot;
        // A window that maps while the overview shows opens here, and the desktop
        // goes on from there.
        let (fade, k) = crate::scene::opening_look(state, w, !for_capture);
        let dest = &crate::scene::scaled_about_centre(*dest, k);
        // Behind live results only the matches stay: a window the query does
        // not match goes, with its icon and name, instead of a light wash over
        // it that left a white slab behind the results.
        if searching && !window_matches(w, query) {
            continue;
        }
        // Close button in front of the miniature on its top-right corner.
        if !searching && weights[WINDOW_PICKER] >= 0.5 {
            if let Some(btn) = on_card(card, close_button_rect(*dest)) {
                let hot = state.overview.close_hover.is_some()
                    && crate::layout::window_state(w).map(|s| s.id) == state.overview.close_hover;
                let btns = &mut state.overview.chrome.close_btns;
                while btns.len() <= i {
                    btns.push(CloseSlot::new(dark));
                }
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    btn.loc.to_physical_precise_round(oscale),
                    btns[i].buffer(dark, hot),
                    Some(buttons),
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(OverviewElement::Text(e));
                }
            }
        }

        // GNOME-style app icon straddling the bottom edge and rounded name pill
        // directly below it.
        if let Some(chrome_alpha) = chrome_alpha.filter(|_| settled_cell.has_chrome) {
            let item_alpha = chrome_alpha;
            let win_id = crate::layout::window_state(w)
                .map(|s| s.id)
                .unwrap_or((i as u64) | (1u64 << 63));
            let (title, app_id) = window_metadata(w);
            let icon_key = crate::iconload::IconKey::for_app_id(&app_id, WIN_ICON as u16, oscale)
                .with_accent(crate::accent::name());
            let admit_icon = admit_overview_icon(&mut state.overview.win_icon_admitted, &icon_key);

            if let Some(icon_rect) = on_card(card, window_icon_rect(*dest)) {
                let icon_loc = icon_rect.loc.to_physical_precise_round(oscale);
                let mut placeholder = false;
                if admit_icon {
                    match state.icons.lookup(&icon_key) {
                        crate::iconload::IconLookup::Ready(buf) => {
                            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                                renderer,
                                icon_loc,
                                buf,
                                Some(item_alpha),
                                None,
                                None,
                                Kind::Unspecified,
                            ) {
                                let id = ids.id_for_win(WIN_TAG_ICON, win_id, e.id());
                                out.push(OverviewElement::Patch(ReId::new(id, e)));
                            }
                        }
                        crate::iconload::IconLookup::Missing => placeholder = true,
                        crate::iconload::IconLookup::Unknown => {
                            placeholder = true;
                            if state
                                .icons
                                .may_request(&icon_key, std::time::Instant::now())
                            {
                                use crate::iconload::Requested;
                                match state.icon_worker.request(&icon_key, &state.loop_handle) {
                                    Requested::Queued => state.icons.mark_pending(icon_key.clone()),
                                    Requested::Busy => {}
                                    Requested::Unavailable => {
                                        state.icons.insert(icon_key.clone(), None)
                                    }
                                }
                            }
                        }
                    }
                } else {
                    placeholder = true;
                }
                if placeholder {
                    let pkey = (dark, bscale);
                    let cache = &mut state.overview.chrome.win_icon_placeholder;
                    cache.retain(|((d, _), _)| *d == dark);
                    if !cache.iter().any(|(k, _)| *k == pkey) {
                        let col = if dark {
                            [1.0, 1.0, 1.0, 0.14]
                        } else {
                            [0.0, 0.0, 0.0, 0.10]
                        };
                        let px = WIN_ICON * bscale;
                        let rgba = rounded_rect_rgba(px, px, 8.0 * bscale as f32, col);
                        let buf = MemoryRenderBuffer::from_slice(
                            &rgba,
                            Fourcc::Abgr8888,
                            (px, px),
                            bscale,
                            Transform::Normal,
                            None,
                        );
                        cache.push((pkey, buf));
                    }
                    if let Some((_, buf)) = cache.iter().find(|(k, _)| *k == pkey) {
                        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                            renderer,
                            icon_loc,
                            buf,
                            Some(item_alpha),
                            None,
                            None,
                            Kind::Unspecified,
                        ) {
                            let id = ids.id_for_win(WIN_TAG_ICON, win_id, e.id());
                            out.push(OverviewElement::Patch(ReId::new(id, e)));
                        }
                    }
                }

                // Soft drop shadow behind the icon so dark and light icons both
                // read cleanly against any window surface.
                let skey = (dark, bscale);
                let shadows = &mut state.overview.chrome.win_icon_shadow;
                shadows.retain(|((d, _), _)| *d == dark);
                if !shadows.iter().any(|(k, _)| *k == skey) {
                    let size_px = WIN_ICON * bscale;
                    let pad_px = WIN_ICON_SHADOW_PAD * bscale;
                    let edge = size_px + 2 * pad_px;
                    let rgba = icon_shadow_rgba(size_px, pad_px, dark);
                    let buf = MemoryRenderBuffer::from_slice(
                        &rgba,
                        Fourcc::Abgr8888,
                        (edge, edge),
                        bscale,
                        Transform::Normal,
                        None,
                    );
                    shadows.push((skey, buf));
                }
                if let Some((_, buf)) = shadows.iter().find(|(k, _)| *k == skey) {
                    let shadow_loc = Point::<i32, Logical>::from((
                        icon_rect.loc.x - WIN_ICON_SHADOW_PAD,
                        icon_rect.loc.y - WIN_ICON_SHADOW_PAD,
                    ))
                    .to_physical_precise_round(oscale);
                    if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        shadow_loc,
                        buf,
                        Some(item_alpha),
                        None,
                        None,
                        Kind::Unspecified,
                    ) {
                        let id = ids.id_for_win(WIN_TAG_SHADOW, win_id, e.id());
                        out.push(OverviewElement::Patch(ReId::new(id, e)));
                    }
                }
            }

            // Rounded name pill directly below the app icon. Titleless windows
            // that miss the raster cap still resolve their desktop name through
            // a metadata-only request without consuming an icon raster slot.
            if !admit_icon && title.trim().is_empty() && !app_id.trim().is_empty() {
                let meta_key = crate::iconload::IconKey::metadata_only(&app_id);
                if !meta_key.name.is_empty()
                    && !state.icons.app_name_known(&meta_key.name)
                    && state
                        .icons
                        .may_request(&meta_key, std::time::Instant::now())
                {
                    if let crate::iconload::Requested::Queued =
                        state.icon_worker.request(&meta_key, &state.loop_handle)
                    {
                        state.icons.mark_pending(meta_key);
                    }
                }
            }
            let desktop_name = state.icons.app_name(&icon_key);
            if let Some(label_text) = window_display_label(&title, desktop_name, &app_id) {
                let max_pill_w = settled_cell.preview.size.w.min(WIN_LABEL_MAX_W);
                if max_pill_w >= WIN_LABEL_PAD_X * 2 + 8 {
                    let lkey = WinLabelKey {
                        text: label_text,
                        max_w: max_pill_w,
                        dark,
                        scale: bscale,
                    };
                    let cached = state.overview.win_labels.get(&win_id);
                    let cached_ok = cached.is_some_and(|c| c.key == lkey);
                    // No name for a moment is better than that of another tab or in the
                    // colors of another style. One that only got more room stays until then.
                    let fits = |c: &CachedWinLabel| {
                        let same = c.key.text == lkey.text && c.key.scale == lkey.scale;
                        same && c.key.dark == dark && c.pill_w <= max_pill_w
                    };
                    if cached.is_some_and(|c| !fits(c)) {
                        state.overview.win_labels.remove(&win_id);
                    }
                    pills_left |= !cached_ok && pill_time.is_zero();
                    if !cached_ok
                        && !pill_time.is_zero()
                        && (state.overview.win_labels.len() < MAX_WIN_LABELS
                            || state.overview.win_labels.contains_key(&win_id))
                    {
                        let began = std::time::Instant::now();
                        let text_rgb = if dark {
                            [242u8, 244, 247]
                        } else {
                            [24u8, 26, 30]
                        };
                        let max_text_px = ((max_pill_w - 2 * WIN_LABEL_PAD_X) * bscale).max(1);
                        let ph = WIN_LABEL_H * bscale;
                        let (used_px, text_rgba) = state.text_renderer.rasterize_ellipsized(
                            &lkey.text,
                            max_text_px,
                            ph,
                            WIN_LABEL_FONT * bscale as f32,
                            text_rgb,
                        );
                        if used_px > 0 {
                            let used_logical = (used_px + bscale - 1) / bscale;
                            let pill_w = (used_logical + 2 * WIN_LABEL_PAD_X)
                                .clamp(WIN_LABEL_MIN_W.min(max_pill_w), max_pill_w);
                            let pw = pill_w * bscale;
                            let rgba = label_pill_rgba(pw, ph, dark, bscale, used_px, &text_rgba);
                            let buf = MemoryRenderBuffer::from_slice(
                                &rgba,
                                Fourcc::Abgr8888,
                                (pw, ph),
                                bscale,
                                Transform::Normal,
                                None,
                            );
                            state.overview.win_labels.insert(
                                win_id,
                                CachedWinLabel {
                                    key: lkey,
                                    pill_w,
                                    buf,
                                },
                            );
                        } else {
                            state.overview.win_labels.remove(&win_id);
                        }
                        pill_time = pill_time.saturating_sub(began.elapsed());
                    }
                    if let Some(cached) = state.overview.win_labels.get(&win_id) {
                        if let Some(label_rect) =
                            on_card(card, window_label_rect(*dest, cached.pill_w))
                        {
                            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                                renderer,
                                label_rect.loc.to_physical_precise_round(oscale),
                                &cached.buf,
                                Some(item_alpha),
                                None,
                                None,
                                Kind::Unspecified,
                            ) {
                                out.push(OverviewElement::Text(e));
                            }
                        }
                    }
                }
            } else {
                state.overview.win_labels.remove(&win_id);
            }
        }

        let mut elems = Vec::new();
        window_elements(renderer, w, (0, 0).into(), fade, oscale, &mut elems);
        // The window tree renders at its own origin; wrap_into maps a FULL-scene
        // rect, so hand it a pseudo-full of the window's geometry size.
        wrap_into(elems, w.geometry().size, *dest, clip, oscale, out);
        // The selected match's accent ring sits BEHIND its surface (pushed after),
        // so only the inflated border peeks out around the miniature.
        if selected.as_ref() == Some(w) {
            let shrunk = f64::from(dest.size.w) / f64::from(w.geometry().size.w.max(1));
            let radius = crate::scene::window_radius(w, shrunk);
            let ring = crate::snap::filled_round(
                &mut state.overview.chrome.search_ring,
                renderer,
                inflate(*dest, SEARCH_RING_W),
                oscale,
                crate::accent::rgba(1.0),
                if radius > 0.0 {
                    radius + SEARCH_RING_W as f32
                } else {
                    0.0
                },
                lay.pill_alpha,
            );
            out.extend(ring.map(OverviewElement::Round));
        }
    }
    if pills_left {
        // The motion may be over before the next frame.
        state.queue_redraw();
    }
}

/// True when `key` is admitted to the shared overview window icon set. Caps
/// total distinct overview icon keys across all outputs at
/// `MAX_OVERVIEW_WINDOW_ICONS` so the 128-entry `IconCache` never thrashes.
fn admit_overview_icon(
    admitted: &mut std::collections::HashSet<crate::iconload::IconKey>,
    key: &crate::iconload::IconKey,
) -> bool {
    admitted.contains(key)
        || (admitted.len() < MAX_OVERVIEW_WINDOW_ICONS && admitted.insert(key.clone()))
}

/// Premultiplied RGBA soft drop shadow behind a square window preview icon.
fn icon_shadow_rgba(size_px: i32, pad_px: i32, dark: bool) -> Vec<u8> {
    let edge = (size_px + 2 * pad_px).max(1);
    let mut out = vec![0u8; (edge * edge * 4) as usize];
    let pad = pad_px.max(1) as f32;
    let half = size_px as f32 / 2.0;
    let cx = edge as f32 / 2.0;
    let cy = edge as f32 / 2.0 + pad * 0.35;
    let inner_r = (size_px as f32 * 0.22).max(2.0);
    let box_half = (half - inner_r - pad * 0.15).max(0.0);
    let max_alpha = if dark { 0.38f32 } else { 0.22f32 };
    for y in 0..edge {
        for x in 0..edge {
            let fx = (x as f32 + 0.5 - cx).abs();
            let fy = (y as f32 + 0.5 - cy).abs();
            let dx = (fx - box_half).max(0.0);
            let dy = (fy - box_half).max(0.0);
            let dist = (dx * dx + dy * dy).sqrt() - inner_r;
            let t = (dist / pad).clamp(0.0, 1.0);
            let a = max_alpha * (1.0 - t) * (1.0 - t);
            let px = ((y * edge + x) * 4) as usize;
            out[px + 3] = (a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Premultiplied RGBA rounded capsule pill with a 1 logical px border and
/// horizontally centred `text_rgba` composited over it.
pub(crate) fn label_pill_rgba(
    pw: i32,
    ph: i32,
    dark: bool,
    bscale: i32,
    text_w: i32,
    text_rgba: &[u8],
) -> Vec<u8> {
    let mut out = vec![0u8; (pw.max(1) * ph.max(1) * 4) as usize];
    let r = (ph as f32 / 2.0).min(pw as f32 / 2.0).max(0.0);
    let fill = if dark {
        [0.11f32, 0.12, 0.15, 0.88]
    } else {
        [0.97f32, 0.98, 0.99, 0.92]
    };
    let border = if dark {
        [1.0f32, 1.0, 1.0, 0.14]
    } else {
        [0.0f32, 0.0, 0.0, 0.12]
    };
    let bw = bscale.max(1) as f32;
    for y in 0..ph {
        for x in 0..pw {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let dx = (r - fx).max(fx - (pw as f32 - r)).max(0.0);
            let dy = (r - fy).max(fy - (ph as f32 - r)).max(0.0);
            let d = (dx * dx + dy * dy).sqrt();
            let outer_cov = if r > 0.0 {
                (r - d + 0.5).clamp(0.0, 1.0)
            } else {
                1.0
            };
            if outer_cov <= 0.0 {
                continue;
            }
            let inner_r = (r - bw).max(0.0);
            let inner_cov = if inner_r > 0.0 {
                (inner_r - d + 0.5).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let border_cov = (1.0 - inner_cov).clamp(0.0, 1.0);
            // Premultiplied source-over of border onto fill, masked by capsule edge.
            let ba = border[3] * border_cov;
            let fa = fill[3];
            let out_a = (ba + fa * (1.0 - ba)) * outer_cov;
            let pr = (border[0] * ba + fill[0] * fa * (1.0 - ba)) * outer_cov;
            let pg = (border[1] * ba + fill[1] * fa * (1.0 - ba)) * outer_cov;
            let pb = (border[2] * ba + fill[2] * fa * (1.0 - ba)) * outer_cov;
            let idx = ((y * pw + x) * 4) as usize;
            out[idx] = (pr * 255.0).round().clamp(0.0, 255.0) as u8;
            out[idx + 1] = (pg * 255.0).round().clamp(0.0, 255.0) as u8;
            out[idx + 2] = (pb * 255.0).round().clamp(0.0, 255.0) as u8;
            out[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }

    if text_w > 0 && text_rgba.len() >= (text_w * ph * 4) as usize {
        let tx = (pw - text_w) / 2;
        for y in 0..ph {
            for x in 0..text_w {
                let dst_x = tx + x;
                if dst_x < 0 || dst_x >= pw {
                    continue;
                }
                let si = ((y * text_w + x) * 4) as usize;
                let sa = text_rgba[si + 3] as u32;
                if sa == 0 {
                    continue;
                }
                let inv = 255 - sa;
                let di = ((y * pw + dst_x) * 4) as usize;
                out[di] =
                    (text_rgba[si] as u32 + (out[di] as u32 * inv + 127) / 255).min(255) as u8;
                out[di + 1] = (text_rgba[si + 1] as u32 + (out[di + 1] as u32 * inv + 127) / 255)
                    .min(255) as u8;
                out[di + 2] = (text_rgba[si + 2] as u32 + (out[di + 2] as u32 * inv + 127) / 255)
                    .min(255) as u8;
                out[di + 3] = (sa + (out[di + 3] as u32 * inv + 127) / 255).min(255) as u8;
            }
        }
    }
    out
}

fn close_button_buffer(look: CloseLook) -> MemoryRenderBuffer {
    let rgba = close_button_rgba(CLOSE_BTN, look);
    MemoryRenderBuffer::from_slice(
        &rgba,
        Fourcc::Abgr8888,
        (CLOSE_BTN, CLOSE_BTN),
        1,
        Transform::Normal,
        None,
    )
}

/// The four flat corner patches of card `index` for the flat backdrop: rasters
/// in the backdrop colour outside each corner's quarter disc, kept per (radius,
/// colour, scale) and shared by every card, each drawn copy under its own id.
#[allow(clippy::too_many_arguments)]
fn flat_corners(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    index: usize,
    card: Rectangle<i32, Logical>,
    clip: Rectangle<i32, Logical>,
    radius: i32,
    bg: [f32; 3],
    alpha: f32,
    oscale: f64,
    out: &mut Vec<OverviewElement>,
) {
    if card.size.w < 2 * radius || card.size.h < 2 * radius {
        return;
    }
    let bscale = oscale.ceil().clamp(1.0, 4.0) as i32;
    let key = (radius, bg.map(f32::to_bits), bscale);
    let chrome = &mut state.overview.chrome;
    if !chrome.corner_rasters.iter().any(|(k, _)| *k == key) {
        // A card's radius follows its size, so a stage change passes through a
        // few; keep a bounded set.
        if chrome.corner_rasters.len() >= 48 {
            chrome.corner_rasters.remove(0);
        }
        let px = radius * bscale;
        let mk = |fx: bool, fy: bool| {
            MemoryRenderBuffer::from_slice(
                &corner_patch_rgba(px, bg, fx, fy),
                Fourcc::Abgr8888,
                (px, px),
                bscale,
                Transform::Normal,
                None,
            )
        };
        chrome.corner_rasters.push((
            key,
            [
                mk(false, false),
                mk(true, false),
                mk(false, true),
                mk(true, true),
            ],
        ));
    }
    while chrome.patch_ids.len() < (index + 1) * 4 {
        chrome.patch_ids.push(Id::new());
    }
    let Some((_, bufs)) = chrome.corner_rasters.iter().find(|(k, _)| *k == key) else {
        return;
    };
    let clip = clip.to_physical_precise_round(oscale);
    for (k, (buf, corner)) in bufs.iter().zip(crate::backdrop::Corner::ALL).enumerate() {
        let patch = crate::backdrop::corner_patch(card, radius, oscale, corner);
        // A corner cut off by the clip is not drawn: the patch would show outside it.
        if !clip.contains_rect(patch) {
            continue;
        }
        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            patch.loc.to_f64(),
            buf,
            Some(alpha),
            None,
            None,
            Kind::Unspecified,
        ) {
            out.push(OverviewElement::Patch(ReId::new(
                chrome.patch_ids[index * 4 + k].clone(),
                e,
            )));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG relative luminance of an sRGB colour in 0..=255.
    fn luminance(c: [f64; 3]) -> f64 {
        let lin = |v: f64| {
            let v = v / 255.0;
            if v <= 0.040_45 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
    }

    fn over(top: [f64; 3], a: f64, under: [f64; 3]) -> [f64; 3] {
        [0, 1, 2].map(|i| top[i] * a + under[i] * (1.0 - a))
    }

    /// Every line of text on the results card keeps WCAG AA (4.5:1) in both
    /// themes, whatever the wallpaper under the card: black and white are the
    /// two extremes the card can sit on. GLES blends in sRGB space, as here.
    #[test]
    fn results_card_contrast() {
        for dark in [false, true] {
            let card = if dark {
                RESULTS_CARD_DARK
            } else {
                RESULTS_CARD_LIGHT
            };
            let text = if dark {
                SEARCH_TEXT_DARK
            } else {
                SEARCH_TEXT_LIGHT
            };
            let card_rgb = [card[0], card[1], card[2]].map(|v| f64::from(v) * 255.0);
            let text_rgb = text.map(f64::from);
            for under in [[0.0; 3], [255.0; 3]] {
                let bg = over(card_rgb, f64::from(card[3]), under);
                for (what, a) in [
                    ("title", 1.0),
                    ("header", SEARCH_HEADER_ALPHA),
                    ("subtitle", SEARCH_SUBTITLE_ALPHA),
                ] {
                    let fg = over(text_rgb, f64::from(a), bg);
                    let (l1, l2) = (luminance(fg), luminance(bg));
                    let ratio = (l1.max(l2) + 0.05) / (l1.min(l2) + 0.05);
                    assert!(
                        ratio >= 4.5,
                        "dark={dark} {what} over {under:?}: {ratio:.2}:1"
                    );
                }
            }
        }
    }

    #[test]
    fn results_card_holds_the_app_row_and_the_list() {
        use crate::search_panel::PAD;
        let apps = Rectangle::new((400, 100).into(), (300, 120).into());
        let list = Rectangle::new((380, 240).into(), (520, 200).into());
        let both = results_card(Some(apps), Some(list)).unwrap();
        assert!(both.contains_rect(list));
        assert_eq!(both.loc.y, 100 - PAD);
        assert!(both.loc.x <= 400 - PAD);
        let only_apps = results_card(Some(apps), None).unwrap();
        assert_eq!(only_apps.size.w, 300 + 2 * PAD);
        assert_eq!(results_card(None, Some(list)), Some(list));
        assert_eq!(results_card(None, None), None);
    }

    #[test]
    fn home_switch_and_restore_follow_the_strip() {
        let now = std::time::Instant::now();
        let size = (1200, 800).into();
        for edge in [StripEdge::Top, StripEdge::Left, StripEdge::Right] {
            for (from, to, start, end) in [(1, 2, 0, -1), (2, 1, -1, 0)] {
                let slide = crate::ws_slide::WsSlide::start(
                    &[1, 2],
                    from,
                    to,
                    now,
                    crate::ws_slide::Motion::critical(40.0),
                    None,
                )
                .unwrap();
                let offset = |ms| {
                    let tiles = slide.visible(now + Duration::from_millis(ms));
                    let off = tiles.iter().find(|(id, _)| *id == 1).unwrap().1;
                    slide_tile(edge, size, off).loc
                };
                let (a, b) = (offset(20), offset(60));
                let (a, b, extent) = if edge == StripEdge::Top {
                    assert_eq!((a.y, b.y), (0, 0));
                    (a.x, b.x, size.w)
                } else {
                    assert_eq!((a.x, b.x), (0, 0));
                    (a.y, b.y, size.h)
                };
                assert!((start * extent - a).abs() < (start * extent - b).abs());
                assert!((end * extent - a).abs() > (end * extent - b).abs());
            }
        }
    }

    fn size(w: i32, h: i32) -> Size<i32, Logical> {
        (w, h).into()
    }

    /// Two screens painting the same workspace strip, one pass after the other,
    /// as the render loop does. Each keeps its thumb ids across frames: a shared
    /// table pruned by each pass threw away the other screen's ids, so both
    /// re-damaged every thumbnail on every overview frame.
    #[test]
    fn thumb_ids_stay_stable_per_screen_across_alternating_passes() {
        let mut mode = OverviewMode::default();
        let a_win = Id::new();
        let b_win = Id::new();
        let shared = Id::new(); // a window drawn in both screens' strips
        let pass = |mode: &mut OverviewMode, out: &str, elems: &[&Id]| -> Vec<Id> {
            let mut ids = mode.thumb_ids.remove(out).unwrap_or_default();
            let got = elems.iter().map(|e| ids.id_for(0, e)).collect();
            ids.end_frame();
            mode.thumb_ids.insert(out.to_string(), ids);
            got
        };
        let a1 = pass(&mut mode, "A", &[&a_win, &shared]);
        let b1 = pass(&mut mode, "B", &[&b_win, &shared]);
        let a2 = pass(&mut mode, "A", &[&a_win, &shared]);
        let b2 = pass(&mut mode, "B", &[&b_win, &shared]);
        assert_eq!(a1, a2, "screen A keeps its ids after B's pass");
        assert_eq!(b1, b2, "screen B keeps its ids after A's pass");
        assert_ne!(
            a1[1], b1[1],
            "the same window gets a distinct copy id per screen"
        );
        // A window that stops rendering on A loses its id there only.
        pass(&mut mode, "A", &[&shared]);
        assert_eq!(mode.thumb_ids["A"].len(), 1);
        assert_eq!(mode.thumb_ids["B"].len(), 2);
        let a3 = pass(&mut mode, "A", &[&a_win]);
        assert_ne!(a3[0], a1[0], "a window back in the strip is a new element");
    }

    /// The side-strip picker's search field and cards at 1920x1080 with a 32 px
    /// top bar and three workspaces, as (x, y, w, h).
    const PINNED_SEARCH: (i32, i32, i32, i32) = (780, 53, 360, 36);
    const PINNED_CARDS: [(i32, i32, i32, i32); 3] = [
        (449, -478, 1131, 637),
        (413, 203, 1203, 677),
        (449, 924, 1131, 637),
    ];

    #[test]
    fn collapsing_empty_card_never_borrows_a_neighbours_windows_or_clicks() {
        let full = size(1280, 800);
        for edge in [StripEdge::Top, StripEdge::Left] {
            let chrome = Chrome::on(edge);
            let before = picker(full, chrome, 3, 1);
            // Either neighbour can become active as slot 1 disappears.
            for (active, direction) in [(0, 1.0), (1, -1.0)] {
                let at = |size| {
                    layout_at(
                        full,
                        chrome,
                        3,
                        active,
                        settled(WINDOW_PICKER),
                        direction * size,
                        Some(DepartingSlot {
                            index: 1,
                            id: 2,
                            size,
                        }),
                    )
                };
                let start = at(1.0);
                assert_eq!(start.departing, Some(before.tile()));
                assert_eq!(start.cards[0], before.cards[0]);
                assert_eq!(start.cards[1], before.cards[2]);
                let mid = at(0.5);
                let blank = mid.departing.unwrap();
                assert!(blank.size.w < before.tile().size.w);
                assert!(mid.cards.iter().all(|r| r.intersection(blank).is_none()));
                assert_eq!(mid.spread_for(1 - active), 0.0);
                let p = blank.loc + Point::from((blank.size.w / 2, blank.size.h / 2));
                assert_eq!(
                    hit_layout(full, p.to_f64(), &mid, chrome, true),
                    OverviewHit::Ignore
                );
                assert_eq!(at(0.0).cards, picker(full, chrome, 3, active).cards);
            }
        }
    }

    #[test]
    fn a_neighbour_covers_the_incoming_cards_close_button() {
        let full = size(1920, 1080);
        let chrome = Chrome {
            top: 32,
            ..Chrome::on(StripEdge::Left)
        };
        let lay = layout_at(full, chrome, 3, 2, settled(WINDOW_PICKER), -1.0, None);
        let scene = Rectangle::new((400, -150).into(), size(1000, 700));
        let dest = map_rect(scene, Rectangle::from_size(full), lay.tile()).round();
        let p: Point<i32, Logical> = (1270, 841).into();
        assert!(visible_card(lay.tile(), full).is_some());
        assert!(close_button_rect(dest).unwrap().contains(p));
        assert_eq!(
            hit_layout(full, p.to_f64(), &lay, chrome, true),
            OverviewHit::Thumb(1)
        );
        assert!(!lay.can_hit_window(full, p));
        assert!(lay.can_hit_window(full, (1270, 950).into()));
    }

    #[test]
    fn a_close_button_past_the_card_edge_is_neither_drawn_nor_clickable() {
        let full = size(1920, 1080);
        let chrome = Chrome {
            top: 32,
            ..Chrome::default()
        };
        let lay = layout_at(full, chrome, 3, 0, settled(WINDOW_PICKER), 1.0, None);
        let scene = Rectangle::new((1200, 200).into(), size(1000, 600));
        let dest = map_rect(scene, Rectangle::from_size(full), lay.tile()).round();
        let button = close_button_rect(dest).unwrap();
        assert_eq!(on_card(lay.tile(), Some(button)), None);
        assert_eq!(
            close_target(
                &[("w", dest, true, None)],
                lay.tile(),
                button.loc + Point::from((5, 5))
            ),
            None
        );
    }

    #[test]
    fn a_drop_on_the_grid_misses_the_hidden_strip() {
        let full = size(1920, 1080);
        let chrome = Chrome {
            top: 32,
            ..Chrome::default()
        };
        let lay = grid(full, chrome, 3, 1);
        let p: Point<i32, Logical> = (1024, 120).into();
        assert!(lay.thumbs[2].contains(p));
        assert!(!matches!(
            hit_layout(full, p.to_f64(), &lay, chrome, false),
            OverviewHit::Thumb(_)
        ));
    }

    #[test]
    fn a_departing_card_stops_at_the_screen_edge() {
        let full = size(1280, 800);
        let chrome = Chrome::default();
        let gap = DepartingSlot {
            index: 1,
            id: 2,
            size: 1.0,
        };
        let lay = layout_at(full, chrome, 3, 0, settled(WINDOW_PICKER), 0.0, Some(gap));
        let p: Point<i32, Logical> = (full.w, full.h / 2).into();
        assert!(lay.departing.unwrap().contains(p));
        assert_eq!(
            hit_layout(full, p.to_f64(), &lay, chrome, true),
            OverviewHit::Backdrop
        );
    }

    #[test]
    fn offscreen_card_cannot_close_a_window_over_its_neighbour() {
        let full = size(1920, 1080);
        let chrome = Chrome {
            top: 32,
            ..Chrome::default()
        };
        let lay = layout_at(full, chrome, 3, 0, settled(WINDOW_PICKER), 1.2, None);
        let scene = Rectangle::new((1200, 200).into(), size(1000, 600));
        let dest = map_rect(scene, Rectangle::from_size(full), lay.tile()).round();
        let p = close_button_rect(dest).unwrap().loc + Point::from((5, 5));
        assert_eq!(
            hit_layout(full, p.to_f64(), &lay, chrome, true),
            OverviewHit::Thumb(1)
        );
        assert!(!lay.can_hit_window(full, p));
    }

    #[test]
    fn slide_moves_cards_and_their_hit_targets_on_both_axes() {
        let full = size(1280, 800);
        for edge in [StripEdge::Top, StripEdge::Left, StripEdge::Right] {
            let chrome = Chrome::on(edge);
            let at = |n, d| layout_at(full, chrome, n, 1, settled(WINDOW_PICKER), d, None);
            let start = at(3, -1.0);
            let mid = at(3, -0.5);
            let end = at(3, 0.0);
            assert_eq!(start.cards, picker(full, chrome, 3, 0).cards);
            assert_eq!(end.cards, picker(full, chrome, 3, 1).cards);
            assert_eq!(mid.thumbs, end.thumbs);
            assert_eq!(mid.spread_for(0), 0.5);
            assert_eq!(mid.spread_for(1), 0.5);
            assert_eq!(at(4, -0.5).cards[..3], mid.cards);
            assert_eq!(at(0, -0.5).tile(), at(0, 0.0).tile());
            let tile = end.tile();
            for i in [0, 1] {
                let r = mid.cards[i].intersection(tile).unwrap();
                let p = r.loc + Point::from((r.size.w / 2, r.size.h / 2));
                assert_eq!(
                    hit_layout(full, p.to_f64(), &mid, chrome, true),
                    if i == 0 {
                        OverviewHit::Thumb(0)
                    } else {
                        OverviewHit::Tile
                    },
                );
                assert_eq!(
                    hit_layout(full, p.to_f64(), &end, chrome, true),
                    OverviewHit::Tile
                );
            }
        }
    }

    fn picker(full: Size<i32, Logical>, chrome: Chrome, n: usize, active: usize) -> OverviewLayout {
        layout(full, chrome, n, active, settled(WINDOW_PICKER))
    }

    fn grid(full: Size<i32, Logical>, chrome: Chrome, n: usize, active: usize) -> OverviewLayout {
        layout(full, chrome, n, active, settled(APP_GRID))
    }

    fn inside(r: Rectangle<i32, Logical>, outer: Rectangle<i32, Logical>) -> bool {
        r.loc.x >= outer.loc.x
            && r.loc.y >= outer.loc.y
            && r.loc.x + r.size.w <= outer.loc.x + outer.size.w
            && r.loc.y + r.size.h <= outer.loc.y + outer.size.h
    }

    fn aspect(r: Rectangle<i32, Logical>) -> f32 {
        r.size.w as f32 / r.size.h as f32
    }

    /// A miniature drawn over another one's close button takes the click itself,
    /// so the button underneath does not close a window the user cannot see.
    #[test]
    fn a_covered_close_button_does_not_take_the_click() {
        let r = |x, y, w, h| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
        // A gliding front miniature covers the rear one's top-right corner,
        // button included.
        let screen = r(-100, -100, 2000, 1200);
        let front = ("front", r(300, -20, 400, 300), true, Some(120));
        let rear = ("rear", r(0, 0, 450, 300), true, None);
        let rear_btn = close_button_rect(rear.1).unwrap();
        let on_rear_btn = rear_btn.loc + Point::from((rear_btn.size.w / 2, rear_btn.size.h / 2));
        assert!(
            front.1.contains(on_rear_btn),
            "test setup: the button is under the front body"
        );
        assert_eq!(close_target(&[front, rear], screen, on_rear_btn), None);
        // Without the front miniature over it, the same click closes the rear one.
        assert_eq!(close_target(&[rear], screen, on_rear_btn), Some("rear"));
        // The front miniature's own button still works.
        let fb = close_button_rect(front.1).unwrap();
        assert_eq!(
            close_target(&[front, rear], screen, fb.loc + Point::from((2, 2))),
            Some("front")
        );
        // The front one's name covers the button too, unless names are hidden.
        let mut above = ("above", r(200, -400, 400, 300), true, Some(120));
        let label = window_label_rect(above.1, 120).unwrap();
        above.1.loc += on_rear_btn - label.loc - Point::from((60, label.size.h / 2));
        assert!(!above.1.contains(on_rear_btn));
        assert_eq!(close_target(&[above, rear], screen, on_rear_btn), None);
        above.2 = false;
        assert_eq!(
            close_target(&[above, rear], screen, on_rear_btn),
            Some("rear")
        );
    }

    /// A pass that hides the strip keeps the thumbnails' ids, so the strip coming
    /// back is not a new element for every thumbnail; other copies still go.
    #[test]
    fn hidden_strip_keeps_its_ids() {
        let mut ids = ThumbIds::default();
        let win = Id::new();
        let thumb = ids.id_for(1, &win);
        let card = ids.id_for(KEY_CARD | 1, &win);
        ids.end_frame();
        // A pass without the strip and without the card.
        ids.end_frame_keeping(true);
        assert_eq!(ids.id_for(1, &win), thumb, "the thumb keeps its id");
        assert_ne!(
            ids.id_for(KEY_CARD | 1, &win),
            card,
            "the card copy was pruned"
        );
    }

    /// A screen that follows no workspaces gets no strip, and the card claims the
    /// space the strip would have taken. Both halves matter: `workspacesOnlyOnPrimary`
    /// used to draw a switcher on the side monitors that could not switch anything.
    #[test]
    fn a_screen_without_workspaces_has_no_strip() {
        let full = size(2560, 1440);
        let with_strip = picker(full, Chrome::default(), WORKSPACE_COUNT, 0);
        let none = picker(full, Chrome::default(), 0, 0);
        assert!(
            !with_strip.thumbs.is_empty(),
            "control: a normal screen has thumbs"
        );
        assert!(
            none.thumbs.is_empty(),
            "no workspaces on this screen means no thumbnails"
        );
        assert_eq!(none.cards.len(), 1, "one card, for the current workspace");
        assert!(
            none.tile().size.h > with_strip.tile().size.h,
            "the card reclaims the strip band"
        );
        assert!(none.tile().loc.y < with_strip.tile().loc.y);
        assert!((aspect(none.tile()) - 2560.0 / 1440.0).abs() < 0.01);
        assert!(inside(none.tile(), Rectangle::from_size(full)));
    }

    #[test]
    fn the_grid_is_never_smaller_than_the_old_square_one() {
        // The point of searching column counts: previews are at least as large
        // as ceil(sqrt(n)) columns gave them, and strictly larger where that
        // shape wasted space (the "more than 2 windows go super tiny" report).
        for (aw, ah) in [(2400, 1300), (3400, 900), (1200, 1800), (2560, 1440)] {
            let avail = Rectangle::<i32, Logical>::new((0, 0).into(), (aw, ah).into());
            for n in 1..=8usize {
                let sizes = vec![size(1920, 1080); n];
                let cells = spread_rects(avail, &sizes);
                assert_eq!(cells.len(), n);
                let area_of = |cs: &[Rectangle<i32, Logical>]| -> i64 {
                    cs.iter().map(|c| c.size.w as i64 * c.size.h as i64).sum()
                };
                // Reference: what the plain square grid would have produced with
                // the same label footer reservation.
                let sq_cols = (n as f32).sqrt().ceil() as i32;
                let sq_rows = (n as i32 + sq_cols - 1) / sq_cols;
                let gx = SPREAD_GAP.min(aw / (sq_cols + 1));
                let gy = SPREAD_GAP.min(ah / (sq_rows + 1));
                let cw = ((aw - (sq_cols + 1) * gx) / sq_cols).max(1);
                let ch_total = ((ah - (sq_rows + 1) * gy) / sq_rows).max(1);
                let sq_footer = if ch_total >= WIN_CHROME_MIN_PREVIEW + WIN_CHROME_BELOW {
                    WIN_CHROME_BELOW
                } else {
                    0
                };
                let ch = (ch_total - sq_footer).max(1);
                let sq_area: i64 = sizes
                    .iter()
                    .map(|sz| {
                        let s = (cw as f32 / sz.w as f32)
                            .min(ch as f32 / sz.h as f32)
                            .min(1.0);
                        ((sz.w as f32 * s) as i64) * ((sz.h as f32 * s) as i64)
                    })
                    .sum();
                // Allow a hair of rounding slack; never a real regression.
                assert!(
                    area_of(&cells) + 4096 >= sq_area,
                    "{aw}x{ah} n={n}: {} < square {}",
                    area_of(&cells),
                    sq_area
                );
            }
        }
    }

    #[test]
    fn spread_cells_never_leave_the_area_for_any_count() {
        let avail = Rectangle::<i32, Logical>::new((10, 20).into(), (1600, 900).into());
        for n in 1..=12 {
            let sizes = vec![size(1280, 800); n];
            for c in spread_rects(avail, &sizes) {
                assert!(c.size.w >= 1 && c.size.h >= 1);
                assert!(
                    c.loc.x >= avail.loc.x && c.loc.y >= avail.loc.y,
                    "n={n} {c:?}"
                );
                assert!(
                    c.loc.x + c.size.w <= avail.loc.x + avail.size.w,
                    "n={n} {c:?}"
                );
                assert!(
                    c.loc.y + c.size.h <= avail.loc.y + avail.size.h,
                    "n={n} {c:?}"
                );
            }
        }
    }

    #[test]
    fn close_button_hangs_on_the_corner_and_skips_tiny_previews() {
        let big = Rectangle::<i32, Logical>::new((100, 100).into(), (400, 300).into());
        let btn = close_button_rect(big).expect("big preview carries a button");
        // Straddles the top-right corner.
        assert!(btn.loc.x > big.loc.x + big.size.w - CLOSE_BTN);
        assert!(btn.loc.y < big.loc.y);
        assert_eq!(btn.size.w, CLOSE_BTN);
        let tiny = Rectangle::<i32, Logical>::new((0, 0).into(), (40, 40).into());
        assert!(close_button_rect(tiny).is_none());
    }

    /// At rest the button is a neutral disc; under the pointer it is red with a
    /// white ×, in either backdrop theme.
    #[test]
    fn close_button_turns_red_under_the_pointer() {
        let d = CLOSE_BTN;
        let px = |rgba: &[u8], x: i32, y: i32| {
            let i = ((y * d + x) * 4) as usize;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };
        // On the disc, clear of the glyph (top middle), and on the glyph (centre).
        let (disc, glyph) = ((d / 2, 3), (d / 2, d / 2));
        for dark in [true, false] {
            let rest = close_button_rgba(d, CloseLook { dark, hot: false });
            let hot = close_button_rgba(d, CloseLook { dark, hot: true });
            let r = px(&rest, disc.0, disc.1);
            assert!(
                r[0].abs_diff(r[1]) < 8 && r[1].abs_diff(r[2]) < 12,
                "rest disc is grey: {r:?}"
            );
            let h = px(&hot, disc.0, disc.1);
            assert!(
                h[0] > 180 && h[1] < 80 && h[2] < 90 && h[3] == 255,
                "hot disc is red: {h:?}"
            );
            let g = px(&hot, glyph.0, glyph.1);
            assert!(g.iter().all(|&c| c > 240), "hot glyph is white: {g:?}");
        }
        // The corner outside the disc stays clear.
        assert_eq!(
            px(
                &close_button_rgba(
                    d,
                    CloseLook {
                        dark: true,
                        hot: true
                    }
                ),
                0,
                0
            )[3],
            0
        );
    }

    /// A slot keeps both looks once built, so screens that draw the same slot
    /// index with and without the pointer over it never rebuild a raster.
    #[test]
    fn close_slot_keeps_both_looks() {
        let mut slot = CloseSlot::new(true);
        assert!(
            slot.hot.is_none(),
            "the hover look is built only when needed"
        );
        let _ = slot.buffer(true, true);
        let _ = slot.buffer(true, false);
        assert!(
            slot.hot.is_some(),
            "drawing the rest look keeps the hover look"
        );
        let _ = slot.buffer(false, false);
        assert!(
            !slot.dark && slot.hot.is_none(),
            "a theme change rebuilds the slot"
        );
    }

    /// GNOME's window picker: the current workspace is a card under the strip with
    /// a clear gap, clear of the bottom, keeping the screen's shape, centred, with
    /// room on both sides for the neighbours to peek in.
    #[test]
    fn the_picker_card_has_gnome_margins() {
        for (w, h) in [(1920, 1080), (2560, 1440), (1366, 768), (3440, 1440)] {
            let full = size(w, h);
            let lay = picker(
                full,
                Chrome {
                    top: 32,
                    ..Chrome::default()
                },
                3,
                1,
            );
            let card = lay.tile();
            let strip_bottom = lay.thumbs.iter().map(|t| t.loc.y + t.size.h).max().unwrap();
            let sp = ((h - 32) as f32 * VERTICAL_SPACING_RATIO).round() as i32;
            assert!(
                card.loc.y >= strip_bottom + sp - 1,
                "{w}x{h}: card hugs the strip"
            );
            assert!(
                strip_bottom > lay.search.loc.y + lay.search.size.h,
                "{w}x{h}: strip under the search field"
            );
            let bottom_gap = h - (card.loc.y + card.size.h);
            assert!(
                bottom_gap as f32 >= h as f32 * DASH_STANDIN_RATIO,
                "{w}x{h}: no room left under the card"
            );
            assert!(
                (aspect(card) - w as f32 / h as f32).abs() < 0.01,
                "{w}x{h}: card aspect"
            );
            let lm = card.loc.x;
            let rm = w - (card.loc.x + card.size.w);
            assert!((lm - rm).abs() <= 1, "{w}x{h}: off-centre {lm} vs {rm}");
            assert!(
                lm as f32 >= WORKSPACE_MIN_SPACING,
                "{w}x{h}: no room for the peeks"
            );
            assert!(
                card.size.w < w * 9 / 10,
                "{w}x{h}: the card fills the screen"
            );
        }
    }

    /// The neighbours sit beside the current card at GNOME's spacing, at 0.94 of
    /// its size, partly on screen; workspaces further out are off it.
    #[test]
    fn neighbours_peek_beside_the_card() {
        let full = size(2560, 1440);
        let lay = picker(full, Chrome::default(), 4, 1);
        let card = lay.tile();
        let (left, right, far) = (lay.cards[0], lay.cards[2], lay.cards[3]);
        let ratio = right.size.w as f32 / card.size.w as f32;
        assert!(
            (ratio - WORKSPACE_INACTIVE_SCALE).abs() < 0.01,
            "inactive scale {ratio}"
        );
        assert_eq!(
            right.loc.y + right.size.h / 2,
            card.loc.y + card.size.h / 2,
            "same row"
        );
        let gap = right.loc.x - (card.loc.x + card.size.w);
        assert!(gap as f32 >= WORKSPACE_MIN_SPACING, "gap {gap}");
        assert!(left.loc.x + left.size.w < card.loc.x);
        assert!(
            right.loc.x < 2560 && left.loc.x + left.size.w > 0,
            "both peek in"
        );
        assert!(far.loc.x >= 2560, "the next one out is off screen");
    }

    /// With the strip on a side, the neighbours above and below keep their
    /// sizes and places but are cut by the screen edge only: they run up behind
    /// the search field and the top bar, and down behind the dash.
    #[test]
    fn vertical_neighbours_run_to_the_screen_edge() {
        for full in [size(1024, 768), size(1920, 1080), size(2560, 1440)] {
            let chrome = Chrome {
                top: 32,
                bottom: 64,
                strip: StripEdge::Left,
                ..Chrome::default()
            };
            let lay = picker(full, chrome, 3, 1);
            let screen = Rectangle::from_size(full);
            let card = lay.tile();
            let upper = lay.cards[0]
                .intersection(screen)
                .expect("the upper neighbour shows");
            let lower = lay.cards[2]
                .intersection(screen)
                .expect("the lower neighbour shows");
            assert_eq!(
                upper.loc.y, 0,
                "{full:?}: the upper neighbour reaches the top edge"
            );
            assert_eq!(
                lower.loc.y + lower.size.h,
                full.h,
                "{full:?}: the lower one reaches the bottom edge"
            );
            assert!(
                upper.overlaps(lay.search),
                "{full:?}: the upper neighbour runs behind the search field"
            );
            // The gaps to the current card are as before: equal above and below.
            let gap_above = card.loc.y - (upper.loc.y + upper.size.h);
            let gap_below = lower.loc.y - (card.loc.y + card.size.h);
            assert!(
                gap_above > 0 && (gap_above - gap_below).abs() <= 1,
                "{full:?}: {gap_above} vs {gap_below}"
            );
        }
    }

    /// The window picker with a side strip keeps the geometry it had while its
    /// neighbours were clipped to the box between the search field and the dash.
    #[test]
    fn vertical_picker_geometry_is_unchanged() {
        let lay = picker(
            size(1920, 1080),
            Chrome {
                top: 32,
                strip: StripEdge::Left,
                ..Chrome::default()
            },
            3,
            1,
        );
        let rect = |x, y, w, h| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
        assert_eq!(
            lay.search,
            rect(
                PINNED_SEARCH.0,
                PINNED_SEARCH.1,
                PINNED_SEARCH.2,
                PINNED_SEARCH.3
            )
        );
        let got: Vec<_> = lay
            .cards
            .iter()
            .map(|c| (c.loc.x, c.loc.y, c.size.w, c.size.h))
            .collect();
        assert_eq!(got, PINNED_CARDS);
    }

    /// A click on a neighbour card switches to it only where the card is the
    /// front-most thing drawn: never on the search field or in a bar's band.
    #[test]
    fn neighbour_clicks_skip_the_search_field_and_the_bars() {
        let full = size(1920, 1080);
        let chrome = Chrome {
            top: 32,
            bottom: 64,
            strip: StripEdge::Left,
            ..Chrome::default()
        };
        let lay = picker(full, chrome, 3, 1);
        let at = |x: i32, y: i32| {
            hit(
                full,
                (x as f64 + 0.5, y as f64 + 0.5).into(),
                3,
                1,
                chrome,
                chrome,
                true,
            )
        };
        let (upper, lower, s) = (lay.cards[0], lay.cards[2], lay.search);
        let mid_x = upper.loc.x + upper.size.w / 2;
        assert!(
            upper.contains((s.loc.x + s.size.w / 2, s.loc.y + s.size.h / 2)),
            "the card is behind the field"
        );
        assert_eq!(
            at(s.loc.x + s.size.w / 2, s.loc.y + s.size.h / 2),
            OverviewHit::Ignore,
            "the search field"
        );
        assert_eq!(
            at(s.loc.x + 1, s.loc.y + 1),
            OverviewHit::Ignore,
            "the search field's corner"
        );
        assert_ne!(at(mid_x, 10), OverviewHit::Thumb(0), "the top bar's band");
        assert_ne!(
            at(mid_x, full.h - 10),
            OverviewHit::Thumb(2),
            "the dash's band"
        );
        // Where nothing is in front of them the neighbours take the click.
        assert_eq!(
            at(mid_x, upper.loc.y + upper.size.h - 4),
            OverviewHit::Thumb(0),
            "between field and card"
        );
        let beside_field = upper.loc.x + 4;
        assert!(beside_field < s.loc.x, "the card is wider than the field");
        assert_eq!(
            at(beside_field, s.loc.y + 2),
            OverviewHit::Thumb(0),
            "beside the search field"
        );
        assert_eq!(
            at(beside_field, 40),
            OverviewHit::Thumb(0),
            "above the field, under the bar"
        );
        assert_eq!(
            at(mid_x, lower.loc.y + 4),
            OverviewHit::Thumb(2),
            "the lower sliver"
        );
        assert_eq!(
            at(mid_x, full.h - 64 - 2),
            OverviewHit::Thumb(2),
            "just above the dash"
        );
        // Only while the peeks count, as with a horizontal strip.
        let off = hit(
            full,
            (mid_x as f64, (lower.loc.y + 4) as f64).into(),
            3,
            1,
            chrome,
            chrome,
            false,
        );
        assert_ne!(off, OverviewHit::Thumb(2));
        // A horizontal strip's side neighbours are unchanged, and its search
        // field does nothing either, with or without the peeks.
        let top = Chrome {
            top: 32,
            bottom: 64,
            ..Chrome::default()
        };
        let lay = picker(full, top, 3, 1);
        let right = lay.cards[2];
        let p = (full.w - 2, right.loc.y + right.size.h / 2);
        assert_eq!(
            hit(full, (p.0 as f64, p.1 as f64).into(), 3, 1, top, top, true),
            OverviewHit::Thumb(2)
        );
        let s = lay.search;
        let mid = (
            (s.loc.x + s.size.w / 2) as f64,
            (s.loc.y + s.size.h / 2) as f64,
        );
        for peeks in [true, false] {
            assert_eq!(
                hit(full, mid.into(), 3, 1, top, top, peeks),
                OverviewHit::Ignore
            );
        }
    }

    /// A secondary screen lays the overview out with the primary's chrome but
    /// has no bars of its own: the neighbours drawn where the primary has its
    /// bars take clicks there, as drawn. The search field still does nothing.
    #[test]
    fn a_secondary_without_bars_keeps_its_neighbours_clickable() {
        let full = size(1920, 1080);
        let primary = Chrome {
            top: 32,
            bottom: 64,
            strip: StripEdge::Left,
            ..Chrome::default()
        };
        let no_bars = Chrome {
            strip: StripEdge::Left,
            ..Chrome::default()
        };
        let lay = picker(full, primary, 3, 1);
        let (upper, lower, s) = (lay.cards[0], lay.cards[2], lay.search);
        let mid_x = upper.loc.x + upper.size.w / 2;
        let on = |bands: Chrome, x: i32, y: i32| {
            hit(
                full,
                (x as f64 + 0.5, y as f64 + 0.5).into(),
                3,
                1,
                primary,
                bands,
                true,
            )
        };
        assert_eq!(
            on(no_bars, mid_x, 10),
            OverviewHit::Thumb(0),
            "where the primary's top bar would be"
        );
        assert_eq!(
            on(no_bars, mid_x, full.h - 10),
            OverviewHit::Thumb(2),
            "where its dash would be"
        );
        assert!(lower.contains((mid_x, full.h - 10)));
        assert_eq!(on(no_bars, s.loc.x + 2, s.loc.y + 2), OverviewHit::Ignore);
        // The primary itself keeps its bands out.
        assert_ne!(on(primary, mid_x, 10), OverviewHit::Thumb(0));
        assert_ne!(on(primary, mid_x, full.h - 10), OverviewHit::Thumb(2));
    }

    /// A vertical strip: the neighbours hang above and below, along the axis the
    /// switch slides on.
    #[test]
    fn vertical_neighbours_hang_above_and_below() {
        let full = size(1920, 1080);
        let lay = picker(full, Chrome::on(StripEdge::Left), 3, 1);
        let card = lay.tile();
        assert!(lay.cards[0].loc.y + lay.cards[0].size.h < card.loc.y);
        assert!(lay.cards[2].loc.y > card.loc.y + card.size.h);
        assert_eq!(
            lay.cards[2].loc.x + lay.cards[2].size.w / 2,
            card.loc.x + card.size.w / 2
        );
    }

    #[test]
    fn thumbs_hold_aspect_fit_and_dont_overlap_the_card() {
        let full = size(1920, 1080);
        let lay = picker(full, Chrome::default(), WORKSPACE_COUNT, 0);
        assert_eq!(lay.thumbs.len(), WORKSPACE_COUNT);
        for (i, th) in lay.thumbs.iter().enumerate() {
            assert!(
                (aspect(*th) - 1920.0 / 1080.0).abs() < 0.03,
                "thumb {i} aspect broken"
            );
            assert!(th.loc.x >= 0 && th.loc.x + th.size.w <= 1920);
            assert!(
                th.loc.y + th.size.h <= lay.tile().loc.y,
                "thumb {i} overlaps the card"
            );
            if i > 0 {
                let prev = lay.thumbs[i - 1];
                assert!(prev.loc.x + prev.size.w < th.loc.x, "thumbs {i} overlap");
            }
        }
    }

    /// The desktop is the current card at full size, the strip waits off screen,
    /// and the picker's card shrinks from there.
    #[test]
    fn the_zoom_starts_from_the_full_screen() {
        let full = size(1920, 1080);
        let start = layout(full, Chrome::default(), WORKSPACE_COUNT, 0, settled(HIDDEN));
        assert_eq!(start.tile(), Rectangle::from_size(full));
        assert_eq!(start.visible, 0.0);
        for th in &start.thumbs {
            assert!(
                th.loc.y + th.size.h <= 0,
                "the strip waits above the screen"
            );
        }
        let half = layout(full, Chrome::default(), WORKSPACE_COUNT, 0, [0.5, 0.5, 0.0]).tile();
        let end = picker(full, Chrome::default(), WORKSPACE_COUNT, 0).tile();
        assert!(half.size.w < full.w && half.size.w > end.size.w);
    }

    /// The app grid's row: under the search field, 15% of the work area tall, every
    /// card in it, none overlapping, the group centred; the grid's icons start
    /// below it.
    #[test]
    fn the_app_grid_row_sits_under_the_search() {
        for (w, h, n) in [
            (1920, 1080, 2),
            (2560, 1440, 4),
            (1366, 768, 9),
            (3440, 1440, 3),
        ] {
            let full = size(w, h);
            let chrome = Chrome {
                top: 32,
                left: 64,
                ..Chrome::default()
            };
            let lay = grid(full, chrome, n, 0);
            assert_eq!(lay.cards.len(), n);
            let row_h = ((h - 32) as f32 * SMALL_WORKSPACE_RATIO).round() as i32;
            assert!((lay.row.size.h - row_h).abs() <= 1);
            assert!(
                lay.row.loc.y > lay.search.loc.y + lay.search.size.h,
                "{w}x{h}: row over the search"
            );
            assert!(
                lay.body_top > lay.row.loc.y + lay.row.size.h,
                "{w}x{h}: icons over the row"
            );
            for (i, c) in lay.cards.iter().enumerate() {
                assert!(
                    inside(*c, lay.row),
                    "{w}x{h} n={n}: card {i} {c:?} outside the row {:?}",
                    lay.row
                );
                assert!(c.loc.x >= 64, "{w}x{h}: card {i} under the side bar");
                if i > 0 {
                    assert!(
                        lay.cards[i - 1].loc.x + lay.cards[i - 1].size.w < c.loc.x,
                        "cards {i} overlap"
                    );
                }
            }
            let first = lay.cards[0];
            let last = lay.cards[n - 1];
            // Centred as a group: the middle between the outer cards' centres is
            // the screen's, like the search field's, as long as the row fits
            // beside the bar (the inactive ones shrink about their own centres).
            let mid = (first.loc.x + first.size.w / 2 + last.loc.x + last.size.w / 2) / 2;
            let fits = first.loc.x > 64 + WORKSPACE_MIN_SPACING as i32 + 2;
            assert!(
                !fits || (mid - w / 2).abs() <= 2,
                "{w}x{h} n={n}: row off-centre {mid}"
            );
            assert_eq!(lay.spread, 0.0, "windows sit where they are in the row");
            assert_eq!(lay.grid_alpha, 1.0);
            assert_eq!(lay.grid_shift, 0);
        }
    }

    /// GNOME's thumbnails in the app grid: invisible, half size, moved up by half
    /// the strip's height.
    #[test]
    fn the_strip_fades_shrinks_and_rises_into_the_grid() {
        let full = size(1920, 1080);
        let p = picker(full, Chrome::default(), 3, 0);
        let g = grid(full, Chrome::default(), 3, 0);
        assert_eq!(g.strip_alpha, 0.0);
        assert_eq!(p.strip_alpha, 1.0);
        for (a, b) in p.thumbs.iter().zip(&g.thumbs) {
            assert!((b.size.w * 2 - a.size.w).abs() <= 2, "half width");
            assert!(b.loc.y + b.size.h / 2 < a.loc.y + a.size.h / 2, "moved up");
        }
        // Halfway, the strip is half faded and the grid half in, sliding up.
        let mid = layout(full, Chrome::default(), 3, 0, [0.0, 0.5, 0.5]);
        assert!((mid.strip_alpha - 0.5).abs() < 1e-6 && (mid.grid_alpha - 0.5).abs() < 1e-6);
        assert!(mid.grid_shift > 0 && mid.grid_shift < 1080);
        let away = picker(full, Chrome::default(), 3, 0);
        assert_eq!(
            away.grid_shift,
            1080 - away.body_top,
            "the grid waits below the screen"
        );
    }

    /// Poses blend linearly: halfway between two stages every card is halfway.
    #[test]
    fn the_blend_is_halfway_at_half() {
        let full = size(2560, 1440);
        let p = picker(full, Chrome::default(), 3, 1);
        let g = grid(full, Chrome::default(), 3, 1);
        let mid = layout(full, Chrome::default(), 3, 1, [0.0, 0.5, 0.5]);
        for i in 0..3 {
            let (a, b, m) = (p.cards[i], g.cards[i], mid.cards[i]);
            assert!(((a.loc.x + b.loc.x) / 2 - m.loc.x).abs() <= 1, "card {i} x");
            assert!(
                ((a.size.w + b.size.w) / 2 - m.size.w).abs() <= 1,
                "card {i} w"
            );
        }
    }

    /// Side insets (an exclusive left bar) move the cards and the strip over
    /// instead of letting them sit under the bar, on every strip orientation.
    #[test]
    fn side_insets_keep_the_scene_clear_of_side_bars() {
        let full = size(1920, 1080);
        for edge in [StripEdge::Top, StripEdge::Left, StripEdge::Right] {
            let chrome = Chrome {
                left: 64,
                right: 0,
                top: 0,
                bottom: 0,
                strip: edge,
            };
            let lay = picker(full, chrome, WORKSPACE_COUNT, 0);
            assert!(lay.tile().loc.x >= 64, "{edge:?}: card under the left bar");
            for th in &lay.thumbs {
                assert!(th.loc.x >= 64, "{edge:?}: thumb under the left bar");
            }
        }
    }

    /// A dock on one side moves nothing while there is room: the strip and the
    /// card stay under the search field (report).
    #[test]
    fn a_side_dock_leaves_the_row_in_the_middle() {
        let full = size(1920, 1080);
        let dock = Chrome {
            left: 64,
            top: 40,
            ..Chrome::default()
        };
        for n in 1..5 {
            let lay = picker(full, dock, n, 0);
            let (a, b) = (lay.thumbs[0], lay.thumbs[n - 1]);
            assert!((a.loc.x + b.loc.x + b.size.w - 1920).abs() <= 2, "{n}");
            let card = lay.tile();
            assert!((2 * card.loc.x + card.size.w - 1920).abs() <= 2, "{n}");
        }
        // A full row gives way to the dock.
        let lay = picker(full, dock, 30, 0);
        assert!(lay.thumbs[0].loc.x >= 64);
        assert!(lay.thumbs[29].loc.x + lay.thumbs[29].size.w <= 1920);
    }

    /// The picture of an AI workspace takes the click, and only while the strip
    /// is on screen.
    #[test]
    fn a_click_on_an_ai_workspace_finds_it() {
        let full = size(1920, 1080);
        let mut lay = picker(full, Chrome::default(), 2, 0);
        lay.agents =
            crate::agent_row::place(&lay.thumbs, false, THUMB_GAP, MARGIN, [(1920, 1080); 2]);
        let hit = |lay: &OverviewLayout, r: Rectangle<i32, Logical>| {
            let p = (r.loc.x as f64 + 3.0, r.loc.y as f64 + 3.0);
            hit_layout(full, p.into(), lay, Chrome::default(), true)
        };
        assert_eq!(hit(&lay, lay.agents[1]), OverviewHit::Agent(1));
        assert_eq!(hit(&lay, lay.thumbs[0]), OverviewHit::Thumb(0));
        lay.strip_alpha = 0.0;
        assert_eq!(hit(&lay, lay.agents[1]), OverviewHit::Backdrop);
    }

    /// A vertical strip: a column of thumbnails beside the card, keeping the
    /// screen's aspect, never overlapping, sliding in from its own edge.
    #[test]
    fn vertical_strip_is_a_column_beside_the_card() {
        let full = size(1920, 1080);
        for edge in [StripEdge::Left, StripEdge::Right] {
            let lay = picker(full, Chrome::on(edge), WORKSPACE_COUNT, 0);
            assert_eq!(lay.thumbs.len(), WORKSPACE_COUNT);
            let card = lay.tile();
            for (i, th) in lay.thumbs.iter().enumerate() {
                assert!(
                    (aspect(*th) - 1920.0 / 1080.0).abs() < 0.05,
                    "{edge:?} thumb {i} aspect broken"
                );
                assert!(inside(*th, Rectangle::from_size(full)));
                match edge {
                    StripEdge::Left => assert!(
                        th.loc.x + th.size.w <= card.loc.x,
                        "{edge:?} thumb {i} overlaps"
                    ),
                    _ => assert!(
                        th.loc.x >= card.loc.x + card.size.w,
                        "{edge:?} thumb {i} overlaps"
                    ),
                }
                if i > 0 {
                    let prev = lay.thumbs[i - 1];
                    assert_eq!(prev.loc.x, th.loc.x, "{edge:?} column drifts");
                    assert!(
                        prev.loc.y + prev.size.h < th.loc.y,
                        "{edge:?} thumbs {i} overlap"
                    );
                }
            }
            assert!((aspect(card) - 1920.0 / 1080.0).abs() < 0.01);
            let start = layout(full, Chrome::on(edge), WORKSPACE_COUNT, 0, settled(HIDDEN));
            for th in &start.thumbs {
                match edge {
                    StripEdge::Left => assert!(th.loc.x + th.size.w <= 0),
                    _ => assert!(th.loc.x >= 1920),
                }
            }
        }
    }

    /// The motion eases from the picture on screen: reversing half way turns
    /// around from where it is (no jump), and finishes faster than a full change.
    #[test]
    fn a_stage_change_reverses_from_the_current_picture() {
        let ms = Duration::from_millis;
        let mut a = StageAnim::settled(WINDOW_PICKER);
        a.retarget(APP_GRID, ms(1000), true, ANIM, crate::easing::Curve::Smooth);
        assert!(a.running(ms(1100)));
        let mid = a.weights(ms(1100));
        assert!(mid[APP_GRID] > 0.0 && mid[APP_GRID] < 1.0);
        a.retarget(
            WINDOW_PICKER,
            ms(1100),
            true,
            ANIM,
            crate::easing::Curve::Smooth,
        );
        let after = a.weights(ms(1100));
        for i in 0..3 {
            assert!(
                (after[i] - mid[i]).abs() < 1e-6,
                "reversal jumped: {mid:?} -> {after:?}"
            );
        }
        assert!(a.running(ms(1101)));
        assert!(
            !a.running(ms(1100) + ANIM),
            "the way back is shorter than a full change"
        );
        let left = a.remaining(ms(1100));
        assert!(
            left > Duration::ZERO && left < ANIM,
            "the pointer handoff waits only this long: {left:?}"
        );
        assert_eq!(a.remaining(ms(1100) + ANIM), Duration::ZERO);
        assert_eq!(a.weights(ms(1100) + ANIM), settled(WINDOW_PICKER));
        // Weights always sum to one.
        let w = a.weights(ms(1150));
        assert!((w.iter().sum::<f32>() - 1.0).abs() < 1e-5);
    }

    /// The desktop goes to the app grid directly: half way, the picker has no
    /// share of the picture, so the card moves on the straight line between the
    /// full screen and its place in the row.
    #[test]
    fn the_desktop_goes_to_the_app_grid_directly() {
        let ms = Duration::from_millis;
        let mut a = StageAnim::settled(HIDDEN);
        a.retarget(APP_GRID, ms(0), true, ANIM, crate::easing::Curve::Smooth);
        let w = a.weights(ms(100));
        assert_eq!(w[WINDOW_PICKER], 0.0);
        assert!(w[HIDDEN] > 0.0 && w[APP_GRID] > 0.0);
        assert!(w[APP_GRID] > 100.0 / 250.0, "ease-out runs ahead early");
        assert_eq!(a.weights(ANIM), settled(APP_GRID));
    }

    /// A touchpad swipe holds the picture: no frames are owed while held, and a
    /// release or a retarget animates on from exactly the held weights.
    #[test]
    fn a_held_stage_releases_from_the_held_picture() {
        let ms = Duration::from_millis;
        let mut a = StageAnim::settled(WINDOW_PICKER);
        let w = crate::gesture::stage_weights(0.4);
        a.hold(w);
        assert!(a.held());
        assert_eq!(a.target(), WINDOW_PICKER);
        assert_eq!(a.weights(ms(9000)), w);
        assert!(!a.running(ms(9000)), "a held picture owes no frames");
        a.release(ms(100), ms(150));
        assert!(!a.held());
        assert_eq!(a.weights(ms(100)), w);
        assert!(a.running(ms(200)));
        assert_eq!(a.weights(ms(250)), settled(WINDOW_PICKER));
        // A retarget (Esc while held) also continues from the held weights.
        let mut b = StageAnim::settled(WINDOW_PICKER);
        b.hold(w);
        b.retarget(HIDDEN, ms(10), true, ANIM, crate::easing::Curve::Smooth);
        assert!(!b.held());
        assert_eq!(b.weights(ms(10)), w);
        assert_eq!(b.weights(ms(10) + ANIM), settled(HIDDEN));
        // A zero-length release jumps.
        let mut c = StageAnim::settled(APP_GRID);
        c.hold(crate::gesture::stage_weights(1.5));
        c.release(ms(0), Duration::ZERO);
        assert_eq!(c.weights(ms(0)), settled(APP_GRID));
    }

    /// Reduced animations (and `animate: false`) jump, and need no frames.
    #[test]
    fn reduced_animations_jump() {
        let mut a = StageAnim::settled(HIDDEN);
        a.retarget(
            APP_GRID,
            Duration::from_millis(5),
            false,
            ANIM,
            crate::easing::Curve::Smooth,
        );
        assert_eq!(a.weights(Duration::from_millis(5)), settled(APP_GRID));
        assert!(!a.running(Duration::from_millis(5)));
        assert_eq!(a.target(), APP_GRID);
        let mut b = StageAnim::settled(WINDOW_PICKER);
        b.retarget(
            HIDDEN,
            Duration::from_millis(5),
            true,
            Duration::ZERO,
            crate::easing::Curve::Smooth,
        );
        assert_eq!(b.weights(Duration::from_millis(5)), settled(HIDDEN));
    }

    #[test]
    fn ease_out_quad_matches_clutter() {
        assert_eq!(ease_out_quad(0.0), 0.0);
        assert_eq!(ease_out_quad(1.0), 1.0);
        assert!((ease_out_quad(0.5) - 0.75).abs() < 1e-6);
        assert_eq!(ease_out_quad(2.0), 1.0);
    }

    /// Screens without the app grid client keep the picker in stage 2.
    #[test]
    fn other_screens_stay_in_the_picker() {
        assert_eq!(without_grid([0.2, 0.3, 0.5]), [0.2, 0.8, 0.0]);
        assert_eq!(without_grid(settled(HIDDEN)), settled(HIDDEN));
    }

    /// The drawn app grid row is served only for the inputs it was drawn with.
    #[test]
    fn a_drawn_row_goes_stale_with_its_inputs() {
        let chrome = Chrome {
            top: 32,
            ..Chrome::default()
        };
        let row = DrawnRow {
            output: "DP-1".into(),
            size: size(1024, 768),
            chrome,
            count: 3,
            active: 1,
            cards: Vec::new(),
        };
        assert!(row.is_for("DP-1", size(1024, 768), chrome, 3, 1));
        assert!(
            !row.is_for("DP-1", size(1280, 800), chrome, 3, 1),
            "a new mode"
        );
        assert!(
            !row.is_for("DP-1", size(1024, 768), Chrome { left: 64, ..chrome }, 3, 1),
            "a new bar inset"
        );
        assert!(
            !row.is_for("DP-1", size(1024, 768), chrome, 4, 1),
            "a new workspace"
        );
        assert!(
            !row.is_for("DP-1", size(1024, 768), chrome, 3, 0),
            "another current workspace"
        );
        assert!(
            !row.is_for("HDMI-A-1", size(1024, 768), chrome, 3, 1),
            "another screen"
        );
    }

    /// Corner radius: GNOME's 30 px scaled with the card, at least 8 px, none on the desktop.
    #[test]
    fn card_radius_scales_with_the_card() {
        let full = size(2560, 1440);
        let p = picker(full, Chrome::default(), 3, 1);
        let r = p.radius(p.tile(), full);
        assert!(r > 8 && r < 30, "picker radius {r}");
        let g = grid(full, Chrome::default(), 3, 1);
        assert_eq!(g.radius(g.tile(), full), 8, "small cards keep 8 px");
        let h = layout(full, Chrome::default(), 3, 1, settled(HIDDEN));
        assert_eq!(h.radius(h.tile(), full), 0, "square on the desktop");
    }

    /// A side bar spans the height or floats free of top and bottom; a bar in a
    /// corner is a horizontal bar there.
    #[test]
    fn side_bars_are_told_from_corner_bars_by_anchor() {
        use smithay::wayland::shell::wlr_layer::Anchor;
        assert_eq!(side_of_anchor(Anchor::LEFT), Some(BarSide::Left));
        assert_eq!(
            side_of_anchor(Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM),
            Some(BarSide::Left)
        );
        assert_eq!(
            side_of_anchor(Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM),
            Some(BarSide::Right)
        );
        assert_eq!(
            side_of_anchor(Anchor::TOP | Anchor::LEFT),
            None,
            "a top-left corner bar"
        );
        assert_eq!(
            side_of_anchor(Anchor::BOTTOM | Anchor::RIGHT),
            None,
            "a bottom-right corner bar"
        );
        assert_eq!(
            side_of_anchor(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT),
            None,
            "a top bar"
        );
        assert_eq!(side_of_anchor(Anchor::all()), None, "a free bar");
        assert_eq!(side_of_anchor(Anchor::empty()), None);
    }

    /// `auto` follows the bar; an explicit edge is taken as is.
    #[test]
    fn strip_edge_follows_the_bar_unless_configured() {
        assert_eq!(resolve_strip_edge(None, false, false), StripEdge::Top);
        assert_eq!(resolve_strip_edge(None, true, false), StripEdge::Left);
        assert_eq!(resolve_strip_edge(None, false, true), StripEdge::Right);
        assert_eq!(resolve_strip_edge(None, true, true), StripEdge::Left);
        assert_eq!(
            resolve_strip_edge(Some(StripEdge::Top), true, true),
            StripEdge::Top
        );
        assert_eq!(
            resolve_strip_edge(Some(StripEdge::Right), true, false),
            StripEdge::Right
        );
        assert_eq!(StripEdge::from_config("auto"), None);
        assert_eq!(StripEdge::from_config("bottom"), None);
        assert_eq!(StripEdge::from_config("left"), Some(StripEdge::Left));
    }

    #[test]
    fn spread_cells_fit_never_overlap_never_upscale() {
        let avail = Rectangle::<i32, Logical>::new((24, 180).into(), (1872, 876).into());
        for n in [1usize, 2, 3, 5, 8, 12] {
            let sizes: Vec<Size<i32, Logical>> = (0..n)
                .map(|i| ((400 + 90 * (i as i32 % 4)), (300 + 60 * (i as i32 % 3))).into())
                .collect();
            let rects = spread_rects(avail, &sizes);
            assert_eq!(rects.len(), n);
            for (i, r) in rects.iter().enumerate() {
                // inside the available area
                assert!(
                    r.loc.x >= avail.loc.x && r.loc.y >= avail.loc.y,
                    "n={n} i={i} out left/top"
                );
                assert!(
                    r.loc.x + r.size.w <= avail.loc.x + avail.size.w,
                    "n={n} i={i} out right"
                );
                assert!(
                    r.loc.y + r.size.h <= avail.loc.y + avail.size.h,
                    "n={n} i={i} out bottom"
                );
                // aspect preserved (uniform scale, ±rounding) and never upscaled
                let sx = r.size.w as f64 / sizes[i].w as f64;
                let sy = r.size.h as f64 / sizes[i].h as f64;
                assert!(
                    (sx - sy).abs() < 0.02,
                    "n={n} i={i} non-uniform {sx} vs {sy}"
                );
                assert!(sx <= 1.001, "n={n} i={i} upscaled");
                // no overlap with any earlier cell
                for (j, o) in rects.iter().enumerate().take(i) {
                    let disjoint = r.loc.x + r.size.w <= o.loc.x
                        || o.loc.x + o.size.w <= r.loc.x
                        || r.loc.y + r.size.h <= o.loc.y
                        || o.loc.y + o.size.h <= r.loc.y;
                    assert!(disjoint, "n={n}: {i} overlaps {j}");
                }
            }
        }
    }

    #[test]
    fn spread_handles_empty_and_degenerate() {
        assert!(spread_rects(Rectangle::new((0, 0).into(), (1920, 1080).into()), &[]).is_empty());
        let sizes: Vec<Size<i32, Logical>> = vec![(400, 300).into()];
        assert!(spread_rects(Rectangle::new((0, 0).into(), (0, 0).into()), &sizes).is_empty());
        // A pathological (tiny) area still keeps every cell inside it.
        for dims in [(1, 1), (5, 40), (60, 3)] {
            let avail = Rectangle::<i32, Logical>::new((7, 9).into(), dims.into());
            let many: Vec<Size<i32, Logical>> = (0..5).map(|_| (400, 300).into()).collect();
            for r in spread_rects(avail, &many) {
                assert!(r.loc.x >= avail.loc.x && r.loc.y >= avail.loc.y, "{dims:?}");
                assert!(r.loc.x + r.size.w <= avail.loc.x + avail.size.w, "{dims:?}");
                assert!(r.loc.y + r.size.h <= avail.loc.y + avail.size.h, "{dims:?}");
            }
        }
    }

    #[test]
    fn hit_maps_thumbs_peeks_tile_backdrop() {
        let full = size(1920, 1080);
        let lay = picker(full, Chrome::default(), WORKSPACE_COUNT, 0);
        for (i, th) in lay.thumbs.iter().enumerate() {
            let c = (
                (th.loc.x + th.size.w / 2) as f64,
                (th.loc.y + th.size.h / 2) as f64,
            );
            assert_eq!(
                hit(
                    full,
                    c.into(),
                    WORKSPACE_COUNT,
                    0,
                    Chrome::default(),
                    Chrome::default(),
                    true
                ),
                OverviewHit::Thumb(i)
            );
        }
        let t = lay.tile();
        let tc = (
            (t.loc.x + t.size.w / 2) as f64,
            (t.loc.y + t.size.h / 2) as f64,
        );
        assert_eq!(
            hit(
                full,
                tc.into(),
                WORKSPACE_COUNT,
                0,
                Chrome::default(),
                Chrome::default(),
                true
            ),
            OverviewHit::Tile
        );
        assert_eq!(
            hit(
                full,
                (1.0, 1078.0).into(),
                WORKSPACE_COUNT,
                0,
                Chrome::default(),
                Chrome::default(),
                true
            ),
            OverviewHit::Backdrop
        );
        // The right neighbour's visible sliver switches to it, but only while peeks count.
        let peek = (1915.0, (t.loc.y + t.size.h / 2) as f64);
        assert_eq!(
            hit(
                full,
                peek.into(),
                WORKSPACE_COUNT,
                0,
                Chrome::default(),
                Chrome::default(),
                true
            ),
            OverviewHit::Thumb(1)
        );
        assert_eq!(
            hit(
                full,
                peek.into(),
                WORKSPACE_COUNT,
                0,
                Chrome::default(),
                Chrome::default(),
                false
            ),
            OverviewHit::Backdrop
        );
    }

    #[test]
    fn degenerate_output_never_panics() {
        // (Smithay's Size asserts non-negative at construction, so negative axes can't
        // reach layout(); zero-size is the real mid-resize hazard.)
        for full in [
            size(0, 0),
            size(100, 0),
            size(0, 100),
            size(1, 1),
            size(30, 30),
        ] {
            for w in [
                settled(HIDDEN),
                settled(WINDOW_PICKER),
                settled(APP_GRID),
                [0.3, 0.3, 0.4],
            ] {
                let lay = layout(full, Chrome::default(), WORKSPACE_COUNT, 2, w);
                assert_eq!(lay.thumbs.len(), WORKSPACE_COUNT);
                assert_eq!(lay.cards.len(), WORKSPACE_COUNT);
                for c in &lay.cards {
                    assert!(c.size.w >= 1 && c.size.h >= 1);
                }
                let _ = lay.radius(lay.tile(), full);
            }
            let _ = hit(
                full,
                (0.0, 0.0).into(),
                WORKSPACE_COUNT,
                0,
                Chrome::default(),
                Chrome::default(),
                true,
            );
            // An active index past the end (a workspace just collapsed) is clamped.
            let _ = layout(full, Chrome::default(), 2, 9, settled(WINDOW_PICKER));
        }
    }

    #[test]
    fn wrap_sel_cycles_and_clamps() {
        // forward wraps past the end, back wraps past the start
        assert_eq!(wrap_sel(0, 1, 3), 1);
        assert_eq!(wrap_sel(2, 1, 3), 0);
        assert_eq!(wrap_sel(0, -1, 3), 2);
        // a single match: any move stays put
        assert_eq!(wrap_sel(0, 1, 1), 0);
        assert_eq!(wrap_sel(0, -1, 1), 0);
        // a stale selection past the (shrunk) match set is clamped in first
        assert_eq!(wrap_sel(9, 0, 3), 2);
        assert_eq!(wrap_sel(9, 1, 3), 0);
    }

    #[test]
    fn unmap_point_inverts_the_miniature_mapping() {
        let full = size(1920, 1080);
        let lay = picker(full, Chrome::default(), WORKSPACE_COUNT, 0);
        let t = lay.tile();
        // The centre of the card unmaps to the centre of the scene.
        let c = (
            t.loc.x as f64 + t.size.w as f64 / 2.0,
            t.loc.y as f64 + t.size.h as f64 / 2.0,
        );
        let sp = unmap_point(t, full, c.into()).unwrap();
        assert!((sp.x - 960.0).abs() < 4.0, "x {}", sp.x);
        assert!((sp.y - 540.0).abs() < 4.0, "y {}", sp.y);
        // A thumbnail corner unmaps near the scene origin.
        let th = lay.thumbs[0];
        let sp0 = unmap_point(
            th,
            full,
            ((th.loc.x + 1) as f64, (th.loc.y + 1) as f64).into(),
        )
        .unwrap();
        assert!(sp0.x >= 0.0 && sp0.x < 40.0 && sp0.y >= 0.0 && sp0.y < 40.0);
        // Outside → None; degenerate → None.
        assert!(unmap_point(t, full, (1.0, 1.0).into()).is_none());
        assert!(unmap_point(Rectangle::default(), full, (0.0, 0.0).into()).is_none());
    }

    #[test]
    fn window_icons_and_labels_stay_inside_card_and_never_overlap() {
        let disjoint = |a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>| {
            a.loc.x + a.size.w <= b.loc.x
                || b.loc.x + b.size.w <= a.loc.x
                || a.loc.y + a.size.h <= b.loc.y
                || b.loc.y + b.size.h <= a.loc.y
        };
        for (aw, ah) in [
            (800, 600),
            (1366, 768),
            (1920, 1080),
            (2560, 1440),
            (3440, 1440),
            (1080, 1920),
        ] {
            let avail = Rectangle::<i32, Logical>::new((20, 30).into(), (aw, ah).into());
            for n in 1..=25usize {
                let sizes: Vec<Size<i32, Logical>> = (0..n)
                    .map(|i| {
                        let w = 900 + (i as i32 % 3) * 320;
                        let h = 600 + (i as i32 % 4) * 140;
                        (w, h).into()
                    })
                    .collect();
                let cells = spread_cells(avail, &sizes);
                assert_eq!(cells.len(), n);
                let items: Vec<_> = cells
                    .iter()
                    .map(|c| {
                        let icon = c.has_chrome.then(|| window_icon_rect(c.preview)).flatten();
                        let pill_w = c.preview.size.w.min(WIN_LABEL_MAX_W);
                        let label = c
                            .has_chrome
                            .then(|| window_label_rect(c.preview, pill_w))
                            .flatten();
                        let close = close_button_rect(c.preview);
                        (c.preview, icon, label, close, c.has_chrome)
                    })
                    .collect();

                for (i, &(prev, icon, label, _, has_chrome)) in items.iter().enumerate() {
                    if has_chrome {
                        let ir = icon.expect("icon rect exists when has_chrome is true");
                        let lr = label.expect("label rect exists when has_chrome is true");
                        assert!(
                            inside(ir, avail),
                            "{aw}x{ah} n={n} i={i}: icon outside card"
                        );
                        assert!(
                            inside(lr, avail),
                            "{aw}x{ah} n={n} i={i}: label outside card"
                        );
                        assert!(
                            ir.loc.y + ir.size.h <= lr.loc.y,
                            "{aw}x{ah} n={n} i={i}: icon overlaps label"
                        );
                        // Icon straddles the preview's bottom edge.
                        assert!(ir.loc.y < prev.loc.y + prev.size.h);
                        assert!(ir.loc.y + ir.size.h > prev.loc.y + prev.size.h);
                    }
                    for (j, &(oprev, oicon, olabel, oclose, _)) in items.iter().enumerate() {
                        if i == j {
                            continue;
                        }
                        if let Some(ir) = icon {
                            assert!(
                                disjoint(ir, oprev),
                                "{aw}x{ah} n={n}: icon {i} hits preview {j}"
                            );
                            if let Some(oi) = oicon {
                                assert!(
                                    disjoint(ir, oi),
                                    "{aw}x{ah} n={n}: icon {i} hits icon {j}"
                                );
                            }
                            if let Some(ol) = olabel {
                                assert!(
                                    disjoint(ir, ol),
                                    "{aw}x{ah} n={n}: icon {i} hits label {j}"
                                );
                            }
                            if let Some(oc) = oclose {
                                assert!(
                                    disjoint(ir, oc),
                                    "{aw}x{ah} n={n}: icon {i} hits close {j}"
                                );
                            }
                        }
                        if let Some(lr) = label {
                            assert!(
                                disjoint(lr, oprev),
                                "{aw}x{ah} n={n}: label {i} hits preview {j}"
                            );
                            if let Some(ol) = olabel {
                                assert!(
                                    disjoint(lr, ol),
                                    "{aw}x{ah} n={n}: label {i} hits label {j}"
                                );
                            }
                            if let Some(oc) = oclose {
                                assert!(
                                    disjoint(lr, oc),
                                    "{aw}x{ah} n={n}: label {i} hits close {j}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn window_display_label_falls_back_from_title_to_desktop_name_to_app_id() {
        assert_eq!(
            window_display_label("Downloads", Some("Files"), "org.gnome.Nautilus").as_deref(),
            Some("Downloads")
        );
        assert_eq!(
            window_display_label("  \n\t ", Some("Files"), "org.gnome.Nautilus").as_deref(),
            Some("Files")
        );
        assert_eq!(
            window_display_label("", None, "org.gnome.Nautilus.desktop").as_deref(),
            Some("org.gnome.Nautilus")
        );
        assert_eq!(window_display_label("", None, ""), None);
        assert_eq!(
            window_display_label("Line1\n\tLine2\u{0}End", None, "app").as_deref(),
            Some("Line1 Line2 End")
        );
        let huge = "a".repeat(MAX_WIN_LABEL_CHARS + 500);
        let sanitized = window_display_label(&huge, None, "app").unwrap();
        assert_eq!(sanitized.chars().count(), MAX_WIN_LABEL_CHARS);
    }

    #[test]
    fn window_chrome_hit_covers_preview_icon_and_pill() {
        let dest = Rectangle::<i32, Logical>::new((100, 100).into(), (300, 200).into());
        let icon = window_icon_rect(dest).unwrap();
        let pill = window_label_rect(dest, 120).unwrap();
        let screen = Rectangle::from_size(size(1920, 1080));
        // Overhanging bottom half of app icon.
        let icon_bottom = Point::<i32, Logical>::from((
            icon.loc.x + icon.size.w / 2,
            dest.loc.y + dest.size.h + WIN_ICON_OVERHANG - 1,
        ));
        assert!(!dest.contains(icon_bottom));
        assert!(window_decoration_contains(
            screen,
            dest,
            true,
            Some(120),
            icon_bottom
        ));
        // Inside rounded name pill.
        let pill_mid = Point::<i32, Logical>::from((
            pill.loc.x + pill.size.w / 2,
            pill.loc.y + pill.size.h / 2,
        ));
        assert!(window_decoration_contains(
            screen,
            dest,
            true,
            Some(120),
            pill_mid
        ));
        // Empty margin beside the pill does not hit.
        let beside_pill = Point::<i32, Logical>::from((dest.loc.x + 2, pill_mid.y));
        assert!(!window_decoration_contains(
            screen,
            dest,
            true,
            Some(120),
            beside_pill
        ));
        // A card that ends at the preview shows and takes neither.
        assert!(!window_decoration_contains(
            dest,
            dest,
            true,
            Some(120),
            icon_bottom
        ));
        assert!(!window_decoration_contains(
            dest,
            dest,
            true,
            Some(120),
            pill_mid
        ));
        // When has_chrome is false, points below preview do not hit.
        assert!(!window_decoration_contains(
            screen,
            dest,
            false,
            Some(120),
            icon_bottom
        ));
        assert!(!window_decoration_contains(
            screen,
            dest,
            false,
            Some(120),
            pill_mid
        ));
    }

    #[test]
    fn thumb_ids_win_keys_stay_distinct_and_stable() {
        let mut ids = ThumbIds::default();
        let shared_icon = Id::new();
        let a1 = ids.id_for_win(WIN_TAG_ICON, 10, &shared_icon);
        let b1 = ids.id_for_win(WIN_TAG_ICON, 20, &shared_icon);
        assert_ne!(
            a1, b1,
            "two windows sharing one icon buffer get distinct ids"
        );
        ids.end_frame_keeping(false);

        let a2 = ids.id_for_win(WIN_TAG_ICON, 10, &shared_icon);
        let b2 = ids.id_for_win(WIN_TAG_ICON, 20, &shared_icon);
        assert_eq!(a1, a2, "window 10 keeps a stable id");
        assert_eq!(b1, b2, "window 20 keeps a stable id");
        ids.end_frame_keeping(true);

        // Window 20 leaves; its id is pruned while window 10 keeps its own.
        let a3 = ids.id_for_win(WIN_TAG_ICON, 10, &shared_icon);
        assert_eq!(a1, a3);
        ids.end_frame_keeping(false);
        let b3 = ids.id_for_win(WIN_TAG_ICON, 20, &shared_icon);
        assert_ne!(b1, b3, "pruned window gets a fresh id if it returns");
    }

    #[test]
    fn spread_prefers_columns_that_keep_icons_and_labels_visible() {
        // 17 windows at 1280x720 inside a 1203x677 card: 4 columns leaves no
        // vertical room for the footer while 5 columns fits all 17 with chrome.
        let avail = Rectangle::<i32, Logical>::new((0, 0).into(), (1203, 677).into());
        let sizes = vec![size(1280, 720); 17];
        let cells = spread_cells(avail, &sizes);
        assert_eq!(cells.len(), 17);
        assert!(
            cells.iter().all(|c| c.has_chrome),
            "5-column layout fits icons and labels for all 17 windows"
        );
    }

    #[test]
    fn window_chrome_alpha_matches_visibility_gate() {
        assert!(window_chrome_alpha([0.6, 0.4, 0.0]).is_none());
        assert!(window_chrome_alpha([0.5, 0.5, 0.0]).is_none());
        let mid = window_chrome_alpha([0.25, 0.75, 0.0]).expect("visible above 0.5");
        assert!((mid - 0.5).abs() < 0.01);
        assert_eq!(window_chrome_alpha(settled(WINDOW_PICKER)), Some(1.0));
    }

    #[test]
    fn overview_icon_admission_is_capped_globally_across_outputs() {
        let mut admitted = std::collections::HashSet::new();
        // Simulate three outputs with 43 distinct apps each (129 total).
        let mut accepted = 0usize;
        for out_idx in 0..3 {
            for app_idx in 0..43 {
                let k = crate::iconload::IconKey::for_app_id(
                    &format!("org.example.o{out_idx}.a{app_idx}"),
                    WIN_ICON as u16,
                    1.0,
                );
                if admit_overview_icon(&mut admitted, &k) {
                    accepted += 1;
                }
            }
        }
        assert_eq!(accepted, MAX_OVERVIEW_WINDOW_ICONS);
        assert_eq!(admitted.len(), MAX_OVERVIEW_WINDOW_ICONS);
        // Re-querying an already admitted key stays true across frames.
        let first = crate::iconload::IconKey::for_app_id("org.example.o0.a0", WIN_ICON as u16, 1.0);
        assert!(admit_overview_icon(&mut admitted, &first));
    }

    #[test]
    fn hot_corner_all_four_corners_trigger_and_rearm() {
        let geo = Rectangle::<i32, Logical>::new((100, 50).into(), (1920, 1080).into());
        let x0 = geo.loc.x as f64;
        let y0 = geo.loc.y as f64;
        let x1 = (geo.loc.x + geo.size.w) as f64;
        let y1 = (geo.loc.y + geo.size.h) as f64;

        let cases = [
            (
                HotCorner::TopLeft,
                Point::from((x0, y0)),
                Point::from((x0 + 2.0, y0 + 2.0)),
                Point::from((x0 + 3.0, y0)),
                Point::from((x0 + 20.0, y0 + 20.0)),
                Point::from((x0 + 49.0, y0 + 10.0)),
            ),
            (
                HotCorner::TopRight,
                Point::from((x1 - 1.0, y0)),
                Point::from((x1 - 2.0, y0 + 2.0)),
                Point::from((x1 - 3.0, y0)),
                Point::from((x1 - 20.0, y0 + 20.0)),
                Point::from((x1 - 49.0, y0 + 10.0)),
            ),
            (
                HotCorner::BottomLeft,
                Point::from((x0, y1 - 1.0)),
                Point::from((x0 + 2.0, y1 - 2.0)),
                Point::from((x0 + 3.0, y1 - 1.0)),
                Point::from((x0 + 20.0, y1 - 20.0)),
                Point::from((x0 + 10.0, y1 - 49.0)),
            ),
            (
                HotCorner::BottomRight,
                Point::from((x1 - 1.0, y1 - 1.0)),
                Point::from((x1 - 2.0, y1 - 2.0)),
                Point::from((x1 - 3.0, y1 - 1.0)),
                Point::from((x1 - 20.0, y1 - 20.0)),
                Point::from((x1 - 49.0, y1 - 10.0)),
            ),
        ];

        for (i, &(corner, hit, edge_hit, miss, stay_in, rearm)) in cases.iter().enumerate() {
            let mut inside = false;
            // Just outside the trigger zone does not fire.
            assert!(
                !hot_corner_step(miss, geo, corner, &mut inside),
                "{corner:?} miss"
            );
            assert!(!inside);
            // The other three corners do not fire.
            for (j, &(_, other_hit, ..)) in cases.iter().enumerate() {
                if i != j {
                    assert!(
                        !hot_corner_step(other_hit, geo, corner, &mut inside),
                        "{corner:?} vs other {j}"
                    );
                }
            }
            // Entering the corner fires once and latches inside.
            assert!(
                hot_corner_step(hit, geo, corner, &mut inside),
                "{corner:?} first hit"
            );
            assert!(inside);
            // Staying inside the 48 px re-arm zone never fires again.
            assert!(
                !hot_corner_step(hit, geo, corner, &mut inside),
                "{corner:?} repeat hit"
            );
            assert!(
                !hot_corner_step(stay_in, geo, corner, &mut inside),
                "{corner:?} inside re-arm"
            );
            assert!(inside);
            assert!(
                !hot_corner_step(edge_hit, geo, corner, &mut inside),
                "{corner:?} still latched"
            );
            // Leaving past 48 px re-arms so the next entry fires again.
            assert!(
                !hot_corner_step(rearm, geo, corner, &mut inside),
                "{corner:?} re-arm move"
            );
            assert!(!inside);
            assert!(
                hot_corner_step(edge_hit, geo, corner, &mut inside),
                "{corner:?} second hit"
            );
            assert!(inside);
        }
    }

    #[test]
    fn hot_corner_other_output_never_triggers_and_rearms() {
        // Primary output in the middle, with neighbours on all four sides.
        let primary = Rectangle::<i32, Logical>::new((1920, 1080).into(), (1920, 1080).into());
        let left_seam = Point::from((1919.0, 1080.0));
        let right_seam = Point::from((3840.0, 1080.0));
        let top_seam = Point::from((1920.0, 1079.0));
        let bottom_seam = Point::from((1920.0, 2160.0));
        let other_corners = [
            Point::from((0.0, 1080.0)),
            Point::from((5759.0, 1080.0)),
            Point::from((3840.0, 2159.0)),
            Point::from((3839.0, 2160.0)),
            left_seam,
            right_seam,
            top_seam,
            bottom_seam,
        ];

        for corner in [
            HotCorner::TopLeft,
            HotCorner::TopRight,
            HotCorner::BottomLeft,
            HotCorner::BottomRight,
        ] {
            let mut inside = false;
            for pt in other_corners {
                assert!(
                    !hot_corner_step(pt, primary, corner, &mut inside),
                    "{corner:?} fired on another output at {pt:?}"
                );
                assert!(!inside);
            }
            // Latch inside the primary corner, then cross to another output to re-arm.
            let hit = match corner {
                HotCorner::TopLeft => Point::from((1920.0, 1080.0)),
                HotCorner::TopRight => Point::from((3839.0, 1080.0)),
                HotCorner::BottomLeft => Point::from((1920.0, 2159.0)),
                HotCorner::BottomRight => Point::from((3839.0, 2159.0)),
            };
            assert!(hot_corner_step(hit, primary, corner, &mut inside));
            assert!(inside);
            assert!(!hot_corner_step(right_seam, primary, corner, &mut inside));
            assert!(
                !inside,
                "{corner:?} should re-arm after moving onto another output"
            );
            assert!(hot_corner_step(hit, primary, corner, &mut inside));
        }

        // Degenerate output and NaN coordinates never trigger or panic.
        let mut inside = true;
        assert!(!hot_corner_step(
            Point::from((0.0, 0.0)),
            Rectangle::new((0, 0).into(), (0, 0).into()),
            HotCorner::TopLeft,
            &mut inside,
        ));
        assert!(!inside);
        assert!(!hot_corner_step(
            Point::from((f64::NAN, 0.0)),
            primary,
            HotCorner::TopLeft,
            &mut inside,
        ));
    }

    /// A desk with three screens: DP-1 portrait on the left, DP-2 above DP-3, and DP-3 the
    /// primary. DP-3's top-left touches DP-1 on its left and DP-2 above it.
    fn desk() -> Vec<(&'static str, Rectangle<i32, Logical>)> {
        vec![
            ("DP-1", Rectangle::new((0, 800).into(), (1080, 1920).into())),
            (
                "DP-2",
                Rectangle::new((1080, 0).into(), (1920, 1080).into()),
            ),
            (
                "DP-3",
                Rectangle::new((1080, 1080).into(), (2560, 1440).into()),
            ),
        ]
    }

    fn desk_corners(cfg: &HotCornersCfg, mirror: Option<&str>) -> Vec<ActiveCorner> {
        let desk = desk();
        let screens: Vec<HotCornerScreenGeo<'_>> = desk
            .iter()
            .map(|(name, geo)| HotCornerScreenGeo {
                name,
                geo: *geo,
                mirror: Some(*name) == mirror,
            })
            .collect();
        effective_hot_corners(cfg, &screens, Some("DP-3"))
    }

    fn all_corners(action: HotCornerAction) -> HotCornersCfg {
        HotCornersCfg {
            main: HotCornerCfg::default(),
            screens: ["DP-1", "DP-2", "DP-3"]
                .iter()
                .map(|n| HotCornerScreen {
                    name: (*n).into(),
                    actions: [action; 4],
                })
                .collect(),
        }
    }

    #[test]
    fn hot_corner_screens_parsing() {
        let parse =
            |v: serde_json::Value| parse_hot_corners(&serde_json::json!({ "hotCorner": v }));
        use HotCornerAction::*;

        let cfg = parse(serde_json::json!({
            "corner": "bottom-right",
            "action": "app-grid",
            "screens": {
                "DP-1": { "top-left": "overview", "bottom-right": "show-desktop", "middle": "overview" },
                "DP-2": { "top-right": "explode", "bottom-left": 3 },
            }
        }));
        assert_eq!(
            cfg.main,
            HotCornerCfg {
                corner: HotCorner::BottomRight,
                action: AppGrid
            }
        );
        assert_eq!(
            cfg.actions_for("DP-1", false),
            [Overview, Off, Off, ShowDesktop]
        );
        // A listed screen with nothing valid in it has no corners, main or not.
        assert_eq!(cfg.actions_for("DP-2", true), [Off; 4]);
        // An unlisted main screen uses corner and action, others get nothing.
        assert_eq!(cfg.actions_for("DP-3", true), [Off, Off, Off, AppGrid]);
        assert_eq!(cfg.actions_for("DP-3", false), [Off; 4]);

        // Wrong types fall back without panicking.
        for bad in [
            serde_json::json!({ "screens": [] }),
            serde_json::json!({ "screens": "DP-1" }),
            serde_json::json!({ "screens": null }),
            serde_json::json!({ "screens": { "DP-1": "overview" } }),
            serde_json::json!({ "screens": { "DP-1": ["overview"] } }),
            serde_json::json!({ "screens": { "": { "top-left": "overview" } } }),
            serde_json::json!({ "screens": { ("x".repeat(65)): { "top-left": "overview" } } }),
        ] {
            let cfg = parse(bad.clone());
            assert!(cfg.screens.is_empty(), "{bad}");
            assert_eq!(
                cfg.actions_for("DP-1", true),
                [Overview, Off, Off, Off],
                "{bad}"
            );
        }
        assert_eq!(
            parse_hot_corners(&serde_json::json!({ "hotCorner": 5 })),
            HotCornersCfg::default()
        );
        assert_eq!(
            parse_hot_corners(&serde_json::json!(null)),
            HotCornersCfg::default()
        );
        // A 64-character name is fine.
        let long = "x".repeat(64);
        let cfg =
            parse(serde_json::json!({ "screens": { (long.clone()): { "top-left": "off" } } }));
        assert_eq!(cfg.screens.len(), 1);
        assert_eq!(&*cfg.screens[0].name, long.as_str());

        // At most 16 screens are read.
        let mut many = serde_json::Map::new();
        for i in 0..40 {
            many.insert(
                format!("HDMI-A-{i:02}"),
                serde_json::json!({ "top-left": "overview" }),
            );
        }
        let cfg = parse(serde_json::json!({ "screens": many }));
        assert_eq!(cfg.screens.len(), HOT_CORNER_MAX_SCREENS);
    }

    #[test]
    fn hot_corner_desk_corners_and_neighbours() {
        // Every corner on: twelve live corners. The ones that touch another
        // screen get a barrier.
        let list = desk_corners(&all_corners(HotCornerAction::Overview), None);
        assert_eq!(list.len(), 12);
        let barrier = |screen: &str, corner: HotCorner| {
            list.iter()
                .find(|c| &*c.output == screen && c.corner == corner)
                .unwrap()
                .barrier
        };
        use HotCorner::*;
        // DP-3's top-left meets DP-1 (left) and DP-2 (above).
        assert!(barrier("DP-3", TopLeft));
        // DP-1 reaches down to y 2720, past DP-3's bottom-left at 2519.
        assert!(barrier("DP-3", BottomLeft));
        // DP-3's right corners are outer edges: DP-2 ends at x 3000, DP-3 at 3640.
        assert!(!barrier("DP-3", TopRight));
        assert!(!barrier("DP-3", BottomRight));
        // DP-2's bottom-left sits over DP-3's top-left and diagonally next to DP-1.
        assert!(barrier("DP-2", BottomLeft));
        // DP-2's bottom-right is above DP-3's top edge.
        assert!(barrier("DP-2", BottomRight));
        assert!(!barrier("DP-2", TopLeft));
        assert!(!barrier("DP-2", TopRight));
        // DP-1's top-right touches DP-2 (x 1080, y 800..808 is inside DP-2).
        assert!(barrier("DP-1", TopRight));
        // DP-1's bottom-right is an outer corner: DP-3 ends at y 2520.
        assert!(!barrier("DP-1", BottomRight));
        assert!(!barrier("DP-1", TopLeft));
        assert!(!barrier("DP-1", BottomLeft));

        // The default config: only the main screen's top-left, with a barrier.
        let list = desk_corners(&HotCornersCfg::default(), None);
        assert_eq!(list.len(), 1);
        assert_eq!(
            (&*list[0].output, list[0].corner, list[0].barrier),
            ("DP-3", TopLeft, true)
        );
        assert_eq!(list[0].pixel(), Point::from((1080.0, 1080.0)));

        // Off corners are left out.
        assert!(desk_corners(&all_corners(HotCornerAction::Off), None).is_empty());

        // A mirror has no corners and is nobody's neighbour.
        let list = desk_corners(&all_corners(HotCornerAction::Overview), Some("DP-1"));
        assert_eq!(list.len(), 8);
        assert!(list.iter().all(|c| &*c.output != "DP-1"));
        let tl = list
            .iter()
            .find(|c| &*c.output == "DP-3" && c.corner == TopLeft)
            .unwrap();
        assert!(tl.barrier, "DP-2 is still above");
        let dp2_bl = list
            .iter()
            .find(|c| &*c.output == "DP-2" && c.corner == BottomLeft)
            .unwrap();
        assert!(dp2_bl.barrier, "DP-3 is still below");
    }

    #[test]
    fn hot_corner_each_corner_has_its_own_hysteresis() {
        let list = desk_corners(&all_corners(HotCornerAction::Overview), None);
        let mut list = list;
        let idx = |list: &[ActiveCorner], s: &str, c: HotCorner| {
            list.iter()
                .position(|a| &*a.output == s && a.corner == c)
                .unwrap()
        };
        let dp3_br = idx(&list, "DP-3", HotCorner::BottomRight);
        let dp1_bl = idx(&list, "DP-1", HotCorner::BottomLeft);
        let br = Point::from((3639.0, 2519.0));
        let bl = Point::from((0.0, 2719.0));
        let mid = Point::from((2000.0, 1800.0));
        assert_eq!(
            hot_corner_motion(&mut list, br, None, 0, false),
            (br, Some(dp3_br))
        );
        // Staying there fires nothing more.
        assert_eq!(hot_corner_motion(&mut list, br, None, 0, false).1, None);
        // Another screen's corner fires on its own while DP-3's is still latched.
        assert_eq!(
            hot_corner_motion(&mut list, bl, None, 0, false).1,
            Some(dp1_bl)
        );
        // Leaving re-arms both.
        assert_eq!(hot_corner_motion(&mut list, mid, None, 0, false).1, None);
        assert_eq!(
            hot_corner_motion(&mut list, br, None, 0, false).1,
            Some(dp3_br)
        );

        // A grab or a modal fires nothing, but the corner still latches.
        let mut list = desk_corners(&HotCornersCfg::default(), None);
        let tl = Point::from((1080.0, 1080.0));
        assert_eq!(hot_corner_motion(&mut list, tl, None, 0, true), (tl, None));
        assert!(list[0].inside);
        assert_eq!(hot_corner_motion(&mut list, tl, None, 0, false).1, None);
    }

    #[test]
    fn hot_corner_barrier_holds_then_lets_through() {
        let mut list = desk_corners(&HotCornersCfg::default(), None);
        let corner = Point::from((1080.0, 1080.0));
        // Coming from inside DP-3 toward the corner, heading left onto DP-1.
        let from = Point::from((1086.0, 1084.0));
        let delta = Point::from((-10.0, -2.0));
        let to = Point::from((1076.0, 1082.0)); // on DP-1
        let (pos, fired) = hot_corner_motion(&mut list, to, Some((from, delta)), 0, false);
        assert_eq!(pos, corner, "held at the corner pixel");
        assert_eq!(fired, Some(0), "and the corner fires");

        // Held pressure counts even though the position does not change. The
        // first move pushed 4.8 px past the edge, and ten more pushes of 10 px
        // make 104.8 px, past the threshold.
        let push = Point::from((-10.0, 0.0));
        let onto_dp1 = Point::from((1070.0, 1080.0));
        for i in 1..10 {
            let (pos, fired) =
                hot_corner_motion(&mut list, onto_dp1, Some((corner, push)), i * 50, false);
            assert_eq!(pos, corner, "push {i} still held");
            assert_eq!(fired, None, "fires once");
        }
        let (pos, _) = hot_corner_motion(&mut list, onto_dp1, Some((corner, push)), 500, false);
        assert_eq!(pos, onto_dp1, "pressure lets it through");
        assert!(list[0].passed);

        // Coming back near the corner, it is not held again until the pointer
        // left the 48 px re-arm zone.
        let back = Point::from((1082.0, 1082.0));
        hot_corner_motion(
            &mut list,
            back,
            Some((onto_dp1, Point::from((12.0, 2.0)))),
            550,
            false,
        );
        let (pos, _) = hot_corner_motion(
            &mut list,
            onto_dp1,
            Some((back, Point::from((-12.0, -2.0)))),
            570,
            false,
        );
        assert_eq!(pos, onto_dp1, "still open inside the re-arm zone");
        let away = Point::from((1200.0, 1200.0));
        hot_corner_motion(
            &mut list,
            away,
            Some((onto_dp1, Point::from((130.0, 120.0)))),
            600,
            false,
        );
        assert!(!list[0].passed, "re-armed");
        let (pos, fired) = hot_corner_motion(
            &mut list,
            Point::from((1070.0, 1070.0)),
            Some((away, Point::from((-130.0, -130.0)))),
            700,
            false,
        );
        assert_eq!(pos, corner, "a fast flick into the corner is held");
        assert_eq!(fired, Some(0));
    }

    #[test]
    fn hot_corner_barrier_pressure_window_and_edges() {
        let mut list = desk_corners(&HotCornersCfg::default(), None);
        let corner = Point::from((1080.0, 1080.0));
        let up = Point::from((0.0, -60.0));
        let onto_dp2 = Point::from((1080.0, 1020.0));
        // 60 px, then 60 px more after the 1 s window: never adds up to 100.
        assert_eq!(
            hot_corner_motion(&mut list, onto_dp2, Some((corner, up)), 0, false).0,
            corner
        );
        assert_eq!(
            hot_corner_motion(&mut list, onto_dp2, Some((corner, up)), 1500, false).0,
            corner
        );
        // Within the window it does.
        assert_eq!(
            hot_corner_motion(&mut list, onto_dp2, Some((corner, up)), 1600, false).0,
            onto_dp2
        );

        // Crossing onto DP-1 away from the corner is not held.
        let mut list = desk_corners(&HotCornersCfg::default(), None);
        let from = Point::from((1082.0, 1500.0));
        let to = Point::from((1070.0, 1500.0));
        assert_eq!(
            hot_corner_motion(
                &mut list,
                to,
                Some((from, Point::from((-12.0, 0.0)))),
                0,
                false
            )
            .0,
            to
        );
        // Just past the 8 px square is not held either.
        let from = Point::from((1082.0, 1088.0));
        let to = Point::from((1070.0, 1088.0));
        assert_eq!(
            hot_corner_motion(
                &mut list,
                to,
                Some((from, Point::from((-12.0, 0.0)))),
                0,
                false
            )
            .0,
            to
        );
        // Motion that stays on DP-3 inside the square is not moved.
        let to = Point::from((1081.0, 1081.0));
        assert_eq!(
            hot_corner_motion(
                &mut list,
                to,
                Some((Point::from((1084.0, 1084.0)), Point::from((-3.0, -3.0)))),
                0,
                false
            )
            .0,
            to
        );

        // No barrier during a grab or a modal.
        let mut list = desk_corners(&HotCornersCfg::default(), None);
        let to = Point::from((1076.0, 1082.0));
        let rel = Some((Point::from((1086.0, 1084.0)), Point::from((-10.0, -2.0))));
        assert_eq!(hot_corner_motion(&mut list, to, rel, 0, true), (to, None));
        // Nor for an absolute device.
        assert_eq!(hot_corner_motion(&mut list, to, None, 0, false).0, to);

        // No barrier on an outer corner: DP-3's bottom-right just clamps.
        let cfg = HotCornersCfg {
            main: HotCornerCfg {
                corner: HotCorner::BottomRight,
                action: HotCornerAction::ShowDesktop,
            },
            screens: Vec::new(),
        };
        let list = desk_corners(&cfg, None);
        assert_eq!(list.len(), 1);
        assert!(!list[0].barrier);
        let mut c = list[0].clone();
        let from = Point::from((3639.0, 2519.0));
        assert_eq!(
            hot_corner_barrier_step(
                &mut c,
                from,
                Point::from((20.0, 20.0)),
                Point::from((4000.0, 3000.0)),
                0
            ),
            None
        );

        // An Off corner is never in the list, so it never holds.
        let cfg = HotCornersCfg {
            main: HotCornerCfg {
                corner: HotCorner::TopLeft,
                action: HotCornerAction::Off,
            },
            screens: Vec::new(),
        };
        let mut list = desk_corners(&cfg, None);
        assert!(list.is_empty());
        assert_eq!(hot_corner_motion(&mut list, to, rel, 0, false), (to, None));

        // NaN motion never holds or panics.
        let mut list = desk_corners(&HotCornersCfg::default(), None);
        let nan = Point::from((f64::NAN, 0.0));
        assert_eq!(
            hot_corner_motion(&mut list, to, Some((corner, nan)), 0, false).0,
            to
        );
    }

    /// Two screens side by side: DP-1 on the left, the main screen DP-2 to its
    /// right and taller. DP-2's top-left corner is open to the left, so it
    /// fires along the first eighth of its top edge.
    fn side_by_side() -> Vec<ActiveCorner> {
        let left = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let main = Rectangle::new((1920, 0).into(), (2560, 1440).into());
        let screens = [
            HotCornerScreenGeo {
                name: "DP-1",
                geo: left,
                mirror: false,
            },
            HotCornerScreenGeo {
                name: "DP-2",
                geo: main,
                mirror: false,
            },
        ];
        let cfg = HotCornersCfg {
            main: HotCornerCfg::default(),
            screens: vec![HotCornerScreen {
                name: "DP-2".into(),
                actions: [
                    HotCornerAction::Overview,
                    HotCornerAction::Off,
                    HotCornerAction::Overview,
                    HotCornerAction::Off,
                ],
            }],
        };
        effective_hot_corners(&cfg, &screens, Some("DP-2"))
    }

    #[test]
    fn hot_corner_next_to_a_screen_fires_along_the_real_edge() {
        let list = side_by_side();
        assert_eq!(list.len(), 2);
        let tl = list
            .iter()
            .position(|c| c.corner == HotCorner::TopLeft)
            .unwrap();
        let bl = list
            .iter()
            .position(|c| c.corner == HotCorner::BottomLeft)
            .unwrap();
        assert!(list[tl].barrier);
        assert_eq!(
            list[tl].zone,
            HotCornerZone::Edge {
                along_x: true,
                len: 320.0
            },
            "1/8 of 2560 px"
        );
        // DP-1 ends at y 1080, so DP-2's bottom-left is a real corner.
        assert!(!list[bl].barrier);
        assert_eq!(list[bl].zone, HotCornerZone::Corner);

        let up = Point::from((0.0, -6.0));
        let push = |list: &mut Vec<ActiveCorner>, x: f64, delta: Point<f64, Logical>| {
            let to = Point::from((x, 0.0));
            hot_corner_motion(list, to, Some((to - delta, delta)), 0, false).1
        };
        // Pushing up against the top edge anywhere in its first 320 px fires.
        let mut l = side_by_side();
        assert_eq!(push(&mut l, 1920.0 + 300.0, up), Some(tl));
        // It fires once; more pushes along the strip do not fire again.
        assert_eq!(push(&mut l, 1920.0 + 100.0, up), None);
        // Down past the re-arm distance, then up again: it fires again.
        let away = Point::from((2100.0, 60.0));
        assert_eq!(
            hot_corner_motion(
                &mut l,
                away,
                Some((Point::from((2100.0, 0.0)), Point::from((0.0, 60.0)))),
                0,
                false
            )
            .1,
            None
        );
        assert_eq!(push(&mut l, 2100.0, up), Some(tl));
        // Past the first eighth it does not fire.
        let mut l = side_by_side();
        assert_eq!(push(&mut l, 1920.0 + 330.0, up), None);
        // Sliding along the edge without pushing against it does not fire.
        let mut l = side_by_side();
        assert_eq!(push(&mut l, 2000.0, Point::from((-10.0, 0.0))), None);
        // Moving near the corner, off the edge, does not fire.
        let near = Point::from((1930.0, 20.0));
        assert_eq!(
            hot_corner_motion(
                &mut l,
                near,
                Some((Point::from((1940.0, 40.0)), Point::from((-10.0, -20.0)))),
                0,
                false
            )
            .1,
            None
        );
        // An absolute device fires on reaching the strip.
        let mut l = side_by_side();
        assert_eq!(
            hot_corner_motion(&mut l, Point::from((2000.0, 0.0)), None, 0, false).1,
            Some(tl)
        );
        // Heading left into DP-1 along the top edge: the barrier holds the
        // pointer at the corner pixel and the corner fires, as before.
        let mut l = side_by_side();
        let (pos, fired) = hot_corner_motion(
            &mut l,
            Point::from((1915.0, 0.0)),
            Some((Point::from((1925.0, 0.0)), Point::from((-10.0, 0.0)))),
            0,
            false,
        );
        assert_eq!((pos, fired), (Point::from((1920.0, 0.0)), Some(tl)));
        // The real bottom-left corner keeps its small square: the bottom edge
        // away from the corner does not fire.
        let mut l = side_by_side();
        let bottom = Point::from((2000.0, 1439.0));
        assert_eq!(
            hot_corner_motion(
                &mut l,
                bottom,
                Some((bottom - Point::from((0.0, 6.0)), Point::from((0.0, 6.0)))),
                0,
                false
            )
            .1,
            None
        );
        assert_eq!(
            hot_corner_motion(&mut l, Point::from((1920.0, 1439.0)), None, 0, false).1,
            Some(bl)
        );
    }

    #[test]
    fn hot_corner_under_a_screen_fires_along_the_side_edge() {
        // DP-2 sits below DP-1: its top-left is open upward, so the left edge is
        // the real one and the zone runs down it for 1/8 of the height.
        let top = Rectangle::new((0, 0).into(), (1920, 1080).into());
        let below = Rectangle::new((0, 1080).into(), (1920, 1200).into());
        let (beside, beyond, _) = hot_corner_neighbours(below, HotCorner::TopLeft, top);
        assert!(!beside && beyond);
        let zone = hot_corner_zone(below, beside, beyond);
        assert_eq!(
            zone,
            HotCornerZone::Edge {
                along_x: false,
                len: 150.0
            }
        );
        let mut inside = false;
        let at = Point::from((0.0, 1080.0 + 140.0));
        assert!(
            !hot_corner_step_in(at, below, HotCorner::TopLeft, zone, false, &mut inside),
            "no push"
        );
        assert!(hot_corner_step_in(
            at,
            below,
            HotCorner::TopLeft,
            zone,
            true,
            &mut inside
        ));
        let past = Point::from((0.0, 1080.0 + 160.0));
        let mut inside = false;
        assert!(!hot_corner_step_in(
            past,
            below,
            HotCorner::TopLeft,
            zone,
            true,
            &mut inside
        ));
        // Screens on both sides, or none: the corner square only.
        assert_eq!(hot_corner_zone(below, true, true), HotCornerZone::Corner);
        assert_eq!(hot_corner_zone(below, false, false), HotCornerZone::Corner);
    }

    #[test]
    fn hot_corner_stage_targets() {
        assert_eq!(
            hot_corner_stage_target(HotCornerAction::AppGrid, 0),
            Some(2)
        );
        assert_eq!(
            hot_corner_stage_target(HotCornerAction::AppGrid, 1),
            Some(2)
        );
        assert_eq!(
            hot_corner_stage_target(HotCornerAction::AppGrid, 2),
            Some(0)
        );
        // Overview toggles stage 0 <-> 1 and leaves stage 2 back to 0.
        assert_eq!(
            hot_corner_stage_target(HotCornerAction::Overview, 0),
            Some(1)
        );
        assert_eq!(
            hot_corner_stage_target(HotCornerAction::Overview, 1),
            Some(0)
        );
        assert_eq!(
            hot_corner_stage_target(HotCornerAction::Overview, 2),
            Some(0)
        );
        assert_eq!(
            hot_corner_stage_target(HotCornerAction::ShowDesktop, 0),
            None
        );
        assert_eq!(hot_corner_stage_target(HotCornerAction::Off, 0), None);
    }

    #[test]
    fn hot_corner_config_parsing_and_fallbacks() {
        let def = HotCornerCfg {
            corner: HotCorner::TopLeft,
            action: HotCornerAction::Overview,
        };
        assert_eq!(HotCornerCfg::default(), def);
        assert_eq!(parse_hot_corner_cfg(&serde_json::json!({})), def);
        assert_eq!(
            parse_hot_corner_cfg(&serde_json::json!({"hotCorner": {}})),
            def
        );

        // Malformed container types fall back cleanly without panicking.
        for bad in [
            serde_json::json!({"hotCorner": null}),
            serde_json::json!({"hotCorner": []}),
            serde_json::json!({"hotCorner": 42}),
            serde_json::json!({"hotCorner": "top-left"}),
            serde_json::json!({"hotCorner": true}),
        ] {
            assert_eq!(parse_hot_corner_cfg(&bad), def, "bad container {bad}");
        }

        // All valid corners and actions parse.
        for (c_str, c_val) in [
            ("top-left", HotCorner::TopLeft),
            ("top-right", HotCorner::TopRight),
            ("bottom-left", HotCorner::BottomLeft),
            ("bottom-right", HotCorner::BottomRight),
        ] {
            for (a_str, a_val) in [
                ("overview", HotCornerAction::Overview),
                ("app-grid", HotCornerAction::AppGrid),
                ("show-desktop", HotCornerAction::ShowDesktop),
                ("off", HotCornerAction::Off),
            ] {
                let doc = serde_json::json!({
                    "hotCorner": { "corner": c_str, "action": a_str }
                });
                assert_eq!(
                    parse_hot_corner_cfg(&doc),
                    HotCornerCfg {
                        corner: c_val,
                        action: a_val
                    }
                );
            }
        }

        // Unknown or wrong-typed individual fields fall back independently.
        assert_eq!(
            parse_hot_corner_cfg(&serde_json::json!({
                "hotCorner": { "corner": "center", "action": "show-desktop" }
            })),
            HotCornerCfg {
                corner: HotCorner::TopLeft,
                action: HotCornerAction::ShowDesktop
            }
        );
        assert_eq!(
            parse_hot_corner_cfg(&serde_json::json!({
                "hotCorner": { "corner": "bottom-left", "action": "explode" }
            })),
            HotCornerCfg {
                corner: HotCorner::BottomLeft,
                action: HotCornerAction::Overview
            }
        );
        assert_eq!(
            parse_hot_corner_cfg(&serde_json::json!({
                "hotCorner": { "corner": 123, "action": false }
            })),
            def
        );
    }

    #[test]
    fn show_desktop_restore_filters_screen_workspace_and_still_minimized() {
        let batch = |output: &str, ws: u64, ids: &[u32]| ShowDesktopBatch {
            output: output.to_string(),
            workspace: ws,
            ids: ids.to_vec(),
        };
        let b = batch("DP-1", 7, &[10, 11, 12]);
        // Only windows still minimised are restored.
        let restored = show_desktop_restore_ids(Some(&b), "DP-1", 7, false, |id| id != 11);
        assert_eq!(restored, vec![10, 12]);
        // Another workspace or another screen hides instead of restoring.
        assert!(show_desktop_restore_ids(Some(&b), "DP-1", 8, false, |_| true).is_empty());
        assert!(show_desktop_restore_ids(Some(&b), "HDMI-A-1", 7, false, |_| true).is_empty());
        // If every hidden window was restored already, the next visit hides again.
        assert!(show_desktop_restore_ids(Some(&b), "DP-1", 7, false, |_| false).is_empty());
        assert!(show_desktop_restore_ids(None, "DP-1", 7, false, |_| true).is_empty());
    }

    #[test]
    fn show_desktop_hides_while_a_window_is_visible() {
        // Hid A (10) and B (11). The user brought both back from the dock, then
        // minimised A by hand with B still open: the visit must hide B, not
        // restore A on top of it.
        let b = ShowDesktopBatch {
            output: "DP-1".into(),
            workspace: 7,
            ids: vec![10, 11],
        };
        assert!(show_desktop_restore_ids(Some(&b), "DP-1", 7, true, |id| id == 10).is_empty());
    }

    #[test]
    fn show_desktop_batch_forgets_restored_windows() {
        let mut b = ShowDesktopBatch {
            output: "DP-1".into(),
            workspace: 7,
            ids: vec![10, 11],
        };
        assert!(!b.forget(10));
        assert_eq!(b.ids, vec![11]);
        // An id the batch never held changes nothing.
        assert!(!b.forget(99));
        assert!(b.forget(11));
        assert!(b.ids.is_empty());
    }

    #[test]
    fn hot_corner_uses_primary_output_not_first() {
        use smithay::desktop::Space;
        use smithay::output::{Mode, PhysicalProperties, Scale, Subpixel};

        let make_output = |name: &str, w: i32, h: i32| {
            let o = Output::new(
                name.to_string(),
                PhysicalProperties {
                    size: (0, 0).into(),
                    subpixel: Subpixel::Unknown,
                    make: "test".into(),
                    model: "test".into(),
                },
            );
            o.change_current_state(
                Some(Mode {
                    size: (w, h).into(),
                    refresh: 60_000,
                }),
                None,
                Some(Scale::Integer(1)),
                None,
            );
            o
        };

        let mut space: Space<Window> = Space::default();
        assert!(WorkspaceCore::pick_primary_output(&space, Some("DP-2")).is_none());

        let dp1 = make_output("DP-1", 1920, 1080);
        let dp2 = make_output("DP-2", 2560, 1440);
        let hdmi = make_output("HDMI-A-1", 1920, 1080);
        space.map_output(&dp1, (0, 0));
        space.map_output(&dp2, (1920, 0));
        space.map_output(&hdmi, (4480, 0));

        // Configured primary wins over the first mapped output.
        let chosen = WorkspaceCore::pick_primary_output(&space, Some("DP-2")).unwrap();
        assert_eq!(chosen.name(), "DP-2");
        let geo = space.output_geometry(&chosen).unwrap();
        assert_eq!(geo, Rectangle::new((1920, 0).into(), (2560, 1440).into()));

        // Top-left fires only on DP-2, not on DP-1 or HDMI-A-1.
        let mut inside = false;
        assert!(!hot_corner_step(
            Point::from((0.0, 0.0)),
            geo,
            HotCorner::TopLeft,
            &mut inside
        ));
        assert!(!hot_corner_step(
            Point::from((4480.0, 0.0)),
            geo,
            HotCorner::TopLeft,
            &mut inside
        ));
        assert!(hot_corner_step(
            Point::from((1920.0, 0.0)),
            geo,
            HotCorner::TopLeft,
            &mut inside
        ));

        // Bottom-right fires only on DP-2, not on DP-1.
        let mut inside = false;
        assert!(!hot_corner_step(
            Point::from((1919.0, 1079.0)),
            geo,
            HotCorner::BottomRight,
            &mut inside
        ));
        assert!(hot_corner_step(
            Point::from((4479.0, 1439.0)),
            geo,
            HotCorner::BottomRight,
            &mut inside
        ));

        // Unset or disconnected primary falls back to the first mapped output.
        assert_eq!(
            WorkspaceCore::pick_primary_output(&space, None)
                .unwrap()
                .name(),
            "DP-1"
        );
        assert_eq!(
            WorkspaceCore::pick_primary_output(&space, Some("DP-9"))
                .unwrap()
                .name(),
            "DP-1"
        );
    }
}

#[cfg(test)]
mod raster_tests {
    /// The tie-break said "fewer rows" and did the opposite. With every layout scoring
    /// the same — which is what happens once everything fits at 1.0 — it chose one
    /// column and stacked the windows vertically.
    #[test]
    fn ties_go_to_the_wider_grid() {
        assert_eq!(best_columns(4, |_| 1.0), 4, "all equal: take the widest");
        assert_eq!(best_columns(9, |_| 0.5), 9);
        assert_eq!(best_columns(1, |_| 1.0), 1);
    }

    #[test]
    fn a_better_score_still_wins_over_the_tie_break() {
        // Two columns fit these windows best; the tie-break must not drag it wider.
        let score = |c: i32| if c == 2 { 1.0 } else { 0.25 };
        assert_eq!(best_columns(6, score), 2);
    }

    #[test]
    fn best_columns_never_returns_zero() {
        assert_eq!(
            best_columns(0, |_| 1.0),
            1,
            "no windows still needs a valid divisor"
        );
    }

    use super::*;

    #[test]
    fn rounded_rect_center_opaque_corners_clear() {
        let w = 40;
        let h = 20;
        let buf = rounded_rect_rgba(w, h, 10.0, [1.0, 1.0, 1.0, 1.0]);
        let px = |x: i32, y: i32| buf[((y * w + x) * 4 + 3) as usize];
        assert_eq!(px(w / 2, h / 2), 255, "center must be opaque");
        assert_eq!(px(0, 0), 0, "sharp corner must be fully clear");
        assert_eq!(px(w - 1, 0), 0);
        assert_eq!(px(0, h - 1), 0);
        assert_eq!(px(w - 1, h - 1), 0);
        // Edge midpoints sit inside the pill body.
        assert!(px(w / 2, 0) > 200, "top edge midpoint inside");
        assert!(px(0, h / 2) > 200, "left edge midpoint inside");
    }

    #[test]
    fn rounded_rect_premultiplies() {
        let buf = rounded_rect_rgba(8, 8, 0.0, [1.0, 1.0, 1.0, 0.5]);
        // Fully-covered pixel of half-alpha white: rgb bytes ≈ alpha bytes.
        let p = ((4 * 8 + 4) * 4) as usize;
        assert!(
            (buf[p] as i32 - buf[p + 3] as i32).abs() <= 1,
            "not premultiplied"
        );
        assert!(buf[p + 3] >= 126 && buf[p + 3] <= 129);
    }

    #[test]
    fn corner_patches_cover_outer_corner_only() {
        // (flip_x, flip_y) → which PATCH corner is the tile-outward one (opaque).
        for (fx, fy, outer, inner) in [
            (false, false, (0, 0), (23, 23)), // TL tile corner
            (true, false, (23, 0), (0, 23)),  // TR
            (false, true, (0, 23), (23, 0)),  // BL
            (true, true, (23, 23), (0, 0)),   // BR
        ] {
            let buf = corner_patch_rgba(24, [0.5, 0.5, 0.5], fx, fy);
            let a = |x: i32, y: i32| buf[((y * 24 + x) * 4 + 3) as usize];
            assert_eq!(
                a(outer.0, outer.1),
                255,
                "outer corner opaque (fx={fx} fy={fy})"
            );
            assert_eq!(
                a(inner.0, inner.1),
                0,
                "inner corner clear (fx={fx} fy={fy})"
            );
        }
    }

    #[test]
    fn label_pill_and_icon_shadow_stay_premultiplied() {
        let mut tr = crate::text::TextRenderer::new();
        for dark in [true, false] {
            for bscale in [1, 2] {
                let ph = WIN_LABEL_H * bscale;
                let rgb = if dark { [242, 244, 247] } else { [24, 26, 30] };
                let (tw, text_rgba) = tr.rasterize_ellipsized(
                    "Ghostty",
                    180 * bscale,
                    ph,
                    WIN_LABEL_FONT * bscale as f32,
                    rgb,
                );
                assert!(tw > 0);
                let pw = ((tw + bscale - 1) / bscale + 2 * WIN_LABEL_PAD_X) * bscale;
                let pill = label_pill_rgba(pw, ph, dark, bscale, tw, &text_rgba);
                assert_eq!(pill.len(), (pw * ph * 4) as usize);
                // Corners outside capsule are clear; centre is filled.
                assert_eq!(pill[3], 0);
                let mid = (((ph / 2) * pw + (pw / 2)) * 4) as usize;
                assert!(pill[mid + 3] > 200);
                for c in pill.chunks_exact(4) {
                    assert!(
                        c[0] <= c[3] && c[1] <= c[3] && c[2] <= c[3],
                        "pill not premultiplied"
                    );
                }

                let shadow =
                    icon_shadow_rgba(WIN_ICON * bscale, WIN_ICON_SHADOW_PAD * bscale, dark);
                let edge = (WIN_ICON + 2 * WIN_ICON_SHADOW_PAD) * bscale;
                assert_eq!(shadow.len(), (edge * edge * 4) as usize);
                let sc = (((edge / 2) * edge + (edge / 2)) * 4) as usize;
                assert!(shadow[sc + 3] > 0, "shadow has coverage under icon");
                assert_eq!(shadow[3], 0, "shadow outer corner fades to transparent");
                for c in shadow.chunks_exact(4) {
                    assert!(
                        c[0] <= c[3] && c[1] <= c[3] && c[2] <= c[3],
                        "shadow not premultiplied"
                    );
                }
            }
        }
    }

    #[test]
    fn the_gl_window_icons_and_labels_render_and_settle_cleanly() {
        use smithay::backend::allocator::gbm::GbmDevice;
        use smithay::backend::egl::{EGLContext, EGLDisplay};
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::gles::GlesTexture;
        use smithay::backend::renderer::{Bind, ExportMem, Offscreen};

        let Some(node) = std::fs::read_dir("/dev/dri").ok().and_then(|rd| {
            rd.filter_map(|e| e.ok()).map(|e| e.path()).find(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("renderD"))
            })
        }) else {
            return;
        };
        let Ok(file) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(node)
        else {
            return;
        };
        let Ok(gbm) = GbmDevice::new(file) else {
            return;
        };
        // SAFETY: this test owns the GBM device for its lifetime.
        let Ok(display) = (unsafe { EGLDisplay::new(gbm) }) else {
            return;
        };
        let Ok(context) = EGLContext::new(&display) else {
            return;
        };
        let Ok(mut renderer) = (unsafe { GlesRenderer::new(context) }) else {
            return;
        };

        // Keep the offscreen target compact and reuse one texture so backdrop's
        // GL churn test, which measures whole-process RSS growth, does not trip
        // on these allocations.
        let full: Size<i32, Logical> = (960, 540).into();
        let lay = layout(
            full,
            Chrome::default(),
            WORKSPACE_COUNT,
            0,
            settled(WINDOW_PICKER),
        );
        let card = lay.tile();
        let specs: [(&str, &str); 4] = [
            ("org.example.Terminal", "~/Projects/Workspace: cargo test"),
            ("org.example.Terminal", "Terminal 2"),
            ("org.example.Files", ""),
            (
                "org.example.Editor",
                "A Very Long Window Title That Must Truncate With Ellipsis Cleanly",
            ),
        ];
        let sizes = vec![Size::<i32, Logical>::from((960, 540)); specs.len()];
        let cells = spread_cells(card, &sizes);
        assert!(cells.iter().all(|c| c.has_chrome));

        // Reuse one icon buffer across multiple windows to verify ReId keeps
        // their Smithay element ids distinct with zero idle damage on frame 2.
        let icon_px = crate::icons::render_builtin_icon(WIN_ICON as u16).unwrap();
        let shared_buf = MemoryRenderBuffer::from_slice(
            &icon_px,
            Fourcc::Abgr8888,
            (WIN_ICON, WIN_ICON),
            1,
            Transform::Normal,
            None,
        );
        let icon_bufs: Vec<MemoryRenderBuffer> = vec![shared_buf; specs.len()];
        let desktop_names: [Option<&str>; 4] =
            [Some("Terminal"), Some("Terminal"), Some("Files"), None];

        let mut tr = crate::text::TextRenderer::new();
        for dark in [true, false] {
            let mut ids = ThumbIds::default();
            let shadow_rgba = icon_shadow_rgba(WIN_ICON, WIN_ICON_SHADOW_PAD, dark);
            let edge = WIN_ICON + 2 * WIN_ICON_SHADOW_PAD;
            let shadow_buf = MemoryRenderBuffer::from_slice(
                &shadow_rgba,
                Fourcc::Abgr8888,
                (edge, edge),
                1,
                Transform::Normal,
                None,
            );
            let close_bufs: Vec<MemoryRenderBuffer> = (0..specs.len())
                .map(|_| close_button_buffer(CloseLook { dark, hot: false }))
                .collect();
            let win_fills: Vec<SolidColorBuffer> = (0..specs.len())
                .map(|i| {
                    let c = if i % 2 == 0 {
                        [0.14, 0.16, 0.20, 1.0]
                    } else {
                        [0.92, 0.93, 0.95, 1.0]
                    };
                    SolidColorBuffer::new(cells[i].preview.size, c)
                })
                .collect();
            let card_fill = SolidColorBuffer::new(
                card.size,
                if dark {
                    [0.18, 0.14, 0.24, 1.0]
                } else {
                    [0.84, 0.86, 0.90, 1.0]
                },
            );
            let mut pill_bufs: Vec<(i32, MemoryRenderBuffer)> = Vec::new();
            for (i, (app_id, title)) in specs.iter().enumerate() {
                let label = window_display_label(title, desktop_names[i], app_id)
                    .expect("each sample window has a label");
                let max_w = cells[i].preview.size.w.min(WIN_LABEL_MAX_W);
                let rgb = if dark { [242, 244, 247] } else { [24, 26, 30] };
                let (tw, text_rgba) = tr.rasterize_ellipsized(
                    &label,
                    max_w - 2 * WIN_LABEL_PAD_X,
                    WIN_LABEL_H,
                    WIN_LABEL_FONT,
                    rgb,
                );
                let pill_w = (tw + 2 * WIN_LABEL_PAD_X).clamp(WIN_LABEL_MIN_W.min(max_w), max_w);
                let rgba = label_pill_rgba(pill_w, WIN_LABEL_H, dark, 1, tw, &text_rgba);
                let buf = MemoryRenderBuffer::from_slice(
                    &rgba,
                    Fourcc::Abgr8888,
                    (pill_w, WIN_LABEL_H),
                    1,
                    Transform::Normal,
                    None,
                );
                pill_bufs.push((pill_w, buf));
            }

            let build_frame = |renderer: &mut GlesRenderer,
                               ids: &mut ThumbIds,
                               include_icon: bool|
             -> Vec<OverviewElement> {
                let mut out = Vec::new();
                for (i, cell) in cells.iter().enumerate().rev() {
                    let dest = cell.preview;
                    let win_id = (i + 1) as u64;
                    if let Some(btn) = close_button_rect(dest) {
                        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                            renderer,
                            btn.loc.to_physical_precise_round(1.0),
                            &close_bufs[i],
                            Some(1.0),
                            None,
                            None,
                            Kind::Unspecified,
                        ) {
                            out.push(OverviewElement::Text(e));
                        }
                    }
                    if let Some(ir) = window_icon_rect(dest) {
                        if include_icon {
                            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                                renderer,
                                ir.loc.to_physical_precise_round(1.0),
                                &icon_bufs[i],
                                Some(1.0),
                                None,
                                None,
                                Kind::Unspecified,
                            ) {
                                let id = ids.id_for_win(WIN_TAG_ICON, win_id, e.id());
                                out.push(OverviewElement::Patch(ReId::new(id, e)));
                            }
                        }
                        let sloc = Point::<i32, Logical>::from((
                            ir.loc.x - WIN_ICON_SHADOW_PAD,
                            ir.loc.y - WIN_ICON_SHADOW_PAD,
                        ))
                        .to_physical_precise_round(1.0);
                        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                            renderer,
                            sloc,
                            &shadow_buf,
                            Some(1.0),
                            None,
                            None,
                            Kind::Unspecified,
                        ) {
                            let id = ids.id_for_win(WIN_TAG_SHADOW, win_id, e.id());
                            out.push(OverviewElement::Patch(ReId::new(id, e)));
                        }
                    }
                    let (pw, ref pbuf) = pill_bufs[i];
                    if let Some(lr) = window_label_rect(dest, pw) {
                        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                            renderer,
                            lr.loc.to_physical_precise_round(1.0),
                            pbuf,
                            Some(1.0),
                            None,
                            None,
                            Kind::Unspecified,
                        ) {
                            out.push(OverviewElement::Text(e));
                        }
                    }
                    out.push(OverviewElement::Chrome(
                        SolidColorRenderElement::from_buffer(
                            &win_fills[i],
                            dest.loc.to_physical_precise_round(1.0),
                            1.0,
                            1.0,
                            Kind::Unspecified,
                        ),
                    ));
                }
                out.push(OverviewElement::Chrome(
                    SolidColorRenderElement::from_buffer(
                        &card_fill,
                        card.loc.to_physical_precise_round(1.0),
                        1.0,
                        1.0,
                        Kind::Unspecified,
                    ),
                ));
                ids.end_frame_keeping(false);
                out
            };

            let mut tex: GlesTexture = renderer
                .create_buffer(Fourcc::Abgr8888, (full.w, full.h).into())
                .unwrap();
            let mut tracker = OutputDamageTracker::new((full.w, full.h), 1.0, Transform::Normal);
            let mut control_tracker =
                OutputDamageTracker::new((full.w, full.h), 1.0, Transform::Normal);
            let mut control_ids = ThumbIds::default();
            let bg = if dark {
                [0.09, 0.08, 0.14, 1.0]
            } else {
                [0.78, 0.80, 0.83, 1.0]
            };

            let f1 = build_frame(&mut renderer, &mut ids, true);
            let r1 = {
                let mut target = renderer.bind(&mut tex).unwrap();
                tracker
                    .render_output(&mut renderer, &mut target, 0, &f1, bg)
                    .unwrap()
            };
            assert!(r1.damage.is_some(), "first frame paints");

            let f2 = build_frame(&mut renderer, &mut ids, true);
            let r2 = {
                let mut target = renderer.bind(&mut tex).unwrap();
                tracker
                    .render_output(&mut renderer, &mut target, 1, &f2, bg)
                    .unwrap()
            };
            assert!(
                r2.damage.is_none(),
                "second identical frame must produce zero idle damage"
            );

            let raw = {
                let mapping = renderer
                    .copy_texture(
                        &tex,
                        Rectangle::from_size((full.w, full.h).into()),
                        Fourcc::Abgr8888,
                    )
                    .unwrap();
                renderer.map_texture(&mapping).unwrap().to_vec()
            };

            // Reuse the single offscreen texture for the no-icon control frame.
            let f_ctrl = build_frame(&mut renderer, &mut control_ids, false);
            {
                let mut target = renderer.bind(&mut tex).unwrap();
                control_tracker
                    .render_output(&mut renderer, &mut target, 0, &f_ctrl, bg)
                    .unwrap();
            }
            let ctrl_raw = {
                let ctrl_mapping = renderer
                    .copy_texture(
                        &tex,
                        Rectangle::from_size((full.w, full.h).into()),
                        Fourcc::Abgr8888,
                    )
                    .unwrap();
                renderer.map_texture(&ctrl_mapping).unwrap().to_vec()
            };
            let px_at = |buf: &[u8], x: i32, y: i32| -> [u8; 4] {
                let idx = ((y * full.w + x) * 4) as usize;
                [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]]
            };
            let card_bg = px_at(&raw, card.loc.x + 6, card.loc.y + 6);
            for (i, cell) in cells.iter().enumerate() {
                let ir = window_icon_rect(cell.preview).unwrap();
                let lr = window_label_rect(cell.preview, pill_bufs[i].0).unwrap();
                let icon_has_paint = (ir.loc.y..ir.loc.y + ir.size.h).any(|y| {
                    (ir.loc.x..ir.loc.x + ir.size.w)
                        .any(|x| px_at(&raw, x, y) != px_at(&ctrl_raw, x, y))
                });
                let pill_has_paint = (lr.loc.y..lr.loc.y + lr.size.h).any(|y| {
                    (lr.loc.x..lr.loc.x + lr.size.w).any(|x| px_at(&raw, x, y) != card_bg)
                });
                assert!(
                    icon_has_paint,
                    "dark={dark} win {i}: icon drew pixels over preview and shadow"
                );
                assert!(pill_has_paint, "dark={dark} win {i}: pill drew pixels");
            }
        }
    }
}
