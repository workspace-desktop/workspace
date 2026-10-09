//! The overview (M3, stage 1: WINDOW_PICKER) — the signature GNOME-style workflow.
//!
//! GNOME-faithful EXPOSÉ: when active, the compositor stops compositing the scene 1:1
//! and instead draws:
//!  - a full-output GREY BACKDROP (dark or light, following the desktop color-scheme),
//!  - the active workspace's WINDOWS spread out in a justified grid — windows only,
//!    no wallpaper: the wallpaper fades away with the entry zoom (each window morphs
//!    from its real scene position into its spread cell),
//!  - a strip of RUDIMENTARY workspace thumbnails along the top (framed panels showing
//!    each workspace's windows only — the wallpaper-rich treatment belongs to the app
//!    grid, not here; the active one ringed in accent),
//!  - the Top/Overlay layer chrome (the bar) unscaled above it all.
//!
//! Clicking a spread window focuses it and leaves; a thumbnail switches workspaces
//! (staying in the overview); the backdrop — or Esc, or a Super tap — leaves. Entry/
//! exit is animated under the existing on-demand redraw scheme (the drop-pill
//! pattern: eased progress + `queue_redraw` while in flight, self-terminating).
//!
//! Driven via `org.theshell.Overview1` (Toggle / SetState / StateChanged — see
//! shell-bus-api.md; APP_GRID is reserved for the app grid milestone) and a bare
//! Super tap. Renders on the winit backend today (the only nested path); the TTY
//! backend grows it when its render loop is unified with winit's.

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
use smithay::backend::renderer::{ImportAll, ImportMem, Renderer};
use smithay::desktop::{layer_map_for_output, Window};
use smithay::output::Output;
use smithay::utils::{
    Buffer as BufferCoords, IsAlive, Logical, Physical, Point, Rectangle, Scale, Size, Transform,
};
use smithay::wayland::shell::wlr_layer::Layer as WlrLayer;

use crate::overlay::ease_out_cubic;
use crate::state::TheCore;
use crate::workspace::WORKSPACE_COUNT;

/// Entry/exit zoom duration (the drop pill uses 120ms; the whole scene moving reads
/// better slightly slower).
pub const ANIM: Duration = Duration::from_millis(220);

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

/// Backdrop greys per theme (deliberately close to the wallpaper's fallback fills —
/// dark `#1b1d22` / light `#d7dade` — but separated a step so the tile edge reads).
const BACKDROP_DARK: [f32; 3] = [0.13, 0.14, 0.16];
const BACKDROP_LIGHT: [f32; 3] = [0.78, 0.80, 0.83];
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

// --- type-to-search ------------------------------------------------------------------
/// Accent ring width around the keyboard-selected search match.
const SEARCH_RING_W: i32 = 3;
/// Corner radius of the zoomed-out workspace tile (GNOME rounds its miniature).
const TILE_RADIUS: i32 = 24;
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
    pub OverviewElement<R> where R: ImportAll + ImportMem;
    /// A piece of the workspace scene (a window or wallpaper surface), scaled and
    /// cropped into the tile or a thumbnail.
    Scene = CropRenderElement<RelocateRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<R>>>>,
    /// Backdrop + thumbnail rings.
    Chrome = SolidColorRenderElement,
    /// An unscaled 1:1 surface: Top/Overlay layer chrome (the bar), and the fading
    /// wallpaper during the entry/exit zoom.
    Layer = WaylandSurfaceRenderElement<R>,
    /// Rasterized text (the type-to-search query pill).
    Text = MemoryRenderBufferRenderElement<R>,
    /// A thumbnail COPY of a surface that also renders elsewhere this frame (the
    /// tile or an edge peek): re-identified so the damage tracker sees two
    /// distinct elements instead of one element flip-flopping between rects.
    Thumb = ReId<CropRenderElement<RelocateRenderElement<RescaleRenderElement<WaylandSurfaceRenderElement<R>>>>>,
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
    /// Inverse-rounded corner patches (TL, TR, BL, BR) in the backdrop color,
    /// overlaid on the tile's corners to round the zoomed-out scene.
    tile_corners: Option<((u32, u32, u32), [MemoryRenderBuffer; 4])>,
    /// Base fills behind the two neighbor peeks (left/right).
    peek_fills: Vec<SolidColorBuffer>,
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
            tile_corners: None,
            peek_fills: Vec::new(),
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
        let used = &self.used;
        self.ids.retain(|k, _| used.contains(k));
        self.used.clear();
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

/// The overview state machine (HIDDEN <-> WINDOW_PICKER; APP_GRID reserved).
pub struct OverviewMode {
    /// Target stage: `true` = WINDOW_PICKER, `false` = HIDDEN. The eased progress
    /// toward it comes from [`TheCore::overview_t`].
    pub showing: bool,
    /// `start_time`-relative instant of the last transition (drives the zoom
    /// animation); `None` = settled (no animation in flight).
    pub since: Option<Duration>,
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
    /// True while the overview shows the APP_GRID stage (2): the grid CLIENT draws
    /// the workspace strip + grid as an overlay layer surface, so the Core renders
    /// only the backdrop and keeps its pointer gate out of the way.
    pub app_grid: bool,
    /// True during an exit that STARTED in APP_GRID: the strip was ceded to the grid
    /// client the whole time, so it must not pop in and play its slide-out during the
    /// exit fade (the "blue squares scrolling up"). Cleared on the next entry.
    pub exit_from_grid: bool,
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
    /// Icon rasters for the app results, keyed by (name, size, scale) and
    /// bounded. Misses are rasterised by `icon_worker`, never in the paint pass.
    pub app_icons: crate::iconload::IconCache,
    pub icon_worker: crate::iconload::IconWorker,
    /// Label raster cache: app display name -> label buffer.
    pub app_label_cache: std::collections::HashMap<String, MemoryRenderBuffer>,
    /// Last insets computed while the overview was SHOWING. `set_overview(false)`
    /// unmaps the dash layers before the first exit frame, so a live computation
    /// would snap the layout to no-dash geometry while the zoom-out still runs —
    /// exit frames read this cache instead (interior mutability: the render path
    /// computes insets through `&TheCore`).
    pub scene_chrome: std::cell::Cell<Chrome>,
}

impl Default for OverviewMode {
    fn default() -> Self {
        Self {
            showing: false,
            since: None,
            dark: true,
            chrome: OverviewChrome::default(),
            thumb_ids: std::collections::HashMap::new(),
            drag: None,
            app_grid: false,
            exit_from_grid: false,
            search: String::new(),
            search_sel: 0,
            search_pill: None,
            search_apps: Vec::new(),
            app_icons: crate::iconload::IconCache::default(),
            icon_worker: crate::iconload::IconWorker::default(),
            app_label_cache: std::collections::HashMap::new(),
            scene_chrome: std::cell::Cell::new(Chrome::default()),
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
        // The geometry and the work area MUST come from the SAME output. Both used to
        // be "the first output"; once the layout moved to the configured PRIMARY,
        // reading `geo` from the first output while `work` came from the primary made
        // `top` the primary's GLOBAL y offset — a ~300px empty band above the overview
        // on a desk whose primary monitor does not sit at y=0 (user report: "too much
        // space above the overview").
        let Some(output) = self.layout_output() else {
            return Chrome::default();
        };
        let geo = self.space.output_geometry(&output).unwrap_or_default();
        let work = self.work_area_of(&output).unwrap_or(geo);
        let mut top = (work.loc.y - geo.loc.y).max(0);
        let mut bottom = 0;
        let mut left = (work.loc.x - geo.loc.x).max(0);
        let mut right = ((geo.loc.x + geo.size.w) - (work.loc.x + work.size.w)).max(0);
        // Resolved BEFORE the layer map is locked below: `layer_map_for_output` is
        // a mutex, and `strip_edge_for` takes it too. Taking it twice on one
        // thread wedged the compositor on the first overview frame (VM finding).
        let strip = self.strip_edge_for(&output);
        let map = smithay::desktop::layer_map_for_output(&output);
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
        let chrome = Chrome { top, bottom, left, right, strip };
        self.overview.scene_chrome.set(chrome);
        chrome
    }

    /// Raw transition progress in `[0, 1]`; `1.0` = settled.
    fn overview_raw_progress(&self) -> f32 {
        self.overview
            .since
            .map(|s| {
                let elapsed = self.start_time.elapsed().saturating_sub(s);
                (elapsed.as_secs_f32() / ANIM.as_secs_f32()).min(1.0)
            })
            .unwrap_or(1.0)
    }

    /// Eased VISUAL progress toward the overview: 0 = plain scene, 1 = fully in the
    /// overview. Runs 0→1 on entry and 1→0 on exit (the same clock, mirrored).
    pub fn overview_t(&self) -> f32 {
        let e = ease_out_cubic(self.overview_raw_progress());
        if self.overview.showing {
            e
        } else {
            1.0 - e
        }
    }

    /// True while an entry/exit zoom still needs frames (drives the bounded
    /// keep-painting burst in the render loop, like the drop pill).
    pub fn overview_anim_active(&self) -> bool {
        self.overview.since.is_some() && self.overview_raw_progress() < 1.0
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

    /// Jump to an Overview1 stage. 2 (APP_GRID) is WINDOW_PICKER's scene with the
    /// Core's thumbnail strip ceded to the grid client's overlay.
    pub fn set_overview_stage(&mut self, stage: u32, animate: bool) {
        let want_grid = stage == 2;
        let want_show = stage != 0;
        if want_show == self.overview.showing && want_grid == self.overview.app_grid {
            return;
        }
        // Flip the sub-stage first: set_overview no-ops on an unchanged `showing`,
        // and a 1 -> 2 transition must still re-render + emit.
        let grid_changed = self.overview.app_grid != want_grid;
        self.overview.app_grid = want_grid;
        if want_show != self.overview.showing {
            self.set_overview(want_show, animate); // emits StateChanged via stage()
        } else if grid_changed {
            self.overview.drag = None; // the strip just changed owners mid-gesture
            self.clear_overview_search(); // the grid client owns the keyboard now
            self.queue_redraw();
            self.shared.set_overview(self.overview_stage());
            if let Some(tx) = &self.bus_signal_tx {
                let _ = tx.send(crate::bus::BusSignal::OverviewChanged {
                    state: self.overview_stage(),
                    progress: 1.0,
                });
            }
            tracing::info!(stage, "overview stage");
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

    /// Enter (`true`) or leave (`false`) the WINDOW_PICKER stage.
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

    pub fn set_overview(&mut self, show: bool, animate: bool) {
        // A context flip ends any accumulate-toward-a-switch wheel session:
        // sub-threshold residue from the overview must not combine with a later
        // desktop Super+scroll into a surprise switch (Kimi review).
        self.overview_scroll_accum = 0.0;
        // Reduced animations (virtual/software GPU): every zoom frame is a
        // full software composite — jump between stages instead.
        let animate = animate && !self.reduced_animations;
        if show == self.overview.showing {
            return;
        }
        // A live move/resize drag cannot meaningfully continue into (or out of) the
        // shrunken scene — end it cleanly first, same as a workspace switch does.
        self.cancel_pointer_grab();
        // Residual wheel travel from the last visit must not fire an instant
        // switch on the next one.
        self.overview_scroll_accum = 0.0;
        // Mirror an in-flight animation instead of restarting its clock: reversing
        // mid-zoom must continue from the CURRENT frame, not snap to the far end and
        // animate back. (Mirrored in raw-progress space; the easing asymmetry across
        // a 220ms zoom is imperceptible.)
        let raw = self.overview_raw_progress();
        self.overview.drag = None; // a stage change abandons any in-flight drag
        self.clear_overview_search(); // a fresh entry/leave starts with no query
        self.overview.showing = show;
        if show {
            // The overview never paints the workspace-switch slide: end it here so
            // it neither keeps the frames coming underneath nor reappears mid-flight
            // when the overview closes.
            self.ws_slide = None;
        }
        // Map/unmap the GNOME-dash layers to match: shown only while the overview is.
        self.reconcile_dash_layers();
        if show {
            self.overview.exit_from_grid = false;
        } else {
            // The strip stays ceded through an exit that started in APP_GRID — it was
            // never on screen, so it must not flash its slide-out mid-fade.
            self.overview.exit_from_grid = self.overview.app_grid;
            self.overview.app_grid = false; // leaving always lands on HIDDEN
        }
        // A state change from ANY source (bus, click, Esc) retires a half-done Super
        // tap: its release must not immediately re-toggle what just happened.
        self.pending_super_overview = false;
        self.overview.since = if !animate {
            None
        } else if raw < 1.0 {
            Some(
                self.start_time
                    .elapsed()
                    .checked_sub(ANIM.mul_f32(1.0 - raw))
                    .unwrap_or_default(),
            )
        } else {
            Some(self.start_time.elapsed())
        };
        self.shared.set_overview(self.overview_stage());
        // Leaving: a window that mapped BEHIND the overview (app-grid launch)
        // now takes the focus it was owed — unless the leave came from an
        // explicit window pick, which already cleared this.
        if !show {
            if let Some(win) = self.pending_map_focus.take() {
                self.focus_new_window(&win);
            }
        }
        // Window hover focus is suppressed while the overview owns the scene
        // (pointer_surface_under); re-evaluate the pointer either way so a stationary
        // cursor's focus matches the new mode.
        self.refresh_pointer_focus();
        self.queue_redraw();
        // Single end-state emission (progress 1.0). Streaming animation progress to
        // the bar (for reveal:overview easing) is a follow-up; the state machine is
        // what clients key on today.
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
        tracing::info!(stage = self.overview_stage(), "overview");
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

    /// The icon worker answered: keep the raster and redraw if the overview is
    /// still showing results (a reply can land after the search was cleared).
    pub fn overview_icon_ready(&mut self, reply: crate::iconload::IconReply) {
        let buf = crate::iconload::buffer_for(&reply.key, reply.pixels);
        self.overview.app_icons.insert(reply.key, buf);
        if self.overview.showing && !self.overview.search_apps.is_empty() {
            self.queue_redraw();
        }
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

/// The overview's screen geometry at visual progress `t` (0 = plain scene, 1 = fully
/// in the overview). Pure — shared by the renderer and the click hit-test, so what
/// you see is exactly what you hit.
pub struct OverviewLayout {
    /// The shrunken workspace scene (morphs from the full output at t=0).
    pub tile: Rectangle<i32, Logical>,
    /// One thumbnail per workspace, in index order along the strip (they slide in
    /// from beyond the strip's edge).
    pub thumbs: Vec<Rectangle<i32, Logical>>,
}

fn lerp_i(a: i32, b: i32, t: f32) -> i32 {
    a + ((b - a) as f32 * t).round() as i32
}

fn lerp_rect(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>, t: f32) -> Rectangle<i32, Logical> {
    Rectangle::new(
        (lerp_i(a.loc.x, b.loc.x, t), lerp_i(a.loc.y, b.loc.y, t)).into(),
        (
            lerp_i(a.size.w, b.size.w, t).max(1),
            lerp_i(a.size.h, b.size.h, t).max(1),
        )
            .into(),
    )
}

pub fn layout(
    full: Size<i32, Logical>,
    t: f32,
    workspaces: usize,
    chrome: Chrome,
) -> OverviewLayout {
    // `workspaces == 0` means THIS SCREEN has no workspace strip: under
    // `layout.workspacesOnlyOnPrimary` a switch never changes the side monitors, so
    // offering them a switcher (and thumbnails of workspaces they do not follow) shows
    // a control that does nothing. The scene then gets the whole area the strip would
    // have taken.
    let no_strip = workspaces == 0;
    let workspaces = workspaces.max(1);
    // Chrome insets: the top bar overlays the strip band and the GNOME dash
    // overlays the bottom, so the scene must fit BETWEEN them, like GNOME. Side bars
    // that reserve space inset the scene's width the same way.
    let (top_inset, bottom_inset) = (chrome.top.max(0), chrome.bottom.max(0));
    let (left_inset, right_inset) = (chrome.left.max(0), chrome.right.max(0));
    // A degenerate output (mid-resize, tests) collapses everything to the full rect —
    // guards every division below.
    if full.w <= 0 || full.h <= 0 {
        return OverviewLayout {
            tile: Rectangle::new((0, 0).into(), full),
            thumbs: vec![Rectangle::default(); workspaces],
        };
    }
    let full_rect = Rectangle::new((0, 0).into(), full);
    let n = workspaces as i32;
    // GNOME order top-down: search field band, workspace strip, the scene.
    // The search field is still drawn on a strip-less screen, so its band stays
    // reserved. Only the STRIP goes away; zeroing this put the scene tile under the
    // search pill.
    let search_band = SEARCH_PILL_H + MARGIN;
    // GNOME's workspace minimap is small, about 6% of the screen, so the scene
    // tile stays the visual protagonist (live finding: 13% read as a
    // top-heavy, unbalanced overview). A vertical strip takes the same share
    // of the width.
    let band = |extent: i32| {
        if no_strip {
            0
        } else {
            ((extent as f32) * 0.06).clamp(40.0, 88.0) as i32
        }
    };
    // The largest miniature of the screen that fits `avail`, KEEPING THE OUTPUT'S
    // ASPECT (one uniform scale on both axes), centred in it.
    let fit_tile = |avail: Rectangle<i32, Logical>| {
        let s = (avail.size.w as f32 / full.w as f32).min(avail.size.h as f32 / full.h as f32);
        let tw = ((full.w as f32 * s).round() as i32).max(1);
        let th = ((full.h as f32 * s).round() as i32).max(1);
        Rectangle::new(
            (avail.loc.x + (avail.size.w - tw) / 2, avail.loc.y + (avail.size.h - th) / 2).into(),
            (tw, th).into(),
        )
    };

    if !chrome.strip.vertical() {
        // Final (t = 1) geometry first. The strip claims the top band; the tile
        // scales to the largest size that fits below it.
        let strip_h = band(full.h);
        let top = top_inset + MARGIN + search_band + strip_h + MARGIN;
        let avail_x = left_inset + MARGIN;
        let avail_w = (full.w - left_inset - right_inset - 2 * MARGIN).max(1);
        let avail_h = (full.h - top - MARGIN - bottom_inset).max(1);
        let tile_end = fit_tile(Rectangle::new((avail_x, top).into(), (avail_w, avail_h).into()));

        // Thumbnails: the output's aspect at strip height, shrunk if they don't fit.
        let mut thh = strip_h;
        let mut thw = ((thh as f32 * full.w as f32 / full.h as f32).round() as i32).max(1);
        let fit_w = ((avail_w - (n - 1) * THUMB_GAP) / n).max(1);
        if thw > fit_w {
            thw = fit_w;
            thh = ((thw as f32 * full.h as f32 / full.w as f32).round() as i32).max(1);
        }
        let total = n * thw + (n - 1) * THUMB_GAP;
        let x0 = avail_x + (avail_w - total) / 2;
        // The strip slides down from just above the screen edge as t goes 0 → 1.
        let ty = lerp_i(
            -(thh + RING_W),
            top_inset + MARGIN + search_band + (strip_h - thh) / 2,
            t,
        );
        let thumbs: Vec<Rectangle<i32, Logical>> = if no_strip {
            Vec::new()
        } else {
            (0..n)
                .map(|i| Rectangle::new((x0 + i * (thw + THUMB_GAP), ty).into(), (thw, thh).into()))
                .collect()
        };
        return OverviewLayout { tile: lerp_rect(full_rect, tile_end, t), thumbs };
    }

    // A vertical strip: a column of thumbnails beside the side bar, the scene in
    // the rest of the width. The search field keeps its band at the top.
    let strip_w = band(full.w);
    let top = top_inset + MARGIN + search_band;
    let avail_h = (full.h - top - MARGIN - bottom_inset).max(1);
    let strip_share = if no_strip { 0 } else { strip_w + MARGIN };
    let on_left = chrome.strip == StripEdge::Left;
    let strip_x = if on_left {
        left_inset + MARGIN
    } else {
        full.w - right_inset - MARGIN - strip_w
    };
    let avail_x = left_inset + MARGIN + if on_left { strip_share } else { 0 };
    let avail_w = (full.w - left_inset - right_inset - 2 * MARGIN - strip_share).max(1);
    let tile_end = fit_tile(Rectangle::new((avail_x, top).into(), (avail_w, avail_h).into()));

    // Thumbnails: the output's aspect at strip width, shrunk if they don't fit
    // the column.
    let mut thw = strip_w;
    let mut thh = ((thw as f32 * full.h as f32 / full.w as f32).round() as i32).max(1);
    let fit_h = ((avail_h - (n - 1) * THUMB_GAP) / n).max(1);
    if thh > fit_h {
        thh = fit_h;
        thw = ((thh as f32 * full.w as f32 / full.h as f32).round() as i32).max(1);
    }
    let total = n * thh + (n - 1) * THUMB_GAP;
    let y0 = top + (avail_h - total) / 2;
    // The column slides in from just beyond its screen edge as t goes 0 → 1.
    let x_end = strip_x + (strip_w - thw) / 2;
    let x_start = if on_left { -(thw + RING_W) } else { full.w + RING_W };
    let tx = lerp_i(x_start, x_end, t);
    let thumbs: Vec<Rectangle<i32, Logical>> = if no_strip {
        Vec::new()
    } else {
        (0..n)
            .map(|i| Rectangle::new((tx, y0 + i * (thh + THUMB_GAP)).into(), (thw, thh).into()))
            .collect()
    };
    OverviewLayout { tile: lerp_rect(full_rect, tile_end, t), thumbs }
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

/// The active workspace's windows with their exposé rects at visual progress `t`:
/// each window morphs from its REAL scene rect (t = 0) to its spread cell (t = 1).
/// Back-to-front (Space order) — iterate reversed for front-to-back element order.
/// Spread cells are computed against the SETTLED layout so targets don't drift
/// mid-zoom.
pub fn spread_windows(
    state: &TheCore,
    full: Size<i32, Logical>,
    origin: Point<i32, Logical>,
    t: f32,
    output: Option<&Output>,
) -> Vec<(Window, Rectangle<i32, Logical>)> {
    // Per-output workspace count, so this agrees with what the renderer drew on THIS
    // screen. A strip-less screen reclaims the strip band, which moves the tile.
    let ws_count = output
        .map(|o| state.workspaces_for_output(o))
        .unwrap_or_else(|| state.workspaces.len());
    let avail = layout(full, 1.0, ws_count, state.overview_chrome()).tile;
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
    let cells = spread_rects(avail, &sizes);
    windows
        .into_iter()
        .zip(cells)
        .map(|((w, scene), cell)| (w, lerp_rect(scene, cell, t)))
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
/// `t` is the transition the renderer is CURRENTLY drawing at, not the settled 1.0 the
/// rest of the hit testing uses. A miniature is large and moves a little, so aiming at
/// where it will settle is fine; a close button is small and moves the whole way, so
/// during the 220ms entry the settled button sat under the pointer while nothing was
/// drawn there — a click closed a window with no button visible — and the button that
/// WAS on screen could not be hit at all.
pub fn close_button_at(
    state: &TheCore,
    full: Size<i32, Logical>,
    origin: Point<i32, Logical>,
    pos: Point<f64, Logical>,
    t: f32,
    output: Option<&Output>,
) -> Option<Window> {
    if full.w <= 0 || full.h <= 0 || state.overview.app_grid {
        return None;
    }
    let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
    // `t` from the caller, not 1.0: the button you can SEE is the button you hit.
    // `output` so the spread is this screen's, not the whole session's.
    spread_windows(state, full, origin, t, output)
        .into_iter()
        .find(|(_, dest)| close_button_rect(*dest).is_some_and(|r| r.contains(p)))
        .map(|(w, _)| w)
}

/// What a click at `pos` lands on, tested against the SETTLED (t = 1) layout — the
/// zoom is 220ms, so clicks meaningfully target the final geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewHit {
    Thumb(usize),
    Tile,
    Backdrop,
}

/// Gap between the main tile and its edge PEEKS.
const PEEK_GAP: i32 = 14;

/// The neighbor-workspace PEEK rects (GNOME's carousel edges): full-size
/// workspace rects hanging mostly off-screen beside the tile, so only a sliver
/// shows. Left/right of it for a horizontal strip, above/below for a vertical one
/// (`vertical`), so the peeks sit on the axis workspaces move along. Pure, shared
/// by the renderer and the hit-test; clicking a sliver switches, dropping a window
/// on one moves it there.
pub fn peek_rects(
    tile: Rectangle<i32, Logical>,
    active: usize,
    count: usize,
    vertical: bool,
) -> Vec<(usize, Rectangle<i32, Logical>)> {
    let before: Point<i32, Logical> = if vertical {
        (tile.loc.x, tile.loc.y - PEEK_GAP - tile.size.h).into()
    } else {
        (tile.loc.x - PEEK_GAP - tile.size.w, tile.loc.y).into()
    };
    let after: Point<i32, Logical> = if vertical {
        (tile.loc.x, tile.loc.y + tile.size.h + PEEK_GAP).into()
    } else {
        (tile.loc.x + tile.size.w + PEEK_GAP, tile.loc.y).into()
    };
    let mut out = Vec::new();
    // A screen that follows no workspaces has no neighbours to peek at. Without this
    // the LEFT peek still appeared for any active > 0 (only the right one is bounded by
    // `count`), giving a strip-less screen an invisible click target that switched the
    // primary's workspace. Guarded here because render and hit-testing share it.
    if count == 0 {
        return out;
    }
    if active > 0 {
        out.push((active - 1, Rectangle::new(before, tile.size)));
    }
    if active + 1 < count {
        out.push((active + 1, Rectangle::new(after, tile.size)));
    }
    out
}

pub fn hit(
    full: Size<i32, Logical>,
    pos: Point<f64, Logical>,
    workspaces: usize,
    active: usize,
    chrome: Chrome,
    include_peeks: bool,
) -> OverviewHit {
    let lay = layout(full, 1.0, workspaces, chrome);
    let p: Point<i32, Logical> = (pos.x as i32, pos.y as i32).into();
    for (i, r) in lay.thumbs.iter().enumerate() {
        if r.contains(p) {
            return OverviewHit::Thumb(i);
        }
    }
    // Side peeks are click/drop targets ONLY while they are actually rendered
    // (settled picker stage); otherwise a hit maps to an invisible workspace.
    if include_peeks {
        for (i, r) in peek_rects(lay.tile, active, workspaces, chrome.strip.vertical()) {
            if r.contains(p) {
                return OverviewHit::Thumb(i);
            }
        }
    }
    if lay.tile.contains(p) {
        OverviewHit::Tile
    } else {
        OverviewHit::Backdrop
    }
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
    let lay = layout(full, 1.0, ws_count, state.overview_chrome());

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
    spread_windows(state, full, origin, 1.0, output)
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
fn wallpaper_elements<R>(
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
/// the destination, crop to it. The destination keeps the output aspect by
/// construction ([`layout`]), so x/y scales are equal up to rounding.
fn wrap_into<R>(
    elems: Vec<WaylandSurfaceRenderElement<R>>,
    full: Size<i32, Logical>,
    dest: Rectangle<i32, Logical>,
    oscale: f64,
    out: &mut Vec<OverviewElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    if full.w <= 0 || full.h <= 0 {
        return;
    }
    let scale = smithay::utils::Scale {
        x: dest.size.w as f64 / full.w as f64,
        y: dest.size.h as f64 / full.h as f64,
    };
    let dest_phys = dest.to_physical_precise_round(oscale);
    for e in elems {
        let scaled = RescaleRenderElement::from_element(e, (0, 0).into(), scale);
        let moved = RelocateRenderElement::from_element(scaled, dest_phys.loc, Relocate::Relative);
        if let Some(cropped) = CropRenderElement::from_element(moved, oscale, dest_phys) {
            out.push(OverviewElement::Scene(cropped));
        }
    }
}

/// [`wrap_into`], but the result renders as a re-identified THUMB copy (see
/// [`ReId`]): the same surface may legally render in the tile / an edge peek and
/// in its workspace thumbnail within one frame.
// Eight arguments, and grouping them would only move the same values behind a struct
// that exists for one call site. The renderer's frame (size, dest, scale) and the
// re-identification key are genuinely independent inputs.
#[allow(clippy::too_many_arguments)]
fn wrap_into_reid<R>(
    elems: Vec<WaylandSurfaceRenderElement<R>>,
    full: Size<i32, Logical>,
    dest: Rectangle<i32, Logical>,
    oscale: f64,
    ws: usize,
    ids: &mut ThumbIds,
    out: &mut Vec<OverviewElement<R>>,
) where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + 'static,
{
    if full.w <= 0 || full.h <= 0 {
        return;
    }
    let scale = smithay::utils::Scale {
        x: dest.size.w as f64 / full.w as f64,
        y: dest.size.h as f64 / full.h as f64,
    };
    let dest_phys = dest.to_physical_precise_round(oscale);
    for e in elems {
        let id = ids.id_for(ws, e.id());
        let scaled = RescaleRenderElement::from_element(e, (0, 0).into(), scale);
        let moved = RelocateRenderElement::from_element(scaled, dest_phys.loc, Relocate::Relative);
        if let Some(cropped) = CropRenderElement::from_element(moved, oscale, dest_phys) {
            out.push(OverviewElement::Thumb(ReId::new(id, cropped)));
        }
    }
}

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
        let lay = layout(full, 1.0, ws_count, chrome);
        let rects = app_row_rects(full, lay.tile.loc.y + 12, self.overview.search_apps.len());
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

/// Build the full overview frame at visual progress `t`, front-to-back:
/// bar chrome → thumbnails (content, then ring) → the window spread → the fading
/// 1:1 wallpaper → the backdrop. Handed straight to the damage tracker (bypasses
/// `space::render_output`, which composites 1:1).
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
pub fn slide_elements<R>(
    state: &mut TheCore,
    renderer: &mut R,
    output: &Output,
) -> Vec<OverviewElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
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

    let mut out: Vec<OverviewElement<R>> = Vec::new();

    // 1. Bars/notifications (Top + Overlay layers) — static, above the glide.
    {
        let map = layer_map_for_output(output);
        for kind in [WlrLayer::Overlay, WlrLayer::Top] {
            // The modal is drawn on top by the frame builder (`modal_elements`).
            for l in map.layers().rev().filter(|l| l.layer() == kind && !is_live_modal(state, l.wl_surface())) {
                let Some(g) = map.layer_geometry(l) else {
                    continue;
                };
                let mut elems = Vec::new();
                surface_tree_with_popups(renderer, l.wl_surface(), g.loc, 1.0, oscale, &mut elems);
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
        wrap_into(elems, full, dest, oscale, &mut out);
    }

    // 3. The wallpaper (Bottom + Background layers), static under everything.
    {
        let mut elems = Vec::new();
        wallpaper_elements(renderer, output, 1.0, oscale, &mut elems);
        out.extend(elems.into_iter().map(OverviewElement::Layer));
    }

    out
}

/// `for_capture` excludes the screenshot tool's own layer surface. It is a PARAMETER
/// rather than a blanket filter because this same function renders the LIVE screen: a
/// filter applied unconditionally would make the screenshot tool invisible to the user
/// while the overview is up.
pub fn overview_elements<R>(
    state: &mut TheCore,
    renderer: &mut R,
    output: &Output,
    t: f32,
    for_capture: bool,
) -> Vec<OverviewElement<R>>
where
    R: Renderer + ImportAll + ImportMem,
    R::TextureId: Clone + Send + 'static,
{
    let Some(out_geo) = state.space.output_geometry(output) else {
        return Vec::new();
    };
    let oscale = output.current_scale().fractional_scale();
    let own_name = output.name();
    let full = out_geo.size;
    // How many workspaces THIS screen follows. Bound once so every consumer below
    // (strip, peeks, drop hit-test) agrees; a strip drawn from one number and
    // hit-tested with another leaves invisible click targets behind.
    let ws_count = state.workspaces_for_output(output);
    let chrome = state.overview_chrome();
    let lay = layout(full, t, ws_count, chrome);
    let alpha = t; // overview chrome fades in with the zoom
    let dark = state.overview.dark;
    let bg = if dark { BACKDROP_DARK } else { BACKDROP_LIGHT };
    let ring_idle = if dark { RING_IDLE_DARK } else { RING_IDLE_LIGHT };
    let fill = if dark { FILL_DARK } else { FILL_LIGHT };

    let mut out: Vec<OverviewElement<R>> = Vec::new();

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
            // rect, so hand it a pseudo-full of the window's size.
            wrap_into(elems, gsize, dest, oscale, &mut out);
        }
    }
    // The workspace a started drag currently hovers (its ring lights up as the drop target).
    let drop_target = state
        .overview
        .drag
        .as_ref()
        .filter(|d| d.started && d.output == own_name)
        .and_then(|d| match hit(full, d.pos, ws_count, state.active_workspace, chrome, !state.overview.app_grid && !state.overview.exit_from_grid) {
            OverviewHit::Thumb(i) => Some(i),
            _ => None,
        });

    // 1. The bar (Top/Overlay layer chrome), unscaled above everything — INCLUDING
    //    its open popovers, which stay hit-testable in the overview and so must stay
    //    visible too.
    {
        let map = layer_map_for_output(output);
        for kind in [WlrLayer::Overlay, WlrLayer::Top] {
            // The screenshot tool is never part of the picture it is taking. It maps as
            // an Overlay layer and its freeze is captured a few frames later, so now that
            // mapping no longer closes the overview (handlers::layer_mapped) it would
            // otherwise appear in its own capture. Live renders keep it, obviously.
            // The modal is drawn on top by the frame builder (`modal_elements`).
            for l in map.layers().rev().filter(|l| {
                l.layer() == kind
                    && !(for_capture && l.namespace() == "theshell-shot")
                    && !is_live_modal(state, l.wl_surface())
            }) {
                let Some(g) = map.layer_geometry(l) else {
                    continue;
                };
                let mut elems = Vec::new();
                surface_tree_with_popups(renderer, l.wl_surface(), g.loc, 1.0, oscale, &mut elems);
                out.extend(elems.into_iter().map(OverviewElement::Layer));
            }
        }
    }

    // 1b. The search FIELD: always visible while the picker owns the screen
    //     (GNOME's "Type to search" affordance — the launch-anything feature
    //     was invisible until you typed). Shows the live query, or a dimmed
    //     placeholder when empty. Fades with the overview so it never lingers
    //     through the exit zoom.
    // In the APP_GRID stage the grid CLIENT owns a REAL search field in the
    // same spot — the Core's pill would be a non-functional double under it.
    if t > 0.35 && !state.overview.app_grid && !state.overview.exit_from_grid {
        let pill_w = SEARCH_PILL_W.min((full.w - 2 * MARGIN).max(1));
        let px = (full.w - pill_w) / 2;
        // The field owns the TOP band (GNOME order): above the workspace strip.
        let py = chrome.top + MARGIN;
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
        // Text first (front), then its background (behind).
        if let Some((_, _, buf)) = &state.overview.search_pill {
            if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                Point::<i32, Logical>::from((px + SEARCH_PILL_PAD, py))
                    .to_physical_precise_round(oscale),
                buf,
                Some(alpha),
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
                Some(alpha),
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
            let rects = app_row_rects(full, lay.tile.loc.y + 12, apps.len());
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
                match state.overview.app_icons.lookup(&icon_key) {
                    crate::iconload::IconLookup::Ready(buf) => {
                        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                            renderer,
                            icon_loc,
                            buf,
                            Some(alpha),
                            None,
                            None,
                            Kind::Unspecified,
                        ) {
                            out.push(OverviewElement::Text(e));
                        }
                    }
                    crate::iconload::IconLookup::Missing => {}
                    crate::iconload::IconLookup::Unknown => {
                        placeholder = true;
                        if !state.overview.app_icons.is_pending(&icon_key) {
                            use crate::iconload::Requested;
                            match state.overview.icon_worker.request(&icon_key, &state.loop_handle) {
                                Requested::Queued => state.overview.app_icons.mark_pending(icon_key),
                                // Asked again on a later frame; replies in flight bring one.
                                // Without a worker the tile keeps the placeholder:
                                // asking again returns at once.
                                Requested::Busy | Requested::Unavailable => {}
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
                            Some(alpha),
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
                    Some(alpha),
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
                            Some(alpha),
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
        if !placeholder && !state.overview.app_grid && !state.overview.exit_from_grid {
            let dim = &mut state.overview.chrome.search_dim;
            dim.update((full.w, full.h), [0.0, 0.0, 0.0, 0.35]);
            out.push(OverviewElement::Chrome(SolidColorRenderElement::from_buffer(
                dim,
                Point::<i32, Logical>::from((0, 0)).to_physical_precise_round(oscale),
                oscale,
                alpha,
                Kind::Unspecified,
            )));
        }
    }

    // 2. Workspace thumbnails: live content, ringed (ring sits BEHIND the content).
    //    In the APP_GRID stage the grid CLIENT draws the workspace strip (as drop
    //    targets it owns), so the Core cedes it entirely.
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
    // This output's thumb ids, out of the state for the loop (it borrows the
    // state immutably) and back in after it. Tables of screens that are gone
    // are dropped here as well.
    {
        let space = &state.space;
        state
            .overview
            .thumb_ids
            .retain(|name, _| space.outputs().any(|o| o.name() == *name));
    }
    let mut ids = state.overview.thumb_ids.remove(&own_name).unwrap_or_default();
    for i in 0..ws_count {
        if state.overview.app_grid || state.overview.exit_from_grid {
            break;
        }
        let dest = lay.thumbs[i];
        if dest.size.w <= 1 || dest.size.h <= 1 {
            continue;
        }
        // EVERY workspace thumb shows its content — including the active one and
        // the neighbor peeks. Their surfaces also render in the tile / at the
        // screen edges this frame, so the thumb copies go through wrap_into_reid:
        // re-identified elements keep the damage tracker unambiguous (the old
        // skip-the-duplicates rule left neighbor thumbs as EMPTY panels — user
        // report: "should always render a preview").
        {
            if i == state.active_workspace {
                // This output's windows only — see spread_windows for why this is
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
                        let loc =
                            state.space.element_location(w).unwrap_or_default() - out_geo.loc;
                        (w.clone(), loc)
                    })
                    .collect();
                let mut elems = Vec::new();
                for (w, loc) in windows {
                    window_elements(renderer, &w, loc, alpha, oscale, &mut elems);
                }
                wrap_into_reid(elems, full, dest, oscale, i, &mut ids, &mut out);
            } else {
                let scene = stashed_scene(
                    renderer,
                    &state.workspaces[i].stashed,
                    out_geo.loc,
                    alpha,
                    oscale,
                    &|w, loc| state.stash_belongs_to(w, loc, &own_name),
                );
                wrap_into_reid(scene, full, dest, oscale, i, &mut ids, &mut out);
            }
        }

        // Base fill between the content and the ring: an empty workspace reads as a
        // framed panel, and the ring reads as a BORDER, not a slab.
        let fbuf = &mut state.overview.chrome.fills[i];
        fbuf.update(dest.size, fill);
        out.push(OverviewElement::Chrome(SolidColorRenderElement::from_buffer(
            fbuf,
            dest.loc.to_physical_precise_round(oscale),
            oscale,
            alpha,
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
            alpha,
            Kind::Unspecified,
        )));
    }
    // Prune only after a pass that drew the strip: while the app grid owns it
    // the loop draws nothing, and pruning then would re-id every thumb (one
    // full-strip damage frame) when the strip comes back.
    if !state.overview.app_grid && !state.overview.exit_from_grid {
        ids.end_frame();
    }
    state.overview.thumb_ids.insert(own_name.clone(), ids);

    // 2b. NEIGHBOR PEEKS (GNOME's carousel edges): the previous/next workspace
    //     as full-size scenes hanging mostly off-screen beside the tile — only
    //     a sliver shows, enough to say "there's more over here". Clickable
    //     (hit() maps them to Thumb) and valid drop targets. Slightly dimmed so
    //     the active tile stays the protagonist; skipped while the app grid
    //     owns the scene and until the zoom has mostly settled.
    if !state.overview.app_grid && !state.overview.exit_from_grid && t > 0.6 {
        let peeks = peek_rects(lay.tile, state.active_workspace, ws_count, chrome.strip.vertical());
        for (idx, (i, dest)) in peeks.iter().enumerate() {
            let scene = stashed_scene(
                renderer,
                &state.workspaces[*i].stashed,
                out_geo.loc,
                alpha * 0.75,
                oscale,
                &|w, loc| state.stash_belongs_to(w, loc, &own_name),
            );
            wrap_into(scene, full, *dest, oscale, &mut out);
            let fbuf = ensure_scrim(&mut state.overview.chrome.peek_fills, idx);
            fbuf.update(dest.size, if dark { FILL_DARK } else { FILL_LIGHT });
            out.push(OverviewElement::Chrome(SolidColorRenderElement::from_buffer(
                fbuf,
                dest.loc.to_physical_precise_round(oscale),
                oscale,
                alpha * 0.75,
                Kind::Unspecified,
            )));
        }
    }

    // 2b. The tile's rounded-corner masks, pushed BEFORE the spread windows and
    //     wallpaper so they render IN FRONT of both (front-to-back order): a
    //     maximized miniature reaching the tile edge gets rounded like the
    //     wallpaper does. Backdrop-colored inverse corners on a solid backdrop.
    if !state.overview.app_grid && t > 0.05 {
        let key = (bg[0].to_bits(), bg[1].to_bits(), bg[2].to_bits());
        let stale =
            !matches!(&state.overview.chrome.tile_corners, Some((k, _)) if *k == key);
        if stale {
            let col = [bg[0], bg[1], bg[2]];
            let mk = |fx: bool, fy: bool| {
                MemoryRenderBuffer::from_slice(
                    &corner_patch_rgba(TILE_RADIUS, col, fx, fy),
                    Fourcc::Abgr8888,
                    (TILE_RADIUS, TILE_RADIUS),
                    1,
                    Transform::Normal,
                    None,
                )
            };
            state.overview.chrome.tile_corners =
                Some((key, [mk(false, false), mk(true, false), mk(false, true), mk(true, true)]));
        }
        if let Some((_, bufs)) = &state.overview.chrome.tile_corners {
            let tl = lay.tile.loc;
            let (tw, th) = (lay.tile.size.w, lay.tile.size.h);
            let spots = [
                (tl.x, tl.y),
                (tl.x + tw - TILE_RADIUS, tl.y),
                (tl.x, tl.y + th - TILE_RADIUS),
                (tl.x + tw - TILE_RADIUS, tl.y + th - TILE_RADIUS),
            ];
            for (buf, (x, y)) in bufs.iter().zip(spots) {
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    Point::<i32, Logical>::from((x, y)).to_physical_precise_round(oscale),
                    buf,
                    Some(alpha),
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(OverviewElement::Text(e));
                }
            }
        }
    }

    // 3. The exposé: each active-workspace window morphing from its real scene rect
    //    into its spread cell (full opacity — they are the interface). Front-to-back
    //    element order, so iterate the back-to-front spread reversed. In APP_GRID the
    //    grid client owns the whole scene; the Core keeps just the backdrop.
    if !state.overview.app_grid {
        let query = state.overview.search.to_lowercase();
        let searching = !query.is_empty();
        let spread = spread_windows(state, full, out_geo.loc, t, Some(output));
        // Matches in reading order (spread == row-major window order). The selected
        // one is ringed in accent; the rest are dimmed by a scrim.
        let matches: Vec<usize> = spread
            .iter()
            .enumerate()
            .filter(|(_, (w, _))| window_matches(w, &query))
            .map(|(i, _)| i)
            .collect();
        let sel_spread = searching
            .then(|| matches.get(state.overview.search_sel.min(matches.len().saturating_sub(1))))
            .flatten()
            .copied();
        let scrim = if dark { SEARCH_SCRIM_DARK } else { SEARCH_SCRIM_LIGHT };
        let mut scrim_slot = 0usize;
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
                    alpha,
                    Kind::Unspecified,
                )));
                scrim_slot += 1;
            }
            // Close button, IN FRONT of the miniature (pushed first): one per
            // window, hanging on its top-right corner (user request).
            if !searching {
                if let Some(btn) = close_button_rect(*dest) {
                    while state.overview.chrome.close_btns.len() <= i {
                        let idx = state.overview.chrome.close_btns.len();
                        let _ = idx;
                        let rgba = close_button_rgba(CLOSE_BTN, dark);
                        state.overview.chrome.close_btns.push((
                            dark,
                            MemoryRenderBuffer::from_slice(
                                &rgba,
                                Fourcc::Abgr8888,
                                (CLOSE_BTN, CLOSE_BTN),
                                1,
                                Transform::Normal,
                                None,
                            ),
                        ));
                    }
                    if state.overview.chrome.close_btns[i].0 != dark {
                        let rgba = close_button_rgba(CLOSE_BTN, dark);
                        state.overview.chrome.close_btns[i] = (
                            dark,
                            MemoryRenderBuffer::from_slice(
                                &rgba,
                                Fourcc::Abgr8888,
                                (CLOSE_BTN, CLOSE_BTN),
                                1,
                                Transform::Normal,
                                None,
                            ),
                        );
                    }
                    if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        btn.loc.to_physical_precise_round(oscale),
                        &state.overview.chrome.close_btns[i].1,
                        Some(alpha),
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
            wrap_into(elems, w.geometry().size, *dest, oscale, &mut out);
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
                    alpha,
                    Kind::Unspecified,
                )));
            }
        }
    }

    // 4. The wallpaper ZOOMS OUT WITH THE SCENE (GNOME): wrapped into the tile
    //    rect, which is the full output at t = 0 and the miniature when settled —
    //    the zoom falls out of the shared layout (corners rounded by 2b above).
    //    The APP_GRID stage cedes the whole scene to the grid client and keeps
    //    only the backdrop.
    if !state.overview.app_grid {
        // Exiting FROM the grid the wallpaper was not on screen at all (the grid
        // client owned the scene), so it fades in from zero with the exit.
        let wp_alpha = if state.overview.exit_from_grid { 1.0 - t } else { 1.0 };
        let mut wp = Vec::new();
        wallpaper_elements(renderer, output, wp_alpha, oscale, &mut wp);
        wrap_into(wp, full, lay.tile, oscale, &mut out);
    }

    // 5. The backdrop, bottom-most.
    let bd = &mut state.overview.chrome.backdrop;
    bd.update(full, [bg[0], bg[1], bg[2], 1.0]);
    out.push(OverviewElement::Chrome(SolidColorRenderElement::from_buffer(
        bd,
        Point::<i32, Logical>::from((0, 0)).to_physical_precise_round(oscale),
        oscale,
        alpha,
        Kind::Unspecified,
    )));


    // The perf HUD stays visible through the overview (that's when you're
    // usually measuring) — front-most, same builder as the chrome path.
    if let Some(e) = crate::overlay::hud_render_element(state, renderer, oscale) {
        out.insert(0, OverviewElement::Text(e));
    }
    out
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

    /// A screen that follows no workspaces gets no strip, and the scene claims the
    /// space the strip would have taken. Both halves matter: `workspacesOnlyOnPrimary`
    /// used to draw a switcher on the side monitors that could not switch anything.
    #[test]
    fn a_screen_without_workspaces_has_no_strip() {
        let full = Size::<i32, Logical>::from((2560, 1440));
        let with_strip = layout(full, 1.0, WORKSPACE_COUNT, Chrome::default());
        let none = layout(full, 1.0, 0, Chrome::default());

        assert!(!with_strip.thumbs.is_empty(), "control: a normal screen has thumbs");
        assert!(none.thumbs.is_empty(), "no workspaces on this screen means no thumbnails");
        // The reclaimed band makes the scene tile strictly bigger and higher up.
        assert!(
            none.tile.size.h > with_strip.tile.size.h,
            "the scene should reclaim the strip band: {} vs {}",
            none.tile.size.h,
            with_strip.tile.size.h
        );
        assert!(none.tile.loc.y < with_strip.tile.loc.y);
        // Still a true miniature of the screen, and still on-screen.
        let ar = |r: Rectangle<i32, Logical>| r.size.w as f32 / r.size.h as f32;
        assert!((ar(none.tile) - (full.w as f32 / full.h as f32)).abs() < 0.01);
        assert!(none.tile.loc.x >= 0 && none.tile.loc.y >= 0);
        assert!(none.tile.loc.x + none.tile.size.w <= full.w);
        assert!(none.tile.loc.y + none.tile.size.h <= full.h);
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

    #[test]
    fn settled_tile_keeps_aspect_and_fits() {
        for (w, h) in [(1920, 1080), (1072, 800), (2560, 1440), (800, 1280)] {
            let full = size(w, h);
            let lay = layout(full, 1.0, WORKSPACE_COUNT, Chrome::default());
            // aspect held (uniform scale, ±1px rounding)
            let sx = lay.tile.size.w as f64 / w as f64;
            let sy = lay.tile.size.h as f64 / h as f64;
            assert!((sx - sy).abs() < 0.01, "{w}x{h}: non-uniform {sx} vs {sy}");
            // fully on-screen with the margin honored
            assert!(lay.tile.loc.x >= MARGIN - 1 && lay.tile.loc.y >= MARGIN);
            assert!(lay.tile.loc.x + lay.tile.size.w <= w - MARGIN + 1);
            assert!(lay.tile.loc.y + lay.tile.size.h <= h - MARGIN + 1);
            // horizontally centred
            let lm = lay.tile.loc.x;
            let rm = w - (lay.tile.loc.x + lay.tile.size.w);
            assert!((lm - rm).abs() <= 1, "{w}x{h}: off-centre {lm} vs {rm}");
        }
    }

    #[test]
    fn thumbs_hold_aspect_fit_and_dont_overlap_tile() {
        let full = size(1920, 1080);
        let lay = layout(full, 1.0, WORKSPACE_COUNT, Chrome::default());
        assert_eq!(lay.thumbs.len(), WORKSPACE_COUNT);
        for (i, th) in lay.thumbs.iter().enumerate() {
            let sx = th.size.w as f64 / 1920.0;
            let sy = th.size.h as f64 / 1080.0;
            assert!((sx - sy).abs() < 0.01, "thumb {i} aspect broken");
            assert!(th.loc.x >= 0 && th.loc.x + th.size.w <= 1920);
            assert!(th.loc.y + th.size.h <= lay.tile.loc.y, "thumb {i} overlaps tile");
            if i > 0 {
                let prev = lay.thumbs[i - 1];
                assert!(prev.loc.x + prev.size.w < th.loc.x, "thumbs {i} overlap");
            }
        }
    }

    #[test]
    fn zoom_interpolates_from_full_output() {
        let full = size(1920, 1080);
        let start = layout(full, 0.0, WORKSPACE_COUNT, Chrome::default());
        assert_eq!(start.tile, Rectangle::new((0, 0).into(), full));
        // thumbs start fully above the screen edge
        for th in &start.thumbs {
            assert!(th.loc.y + th.size.h <= 0);
        }
        // monotonic-ish shrink
        let a = layout(full, 0.5, WORKSPACE_COUNT, Chrome::default()).tile;
        let b = layout(full, 1.0, WORKSPACE_COUNT, Chrome::default()).tile;
        assert!(a.size.w > b.size.w && a.size.w < full.w);
    }

    /// A side-bar layout: the strip becomes a column beside the bar, thumbnails keep
    /// the screen's aspect, never overlap each other or the scene, and slide in from
    /// beyond their own edge rather than from above.
    #[test]
    fn vertical_strip_is_a_column_beside_the_scene() {
        let full = size(1920, 1080);
        for edge in [StripEdge::Left, StripEdge::Right] {
            let lay = layout(full, 1.0, WORKSPACE_COUNT, Chrome::on(edge));
            assert_eq!(lay.thumbs.len(), WORKSPACE_COUNT);
            for (i, th) in lay.thumbs.iter().enumerate() {
                let sx = th.size.w as f64 / 1920.0;
                let sy = th.size.h as f64 / 1080.0;
                assert!((sx - sy).abs() < 0.02, "{edge:?} thumb {i} aspect broken");
                assert!(th.loc.y >= 0 && th.loc.y + th.size.h <= 1080);
                assert!(th.loc.x >= 0 && th.loc.x + th.size.w <= 1920);
                match edge {
                    StripEdge::Left => assert!(th.loc.x + th.size.w <= lay.tile.loc.x, "{edge:?} thumb {i} overlaps tile"),
                    _ => assert!(th.loc.x >= lay.tile.loc.x + lay.tile.size.w, "{edge:?} thumb {i} overlaps tile"),
                }
                if i > 0 {
                    let prev = lay.thumbs[i - 1];
                    assert_eq!(prev.loc.x, th.loc.x, "{edge:?} column drifts");
                    assert!(prev.loc.y + prev.size.h < th.loc.y, "{edge:?} thumbs {i} overlap");
                }
            }
            // The scene is still a true miniature, inside the screen.
            let ar = lay.tile.size.w as f32 / lay.tile.size.h as f32;
            assert!((ar - 1920.0 / 1080.0).abs() < 0.01);
            assert!(lay.tile.loc.x >= 0 && lay.tile.loc.x + lay.tile.size.w <= 1920);
            // At t = 0 the column waits fully beyond its own edge.
            let start = layout(full, 0.0, WORKSPACE_COUNT, Chrome::on(edge));
            for th in &start.thumbs {
                match edge {
                    StripEdge::Left => assert!(th.loc.x + th.size.w <= 0),
                    _ => assert!(th.loc.x >= 1920),
                }
            }
        }
    }

    /// Side insets (an exclusive left bar) move the scene over instead of letting
    /// it sit under the bar, on both strip orientations.
    #[test]
    fn side_insets_keep_the_scene_clear_of_side_bars() {
        let full = size(1920, 1080);
        for edge in [StripEdge::Top, StripEdge::Left, StripEdge::Right] {
            let chrome = Chrome { left: 64, right: 0, top: 0, bottom: 0, strip: edge };
            let lay = layout(full, 1.0, WORKSPACE_COUNT, chrome);
            assert!(lay.tile.loc.x >= 64, "{edge:?}: tile under the left bar");
            for th in &lay.thumbs {
                assert!(th.loc.x >= 64, "{edge:?}: thumb under the left bar");
            }
        }
    }

    /// Vertical peeks hang above/below the tile; horizontal ones beside it.
    #[test]
    fn peeks_follow_the_strip_axis() {
        let tile = Rectangle::<i32, Logical>::new((300, 200).into(), (1200, 675).into());
        let h = peek_rects(tile, 1, 3, false);
        assert_eq!(h.len(), 2);
        assert!(h[0].1.loc.x + h[0].1.size.w < tile.loc.x && h[0].1.loc.y == tile.loc.y);
        assert!(h[1].1.loc.x > tile.loc.x + tile.size.w && h[1].1.loc.y == tile.loc.y);
        let v = peek_rects(tile, 1, 3, true);
        assert_eq!(v.len(), 2);
        assert!(v[0].1.loc.y + v[0].1.size.h < tile.loc.y && v[0].1.loc.x == tile.loc.x);
        assert!(v[1].1.loc.y > tile.loc.y + tile.size.h && v[1].1.loc.x == tile.loc.x);
        assert!(peek_rects(tile, 0, 0, true).is_empty());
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
    fn hit_maps_thumbs_tile_backdrop() {
        let full = size(1920, 1080);
        let lay = layout(full, 1.0, WORKSPACE_COUNT, Chrome::default());
        for (i, th) in lay.thumbs.iter().enumerate() {
            let c = (
                (th.loc.x + th.size.w / 2) as f64,
                (th.loc.y + th.size.h / 2) as f64,
            );
            assert_eq!(hit(full, c.into(), WORKSPACE_COUNT, 0, Chrome::default(), true), OverviewHit::Thumb(i));
        }
        let tc = (
            (lay.tile.loc.x + lay.tile.size.w / 2) as f64,
            (lay.tile.loc.y + lay.tile.size.h / 2) as f64,
        );
        assert_eq!(hit(full, tc.into(), WORKSPACE_COUNT, 0, Chrome::default(), true), OverviewHit::Tile);
        assert_eq!(hit(full, (1.0, (1080 - 2) as f64).into(), WORKSPACE_COUNT, 0, Chrome::default(), true), OverviewHit::Backdrop);
    }

    #[test]
    fn degenerate_output_never_panics() {
        // (Smithay's Size asserts non-negative at construction, so negative axes can't
        // reach layout(); zero-size is the real mid-resize hazard.)
        for full in [size(0, 0), size(100, 0), size(0, 100), size(1, 1), size(30, 30)] {
            let lay = layout(full, 1.0, WORKSPACE_COUNT, Chrome::default());
            let _ = layout(full, 0.5, WORKSPACE_COUNT, Chrome::default());
            assert_eq!(lay.thumbs.len(), WORKSPACE_COUNT);
            let _ = hit(full, (0.0, 0.0).into(), WORKSPACE_COUNT, 0, Chrome::default(), true);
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
        let lay = layout(full, 1.0, WORKSPACE_COUNT, Chrome::default());
        // The centre of the tile unmaps to the centre of the scene.
        let c = (
            lay.tile.loc.x as f64 + lay.tile.size.w as f64 / 2.0,
            lay.tile.loc.y as f64 + lay.tile.size.h as f64 / 2.0,
        );
        let sp = unmap_point(lay.tile, full, c.into()).unwrap();
        assert!((sp.x - 960.0).abs() < 4.0, "x {}", sp.x);
        assert!((sp.y - 540.0).abs() < 4.0, "y {}", sp.y);
        // A thumbnail corner unmaps near the scene origin.
        let th = lay.thumbs[0];
        let sp0 = unmap_point(th, full, ((th.loc.x + 1) as f64, (th.loc.y + 1) as f64).into()).unwrap();
        assert!(sp0.x >= 0.0 && sp0.x < 40.0 && sp0.y >= 0.0 && sp0.y < 40.0);
        // Outside → None; degenerate → None.
        assert!(unmap_point(lay.tile, full, (1.0, 1.0).into()).is_none());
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
            let buf = corner_patch_rgba(TILE_RADIUS, [0.5, 0.5, 0.5], fx, fy);
            let a = |x: i32, y: i32| buf[((y * TILE_RADIUS + x) * 4 + 3) as usize];
            assert_eq!(a(outer.0, outer.1), 255, "outer corner opaque (fx={fx} fy={fy})");
            assert_eq!(a(inner.0, inner.1), 0, "inner corner clear (fx={fx} fy={fy})");
        }
    }
}
