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
//! the grid client owns the pointer below the bars; [`TheCore::grid_layout_info`]
//! tells it where the row's cards are, so it knows what a click or a dropped app
//! lands on.
//!
//! Driven via `org.theshell.Overview1` (Toggle / SetState / StateChanged /
//! GridLayout, see shell-bus-api.md) and a bare Super tap.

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
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::backend::renderer::{ImportAll, Renderer};
use smithay::desktop::{layer_map_for_output, Window};
use smithay::output::Output;
use smithay::utils::{
    Buffer as BufferCoords, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size, Transform,
};
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;

use crate::state::TheCore;
use crate::workspace::WORKSPACE_COUNT;

/// How long a stage change takes: GNOME's SIDE_CONTROLS_ANIMATION_TIME, used for
/// the desktop to picker zoom as well (overview.js ANIMATION_TIME is the same).
pub const ANIM: Duration = Duration::from_millis(250);

/// The app grid client's layer-surface namespace (the-grid sets it).
pub const GRID_NAMESPACE: &str = "theshell-grid";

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
pub fn resolve_strip_edge(configured: Option<StripEdge>, bar_left: bool, bar_right: bool) -> StripEdge {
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

/// A bar or dash surface of the shell (`theshell-bar:*`, `theshell-dash:*`).
fn is_shell_bar(namespace: &str) -> bool {
    namespace.starts_with("theshell-bar:") || namespace.starts_with("theshell-dash:")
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
    match (anchor.contains(Anchor::LEFT), anchor.contains(Anchor::RIGHT)) {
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

impl Chrome {
    /// A strip on `edge` with nothing else in the way (tests).
    pub fn on(edge: StripEdge) -> Self {
        Self { strip: edge, ..Self::default() }
    }
}
const THUMB_GAP: i32 = 16;
/// Gap between spread windows (and to the spread area's edges).
const SPREAD_GAP: i32 = 24;
/// Diameter of a miniature's close button (GNOME puts one on every overview
/// window; user request). Kept small enough not to cover tiny previews.
const CLOSE_BTN: i32 = 26;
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
/// Base fill under the tile and each thumbnail's content, a step off the backdrop:
/// an EMPTY workspace (no wallpaper client yet, nothing mapped) still reads as a
/// framed panel instead of a bare ring-coloured slab / an invisible tile.
const FILL_DARK: [f32; 4] = [0.18, 0.19, 0.22, 1.0];
const FILL_LIGHT: [f32; 4] = [0.86, 0.88, 0.90, 1.0];
/// Thumbnail ring colours: the active workspace gets the shell accent (same blue as
/// the active stack tab), the rest a low-contrast outline.
const RING_ACTIVE: [f32; 4] = [0.30, 0.55, 1.00, 1.0];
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
/// Scrim drawn OVER a window the query doesn't match (dims it out of the way).
const SEARCH_SCRIM_DARK: [f32; 4] = [0.10, 0.11, 0.13, 0.62];
const SEARCH_SCRIM_LIGHT: [f32; 4] = [0.82, 0.84, 0.87, 0.62];
/// The search pill (query readout) background per theme.
const SEARCH_PILL_DARK: [f32; 4] = [0.25, 0.26, 0.30, 0.95];
const SEARCH_PILL_LIGHT: [f32; 4] = [0.97, 0.98, 0.99, 0.94];
/// Pill query text colour per theme.
const SEARCH_TEXT_DARK: [u8; 3] = [236, 238, 241];
const SEARCH_TEXT_LIGHT: [u8; 3] = [28, 30, 34];
/// Pill geometry: nominal width (clamped to the output), height, inner padding, font.
const SEARCH_PILL_W: i32 = 360;
const SEARCH_PILL_H: i32 = 36;
const SEARCH_PILL_PAD: i32 = 14;
const SEARCH_PILL_FONT: f32 = 15.0;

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
    Scene = CropRenderElement<RelocateRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>>,
    /// Backdrop + thumbnail rings.
    Chrome = SolidColorRenderElement,
    /// An unscaled 1:1 surface: Top/Overlay layer chrome (the bar).
    Layer = WaylandSurfaceRenderElement<GlesRenderer>,
    /// Rasterized text and small rasters (the search pill, icons, buttons).
    Text = MemoryRenderBufferRenderElement<GlesRenderer>,
    /// A COPY of a surface that also renders elsewhere this frame (a card or a
    /// thumbnail): re-identified so the damage tracker sees two distinct elements
    /// instead of one element flip-flopping between rects.
    Thumb = ReId<CropRenderElement<RelocateRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>>>,
    /// A flat corner patch of a card, one raster shared by every card.
    Patch = ReId<MemoryRenderBufferRenderElement<GlesRenderer>>,
    /// The blurred backdrop, or one of its corner patches.
    Backdrop = crate::backdrop::BackdropElement,
    /// One band of a card's shadow.
    Shadow = crate::backdrop::ShadowElement,
    /// A per-workspace wallpaper's copy in its card.
    Snapshot = crate::backdrop::SnapshotElement,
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

/// Persistent buffers so every chrome render element keeps a STABLE id across frames
/// (correct damage tracking).
pub struct OverviewChrome {
    backdrop: SolidColorBuffer,
    rings: Vec<SolidColorBuffer>,
    fills: Vec<SolidColorBuffer>,
    /// Type-to-search chrome: one scrim per dimmed non-matching window (grown on
    /// demand), the accent ring behind the selected match, and the query pill's
    /// background. Persistent so their render-element ids stay stable per frame.
    search_scrims: Vec<SolidColorBuffer>,
    search_ring: SolidColorBuffer,
    /// Rounded pill background raster, keyed by (w, h, dark).
    pill_round: Option<((i32, i32, bool), MemoryRenderBuffer)>,
    /// Rounded selection card raster, keyed by (w, h, dark).
    sel_round: Option<((i32, i32, bool), MemoryRenderBuffer)>,
    /// The rounded square an app tile shows while its icon is still loading,
    /// keyed by (theme, buffer scale) so it is as sharp as the icon after it.
    /// One per scale, so screens of different scales do not redraw it in
    /// turn every frame; entries for the other theme are dropped.
    icon_placeholder: Vec<((bool, i32), MemoryRenderBuffer)>,
    /// Full-screen dim while a query is live (GNOME darkens behind results).
    search_dim: SolidColorBuffer,
    /// Flat inverse-rounded corner patches (TL, TR, BL, BR) in the backdrop
    /// colour, for the flat backdrop. Keyed by (radius, colour, buffer scale);
    /// a card's radius changes with its size, so a few are kept.
    corner_rasters: Vec<(PatchKey, [MemoryRenderBuffer; 4])>,
    /// Stable ids for the flat patches, four per card (one raster serves every
    /// card, so each drawn copy needs its own id).
    patch_ids: Vec<Id>,
    /// Base fills behind each card's wallpaper.
    card_fills: Vec<SolidColorBuffer>,
    /// Close-button raster (circle + glyph), keyed by theme. One buffer per
    /// on-screen button so each render element keeps a stable id.
    close_btns: Vec<(bool, MemoryRenderBuffer)>,
}

impl Default for OverviewChrome {
    fn default() -> Self {
        let solids = || {
            (0..WORKSPACE_COUNT)
                .map(|_| SolidColorBuffer::new((0, 0), [0.0; 4]))
                .collect()
        };
        Self {
            backdrop: SolidColorBuffer::new((0, 0), [0.0; 4]),
            rings: solids(),
            fills: solids(),
            search_scrims: Vec::new(),
            search_ring: SolidColorBuffer::new((0, 0), [0.0; 4]),
            pill_round: None,
            sel_round: None,
            icon_placeholder: Vec::new(),
            search_dim: SolidColorBuffer::new((0, 0), [0.0; 4]),
            corner_rasters: Vec::new(),
            patch_ids: Vec::new(),
            card_fills: Vec::new(),
            close_btns: Vec::new(),
        }
    }
}

/// A live window drag inside the overview: press on a window miniature (tile or a
/// thumbnail), cross the slop threshold, drop on a workspace to move it there.
#[derive(Clone)]
pub struct OverviewDrag {
    pub window: Window,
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
}

impl ThumbIds {
    /// The id the thumb copy of `orig` on workspace `ws` renders under: the same
    /// one every frame while the element keeps rendering.
    pub fn id_for(&mut self, ws: usize, orig: &Id) -> Id {
        let key = (ws, orig.clone());
        self.used.insert(key.clone());
        self.ids.entry(key).or_insert_with(Id::new).clone()
    }

    /// End of this output's pass: forget ids whose surfaces did not render.
    /// Retains the live ones; clearing everything once a cap is hit would re-id
    /// every thumb each frame, which is permanent full-strip damage.
    pub fn end_frame(&mut self) {
        self.end_frame_keeping(false);
    }

    /// [`Self::end_frame`], but with `keep_thumbs` the thumbnail strip's ids
    /// (keys below [`KEY_CARD`]) survive a pass that did not draw the strip, so
    /// the strip coming back is not a full repaint of every thumbnail.
    pub fn end_frame_keeping(&mut self, keep_thumbs: bool) {
        let used = &self.used;
        self.ids.retain(|k, _| used.contains(k) || (keep_thumbs && k.0 < KEY_CARD));
        self.used.clear();
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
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
}

impl Default for StageAnim {
    fn default() -> Self {
        Self::settled(HIDDEN)
    }
}

impl StageAnim {
    pub fn settled(stage: usize) -> Self {
        let to = stage.min(APP_GRID);
        Self { from: settled(to), to, start: None, dur: Duration::ZERO }
    }

    /// The stage this motion ends in.
    pub fn target(&self) -> usize {
        self.to
    }

    fn progress(&self, now: Duration) -> f32 {
        match self.start {
            Some(s) if !self.dur.is_zero() => (now.saturating_sub(s).as_secs_f32() / self.dur.as_secs_f32()).min(1.0),
            _ => 1.0,
        }
    }

    /// The weights at `now`.
    pub fn weights(&self, now: Duration) -> Weights {
        let e = ease_out_quad(self.progress(now));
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
    /// to cover. Without `animate` it jumps.
    pub fn retarget(&mut self, to: usize, now: Duration, animate: bool, time: Duration) {
        let to = to.min(APP_GRID);
        let w = self.weights(now);
        let distance = (1.0 - w[to]).clamp(0.0, 1.0);
        if !animate || time.is_zero() || distance < 1e-3 {
            *self = Self::settled(to);
            return;
        }
        *self = Self { from: w, to, start: Some(now), dur: time.mul_f32(distance) };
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
    pub fn is_for(&self, output: &str, size: Size<i32, Logical>, chrome: Chrome, count: usize, active: usize) -> bool {
        self.output == output && self.size == size && self.chrome == chrome && self.count == count && self.active == active
    }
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
    /// Index of the keyboard-selected match among the CURRENT matches (reading order);
    /// clamped when the query changes. Meaningless when `search` is empty.
    pub search_sel: usize,
    /// Cached rasterized query pill (the string + text width it was drawn for, plus
    /// its buffer), so the glyphs re-rasterize only when the query or width changes.
    pub search_pill: Option<(String, i32, MemoryRenderBuffer)>,
    /// Live APP results for the current query (top N, appsearch): drawn as an
    /// icon row under the search pill; when no window matches, they own the
    /// selection and Enter.
    pub search_apps: Vec<crate::appsearch::AppEntry>,
    /// Label raster cache: app display name -> label buffer.
    pub app_label_cache: std::collections::HashMap<String, MemoryRenderBuffer>,
    /// Last insets computed while the overview was SHOWING. `set_overview(false)`
    /// unmaps the dash layers before the first exit frame, so a live computation
    /// would snap the layout to no-dash geometry while the zoom-out still runs —
    /// exit frames read this cache instead (interior mutability: the render path
    /// computes insets through `&TheCore`).
    pub scene_chrome: std::cell::Cell<Chrome>,
    /// The app grid row's cards as last drawn settled, with the output, the
    /// workspace count and the current workspace they were drawn for:
    /// `GridLayout` serves these, so the grid's hit tests and drop outline match
    /// the picture exactly.
    pub grid_cards_drawn: Option<DrawnRow>,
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
            search_pill: None,
            search_apps: Vec::new(),
            app_label_cache: std::collections::HashMap::new(),
            scene_chrome: std::cell::Cell::new(Chrome::default()),
            grid_cards_drawn: None,
        }
    }
}

impl TheCore {
    /// Target stage (ignores any animation still in flight).
    pub fn overview_showing(&self) -> bool {
        self.overview.showing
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
        for l in map
            .layers()
            .filter(|l| l.namespace().starts_with("theshell-dash:"))
        {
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
        Chrome { top, bottom, left, right, strip }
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
            let has_grid = layer_map_for_output(o).layers().any(|l| l.namespace() == GRID_NAMESPACE);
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
        let show_changed = show != self.overview.showing;
        // A context flip ends any accumulate-toward-a-switch wheel session:
        // sub-threshold residue from the overview must not combine with a later
        // desktop Super+scroll into a surprise switch (Kimi review).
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
        self.clear_overview_search(); // a fresh stage starts with no query
        let grid_changed = self.overview.app_grid != (stage == 2);
        self.overview.showing = show;
        self.overview.app_grid = stage == 2;
        if show {
            // The overview never paints the workspace-switch slide: end it here so
            // it neither keeps the frames coming underneath nor reappears mid-flight
            // when the overview closes.
            self.ws_slide = None;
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
        self.overview.anim.retarget(stage as usize, now, animate, time);
        if animate && (!show || stage == 2) {
            // Pointer input stays with the overview until its leave motion is
            // over, and the app grid takes it only once its entry has settled
            // (presses in between are swallowed). Hand the pointer to what is
            // under it then, so a stationary cursor's first click lands.
            let _ = self.loop_handle.insert_source(
                // The motion's own length: a leave that turns a half-done entry
                // around is shorter than a full one.
                smithay::reexports::calloop::timer::Timer::from_duration(
                    self.overview.anim.remaining(now) + Duration::from_millis(20),
                ),
                |_, _, data| {
                    if !data.state.overview_anim_active() {
                        data.state.refresh_pointer_focus();
                    }
                    smithay::reexports::calloop::timer::TimeoutAction::Drop
                },
            );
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
        let lay = layout(geo.size, chrome, n, self.active_workspace, settled(APP_GRID));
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
        i32::try_from(ANIM.mul_f64(crate::scene::animation_scale()).as_millis()).unwrap_or(i32::MAX)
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

    /// GNOME hot corner: shoving the pointer into the top-left corner of the
    /// FIRST output toggles the overview (the workspace pill in the bar is the
    /// same toggle; this is the mouse-slam path). Hysteresis: one toggle per
    /// visit — the pointer must leave a larger re-arm zone before the corner
    /// can fire again, so resting the cursor there doesn't strobe the stage.
    pub fn check_hot_corner(&mut self, pos: smithay::utils::Point<f64, smithay::utils::Logical>) {
        const TRIGGER: f64 = 2.0; // pointer pressed into the corner pixel-ish zone
        const REARM: f64 = 48.0; // must retreat this far before the next trigger

        let Some(geo) = self
            .space
            .outputs()
            .next()
            .cloned()
            .and_then(|o| self.space.output_geometry(&o))
        else {
            return;
        };
        let dx = pos.x - geo.loc.x as f64;
        let dy = pos.y - geo.loc.y as f64;

        if self.hot_corner_inside {
            // Negative = the pointer is on another output entirely; that
            // re-arms too (and must never TRIGGER, below).
            if dx > REARM || dy > REARM || dx < 0.0 || dy < 0.0 {
                self.hot_corner_inside = false;
            }
            return;
        }
        if (0.0..=TRIGGER).contains(&dx) && (0.0..=TRIGGER).contains(&dy) {
            self.hot_corner_inside = true;
            // The system modal owns ALL input while up — no stage flips under it.
            if self.modal.as_ref().is_some_and(|s| s.alive()) {
                return;
            }
            // Grabbed pointer (window move/resize) = the user is dragging, not
            // asking for the overview.
            if self.seat.get_pointer().is_some_and(|p| p.is_grabbed()) {
                return;
            }
            if self.overview_stage() != 0 {
                self.set_overview_stage(0, true);
            } else {
                self.set_overview_stage(1, true);
            }
            self.queue_redraw();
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
    }

    /// Enter the WINDOW_PICKER (`true`) or leave to HIDDEN (`false`). Entering
    /// while the app grid shows, or leaving while hidden, changes nothing.
    pub fn set_overview(&mut self, show: bool, animate: bool) {
        if show == self.overview.showing {
            return;
        }
        self.set_overview_stage(u32::from(show), animate);
    }

    /// Reset type-to-search to idle (no query, no selection, drop the cached pill).
    pub fn clear_overview_search(&mut self) {
        self.overview.search.clear();
        self.overview.search_sel = 0;
        self.overview.search_pill = None;
        self.overview.search_apps.clear();
        // Labels churn with every query, so they go each search session. Icons
        // repeat heavily and their cache has its own bound.
        self.overview.app_label_cache.clear();
    }

    /// Called after the query string changed: the selection snaps back to the first
    /// (top) result, GNOME-style, and the frame is redrawn.
    pub fn overview_search_changed(&mut self) {
        self.overview.search_sel = 0;
        // Refresh the app results row (the .desktop scan is a few ms of dirent
        // walking — fine per keystroke; icon rasters are cached separately).
        let q = self.overview.search.trim().to_string();
        self.overview.search_apps = if q.chars().count() >= 2 {
            crate::appsearch::top_matches(&q, 5)
        } else {
            Vec::new()
        };
        self.queue_redraw();
    }

    /// The active-workspace windows matching the current query, in reading order
    /// (row-major spread order). Empty query yields no navigation set.
    ///
    /// Output-INDEPENDENT on purpose: it mirrors `spread_windows`' window set + order
    /// (Space order, alive, has a location) WITHOUT the per-output geometry, so the
    /// index into this list always matches the rendered selection even on a multi-output
    /// setup. The query filters on title/app_id only — never geometry.
    fn overview_match_windows(&self) -> Vec<Window> {
        if self.overview.search.is_empty() {
            return Vec::new();
        }
        let query = self.overview.search.to_lowercase();
        self.space
            .elements()
            .filter(|w| w.alive())
            .filter(|w| self.space.element_location(w).is_some())
            .filter(|w| window_matches(w, &query))
            .cloned()
            .collect()
    }

    /// Move the search selection by `delta` (wrapping) among the current matches.
    pub fn overview_move_selection(&mut self, delta: i32) {
        // Windows own the selection when any match; otherwise the APP row does.
        let mut n = self.overview_match_windows().len();
        if n == 0 {
            n = self.overview.search_apps.len();
        }
        if n == 0 {
            return;
        }
        self.overview.search_sel = wrap_sel(self.overview.search_sel, delta, n);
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
            if !self.overview.search_apps.is_empty() {
                let idx = self.overview.search_sel.min(self.overview.search_apps.len() - 1);
                let app = self.overview.search_apps[idx].clone();
                // Not during a logout (see input.rs: the teardown snapshot is final).
                if self.shutdown_fade_started.is_none() {
                    crate::appsearch::launch(&app, self.socket_name.as_os_str());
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
        Self { x: self.x + dx, y: self.y + dy, ..self }
    }

    /// Scaled by `s` about its own centre.
    fn scaled(self, s: f32) -> Self {
        let (w, h) = (self.w * s, self.h * s);
        Self { x: self.x + (self.w - w) / 2.0, y: self.y + (self.h - h) / 2.0, w, h }
    }

    /// Scaled by `s` about the point (`cx`, `cy`).
    fn scaled_about(self, s: f32, cx: f32, cy: f32) -> Self {
        Self { x: cx + (self.x - cx) * s, y: cy + (self.y - cy) * s, w: self.w * s, h: self.h * s }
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
    /// Which card is the current workspace.
    pub active: usize,
    /// One thumbnail per workspace, in workspace order (empty without a strip).
    pub thumbs: Vec<Rectangle<i32, Logical>>,
    /// The thumbnail strip's opacity.
    pub strip_alpha: f32,
    /// How far the current workspace's windows are spread out: 0 where they
    /// are on the desktop (scaled into the card), 1 the exposé.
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
    /// The current workspace's card.
    pub fn tile(&self) -> Rectangle<i32, Logical> {
        self.cards[self.active]
    }

    /// A card's corner radius: GNOME's 30 px scaled with the card, at least 8 px,
    /// none on the desktop.
    pub fn radius(&self, card: Rectangle<i32, Logical>, full: Size<i32, Logical>) -> i32 {
        if full.w <= 0 {
            return 0;
        }
        let r = (CARD_RADIUS * card.size.w as f32 / full.w as f32).max(CARD_RADIUS_MIN) * self.rounding;
        (r.round() as i32).min(card.size.w / 2).min(card.size.h / 2).max(0)
    }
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
        let search = RectF::new(((w - pill_w) / 2.0).floor(), top + sp, pill_w, SEARCH_PILL_H as f32);
        let search_bottom = search.y + search.h;
        // The bottom the picker's card keeps clear: a dash or bottom bar, or the
        // room GNOME's dash would take.
        let reserve = (chrome.bottom.max(0) as f32).max((h * DASH_STANDIN_RATIO).round());
        let box_bottom = (h - reserve - sp).max(search_bottom + sp + 1.0);
        let band = |extent: f32| if n == 0 { 0.0 } else { (extent * 0.06).clamp(40.0, 88.0).floor() };
        let inner_w = (w - left - right).max(1.0);
        let vertical = chrome.strip.vertical();
        let on_left = chrome.strip == StripEdge::Left;

        let (picker, picker_step, thumb_first, thumb_step, strip_centre, strip_depth);
        if !vertical {
            let strip_h = band(h);
            let strip_top = search_bottom + sp;
            let box_top = if n > 0 { strip_top + strip_h + sp } else { search_bottom + sp };
            let box_h = (box_bottom - box_top).max(1.0);
            let (cw, ch) = fit(w, h, inner_w - 2.0 * min_sp, box_h);
            picker = RectF::new(left + (inner_w - cw) / 2.0, box_top + (box_h - ch) / 2.0, cw, ch);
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
            thumb_first = RectF::new(avail_x + (avail_w - total) / 2.0, strip_top + (strip_h - thh) / 2.0, thw, thh);
            thumb_step = thw + gap;
            strip_centre = (avail_x + avail_w / 2.0, strip_top + strip_h / 2.0);
            strip_depth = strip_h;
        } else {
            let col_w = band(w);
            let col_x = if on_left { left + sp } else { w - right - sp - col_w };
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
            picker = RectF::new(box_x + (box_w - cw) / 2.0, box_top + (box_h - ch) / 2.0, cw, ch);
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
            thumb_first = RectF::new(col_x + (col_w - thw) / 2.0, box_top + (box_h - total) / 2.0, thw, thh);
            thumb_step = thh + gap;
            strip_centre = (col_x + col_w / 2.0, box_top + box_h / 2.0);
            strip_depth = col_w;
        }

        // The app grid's row: every card fits (GNOME's FitMode.ALL), as a group
        // centred under the search field.
        let row = RectF::new(left, search_bottom + sp, inner_w, (work_h * SMALL_WORKSPACE_RATIO).round().max(1.0));
        let body_top = row.y + row.h + sp;
        let nf = m as f32;
        let avail = (row.w - min_sp * (nf + 1.0)).max(1.0);
        let mut cw = avail / nf;
        let mut ch = cw * h / w;
        if ch > row.h {
            ch = row.h;
            cw = ch * w / h;
        }
        let x1 = row.x + min_sp + ((avail - cw * nf) / 2.0).max(0.0);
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
    fn card(&self, stage: usize, i: usize) -> RectF {
        let d = i as f32 - self.active as f32;
        let base = match stage {
            HIDDEN => {
                let step = if self.vertical { self.h } else { self.w } + WORKSPACE_MIN_SPACING;
                self.along(RectF::new(0.0, 0.0, self.w, self.h), d * step)
            }
            WINDOW_PICKER => self.along(self.picker, d * self.picker_step),
            _ => self.grid_first.offset(i as f32 * self.grid_step, 0.0),
        };
        if i == self.active {
            base
        } else {
            base.scaled(WORKSPACE_INACTIVE_SCALE)
        }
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
                    RectF { y: -(base.h + ring), ..base }
                } else if self.on_left {
                    RectF { x: -(base.w + ring), ..base }
                } else {
                    RectF { x: self.w + ring, ..base }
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
pub fn layout(full: Size<i32, Logical>, chrome: Chrome, workspaces: usize, active: usize, w: Weights) -> OverviewLayout {
    let g = Geo::new(full, chrome, workspaces, active);
    let cards = (0..g.m)
        .map(|i| blend_rect(w, [g.card(HIDDEN, i), g.card(WINDOW_PICKER, i), g.card(APP_GRID, i)]).round())
        .collect();
    let thumbs = (0..workspaces)
        .map(|i| blend_rect(w, [g.thumb(HIDDEN, i), g.thumb(WINDOW_PICKER, i), g.thumb(APP_GRID, i)]).round())
        .collect();
    let shift_away = (g.h - g.body_top).max(0.0);
    OverviewLayout {
        cards,
        active: g.active,
        thumbs,
        strip_alpha: blend(w, [0.0, 1.0, 0.0]),
        spread: blend(w, [0.0, 1.0, 0.0]),
        pill_alpha: blend(w, [0.0, 1.0, 0.0]),
        grid_alpha: blend(w, [0.0, 0.0, 1.0]),
        grid_shift: blend(w, [shift_away, shift_away, 0.0]).round() as i32,
        rounding: blend(w, [0.0, 1.0, 1.0]),
        visible: blend(w, [0.0, 1.0, 1.0]),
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
fn best_columns(n: i32, score: impl Fn(i32) -> f32) -> i32 {
    (1..=n)
        .max_by(|a, b| {
            score(*a)
                .partial_cmp(&score(*b))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(a.cmp(b))
        })
        .unwrap_or(1)
}

pub fn spread_rects(
    avail: Rectangle<i32, Logical>,
    sizes: &[Size<i32, Logical>],
) -> Vec<Rectangle<i32, Logical>> {
    let n = sizes.len() as i32;
    if n == 0 || avail.size.w <= 0 || avail.size.h <= 0 {
        return Vec::new();
    }
    // Pick the column count that keeps the miniatures BIGGEST instead of always
    // taking ceil(sqrt(n)): on a wide output three windows fit one row at ~1/3
    // scale, where the square grid gave a half-empty second row and quarter-size
    // tiles (user report: "when there is more than 2 it makes them super tiny").
    // Score = mean of the per-window fit scales, which is what the eye reads as
    // "how big are the previews".
    let cell_metrics = |cols: i32| {
        let rows = (n + cols - 1) / cols;
        let gap_x = SPREAD_GAP.min(avail.size.w / (cols + 1));
        let gap_y = SPREAD_GAP.min(avail.size.h / (rows + 1));
        let cell_w = ((avail.size.w - (cols + 1) * gap_x) / cols).max(1);
        let cell_h = ((avail.size.h - (rows + 1) * gap_y) / rows).max(1);
        (rows, gap_x, gap_y, cell_w, cell_h)
    };
    let cols = best_columns(n, |c| {
        let (_, _, _, cw, ch) = cell_metrics(c);
        let total: f32 = sizes
            .iter()
            .map(|sz| {
                (cw as f32 / sz.w.max(1) as f32)
                    .min(ch as f32 / sz.h.max(1) as f32)
                    .min(1.0)
            })
            .sum();
        total / n as f32
    });
    let (rows, gap_x, gap_y, cell_w, cell_h) = cell_metrics(cols);
    // (Gaps shrink before cells do — see cell_metrics: a pathological (tiny) area
    // must not push cells outside `avail`.)

    sizes
        .iter()
        .enumerate()
        .map(|(i, sz)| {
            let i = i as i32;
            let (row, col) = (i / cols, i % cols);
            // Centre the last (possibly short) row.
            let in_row = if row == rows - 1 { n - row * cols } else { cols };
            let row_w = in_row * cell_w + (in_row - 1) * gap_x;
            let x0 = avail.loc.x + ((avail.size.w - row_w) / 2).max(0);
            let cell = Rectangle::<i32, Logical>::new(
                (
                    x0 + col * (cell_w + gap_x),
                    avail.loc.y + gap_y + row * (cell_h + gap_y),
                )
                    .into(),
                (cell_w, cell_h).into(),
            );
            let (w, h) = (sz.w.max(1) as f32, sz.h.max(1) as f32);
            let s = (cell.size.w as f32 / w)
                .min(cell.size.h as f32 / h)
                .min(1.0);
            let (dw, dh) = (
                ((w * s) as i32).clamp(1, avail.size.w),
                ((h * s) as i32).clamp(1, avail.size.h),
            );
            // Final belt: whatever the cell math did, the rect stays inside `avail`.
            let x = (cell.loc.x + (cell.size.w - dw) / 2)
                .clamp(avail.loc.x, (avail.loc.x + avail.size.w - dw).max(avail.loc.x));
            let y = (cell.loc.y + (cell.size.h - dh) / 2)
                .clamp(avail.loc.y, (avail.loc.y + avail.size.h - dh).max(avail.loc.y));
            Rectangle::new((x, y).into(), (dw, dh).into())
        })
        .collect()
}

/// `r` (in the frame of `from`) at the same place in `to`.
fn map_rect(r: Rectangle<i32, Logical>, from: Rectangle<i32, Logical>, to: Rectangle<i32, Logical>) -> RectF {
    let sx = to.size.w as f32 / from.size.w.max(1) as f32;
    let sy = to.size.h as f32 / from.size.h.max(1) as f32;
    RectF::new(
        to.loc.x as f32 + (r.loc.x - from.loc.x) as f32 * sx,
        to.loc.y as f32 + (r.loc.y - from.loc.y) as f32 * sy,
        r.size.w as f32 * sx,
        r.size.h as f32 * sy,
    )
}

/// The current workspace's windows on `output` with the rects they are drawn at
/// for stage weights `w`: each is a blend of where it sits on the desktop, scaled
/// into the current card, and its exposé cell, moved with the card. Back-to-front
/// (Space order); iterate reversed for front-to-back element order. Exposé cells
/// are laid out in the settled picker card and carried along, so they never drift
/// while the card moves.
pub fn spread_windows(
    state: &TheCore,
    full: Size<i32, Logical>,
    origin: Point<i32, Logical>,
    w: Weights,
    output: Option<&Output>,
) -> Vec<(Window, Rectangle<i32, Logical>)> {
    // Per-output workspace count, so this agrees with what the renderer drew on THIS
    // screen. A strip-less screen reclaims the strip band, which moves the card.
    let ws_count = output
        .map(|o| state.workspaces_for_output(o))
        .unwrap_or_else(|| state.workspaces.len());
    let lay = layout(full, state.overview_chrome(), ws_count, state.active_workspace, w);
    let card = lay.tile();
    let picker = lay.picker_card;
    let screen = Rectangle::<i32, Logical>::from_size(full);
    // ONLY this output's windows. The overview is drawn once per output, so
    // spreading the whole space here put a miniature of every window on every
    // screen — one terminal became three, one per monitor (triple-head report).
    let on_output: Vec<&Window> = match output {
        // OWNERSHIP, not overlap. `elements_for_output` returns every window that
        // TOUCHES the output, which is right for compositing (a window straddling two
        // screens must be drawn on both) and wrong here: with edge-adjacent monitors a
        // window that pokes a pixel over the boundary appeared as a second copy of
        // itself in the neighbour's overview (user report: windows from the top screen
        // cloned onto the main one). One window, one owner: the screen its centre is on.
        Some(o) => state
            .space
            .elements()
            .filter(|w| state.output_name_for_window(w) == o.name())
            .collect(),
        None => state.space.elements().collect(),
    };
    let windows: Vec<(Window, Rectangle<i32, Logical>)> = on_output
        .into_iter()
        .filter(|w| w.alive())
        .filter_map(|w| {
            // OUTPUT-LOCAL scene rect: element locations are global, the morph
            // target (spread cell) is output-local — without folding the view
            // origin in, every zoom's first frames rendered windows displaced by
            // the output's global position (triple-head report: "windows move
            // down-right first, then into position").
            let loc = state.space.element_location(w)? - origin;
            Some((w.clone(), Rectangle::new(loc, w.geometry().size)))
        })
        .collect();
    // Cells are handed out in READING order of where the windows actually are on
    // screen, so a window on the left stays on the left. Space order is STACKING
    // order, which made the miniatures swap places on every raise (user report:
    // "it swaps their places"). Rows are banded by half the median height so
    // roughly-aligned windows sort left-to-right rather than by a few stray px.
    let mut windows = windows;
    let band = {
        let mut hs: Vec<i32> = windows.iter().map(|(_, r)| r.size.h.max(1)).collect();
        hs.sort_unstable();
        (hs.get(hs.len() / 2).copied().unwrap_or(1) / 2).max(1)
    };
    windows.sort_by_key(|(_, r)| {
        let cx = r.loc.x + r.size.w / 2;
        let cy = r.loc.y + r.size.h / 2;
        (cy.div_euclid(band), cx)
    });
    let sizes: Vec<Size<i32, Logical>> = windows.iter().map(|(_, r)| r.size).collect();
    let cells = spread_rects(picker, &sizes);
    let s = lay.spread;
    windows
        .into_iter()
        .zip(cells)
        .map(|((win, scene), cell)| {
            let at_home = map_rect(scene, screen, card);
            let in_cell = map_rect(cell, picker, card);
            let r = RectF::new(
                at_home.x + (in_cell.x - at_home.x) * s,
                at_home.y + (in_cell.y - at_home.y) * s,
                at_home.w + (in_cell.w - at_home.w) * s,
                at_home.h + (in_cell.h - at_home.h) * s,
            );
            (win, r.round())
        })
        .collect()
}

/// A window's lowercased search haystack: `"<title> <app_id>"`. Empty for a window
/// with no toplevel metadata. Read straight from the xdg toplevel state (same source
/// as the Windows1 snapshot).
pub fn window_search_text(window: &Window) -> String {
    let Some(toplevel) = window.toplevel() else {
        return String::new();
    };
    let (title, app_id) =
        smithay::wayland::compositor::with_states(toplevel.wl_surface(), |states| {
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
        });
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
/// Tested against the picture on screen, not the settled one the rest of the hit
/// testing uses. A miniature is large and moves a little, so aiming at where it
/// will settle is fine; a close button is small and moves the whole way, so during
/// the entry the settled button sat under the pointer while nothing was drawn
/// there: a click closed a window with no button visible.
pub fn close_button_at(
    state: &TheCore,
    full: Size<i32, Logical>,
    origin: Point<i32, Logical>,
    pos: Point<f64, Logical>,
    output: Option<&Output>,
) -> Option<Window> {
    if full.w <= 0 || full.h <= 0 {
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
    spread_windows(state, full, origin, w, output)
        .into_iter()
        .find(|(_, dest)| close_button_rect(*dest).is_some_and(|r| r.contains(p)))
        .map(|(w, _)| w)
}

/// What a click at `pos` lands on, tested against the SETTLED window picker:
/// the motion is 250 ms, so clicks meaningfully target the final geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewHit {
    Thumb(usize),
    Tile,
    Backdrop,
    /// The search field: a click there does nothing. It neither switches to a
    /// neighbour drawn behind it nor leaves the overview.
    Ignore,
}

/// `chrome` lays the overview out (the layout output's, on every screen);
/// `bands` are the bars of the screen the click is on (see
/// [`TheCore::bar_bands_of`]). `include_peeks`: the neighbour cards beside the
/// current one count as targets (they switch to their workspace, and take
/// dropped windows). Only while the picker is the stage on this screen, or a
/// hit maps to a card not drawn there.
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
    let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
    for (i, r) in lay.thumbs.iter().enumerate() {
        if r.contains(p) {
            return OverviewHit::Thumb(i);
        }
    }
    if lay.search.contains(p) {
        return OverviewHit::Ignore;
    }
    if include_peeks && workspaces > 0 && peek_target_at(full, bands, &lay, p) {
        for (i, r) in lay.cards.iter().enumerate() {
            if i != lay.active && r.contains(p) {
                return OverviewHit::Thumb(i);
            }
        }
    }
    if lay.tile().contains(p) {
        OverviewHit::Tile
    } else {
        OverviewHit::Backdrop
    }
}

/// Can a neighbour card take a click at `p`? Only where it is on screen and not
/// behind something drawn in front of it. With the strip on a side the
/// neighbours above and below run behind the search field and the bars, and a
/// click there belongs to those, never to the card. The bars' own surfaces take
/// their clicks before the overview sees them; the whole bands of this
/// screen's bars (`bands`) are left out here as well, so a click on a dock's
/// transparent edge does not switch workspaces.
fn peek_target_at(full: Size<i32, Logical>, bands: Chrome, lay: &OverviewLayout, p: Point<i32, Logical>) -> bool {
    let (top, bottom) = (bands.top.max(0), bands.bottom.max(0));
    let (left, right) = (bands.left.max(0), bands.right.max(0));
    let open_size = ((full.w - left - right).max(0), (full.h - top - bottom).max(0));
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

/// The WINDOW whose miniature sits under `pos` in the settled overview, if any:
/// a spread cell (active workspace) or a point inside a thumbnail (any workspace;
/// stashed windows hit-test topmost-first against their stashed rects). Drives the
/// drag's grab and its drop feedback.
pub fn window_at(
    state: &TheCore,
    full: Size<i32, Logical>,
    origin: Point<i32, Logical>,
    pos: Point<f64, Logical>,
    output: Option<&Output>,
) -> Option<(Window, usize)> {
    if full.w <= 0 || full.h <= 0 {
        return None;
    }
    // Per-output workspace count, so this agrees with what the renderer drew on THIS
    // screen. A strip-less screen reclaims the strip band, which moves the tile.
    let ws_count = output
        .map(|o| state.workspaces_for_output(o))
        .unwrap_or_else(|| state.workspaces.len());
    let lay = layout(full, state.overview_chrome(), ws_count, state.active_workspace, settled(WINDOW_PICKER));

    // Thumbnails first (they sit above the spread in z, though they never overlap).
    for (i, th) in lay.thumbs.iter().enumerate() {
        let Some(sp) = unmap_point(*th, full, pos) else { continue };
        if i == state.active_workspace {
            // The active thumb RENDERS as a blank framed panel (its content is the
            // spread); hit-testing windows there would create invisible drag targets.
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

    // Spread cells never overlap; scan front-to-back anyway for determinism.
    let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
    spread_windows(state, full, origin, settled(WINDOW_PICKER), output)
        .into_iter()
        .rev()
        .find(|(_, r)| r.contains(p))
        .map(|(w, _)| (w, state.active_workspace))
}

// --- rendering -----------------------------------------------------------------------

/// Is `surface` the live system modal (the-prompt)? Frame builders leave it out of
/// their own layer passes because [`modal_elements`] draws it on top of everything.
pub(crate) fn is_live_modal(state: &TheCore, surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) -> bool {
    state.modal.as_ref().is_some_and(|m| m.alive() && m == surface)
}

/// Is a layer with `namespace` the app grid client while the overview is not
/// showing the app grid? It stays mapped for a moment after a hide while the
/// overview fades it out, and no other scene may draw it then.
pub(crate) fn grid_put_away(state: &TheCore, namespace: &str) -> bool {
    namespace == GRID_NAMESPACE && !state.overview.app_grid
}

/// The live system modal's surface tree and popups, if it is mapped on `output`.
///
/// Every frame builder (udev, winit, captures) puts these first, under only the
/// cursor, and every layer pass skips the modal via [`is_live_modal`]. So nothing
/// else can be drawn over the prompt while it is up: not another client's Overlay
/// layer or popup, not a fullscreen window, not the overview or the shell chrome.
pub(crate) fn modal_elements<R>(
    state: &TheCore,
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
    let Some(layer) = map.layer_for_surface(modal, smithay::desktop::WindowSurfaceType::TOPLEVEL) else {
        return out;
    };
    let Some(g) = map.layer_geometry(layer) else {
        return out;
    };
    surface_tree_with_popups(renderer, layer.wl_surface(), g.loc, 1.0, oscale, &mut out);
    out
}

/// One surface's rendered tree PLUS its xdg popups, popups on top (front-to-back
/// element order). Without the popups an open menu would vanish from the shrunken
/// scene — and for chrome layers it would stay HIT-TESTABLE (chrome_surface_under
/// uses WindowSurfaceType::ALL) while invisible.
fn surface_tree_with_popups<R>(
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
    for (popup, offset) in smithay::desktop::PopupManager::popups_for_surface(surface) {
        let ploc = loc + offset - popup.geometry().loc;
        out.extend(render_elements_from_surface_tree(
            renderer,
            popup.wl_surface(),
            ploc.to_physical_precise_round(oscale),
            oscale,
            alpha,
            Kind::Unspecified,
        ));
    }
    out.extend(render_elements_from_surface_tree(
        renderer,
        surface,
        loc.to_physical_precise_round(oscale),
        oscale,
        alpha,
        Kind::Unspecified,
    ));
}

/// Collect one window's surface-tree elements at scene position `loc` (its Space /
/// stash location, geometry-adjusted).
fn window_elements<R>(
    renderer: &mut R,
    window: &Window,
    loc: Point<i32, Logical>,
    alpha: f32,
    oscale: f64,
    out: &mut Vec<WaylandSurfaceRenderElement<R>>,
) where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
    let Some(surface) = window.toplevel().map(|t| t.wl_surface().clone()) else {
        return;
    };
    let loc = loc - window.geometry().loc;
    surface_tree_with_popups(renderer, &surface, loc, alpha, oscale, out);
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
fn stashed_scene<R>(
    renderer: &mut R,
    stashed: &[(Window, Point<i32, Logical>)],
    origin: Point<i32, Logical>,
    alpha: f32,
    oscale: f64,
    own: &dyn Fn(&Window, Point<i32, Logical>) -> bool,
) -> Vec<WaylandSurfaceRenderElement<R>>
where
    R: Renderer + ImportAll,
    R::TextureId: Clone + 'static,
{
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
    for kind in [WlrLayer::Bottom, WlrLayer::Background] {
        for l in map.layers().rev().filter(|l| l.layer() == kind) {
            let Some(g) = map.layer_geometry(l) else {
                continue;
            };
            surface_tree_with_popups(renderer, l.wl_surface(), g.loc, alpha, oscale, out);
        }
    }
}

/// Wrap a full-output scene into `dest`: uniform-scale about the origin, translate to
/// the destination, crop to `dest` within `clip`. The destination keeps the output
/// aspect by construction ([`layout`]), so x/y scales are equal up to rounding.
fn wrap_into(
    elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>>,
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

type Wrapped = CropRenderElement<RelocateRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>>>;

fn wrapped(
    elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>>,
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
    elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>>,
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
pub fn app_row_rects(full: Size<i32, Logical>, row_top: i32, n: usize) -> Vec<Rectangle<i32, Logical>> {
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

impl TheCore {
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
        let lay = layout(full, chrome, ws_count, self.active_workspace, settled(WINDOW_PICKER));
        let rects = app_row_rects(full, lay.picker_card.loc.y + 12, self.overview.search_apps.len());
        let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
        rects.iter().position(|r| r.contains(p))
    }
}

/// Rasterize a rounded rectangle into premultiplied RGBA (the same contract as
/// the text/icon buffers), with ~1px antialiased corners. Pure math — no
/// dependencies — and only run when a cached size/color goes stale.
/// A close button: filled circle with a centred ×, premultiplied RGBA. Drawn
/// rather than themed so it needs no icon lookup and reads on any wallpaper.
fn close_button_rgba(d: i32, dark: bool) -> Vec<u8> {
    let bg = if dark {
        [0.16, 0.16, 0.18, 0.92]
    } else {
        [0.95, 0.95, 0.97, 0.94]
    };
    let fg: [f32; 3] = if dark { [0.93, 0.93, 0.95] } else { [0.15, 0.15, 0.17] };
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

fn rounded_rect_rgba(w: i32, h: i32, radius: f32, color: [f32; 4]) -> Vec<u8> {
    let mut out = vec![0u8; (w.max(1) * h.max(1) * 4) as usize];
    let r = radius.min(w as f32 / 2.0).min(h as f32 / 2.0).max(0.0);
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let dx = (r - fx).max(fx - (w as f32 - r)).max(0.0);
            let dy = (r - fy).max(fy - (h as f32 - r)).max(0.0);
            let d = (dx * dx + dy * dy).sqrt();
            let cov = if r > 0.0 { (r - d + 0.5).clamp(0.0, 1.0) } else { 1.0 };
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
            let fx = if flip_x { x as f32 + 0.5 } else { rf - (x as f32 + 0.5) };
            let fy = if flip_y { y as f32 + 0.5 } else { rf - (y as f32 + 0.5) };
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
/// ([`TheCore::ws_slide_tick`]) before choosing the scene, so this never has to.
pub fn slide_elements(
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    output: &Output,
) -> Vec<OverviewElement> {
    let Some(out_geo) = state.space.output_geometry(output) else {
        return Vec::new();
    };
    let Some(slide) = state.ws_slide.as_ref() else {
        return Vec::new();
    };
    let visible = slide.visible(std::time::Instant::now());
    let oscale = output.current_scale().fractional_scale();
    let full = out_geo.size;
    // Each screen slides along ITS OWN strip's axis: with per-output bars a side
    // screen may have a top strip while the primary has a column.
    let vertical = state.strip_edge_for(output).vertical();
    // Window/stash locations are GLOBAL Space coordinates; the overview's
    // composition frame is OUTPUT-LOCAL — subtract the output origin at the
    // SOURCE (each element's location), never by shifting the dest rect: dest
    // doubles as wrap_into's crop target, and a shifted dest mis-clips the
    // scene on any output with a nonzero global position.
    let origin = out_geo.loc;
    // Along the strip's axis: sideways under a top strip, up/down under a side
    // strip, so the desktop moves the way the overview's thumbnails are laid out.
    // A higher workspace sits to the right (or below).
    let extent = if vertical { full.h } else { full.w } as f64;
    let active_id = state.workspaces.get(state.active_workspace).map(|w| w.stable_id);
    let own_name = output.name();

    let mut out: Vec<OverviewElement> = Vec::new();

    // 1. Bars/notifications (Top + Overlay layers) — static, above the glide. The
    //    bars slide out as a fullscreen workspace slides in, and back as it leaves.
    {
        let bars_hidden = crate::barhide::hidden(state, output);
        let map = layer_map_for_output(output);
        for kind in [WlrLayer::Overlay, WlrLayer::Top] {
            // The modal is drawn on top by the frame builder (`modal_elements`).
            for l in map
                .layers()
                .rev()
                .filter(|l| l.layer() == kind && !is_live_modal(state, l.wl_surface()) && !grid_put_away(state, l.namespace()))
            {
                let Some(g) = map.layer_geometry(l) else {
                    continue;
                };
                let (loc, fade) = if kind == WlrLayer::Top {
                    if bars_hidden >= 1.0 {
                        continue;
                    }
                    crate::barhide::place(l, g, full, bars_hidden)
                } else {
                    (g.loc, 1.0)
                };
                let mut elems = Vec::new();
                surface_tree_with_popups(renderer, l.wl_surface(), loc, fade, oscale, &mut elems);
                out.extend(elems.into_iter().map(OverviewElement::Layer));
            }
        }
    }

    // 2. Each workspace on screen, shifted by its offset and cropped to its own
    //    screen-sized tile, so neighbours never overlap.
    for (id, off) in visible {
        let shift = (off * extent).round() as i32;
        let dest = if vertical {
            Rectangle::new((0, shift).into(), full)
        } else {
            Rectangle::new((shift, 0).into(), full)
        };
        let elems = if Some(id) == active_id {
            // The live Space: back-to-front, the element list wants front-to-back.
            let mut elems = Vec::new();
            let windows: Vec<(Window, Point<i32, Logical>)> = state
                .space
                .elements()
                .rev()
                .map(|w| {
                    let loc = state.space.element_location(w).unwrap_or_default() - origin;
                    (w.clone(), loc)
                })
                .collect();
            for (w, loc) in windows {
                window_elements(renderer, &w, loc, 1.0, oscale, &mut elems);
            }
            elems
        } else if let Some(ws) = state.workspaces.iter().find(|w| w.stable_id == id) {
            stashed_scene(
                renderer,
                &ws.stashed,
                origin,
                1.0,
                oscale,
                &|w, loc| state.stash_belongs_to(w, loc, &own_name),
            )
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
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    for_capture: bool,
) -> Vec<OverviewElement> {
    let Some(out_geo) = state.space.output_geometry(output) else {
        return Vec::new();
    };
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
    let lay = layout(full, chrome, ws_count, state.active_workspace, weights);
    if weights == settled(APP_GRID) && ws_count > 0 {
        let fresh = state.overview.grid_cards_drawn.as_ref().is_some_and(|d| {
            d.is_for(&own_name, full, chrome, ws_count, state.active_workspace) && d.cards == lay.cards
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
    let ring_idle = if dark { RING_IDLE_DARK } else { RING_IDLE_LIGHT };
    let fill = if dark { FILL_DARK } else { FILL_LIGHT };
    // The blurred backdrop, blurred again only when the wallpaper, the mode or the
    // strength changed; `None` draws the flat one.
    let backdrop = crate::backdrop::prepare(state, renderer, output);
    let target_dim = if dark { BACKDROP_DIM_DARK } else { BACKDROP_DIM_LIGHT };
    let dim = 1.0 + (target_dim - 1.0) * lay.visible;

    let mut out: Vec<OverviewElement> = Vec::new();

    // This output's copy ids, out of the state for the frame and back in after it.
    // Tables of screens that are gone are dropped here as well.
    {
        let space = &state.space;
        state
            .overview
            .thumb_ids
            .retain(|name, _| space.outputs().any(|o| o.name() == *name));
    }
    let mut ids = state.overview.thumb_ids.remove(&own_name).unwrap_or_default();

    // 0. The drag ghost, above everything: the dragged window's miniature following
    //    the cursor at thumbnail scale (translucent — it's a proposal, not a window).
    if let Some(drag) = state.overview.drag.clone() {
        // `drag.pos` is output-LOCAL to `drag.output`; drawing it on any other output
        // puts a second ghost at the same local coordinates on a different screen.
        if drag.started && drag.window.alive() && drag.output == own_name {
            let gs = if full.w > 0 {
                (lay.thumbs.first().map(|t| t.size.w).unwrap_or(160) as f64 / full.w as f64).max(0.05)
            } else {
                0.1
            };
            let gsize = drag.window.geometry().size;
            let dest = Rectangle::<i32, Logical>::new(
                (
                    (drag.pos.x - gsize.w as f64 * gs / 2.0) as i32,
                    (drag.pos.y - gsize.h as f64 * gs / 2.0) as i32,
                )
                    .into(),
                (
                    ((gsize.w as f64 * gs) as i32).max(1),
                    ((gsize.h as f64 * gs) as i32).max(1),
                )
                    .into(),
            );
            let mut elems = Vec::new();
            window_elements(renderer, &drag.window, (0, 0).into(), 0.85, oscale, &mut elems);
            // The window tree renders at its own origin; wrap_into maps a FULL-scene
            // rect, so hand it a pseudo-full of the window's size. A copy: the same
            // window is also drawn in its card this frame.
            wrap_into_reid(elems, gsize, dest, None, oscale, KEY_GHOST, &mut ids, &mut out);
        }
    }
    // The workspace a started drag currently hovers (its ring lights up as the drop target).
    // The bands take this output's layer map, which no one holds yet here.
    let dragging_here = state.overview.drag.as_ref().is_some_and(|d| d.started && d.output == own_name);
    let bands = if dragging_here { state.bar_bands_of(Some(output)) } else { chrome };
    let drop_target = state
        .overview
        .drag
        .as_ref()
        .filter(|d| d.started && d.output == own_name)
        .and_then(|d| match hit(full, d.pos, ws_count, state.active_workspace, chrome, bands, picker_here) {
            OverviewHit::Thumb(i) => Some(i),
            _ => None,
        });

    // 1. The bar (Top/Overlay layer chrome), unscaled above everything — INCLUDING
    //    its open popovers, which stay hit-testable in the overview and so must stay
    //    visible too. The app grid client fades in and its body slides up from the
    //    bottom of the screen with the stage motion (GNOME moves the app display
    //    from below with its opacity); its top part, with the search field over
    //    the compositor's, only fades.
    {
        // Over a fullscreen window the bars slide back in with the zoom-out.
        let bars_hidden = crate::barhide::hidden(state, output);
        let map = layer_map_for_output(output);
        // Front to back: the Overlay layers, the Top layers (the bars), then the
        // app grid client. The grid is an Overlay layer but goes under the bars,
        // as it does for input (chrome_surface_under), so the bars stay usable in
        // the app grid as in the window picker.
        for (kind, grid_pass) in [(WlrLayer::Overlay, false), (WlrLayer::Top, false), (WlrLayer::Overlay, true)] {
            // The screenshot tool is never part of the picture it is taking. It maps as
            // an Overlay layer and its freeze is captured a few frames later, so now that
            // mapping no longer closes the overview (handlers::layer_mapped) it would
            // otherwise appear in its own capture. Live renders keep it, obviously.
            // The modal is drawn on top by the frame builder (`modal_elements`).
            for l in map.layers().rev().filter(|l| {
                l.layer() == kind
                    && (l.namespace() == GRID_NAMESPACE) == grid_pass
                    && !(for_capture && l.namespace() == "theshell-shot")
                    && !is_live_modal(state, l.wl_surface())
            }) {
                let Some(g) = map.layer_geometry(l) else {
                    continue;
                };
                let is_grid = grid_pass;
                if is_grid && lay.grid_alpha <= 0.002 {
                    // Fading out after a hide, or not in this stage at all.
                    continue;
                }
                let moving = is_grid && (lay.grid_alpha < 0.998 || lay.grid_shift != 0);
                let (loc, fade) = if kind == WlrLayer::Top {
                    if bars_hidden >= 1.0 {
                        continue;
                    }
                    crate::barhide::place(l, g, full, bars_hidden)
                } else {
                    (g.loc, 1.0)
                };
                let alpha = if is_grid { lay.grid_alpha } else { fade };
                let mut elems = Vec::new();
                surface_tree_with_popups(renderer, l.wl_surface(), loc, alpha, oscale, &mut elems);
                if !moving {
                    out.extend(elems.into_iter().map(OverviewElement::Layer));
                    continue;
                }
                // Mid-motion: the part above the body stays put, the body moves.
                let split = lay.body_top.clamp(0, full.h);
                let top_part = Rectangle::<i32, Logical>::new((0, 0).into(), (full.w, split).into());
                wrap_into(elems, full, screen, Some(top_part), oscale, &mut out);
                let mut body = Vec::new();
                surface_tree_with_popups(renderer, l.wl_surface(), g.loc, alpha, oscale, &mut body);
                let shifted = Rectangle::<i32, Logical>::new((0, lay.grid_shift).into(), full);
                let body_part =
                    Rectangle::<i32, Logical>::new((0, split + lay.grid_shift).into(), (full.w, full.h - split).into());
                wrap_into_reid(body, full, shifted, Some(body_part), oscale, KEY_GRID, &mut ids, &mut out);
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
        let pill_w = lay.search.size.w;
        let px = lay.search.loc.x;
        // The field owns the TOP band (GNOME order): above the workspace strip.
        let py = lay.search.loc.y;
        let text_w = (pill_w - 2 * SEARCH_PILL_PAD).max(1);
        // (Re)rasterize the query only when it (or the pill width) actually changed.
        let placeholder = state.overview.search.is_empty();
        let query = if placeholder {
            "Type to search".to_string()
        } else {
            state.overview.search.clone()
        };
        let cache_key = format!("{query}\u{0}{dark}\u{0}{placeholder}");
        let stale =
            !matches!(&state.overview.search_pill, Some((q, w, _)) if *q == cache_key && *w == text_w);
        if stale {
            let rgb = if placeholder {
                // Dimmed placeholder: blend the text color toward the pill.
                if dark { [140u8, 143, 150] } else { [120u8, 123, 130] }
            } else if dark {
                SEARCH_TEXT_DARK
            } else {
                SEARCH_TEXT_LIGHT
            };
            let rgba =
                state
                    .text_renderer
                    .rasterize(&query, text_w, SEARCH_PILL_H, SEARCH_PILL_FONT, rgb, false);
            let buf = MemoryRenderBuffer::from_slice(
                &rgba,
                Fourcc::Abgr8888,
                (text_w, SEARCH_PILL_H),
                1,
                Transform::Normal,
                None,
            );
            state.overview.search_pill = Some((cache_key.clone(), text_w, buf));
        }
        // Text first (front), then its background (behind). While the app grid
        // client's own field is part of the picture its text is the one shown:
        // the two fields lay their text out differently (the client's has a
        // search icon), and two cross-fading placeholders read as double text.
        let grid_field_in = lay.grid_alpha > 0.002;
        if let Some((_, _, buf)) = state.overview.search_pill.as_ref().filter(|_| !grid_field_in) {
            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                Point::<i32, Logical>::from((px + SEARCH_PILL_PAD, py))
                    .to_physical_precise_round(oscale),
                buf,
                Some(pill_alpha),
                None,
                None,
                Kind::Unspecified,
            ) {
                out.push(OverviewElement::Text(e));
            }
        }
        // ROUNDED pill background (a solid rect can't do corners) — rasterized
        // once per (size, theme) and cached.
        let pill_col = if dark { SEARCH_PILL_DARK } else { SEARCH_PILL_LIGHT };
        let key = (pill_w, SEARCH_PILL_H, dark);
        let stale_bg = !matches!(&state.overview.chrome.pill_round, Some((k, _)) if *k == key);
        if stale_bg {
            let rgba = rounded_rect_rgba(pill_w, SEARCH_PILL_H, SEARCH_PILL_H as f32 / 2.0, pill_col);
            let buf = MemoryRenderBuffer::from_slice(
                &rgba,
                Fourcc::Abgr8888,
                (pill_w, SEARCH_PILL_H),
                1,
                Transform::Normal,
                None,
            );
            state.overview.chrome.pill_round = Some((key, buf));
        }
        if let Some((_, buf)) = &state.overview.chrome.pill_round {
            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                Point::<i32, Logical>::from((px, py)).to_physical_precise_round(oscale),
                buf,
                Some(pill_alpha),
                None,
                None,
                Kind::Unspecified,
            ) {
                out.push(OverviewElement::Text(e));
            }
        }

        // 1c. App results row (GNOME's overview search): icon tiles with
        //     labels; the SELECTED tile is highlighted whenever the app row
        //     owns Enter (i.e. no open window matched the query).
        let apps: Vec<crate::appsearch::AppEntry> = state.overview.search_apps.clone();
        if !apps.is_empty() {
            let rects = app_row_rects(full, lay.picker_card.loc.y + 12, apps.len());
            let apps_own_sel = state.overview_match_windows().is_empty();
            let sel = state.overview.search_sel.min(apps.len() - 1);
            let text_rgb = if dark { SEARCH_TEXT_DARK } else { SEARCH_TEXT_LIGHT };
            for (i, (app, rect)) in apps.iter().zip(rects.iter()).enumerate() {
                // Icon: looked up in the bounded cache. A miss goes to the icon
                // worker (theme walk, file read and SVG render stay off this
                // path) and the tile shows a placeholder until the reply lands.
                let icon_key = crate::iconload::IconKey::new(
                    app.icon.as_deref().unwrap_or(&app.name_c),
                    APP_ICON as u16,
                    oscale,
                );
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
                        if state.icons.may_request(&icon_key, std::time::Instant::now()) {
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
                        let col = if dark { [1.0, 1.0, 1.0, 0.10] } else { [0.0, 0.0, 0.0, 0.08] };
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
                // Selection highlight card behind the selected tile — rounded,
                // and with PREMULTIPLIED color (straight alpha rendered as an
                // opaque white slab that swallowed the label).
                if apps_own_sel && i == sel {
                    let col = if dark {
                        [1.0, 1.0, 1.0, 0.16]
                    } else {
                        [0.0, 0.0, 0.0, 0.10]
                    };
                    let key = (rect.size.w, rect.size.h, dark);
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
        // GNOME darkens the shell behind live search results. Pushed LAST in
        // this block: the pill and result tiles (pushed above) stay in front,
        // the strip/tile/windows (pushed below) fall behind the dim.
        if !placeholder {
            let dim = &mut state.overview.chrome.search_dim;
            dim.update((full.w, full.h), [0.0, 0.0, 0.0, 0.35]);
            out.push(OverviewElement::Chrome(SolidColorRenderElement::from_buffer(
                dim,
                Point::<i32, Logical>::from((0, 0)).to_physical_precise_round(oscale),
                oscale,
                pill_alpha,
                Kind::Unspecified,
            )));
        }
    }

    // 2. Workspace thumbnails: live content, ringed (ring sits BEHIND the content).
    //    They fade out, shrink and move up into the app grid.
    // Grow the per-workspace chrome buffer pools to the LIVE count (dynamic
    // workspaces append; stale extras are harmless — ids stay stable).
    {
        let n = ws_count;
        let chrome = &mut state.overview.chrome;
        while chrome.rings.len() < n {
            chrome.rings.push(SolidColorBuffer::new((0, 0), [0.0; 4]));
        }
        while chrome.fills.len() < n {
            chrome.fills.push(SolidColorBuffer::new((0, 0), [0.0; 4]));
        }
    }
    let strip_alpha = lay.strip_alpha;
    for i in 0..lay.thumbs.len() {
        if strip_alpha <= 0.01 {
            break;
        }
        let dest = lay.thumbs[i];
        if dest.size.w <= 1 || dest.size.h <= 1 {
            continue;
        }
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
                window_elements(renderer, &w, loc, strip_alpha, oscale, &mut elems);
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
        let fbuf = &mut state.overview.chrome.fills[i];
        fbuf.update(dest.size, fill);
        out.push(OverviewElement::Chrome(SolidColorRenderElement::from_buffer(
            fbuf,
            dest.loc.to_physical_precise_round(oscale),
            oscale,
            strip_alpha,
            Kind::Unspecified,
        )));

        let ring_rect = inflate(dest, RING_W);
        let color = if drop_target == Some(i) {
            RING_DROP
        } else if i == state.active_workspace {
            RING_ACTIVE
        } else {
            ring_idle
        };
        let buf = &mut state.overview.chrome.rings[i];
        buf.update(ring_rect.size, color);
        out.push(OverviewElement::Chrome(SolidColorRenderElement::from_buffer(
            buf,
            ring_rect.loc.to_physical_precise_round(oscale),
            oscale,
            strip_alpha,
            Kind::Unspecified,
        )));
    }

    // 3. The workspace cards. Each one, front to back: its shadow, its corner
    //    patches (in front of whatever reaches the corner, a maximized window
    //    included), its windows, its wallpaper, a base fill for a screen without
    //    a wallpaper client. Cards off the screen cost nothing.
    let query = state.overview.search.to_lowercase();
    let searching = !query.is_empty();
    let mut shadows = Vec::new();
    let mut patches = Vec::new();
    for ci in 0..lay.cards.len() {
        let card = lay.cards[ci];
        let is_active = ci == lay.active;
        // Every card, the neighbours above and below a side strip's current
        // one included, is cut by the screen edge only. The search field, the
        // bars and the dash are drawn in front of the neighbours.
        let clip = screen;
        let Some(visible) = card.intersection(screen) else {
            continue;
        };
        let ws = if ws_count == 0 { state.active_workspace } else { ci };
        let radius = lay.radius(card, full);

        // Shadow and corner patches. With the blurred backdrop both come from its
        // texture and shader; the flat backdrop gets flat patches and no shadow.
        if let Some(bd) = backdrop.as_ref() {
            shadows.clear();
            bd.shadow(&mut state.backdrop, ci, card, clip, radius, oscale, lay.rounding, &mut shadows);
            out.extend(shadows.drain(..).map(OverviewElement::Shadow));
            patches.clear();
            bd.corners(&mut state.backdrop, ci, card, clip, radius, oscale, dim, lay.visible, &mut patches);
            out.extend(patches.drain(..).map(OverviewElement::Backdrop));
        } else if radius > 0 {
            flat_corners(state, renderer, ci, card, clip, radius, bg, lay.visible, oscale, &mut out);
        }

        if is_active {
            card_windows(state, renderer, output, &lay, weights, card, searching, &query, dark, oscale, &mut out);
        } else if let Some(stash) = state.workspaces.get(ws).map(|w| &w.stashed) {
            let scene = stashed_scene(
                renderer,
                stash,
                out_geo.loc,
                1.0,
                oscale,
                &|w, loc| state.stash_belongs_to(w, loc, &own_name),
            );
            wrap_into_reid(scene, full, card, Some(visible), oscale, KEY_CARD | ws, &mut ids, &mut out);
        }

        // The sharp wallpaper, scaled with the card. The current card uses the
        // wallpaper's own element ids; every other card with the same picture a
        // re-identified copy, and one with a picture of its own (a per-workspace
        // wallpaper) the copy kept from when it was current.
        let picture = if is_active {
            crate::backdrop::CardPicture::Live
        } else {
            crate::backdrop::card_picture(state, renderer, output, ws, card, visible, oscale)
        };
        match picture {
            crate::backdrop::CardPicture::Live => {
                let mut wp = Vec::new();
                wallpaper_elements(renderer, output, 1.0, oscale, &mut wp);
                if is_active {
                    wrap_into(wp, full, card, Some(card), oscale, &mut out);
                } else {
                    wrap_into_reid(wp, full, card, Some(visible), oscale, KEY_CARD | ws, &mut ids, &mut out);
                }
            }
            crate::backdrop::CardPicture::Copy(e) => out.push(OverviewElement::Snapshot(e)),
            crate::backdrop::CardPicture::Unknown => {}
        }

        let fills = &mut state.overview.chrome.card_fills;
        let fbuf = ensure_scrim(fills, ci);
        fbuf.update(visible.size, fill);
        out.push(OverviewElement::Chrome(SolidColorRenderElement::from_buffer(
            fbuf,
            visible.loc.to_physical_precise_round(oscale),
            oscale,
            1.0,
            Kind::Unspecified,
        )));
    }
    // The strip's ids survive the passes that did not draw it (the app grid).
    ids.end_frame_keeping(strip_alpha <= 0.01);
    state.overview.thumb_ids.insert(own_name.clone(), ids);

    // 4. The backdrop, bottom-most: the blurred wallpaper dimmed by theme, or the
    //    flat grey, fading in with the overview either way (opaque once in).
    let blurred = backdrop
        .as_ref()
        .and_then(|bd| bd.full(&mut state.backdrop, full, oscale, dim, lay.visible));
    if let Some(e) = blurred {
        out.push(OverviewElement::Backdrop(e));
    } else {
        let bd = &mut state.overview.chrome.backdrop;
        bd.update(full, [bg[0], bg[1], bg[2], 1.0]);
        out.push(OverviewElement::Chrome(SolidColorRenderElement::from_buffer(
            bd,
            Point::<i32, Logical>::from((0, 0)).to_physical_precise_round(oscale),
            oscale,
            lay.visible,
            Kind::Unspecified,
        )));
    }

    // The perf HUD stays visible through the overview (that's when you're
    // usually measuring), front-most, same builder as the chrome path.
    if let Some(e) = crate::overlay::hud_render_element(state, renderer, oscale) {
        out.insert(0, OverviewElement::Text(e));
    }
    out
}

/// The current workspace's windows in its card, front to back: the exposé when
/// the picker shows (with close buttons, and the search scrims and ring while a
/// query is live), the desktop arrangement scaled into the card otherwise.
#[allow(clippy::too_many_arguments)]
fn card_windows(
    state: &mut TheCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    lay: &OverviewLayout,
    weights: Weights,
    card: Rectangle<i32, Logical>,
    searching: bool,
    query: &str,
    dark: bool,
    oscale: f64,
    out: &mut Vec<OverviewElement>,
) {
    let Some(out_geo) = state.space.output_geometry(output) else {
        return;
    };
    let spread = spread_windows(state, out_geo.size, out_geo.loc, weights, Some(output));
    // Matches in reading order (spread == row-major window order). The selected
    // one is ringed in accent; the rest are dimmed by a scrim.
    let matches: Vec<usize> = spread
        .iter()
        .enumerate()
        .filter(|(_, (w, _))| window_matches(w, query))
        .map(|(i, _)| i)
        .collect();
    let sel_spread = searching
        .then(|| matches.get(state.overview.search_sel.min(matches.len().saturating_sub(1))))
        .flatten()
        .copied();
    let scrim = if dark { SEARCH_SCRIM_DARK } else { SEARCH_SCRIM_LIGHT };
    let buttons = lay.pill_alpha;
    let mut scrim_slot = 0usize;
    // While the windows are not spread out they sit where they are on the
    // desktop, and a window hanging off the screen must not hang off the card.
    let clip = (lay.spread < 0.999).then_some(card);
    // Front-to-back element order, so iterate the back-to-front spread reversed.
    for (i, (w, dest)) in spread.iter().enumerate().rev() {
        // A non-matching window is dimmed by a scrim drawn IN FRONT of it (pushed
        // before its surface elements, which are further back).
        if searching && matches.binary_search(&i).is_err() {
            let buf = ensure_scrim(&mut state.overview.chrome.search_scrims, scrim_slot);
            buf.update(dest.size, scrim);
            out.push(OverviewElement::Chrome(SolidColorRenderElement::from_buffer(
                buf,
                dest.loc.to_physical_precise_round(oscale),
                oscale,
                lay.pill_alpha,
                Kind::Unspecified,
            )));
            scrim_slot += 1;
        }
        // Close button, IN FRONT of the miniature (pushed first): one per
        // window, hanging on its top-right corner (user request). Only while
        // the picker is most of the picture, as close_button_at tests.
        if !searching && weights[WINDOW_PICKER] >= 0.5 {
            if let Some(btn) = close_button_rect(*dest) {
                let btns = &mut state.overview.chrome.close_btns;
                while btns.len() <= i {
                    btns.push((dark, close_button_buffer(dark)));
                }
                if btns[i].0 != dark {
                    btns[i] = (dark, close_button_buffer(dark));
                }
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    btn.loc.to_physical_precise_round(oscale),
                    &btns[i].1,
                    Some(buttons),
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(OverviewElement::Text(e));
                }
            }
        }
        let mut elems = Vec::new();
        window_elements(renderer, w, (0, 0).into(), 1.0, oscale, &mut elems);
        // The window tree renders at its own origin; wrap_into maps a FULL-scene
        // rect, so hand it a pseudo-full of the window's geometry size.
        wrap_into(elems, w.geometry().size, *dest, clip, oscale, out);
        // The selected match's accent ring sits BEHIND its surface (pushed after),
        // so only the inflated border peeks out around the miniature.
        if Some(i) == sel_spread {
            let ring = inflate(*dest, SEARCH_RING_W);
            let buf = &mut state.overview.chrome.search_ring;
            buf.update(ring.size, RING_ACTIVE);
            out.push(OverviewElement::Chrome(SolidColorRenderElement::from_buffer(
                buf,
                ring.loc.to_physical_precise_round(oscale),
                oscale,
                lay.pill_alpha,
                Kind::Unspecified,
            )));
        }
    }
}

fn close_button_buffer(dark: bool) -> MemoryRenderBuffer {
    let rgba = close_button_rgba(CLOSE_BTN, dark);
    MemoryRenderBuffer::from_slice(&rgba, Fourcc::Abgr8888, (CLOSE_BTN, CLOSE_BTN), 1, Transform::Normal, None)
}

/// The four flat corner patches of card `index` for the flat backdrop: rasters
/// in the backdrop colour outside each corner's quarter disc, kept per (radius,
/// colour, scale) and shared by every card, each drawn copy under its own id.
#[allow(clippy::too_many_arguments)]
fn flat_corners(
    state: &mut TheCore,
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
        chrome
            .corner_rasters
            .push((key, [mk(false, false), mk(true, false), mk(false, true), mk(true, true)]));
    }
    while chrome.patch_ids.len() < (index + 1) * 4 {
        chrome.patch_ids.push(Id::new());
    }
    let Some((_, bufs)) = chrome.corner_rasters.iter().find(|(k, _)| *k == key) else {
        return;
    };
    let (x0, y0) = (card.loc.x, card.loc.y);
    let (x1, y1) = (card.loc.x + card.size.w - radius, card.loc.y + card.size.h - radius);
    for (k, (buf, (x, y))) in bufs.iter().zip([(x0, y0), (x1, y0), (x0, y1), (x1, y1)]).enumerate() {
        // A corner cut off by the clip is not drawn: the patch would show outside it.
        if !clip.contains_rect(Rectangle::<i32, Logical>::new((x, y).into(), (radius, radius).into())) {
            continue;
        }
        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            Point::<i32, Logical>::from((x, y)).to_physical_precise_round(oscale),
            buf,
            Some(alpha),
            None,
            None,
            Kind::Unspecified,
        ) {
            out.push(OverviewElement::Patch(ReId::new(chrome.patch_ids[index * 4 + k].clone(), e)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_ne!(a1[1], b1[1], "the same window gets a distinct copy id per screen");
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
    const PINNED_CARDS: [(i32, i32, i32, i32); 3] = [(449, -478, 1131, 637), (413, 203, 1203, 677), (449, 924, 1131, 637)];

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
        assert_ne!(ids.id_for(KEY_CARD | 1, &win), card, "the card copy was pruned");
    }

    /// A screen that follows no workspaces gets no strip, and the card claims the
    /// space the strip would have taken. Both halves matter: `workspacesOnlyOnPrimary`
    /// used to draw a switcher on the side monitors that could not switch anything.
    #[test]
    fn a_screen_without_workspaces_has_no_strip() {
        let full = size(2560, 1440);
        let with_strip = picker(full, Chrome::default(), WORKSPACE_COUNT, 0);
        let none = picker(full, Chrome::default(), 0, 0);
        assert!(!with_strip.thumbs.is_empty(), "control: a normal screen has thumbs");
        assert!(none.thumbs.is_empty(), "no workspaces on this screen means no thumbnails");
        assert_eq!(none.cards.len(), 1, "one card, for the current workspace");
        assert!(none.tile().size.h > with_strip.tile().size.h, "the card reclaims the strip band");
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
                // Reference: what the plain square grid would have produced.
                let sq_cols = (n as f32).sqrt().ceil() as i32;
                let sq_rows = (n as i32 + sq_cols - 1) / sq_cols;
                let gx = SPREAD_GAP.min(aw / (sq_cols + 1));
                let gy = SPREAD_GAP.min(ah / (sq_rows + 1));
                let cw = ((aw - (sq_cols + 1) * gx) / sq_cols).max(1);
                let ch = ((ah - (sq_rows + 1) * gy) / sq_rows).max(1);
                let sq_area: i64 = sizes
                    .iter()
                    .map(|sz| {
                        let s = (cw as f32 / sz.w as f32).min(ch as f32 / sz.h as f32).min(1.0);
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
                assert!(c.loc.x >= avail.loc.x && c.loc.y >= avail.loc.y, "n={n} {c:?}");
                assert!(c.loc.x + c.size.w <= avail.loc.x + avail.size.w, "n={n} {c:?}");
                assert!(c.loc.y + c.size.h <= avail.loc.y + avail.size.h, "n={n} {c:?}");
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

    /// GNOME's window picker: the current workspace is a card under the strip with
    /// a clear gap, clear of the bottom, keeping the screen's shape, centred, with
    /// room on both sides for the neighbours to peek in.
    #[test]
    fn the_picker_card_has_gnome_margins() {
        for (w, h) in [(1920, 1080), (2560, 1440), (1366, 768), (3440, 1440)] {
            let full = size(w, h);
            let lay = picker(full, Chrome { top: 32, ..Chrome::default() }, 3, 1);
            let card = lay.tile();
            let strip_bottom = lay.thumbs.iter().map(|t| t.loc.y + t.size.h).max().unwrap();
            let sp = ((h - 32) as f32 * VERTICAL_SPACING_RATIO).round() as i32;
            assert!(card.loc.y >= strip_bottom + sp - 1, "{w}x{h}: card hugs the strip");
            assert!(strip_bottom > lay.search.loc.y + lay.search.size.h, "{w}x{h}: strip under the search field");
            let bottom_gap = h - (card.loc.y + card.size.h);
            assert!(bottom_gap as f32 >= h as f32 * DASH_STANDIN_RATIO, "{w}x{h}: no room left under the card");
            assert!((aspect(card) - w as f32 / h as f32).abs() < 0.01, "{w}x{h}: card aspect");
            let lm = card.loc.x;
            let rm = w - (card.loc.x + card.size.w);
            assert!((lm - rm).abs() <= 1, "{w}x{h}: off-centre {lm} vs {rm}");
            assert!(lm as f32 >= WORKSPACE_MIN_SPACING, "{w}x{h}: no room for the peeks");
            assert!(card.size.w < w * 9 / 10, "{w}x{h}: the card fills the screen");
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
        assert!((ratio - WORKSPACE_INACTIVE_SCALE).abs() < 0.01, "inactive scale {ratio}");
        assert_eq!(right.loc.y + right.size.h / 2, card.loc.y + card.size.h / 2, "same row");
        let gap = right.loc.x - (card.loc.x + card.size.w);
        assert!(gap as f32 >= WORKSPACE_MIN_SPACING, "gap {gap}");
        assert!(left.loc.x + left.size.w < card.loc.x);
        assert!(right.loc.x < 2560 && left.loc.x + left.size.w > 0, "both peek in");
        assert!(far.loc.x >= 2560, "the next one out is off screen");
    }

    /// With the strip on a side, the neighbours above and below keep their
    /// sizes and places but are cut by the screen edge only: they run up behind
    /// the search field and the top bar, and down behind the dash.
    #[test]
    fn vertical_neighbours_run_to_the_screen_edge() {
        for full in [size(1024, 768), size(1920, 1080), size(2560, 1440)] {
            let chrome = Chrome { top: 32, bottom: 64, strip: StripEdge::Left, ..Chrome::default() };
            let lay = picker(full, chrome, 3, 1);
            let screen = Rectangle::from_size(full);
            let card = lay.tile();
            let upper = lay.cards[0].intersection(screen).expect("the upper neighbour shows");
            let lower = lay.cards[2].intersection(screen).expect("the lower neighbour shows");
            assert_eq!(upper.loc.y, 0, "{full:?}: the upper neighbour reaches the top edge");
            assert_eq!(lower.loc.y + lower.size.h, full.h, "{full:?}: the lower one reaches the bottom edge");
            assert!(upper.overlaps(lay.search), "{full:?}: the upper neighbour runs behind the search field");
            // The gaps to the current card are as before: equal above and below.
            let gap_above = card.loc.y - (upper.loc.y + upper.size.h);
            let gap_below = lower.loc.y - (card.loc.y + card.size.h);
            assert!(gap_above > 0 && (gap_above - gap_below).abs() <= 1, "{full:?}: {gap_above} vs {gap_below}");
        }
    }

    /// The window picker with a side strip keeps the geometry it had while its
    /// neighbours were clipped to the box between the search field and the dash.
    #[test]
    fn vertical_picker_geometry_is_unchanged() {
        let lay = picker(size(1920, 1080), Chrome { top: 32, strip: StripEdge::Left, ..Chrome::default() }, 3, 1);
        let rect = |x, y, w, h| Rectangle::<i32, Logical>::new((x, y).into(), (w, h).into());
        assert_eq!(lay.search, rect(PINNED_SEARCH.0, PINNED_SEARCH.1, PINNED_SEARCH.2, PINNED_SEARCH.3));
        let got: Vec<_> = lay.cards.iter().map(|c| (c.loc.x, c.loc.y, c.size.w, c.size.h)).collect();
        assert_eq!(got, PINNED_CARDS);
    }

    /// A click on a neighbour card switches to it only where the card is the
    /// front-most thing drawn: never on the search field or in a bar's band.
    #[test]
    fn neighbour_clicks_skip_the_search_field_and_the_bars() {
        let full = size(1920, 1080);
        let chrome = Chrome { top: 32, bottom: 64, strip: StripEdge::Left, ..Chrome::default() };
        let lay = picker(full, chrome, 3, 1);
        let at = |x: i32, y: i32| hit(full, (x as f64 + 0.5, y as f64 + 0.5).into(), 3, 1, chrome, chrome, true);
        let (upper, lower, s) = (lay.cards[0], lay.cards[2], lay.search);
        let mid_x = upper.loc.x + upper.size.w / 2;
        assert!(upper.contains((s.loc.x + s.size.w / 2, s.loc.y + s.size.h / 2)), "the card is behind the field");
        assert_eq!(at(s.loc.x + s.size.w / 2, s.loc.y + s.size.h / 2), OverviewHit::Ignore, "the search field");
        assert_eq!(at(s.loc.x + 1, s.loc.y + 1), OverviewHit::Ignore, "the search field's corner");
        assert_ne!(at(mid_x, 10), OverviewHit::Thumb(0), "the top bar's band");
        assert_ne!(at(mid_x, full.h - 10), OverviewHit::Thumb(2), "the dash's band");
        // Where nothing is in front of them the neighbours take the click.
        assert_eq!(at(mid_x, upper.loc.y + upper.size.h - 4), OverviewHit::Thumb(0), "between field and card");
        let beside_field = upper.loc.x + 4;
        assert!(beside_field < s.loc.x, "the card is wider than the field");
        assert_eq!(at(beside_field, s.loc.y + 2), OverviewHit::Thumb(0), "beside the search field");
        assert_eq!(at(beside_field, 40), OverviewHit::Thumb(0), "above the field, under the bar");
        assert_eq!(at(mid_x, lower.loc.y + 4), OverviewHit::Thumb(2), "the lower sliver");
        assert_eq!(at(mid_x, full.h - 64 - 2), OverviewHit::Thumb(2), "just above the dash");
        // Only while the peeks count, as with a horizontal strip.
        let off = hit(full, (mid_x as f64, (lower.loc.y + 4) as f64).into(), 3, 1, chrome, chrome, false);
        assert_ne!(off, OverviewHit::Thumb(2));
        // A horizontal strip's side neighbours are unchanged, and its search
        // field does nothing either, with or without the peeks.
        let top = Chrome { top: 32, bottom: 64, ..Chrome::default() };
        let lay = picker(full, top, 3, 1);
        let right = lay.cards[2];
        let p = (full.w - 2, right.loc.y + right.size.h / 2);
        assert_eq!(hit(full, (p.0 as f64, p.1 as f64).into(), 3, 1, top, top, true), OverviewHit::Thumb(2));
        let s = lay.search;
        let mid = ((s.loc.x + s.size.w / 2) as f64, (s.loc.y + s.size.h / 2) as f64);
        for peeks in [true, false] {
            assert_eq!(hit(full, mid.into(), 3, 1, top, top, peeks), OverviewHit::Ignore);
        }
    }

    /// A secondary screen lays the overview out with the primary's chrome but
    /// has no bars of its own: the neighbours drawn where the primary has its
    /// bars take clicks there, as drawn. The search field still does nothing.
    #[test]
    fn a_secondary_without_bars_keeps_its_neighbours_clickable() {
        let full = size(1920, 1080);
        let primary = Chrome { top: 32, bottom: 64, strip: StripEdge::Left, ..Chrome::default() };
        let no_bars = Chrome { strip: StripEdge::Left, ..Chrome::default() };
        let lay = picker(full, primary, 3, 1);
        let (upper, lower, s) = (lay.cards[0], lay.cards[2], lay.search);
        let mid_x = upper.loc.x + upper.size.w / 2;
        let on = |bands: Chrome, x: i32, y: i32| hit(full, (x as f64 + 0.5, y as f64 + 0.5).into(), 3, 1, primary, bands, true);
        assert_eq!(on(no_bars, mid_x, 10), OverviewHit::Thumb(0), "where the primary's top bar would be");
        assert_eq!(on(no_bars, mid_x, full.h - 10), OverviewHit::Thumb(2), "where its dash would be");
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
        assert_eq!(lay.cards[2].loc.x + lay.cards[2].size.w / 2, card.loc.x + card.size.w / 2);
    }

    #[test]
    fn thumbs_hold_aspect_fit_and_dont_overlap_the_card() {
        let full = size(1920, 1080);
        let lay = picker(full, Chrome::default(), WORKSPACE_COUNT, 0);
        assert_eq!(lay.thumbs.len(), WORKSPACE_COUNT);
        for (i, th) in lay.thumbs.iter().enumerate() {
            assert!((aspect(*th) - 1920.0 / 1080.0).abs() < 0.03, "thumb {i} aspect broken");
            assert!(th.loc.x >= 0 && th.loc.x + th.size.w <= 1920);
            assert!(th.loc.y + th.size.h <= lay.tile().loc.y, "thumb {i} overlaps the card");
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
            assert!(th.loc.y + th.size.h <= 0, "the strip waits above the screen");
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
        for (w, h, n) in [(1920, 1080, 2), (2560, 1440, 4), (1366, 768, 9), (3440, 1440, 3)] {
            let full = size(w, h);
            let chrome = Chrome { top: 32, left: 64, ..Chrome::default() };
            let lay = grid(full, chrome, n, 0);
            assert_eq!(lay.cards.len(), n);
            let row_h = ((h - 32) as f32 * SMALL_WORKSPACE_RATIO).round() as i32;
            assert!((lay.row.size.h - row_h).abs() <= 1);
            assert!(lay.row.loc.y > lay.search.loc.y + lay.search.size.h, "{w}x{h}: row over the search");
            assert!(lay.body_top > lay.row.loc.y + lay.row.size.h, "{w}x{h}: icons over the row");
            for (i, c) in lay.cards.iter().enumerate() {
                assert!(inside(*c, lay.row), "{w}x{h} n={n}: card {i} {c:?} outside the row {:?}", lay.row);
                assert!(c.loc.x >= 64, "{w}x{h}: card {i} under the side bar");
                if i > 0 {
                    assert!(lay.cards[i - 1].loc.x + lay.cards[i - 1].size.w < c.loc.x, "cards {i} overlap");
                }
            }
            let first = lay.cards[0];
            let last = lay.cards[n - 1];
            // Centred as a group: the middle between the outer cards' centres is
            // the row's (the inactive ones shrink about their own centres).
            let mid = (first.loc.x + first.size.w / 2 + last.loc.x + last.size.w / 2) / 2;
            let row_mid = lay.row.loc.x + lay.row.size.w / 2;
            assert!((mid - row_mid).abs() <= 2, "{w}x{h} n={n}: row off-centre {mid} vs {row_mid}");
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
        assert_eq!(away.grid_shift, 1080 - away.body_top, "the grid waits below the screen");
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
            assert!(((a.size.w + b.size.w) / 2 - m.size.w).abs() <= 1, "card {i} w");
        }
    }

    /// Side insets (an exclusive left bar) move the cards and the strip over
    /// instead of letting them sit under the bar, on every strip orientation.
    #[test]
    fn side_insets_keep_the_scene_clear_of_side_bars() {
        let full = size(1920, 1080);
        for edge in [StripEdge::Top, StripEdge::Left, StripEdge::Right] {
            let chrome = Chrome { left: 64, right: 0, top: 0, bottom: 0, strip: edge };
            let lay = picker(full, chrome, WORKSPACE_COUNT, 0);
            assert!(lay.tile().loc.x >= 64, "{edge:?}: card under the left bar");
            for th in &lay.thumbs {
                assert!(th.loc.x >= 64, "{edge:?}: thumb under the left bar");
            }
        }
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
                assert!((aspect(*th) - 1920.0 / 1080.0).abs() < 0.05, "{edge:?} thumb {i} aspect broken");
                assert!(inside(*th, Rectangle::from_size(full)));
                match edge {
                    StripEdge::Left => assert!(th.loc.x + th.size.w <= card.loc.x, "{edge:?} thumb {i} overlaps"),
                    _ => assert!(th.loc.x >= card.loc.x + card.size.w, "{edge:?} thumb {i} overlaps"),
                }
                if i > 0 {
                    let prev = lay.thumbs[i - 1];
                    assert_eq!(prev.loc.x, th.loc.x, "{edge:?} column drifts");
                    assert!(prev.loc.y + prev.size.h < th.loc.y, "{edge:?} thumbs {i} overlap");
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
        a.retarget(APP_GRID, ms(1000), true, ANIM);
        assert!(a.running(ms(1100)));
        let mid = a.weights(ms(1100));
        assert!(mid[APP_GRID] > 0.0 && mid[APP_GRID] < 1.0);
        a.retarget(WINDOW_PICKER, ms(1100), true, ANIM);
        let after = a.weights(ms(1100));
        for i in 0..3 {
            assert!((after[i] - mid[i]).abs() < 1e-6, "reversal jumped: {mid:?} -> {after:?}");
        }
        assert!(a.running(ms(1101)));
        assert!(!a.running(ms(1100) + ANIM), "the way back is shorter than a full change");
        let left = a.remaining(ms(1100));
        assert!(left > Duration::ZERO && left < ANIM, "the pointer handoff waits only this long: {left:?}");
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
        a.retarget(APP_GRID, ms(0), true, ANIM);
        let w = a.weights(ms(100));
        assert_eq!(w[WINDOW_PICKER], 0.0);
        assert!(w[HIDDEN] > 0.0 && w[APP_GRID] > 0.0);
        assert!(w[APP_GRID] > 100.0 / 250.0, "ease-out runs ahead early");
        assert_eq!(a.weights(ANIM), settled(APP_GRID));
    }

    /// Reduced animations (and `animate: false`) jump, and need no frames.
    #[test]
    fn reduced_animations_jump() {
        let mut a = StageAnim::settled(HIDDEN);
        a.retarget(APP_GRID, Duration::from_millis(5), false, ANIM);
        assert_eq!(a.weights(Duration::from_millis(5)), settled(APP_GRID));
        assert!(!a.running(Duration::from_millis(5)));
        assert_eq!(a.target(), APP_GRID);
        let mut b = StageAnim::settled(WINDOW_PICKER);
        b.retarget(HIDDEN, Duration::from_millis(5), true, Duration::ZERO);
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
        let chrome = Chrome { top: 32, ..Chrome::default() };
        let row = DrawnRow { output: "DP-1".into(), size: size(1024, 768), chrome, count: 3, active: 1, cards: Vec::new() };
        assert!(row.is_for("DP-1", size(1024, 768), chrome, 3, 1));
        assert!(!row.is_for("DP-1", size(1280, 800), chrome, 3, 1), "a new mode");
        assert!(!row.is_for("DP-1", size(1024, 768), Chrome { left: 64, ..chrome }, 3, 1), "a new bar inset");
        assert!(!row.is_for("DP-1", size(1024, 768), chrome, 4, 1), "a new workspace");
        assert!(!row.is_for("DP-1", size(1024, 768), chrome, 3, 0), "another current workspace");
        assert!(!row.is_for("HDMI-A-1", size(1024, 768), chrome, 3, 1), "another screen");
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
        assert_eq!(side_of_anchor(Anchor::LEFT | Anchor::TOP | Anchor::BOTTOM), Some(BarSide::Left));
        assert_eq!(side_of_anchor(Anchor::RIGHT | Anchor::TOP | Anchor::BOTTOM), Some(BarSide::Right));
        assert_eq!(side_of_anchor(Anchor::TOP | Anchor::LEFT), None, "a top-left corner bar");
        assert_eq!(side_of_anchor(Anchor::BOTTOM | Anchor::RIGHT), None, "a bottom-right corner bar");
        assert_eq!(side_of_anchor(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT), None, "a top bar");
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
        assert_eq!(resolve_strip_edge(Some(StripEdge::Top), true, true), StripEdge::Top);
        assert_eq!(resolve_strip_edge(Some(StripEdge::Right), true, false), StripEdge::Right);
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
                assert!(r.loc.x >= avail.loc.x && r.loc.y >= avail.loc.y, "n={n} i={i} out left/top");
                assert!(r.loc.x + r.size.w <= avail.loc.x + avail.size.w, "n={n} i={i} out right");
                assert!(r.loc.y + r.size.h <= avail.loc.y + avail.size.h, "n={n} i={i} out bottom");
                // aspect preserved (uniform scale, ±rounding) and never upscaled
                let sx = r.size.w as f64 / sizes[i].w as f64;
                let sy = r.size.h as f64 / sizes[i].h as f64;
                assert!((sx - sy).abs() < 0.02, "n={n} i={i} non-uniform {sx} vs {sy}");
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
            let c = ((th.loc.x + th.size.w / 2) as f64, (th.loc.y + th.size.h / 2) as f64);
            assert_eq!(hit(full, c.into(), WORKSPACE_COUNT, 0, Chrome::default(), Chrome::default(), true), OverviewHit::Thumb(i));
        }
        let t = lay.tile();
        let tc = ((t.loc.x + t.size.w / 2) as f64, (t.loc.y + t.size.h / 2) as f64);
        assert_eq!(hit(full, tc.into(), WORKSPACE_COUNT, 0, Chrome::default(), Chrome::default(), true), OverviewHit::Tile);
        assert_eq!(hit(full, (1.0, 1078.0).into(), WORKSPACE_COUNT, 0, Chrome::default(), Chrome::default(), true), OverviewHit::Backdrop);
        // The right neighbour's visible sliver switches to it, but only while peeks count.
        let peek = (1915.0, (t.loc.y + t.size.h / 2) as f64);
        assert_eq!(hit(full, peek.into(), WORKSPACE_COUNT, 0, Chrome::default(), Chrome::default(), true), OverviewHit::Thumb(1));
        assert_eq!(hit(full, peek.into(), WORKSPACE_COUNT, 0, Chrome::default(), Chrome::default(), false), OverviewHit::Backdrop);
    }

    #[test]
    fn degenerate_output_never_panics() {
        // (Smithay's Size asserts non-negative at construction, so negative axes can't
        // reach layout(); zero-size is the real mid-resize hazard.)
        for full in [size(0, 0), size(100, 0), size(0, 100), size(1, 1), size(30, 30)] {
            for w in [settled(HIDDEN), settled(WINDOW_PICKER), settled(APP_GRID), [0.3, 0.3, 0.4]] {
                let lay = layout(full, Chrome::default(), WORKSPACE_COUNT, 2, w);
                assert_eq!(lay.thumbs.len(), WORKSPACE_COUNT);
                assert_eq!(lay.cards.len(), WORKSPACE_COUNT);
                for c in &lay.cards {
                    assert!(c.size.w >= 1 && c.size.h >= 1);
                }
                let _ = lay.radius(lay.tile(), full);
            }
            let _ = hit(full, (0.0, 0.0).into(), WORKSPACE_COUNT, 0, Chrome::default(), Chrome::default(), true);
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
        let c = (t.loc.x as f64 + t.size.w as f64 / 2.0, t.loc.y as f64 + t.size.h as f64 / 2.0);
        let sp = unmap_point(t, full, c.into()).unwrap();
        assert!((sp.x - 960.0).abs() < 4.0, "x {}", sp.x);
        assert!((sp.y - 540.0).abs() < 4.0, "y {}", sp.y);
        // A thumbnail corner unmaps near the scene origin.
        let th = lay.thumbs[0];
        let sp0 = unmap_point(th, full, ((th.loc.x + 1) as f64, (th.loc.y + 1) as f64).into()).unwrap();
        assert!(sp0.x >= 0.0 && sp0.x < 40.0 && sp0.y >= 0.0 && sp0.y < 40.0);
        // Outside → None; degenerate → None.
        assert!(unmap_point(t, full, (1.0, 1.0).into()).is_none());
        assert!(unmap_point(Rectangle::default(), full, (0.0, 0.0).into()).is_none());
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
        assert_eq!(best_columns(0, |_| 1.0), 1, "no windows still needs a valid divisor");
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
        assert!((buf[p] as i32 - buf[p + 3] as i32).abs() <= 1, "not premultiplied");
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
            assert_eq!(a(outer.0, outer.1), 255, "outer corner opaque (fx={fx} fy={fy})");
            assert_eq!(a(inner.0, inner.1), 0, "inner corner clear (fx={fx} fy={fy})");
        }
    }
}
