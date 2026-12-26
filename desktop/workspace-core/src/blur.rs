//! Blur behind the shell's own layer surfaces: bars, the app grid, notifications,
//! the launcher, and the popovers these open.
//!
//! The frame builders hand their finished element list (front to back) to
//! [`apply`]. It finds the shell surfaces that want blur, takes everything drawn
//! behind the back-most of them, and blurs that once per output with a dual
//! Kawase filter. The content is drawn at half resolution into a texture, halved
//! `iterations` more times with a 5-tap filter, and grown back with an 8-tap tent
//! filter. The last growing step runs in the composite shader, which draws the
//! result behind each surface, masked by the surface's own alpha. Stacked blurred
//! surfaces (a popover over its bar) share one blurred picture; only surfaces
//! behind a translucent one between them get a second (see `split_at`), so an
//! output runs at most two blur chains per frame however many surfaces ask.
//!
//! The blurred texture is kept per output. A damage tracker watches what is drawn
//! behind the blurred surfaces, and the chain runs again only when that changed
//! within the blur's reach of a blurred surface, or when the output size, the
//! scale or the strength changed. A still desktop costs one texture read per
//! repainted pixel and no blur passes. The half-resolution copy of the scene is
//! dropped two seconds after the last redraw; the rest is dropped ten seconds
//! after the output last showed a blurred surface, or when the output goes.
//!
//! Blur is off on software GL (llvmpipe, softpipe, swrast), and a frame-time
//! guard first halves the strength, then turns blur off, when frames with blur
//! work (a chain redraw or a composited backdrop) stay slow. It tries again after a
//! while, and after a config change or a change of outputs. `Core1.BlurActive` tells
//! the shell's GTK clients whether blur is on.
//!
//! Settings come from `config.json`: `shell.blur`, `shell.blurStrength`,
//! `shell.transparency` and per bar `bars[].blur` / `bars[].transparency`
//! (see CONFIG.md).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::surface::{
    WaylandSurfaceRenderElement, WaylandSurfaceTexture,
};
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{
    ffi, GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
    UniformType,
};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet};
use smithay::backend::renderer::{Bind, ContextId, Offscreen, Renderer, Texture};
use smithay::desktop::{layer_map_for_output, PopupManager};
use smithay::output::Output;
use smithay::reexports::wayland_server::backend::ObjectId;
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::utils::{
    Buffer as BufferCoords, Logical, Physical, Rectangle, Scale, Size, Transform,
};
use smithay::wayland::shell::wlr_layer::{KeyboardInteractivity, Layer};

use crate::state::WorkspaceCore;

/// The clear colour under the blurred content, the same as the live frame's.
const CLEAR: [f32; 4] = [0.1, 0.1, 0.1, 1.0];
/// An output that showed no blurred surface for this long loses its textures.
const IDLE_FREE: Duration = Duration::from_secs(10);
/// The half-resolution scene copy is only needed while the blur is redrawn; it
/// goes this long after the last redraw.
const SCENE_FREE: Duration = Duration::from_secs(2);
/// Damage outside the blur's reach is remembered as rectangles until the blur is
/// redrawn; past this many they fold into their bounding box.
const MAX_STALE_RECTS: usize = 32;

// ---------------------------------------------------------------------------
// Settings

/// One bar's overrides from `bars[]`. `None` inherits the `shell` value.
#[derive(Debug, Clone, PartialEq)]
pub struct BarBlur {
    pub blur: Option<bool>,
    pub transparency: Option<f32>,
}

/// What this module reads from `config.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct BlurCfg {
    /// `shell.blur`: the master switch.
    pub enabled: bool,
    /// `shell.blurStrength`, 1..=10.
    pub strength: u8,
    /// `shell.transparency`, 0..=0.8: how see-through shell surfaces are. The
    /// blur mask follows it (see [`mask_ramp`]).
    pub transparency: f32,
    /// `bars[]` overrides by bar id.
    pub bars: HashMap<String, BarBlur>,
}

impl Default for BlurCfg {
    fn default() -> Self {
        Self {
            enabled: true,
            strength: 5,
            transparency: 0.25,
            bars: HashMap::new(),
        }
    }
}

/// A transparency value: a number clamped to 0..=0.8, anything else `None`.
fn transparency_of(v: Option<&serde_json::Value>) -> Option<f32> {
    v.and_then(|t| t.as_f64())
        .filter(|t| t.is_finite())
        .map(|t| t.clamp(0.0, 0.8) as f32)
}

/// Parse the blur settings of a config document. A missing or malformed value
/// falls back to its default; out-of-range numbers are clamped.
pub fn parse_blur_cfg(doc: &serde_json::Value) -> BlurCfg {
    let d = BlurCfg::default();
    let shell = doc.get("shell");
    let enabled = shell
        .and_then(|s| s.get("blur"))
        .and_then(|b| b.as_bool())
        .unwrap_or(d.enabled);
    let strength = shell
        .and_then(|s| s.get("blurStrength"))
        .and_then(|s| s.as_f64())
        .filter(|s| s.is_finite())
        .map(|s| s.round().clamp(1.0, 10.0) as u8)
        .unwrap_or(d.strength);
    let transparency =
        transparency_of(shell.and_then(|s| s.get("transparency"))).unwrap_or(d.transparency);
    let mut bars = HashMap::new();
    if let Some(list) = doc.get("bars").and_then(|b| b.as_array()) {
        // The bar loader keeps the first of two bars with one id; so does this.
        let mut seen = std::collections::HashSet::new();
        for bar in list {
            let Some(id) = bar.get("id").and_then(|i| i.as_str()) else {
                continue;
            };
            if !seen.insert(id) {
                continue;
            }
            let blur = bar.get("blur").and_then(|b| b.as_bool());
            let transparency = transparency_of(bar.get("transparency"));
            if blur.is_some() || transparency.is_some() {
                bars.insert(id.to_string(), BarBlur { blur, transparency });
            }
        }
    }
    BlurCfg {
        enabled,
        strength,
        transparency,
        bars,
    }
}

/// The blur settings, re-read from disk only after [`crate::cfgwatch`] reports a
/// change, like [`crate::scene::windows_config`].
pub fn blur_config() -> Arc<BlurCfg> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<Arc<BlurCfg>>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, |doc| {
        Arc::new(doc.map(parse_blur_cfg).unwrap_or_default())
    })
}

/// `WORKSPACE_BLUR_SOFTWARE=1` allows blur on software GL, for testing in a VM
/// without 3D acceleration. Read once.
fn software_allowed() -> bool {
    use std::sync::OnceLock;
    static ALLOWED: OnceLock<bool> = OnceLock::new();
    *ALLOWED.get_or_init(|| std::env::var("WORKSPACE_BLUR_SOFTWARE").is_ok_and(|v| v.trim() == "1"))
}

// ---------------------------------------------------------------------------
// Strength

/// `shell.blurStrength` (1..=10) as dual Kawase `(iterations, offset)`. Offsets
/// are in texels of each level, so the blur radius is fixed in physical pixels
/// and an output at any scale gets the same blur per physical pixel. The base
/// copy is already at half resolution, so one iteration here blurs about as much
/// as two in KWin's table.
pub fn strength_params(strength: u8) -> (u32, f32) {
    const TABLE: [(u32, f32); 10] = [
        (1, 1.5),
        (1, 2.5),
        (2, 2.0),
        (2, 3.0),
        (2, 4.0),
        (3, 3.0),
        (3, 4.0),
        (3, 5.0),
        (4, 4.0),
        (4, 6.0),
    ];
    TABLE[(strength.clamp(1, 10) - 1) as usize]
}

/// How far, in physical pixels, a change behind a blurred surface can show in
/// its blur: the sum of every pass's tap distance plus one texel of bilinear
/// footprint, in the pixels of the level it reads. An upper bound: the outer taps
/// weigh little, but a smaller reach would leave stale edges.
pub fn reach_px(iterations: u32, offset: f32) -> i32 {
    let o = offset as f64;
    // Level k has texels 2^(k+1) physical pixels wide; level 0 is the half-size copy.
    let texel = |level: u32| f64::from(1u32 << (level + 1).min(30));
    let mut r = texel(0);
    for k in 1..=iterations {
        r += (0.5 * o + 1.0) * texel(k - 1); // down: level k-1 into k
    }
    for k in 1..iterations {
        r += (o + 1.0) * texel(k + 1); // up: level k+1 into k
    }
    r += (o + 1.0) * texel(1); // the composite, from level 1
    r.ceil() as i32
}

/// The strength the frame-time guard leaves: half (rounded up) once it stepped down.
fn guarded_strength(strength: u8, level: GuardLevel) -> u8 {
    match level {
        GuardLevel::Full => strength,
        _ => strength.div_ceil(2).max(1),
    }
}

// ---------------------------------------------------------------------------
// Which surfaces

/// A shell layer surface that gets blur, by namespace: a bar (or overview dash,
/// see `namespaceFor` in workspace-bar's surface.js) with its id, or one of the other
/// surfaces on the list. `None` for everything else. An allowlist, because the
/// shell has layers that must stay sharp behind: the screenshot overlay (its
/// region frame has to show the screen as it is) and the display identify
/// badges. The system prompt is not on it either: it gets blur by surface, not
/// by namespace (see [`modal_mask`]).
#[derive(Debug, PartialEq)]
enum ShellSurface<'a> {
    Bar(&'a str),
    Other,
}

fn shell_surface(namespace: &str) -> Option<ShellSurface<'_>> {
    // As workspace-grid, workspace-launcher, workspace-notifications, workspace-wallpaper's edit mode
    // (edit-mode.js), the bar's tray of parts (workspace-bar/tray.js) and the Magic
    // Cursor sheet (workspace-assistant/sheet.js) set them.
    // A process whose surface is not here must say so to the theme
    // (`unblurred` in theme.js), or its sheets stay see-through and sharp.
    const OTHERS: [&str; 6] = [
        "workspace-grid",
        "workspace-launcher",
        "workspace-notifications",
        "workspace-edit-hud",
        "workspace-bar-tray",
        crate::magic::NAMESPACE,
    ];
    if let Some(id) = crate::reveal::bar_id(namespace) {
        return Some(ShellSurface::Bar(id));
    }
    OTHERS.contains(&namespace).then_some(ShellSurface::Other)
}

/// The most alpha a shell shadow has: the popover shadow peaks at 0.14.
const SHADOW_MAX: f32 = 0.14;

/// The alpha ramp `(from, to)` over which blur fades in under a surface, from
/// how see-through the shell draws its bodies (alpha `1 - transparency`). The
/// top of the ramp is half the body's alpha, which puts the blur edge on the
/// middle of a rounded corner's anti-aliased edge. It never goes below 0.19,
/// so a body at 0.2 alpha (the most see-through setting) still gets blur, and
/// the ramp never starts below 0.15, so shadows at up to [`SHADOW_MAX`] get none.
pub fn mask_ramp(transparency: f32) -> (f32, f32) {
    let to = (0.5 * (1.0 - transparency.clamp(0.0, 0.8))).clamp(0.19, 0.5);
    let from = (0.6 * to).max(SHADOW_MAX + 0.01);
    (from, to)
}

/// The desktop widgets' surfaces (`workspace-widget:<id>`, see workspace-widgets).
pub const WIDGET_NAMESPACE: &str = "workspace-widget:";

/// The mask ramp for a layer surface, or `None` when it gets no blur: not on
/// Top or Overlay (a desktop widget: not on Bottom), not on the list, a bar
/// with `"blur": false`, or a surface whose transparency is 0, which draws an
/// opaque body nothing shows through.
pub fn surface_mask(cfg: &BlurCfg, namespace: &str, layer: Layer) -> Option<(f32, f32)> {
    if layer == Layer::Bottom && namespace.starts_with(WIDGET_NAMESPACE) {
        return (cfg.transparency > 0.0).then(|| mask_ramp(cfg.transparency));
    }
    if !matches!(layer, Layer::Top | Layer::Overlay) {
        return None;
    }
    let transparency = match shell_surface(namespace)? {
        ShellSurface::Bar(id) => {
            let bar = cfg.bars.get(id);
            if bar.and_then(|b| b.blur) == Some(false) {
                return None;
            }
            bar.and_then(|b| b.transparency).unwrap_or(cfg.transparency)
        }
        ShellSurface::Other => cfg.transparency,
    };
    (transparency > 0.0).then(|| mask_ramp(transparency))
}

/// The mask ramp for the live system modal (workspace-prompt), or `None` when the shell
/// is opaque (transparency 0). The modal is picked by its surface, never by its
/// namespace: a client cannot get a full-screen blur by naming a layer like it.
/// Its scrim is translucent over the whole screen, so the blur covers the screen
/// behind the dialog.
pub fn modal_mask(cfg: &BlurCfg) -> Option<(f32, f32)> {
    (cfg.transparency > 0.0).then(|| mask_ramp(cfg.transparency))
}

/// The mask ramp for the popups of a layer surface that gets no blur itself, or
/// `None`. Only workspace-wallpaper's surfaces (`workspace-wallpaper:<connector>`, see
/// wallpaper.js) are on this list, and only on the Background layer: the
/// desktop icons live on them, and their Stack popover is a translucent shell
/// popover. Their other menus draw opaque bodies, so blur behind them never
/// shows. The wallpaper picture itself stays sharp, and every other
/// Background or Bottom surface gets nothing, its popups included.
pub fn popup_mask(cfg: &BlurCfg, namespace: &str, layer: Layer) -> Option<(f32, f32)> {
    if layer != Layer::Background
        || namespace
            .strip_prefix("workspace-wallpaper:")
            .is_none_or(str::is_empty)
    {
        return None;
    }
    (cfg.transparency > 0.0).then(|| mask_ramp(cfg.transparency))
}

/// Whether a `GL_RENDERER` string names a software rasteriser.
pub fn is_software_renderer(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.is_empty()
        || ["llvmpipe", "softpipe", "swrast", "swiftshader", "software"]
            .iter()
            .any(|s| n.contains(s))
}

// ---------------------------------------------------------------------------
// Cache decisions

/// Damage behind the blurred surfaces since the blur was last drawn, that fell
/// outside the reach of every blurred surface at the time. It matters again once
/// a surface moves or opens near it.
#[derive(Debug, Default)]
struct Stale {
    rects: Vec<Rectangle<i32, Physical>>,
}

impl Stale {
    fn add(&mut self, damage: &[Rectangle<i32, Physical>]) {
        self.rects
            .extend(damage.iter().copied().filter(|r| !r.is_empty()));
        if self.rects.len() > MAX_STALE_RECTS {
            let bbox = self.rects.iter().copied().reduce(|a, b| a.merge(b));
            self.rects.clear();
            self.rects.extend(bbox);
        }
    }

    fn hits(&self, area: &[Rectangle<i32, Physical>]) -> bool {
        self.rects
            .iter()
            .any(|r| area.iter().any(|a| a.overlaps(*r)))
    }

    fn clear(&mut self) {
        self.rects.clear();
    }
}

/// What the blurred textures were drawn for: a change of any of these redraws them.
#[derive(Debug, Clone, Copy, PartialEq)]
struct TexKey {
    full: (i32, i32),
    scale: u64,
    iterations: u32,
    offset: u32,
}

/// Whether the blur must be drawn again this frame.
fn must_redraw(
    have: Option<TexKey>,
    want: TexKey,
    stale: &Stale,
    reach: &[Rectangle<i32, Physical>],
) -> bool {
    have != Some(want) || stale.hits(reach)
}

/// Grow `r` by `by` on every side, saturating instead of overflowing.
fn expand(r: Rectangle<i32, Physical>, by: i32) -> Rectangle<i32, Physical> {
    let by2 = by.saturating_mul(2);
    Rectangle::new(
        (r.loc.x.saturating_sub(by), r.loc.y.saturating_sub(by)).into(),
        (r.size.w.saturating_add(by2), r.size.h.saturating_add(by2)).into(),
    )
}

/// `r` at half size. Edges are rounded, not the size, so neighbours stay
/// neighbours without a gap between them. In i64, so a client's absurd
/// geometry cannot overflow.
fn halve(r: Rectangle<i32, Physical>) -> Rectangle<i32, Physical> {
    let h = |v: i64| ((v as f64) * 0.5).round() as i64;
    let (x, y) = (i64::from(r.loc.x), i64::from(r.loc.y));
    let (x0, y0) = (h(x), h(y));
    let (x1, y1) = (h(x + i64::from(r.size.w)), h(y + i64::from(r.size.h)));
    let c = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    Rectangle::new((c(x0), c(y0)).into(), (c(x1 - x0), c(y1 - y0)).into())
}

/// Largest coordinate or size a blurred surface may have. Geometry comes from
/// clients (a popup's window geometry most of all); anything past this is not
/// a real surface on a real screen, and keeping to it leaves room for every
/// sum the blur makes in i32.
const SANE: i32 = 1 << 24;

/// Whether `r` is inside [`SANE`] bounds.
fn sane<K>(r: Rectangle<i32, K>) -> bool {
    [r.loc.x, r.loc.y]
        .iter()
        .all(|v| (-SANE..=SANE).contains(v))
        && [r.size.w, r.size.h].iter().all(|v| (0..=SANE).contains(v))
}

// ---------------------------------------------------------------------------
// Frame-time guard

/// How much blur the frame-time guard allows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardLevel {
    Full,
    /// Half the configured strength.
    Reduced,
    Off,
}

/// The window the guard judges frames over.
const GUARD_WINDOW: Duration = Duration::from_secs(2);
/// The guard steps down when the median frame with blur work took longer.
const GUARD_BUDGET: Duration = Duration::from_millis(14);
/// Fewer frames than this in the window are not enough to judge. Kept low on
/// purpose: a GPU so slow that blur frames come at a few per second must still
/// trip the guard. What makes a judgement sustained is that the frames span
/// most of the window.
const GUARD_MIN_SAMPLES: usize = 3;

/// What blur work a frame did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Work {
    /// It composited backdrops from the cached blur.
    Composite,
    /// It ran the blur chain.
    Redraw,
}

/// One sample's most weight in the "heavy" sustain rule, so a single stall
/// cannot make a window heavy by itself.
const HEAVY_CAP: Duration = Duration::from_millis(500);
/// One sample's most weight in the time-share rule.
const SHARE_CAP: Duration = Duration::from_millis(200);
/// The share of the window frames with blur work may take, all together,
/// before the guard steps down even when each frame alone is under budget.
const SHARE: f32 = 0.8;

/// Watches how long frames with blur work take. It steps blur down one level
/// everywhere, so every screen looks the same, when on any output over
/// [`GUARD_WINDOW`] either
/// - the median of all frames with blur work stays above [`GUARD_BUDGET`],
/// - the median of the frames that ran the chain does (cheap composite-only
///   frames in between cannot hide slow redraws), or
/// - frames with blur work take more than [`SHARE`] of the window together.
///
/// Each step starts a new window. Blur gets another try on a config or output
/// change ([`Guard::reset`]) and some time after a step ([`Guard::retry`]).
#[derive(Debug)]
pub struct Guard {
    level: GuardLevel,
    /// When blur gets another try, once it stepped down.
    retry_at: Option<Instant>,
    /// When it got the last one, until the step that ended it.
    tried_at: Option<Instant>,
    /// How long the next step waits for a try.
    wait: Duration,
    samples: HashMap<String, VecDeque<(Instant, Duration, Work)>>,
    /// Every output's samples together: blur frames spread over several
    /// screens still share one compositor thread.
    global: VecDeque<(Instant, Duration)>,
}

impl Default for Guard {
    fn default() -> Self {
        Self {
            level: GuardLevel::Full,
            retry_at: None,
            tried_at: None,
            wait: RETRY_FIRST,
            samples: HashMap::new(),
            global: VecDeque::new(),
        }
    }
}

/// Whether `samples` (oldest first, all within the window) took more than
/// [`SHARE`] of the window together, each counted up to `cap`, spread over at
/// least half of it.
fn hogs_the_time(
    samples: impl Iterator<Item = (Instant, Duration)> + Clone,
    at: Instant,
    cap: Duration,
) -> bool {
    let count = samples.clone().count();
    let span = samples
        .clone()
        .next()
        .map_or(Duration::ZERO, |(t, _)| at.saturating_duration_since(t));
    let share: Duration = samples.map(|(_, d)| d.min(cap)).sum();
    count >= GUARD_MIN_SAMPLES && span >= GUARD_WINDOW / 2 && share > GUARD_WINDOW.mul_f32(SHARE)
}

/// Whether `samples` (oldest first) are slow and sustained: their median is
/// above budget, and the frames over budget themselves are at least a few
/// spread over half the window, or together took half of it (each counted up
/// to [`HEAVY_CAP`]). Their own spread, so a burst of slow frames does not
/// borrow the span of a later cheap one. Half, not most: frames that each take
/// 400 ms or more come too far apart to span more than that with three.
fn slow_and_sustained(samples: &[(Instant, Duration)]) -> bool {
    let mut times: Vec<Duration> = samples.iter().map(|(_, d)| *d).collect();
    times.sort_unstable();
    if times
        .get(times.len() / 2)
        .is_none_or(|m| *m <= GUARD_BUDGET)
    {
        return false;
    }
    let slow: Vec<(Instant, Duration)> = samples
        .iter()
        .copied()
        .filter(|(_, d)| *d > GUARD_BUDGET)
        .collect();
    let (Some((first, _)), Some((last, _))) = (slow.first(), slow.last()) else {
        return false;
    };
    let span = last.saturating_duration_since(*first);
    let busy: Duration = slow.iter().map(|(_, d)| (*d).min(HEAVY_CAP)).sum();
    let spread = slow.len() >= GUARD_MIN_SAMPLES && span >= GUARD_WINDOW / 2;
    let heavy = slow.len() >= 2 && busy >= GUARD_WINDOW / 2;
    spread || heavy
}

/// A single frame whose blur work took this long steps the guard down at
/// once. Only composing can take this long: [`flip_cost`] counts a flip's
/// latency for less. Frames this slow would also come too far apart to share
/// the guard's window.
const LONE_FRAME_MAX: Duration = Duration::from_secs(1);

/// How long blur waits for another try. The frames may have been slow only because
/// another program kept the card busy. On a card that is too slow for blur each try
/// costs a few slow frames, so the wait doubles while the tries fail.
const RETRY_FIRST: Duration = Duration::from_secs(5 * 60);
const RETRY_LONGEST: Duration = Duration::from_secs(24 * 60 * 60);
/// A try that held for this long did not fail, however long the waits had become. What
/// is slow after that is something new and starts at the first wait.
const RETRY_HELD: Duration = Duration::from_secs(60 * 60);

impl Guard {
    pub fn level(&self) -> GuardLevel {
        self.level
    }

    /// A frame on `output` that did `work` took `took`. Returns the new level
    /// when this frame made the guard step down.
    pub fn record(
        &mut self,
        output: &str,
        at: Instant,
        took: Duration,
        work: Work,
    ) -> Option<GuardLevel> {
        if self.level == GuardLevel::Off {
            return None;
        }
        if took >= LONE_FRAME_MAX {
            return Some(self.step_down(at));
        }
        let window = self.samples.entry(output.to_string()).or_default();
        window.push_back((at, took, work));
        while window
            .front()
            .is_some_and(|(t, _, _)| at.saturating_duration_since(*t) > GUARD_WINDOW)
        {
            window.pop_front();
        }
        let all: Vec<(Instant, Duration)> = window.iter().map(|(t, d, _)| (*t, *d)).collect();
        let redraws: Vec<(Instant, Duration)> = window
            .iter()
            .filter(|(_, _, w)| *w == Work::Redraw)
            .map(|(t, d, _)| (*t, *d))
            .collect();
        let hogging = hogs_the_time(all.iter().copied(), at, SHARE_CAP);
        self.global.push_back((at, took));
        while self
            .global
            .front()
            .is_some_and(|(t, _)| at.saturating_duration_since(*t) > GUARD_WINDOW)
        {
            self.global.pop_front();
        }
        // Across outputs each sample counts up to HEAVY_CAP: frames that rotate
        // over the screens can each be long without any one screen seeing many.
        let hogging_all = hogs_the_time(self.global.iter().copied(), at, HEAVY_CAP);
        if !(slow_and_sustained(&all) || slow_and_sustained(&redraws) || hogging || hogging_all) {
            return None;
        }
        Some(self.step_down(at))
    }

    /// Step down now, whatever the window holds. `None` when blur is off already.
    pub fn force_step(&mut self, at: Instant) -> Option<GuardLevel> {
        (self.level != GuardLevel::Off).then(|| self.step_down(at))
    }

    /// One level down, with a fresh window.
    fn step_down(&mut self, at: Instant) -> GuardLevel {
        // The last try held long enough: it did not fail. Only the first step after it
        // says so, the next one is about half the strength.
        let held = |t| at.saturating_duration_since(t) > self.wait.min(RETRY_HELD);
        if self.tried_at.take().is_some_and(held) {
            self.wait = RETRY_FIRST;
        }
        self.retry_at = Some(at + self.wait);
        self.level = match self.level {
            GuardLevel::Full => GuardLevel::Reduced,
            _ => GuardLevel::Off,
        };
        self.samples.clear();
        self.global.clear();
        self.level
    }

    /// No history, at the same level.
    pub fn clear_samples(&mut self) {
        self.samples.clear();
        self.global.clear();
    }

    /// Back to full blur, with no history.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Full blur again when a stepped-down guard has waited long enough. True when
    /// it had.
    pub fn retry(&mut self, now: Instant) -> bool {
        if self.level == GuardLevel::Full || self.retry_at.is_none_or(|t| now < t) {
            return false;
        }
        self.level = GuardLevel::Full;
        self.tried_at = Some(now);
        self.wait = (self.wait * 2).min(RETRY_LONGEST);
        self.clear_samples();
        true
    }
}

// ---------------------------------------------------------------------------
// Shaders

/// The head of the composite shader, in the form smithay's texture programs want.
macro_rules! frag_head {
    () => {
        r#"
#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
"#
    };
}

/// The vertex shader of the Kawase passes: one quad over the whole target, and
/// texture coordinates that keep row 0 at row 0.
const PASS_VERT: &str = r#"
#version 100
attribute vec2 pos;
varying vec2 v_coords;
void main() {
    v_coords = pos * 0.5 + 0.5;
    gl_Position = vec4(pos, 0.0, 1.0);
}
"#;

/// The head of the Kawase pass fragment shaders.
macro_rules! pass_head {
    () => {
        r#"
#version 100
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif
uniform sampler2D tex;
uniform vec2 halfpixel;
uniform float offset;
varying vec2 v_coords;
"#
    };
}

/// Dual Kawase downsample: the centre and four diagonal taps.
const DOWN_FRAG: &str = concat!(
    pass_head!(),
    r#"
void main() {
    vec2 o = halfpixel * offset;
    vec4 sum = texture2D(tex, v_coords) * 4.0;
    sum += texture2D(tex, v_coords - o);
    sum += texture2D(tex, v_coords + o);
    sum += texture2D(tex, v_coords + vec2(o.x, -o.y));
    sum += texture2D(tex, v_coords - vec2(o.x, -o.y));
    gl_FragColor = sum / 8.0;
}
"#
);

/// Dual Kawase upsample: an 8-tap tent.
const UP_FRAG: &str = concat!(
    pass_head!(),
    r#"
void main() {
    vec2 o = halfpixel * offset;
    vec4 sum = texture2D(tex, v_coords + vec2(-o.x * 2.0, 0.0));
    sum += texture2D(tex, v_coords + vec2(-o.x, o.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(0.0, o.y * 2.0));
    sum += texture2D(tex, v_coords + vec2(o.x, o.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(o.x * 2.0, 0.0));
    sum += texture2D(tex, v_coords + vec2(o.x, -o.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(0.0, -o.y * 2.0));
    sum += texture2D(tex, v_coords + vec2(-o.x, -o.y)) * 2.0;
    gl_FragColor = sum / 12.0;
}
"#
);

/// The composite. `tex` is the client's own buffer, read only for its alpha;
/// `blur` (texture unit 1) is the blurred level 1, grown to full size here with
/// the same tent as the upsample. `blur_rect` maps the drawn rectangle into the
/// blurred texture, `clip` (fractions of the drawn rectangle) keeps a popup's
/// blur inside its window geometry, and `mask` is the alpha ramp blur fades in
/// over. `vflip` is 1 for a y-inverted buffer, whose `v_coords` smithay
/// negates to read it the right way up.
const COMPOSITE_FRAG: &str = concat!(
    frag_head!(),
    r#"
uniform sampler2D blur;
uniform vec4 src_uv;
uniform vec4 blur_rect;
uniform vec4 clip;
uniform vec2 halfpixel;
uniform float offset;
uniform vec2 mask;
uniform float vflip;

void main() {
    vec2 c = vec2(v_coords.x, mix(v_coords.y, -v_coords.y, vflip));
    vec2 p = (c - src_uv.xy) / src_uv.zw;
    if (p.x < clip.x || p.y < clip.y || p.x > clip.z || p.y > clip.w) {
        gl_FragColor = vec4(0.0);
        return;
    }
    float a = texture2D(tex, v_coords).a;
#if defined(NO_ALPHA)
    a = 1.0;
#endif
    float m = smoothstep(mask.x, mask.y, a);
    vec2 uv = blur_rect.xy + p * blur_rect.zw;
    vec2 o = halfpixel * offset;
    vec4 sum = texture2D(blur, uv + vec2(-o.x * 2.0, 0.0));
    sum += texture2D(blur, uv + vec2(-o.x, o.y)) * 2.0;
    sum += texture2D(blur, uv + vec2(0.0, o.y * 2.0));
    sum += texture2D(blur, uv + vec2(o.x, o.y)) * 2.0;
    sum += texture2D(blur, uv + vec2(o.x * 2.0, 0.0));
    sum += texture2D(blur, uv + vec2(o.x, -o.y)) * 2.0;
    sum += texture2D(blur, uv + vec2(0.0, -o.y * 2.0));
    sum += texture2D(blur, uv + vec2(-o.x, -o.y)) * 2.0;
    gl_FragColor = vec4(sum.rgb / 12.0, 1.0) * m * alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        gl_FragColor = vec4(0.0, 0.2, 0.0, 0.2) + gl_FragColor * 0.8;
#endif
}
"#
);

/// A Kawase pass program and its attribute and uniform locations. Compiled
/// with plain GL, because the chain runs as plain GL: a smithay frame ends with
/// a fence or, without `GL_OES_EGL_sync`, a `glFinish` that waits for the GPU.
#[derive(Clone, Copy)]
struct PassProgram {
    program: u32,
    pos: u32,
    tex: i32,
    halfpixel: i32,
    offset: i32,
}

#[derive(Clone, Copy)]
struct PassPrograms {
    down: PassProgram,
    up: PassProgram,
    /// Smithay sets attribute divisors on GLES 3 (instanced draws); the passes
    /// reset theirs.
    divisors: bool,
    /// Whether vertex array objects exist (GLES 3): the passes draw with the
    /// default one and put back whatever was bound.
    vaos: bool,
    /// The passes' quad, in a buffer of its own: GLES 3 refuses client-side
    /// vertex arrays while a vertex array object is bound.
    quad: u32,
}

#[derive(Clone)]
struct Programs {
    passes: PassPrograms,
    composite: GlesTexProgram,
}

/// The compiled Kawase pass shaders, kept on the renderer's EGL context.
/// Compiled separately from the live composite shader so static callers like
/// [`blur_once`] never compile the six unused composite shader variants.
struct BlurPasses(Option<PassPrograms>);

/// The compiled blur shaders, kept on the renderer's EGL context like the corner
/// shader in [`crate::scene`]. `None` when they failed to compile: blur stays off
/// on that GPU.
struct BlurPrograms(Option<Programs>);

/// Compile one shader stage, `None` (logged) when the driver refuses it.
///
/// # Safety
/// The renderer's context must be current.
unsafe fn compile_stage(gl: &ffi::Gles2, kind: u32, src: &str) -> Option<u32> {
    let shader = gl.CreateShader(kind);
    let ptr = src.as_ptr() as *const ffi::types::GLchar;
    let len = src.len() as ffi::types::GLint;
    gl.ShaderSource(shader, 1, &ptr, &len);
    gl.CompileShader(shader);
    let mut ok = 0;
    gl.GetShaderiv(shader, ffi::COMPILE_STATUS, &mut ok);
    if ok == 0 {
        tracing::warn!("blur: a pass shader failed to compile");
        gl.DeleteShader(shader);
        return None;
    }
    Some(shader)
}

/// Link a Kawase pass program.
///
/// # Safety
/// The renderer's context must be current.
unsafe fn compile_pass(gl: &ffi::Gles2, frag: &str) -> Option<PassProgram> {
    let vs = compile_stage(gl, ffi::VERTEX_SHADER, PASS_VERT)?;
    let Some(fs) = compile_stage(gl, ffi::FRAGMENT_SHADER, frag) else {
        gl.DeleteShader(vs);
        return None;
    };
    let program = gl.CreateProgram();
    gl.AttachShader(program, vs);
    gl.AttachShader(program, fs);
    gl.LinkProgram(program);
    gl.DetachShader(program, vs);
    gl.DetachShader(program, fs);
    gl.DeleteShader(vs);
    gl.DeleteShader(fs);
    let mut ok = 0;
    gl.GetProgramiv(program, ffi::LINK_STATUS, &mut ok);
    let pos = gl.GetAttribLocation(program, c"pos".as_ptr());
    if ok == 0 || pos < 0 {
        tracing::warn!("blur: a pass shader failed to link");
        gl.DeleteProgram(program);
        return None;
    }
    Some(PassProgram {
        program,
        pos: pos as u32,
        tex: gl.GetUniformLocation(program, c"tex".as_ptr()),
        halfpixel: gl.GetUniformLocation(program, c"halfpixel".as_ptr()),
        offset: gl.GetUniformLocation(program, c"offset".as_ptr()),
    })
}

fn pass_programs(renderer: &mut GlesRenderer) -> Option<PassPrograms> {
    if let Some(p) = renderer.egl_context().user_data().get::<BlurPasses>() {
        return p.0;
    }
    let passes = renderer
        .with_context(|gl| unsafe {
            let version = gl_string(gl, ffi::VERSION);
            let gles3 = version
                .split_whitespace()
                .nth(2)
                .is_some_and(|v| !v.starts_with('2'));
            let down = compile_pass(gl, DOWN_FRAG)?;
            let up = compile_pass(gl, UP_FRAG)?;
            let mut quad = 0;
            gl.GenBuffers(1, &mut quad);
            let mut bound = 0;
            gl.GetIntegerv(ffi::ARRAY_BUFFER_BINDING, &mut bound);
            gl.BindBuffer(ffi::ARRAY_BUFFER, quad);
            gl.BufferData(
                ffi::ARRAY_BUFFER,
                std::mem::size_of_val(&QUAD) as ffi::types::GLsizeiptr,
                QUAD.as_ptr() as *const _,
                ffi::STATIC_DRAW,
            );
            gl.BindBuffer(ffi::ARRAY_BUFFER, bound as u32);
            let divisors = gles3 && gl.VertexAttribDivisor.is_loaded();
            let vaos = gles3 && gl.BindVertexArray.is_loaded();
            Some(PassPrograms {
                down,
                up,
                divisors,
                vaos,
                quad,
            })
        })
        .ok()
        .flatten();
    if passes.is_none() {
        tracing::warn!("blur: the pass shaders failed to compile; blur stays off on this GPU");
    }
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| BlurPasses(passes));
    passes
}

fn programs(renderer: &mut GlesRenderer) -> Option<Programs> {
    if let Some(p) = renderer.egl_context().user_data().get::<BlurPrograms>() {
        return p.0.clone();
    }
    let passes = pass_programs(renderer);
    let composite = passes.and_then(|_| {
        renderer
            .compile_custom_texture_shader(
                COMPOSITE_FRAG,
                &[
                    UniformName::new("blur", UniformType::_1i),
                    UniformName::new("src_uv", UniformType::_4f),
                    UniformName::new("blur_rect", UniformType::_4f),
                    UniformName::new("clip", UniformType::_4f),
                    UniformName::new("halfpixel", UniformType::_2f),
                    UniformName::new("offset", UniformType::_1f),
                    UniformName::new("mask", UniformType::_2f),
                    UniformName::new("vflip", UniformType::_1f),
                ],
            )
            .map_err(|e| tracing::warn!(error = ?e, "blur: the composite shader failed to compile"))
            .ok()
    });
    let compiled = match (composite, passes) {
        (Some(composite), Some(passes)) => Some(Programs { passes, composite }),
        _ => {
            tracing::warn!("blur: the shaders failed to compile; blur stays off on this GPU");
            None
        }
    };
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| BlurPrograms(compiled.clone()));
    compiled
}

/// A GL string such as `GL_RENDERER`, empty when the driver gives none.
///
/// # Safety
/// The renderer's context must be current.
unsafe fn gl_string(gl: &ffi::Gles2, name: u32) -> String {
    let p = gl.GetString(name);
    if p.is_null() {
        String::new()
    } else {
        std::ffi::CStr::from_ptr(p as *const std::ffi::c_char)
            .to_string_lossy()
            .into_owned()
    }
}

/// Whether the renderer is software GL, read from `GL_RENDERER` once per GPU.
struct GlInfo {
    software: bool,
}

pub(crate) fn renderer_is_software(renderer: &mut GlesRenderer) -> bool {
    if let Some(info) = renderer.egl_context().user_data().get::<GlInfo>() {
        return info.software;
    }
    // SAFETY: with_context makes the context current.
    let name = renderer
        .with_context(|gl| unsafe { gl_string(gl, ffi::RENDERER) })
        .unwrap_or_default();
    let software = is_software_renderer(&name) && !software_allowed();
    if software {
        tracing::info!(renderer = %name, "blur: software GL, blur stays off");
    } else {
        tracing::info!(renderer = %name, "blur: GL renderer can blur");
    }
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| GlInfo { software });
    software
}

// ---------------------------------------------------------------------------
// The blur passes

/// The textures of one output's blur. `levels[0]` is level 1 (a quarter of the
/// output's size), which the composite reads.
struct BlurTextures {
    /// The scene behind the blurred surfaces at half size. Dropped between redraws.
    scene: Option<OwnedTex>,
    levels: Vec<OwnedTex>,
    /// The physical size the textures stand for: twice the half-size copy.
    /// Smithay draws the top of a frame into a texture's first row, so every
    /// level keeps the screen's orientation.
    full: Size<i32, Physical>,
}

/// Set whenever a texture the blur owned is dropped. Smithay deletes a dropped
/// texture only at its renderer's next cleanup; [`clean_dropped`] runs that
/// cleanup once something was dropped, wherever it happened.
static TEXTURES_DROPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A texture the blur owns. Every way it can go (replaced by a resize,
/// expired, swept with its screen, dropped by a failed draw or with blur
/// turned off) marks the renderers for cleanup, so no path has to remember.
pub(crate) struct OwnedTex(pub(crate) GlesTexture);

impl Drop for OwnedTex {
    fn drop(&mut self) {
        TEXTURES_DROPPED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Have the renderers delete what the blur dropped, if it dropped anything
/// since the last time. `current` is the renderer of the frame being drawn.
pub(crate) fn clean_dropped(state: &mut WorkspaceCore, current: Option<&mut GlesRenderer>) {
    if TEXTURES_DROPPED.swap(false, std::sync::atomic::Ordering::Relaxed) {
        clean_renderers(state, current);
    }
}

impl BlurTextures {
    fn bytes(&self) -> usize {
        let area = |t: &OwnedTex| {
            let t = &t.0;
            let s = t.size();
            s.w.max(0) as usize * s.h.max(0) as usize * 4
        };
        self.scene.iter().map(area).sum::<usize>() + self.levels.iter().map(area).sum::<usize>()
    }
}

fn texture(renderer: &mut GlesRenderer, w: i32, h: i32) -> Result<GlesTexture, GlesError> {
    let tex: GlesTexture = renderer.create_buffer(
        Fourcc::Abgr8888,
        Size::<i32, BufferCoords>::from((w.max(1), h.max(1))),
    )?;
    let id = tex.tex_id();
    // A non-power-of-two texture must clamp on GLES2, and the passes must not
    // wrap the far edge in.
    renderer.with_context(|gl| unsafe {
        gl.BindTexture(ffi::TEXTURE_2D, id);
        gl.TexParameteri(
            ffi::TEXTURE_2D,
            ffi::TEXTURE_WRAP_S,
            ffi::CLAMP_TO_EDGE as i32,
        );
        gl.TexParameteri(
            ffi::TEXTURE_2D,
            ffi::TEXTURE_WRAP_T,
            ffi::CLAMP_TO_EDGE as i32,
        );
        gl.BindTexture(ffi::TEXTURE_2D, 0);
    })?;
    Ok(tex)
}

/// A texture of `w`×`h`, reusing `old` when it already has that size.
fn texture_sized(
    renderer: &mut GlesRenderer,
    old: Option<OwnedTex>,
    w: i32,
    h: i32,
) -> Result<OwnedTex, GlesError> {
    match old {
        Some(t) if t.0.size() == Size::from((w.max(1), h.max(1))) => Ok(t),
        _ => texture(renderer, w, h).map(OwnedTex),
    }
}

/// The quad the passes draw, as a triangle strip in clip space.
static QUAD: [f32; 8] = [-1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, 1.0];

/// Run the Kawase chain over `scene` into `levels` as plain GL, in one go:
/// nothing here waits for the GPU, and the composite later in the frame reads
/// level 1 on the same context, which orders it after these passes. Leaves the
/// GL state smithay relies on as it found it (framebuffer 0, no program, unit
/// 0 active with nothing bound, attribute array off, the array buffer and
/// vertex array that were bound). A GL error in the passes fails the chain,
/// which marks the screen as unable to blur.
fn run_chain(
    renderer: &mut GlesRenderer,
    programs: &PassPrograms,
    scene: &GlesTexture,
    levels: &[GlesTexture],
    offset: f32,
) -> Result<(), GlesError> {
    let size = |t: &GlesTexture| {
        let s = t.size();
        (t.tex_id(), s.w.max(1), s.h.max(1))
    };
    let scene = size(scene);
    let levels: Vec<(u32, i32, i32)> = levels.iter().map(size).collect();
    let (down, up, divisors, vaos, quad) = (
        programs.down,
        programs.up,
        programs.divisors,
        programs.vaos,
        programs.quad,
    );
    // SAFETY: with_context makes the context current; every pointer handed to
    // GL outlives the call that reads it.
    let complete = renderer.with_context(|gl| unsafe {
        // Errors from before are not ours: clear them, so the check at the end
        // sees only what the chain did (bounded, in case of a lost context).
        for _ in 0..8 {
            if gl.GetError() == ffi::NO_ERROR {
                break;
            }
        }
        let mut bound_buffer = 0;
        gl.GetIntegerv(ffi::ARRAY_BUFFER_BINDING, &mut bound_buffer);
        let mut bound_vao = 0;
        if vaos {
            gl.GetIntegerv(ffi::VERTEX_ARRAY_BINDING, &mut bound_vao);
            gl.BindVertexArray(0);
        }
        let mut fbo = 0;
        gl.GenFramebuffers(1, &mut fbo);
        gl.BindFramebuffer(ffi::FRAMEBUFFER, fbo);
        gl.Disable(ffi::SCISSOR_TEST);
        gl.Disable(ffi::BLEND);
        gl.BindBuffer(ffi::ARRAY_BUFFER, quad);
        gl.ActiveTexture(ffi::TEXTURE0);
        let draw = |p: PassProgram, src: (u32, i32, i32), dst: (u32, i32, i32)| -> bool {
            gl.FramebufferTexture2D(
                ffi::FRAMEBUFFER,
                ffi::COLOR_ATTACHMENT0,
                ffi::TEXTURE_2D,
                dst.0,
                0,
            );
            if gl.CheckFramebufferStatus(ffi::FRAMEBUFFER) != ffi::FRAMEBUFFER_COMPLETE {
                return false;
            }
            gl.Viewport(0, 0, dst.1, dst.2);
            gl.UseProgram(p.program);
            gl.BindTexture(ffi::TEXTURE_2D, src.0);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as i32);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as i32);
            gl.Uniform1i(p.tex, 0);
            gl.Uniform2f(p.halfpixel, 0.5 / src.1 as f32, 0.5 / src.2 as f32);
            gl.Uniform1f(p.offset, offset);
            gl.EnableVertexAttribArray(p.pos);
            if divisors {
                gl.VertexAttribDivisor(p.pos, 0);
            }
            gl.VertexAttribPointer(p.pos, 2, ffi::FLOAT, ffi::FALSE, 0, std::ptr::null());
            gl.DrawArrays(ffi::TRIANGLE_STRIP, 0, 4);
            gl.DisableVertexAttribArray(p.pos);
            true
        };
        // Down: the scene into level 1, level k into k+1.
        let mut ok = true;
        let mut src = scene;
        for &dst in &levels {
            ok &= draw(down, src, dst);
            src = dst;
        }
        // Up: level k+1 into k, down to level 1. The step to full size is the composite's.
        for k in (1..levels.len()).rev() {
            ok &= draw(up, levels[k], levels[k - 1]);
        }
        gl.UseProgram(0);
        gl.BindTexture(ffi::TEXTURE_2D, 0);
        gl.BindFramebuffer(ffi::FRAMEBUFFER, 0);
        gl.DeleteFramebuffers(1, &fbo);
        gl.BindBuffer(ffi::ARRAY_BUFFER, bound_buffer as u32);
        if vaos {
            gl.BindVertexArray(bound_vao as u32);
        }
        // A draw GL refused leaves an error: the blur did not happen.
        let error = gl.GetError();
        if error != ffi::NO_ERROR {
            tracing::warn!(error, "blur: GL reported an error in the blur passes");
        }
        ok && error == ffi::NO_ERROR
    })?;
    if complete {
        Ok(())
    } else {
        Err(GlesError::FramebufferBindingError)
    }
}

/// Draw `below` at half size and run the Kawase chain over it, into `tex`
/// (reusing its textures when the sizes match).
fn draw_blur<E: RenderElement<GlesRenderer>>(
    renderer: &mut GlesRenderer,
    programs: &PassPrograms,
    below: &[E],
    scale: f64,
    key: TexKey,
    offset: f32,
    tex: Option<BlurTextures>,
) -> Result<BlurTextures, GlesError> {
    let (fw, fh) = key.full;
    let (hw, hh) = (((fw + 1) / 2).max(1), ((fh + 1) / 2).max(1));
    let n = key.iterations.clamp(1, 6);
    let (old_scene, mut old_levels) = match tex {
        Some(t) => (t.scene, t.levels),
        None => (None, Vec::new()),
    };
    old_levels.truncate(n as usize);

    let mut scene = texture_sized(renderer, old_scene, hw, hh)?;
    {
        let halved: Vec<Halved<'_, E>> = below.iter().map(Halved).collect();
        let mut target = renderer.bind(&mut scene.0)?;
        let mut tracker = OutputDamageTracker::new((hw, hh), scale, Transform::Normal);
        tracker
            .render_output(renderer, &mut target, 0, &halved, CLEAR)
            .map_err(|e| match e {
                smithay::backend::renderer::damage::Error::Rendering(e) => e,
                smithay::backend::renderer::damage::Error::OutputNoMode(_) => {
                    GlesError::FramebufferBindingError
                }
            })?;
    }

    let mut levels = Vec::with_capacity(n as usize);
    let mut old = old_levels.into_iter();
    let (mut w, mut h) = (hw, hh);
    for _ in 0..n {
        w = ((w + 1) / 2).max(1);
        h = ((h + 1) / 2).max(1);
        levels.push(texture_sized(renderer, old.next(), w, h)?);
    }
    let level_textures: Vec<GlesTexture> = levels.iter().map(|l| l.0.clone()).collect();
    run_chain(renderer, programs, &scene.0, &level_textures, offset)?;
    Ok(BlurTextures {
        scene: Some(scene),
        levels,
        full: (hw * 2, hh * 2).into(),
    })
}

/// The blur strength the static backdrop gets right now, or `None` while blur
/// is off: `shell.blur` is false, the frame-time guard turned blur off, or this
/// renderer is software GL. Deliberately not `capable`: that flag is what
/// `BlurActive` promises for every shell surface, and it turns false when a
/// screen has more blurred surfaces than its budget takes, while blur still works
/// there. Whether the backdrop's own blur works on a screen is for
/// [`crate::backdrop`] to find out, per screen.
pub fn static_strength(state: &WorkspaceCore, renderer: &mut GlesRenderer) -> Option<u8> {
    let cfg = blur_config();
    let level = state.blur.guard.level();
    if !cfg.enabled || level == GuardLevel::Off || renderer_is_software(renderer) {
        return None;
    }
    Some(guarded_strength(cfg.strength, level))
}

/// One blur of `below` (front to back, physical coordinates at `scale`) for a
/// picture that does not move, like the overview backdrop. Runs the same chain as
/// the live blur, then keeps only the blurred level 1 and drops the half-size copy
/// and the deeper levels. Returns that texture, the full physical size it stands
/// for, and the `(iterations, offset)` the composite step needs.
pub fn blur_once<E: RenderElement<GlesRenderer>>(
    renderer: &mut GlesRenderer,
    below: &[E],
    scale: f64,
    full: (i32, i32),
    strength: u8,
) -> Result<(GlesTexture, Size<i32, Physical>, u32, f32), GlesError> {
    let programs = pass_programs(renderer).ok_or(GlesError::ShaderCompileError)?;
    let (iterations, offset) = strength_params(strength);
    let key = TexKey {
        full,
        scale: scale.to_bits(),
        iterations,
        offset: offset.to_bits(),
    };
    let tex = draw_blur(renderer, &programs, below, scale, key, offset, None)?;
    let full = tex.full;
    let level1 = tex
        .levels
        .first()
        .map(|t| t.0.clone())
        .ok_or(GlesError::FramebufferBindingError)?;
    drop(tex);
    // Delete the temporary half-size scene and deeper mip levels immediately.
    let _ = renderer.cleanup_texture_cache();
    Ok((level1, full, iterations, offset))
}

/// An element drawn at half size around the origin, by reference: how the
/// scene behind the blurred surfaces goes into the half-size copy without
/// building it twice. Its opaque regions are halved and rounded inward (see
/// [`halve_opaque`]), so what is fully covered is still skipped there.
struct Halved<'a, E>(&'a E);

impl<E: Element> Element for Halved<'_, E> {
    fn id(&self) -> &Id {
        self.0.id()
    }

    fn current_commit(&self) -> CommitCounter {
        self.0.current_commit()
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.0.src()
    }

    fn transform(&self) -> Transform {
        self.0.transform()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        halve(self.0.geometry(scale))
    }

    fn opaque_regions(
        &self,
        scale: Scale<f64>,
    ) -> smithay::backend::renderer::utils::OpaqueRegions<i32, Physical> {
        let regions: Vec<Rectangle<i32, Physical>> =
            self.0.opaque_regions(scale).iter().copied().collect();
        smithay::backend::renderer::utils::OpaqueRegions::from_slice(&halve_opaque(
            self.0.geometry(scale),
            &regions,
        ))
    }

    fn alpha(&self) -> f32 {
        self.0.alpha()
    }

    fn kind(&self) -> Kind {
        self.0.kind()
    }
}

/// An element's opaque regions (relative to `geo`) at half size, relative to
/// [`halve`]`(geo)`, rounded inward: each halved region stays inside what the
/// halved element draws, so the offscreen pass can skip what is under it
/// without leaving a pixel undrawn.
fn halve_opaque(
    geo: Rectangle<i32, Physical>,
    regions: &[Rectangle<i32, Physical>],
) -> Vec<Rectangle<i32, Physical>> {
    let half = halve(geo);
    let (gx, gy) = (i64::from(geo.loc.x), i64::from(geo.loc.y));
    let (hx, hy) = (i64::from(half.loc.x), i64::from(half.loc.y));
    let c = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    regions
        .iter()
        .filter_map(|r| {
            let (x0, y0) = (gx + i64::from(r.loc.x), gy + i64::from(r.loc.y));
            let (x1, y1) = (x0 + i64::from(r.size.w), y0 + i64::from(r.size.h));
            let (x0, y0) = (
                x0.div_euclid(2) + i64::from(x0.rem_euclid(2) != 0),
                y0.div_euclid(2) + i64::from(y0.rem_euclid(2) != 0),
            );
            let (x1, y1) = (x1.div_euclid(2), y1.div_euclid(2));
            (x1 > x0 && y1 > y0).then(|| {
                Rectangle::new(
                    (c(x0 - hx), c(y0 - hy)).into(),
                    (c(x1 - x0), c(y1 - y0)).into(),
                )
            })
        })
        .collect()
}

impl<R: Renderer, E: RenderElement<R>> RenderElement<R> for Halved<'_, E> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        self.0.draw(frame, src, dst, damage, &[])
    }
}

// ---------------------------------------------------------------------------
// The composite element

/// The blurred backdrop of one surface, drawn right behind it. It reads the
/// surface's own buffer for the mask, so blur shows only where the surface
/// draws its body.
pub struct BlurElement {
    id: Id,
    commit: CommitCounter,
    geo: Rectangle<i32, Physical>,
    mask: GlesTexture,
    src: Rectangle<f64, BufferCoords>,
    alpha: f32,
    blur: GlesTexture,
    program: GlesTexProgram,
    blur_rect: [f32; 4],
    clip: [f32; 4],
    halfpixel: [f32; 2],
    offset: f32,
    mask_range: [f32; 2],
    /// The mask buffer is y-inverted (see the composite shader's `vflip`).
    y_inverted: bool,
    /// See [`Slot::partial`].
    partial: Option<(CommitCounter, Vec<Rectangle<i32, Physical>>)>,
}

impl Element for BlurElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.src
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geo
    }

    fn damage_since(
        &self,
        _scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        match &self.partial {
            _ if commit == Some(self.commit) => DamageSet::default(),
            Some((before, damage)) if commit == Some(*before) => DamageSet::from_slice(damage),
            _ => DamageSet::from_slice(&[Rectangle::from_size(self.geo.size)]),
        }
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for BlurElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let ts = self.mask.size();
        let (tw, th) = (ts.w.max(1) as f32, ts.h.max(1) as f32);
        let src_uv = (
            src.loc.x as f32 / tw,
            src.loc.y as f32 / th,
            (src.size.w as f32 / tw).max(1e-6),
            (src.size.h as f32 / th).max(1e-6),
        );
        let blur = self.blur.tex_id();
        frame.with_context(|gl| unsafe {
            gl.ActiveTexture(ffi::TEXTURE1);
            gl.BindTexture(ffi::TEXTURE_2D, blur);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MIN_FILTER, ffi::LINEAR as i32);
            gl.TexParameteri(ffi::TEXTURE_2D, ffi::TEXTURE_MAG_FILTER, ffi::LINEAR as i32);
            gl.ActiveTexture(ffi::TEXTURE0);
        })?;
        let [bx, by, bw, bh] = self.blur_rect;
        let [cx, cy, cz, cw] = self.clip;
        let drawn = frame.render_texture_from_to(
            &self.mask,
            src,
            dst,
            damage,
            &[],
            Transform::Normal,
            self.alpha,
            Some(&self.program),
            &[
                Uniform::new("blur", 1i32),
                Uniform::new("src_uv", src_uv),
                Uniform::new("blur_rect", (bx, by, bw, bh)),
                Uniform::new("clip", (cx, cy, cz, cw)),
                Uniform::new("halfpixel", (self.halfpixel[0], self.halfpixel[1])),
                Uniform::new("offset", self.offset),
                Uniform::new("mask", (self.mask_range[0], self.mask_range[1])),
                Uniform::new("vflip", if self.y_inverted { 1.0f32 } else { 0.0 }),
            ],
        );
        frame.with_context(|gl| unsafe {
            gl.ActiveTexture(ffi::TEXTURE1);
            gl.BindTexture(ffi::TEXTURE_2D, 0);
            gl.ActiveTexture(ffi::TEXTURE0);
        })?;
        drawn
    }
}

// ---------------------------------------------------------------------------
// State

/// A blurred surface's element identity across frames, so the damage tracker
/// repaints its backdrop only when something it shows changed.
struct Slot {
    id: Id,
    commit: CommitCounter,
    sig: Sig,
    /// What changed with the last commit step, as `(commit before it, damage)`,
    /// so the output's tracker repaints only that. `None` means all of it.
    partial: Option<(CommitCounter, Vec<Rectangle<i32, Physical>>)>,
}

/// Everything a backdrop's pixels depend on: the surface buffer's commit, the
/// blur generation, where it is drawn, its clip, its mask ramp and alpha.
type Sig = (CommitCounter, u64, [i32; 4], [u32; 4], [u32; 2], u32);

/// One output's blur.
struct OutputBlur {
    context: ContextId<GlesTexture>,
    /// Watches the scene behind the blurred surfaces (for damage only, it draws nothing).
    tracker: OutputDamageTracker,
    tracker_for: ((i32, i32), u64),
    key: Option<TexKey>,
    tex: Option<BlurTextures>,
    stale: Stale,
    generation: u64,
    /// When the screen last showed a blurred surface.
    last_used: Instant,
    /// Whether its last live frame showed one. A screen that still does keeps
    /// its blur however long the desktop sits still.
    in_use: bool,
    last_redraw: Instant,
    /// Set when drawing the blur failed: no more tries until the textures' key changes.
    failed: Option<TexKey>,
    /// [`behind_sig`] of the scene the textures stand for, as of the last live
    /// frame. A capture whose scene differs draws its own blur.
    behind: u64,
}

impl OutputBlur {
    fn new(context: ContextId<GlesTexture>, full: (i32, i32), scale: f64, now: Instant) -> Self {
        Self {
            context,
            tracker: OutputDamageTracker::new(full, scale, Transform::Normal),
            tracker_for: (full, scale.to_bits()),
            key: None,
            tex: None,
            stale: Stale::default(),
            generation: 0,
            last_used: now,
            in_use: true,
            last_redraw: now,
            failed: None,
            behind: 0,
        }
    }
}

impl OutputBlur {
    /// Whether the textures stay at `now`: the screen shows a blurred surface,
    /// or did so less than [`IDLE_FREE`] ago.
    fn kept(&self, now: Instant) -> bool {
        self.in_use || now.saturating_duration_since(self.last_used) < IDLE_FREE
    }
}

/// Whether two rectangles overlap, in i64 so client geometry cannot overflow.
fn overlaps64(a: Rectangle<i32, Physical>, b: Rectangle<i32, Physical>) -> bool {
    let span = |loc: i32, len: i32| (i64::from(loc), i64::from(loc) + i64::from(len));
    let (ax0, ax1) = span(a.loc.x, a.size.w);
    let (ay0, ay1) = span(a.loc.y, a.size.h);
    let (bx0, bx1) = span(b.loc.x, b.size.w);
    let (by0, by1) = span(b.loc.y, b.size.h);
    ax0 < bx1 && bx0 < ax1 && ay0 < by1 && by0 < ay1
}

/// A fingerprint of what is drawn behind the blurred surfaces within the blur's
/// reach: every element's id, commit, place and alpha there. Linear in the elements:
/// each one is checked against at most [`MAX_TARGETS`] reach rectangles. Equal fingerprints mean
/// the cached blur still shows this scene.
fn behind_sig<E: Element>(below: &[E], reach: &[Rectangle<i32, Physical>], scale: f64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for e in below {
        let g = e.geometry(Scale::from(scale));
        if !reach.iter().any(|r| overlaps64(*r, g)) {
            continue;
        }
        e.id().hash(&mut h);
        e.current_commit()
            .distance(Some(CommitCounter::default()))
            .hash(&mut h);
        [g.loc.x, g.loc.y, g.size.w, g.size.h].hash(&mut h);
        // The alpha it is drawn with (the overview fades things), to 1/1024.
        ((e.alpha().clamp(0.0, 1.0) * 1024.0).round() as u16).hash(&mut h);
    }
    h.finish()
}

/// One output in [`Screens`]: key, size, scale, rotation, place in the layout,
/// refresh rate.
type ScreenOutput = (String, (i32, i32), u64, Transform, (i32, i32), i32);

/// The screen setup, to notice a change of it: each output's name, size, scale
/// and rotation, which outputs mirror which, and which one is primary (bars
/// placed on the primary screen move with it).
#[derive(Debug, Default, Clone, PartialEq)]
struct Screens {
    outputs: Vec<ScreenOutput>,
    mirrors: Vec<(String, String)>,
    primary: Option<String>,
}

/// Whether the screens changed since `seen`. Nothing seen yet is no change.
fn screens_changed(seen: Option<&Screens>, now: &Screens) -> bool {
    seen.is_some_and(|seen| seen != now)
}

/// The screens as they are now: each output by its blur key (connector name
/// and identity, see [`output_key`]) with size, scale, rotation, place and
/// refresh rate, the mirrors, and the primary.
fn screens_now(state: &WorkspaceCore) -> Screens {
    let mut mirrors: Vec<(String, String)> = state
        .displays
        .mirrors
        .iter()
        .map(|(m, src)| (m.clone(), src.clone()))
        .collect();
    mirrors.sort();
    Screens {
        outputs: state
            .space
            .outputs()
            .map(|o| {
                let at = state
                    .space
                    .output_geometry(o)
                    .map_or((0, 0), |g| (g.loc.x, g.loc.y));
                let refresh = o.current_mode().map_or(0, |m| m.refresh);
                (
                    output_key(o),
                    output_full(o).unwrap_or_default(),
                    o.current_scale().fractional_scale().to_bits(),
                    o.current_transform(),
                    at,
                    refresh,
                )
            })
            .collect(),
        mirrors,
        primary: state.primary_output().map(|o| o.name()),
    }
}

/// Take note of the screens; true when they changed since the last look.
fn note_screens(state: &mut WorkspaceCore) -> bool {
    let now = screens_now(state);
    let changed = screens_changed(state.blur.outputs_seen.as_ref(), &now);
    state.blur.outputs_seen = Some(now);
    changed
}

/// A config save or a change of screens: a stepped-down guard and a failed
/// blur draw get another try. A self-paced screen that went away is forgotten
/// first, so it no longer holds the retry back.
fn retry_after_change(state: &mut WorkspaceCore) {
    let present: Vec<String> = state.space.outputs().map(output_key).collect();
    state.blur.degraded.retain(|k, _| present.contains(k));
    if state.blur.guard.level() != GuardLevel::Full && state.blur.may_retry() {
        tracing::info!("blur: config or screens changed; trying full blur again");
        state.blur.guard.reset();
        // A settled overview drew this frame with blur still off (its backdrop
        // flat): bring the frame that blurs it.
        state.queue_redraw();
    } else if state.blur.guard.level() == GuardLevel::Full {
        // Frames from before the change say nothing about the new setup.
        state.blur.guard.clear_samples();
    }
    for o in state.blur.outputs.values_mut() {
        o.failed = None;
    }
    state.blur.drop_pending_work();
}

/// Everything the blur keeps between frames.
#[derive(Default)]
pub struct BlurState {
    outputs: HashMap<String, OutputBlur>,
    slots: HashMap<(String, ObjectId), Slot>,
    guard: Guard,
    /// Per screen, whether its last live frame could blur: a renderer that is
    /// not software GL, shaders that compiled, and no failed blur draw since
    /// its key last changed. See [`blur_active`].
    capable: HashMap<String, Option<bool>>,
    /// The `BlurActive` value last published on the bus (false at start, like
    /// the bus).
    published: bool,
    cfg_seen: Option<Arc<BlurCfg>>,
    /// The [`crate::cfgwatch::generation`] at the last live frame.
    cfg_gen_seen: Option<u64>,
    /// Screens that went to self-paced frames while drawing blur, with when
    /// (see [`BlurState::flips_lost`]).
    degraded: HashMap<String, Instant>,
    /// Captures whose pixels were not read back, waiting for their render's
    /// sync point: the guard key, when they started, their work, the sync point.
    capture_fences: VecDeque<(
        String,
        Instant,
        Work,
        smithay::backend::renderer::sync::SyncPoint,
    )>,
    /// Whether the timer that checks them runs.
    fence_check_armed: bool,
    /// The blur figures (`blur_kib`, `blur_redraws`, and the overview's
    /// `backdrop_blurs`, which a re-blur can change alone) in the last GetStats
    /// snapshot the blur published, and whether a timer will publish newer
    /// ones (see [`sync_blur_stats`]).
    stats_published: Option<(u64, u64, u64)>,
    stats_timer_armed: bool,
    /// The sync point after a capture's throwaway blur chain (see
    /// [`take_capture_chain_sync`]).
    capture_chain_sync: Option<smithay::backend::renderer::sync::SyncPoint>,
    /// The sync point after this frame's blur chain, with its output's key,
    /// for a frame that ends up with nothing to flip (see [`skipped_frame`]).
    chain_sync: Option<(String, smithay::backend::renderer::sync::SyncPoint)>,
    /// The armed expiry timer: its deadline and its event-loop source (see
    /// [`arm_expiry`]).
    expiry_armed: Option<(Instant, smithay::reexports::calloop::RegistrationToken)>,
    outputs_seen: Option<Screens>,
    generation: u64,
}

impl BlurState {
    /// GPU memory the blur holds right now, in bytes.
    pub fn texture_bytes(&self) -> usize {
        self.outputs
            .values()
            .filter_map(|o| o.tex.as_ref())
            .map(BlurTextures::bytes)
            .sum()
    }

    /// See [`note_frame`]. Returns true when the guard stepped down, so the
    /// caller paints again at the new level.
    pub fn note_frame(&mut self, output: &str, took: Duration, work: Option<Work>) -> bool {
        let Some(work) = work else { return false };
        let before = self.guard.level();
        self.still_degraded(output, Instant::now());
        if self.guard.level() != before {
            return true;
        }
        match self.guard.record(output, Instant::now(), took, work) {
            None => false,
            Some(level) => {
                if level == GuardLevel::Reduced {
                    tracing::warn!(
                        output,
                        "blur: frames with blur stay above {} ms; halving the blur strength",
                        GUARD_BUDGET.as_millis()
                    );
                } else {
                    tracing::warn!(
                        output,
                        "blur: frames still too slow at half strength; blur is off for now"
                    );
                }
                true
            }
        }
    }

    /// Blur work from before another try still waiting for its sync point would
    /// land on the freshly retried guard: drop it with the rest of the history.
    fn drop_pending_work(&mut self) {
        self.capture_fences.clear();
        self.chain_sync = None;
    }

    /// Drop every sync point blur holds. A GPU rebuild calls this: each one
    /// keeps the lost context's EGL display alive, and with it the client
    /// buffers that display imported.
    pub fn drop_gpu_fences(&mut self) {
        self.drop_pending_work();
        self.capture_chain_sync = None;
    }

    /// `output`'s flips stopped arriving while it drew blur (see
    /// [`lost_flips_mean_slow_blur`]): hold blur down, and step the guard
    /// down when `step` (not when the same lost flip's sample already did).
    pub fn flips_lost(&mut self, output: &str, step: bool) {
        self.flips_lost_at(output, Instant::now(), step);
    }

    fn flips_lost_at(&mut self, output: &str, now: Instant, step: bool) {
        self.degraded.insert(output.to_string(), now);
        if !step {
            return;
        }
        if let Some(level) = self.guard.force_step(now) {
            tracing::warn!(
                output,
                ?level,
                "blur: flips stopped arriving while drawing blur; turning blur down"
            );
        }
    }

    /// `output`'s flip events came back: blur may get another try again.
    pub fn flips_resumed(&mut self, output: &str) {
        self.degraded.remove(output);
    }

    /// Whether a stepped-down guard may get another try: not
    /// while a screen that lost its flips to blur still self-paces, since its
    /// frames time only the CPU and would not show the overload again.
    fn may_retry(&self) -> bool {
        self.degraded.is_empty()
    }

    /// Full blur again when the guard has waited long enough. True when it had.
    fn retry(&mut self, now: Instant) -> bool {
        self.may_retry() && self.guard.retry(now)
    }

    /// Blur work on a screen that lost its flips to blur, a whole guard window
    /// after that: the GPU is still overloaded as far as anyone can tell, so
    /// blur goes off.
    fn still_degraded(&mut self, output: &str, now: Instant) {
        if self
            .degraded
            .get(output)
            .is_some_and(|since| now.saturating_duration_since(*since) >= GUARD_WINDOW)
            && self.guard.level() != GuardLevel::Off
        {
            self.guard.force_step(now);
            if self.guard.level() != GuardLevel::Off {
                self.guard.force_step(now);
            }
            tracing::warn!(
                output,
                "blur: still self-paced while drawing blur; blur is off until flips return"
            );
        }
    }

    /// The next moment a held texture expires: a scene copy and scratch mip
    /// levels [`SCENE_FREE`] after their last redraw, or a screen's textures
    /// [`IDLE_FREE`] after it last showed a blurred surface.
    fn next_expiry(&self) -> Option<Instant> {
        self.outputs
            .values()
            .flat_map(|o| {
                let scratch = o
                    .tex
                    .as_ref()
                    .filter(|t| t.scene.is_some() || t.levels.len() > 1)
                    .map(|_| o.last_redraw + SCENE_FREE);
                [scratch, (!o.in_use).then_some(o.last_used + IDLE_FREE)]
            })
            .flatten()
            .min()
    }

    /// Drop what expired by `now`. True when anything went.
    fn expire(&mut self, now: Instant) -> bool {
        let before = self.texture_bytes();
        self.outputs.retain(|_, o| o.kept(now));
        for o in self.outputs.values_mut() {
            if now.saturating_duration_since(o.last_redraw) >= SCENE_FREE {
                if let Some(t) = o.tex.as_mut() {
                    t.scene = None;
                    // Only `levels[0]` is read when compositing a blurred
                    // surface; `levels[1..]` are scratch mips used only during
                    // `run_chain` and reallocated on demand when blur redraws.
                    t.levels.truncate(1);
                }
            }
        }
        let outputs = &self.outputs;
        self.slots.retain(|(name, _), _| outputs.contains_key(name));
        self.texture_bytes() != before
    }

    /// Drop what outputs that are gone, or idle, hold.
    /// True when it dropped textures, which the renderers then have to delete.
    fn sweep(&mut self, now: Instant, alive: &[String]) -> bool {
        let before = self.texture_bytes();
        self.outputs
            .retain(|name, o| alive.iter().any(|a| a == screen_of(name)) && o.kept(now));
        let outputs = &self.outputs;
        self.slots.retain(|(name, _), _| outputs.contains_key(name));
        self.capable.retain(|name, _| alive.contains(name));
        self.degraded.retain(|name, _| alive.contains(name));
        // Blur work of a screen that went away (a live frame's or a capture's)
        // waits for nothing that matters, and its cap would land on the screens
        // that are left; the others' stays until the fence check records it.
        self.capture_fences.retain(|(k, _, _, _)| {
            let screen = k.strip_prefix("capture:").unwrap_or(k);
            alive.iter().any(|a| a == screen)
        });
        self.texture_bytes() != before
    }
}

/// What `BlurActive` says. Per screen, `Some(true)` means its last live frame
/// drew a blurred backdrop, `Some(false)` that it cannot blur (software GL,
/// failed shaders, a failed blur draw, or shell surfaces whose buffers cannot
/// be masked), and `None` that it shows no shell surface that wants blur. It
/// is true when blur is on, the guard has not turned it off, some screen drew
/// a backdrop and no screen cannot: a translucent shell surface on a screen
/// without blur would be hard to read. Each entry changes only when a screen's
/// blur starts, fails or recovers, so the property does not flip per frame.
fn blur_active(enabled: bool, level: GuardLevel, capable: &HashMap<String, Option<bool>>) -> bool {
    enabled
        && level != GuardLevel::Off
        && capable.values().any(|c| *c == Some(true))
        && !capable.values().any(|c| *c == Some(false))
}

/// What each screen says about blur, for `BlurActive`: the shell surfaces' say
/// (`capable`), plus the overview backdrop's. A screen whose backdrop blurred
/// can blur, also with no blurred shell surface on it; a screen found unable
/// keeps its `false`.
fn capability(state: &WorkspaceCore) -> HashMap<String, Option<bool>> {
    let mut view = state.blur.capable.clone();
    for name in state.backdrop.blurred_outputs() {
        let entry = view.entry(name.to_string()).or_insert(None);
        if entry.is_none() {
            *entry = Some(true);
        }
    }
    view
}

/// Log a reason a surface got no blur, once per reason for the session.
fn log_skip_once(reason: &'static str) {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&reason) {
        seen.push(reason);
        tracing::info!(reason, "blur: a shell surface gets no blur");
    }
}

/// Which frame [`apply`] runs for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    /// The output's own frame: keeps the cache up to date.
    Live,
    /// A screenshot or screencopy: uses the live cache when it fits, else draws a
    /// throwaway blur, and changes nothing the live frames rely on.
    Capture,
}

/// A unique id the blur gives each output, kept on the output.
struct BlurOutputId(u64);

/// The key the blur keeps an output's state under: its connector name and an
/// id of its own, since connector names are unique only per GPU.
pub fn output_key(output: &Output) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    output
        .user_data()
        .insert_if_missing(|| BlurOutputId(NEXT.fetch_add(1, Ordering::Relaxed)));
    let id = output.user_data().get::<BlurOutputId>().map_or(0, |i| i.0);
    format!("{}/{}", output.name(), id)
}

/// Physical size of `output` in the orientation the scene is composed in.
fn output_full(output: &Output) -> Option<(i32, i32)> {
    let mode = output.current_mode()?;
    let s = output.current_transform().transform_size(mode.size);
    (s.w > 0 && s.h > 0).then_some((s.w, s.h))
}

/// Publish `BlurActive` when it changed.
fn publish(state: &mut WorkspaceCore, active: bool) {
    if state.blur.published == active {
        return;
    }
    state.blur.published = active;
    tracing::info!(active, "blur: BlurActive changed");
    state.shared.set_blur_active(active);
    if let Some(tx) = state.bus_signal_tx.as_ref() {
        let _ = tx.send(crate::bus::BusSignal::BlurActiveChanged);
    }
}

/// A surface the blur goes behind.
struct Target {
    surface: WlSurface,
    /// A popup's window geometry, relative to its surface: GTK draws its shadow
    /// outside of it.
    clip: Option<Rectangle<i32, Logical>>,
    /// The only part of a large, mostly clear surface that needs blur. The
    /// rest costs nothing then: no blur passes, no pixels drawn.
    part: Option<Rectangle<i32, Logical>>,
    mask: (f32, f32),
    /// A desktop widget. There can be many, so the shell's own surfaces come
    /// first, and a widget left without blur does not turn BlurActive off.
    widget: bool,
}

/// How a layer surface takes part in the blur: behind itself and its popups
/// ([`surface_mask`]), or behind its popups only ([`popup_mask`]). `None` for
/// no blur at all.
fn layer_blur(cfg: &BlurCfg, namespace: &str, layer: Layer) -> Option<((f32, f32), bool)> {
    surface_mask(cfg, namespace, layer)
        .map(|m| (m, true))
        .or_else(|| popup_mask(cfg, namespace, layer).map(|m| (m, false)))
}

/// The surfaces that want blur on `view`, at most [`MAX_TARGETS`]: the layer
/// surfaces first, front-most first, so a client's popups or rear surfaces
/// cannot crowd out what is on top, then their popups. Both walks stop one past the cap; the flag says whether anything
/// was left out.
fn targets(state: &WorkspaceCore, view: &Output, cfg: &BlurCfg) -> (Vec<Target>, bool) {
    // In the overview the app grid sits over the blurred backdrop the overview
    // draws itself (crate::backdrop), and is see-through over the workspace row
    // the compositor draws there. Blurring behind it again would only redo the
    // backdrop, and the live windows in the row would rerun the chain on every
    // frame they change. The wallpaper's popups go too: the overview draws the
    // wallpaper scaled into the workspace row, not where a backdrop would sit.
    let overview = state.overview_render_active();
    type Part = Option<Rectangle<i32, Logical>>;
    // Surface, mask ramp, blurred itself (not only its popups), part, desktop widget.
    type Entry = (WlSurface, (f32, f32), bool, Part, bool);
    let mut layers: Vec<Entry> = {
        let map = layer_map_for_output(view);
        // `layers()` runs back to front: reversed, the cap keeps the front-most.
        map.layers()
            .rev()
            .filter(|l| !(overview && l.namespace() == crate::overview::GRID_NAMESPACE))
            .filter(|l| !state.reveal.hidden(l))
            // The Magic Cursor panel is the sheet surface that takes the keyboard.
            // The surfaces that only draw the selection get no blur.
            .filter(|l| {
                l.namespace() != crate::magic::NAMESPACE
                    || (state.magic_panel(view).is_some()
                        && crate::handlers::layer_keyboard_interactivity(l)
                            != KeyboardInteractivity::None)
            })
            .filter_map(|l| {
                let (mask, own) = if crate::overview::is_live_modal(state, l.wl_surface()) {
                    (modal_mask(cfg)?, true)
                } else {
                    layer_blur(cfg, l.namespace(), l.layer())?
                };
                let part = (l.namespace() == crate::magic::NAMESPACE)
                    .then(|| state.magic_panel(view))
                    .flatten();
                // The overview draws the desktop, widgets too, scaled into the
                // workspace row, where no backdrop would line up.
                let widget = own && l.layer() == Layer::Bottom;
                ((own && !widget) || !overview)
                    .then(|| (l.wl_surface().clone(), mask, own, part, widget))
            })
            .filter(|(s, ..)| s.is_alive())
            .take(MAX_TARGETS + 1)
            .collect()
    };
    let mut capped = layers.get(MAX_TARGETS).is_some_and(|l| !l.4);
    layers.truncate(MAX_TARGETS);
    let mut out: Vec<Target> = layers
        .iter()
        .filter(|(_, _, own, _, widget)| *own && !*widget)
        .map(|(surface, mask, _, part, _)| Target {
            surface: surface.clone(),
            clip: None,
            part: *part,
            mask: *mask,
            widget: false,
        })
        .collect();
    for (surface, mask, ..) in &layers {
        let room = MAX_TARGETS.saturating_sub(out.len());
        let mut popups: Vec<Target> = PopupManager::popups_for_surface(surface)
            .take(room + 1)
            .map(|(popup, _)| Target {
                surface: popup.wl_surface().clone(),
                clip: Some(popup.geometry()),
                part: None,
                mask: *mask,
                widget: false,
            })
            .collect();
        if popups.len() > room {
            capped = true;
            popups.truncate(room);
        }
        out.extend(popups);
    }
    let room = MAX_TARGETS.saturating_sub(out.len());
    out.extend(layers.iter().filter(|(.., widget)| *widget).take(room).map(
        |(surface, mask, ..)| Target {
            surface: surface.clone(),
            clip: None,
            part: None,
            mask: *mask,
            widget: true,
        },
    ));
    if capped {
        log_skip_once("more blurred surfaces than one screen takes");
    }
    (out, capped)
}

/// What a frame with blur work cost, for the guard, from its flip: the
/// time from its start until its flip completed (`latency`), less one refresh
/// interval, or the CPU time spent composing it when that is more. A frame
/// started just after a vblank whose GPU work fits the refresh flips one
/// interval later and costs about nothing here; one that misses the vblank costs
/// a whole interval more. So with fenced page flips this sees GPU time that the
/// CPU never waits for. `refresh_mhz` as in `wl_output` (60000 for 60 Hz).
/// The latency counts up to [`FLIP_SAMPLE_MAX`]: a long one may be a slow GPU
/// as well as a stall (a lost event; the paths that complete a flip without a
/// real one give no sample at all), and the guard's sustain rule and median
/// keep a one-off stall from tripping it.
pub fn flip_cost(latency: Duration, composed: Duration, refresh_mhz: i32) -> Duration {
    let interval = Duration::from_micros(
        1_000_000_000 / u64::from(refresh_mhz.clamp(1_000, 1_000_000).unsigned_abs()),
    );
    latency
        .min(FLIP_SAMPLE_MAX)
        .saturating_sub(interval)
        .max(composed)
}

/// The guard sample for a flip that completed at `now`, from what the frame
/// stored when it was queued (when it started, how long composing took, and
/// its blur work). Used for real flip events and for flips the lost-vblank
/// watchdog gives up on: a GPU-bound blur frame that takes longer than the
/// watchdog still counts, with the time so far (capped by [`flip_cost`]).
pub fn flip_sample(
    flip: Option<(Instant, Duration, Work)>,
    now: Instant,
    refresh_mhz: i32,
) -> Option<(Duration, Work)> {
    let (started, composed, work) = flip?;
    Some((
        flip_cost(
            now.saturating_duration_since(started),
            composed,
            refresh_mhz,
        ),
        work,
    ))
}

/// Whether a screen that just went to self-paced frames (its flip events stopped
/// arriving) may have done so because of blur: on a real GPU, any of the
/// `streak` lost flips carried blur work. That is taken as overload until the
/// flip events come back: a client could keep the last lost flip blur-free on
/// purpose. After this the DRM backend can only time the CPU side of a frame,
/// so it is the guard's last chance to see a GPU that blur overloads. A
/// virtual GPU loses its flip events by design and says nothing about blur.
pub fn lost_flips_mean_slow_blur(blur_lost: u32, streak: u32, virtual_gpu: bool) -> bool {
    !virtual_gpu && streak > 0 && blur_lost >= 1
}

/// The most one flip's latency counts for.
const FLIP_SAMPLE_MAX: Duration = Duration::from_secs(1);

/// Called after a capture (screenshot or screencopy frame) of `output` with
/// blur work, which started at `started`: `took` is the time from its blur
/// work through its render to the read-back of its pixels, which waits for the
/// GPU, but not what is done with the pixels after. `drew` says whether the
/// capture's own damage tracker painted anything; a capture that only reused
/// the cached blur counts only then. Captures have their own sample stream per
/// output, and count in the guard's all-screens share, so a screencast that
/// keeps forcing blur work is seen.
///
/// `unread` is the render's sync point when the pixels were not read back (a
/// regional copy whose region did not change): the GPU may still be at it, so
/// the sample waits in a short queue that one timer checks without waiting on
/// anything (see [`settle_fences`]).
pub fn note_capture(
    state: &mut WorkspaceCore,
    output: &Output,
    started: Instant,
    took: Duration,
    work: Option<Work>,
    drew: bool,
    unread: Option<smithay::backend::renderer::sync::SyncPoint>,
) {
    let work = match work {
        Some(Work::Redraw) => Work::Redraw,
        Some(Work::Composite) if drew => Work::Composite,
        _ => return,
    };
    let key = format!("capture:{}", output_key(output));
    let Some(sync) = unread else {
        if state.blur.note_frame(&key, took, Some(work)) {
            state.queue_redraw();
        }
        return;
    };
    track_fence(state, key, started, work, sync);
}

/// The sync point after the throwaway blur chain the last capture drew, if it
/// drew one: what times that work when the capture's own render drew nothing
/// (its sync point is reached at once then).
pub fn take_capture_chain_sync(
    state: &mut WorkspaceCore,
) -> Option<smithay::backend::renderer::sync::SyncPoint> {
    state.blur.capture_chain_sync.take()
}

/// Time blur work by its sync point: the sample is the time from `started`
/// until the sync point is reached, found by the shared fence check without
/// waiting on anything.
fn track_fence(
    state: &mut WorkspaceCore,
    key: String,
    started: Instant,
    work: Work,
    sync: smithay::backend::renderer::sync::SyncPoint,
) {
    state
        .blur
        .capture_fences
        .push_back((key, started, work, sync));
    // More waiting than the GPU should ever have behind it: the oldest is
    // charged the cap and dropped, which keeps the queue and its checks small.
    while state.blur.capture_fences.len() > MAX_FENCES {
        if let Some((key, _, work, _)) = state.blur.capture_fences.pop_front() {
            if state.blur.note_frame(&key, FLIP_SAMPLE_MAX, Some(work)) {
                state.queue_redraw();
            }
        }
    }
    arm_fence_check(state);
}

/// A live frame on `output` that did blur work, `work`, but had nothing to
/// paint or flip: the blur chain may still keep the GPU busy, so when it ran,
/// the sample waits for its sync point (see [`track_fence`]); else, or when no
/// sync point could be made, it is the compose time. True when the guard
/// stepped down right away.
pub fn skipped_frame(
    state: &mut WorkspaceCore,
    output: &Output,
    started: Instant,
    work: Option<Work>,
) -> bool {
    let key = output_key(output);
    let sync = state
        .blur
        .chain_sync
        .take()
        .filter(|(k, _)| *k == key)
        .map(|(_, s)| s);
    match (work, sync) {
        (Some(Work::Redraw), Some(sync)) => {
            track_fence(state, key, started, Work::Redraw, sync);
            false
        }
        _ => state.blur.note_frame(&key, started.elapsed(), work),
    }
}

/// A sync point after the blur passes just submitted, when the GPU supports
/// fences. Flushed so it signals without anyone waiting on it.
fn chain_fence(renderer: &mut GlesRenderer) -> Option<smithay::backend::renderer::sync::SyncPoint> {
    let fence =
        smithay::backend::egl::fence::EGLFence::create(renderer.egl_context().display()).ok()?;
    // SAFETY: with_context makes the context current; Flush takes no pointers.
    let _ = renderer.with_context(|gl| unsafe { gl.Flush() });
    Some(smithay::backend::renderer::sync::SyncPoint::from(fence))
}

/// At most this many captures wait for their sync point.
const MAX_FENCES: usize = 8;

/// Arm the one timer that checks the waiting captures' sync points, unless it
/// runs already. It runs only while captures wait.
fn arm_fence_check(state: &mut WorkspaceCore) {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    if state.blur.fence_check_armed || state.blur.capture_fences.is_empty() {
        return;
    }
    let armed = state
        .loop_handle
        .insert_source(Timer::from_duration(FENCE_POLL), |_, _, data| {
            settle_fences(&mut data.state);
            if data.state.blur.capture_fences.is_empty() {
                data.state.blur.fence_check_armed = false;
                TimeoutAction::Drop
            } else {
                TimeoutAction::ToDuration(FENCE_POLL)
            }
        });
    state.blur.fence_check_armed = armed.is_ok();
}

/// Record every waiting capture whose sync point is reached, or that waited
/// too long (see [`fence_cost`]).
fn settle_fences(state: &mut WorkspaceCore) {
    let mut stepped = false;
    let waiting = std::mem::take(&mut state.blur.capture_fences);
    for (key, started, work, sync) in waiting {
        match fence_cost(sync.is_reached(), started.elapsed()) {
            Some(took) => stepped |= state.blur.note_frame(&key, took, Some(work)),
            None => state
                .blur
                .capture_fences
                .push_back((key, started, work, sync)),
        }
    }
    if stepped {
        state.queue_redraw();
    }
}

/// How often the sync points of captures that were not read back are checked.
const FENCE_POLL: Duration = Duration::from_millis(5);

/// The cost of a capture that was not read back, at a check of its sync point
/// `since_start` after it started: the time so far once the GPU is done (to
/// within one check), or [`FLIP_SAMPLE_MAX`] if it is still running by then.
/// `None` while it is still running and that time has not come.
fn fence_cost(reached: bool, since_start: Duration) -> Option<Duration> {
    if reached || since_start >= FLIP_SAMPLE_MAX {
        Some(since_start.min(FLIP_SAMPLE_MAX))
    } else {
        None
    }
}

/// Called by the winit backend after a live frame on `output` was presented:
/// `took` is its cost as [`flip_cost`] gives it, `work` the blur work it did
/// (see [`apply`]).
/// Only those frames count for the guard. The DRM backend times frames at
/// their flip instead ([`flip_cost`]).
pub fn note_frame(state: &mut WorkspaceCore, output: &Output, took: Duration, work: Option<Work>) {
    if state.blur.note_frame(&output_key(output), took, work) {
        state.queue_redraw();
    }
}

/// Add blurred backdrops to a finished frame. `elements` is front to back, in
/// `view`'s coordinates at its scale (for a mirror, the source's), and `output`
/// names the screen the frame is for. Each blurred surface gets a [`BlurElement`]
/// right behind it, made into an `E` by `wrap`. Returns the blur work the frame
/// does, which is what the frame-time guard samples.
pub fn apply<E>(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    view: &Output,
    elements: &mut Vec<E>,
    pass: Pass,
    wrap: impl Fn(BlurElement) -> E,
) -> Option<Work>
where
    E: RenderElement<GlesRenderer>,
{
    let cfg = blur_config();
    if pass == Pass::Live {
        state.blur.chain_sync = None;
    } else {
        state.blur.capture_chain_sync = None;
    }
    let mut redrew = apply_inner(state, renderer, output, view, elements, pass, &wrap, &cfg);
    // The overview backdrop's blur chain, run while this frame was composed,
    // is this frame's blur work too: the guard must see it also when no shell
    // surface on this screen wants blur.
    if state.backdrop.take_redrew(&output_key(view)) {
        redrew = Some(Work::Redraw);
    }
    // Whatever this frame dropped (replaced on a resize, swept, failed, blur
    // turned off), the renderers delete now.
    clean_dropped(state, Some(renderer));
    // A live frame's backend publishes the snapshot right after it records the
    // frame; publishing here would take that 250 ms slot first. A capture has
    // no such publication after it.
    sync_blur_stats(state, pass == Pass::Capture);
    if pass == Pass::Live {
        let active = blur_active(cfg.enabled, state.blur.guard.level(), &capability(state));
        publish(state, active);
    }
    redrew
}

/// A blurred surface found in the frame, with what its backdrop needs.
struct Found {
    index: usize,
    target: Target,
    geo: Rectangle<i32, Physical>,
    /// Where `geo` starts within the surface, see [`Target::part`].
    at: smithay::utils::Point<i32, Physical>,
    alpha: f32,
    mask: GlesTexture,
    src: Rectangle<f64, BufferCoords>,
    commit: CommitCounter,
    /// The surface's own element, for its damage since an older commit.
    inner: WaylandSurfaceRenderElement<GlesRenderer>,
    y_inverted: bool,
    /// The surface's size at scale 1 (its logical size), for a popup's clip.
    logical: Size<i32, Physical>,
}

/// What [`find`] made of a target.
enum Lookup {
    /// Not drawn this frame (no buffer yet, hidden, on another screen).
    Absent,
    /// Drawn, but it cannot get a backdrop (the reason is logged once).
    Refused,
    Found(Box<Found>),
}

/// Find `t` in the frame through `index` (element id to position) and check it
/// can be masked.
fn find<E: Element>(
    renderer: &mut GlesRenderer,
    elements: &[E],
    index: &HashMap<&Id, usize>,
    t: Target,
    scale: f64,
    full: (i32, i32),
) -> Lookup {
    let id = Id::from_wayland_resource(&t.surface);
    let Some(&at) = index.get(&id) else {
        return Lookup::Absent;
    };
    let geo = elements[at].geometry(Scale::from(scale));
    // Nothing of it on this screen: no backdrop to draw, so no blur work.
    if geo.is_empty()
        || !t.surface.is_alive()
        || !overlaps64(geo, Rectangle::from_size(full.into()))
    {
        return Lookup::Absent;
    }
    // Opaque all over: its backdrop would never show, so no blur work either.
    if fully_opaque(
        geo.size,
        elements[at]
            .opaque_regions(Scale::from(scale))
            .iter()
            .copied(),
    ) {
        return Lookup::Absent;
    }
    if !sane(geo) || t.clip.is_some_and(|c| !sane(c)) {
        log_skip_once("geometry out of range");
        return Lookup::Refused;
    }
    let Some(inner) = smithay::wayland::compositor::with_states(&t.surface, |states| {
        WaylandSurfaceRenderElement::<GlesRenderer>::from_surface(
            renderer,
            &t.surface,
            states,
            (0.0, 0.0).into(),
            1.0,
            Kind::Unspecified,
        )
    })
    .ok()
    .flatten() else {
        return Lookup::Absent;
    };
    // A solid-colour buffer has no texture to mask with, and a rotated buffer
    // would need the mask mapped another way; neither is how the shell draws.
    let WaylandSurfaceTexture::Texture(mask) = inner.texture() else {
        log_skip_once("single-colour buffer");
        return Lookup::Refused;
    };
    if inner.transform() != Transform::Normal {
        log_skip_once("rotated or flipped buffer");
        return Lookup::Refused;
    }
    let mask = mask.clone();
    let Some((part, src)) = part_of(geo, inner.src(), t.part, scale) else {
        return Lookup::Absent;
    };
    Lookup::Found(Box::new(Found {
        index: at,
        geo: part,
        at: part.loc - geo.loc,
        // The surface's alpha in this frame (the overview fades some in).
        alpha: elements[at].alpha(),
        y_inverted: mask.is_y_inverted(),
        mask,
        src,
        commit: inner.current_commit(),
        logical: inner.geometry(Scale::from(1.0)).size,
        inner,
        target: t,
    }))
}

/// The piece of a surface drawn at `geo` from `src` that `part` (logical,
/// relative to the surface) covers, on screen and in the buffer. The whole
/// surface without a `part`, `None` when nothing of it is left.
fn part_of(
    geo: Rectangle<i32, Physical>,
    src: Rectangle<f64, BufferCoords>,
    part: Option<Rectangle<i32, Logical>>,
    scale: f64,
) -> Option<(Rectangle<i32, Physical>, Rectangle<f64, BufferCoords>)> {
    let Some(part) = part else {
        return Some((geo, src));
    };
    let mut wanted: Rectangle<i32, Physical> = part.to_physical_precise_round(scale);
    wanted.loc += geo.loc;
    let shown = wanted.intersection(geo).filter(|r| !r.is_empty())?;
    let (kx, ky) = (
        src.size.w / f64::from(geo.size.w),
        src.size.h / f64::from(geo.size.h),
    );
    let at = shown.loc - geo.loc;
    let piece = Rectangle::new(
        (
            src.loc.x + f64::from(at.x) * kx,
            src.loc.y + f64::from(at.y) * ky,
        )
            .into(),
        (f64::from(shown.size.w) * kx, f64::from(shown.size.h) * ky).into(),
    );
    Some((shown, piece))
}

/// Whether opaque regions (relative to the surface) cover all of a surface of
/// `size`.
fn fully_opaque(
    size: Size<i32, Physical>,
    opaque: impl Iterator<Item = Rectangle<i32, Physical>>,
) -> bool {
    !size.is_empty()
        && Rectangle::subtract_rects_many([Rectangle::from_size(size)], opaque).is_empty()
}

/// At most this many blurred surfaces per screen and frame. The shell shows a
/// handful; a client that names its layer like a shell surface and opens
/// popups without end gets no more than this.
const MAX_TARGETS: usize = 32;

/// An element by reference, so the scene behind the blurred surfaces can be a
/// list of picks from the frame without moving anything out of it.
struct Ref<'a, E>(&'a E);

impl<E: Element> Element for Ref<'_, E> {
    fn id(&self) -> &Id {
        self.0.id()
    }
    fn current_commit(&self) -> CommitCounter {
        self.0.current_commit()
    }
    fn location(&self, scale: Scale<f64>) -> smithay::utils::Point<i32, Physical> {
        self.0.location(scale)
    }
    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.0.src()
    }
    fn transform(&self) -> Transform {
        self.0.transform()
    }
    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.0.geometry(scale)
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        self.0.damage_since(scale, commit)
    }
    fn opaque_regions(
        &self,
        scale: Scale<f64>,
    ) -> smithay::backend::renderer::utils::OpaqueRegions<i32, Physical> {
        self.0.opaque_regions(scale)
    }
    fn alpha(&self) -> f32 {
        self.0.alpha()
    }
    fn kind(&self) -> Kind {
        self.0.kind()
    }
}

impl<R: Renderer, E: RenderElement<R>> RenderElement<R> for Ref<'_, E> {
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        self.0.draw(frame, src, dst, damage, opaque_regions)
    }
}

/// `damage` (output-local) where it falls on `geo`, relative to `geo`.
fn local_damage(
    damage: &[Rectangle<i32, Physical>],
    geo: Rectangle<i32, Physical>,
) -> Vec<Rectangle<i32, Physical>> {
    damage
        .iter()
        .filter(|d| overlaps64(**d, geo))
        .filter_map(|d| d.intersection(geo))
        .map(|d| Rectangle::new(d.loc - geo.loc, d.size))
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn apply_inner<E>(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    view: &Output,
    elements: &mut Vec<E>,
    pass: Pass,
    wrap: &impl Fn(BlurElement) -> E,
    cfg: &Arc<BlurCfg>,
) -> Option<Work>
where
    E: RenderElement<GlesRenderer>,
{
    let now = Instant::now();
    let live = pass == Pass::Live;
    // Keyed by the output itself, not its connector name: two GPUs can both
    // have a DP-1.
    let name = output_key(output);
    if live {
        // Any save of config.json counts, not only one that changed a blur key.
        // A retry of a failed read is no save: it counts only once a read worked.
        let generation = crate::cfgwatch::generation();
        let read_ok = !crate::cfgwatch::read_failed();
        let cfg_changed = read_ok
            && (state.blur.cfg_gen_seen.is_some_and(|g| g != generation)
                || state.blur.cfg_seen.as_ref().is_some_and(|c| **c != **cfg));
        if read_ok {
            state.blur.cfg_gen_seen = Some(generation);
        }
        state.blur.cfg_seen = Some(Arc::clone(cfg));
        let screens_changed = note_screens(state);
        if cfg_changed || screens_changed {
            retry_after_change(state);
        } else if cfg.enabled && state.blur.retry(now) {
            tracing::info!("blur: trying full blur again");
            state.blur.drop_pending_work();
            state.queue_redraw(); // see `retry_after_change`
        }
        // Mirrors are mapped in the space too (at their source's place). A
        // screen that went away takes its textures along; [`apply`] has the
        // renderers delete them at the end of the frame.
        let alive: Vec<String> = state
            .space
            .outputs()
            .map(output_key)
            .chain([name.clone()])
            .collect();
        state.blur.sweep(now, &alive);
    }
    let level = state.blur.guard.level();
    if !cfg.enabled || level == GuardLevel::Off {
        // The overview's blurred backdrops go too: with the overview closed
        // nothing else would ever free them.
        if live && (!state.blur.outputs.is_empty() || state.backdrop.has_blurred()) {
            state.blur.outputs.clear();
            state.blur.slots.clear();
            state.backdrop.release_blurred();
        }
        return None;
    }
    // Only surfaces that can get a backdrop decide what is blurred and when.
    // Surfaces left out (over the cap or the pixel budget) get no backdrop, so
    // they count like refused ones: BlurActive must not promise them blur.
    let (wanted, capped) = targets(state, view, cfg);
    let back_key = format!("{name}{BACK_GROUP}");
    if wanted.is_empty() {
        // No shell surface here wants blur: this screen has no say in BlurActive.
        if live {
            state.blur.capable.insert(name.clone(), None);
            for key in [&name, &back_key] {
                if let Some(o) = state.blur.outputs.get_mut(key) {
                    o.in_use = false;
                }
            }
            arm_expiry(state);
        }
        return None;
    }
    // Whether this screen's GPU can blur at all. Only blur that is on and
    // wanted asks, so the shaders compile on first use.
    let programs = if renderer_is_software(renderer) {
        None
    } else {
        programs(renderer)
    };
    let Some(programs) = programs else {
        if live {
            state.blur.capable.insert(name.clone(), Some(false));
            state.blur.outputs.remove(&name);
            state.blur.outputs.remove(&back_key);
        }
        return None;
    };
    let full = output_full(view)?;
    let scale = view.current_scale().fractional_scale();
    let mut found: Vec<Found> = Vec::new();
    let mut refused = capped;
    if !wanted.is_empty() {
        let mut index: HashMap<&Id, usize> = HashMap::with_capacity(elements.len());
        for (i, e) in elements.iter().enumerate() {
            index.entry(e.id()).or_insert(i);
        }
        let index = index;
        let mut picked: Vec<Found> = Vec::new();
        for t in wanted {
            let widget = t.widget;
            match find(renderer, elements, &index, t, scale, full) {
                Lookup::Found(f) => picked.push(*f),
                Lookup::Refused => refused |= !widget,
                Lookup::Absent => {}
            }
        }
        found = picked;
    }
    // A pixel budget: the composite costs per pixel, so the blurred area per
    // screen is capped at a couple of screens' worth, front-most first.
    found.sort_by_key(|f| f.index);
    let keep = within_budget(found.iter().map(|f| f.geo), full);
    if keep < found.len() {
        log_skip_once("more blurred area than one screen takes");
        refused |= found[keep..].iter().any(|f| !f.target.widget);
        found.truncate(keep);
    }
    if found.is_empty() {
        if live {
            state
                .blur
                .capable
                .insert(name.clone(), refused.then_some(false));
            for key in [&name, &back_key] {
                if let Some(o) = state.blur.outputs.get_mut(key) {
                    o.in_use = false;
                }
            }
            arm_expiry(state);
        }
        return None;
    }

    let strength = guarded_strength(cfg.strength, level);
    let (iterations, offset) = strength_params(strength);
    let key = TexKey {
        full,
        scale: scale.to_bits(),
        iterations,
        offset: offset.to_bits(),
    };
    let reach = reach_px(iterations, offset);
    let context = renderer.context_id();

    // One blur for all the blurred surfaces, made from what is behind the
    // front-most of them. A translucent surface drawn between two blurred ones
    // would show in the back one's blur and again in front of it, so when one
    // lies within the blur's reach of a surface behind it, the surfaces behind
    // the back-most such one get a blur of their own. Two at most per screen: a
    // surface that would need a third shares the front one. What lies in front
    // of it then shows in its blur too, as the dimmed screen of the Magic Cursor
    // does in the bar's. Without blur, the whole shell would turn opaque.
    let targets_reach: Vec<(usize, Rectangle<i32, Physical>)> = found
        .iter()
        .map(|f| (f.index, expand(f.geo, reach)))
        .collect();
    let target_set: std::collections::HashSet<usize> = found.iter().map(|f| f.index).collect();
    let (first, last) = (found[0].index, found[found.len() - 1].index);
    let between = on_screen(
        (first + 1..last)
            .filter(|i| !target_set.contains(i))
            .map(|i| (i, elements[i].geometry(Scale::from(scale)))),
        full,
    );
    let split = split_at(&targets_reach, between.into_iter());
    // The blurred surfaces themselves are left out of the scenes.
    let skip: std::collections::HashSet<usize> = found.iter().map(|f| f.index).collect();
    let groups: Vec<(String, Vec<Found>)> = match split {
        None => vec![(name.clone(), std::mem::take(&mut found))],
        Some(at) => {
            let (front, back): (Vec<Found>, Vec<Found>) = std::mem::take(&mut found)
                .into_iter()
                .partition(|f| f.index < at);
            vec![(name.clone(), front), (back_key.clone(), back)]
        }
    };
    if live && split.is_none() {
        if let Some(o) = state.blur.outputs.get_mut(&back_key) {
            o.in_use = false;
        }
    }

    // Each group's blur, from the scene behind its front-most surface less the
    // blurred surfaces themselves.
    let mut chains: Vec<(Chain, Vec<Found>)> = Vec::with_capacity(groups.len());
    let mut redrew = false;
    let mut chain_runs = 0u64;
    let mut chain_failed = false;
    for (cache, group) in groups {
        let front = group[0].index;
        let below: Vec<Ref<'_, E>> = elements[front + 1..]
            .iter()
            .enumerate()
            .filter(|(i, _)| !skip.contains(&(front + 1 + i)))
            .map(|(_, e)| Ref(e))
            .collect();
        let reach_area: Vec<Rectangle<i32, Physical>> =
            group.iter().map(|f| expand(f.geo, reach)).collect();
        let job = ChainJob {
            cache: &cache,
            name: &name,
            key,
            offset,
            reach,
            scale,
            full,
            context: &context,
            now,
            live,
        };
        match chain(state, renderer, &programs, &job, &below, &reach_area) {
            Some(c) => {
                redrew |= c.redrew;
                chain_runs += u64::from(c.redrew);
                chains.push((c, group));
            }
            None => chain_failed = true,
        }
    }
    if live {
        // A failed blur, or a surface that cannot be masked, counts against
        // BlurActive even when others on this screen get blur.
        let capable = if chain_failed {
            Some(false)
        } else {
            Some(!refused)
        };
        state.blur.capable.insert(name.clone(), capable);
    }

    let mut seen: std::collections::HashSet<ObjectId> = std::collections::HashSet::new();
    let mut drew_backdrop = false;
    let mut backdrops: Vec<(usize, BlurElement)> = Vec::new();
    for (c, group) in chains {
        let l1 = c.tex.size();
        let halfpixel = [0.5 / l1.w.max(1) as f32, 0.5 / l1.h.max(1) as f32];
        let (fw, fh) = (c.full.w.max(1) as f32, c.full.h.max(1) as f32);
        for f in group {
            drew_backdrop = true;
            let geo = f.geo;
            let clip = match f.target.clip {
                Some(cl) => {
                    // f64 sums: the window geometry is the client's to set.
                    let (w, h) = (f64::from(f.logical.w.max(1)), f64::from(f.logical.h.max(1)));
                    let (x, y) = (f64::from(cl.loc.x), f64::from(cl.loc.y));
                    [
                        (x / w).clamp(0.0, 1.0) as f32,
                        (y / h).clamp(0.0, 1.0) as f32,
                        ((x + f64::from(cl.size.w)) / w).clamp(0.0, 1.0) as f32,
                        ((y + f64::from(cl.size.h)) / h).clamp(0.0, 1.0) as f32,
                    ]
                }
                None => [0.0, 0.0, 1.0, 1.0],
            };
            // `full` is twice the half-size copy (an odd width rounds up): the
            // copy maps physical x to x / 2, so its texture coordinate is
            // x / full, not x / the output width.
            let (x, y, w, h) = (
                geo.loc.x as f32 / fw,
                geo.loc.y as f32 / fh,
                geo.size.w as f32 / fw,
                geo.size.h as f32 / fh,
            );
            let blur_rect = [x, y, w, h];
            let mask_range = [f.target.mask.0, f.target.mask.1];
            let sig: Sig = (
                f.commit,
                c.generation,
                [geo.loc.x, geo.loc.y, geo.size.w, geo.size.h],
                clip.map(f32::to_bits),
                [f.target.mask.0.to_bits(), f.target.mask.1.to_bits()],
                f.alpha.to_bits(),
            );
            let oid = f.target.surface.id();
            let (id, commit, partial) = if live {
                let slot = state
                    .blur
                    .slots
                    .entry((name.clone(), oid.clone()))
                    .or_insert_with(|| Slot {
                        id: Id::new(),
                        commit: CommitCounter::default(),
                        sig,
                        partial: None,
                    });
                if slot.sig != sig {
                    // Only the client's pixels or the blur changed: repaint only
                    // what changed, as far as it is known.
                    let same_place = (slot.sig.2, slot.sig.3, slot.sig.4, slot.sig.5)
                        == (sig.2, sig.3, sig.4, sig.5);
                    let mut damage: Option<Vec<Rectangle<i32, Physical>>> =
                        same_place.then(Vec::new);
                    if let Some(d) = damage.as_mut() {
                        if slot.sig.0 != sig.0 {
                            let drawn = Rectangle::new(f.at, geo.size);
                            d.extend(
                                f.inner
                                    .damage_since(Scale::from(scale), Some(slot.sig.0))
                                    .iter()
                                    .filter_map(|r| r.intersection(drawn))
                                    .map(|r| Rectangle::new(r.loc - f.at, r.size)),
                            );
                        }
                    }
                    if slot.sig.1 != sig.1 {
                        match (&c.redraw_damage, damage.as_mut()) {
                            (Some(r), Some(d)) if slot.sig.1 == c.generation_before => {
                                d.extend(local_damage(r, geo))
                            }
                            _ => damage = None,
                        }
                    }
                    slot.partial = damage.map(|d| (slot.commit, d));
                    slot.sig = sig;
                    slot.commit.increment();
                }
                seen.insert(oid);
                (slot.id.clone(), slot.commit, slot.partial.clone())
            } else {
                // The live identity when the picture is the live one; else an
                // element of its own, which the capture's tracker draws in full.
                match state.blur.slots.get(&(name.clone(), oid)) {
                    Some(slot) if slot.sig == sig => {
                        (slot.id.clone(), slot.commit, slot.partial.clone())
                    }
                    _ => (Id::new(), CommitCounter::default(), None),
                }
            };
            backdrops.push((
                f.index,
                BlurElement {
                    id,
                    commit,
                    geo,
                    mask: f.mask,
                    src: f.src,
                    alpha: f.alpha,
                    blur: c.tex.clone(),
                    program: programs.composite.clone(),
                    blur_rect,
                    clip,
                    halfpixel,
                    offset,
                    mask_range,
                    y_inverted: f.y_inverted,
                    partial,
                },
            ));
        }
    }
    // From the back, so the indices of the ones still to come stay put.
    backdrops.sort_by_key(|(i, _)| std::cmp::Reverse(*i));
    for (i, element) in backdrops {
        elements.insert(i + 1, wrap(element));
    }
    // Every chain run counts, a capture's throwaway blur too.
    state.perf.blur_redraws += chain_runs;
    if live {
        state
            .blur
            .slots
            .retain(|(o, s), _| o != &name || seen.contains(s));
        arm_expiry(state);
    }
    if redrew {
        Some(Work::Redraw)
    } else {
        drew_backdrop.then_some(Work::Composite)
    }
}

/// The suffix of the cache key for a screen's second blur (see [`split_at`]).
/// Connector names have no `#`.
const BACK_GROUP: &str = "#back";

/// The screen a cache key belongs to.
fn screen_of(cache: &str) -> &str {
    cache.strip_suffix(BACK_GROUP).unwrap_or(cache)
}

/// The elements (index, geometry) that show on a screen of size `full`. The
/// others are in no blur, however near the edge they are: a hidden dock that
/// starts to slide in is still past the edge for its first frames.
fn on_screen(
    elements: impl Iterator<Item = (usize, Rectangle<i32, Physical>)>,
    full: (i32, i32),
) -> Vec<(usize, Rectangle<i32, Physical>)> {
    let screen = Rectangle::from_size(full.into());
    elements
        .filter(|(_, geo)| overlaps64(*geo, screen))
        .collect()
}

/// Where to split the blurred surfaces into a front and a back group, if at all:
/// the index of the back-most element `between` them (index, geometry) that
/// lies within the blur's reach of a blurred surface behind it. `targets` are
/// the blurred surfaces' indices with their reach, front-most first. Surfaces
/// behind the split get a blur of their own, which leaves the elements in front
/// of them out. `None` (the common case) means one blur serves them all.
fn split_at(
    targets: &[(usize, Rectangle<i32, Physical>)],
    between: impl Iterator<Item = (usize, Rectangle<i32, Physical>)>,
) -> Option<usize> {
    let mut split = None;
    for (i, geo) in between {
        if geo.is_empty() {
            continue;
        }
        if targets
            .iter()
            .any(|(t, reach)| *t > i && overlaps64(*reach, geo))
        {
            split = Some(i);
        }
    }
    split
}

/// What [`chain`] needs to know about the blur it is to get.
struct ChainJob<'a> {
    /// The cache key: the screen's name, or with [`BACK_GROUP`] for its second blur.
    cache: &'a str,
    name: &'a str,
    key: TexKey,
    offset: f32,
    reach: i32,
    scale: f64,
    full: (i32, i32),
    context: &'a ContextId<GlesTexture>,
    now: Instant,
    live: bool,
}

/// A blur ready for the composite.
struct Chain {
    tex: GlesTexture,
    full: Size<i32, Physical>,
    generation: u64,
    /// The generation the backdrops showed before this frame.
    generation_before: u64,
    /// What a redraw changed, output-local, when that is known: the damage that
    /// caused it, grown by the blur's reach. `None` when all of it changed.
    redraw_damage: Option<Vec<Rectangle<i32, Physical>>>,
    redrew: bool,
}

/// Get the blur of `below` for `job`: from the cache when it still shows this
/// scene, else drawn now. A live frame keeps the cache; a capture reads it and
/// changes nothing (see [`Pass::Capture`]). `None` when there is no blur to
/// draw with (a failed draw).
fn chain<E: RenderElement<GlesRenderer>>(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    programs: &Programs,
    job: &ChainJob<'_>,
    below: &[Ref<'_, E>],
    reach_area: &[Rectangle<i32, Physical>],
) -> Option<Chain> {
    let (key, scale, full, now) = (job.key, job.scale, job.full, job.now);
    if job.live {
        let entry = state
            .blur
            .outputs
            .entry(job.cache.to_string())
            .or_insert_with(|| OutputBlur::new(job.context.clone(), full, scale, now));
        if entry.context != *job.context {
            *entry = OutputBlur::new(job.context.clone(), full, scale, now);
        }
        entry.last_used = now;
        entry.in_use = true;
        let generation_before = entry.generation;
        if entry.tracker_for != (full, scale.to_bits()) {
            entry.tracker = OutputDamageTracker::new(full, scale, Transform::Normal);
            entry.tracker_for = (full, scale.to_bits());
            entry.key = None;
        }
        match entry.tracker.damage_output(1, below) {
            Ok((Some(damage), _)) => entry.stale.add(damage),
            Ok((None, _)) => {}
            Err(_) => entry.key = None,
        }
        if entry.failed.is_some_and(|k| k != key) {
            entry.failed = None;
        }
        if entry.failed.is_some() {
            return None;
        }
        let mut redrew = false;
        let mut redraw_damage = None;
        if entry.tex.is_none() || must_redraw(entry.key, key, &entry.stale, reach_area) {
            let partial = entry.tex.is_some() && entry.key == Some(key);
            match draw_blur(
                renderer,
                &programs.passes,
                below,
                scale,
                key,
                job.offset,
                entry.tex.take(),
            ) {
                Ok(tex) => {
                    if partial {
                        redraw_damage = Some(
                            entry
                                .stale
                                .rects
                                .iter()
                                .map(|r| expand(*r, job.reach))
                                .collect(),
                        );
                    }
                    state.blur.generation += 1;
                    entry.tex = Some(tex);
                    entry.key = Some(key);
                    entry.stale.clear();
                    entry.generation = state.blur.generation;
                    entry.last_redraw = now;
                    redrew = true;
                    if let Some(sync) = chain_fence(renderer) {
                        state.blur.chain_sync = Some((job.name.to_string(), sync));
                    }
                }
                Err(e) => {
                    tracing::warn!(output = %job.name, error = ?e, "blur: drawing the blur failed; no blur on this screen until it changes");
                    entry.failed = Some(key);
                    entry.key = None;
                    return None;
                }
            }
        } else if now.saturating_duration_since(entry.last_redraw) > SCENE_FREE {
            if let Some(tex) = entry.tex.as_mut() {
                tex.scene = None;
            }
        }
        entry.behind = behind_sig(below, reach_area, scale);
        let tex = entry.tex.as_ref()?;
        let level1 = &tex.levels.first()?.0;
        Some(Chain {
            tex: level1.clone(),
            full: tex.full,
            generation: entry.generation,
            generation_before,
            redraw_damage,
            redrew,
        })
    } else {
        // A screen whose blur failed shows none, so its capture shows none
        // either. The cache only serves when it shows this scene: nothing
        // behind changed within reach since the last live frame, and no damage
        // it held back is in reach now.
        let current = |o: &OutputBlur| {
            o.key == Some(key)
                && o.tex.as_ref().is_some_and(|t| !t.levels.is_empty())
                && !o.stale.hits(reach_area)
                && o.behind == behind_sig(below, reach_area, scale)
        };
        let cached = |tex: &BlurTextures, generation: u64| Chain {
            tex: tex.levels[0].0.clone(),
            full: tex.full,
            generation,
            generation_before: generation,
            redraw_damage: None,
            redrew: false,
        };
        match state
            .blur
            .outputs
            .get(job.cache)
            .filter(|o| o.context == *job.context)
        {
            Some(o) if o.failed.is_some() => None,
            Some(o) if current(o) => Some(cached(o.tex.as_ref()?, o.generation)),
            // Not drawn on this GPU yet (another GPU, or before the first live
            // blur frame), or the screen changed since: a throwaway blur, with a
            // generation no live frame uses.
            _ => match draw_blur(
                renderer,
                &programs.passes,
                below,
                scale,
                key,
                job.offset,
                None,
            ) {
                // A throwaway blur is blur work like a live redraw. Its sync
                // point times it when the capture itself draws nothing.
                Ok(tex) if !tex.levels.is_empty() => {
                    state.blur.capture_chain_sync = chain_fence(renderer);
                    Some(Chain {
                        redrew: true,
                        ..cached(&tex, u64::MAX)
                    })
                }
                Ok(_) => None,
                Err(e) => {
                    tracing::warn!(output = %job.name, error = ?e, "blur: drawing the blur for a capture failed");
                    None
                }
            },
        }
    }
}

/// How much of a screen's area, in multiples, the blurred surfaces on it may
/// cover together.
const AREA_BUDGET: i64 = 2;

/// How many of `geos` (front-most first) fit in the pixel budget of a screen of
/// size `full`. Each counts with the part of it on the screen.
fn within_budget(geos: impl Iterator<Item = Rectangle<i32, Physical>>, full: (i32, i32)) -> usize {
    let (w, h) = (i64::from(full.0), i64::from(full.1));
    let budget = AREA_BUDGET * w * h;
    let mut used = 0i64;
    let mut kept = 0;
    for g in geos {
        let (x0, y0) = (i64::from(g.loc.x).max(0), i64::from(g.loc.y).max(0));
        let x1 = (i64::from(g.loc.x) + i64::from(g.size.w)).min(w);
        let y1 = (i64::from(g.loc.y) + i64::from(g.size.h)).min(h);
        used += (x1 - x0).max(0) * (y1 - y0).max(0);
        if used > budget {
            break;
        }
        kept += 1;
    }
    kept
}

/// Drop cached shell blur textures and overview blurred backdrops when the
/// session locks, delete them in the GLES renderers immediately, and cancel
/// the idle-expiry timer. Workspace wallpaper copies in `backdrop.snaps` stay
/// so workspace slides right after unlock do not flash blank.
pub(crate) fn release_locked_caches(state: &mut WorkspaceCore) {
    if let Some((_, token)) = state.blur.expiry_armed.take() {
        state.loop_handle.remove(token);
    }
    state.blur.outputs.clear();
    state.blur.slots.clear();
    state.backdrop.release_blurred();
    clean_dropped(state, None);
    sync_blur_stats(state, true);
}

/// The one place every output change (bring-up, hotplug, mode change, a
/// display-settings apply, a nested window resize) reaches the blur, through
/// `refresh_outputs_snapshot`: with the last screen gone no frame runs that
/// would do any of this. A change of screens gives the guard another try,
/// the state of screens that went away is dropped (textures deleted at once),
/// and `BlurActive` is published again, since a screen that could not blur may
/// just have gone.
pub fn outputs_changed(state: &mut WorkspaceCore) {
    if note_screens(state) {
        retry_after_change(state);
    }
    let alive: Vec<String> = state.space.outputs().map(output_key).collect();
    state.blur.sweep(Instant::now(), &alive);
    // The overview's backdrops and wallpaper copies of screens that went away.
    crate::backdrop::sweep_outputs(state);
    clean_dropped(state, None);
    sync_blur_stats(state, true);
    let active = blur_active(
        blur_config().enabled,
        state.blur.guard.level(),
        &capability(state),
    );
    publish(state, active);
}

/// The one place the blur's GetStats figures change: `blur_kib` follows the
/// textures held, and a change of it or of `blur_redraws` since the last
/// published snapshot is published. GetStats serves a snapshot that frames
/// publish at most every 250 ms; the blur changes its figures also where no
/// frame follows (blur turned off, textures expiring on an idle desktop, the
/// last screen gone, a screencast of a still screen). With `now` the change is
/// published at once when that limit allows; otherwise, or within a live
/// frame (whose backend publishes right after recording the frame), a timer
/// publishes it once the limit is up, in case nothing else does.
pub(crate) fn sync_blur_stats(state: &mut WorkspaceCore, now: bool) {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    // The overview's backdrops and wallpaper copies count too (crate::backdrop).
    state.perf.blur_kib =
        ((state.blur.texture_bytes() + state.backdrop.texture_bytes()) / 1024) as u64;
    let figures = (
        state.perf.blur_kib,
        state.perf.blur_redraws,
        state.perf.backdrop_blurs,
    );
    if state.blur.stats_published == Some(figures) {
        return;
    }
    if now {
        if let Some(json) = state.perf.stats_json_if_stale() {
            state.shared.set_stats_json(json);
            state.blur.stats_published = Some(figures);
            return;
        }
    }
    if state.blur.stats_timer_armed {
        return;
    }
    let armed = state.loop_handle.insert_source(
        Timer::from_duration(Duration::from_millis(250)),
        |_, _, data| {
            let state = &mut data.state;
            state.blur.stats_timer_armed = false;
            let json = state.perf.stats_json();
            state.shared.set_stats_json(json);
            state.blur.stats_published = Some((
                state.perf.blur_kib,
                state.perf.blur_redraws,
                state.perf.backdrop_blurs,
            ));
            TimeoutAction::Drop
        },
    );
    state.blur.stats_timer_armed = armed.is_ok();
}

/// Have every renderer delete the textures the blur dropped: smithay deletes
/// a dropped texture only at its renderer's next cleanup, and the textures of
/// one screen may belong to another GPU. `current` is the renderer checked out
/// for the frame being drawn, which its backend does not hold right now; a
/// winit backend borrowed for that frame is cleaned through it as well.
pub(crate) fn clean_renderers(state: &mut WorkspaceCore, current: Option<&mut GlesRenderer>) {
    if let Some(renderer) = current {
        let _ = renderer.cleanup_texture_cache();
    }
    if let Some(backend) = state.winit_backend.as_ref() {
        if let Ok(mut backend) = backend.try_borrow_mut() {
            let _ = backend.renderer().cleanup_texture_cache();
        }
    }
    if let Some(udev) = state.udev.as_mut() {
        for backend in udev.backends.values_mut() {
            if let Some(renderer) = backend.renderer.as_mut() {
                let _ = renderer.cleanup_texture_cache();
            }
        }
    }
}

/// Make sure a timer frees the blur textures when they expire, also on a
/// desktop that paints no more frames. One timer at a time, for the earliest
/// deadline; when it fires it drops what expired, has the renderers delete
/// the textures, and arms itself for the next deadline if there is one. A
/// deadline is always in the future once the textures before it are gone, so
/// the timer never spins.
fn arm_expiry(state: &mut WorkspaceCore) {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    let Some(due) = state.blur.next_expiry() else {
        return;
    };
    if state
        .blur
        .expiry_armed
        .is_some_and(|(armed, _)| armed <= due)
    {
        return;
    }
    // An earlier deadline replaces the armed timer: only one is ever live.
    if let Some((_, token)) = state.blur.expiry_armed.take() {
        state.loop_handle.remove(token);
    }
    let armed = state
        .loop_handle
        .insert_source(Timer::from_deadline(due), |_, _, data| {
            let state = &mut data.state;
            state.blur.expiry_armed = None;
            state.blur.expire(Instant::now());
            clean_dropped(state, None);
            sync_blur_stats(state, true);
            arm_expiry(state);
            TimeoutAction::Drop
        });
    if let Ok(token) = armed {
        state.blur.expiry_armed = Some((due, token));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_clamps_and_junk() {
        let d = parse_blur_cfg(&serde_json::json!({}));
        assert_eq!(d, BlurCfg::default());
        assert!(d.enabled && d.strength == 5 && (d.transparency - 0.25).abs() < 1e-6);

        let c = parse_blur_cfg(&serde_json::json!({
            "shell": { "blur": false, "blurStrength": 42, "transparency": 3.0 }
        }));
        assert!(!c.enabled);
        assert_eq!(c.strength, 10);
        assert!((c.transparency - 0.8).abs() < 1e-6);

        let low = parse_blur_cfg(
            &serde_json::json!({ "shell": { "blurStrength": -4, "transparency": -1 } }),
        );
        assert_eq!(low.strength, 1);
        assert_eq!(low.transparency, 0.0);
        assert_eq!(
            parse_blur_cfg(&serde_json::json!({ "shell": { "blurStrength": 6.6 } })).strength,
            7
        );

        let junk = parse_blur_cfg(&serde_json::json!({
            "shell": { "blur": "yes", "blurStrength": "max", "transparency": null },
            "bars": "nope"
        }));
        assert_eq!(junk, BlurCfg::default());
        let junk2 = parse_blur_cfg(&serde_json::json!({ "shell": [1, 2] }));
        assert_eq!(junk2, BlurCfg::default());
    }

    #[test]
    fn bar_overrides() {
        let c = parse_blur_cfg(&serde_json::json!({
            "bars": [
                { "id": "top", "blur": false },
                { "id": "dock", "transparency": 0.5, "blur": null },
                { "id": "plain" },
                { "blur": false },
                { "id": 7, "blur": false },
                "garbage"
            ]
        }));
        assert_eq!(c.bars.len(), 2);
        let dup = parse_blur_cfg(&serde_json::json!({
            "bars": [ { "id": "top", "blur": false }, { "id": "top", "blur": true }, { "id": "dock" }, { "id": "dock", "blur": false } ]
        }));
        assert_eq!(
            dup.bars["top"].blur,
            Some(false),
            "the first bar with an id wins"
        );
        assert!(
            !dup.bars.contains_key("dock"),
            "a later duplicate does not add an override"
        );
        assert_eq!(
            c.bars["top"],
            BarBlur {
                blur: Some(false),
                transparency: None
            }
        );
        assert_eq!(
            c.bars["dock"],
            BarBlur {
                blur: None,
                transparency: Some(0.5)
            }
        );
    }

    #[test]
    fn strength_maps_to_a_growing_blur() {
        assert_eq!(strength_params(0), strength_params(1));
        assert_eq!(strength_params(200), strength_params(10));
        let mut last = 0;
        for s in 1..=10u8 {
            let (n, o) = strength_params(s);
            assert!((1..=4).contains(&n), "iterations in range");
            assert!(o > 0.0);
            let r = reach_px(n, o);
            assert!(r > last, "strength {s} reaches further than {}", s - 1);
            last = r;
        }
        // The default stays a local effect, the maximum stays bounded.
        assert!(reach_px(2, 4.0) < 128);
        assert!(reach_px(4, 6.0) < 1024);
    }

    #[test]
    fn a_part_of_a_surface_takes_the_same_part_of_its_buffer() {
        let geo = Rectangle::new((1920, 0).into(), (3840, 2160).into());
        let src = Rectangle::new((0.0, 0.0).into(), (2560.0, 1440.0).into());
        assert_eq!(part_of(geo, src, None, 1.5), Some((geo, src)));
        let panel = Rectangle::new((100, 40).into(), (440, 700).into());
        let (shown, piece) = part_of(geo, src, Some(panel), 1.5).unwrap();
        assert_eq!(shown, Rectangle::new((2070, 60).into(), (660, 1050).into()));
        assert_eq!(
            piece,
            Rectangle::new((100.0, 40.0).into(), (440.0, 700.0).into())
        );
        // A panel past the edge is cut off there, and one outside has no blur.
        let low = Rectangle::new((2400, 1000).into(), (440, 700).into());
        let (shown, piece) = part_of(geo, src, Some(low), 1.5).unwrap();
        assert_eq!((shown.size.w, shown.size.h), (240, 660));
        assert_eq!((piece.size.w, piece.size.h), (160.0, 440.0));
        let away = Rectangle::new((2560, 0).into(), (440, 700).into());
        assert_eq!(part_of(geo, src, Some(away), 1.5), None);
    }

    #[test]
    fn the_guard_halves_the_strength() {
        assert_eq!(guarded_strength(5, GuardLevel::Full), 5);
        assert_eq!(guarded_strength(5, GuardLevel::Reduced), 3);
        assert_eq!(guarded_strength(10, GuardLevel::Reduced), 5);
        assert_eq!(guarded_strength(1, GuardLevel::Reduced), 1);
    }

    #[test]
    fn namespaces() {
        let cfg = BlurCfg::default();
        let thr = mask_ramp(cfg.transparency);
        assert_eq!(
            surface_mask(&cfg, "workspace-bar:top", Layer::Top),
            Some(thr)
        );
        assert_eq!(
            surface_mask(&cfg, "workspace-dash:dock", Layer::Overlay),
            Some(thr)
        );
        assert_eq!(
            surface_mask(&cfg, "workspace-grid", Layer::Overlay),
            Some(thr)
        );
        assert_eq!(
            surface_mask(&cfg, "workspace-notifications", Layer::Top),
            Some(thr)
        );
        assert_eq!(
            surface_mask(&cfg, "workspace-launcher", Layer::Overlay),
            Some(thr)
        );
        assert_eq!(
            surface_mask(&cfg, "workspace-magic", Layer::Overlay),
            Some(thr)
        );
        // A desktop widget, on the Bottom layer only.
        assert_eq!(
            surface_mask(&cfg, "workspace-widget:weather", Layer::Bottom),
            Some(thr)
        );
        for layer in [Layer::Background, Layer::Top, Layer::Overlay] {
            assert_eq!(surface_mask(&cfg, "workspace-widget:weather", layer), None);
        }
        assert_eq!(
            surface_mask(&cfg, "xworkspace-widget:a", Layer::Bottom),
            None
        );
        // Never the lower layers, other clients, or the excluded shell surfaces.
        assert_eq!(surface_mask(&cfg, "workspace-bar:top", Layer::Bottom), None);
        assert_eq!(
            surface_mask(&cfg, "workspace-bar:top", Layer::Background),
            None
        );
        assert_eq!(surface_mask(&cfg, "waybar", Layer::Top), None);
        assert_eq!(surface_mask(&cfg, "xworkspace-bar:top", Layer::Top), None);
        assert_eq!(surface_mask(&cfg, "workspace-shot", Layer::Overlay), None);
        assert_eq!(
            surface_mask(&cfg, "workspace-prompt-abc", Layer::Overlay),
            None
        );
        assert_eq!(
            surface_mask(&cfg, "workspace-wallpaper:DP-1", Layer::Top),
            None
        );
        assert_eq!(
            surface_mask(&cfg, "workspace-edit-hud", Layer::Overlay),
            Some(thr)
        );
        assert_eq!(
            surface_mask(&cfg, "workspace-identify", Layer::Overlay),
            None
        );
        assert_eq!(surface_mask(&cfg, "workspace-grid-x", Layer::Overlay), None);
        assert_eq!(surface_mask(&cfg, "workspace-", Layer::Top), None);
    }

    #[test]
    fn the_system_modal_follows_the_shell_transparency() {
        let cfg = BlurCfg::default();
        assert_eq!(modal_mask(&cfg), Some(mask_ramp(cfg.transparency)));
        let opaque = parse_blur_cfg(&serde_json::json!({ "shell": { "transparency": 0.0 } }));
        assert_eq!(modal_mask(&opaque), None);
        // Its namespace alone gets nothing: only the live modal surface does.
        assert_eq!(
            layer_blur(&cfg, "workspace-prompt-0123456789abcdef", Layer::Overlay),
            None
        );
    }

    #[test]
    fn only_the_wallpapers_popups_get_blur_below_the_top_layer() {
        let cfg = BlurCfg::default();
        let thr = mask_ramp(cfg.transparency);
        // The wallpaper's popups (the desktop Stack popover, the icon menus).
        assert_eq!(
            layer_blur(&cfg, "workspace-wallpaper:DP-1", Layer::Background),
            Some((thr, false))
        );
        assert_eq!(
            layer_blur(&cfg, "workspace-wallpaper:winit", Layer::Background),
            Some((thr, false))
        );
        // The wallpaper surface itself never: popups only.
        assert_eq!(
            surface_mask(&cfg, "workspace-wallpaper:DP-1", Layer::Background),
            None
        );
        // Not on another layer, not another Background or Bottom surface.
        assert_eq!(
            popup_mask(&cfg, "workspace-wallpaper:DP-1", Layer::Bottom),
            None
        );
        assert_eq!(
            popup_mask(&cfg, "workspace-wallpaper:DP-1", Layer::Top),
            None
        );
        assert_eq!(
            popup_mask(&cfg, "workspace-wallpaper:DP-1", Layer::Overlay),
            None
        );
        assert_eq!(
            popup_mask(&cfg, "workspace-wallpaper:", Layer::Background),
            None
        );
        assert_eq!(
            popup_mask(&cfg, "workspace-wallpaper", Layer::Background),
            None
        );
        assert_eq!(
            popup_mask(&cfg, "xworkspace-wallpaper:DP-1", Layer::Background),
            None
        );
        for ns in [
            "workspace-bar:top",
            "workspace-dash:dock",
            "workspace-grid",
            "swaybg",
            "wallpaper",
            "workspace-edit-hud",
        ] {
            for layer in [Layer::Background, Layer::Bottom] {
                assert_eq!(layer_blur(&cfg, ns, layer), None, "{ns} on {layer:?}");
            }
        }
        // Top and Overlay shell surfaces keep blurring themselves too.
        assert_eq!(
            layer_blur(&cfg, "workspace-bar:top", Layer::Top),
            Some((thr, true))
        );
        // An opaque shell (transparency 0) or blur turned down to nothing: no backdrop.
        let opaque = parse_blur_cfg(&serde_json::json!({ "shell": { "transparency": 0.0 } }));
        assert_eq!(
            layer_blur(&opaque, "workspace-wallpaper:DP-1", Layer::Background),
            None
        );
        let see = parse_blur_cfg(&serde_json::json!({ "shell": { "transparency": 0.6 } }));
        assert_eq!(
            popup_mask(&see, "workspace-wallpaper:DP-1", Layer::Background),
            Some(mask_ramp(0.6))
        );
    }

    #[test]
    fn a_bar_can_opt_out_or_set_its_own_mask() {
        let cfg = parse_blur_cfg(&serde_json::json!({
            "shell": { "transparency": 0.0 },
            "bars": [ { "id": "top", "blur": false }, { "id": "dock", "transparency": 0.8 }, { "id": "see", "transparency": 0.3 } ]
        }));
        assert_eq!(surface_mask(&cfg, "workspace-bar:top", Layer::Top), None);
        assert_eq!(
            surface_mask(&cfg, "workspace-dash:top", Layer::Top),
            None,
            "the dash form of the same bar"
        );
        assert_eq!(
            surface_mask(&cfg, "workspace-bar:dock", Layer::Top),
            Some(mask_ramp(0.8))
        );
        // Transparency 0 is an opaque body: nothing to blur behind it.
        assert_eq!(surface_mask(&cfg, "workspace-bar:other", Layer::Top), None);
        assert_eq!(surface_mask(&cfg, "workspace-grid", Layer::Overlay), None);
        assert_eq!(
            surface_mask(&cfg, "workspace-bar:see", Layer::Top),
            Some(mask_ramp(0.3)),
            "a bar's own transparency wins"
        );
        let opaque_bar =
            parse_blur_cfg(&serde_json::json!({ "bars": [ { "id": "top", "transparency": 0 } ] }));
        assert_eq!(
            surface_mask(&opaque_bar, "workspace-bar:top", Layer::Top),
            None
        );
        assert!(surface_mask(&opaque_bar, "workspace-grid", Layer::Overlay).is_some());
    }

    #[test]
    fn the_mask_takes_bodies_and_leaves_shadows() {
        // Bodies are drawn at 1 - transparency (0.92 or more while blur is off);
        // the popover shadow peaks at 0.14. Every setting keeps the shadow under
        // the ramp and the body over it.
        for i in 0..=80 {
            let t = i as f32 / 100.0;
            let (from, to) = mask_ramp(t);
            assert!(
                from > SHADOW_MAX,
                "the shadow gets no blur at transparency {t}"
            );
            assert!(from < to, "a ramp, not a step, at transparency {t}");
            assert!(to <= 1.0 - t, "the body gets full blur at transparency {t}");
        }
        assert_eq!(mask_ramp(5.0), mask_ramp(0.8));
        assert_eq!(mask_ramp(-1.0), mask_ramp(0.0));
    }

    #[test]
    fn software_renderers() {
        assert!(is_software_renderer("llvmpipe (LLVM 17.0.6, 256 bits)"));
        assert!(is_software_renderer("softpipe"));
        assert!(is_software_renderer("Software Rasterizer"));
        assert!(is_software_renderer("Mesa swrast"));
        assert!(is_software_renderer("ANGLE (Google, Vulkan 1.3.0 (SwiftShader Device (Subzero) (0x0000C0DE)), SwiftShader driver-5.0.0)"));
        assert!(
            is_software_renderer(""),
            "an unknown renderer counts as software"
        );
        assert!(!is_software_renderer("SVGA3D; build: RELEASE; LLVM;"));
        assert!(!is_software_renderer(
            "AMD Radeon RX 580 Series (radeonsi, polaris10, LLVM 17.0.6)"
        ));
        assert!(!is_software_renderer("NVIDIA GeForce GTX 1060/PCIe/SSE2"));
    }

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Physical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn redraw_only_for_damage_in_reach() {
        let key = TexKey {
            full: (2560, 1440),
            scale: 1.0f64.to_bits(),
            iterations: 2,
            offset: 4.0f32.to_bits(),
        };
        let bar = [expand(r(0, 0, 2560, 32), 80)];
        let mut stale = Stale::default();
        assert!(must_redraw(None, key, &stale, &bar), "nothing drawn yet");
        assert!(
            !must_redraw(Some(key), key, &stale, &bar),
            "nothing changed"
        );
        // A window changing far below the bar.
        stale.add(&[r(400, 800, 300, 300)]);
        assert!(!must_redraw(Some(key), key, &stale, &bar));
        // A popover opens down there: what changed is now in reach.
        let with_popover = [bar[0], expand(r(450, 700, 300, 200), 80)];
        assert!(must_redraw(Some(key), key, &stale, &with_popover));
        stale.clear();
        assert!(!must_redraw(Some(key), key, &stale, &with_popover));
        // Damage right under the bar.
        stale.add(&[r(10, 40, 10, 10)]);
        assert!(must_redraw(Some(key), key, &stale, &bar));
        stale.clear();
        // A scale, size or strength change.
        let other = TexKey {
            scale: 1.5f64.to_bits(),
            ..key
        };
        assert!(must_redraw(Some(key), other, &stale, &bar));
        let stronger = TexKey {
            iterations: 3,
            ..key
        };
        assert!(must_redraw(Some(key), stronger, &stale, &bar));
    }

    #[test]
    fn stale_damage_folds_into_a_bounding_box() {
        let mut stale = Stale::default();
        for i in 0..100 {
            stale.add(&[r(i * 10, 500, 5, 5)]);
        }
        assert!(stale.rects.len() <= MAX_STALE_RECTS);
        assert!(stale.hits(&[r(0, 500, 1, 1)]));
        assert!(stale.hits(&[r(990, 500, 5, 5)]));
        assert!(!stale.hits(&[r(0, 0, 2000, 400)]));
        stale.add(&[r(0, 0, 0, 0)]);
        assert!(!stale.hits(&[r(0, 0, 1, 1)]), "empty damage is ignored");
    }

    #[test]
    fn the_pixel_budget_keeps_the_front_surfaces() {
        let full = (1000, 1000);
        let screen = r(0, 0, 1000, 1000);
        // A bar and a popover: well inside.
        assert_eq!(
            within_budget([r(0, 0, 1000, 40), r(100, 40, 300, 400)].into_iter(), full),
            2
        );
        // A full-screen grid, a bar, a full-screen spoof and more: two screens' worth.
        let many = std::iter::repeat_n(screen, 32);
        assert_eq!(within_budget(many, full), 2);
        // Off-screen parts do not count; a surface wholly off screen costs nothing.
        assert_eq!(
            within_budget([r(-5000, -5000, 10, 10), screen, screen].into_iter(), full),
            3
        );
        // Absurd geometry cannot overflow the sum.
        assert_eq!(
            within_budget(
                [r(i32::MIN, i32::MIN, i32::MAX, i32::MAX)].into_iter(),
                full
            ),
            1
        );
    }

    #[test]
    fn mirroring_counts_as_a_screen_change() {
        let one = |name: &str| {
            (
                name.to_string(),
                (2560, 1440),
                1.0f64.to_bits(),
                Transform::Normal,
                (0, 0),
                60_000,
            )
        };
        let extended = Screens {
            outputs: vec![one("DP-1"), one("DP-2")],
            mirrors: vec![],
            primary: Some("DP-1".into()),
        };
        let mirrored = Screens {
            mirrors: vec![("DP-2".into(), "DP-1".into())],
            ..extended.clone()
        };
        assert!(
            !screens_changed(None, &extended),
            "the first look is no change"
        );
        // The last screen unplugged, then one like it plugged in: a change each time.
        let none = Screens::default();
        assert!(screens_changed(Some(&extended), &none));
        assert!(screens_changed(Some(&none), &extended));
        assert!(!screens_changed(Some(&extended), &extended.clone()));
        assert!(
            screens_changed(Some(&extended), &mirrored),
            "same modes, now mirrored"
        );
        assert!(screens_changed(Some(&mirrored), &extended));
        let other_primary = Screens {
            primary: Some("DP-2".into()),
            ..extended.clone()
        };
        assert!(
            screens_changed(Some(&extended), &other_primary),
            "same screens, another primary"
        );
        // Another monitor on the same port: another identity.
        let swapped = Screens {
            outputs: vec![one("DP-1/7"), one("DP-2")],
            ..extended.clone()
        };
        assert!(screens_changed(Some(&extended), &swapped));
        // Moved in the layout, or another refresh rate at the same size.
        let moved = Screens {
            outputs: vec![
                one("DP-1"),
                (
                    String::from("DP-2"),
                    (2560, 1440),
                    1.0f64.to_bits(),
                    Transform::Normal,
                    (2560, 0),
                    60_000,
                ),
            ],
            ..extended.clone()
        };
        assert!(screens_changed(Some(&extended), &moved));
        let faster = Screens {
            outputs: vec![
                (
                    String::from("DP-1"),
                    (2560, 1440),
                    1.0f64.to_bits(),
                    Transform::Normal,
                    (0, 0),
                    144_000,
                ),
                one("DP-2"),
            ],
            ..extended.clone()
        };
        assert!(screens_changed(Some(&extended), &faster));
    }

    #[test]
    fn one_blur_unless_something_sits_between() {
        let reach = 80;
        // A popover (index 2) in front of its bar (index 6).
        let popover = (2, expand(r(100, 40, 300, 400), reach));
        let bar = (6, expand(r(0, 0, 2560, 32), reach));
        // The common case: nothing but the two of them, or something between
        // them far from the bar: one blur.
        assert_eq!(split_at(&[popover, bar], std::iter::empty()), None);
        assert_eq!(
            split_at(&[popover, bar], [(4, r(1000, 1000, 50, 50))].into_iter()),
            None
        );
        // Something between them only near the popover, which is in front of
        // it, does not count either.
        let far_bar = (6, expand(r(0, 1400, 2560, 40), reach));
        assert_eq!(
            split_at(&[popover, far_bar], [(4, r(120, 60, 50, 50))].into_iter()),
            None
        );
        // A translucent surface between them, within the bar's reach: the bar
        // gets a blur of its own, split at the back-most such surface.
        assert_eq!(
            split_at(
                &[popover, bar],
                [(3, r(10, 10, 50, 50)), (5, r(500, 20, 50, 50))].into_iter()
            ),
            Some(5)
        );
        // Empty elements never split.
        assert_eq!(
            split_at(&[popover, bar], [(4, r(10, 10, 0, 0))].into_iter()),
            None
        );
    }

    #[test]
    fn a_dock_past_the_edge_splits_nothing() {
        let reach = 542;
        // Super+Space with a hidden dock: the launcher (0) and the bar (2) want
        // blur, and Super starts to bring the dock (1) back between them.
        let targets = [
            (0, expand(r(560, 241, 480, 560), reach)),
            (2, expand(r(6, 6, 1588, 36), reach)),
        ];
        let split = |dock| {
            let between = on_screen([(1, dock)].into_iter(), (1600, 1000));
            split_at(&targets, between.into_iter())
        };
        assert_eq!(split(r(-66, 326, 66, 391)), None);
        assert_eq!(split(r(-65, 326, 66, 391)), Some(1));
    }

    #[test]
    fn a_surface_off_the_screen_does_not_overlap_it() {
        let screen = Rectangle::<i32, Physical>::from_size((2560, 1440).into());
        assert!(overlaps64(r(0, 0, 2560, 32), screen));
        assert!(
            !overlaps64(r(2560, 0, 300, 400), screen),
            "just past the right edge"
        );
        assert!(
            !overlaps64(r(0, -40, 2560, 40), screen),
            "just above the top"
        );
        assert!(
            overlaps64(r(-10, -10, 20, 20), screen),
            "a corner on it counts"
        );
        assert!(!overlaps64(r(i32::MAX - 5, 0, 5, 5), screen));
    }

    #[test]
    fn a_second_blur_belongs_to_its_screen() {
        assert_eq!(screen_of("DP-1"), "DP-1");
        assert_eq!(screen_of(&format!("DP-1{BACK_GROUP}")), "DP-1");
    }

    #[test]
    fn lost_flips_while_blurring_step_the_guard_down() {
        // Three lost flips, all with blur, on a real GPU: overloaded.
        assert!(lost_flips_mean_slow_blur(3, 3, false));
        // Two of three with blur (the last kept blur-free): still taken as overload.
        assert!(lost_flips_mean_slow_blur(2, 3, false));
        assert!(lost_flips_mean_slow_blur(1, 3, false));
        // None of them with blur: something else lost them.
        assert!(!lost_flips_mean_slow_blur(0, 3, false));
        // A virtual GPU never delivers flip events, blur or not.
        assert!(!lost_flips_mean_slow_blur(3, 3, true));
        let mut st = BlurState::default();
        st.flips_lost("DP-1", true);
        assert_eq!(st.guard.level(), GuardLevel::Reduced);
        st.flips_lost("DP-1", true);
        assert_eq!(st.guard.level(), GuardLevel::Off);
        assert_eq!(
            st.guard.force_step(Instant::now()),
            None,
            "nothing below off"
        );
        // When the lost flip's own sample already stepped down, no second step.
        let mut st = BlurState::default();
        st.guard.force_step(Instant::now());
        st.flips_lost("DP-1", false);
        assert_eq!(
            st.guard.level(),
            GuardLevel::Reduced,
            "one step for one lost flip"
        );
        assert!(!st.may_retry(), "but blur is held down");
    }

    #[test]
    fn a_self_paced_screen_keeps_blur_down() {
        let t0 = Instant::now();
        let mut st = BlurState::default();
        st.flips_lost_at("DP-1", t0, true);
        assert_eq!(st.guard.level(), GuardLevel::Reduced);
        assert!(!st.may_retry(), "no retry while the screen self-paces");
        assert!(!st.retry(t0 + RETRY_LONGEST), "however long that takes");
        // Blur work on it within the window: no further step yet.
        st.still_degraded("DP-1", t0 + Duration::from_millis(500));
        assert_eq!(st.guard.level(), GuardLevel::Reduced);
        // Still blurring a window later: off.
        st.still_degraded("DP-1", t0 + GUARD_WINDOW);
        assert_eq!(st.guard.level(), GuardLevel::Off);
        // Other screens are not affected by it, and flips coming back allow a retry.
        st.flips_resumed("DP-1");
        assert!(st.may_retry());
        assert!(st.retry(t0 + RETRY_LONGEST));
        assert_eq!(st.guard.level(), GuardLevel::Full);
    }

    #[test]
    fn halved_opaque_regions_stay_inside_what_is_drawn() {
        // An opaque window at an odd place: its halved opaque area rounds in.
        let geo = r(101, 51, 300, 200);
        let half = halve(geo);
        let opaque = halve_opaque(geo, &[Rectangle::from_size(geo.size)]);
        assert_eq!(opaque.len(), 1);
        let o = opaque[0];
        // Absolute, the region lies inside the halved geometry.
        assert!(half.loc.x + o.loc.x >= half.loc.x && half.loc.y + o.loc.y >= half.loc.y);
        assert!(o.loc.x + o.size.w <= half.size.w && o.loc.y + o.size.h <= half.size.h);
        assert_eq!(
            (half.loc.x + o.loc.x, half.loc.y + o.loc.y),
            (51, 26),
            "ceil of 50.5 and 25.5"
        );
        assert_eq!(
            (
                half.loc.x + o.loc.x + o.size.w,
                half.loc.y + o.loc.y + o.size.h
            ),
            (200, 125),
            "floor of 200.5 and 125.5"
        );
        // A one-pixel strip vanishes rather than growing.
        assert!(halve_opaque(r(1, 0, 10, 10), &[r(3, 0, 1, 10)]).is_empty());
        // Negative positions round inward too.
        let neg = halve_opaque(r(-7, -7, 10, 10), &[Rectangle::from_size((10, 10).into())]);
        let nh = halve(r(-7, -7, 10, 10));
        assert_eq!(
            (
                nh.loc.x + neg[0].loc.x,
                nh.loc.x + neg[0].loc.x + neg[0].size.w
            ),
            (-3, 1)
        );
    }

    #[test]
    fn a_swept_screen_reports_its_dropped_textures() {
        let t0 = Instant::now();
        let mut st = BlurState::default();
        st.outputs.insert(
            "DP-1".into(),
            OutputBlur::new(ContextId::new(), (64, 64), 1.0, t0),
        );
        // Nothing held yet: nothing to clean.
        assert!(!st.sweep(t0, &["DP-1".to_string()]));
        assert!(!st.sweep(t0, &[]), "an entry without textures goes quietly");
        assert!(st.outputs.is_empty());
    }

    #[test]
    fn an_opaque_surface_needs_no_backdrop() {
        let size = Size::<i32, Physical>::from((400, 300));
        assert!(fully_opaque(size, [r(0, 0, 400, 300)].into_iter()));
        assert!(
            fully_opaque(size, [r(0, 0, 400, 150), r(0, 150, 400, 150)].into_iter()),
            "in pieces"
        );
        assert!(
            !fully_opaque(size, [r(0, 0, 400, 299)].into_iter()),
            "one row shows through"
        );
        assert!(!fully_opaque(size, std::iter::empty()));
    }

    #[test]
    fn waiting_fences_of_live_screens_survive_the_sweep() {
        use smithay::backend::renderer::sync::SyncPoint;
        let t0 = Instant::now();
        let mut st = BlurState::default();
        // A skipped live frame's blur (plain key), a capture's, and one of a
        // screen that went away.
        st.capture_fences
            .push_back(("DP-1/1".into(), t0, Work::Redraw, SyncPoint::signaled()));
        st.capture_fences.push_back((
            "capture:DP-1/1".into(),
            t0,
            Work::Redraw,
            SyncPoint::signaled(),
        ));
        st.capture_fences
            .push_back(("HDMI-1/2".into(), t0, Work::Redraw, SyncPoint::signaled()));
        st.sweep(t0, &["DP-1/1".to_string()]);
        let kept: Vec<&str> = st
            .capture_fences
            .iter()
            .map(|(k, _, _, _)| k.as_str())
            .collect();
        assert_eq!(kept, ["DP-1/1", "capture:DP-1/1"]);
        // And once reached, each is charged its time.
        for (_, started, _, sync) in &st.capture_fences {
            assert!(fence_cost(sync.is_reached(), started.elapsed()).is_some());
        }
    }

    #[test]
    fn a_retry_drops_blur_work_still_waiting() {
        use smithay::backend::renderer::sync::SyncPoint;
        let mut st = BlurState::default();
        st.capture_fences.push_back((
            "DP-1/1".into(),
            Instant::now(),
            Work::Redraw,
            SyncPoint::signaled(),
        ));
        st.chain_sync = Some(("DP-1/1".into(), SyncPoint::signaled()));
        st.drop_pending_work();
        assert!(st.capture_fences.is_empty() && st.chain_sync.is_none());
    }

    #[test]
    fn an_odd_width_maps_the_backdrop_where_the_copy_drew_it() {
        // 1365 px: the half-size copy is 683 texels and stands for 1366 px.
        let width = 1365;
        let half = (width + 1) / 2;
        let full = (half * 2) as f64;
        for x in [0, 1, 400, 1364, 1365] {
            // Where the copy put physical x, in its own texture coordinates...
            let in_copy = (x as f64 * 0.5) / half as f64;
            // ...is where the composite reads it.
            assert!((x as f64 / full - in_copy).abs() < 1e-12, "x = {x}");
            // The output width would be off by up to a texel at the edge.
            if x > 0 {
                assert!((x as f64 / width as f64 - in_copy).abs() > 1e-9);
            }
        }
    }

    #[test]
    fn halving_leaves_no_gaps() {
        let a = r(101, 0, 51, 10);
        let b = r(152, 0, 51, 10);
        let (ha, hb) = (halve(a), halve(b));
        assert_eq!(ha.loc.x + ha.size.w, hb.loc.x);
        assert_eq!(halve(r(0, 0, 2560, 1440)), r(0, 0, 1280, 720));
        // Off-screen parts halve too, and the left edge meets the right one.
        let (left, right) = (halve(r(-5, 0, 5, 4)), halve(r(0, 0, 5, 4)));
        assert_eq!(left.loc.x + left.size.w, right.loc.x);
    }

    fn feed(
        g: &mut Guard,
        out: &str,
        start: Instant,
        ms: u64,
        frames: u32,
    ) -> (Instant, Option<GuardLevel>) {
        let mut stepped = None;
        let mut t = start;
        for _ in 0..frames {
            t += Duration::from_millis(16);
            if let Some(l) = g.record(out, t, Duration::from_millis(ms), Work::Redraw) {
                stepped = Some(l);
                break;
            }
        }
        (t, stepped)
    }

    #[test]
    fn the_guard_steps_down_once_per_window() {
        let mut g = Guard::default();
        let t0 = Instant::now();
        // Fast frames: nothing happens.
        let (t, s) = feed(&mut g, "DP-1", t0, 5, 300);
        assert_eq!(s, None);
        assert_eq!(g.level(), GuardLevel::Full);
        // A short burst of slow frames is not sustained.
        let (t, s) = feed(&mut g, "DP-1", t, 30, 20);
        assert_eq!(s, None, "a short burst does not count");
        // Sustained slow frames: one step to Reduced, then a fresh window.
        let (t, s) = feed(&mut g, "DP-1", t, 30, 300);
        assert_eq!(s, Some(GuardLevel::Reduced));
        assert_eq!(g.level(), GuardLevel::Reduced);
        // Fast frames at the reduced level: it stays there, it does not step up.
        let (t, s) = feed(&mut g, "DP-1", t, 5, 300);
        assert_eq!(s, None);
        assert_eq!(g.level(), GuardLevel::Reduced);
        // Slow again: off, and no more steps after that.
        let (t, s) = feed(&mut g, "DP-2", t, 30, 200);
        assert_eq!(s, Some(GuardLevel::Off));
        let (_, s) = feed(&mut g, "DP-2", t, 30, 200);
        assert_eq!(s, None);
        assert_eq!(g.level(), GuardLevel::Off);
        g.reset();
        assert_eq!(g.level(), GuardLevel::Full);
    }

    #[test]
    fn blur_gets_another_try_after_a_slow_time() {
        let mins = |m: u64| Duration::from_secs(60 * m);
        let mut g = Guard::default();
        let mut at = Instant::now();
        assert!(!g.retry(at + mins(600)), "blur is on");
        // Every try fails within seconds, so the next one waits twice as long.
        for wait in [5, 10, 20, 40] {
            g.force_step(at);
            g.force_step(at + Duration::from_secs(2));
            assert_eq!(g.level(), GuardLevel::Off);
            at += Duration::from_secs(2) + mins(wait);
            assert!(!g.retry(at - Duration::from_secs(1)));
            assert!(g.retry(at));
            assert_eq!(g.level(), GuardLevel::Full);
            at += Duration::from_secs(2);
        }
        // This one held for two hours. What is slow now is something new.
        at += mins(120);
        g.force_step(at);
        assert_eq!(g.level(), GuardLevel::Reduced);
        assert!(!g.retry(at + mins(4)));
        assert!(g.retry(at + mins(5)));
        // The waits have grown to a day.
        for _ in 0..12 {
            g.force_step(at);
            at += RETRY_LONGEST;
            assert!(g.retry(at));
        }
        // This try fails at half strength more than an hour after it failed at full.
        g.force_step(at + mins(1));
        at += mins(70);
        g.force_step(at);
        assert_eq!(g.level(), GuardLevel::Off);
        assert!(!g.retry(at + mins(60)));
        at += RETRY_LONGEST;
        assert!(g.retry(at));
        // An hour is what a try has to hold for.
        at += mins(59);
        g.force_step(at);
        assert!(!g.retry(at + mins(60)));
        at += RETRY_LONGEST;
        assert!(g.retry(at));
        at += mins(61);
        g.force_step(at);
        assert!(!g.retry(at + mins(4)));
        assert!(g.retry(at + mins(5)));
        // A saved config starts over, too.
        g.force_step(at + mins(6));
        g.reset();
        g.force_step(at + mins(7));
        assert!(g.retry(at + mins(12)));
        // A card that never manages gets a try a day, not none.
        for _ in 0..40 {
            g.force_step(at);
            at += RETRY_LONGEST;
            assert!(g.retry(at));
        }
    }

    #[test]
    fn flip_cost_counts_missed_vblanks() {
        let ms = Duration::from_millis;
        // 60 Hz, started right after a vblank, flipped at the next one: on time.
        assert_eq!(flip_cost(ms(17), ms(2), 60_000), ms(2));
        // Missed it: a whole interval more.
        assert!(flip_cost(ms(34), ms(2), 60_000) > GUARD_BUDGET);
        // Composing alone took long.
        assert_eq!(flip_cost(ms(17), ms(15), 60_000), ms(15));
        // 144 Hz: two missed vblanks are still inside the budget, three are not.
        assert!(flip_cost(Duration::from_micros(20_800), ms(1), 144_000) <= GUARD_BUDGET);
        assert!(flip_cost(ms(28), ms(1), 144_000) > GUARD_BUDGET);
        // A flip held up for seconds (a screen powering down) is no sample.
        // A flip held up for seconds counts for at most a second.
        assert!(flip_cost(Duration::from_secs(3), ms(2), 60_000) < Duration::from_secs(1));
        // A compose that itself took 400 ms counts in full.
        assert!(flip_cost(ms(420), ms(400), 60_000) >= ms(400));
        // A nonsense refresh rate does not divide by zero.
        let _ = flip_cost(ms(17), ms(1), 0);
        let _ = flip_cost(ms(17), ms(1), -5);
    }

    /// A GPU renderer on the first render node, or `None` (no GPU, as in CI).
    /// A render node needs no seat and touches no display.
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

    /// Raw RGBA rows of a texture, as GL stores them (row 0 first).
    fn read(renderer: &mut GlesRenderer, tex: &GlesTexture) -> Vec<[u8; 4]> {
        use smithay::backend::renderer::ExportMem;
        let size = tex.size();
        let mapping = renderer
            .copy_texture(tex, Rectangle::from_size(size), Fourcc::Abgr8888)
            .unwrap();
        renderer
            .map_texture(&mapping)
            .unwrap()
            .chunks_exact(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect()
    }

    #[test]
    fn the_gl_pipeline_blurs_the_right_way_up() {
        use smithay::backend::renderer::element::solid::SolidColorRenderElement;
        use smithay::backend::renderer::ImportMem;
        let Some(mut renderer) = headless_renderer() else {
            eprintln!("no GPU render node; skipping the GL blur test");
            return;
        };
        if renderer_is_software(&mut renderer) {
            eprintln!("software GL; the blur would be off, skipping");
            return;
        }
        let programs = programs(&mut renderer).expect("the blur shaders compile");
        // A 64x64 screen, red on top, blue below.
        let red = SolidColorRenderElement::new(
            Id::new(),
            r(0, 0, 64, 32),
            CommitCounter::default(),
            [1.0, 0.0, 0.0, 1.0],
            Kind::Unspecified,
        );
        let blue = SolidColorRenderElement::new(
            Id::new(),
            r(0, 32, 64, 32),
            CommitCounter::default(),
            [0.0, 0.0, 1.0, 1.0],
            Kind::Unspecified,
        );
        let scene = [red, blue];
        let (n, offset) = strength_params(1);
        let key = TexKey {
            full: (64, 64),
            scale: 1.0f64.to_bits(),
            iterations: n,
            offset: offset.to_bits(),
        };
        let tex = draw_blur(
            &mut renderer,
            &programs.passes,
            &scene,
            1.0,
            key,
            offset,
            None,
        )
        .expect("the blur draws");
        assert_eq!(tex.full, (64, 64).into());
        assert_eq!(tex.levels.len(), n as usize);
        let level1 = tex.levels[0].0.clone();
        assert_eq!(level1.size(), (16, 16).into());
        let px = read(&mut renderer, &level1);
        let row = |y: usize| px[y * 16 + 8];
        // GL row 0 holds the top of the screen, at every level.
        assert!(
            row(0)[0] > 200 && row(0)[2] < 50,
            "top is red: {:?}",
            row(0)
        );
        assert!(
            row(15)[2] > 200 && row(15)[0] < 50,
            "bottom is blue: {:?}",
            row(15)
        );
        // Either side of the edge takes some of the other colour.
        assert!(
            row(7)[2] > 8 && row(8)[0] > 8,
            "the edge is blurred: {:?} {:?}",
            row(7),
            row(8)
        );

        // The composite over a surface that draws only its left half, once from
        // a plain buffer and once from a y-inverted one (as GL clients may send).
        let mut mask = vec![0u8; 64 * 64 * 4];
        for y in 0..64 {
            for x in 0..32 {
                mask[(y * 64 + x) * 4 + 3] = 255;
            }
        }
        for y_inverted in [false, true] {
            let mask = renderer
                .import_memory(&mask, Fourcc::Abgr8888, (64, 64).into(), y_inverted)
                .unwrap();
            assert_eq!(mask.is_y_inverted(), y_inverted);
            let (from, to) = mask_ramp(0.25);
            let backdrop = BlurElement {
                id: Id::new(),
                commit: CommitCounter::default(),
                geo: r(0, 0, 64, 64),
                mask,
                src: Rectangle::from_size((64.0, 64.0).into()),
                alpha: 1.0,
                blur: level1.clone(),
                program: programs.composite.clone(),
                blur_rect: [0.0, 0.0, 1.0, 1.0],
                clip: [0.0, 0.0, 1.0, 1.0],
                halfpixel: [0.5 / 16.0, 0.5 / 16.0],
                offset,
                mask_range: [from, to],
                y_inverted,
                partial: None,
            };
            let mut out = texture(&mut renderer, 64, 64).unwrap();
            {
                let mut target = renderer.bind(&mut out).unwrap();
                let mut tracker = OutputDamageTracker::new((64, 64), 1.0, Transform::Normal);
                tracker
                    .render_output(
                        &mut renderer,
                        &mut target,
                        0,
                        &[backdrop],
                        [0.0, 0.0, 0.0, 0.0],
                    )
                    .unwrap();
            }
            let px = read(&mut renderer, &out);
            let at = |x: usize, y: usize| px[y * 64 + x];
            assert!(
                at(8, 2)[0] > 200 && at(8, 2)[3] == 255,
                "blurred red top left ({y_inverted}): {:?}",
                at(8, 2)
            );
            assert!(
                at(8, 61)[2] > 200 && at(8, 61)[3] == 255,
                "blurred blue bottom left ({y_inverted}): {:?}",
                at(8, 61)
            );
            assert_eq!(at(48, 2)[3], 0, "no blur where the surface draws nothing");
            assert_eq!(at(48, 61)[3], 0);
        }

        // A screen that goes away reports its textures dropped, for cleanup.
        let mut st = BlurState::default();
        let mut entry = OutputBlur::new(renderer.context_id(), (64, 64), 1.0, Instant::now());
        entry.tex = Some(tex);
        st.outputs.insert("DP-1".into(), entry);
        assert!(st.texture_bytes() > 0);
        assert!(st.sweep(Instant::now(), &[]));
        assert_eq!(st.texture_bytes(), 0);
        renderer.cleanup_texture_cache().unwrap();
    }

    #[test]
    fn client_geometry_cannot_overflow() {
        let huge = r(i32::MAX - 10, i32::MIN + 5, i32::MAX, i32::MAX);
        let h = halve(huge);
        assert!(h.size.w >= 0 && h.size.h >= 0);
        let e = expand(huge, 600);
        assert_eq!(e.size.w, i32::MAX);
        assert!(!sane(huge));
        assert!(!sane(Rectangle::<i32, Logical>::new(
            (1_500_000_000, 0).into(),
            (1_500_000_000, 1).into()
        )));
        assert!(!sane(r(i32::MIN, 0, 10, 10)));
        assert!(sane(r(-100, 0, 2560, 1440)));
    }

    #[test]
    fn blur_active_needs_every_screen_to_blur() {
        let mut capable = HashMap::new();
        assert!(
            !blur_active(true, GuardLevel::Full, &capable),
            "nothing drawn yet"
        );
        capable.insert("DP-2".to_string(), None);
        assert!(
            !blur_active(true, GuardLevel::Full, &capable),
            "no backdrop drawn anywhere yet"
        );
        capable.insert("DP-1".to_string(), Some(true));
        assert!(
            blur_active(true, GuardLevel::Full, &capable),
            "a screen without shell surfaces does not count"
        );
        assert!(blur_active(true, GuardLevel::Reduced, &capable));
        assert!(!blur_active(true, GuardLevel::Off, &capable));
        assert!(!blur_active(false, GuardLevel::Full, &capable));
        // One software and one hardware screen: a steady false, whichever drew last.
        capable.insert("HDMI-1".to_string(), Some(false));
        assert!(!blur_active(true, GuardLevel::Full, &capable));
        // The software screen unplugged: true again.
        capable.remove("HDMI-1");
        assert!(blur_active(true, GuardLevel::Full, &capable));
    }

    #[test]
    fn textures_expire_only_when_unused() {
        let t0 = Instant::now();
        let mut st = BlurState::default();
        let mut o = OutputBlur::new(ContextId::new(), (64, 64), 1.0, t0);
        o.last_redraw = t0;
        st.outputs.insert("DP-1".into(), o);
        // Still showing a blurred surface, no scene copy: nothing to time.
        assert_eq!(st.next_expiry(), None);
        assert!(!st.expire(t0 + IDLE_FREE * 10));
        assert!(
            st.outputs.contains_key("DP-1"),
            "a still desktop keeps its blur"
        );
        // The blurred surface went: the textures go IDLE_FREE later, not before.
        st.outputs.get_mut("DP-1").unwrap().in_use = false;
        assert_eq!(st.next_expiry(), Some(t0 + IDLE_FREE));
        st.expire(t0 + IDLE_FREE / 2);
        assert!(st.outputs.contains_key("DP-1"));
        st.expire(t0 + IDLE_FREE);
        assert!(!st.outputs.contains_key("DP-1"));
        assert_eq!(st.next_expiry(), None, "nothing left, no timer");
    }

    #[test]
    fn slow_frames_at_a_low_rate_still_trip_the_guard() {
        // 200 ms blur frames come at five a second: they must still count.
        let mut g = Guard::default();
        let mut t = Instant::now();
        let mut stepped = None;
        for _ in 0..20 {
            t += Duration::from_millis(200);
            stepped = stepped.or(g.record("DP-1", t, Duration::from_millis(200), Work::Redraw));
        }
        assert_eq!(stepped, Some(GuardLevel::Reduced));
    }

    #[test]
    fn a_400_ms_compose_trips_the_guard() {
        let mut g = Guard::default();
        let mut t = Instant::now();
        let mut stepped = None;
        for _ in 0..6 {
            t += Duration::from_millis(420);
            let cost = flip_cost(
                Duration::from_millis(420),
                Duration::from_millis(400),
                60_000,
            );
            stepped = stepped.or(g.record("DP-1", t, cost, Work::Redraw));
        }
        assert_eq!(stepped, Some(GuardLevel::Reduced));
    }

    #[test]
    fn slow_gpu_flips_trip_the_guard_and_one_stall_does_not() {
        // 300 ms from start to flip, 2 ms to compose: the GPU is the slow part.
        let mut g = Guard::default();
        let mut t = Instant::now();
        let mut stepped = None;
        for _ in 0..8 {
            t += Duration::from_millis(300);
            let cost = flip_cost(Duration::from_millis(300), Duration::from_millis(2), 60_000);
            stepped = stepped.or(g.record("DP-1", t, cost, Work::Redraw));
        }
        assert_eq!(stepped, Some(GuardLevel::Reduced));
        // A healthy screen with one 2 s stall among its frames does not.
        let mut g = Guard::default();
        let mut t = Instant::now();
        for i in 0..240 {
            t += Duration::from_millis(16);
            let latency = if i == 100 {
                Duration::from_secs(2)
            } else {
                Duration::from_millis(16)
            };
            assert_eq!(
                g.record(
                    "DP-1",
                    t,
                    flip_cost(latency, Duration::from_millis(2), 60_000),
                    Work::Redraw
                ),
                None
            );
        }
        // Nor does a stall alone.
        let mut g = Guard::default();
        assert_eq!(
            g.record(
                "DP-1",
                Instant::now(),
                flip_cost(Duration::from_secs(2), Duration::from_millis(2), 60_000),
                Work::Redraw
            ),
            None
        );
    }

    #[test]
    fn a_flip_the_watchdog_gives_up_on_still_counts() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        assert_eq!(flip_sample(None, t0, 60_000), None);
        // A 300 ms GPU-bound blur flip, timed when the 170 ms watchdog fires
        // late or when the real event comes: over budget either way.
        let (cost, work) =
            flip_sample(Some((t0, ms(2), Work::Redraw)), t0 + ms(300), 60_000).unwrap();
        assert!(cost > GUARD_BUDGET);
        assert_eq!(work, Work::Redraw);
        let (cost, _) =
            flip_sample(Some((t0, ms(2), Work::Composite)), t0 + ms(170), 60_000).unwrap();
        assert!(cost > GUARD_BUDGET);
        // Repeated, they trip the guard.
        let mut g = Guard::default();
        let mut stepped = None;
        for i in 1..=8u32 {
            let start = t0 + ms(300) * (i - 1);
            let (cost, work) =
                flip_sample(Some((start, ms(2), Work::Redraw)), start + ms(300), 60_000).unwrap();
            stepped = stepped.or(g.record("DP-1", start + ms(300), cost, work));
        }
        assert_eq!(stepped, Some(GuardLevel::Reduced));
        // A flip stuck for seconds counts for at most a second.
        let (cost, _) = flip_sample(
            Some((t0, ms(2), Work::Redraw)),
            t0 + Duration::from_secs(5),
            60_000,
        )
        .unwrap();
        assert!(cost < Duration::from_secs(1));
    }

    #[test]
    fn a_composite_only_flood_cannot_hide_slow_redraws() {
        // One 40 ms redraw, then two 1 ms composites, over and over at 60 fps:
        // the all-frames median stays under budget, the redraw one does not.
        let mut g = Guard::default();
        let mut t = Instant::now();
        let mut stepped = None;
        for i in 0..180 {
            t += Duration::from_millis(16);
            let (took, work) = if i % 3 == 0 {
                (Duration::from_millis(40), Work::Redraw)
            } else {
                (Duration::from_millis(1), Work::Composite)
            };
            stepped = stepped.or(g.record("DP-1", t, took, work));
        }
        assert_eq!(stepped, Some(GuardLevel::Reduced));
        // Cheap steady frames of both kinds do not.
        let mut g = Guard::default();
        let mut t = Instant::now();
        for i in 0..300 {
            t += Duration::from_millis(16);
            let work = if i % 3 == 0 {
                Work::Redraw
            } else {
                Work::Composite
            };
            assert_eq!(g.record("DP-1", t, Duration::from_millis(3), work), None);
        }
    }

    #[test]
    fn clustered_redraws_do_not_borrow_a_later_frames_span() {
        // Three 40 ms redraws in 50 ms, then a cheap composite a second later:
        // the redraws span 32 ms, not a second, so that is no sustained slowness.
        let mut g = Guard::default();
        let t = Instant::now();
        for i in 0..3 {
            assert_eq!(
                g.record(
                    "DP-1",
                    t + Duration::from_millis(16 * i),
                    Duration::from_millis(40),
                    Work::Redraw
                ),
                None
            );
        }
        assert_eq!(
            g.record(
                "DP-1",
                t + Duration::from_millis(1100),
                Duration::from_millis(1),
                Work::Composite
            ),
            None
        );
    }

    #[test]
    fn blur_frames_rotating_over_screens_trip_the_guard() {
        // 450 ms blur redraws every 500 ms, taking turns on three screens: no
        // screen alone sees enough, together they take 90% of the time.
        let mut g = Guard::default();
        let mut t = Instant::now();
        let mut stepped = None;
        for i in 0..12 {
            t += Duration::from_millis(500);
            let out = ["DP-1", "DP-2", "HDMI-1"][i % 3];
            stepped = stepped.or(g.record(out, t, Duration::from_millis(450), Work::Redraw));
        }
        assert_eq!(stepped, Some(GuardLevel::Reduced));
        // Three healthy screens at 60 fps each do not.
        let mut g = Guard::default();
        let mut t = Instant::now();
        for i in 0..600 {
            t += Duration::from_millis(5);
            let out = ["DP-1", "DP-2", "HDMI-1"][i % 3];
            assert_eq!(
                g.record(out, t, Duration::from_millis(3), Work::Composite),
                None
            );
        }
    }

    #[test]
    fn an_unread_capture_costs_what_the_gpu_took() {
        let ms = Duration::from_millis;
        // Checked every few milliseconds: done at 6 ms costs 6 ms, the
        // GPU time included, not only the CPU's submission.
        assert_eq!(fence_cost(false, ms(4)), None, "still running");
        assert_eq!(fence_cost(true, ms(6)), Some(ms(6)));
        // A sync point that never comes costs the cap, and the checks stop.
        assert_eq!(
            fence_cost(false, Duration::from_secs(1)),
            Some(FLIP_SAMPLE_MAX)
        );
        assert_eq!(
            fence_cost(true, Duration::from_secs(5)),
            Some(FLIP_SAMPLE_MAX)
        );
    }

    #[test]
    fn capture_blur_counts_toward_the_guard() {
        // A screencast forcing 450 ms capture-only blur redraws every half
        // second, on top of cheap live frames: the all-screens share sees it.
        let mut st = BlurState::default();
        let mut t = Instant::now();
        let mut stepped = false;
        for _ in 0..8 {
            t += Duration::from_millis(500);
            stepped |= st
                .guard
                .record("DP-1", t, Duration::from_millis(2), Work::Composite)
                .is_some();
            stepped |= st
                .guard
                .record("capture:DP-1", t, Duration::from_millis(450), Work::Redraw)
                .is_some();
        }
        assert!(stepped);
        assert_ne!(st.guard.level(), GuardLevel::Full);
    }

    #[test]
    fn frames_that_hog_the_time_trip_the_guard() {
        // 13 ms frames back to back: each under budget, together over 80% of
        // the window.
        let mut g = Guard::default();
        let mut t = Instant::now();
        let mut stepped = None;
        for _ in 0..200 {
            t += Duration::from_millis(13);
            stepped = stepped.or(g.record("DP-1", t, Duration::from_millis(13), Work::Composite));
        }
        assert_eq!(stepped, Some(GuardLevel::Reduced));
    }

    #[test]
    fn two_frames_of_most_of_a_second_trip_the_guard() {
        let mut g = Guard::default();
        let t = Instant::now();
        assert_eq!(
            g.record("DP-1", t, Duration::from_millis(900), Work::Redraw),
            None,
            "one frame under a second alone does not"
        );
        assert_eq!(
            g.record(
                "DP-1",
                t + Duration::from_millis(900),
                Duration::from_millis(900),
                Work::Redraw
            ),
            Some(GuardLevel::Reduced)
        );
        // A frame of 1.5 s steps down at once.
        let mut g = Guard::default();
        assert_eq!(
            g.record("DP-1", t, Duration::from_millis(1500), Work::Redraw),
            Some(GuardLevel::Reduced)
        );
    }

    #[test]
    fn frames_longer_than_the_window_trip_the_guard() {
        // 2.5 s blur frames: no two share a window, and still each counts.
        let mut g = Guard::default();
        let mut t = Instant::now();
        let mut steps = Vec::new();
        for _ in 0..3 {
            t += Duration::from_millis(2500);
            steps.extend(g.record("DP-1", t, Duration::from_millis(2500), Work::Redraw));
        }
        assert_eq!(steps, vec![GuardLevel::Reduced, GuardLevel::Off]);
    }

    #[test]
    fn a_couple_of_slow_frames_do_not_trip_the_guard() {
        let mut g = Guard::default();
        let t = Instant::now();
        // Two slow frames, two seconds apart, and nothing else.
        assert_eq!(
            g.record("DP-1", t, Duration::from_millis(40), Work::Redraw),
            None
        );
        assert_eq!(
            g.record(
                "DP-1",
                t + Duration::from_millis(1900),
                Duration::from_millis(40),
                Work::Redraw
            ),
            None
        );
        // A burst of slow frames in a short stretch is not sustained either.
        let mut g = Guard::default();
        for i in 0..10 {
            assert_eq!(
                g.record(
                    "DP-1",
                    t + Duration::from_millis(16 * i),
                    Duration::from_millis(40),
                    Work::Redraw
                ),
                None
            );
        }
    }
}
