//! The session intro: the "Workspace" word the Core plays once at login.
//!
//! `shell.intro` in config.json picks a style (wordmark, letters, switcher or
//! sweep) and a timing (none, immediate or after-wake, see CONFIG.md). While
//! the intro runs, every screen is covered in the compositor's clear colour and
//! the word plays on the primary screen. When it ends the cover lifts: the
//! wallpaper entry starts (`crate::scene`), `Core1.IntroActive` turns false and
//! the bars slide in.
//!
//! "After wake" exists because a monitor that just took a new mode shows
//! nothing for a while; an intro that starts on the first frame plays to a
//! dark screen. It holds the cover for [`WAKE_HOLD`] after the primary screen's
//! modeset, then plays.
//!
//! The time functions are ports of `desktop/workspace-intro/intro.js` with the same
//! numbers, so the Settings preview matches. The word is rasterized once per
//! intro, at the largest size a style draws it, and every frame only moves,
//! scales and fades those textures. Positions stay fractional: a quad's source
//! rectangle shifts by the sub-pixel remainder instead of snapping the glyphs
//! to whole pixels, which reads as jitter when text moves slowly. The textures
//! are freed when the cover lifts.

use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::{ImportMem, Renderer};
use smithay::utils::{Buffer, Physical, Point, Rectangle, Scale, Size, Transform};

// --- config ---------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Style {
    Wordmark,
    Letters,
    Switcher,
    Sweep,
}

impl Style {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "wordmark" => Self::Wordmark,
            "letters" => Self::Letters,
            "switcher" => Self::Switcher,
            "sweep" => Self::Sweep,
            _ => return None,
        })
    }

    /// The style's length, exit included (intro.js `STYLE_MS`).
    pub fn ms(self) -> f64 {
        match self {
            Self::Wordmark => 1600.0,
            Self::Letters => 2000.0,
            Self::Switcher => 2400.0,
            Self::Sweep => 3000.0,
        }
    }

    pub fn duration(self) -> Duration {
        Duration::from_millis(self.ms() as u64)
    }

    /// When the startup sound starts, so that its loudest note falls on the
    /// moment the whole word is lit.
    fn sound_ms(self) -> f64 {
        const LOUDEST: f64 = 740.0;
        let lit: f64 = match self {
            Self::Wordmark => 450.0,
            Self::Letters => 1300.0,
            Self::Switcher => SWITCHER_TRAVEL,
            Self::Sweep => SWEEP_TRAVEL_END,
        };
        (lit - LOUDEST).max(0.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timing {
    /// No intro: the desktop comes up as soon as its parts map.
    None,
    /// Play on the first frame.
    Immediate,
    /// Hold the screen dark until [`WAKE_HOLD`] after the primary screen's
    /// modeset, then play. Without a modeset this is `Immediate`.
    AfterWake,
}

impl Timing {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "none" => Self::None,
            "immediate" => Self::Immediate,
            "after-wake" => Self::AfterWake,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntroCfg {
    pub style: Style,
    pub timing: Timing,
}

impl Default for IntroCfg {
    fn default() -> Self {
        Self {
            style: Style::Sweep,
            timing: Timing::AfterWake,
        }
    }
}

/// `shell.intro` from a parsed config. A missing or wrong value falls back to
/// its default on its own; the other key still applies.
pub fn parse_cfg(doc: &serde_json::Value) -> IntroCfg {
    let intro = doc.get("shell").and_then(|s| s.get("intro"));
    let key = |k: &str| intro.and_then(|i| i.get(k)).and_then(|v| v.as_str());
    let d = IntroCfg::default();
    IntroCfg {
        style: key("style").and_then(Style::parse).unwrap_or(d.style),
        timing: key("timing").and_then(Timing::parse).unwrap_or(d.timing),
    }
}

/// `WORKSPACE_CORE_RELAUNCH`: the session loop sets it to "1" when it starts
/// the Core again after a crash (desktop/session/workspace-systemd-session.sh,
/// desktop/dev-supervisor.sh). The user was already at their desktop, so the
/// relaunch skips the intro. Anything else, unset included, is a first start.
pub fn is_relaunch(value: Option<&str>) -> bool {
    value.map(str::trim) == Some("1")
}

/// The intro settings the session starts with. A config that fails to read
/// gives the defaults: the intro plays once, before anything could be fixed.
pub fn read_cfg() -> IntroCfg {
    match crate::shellcfg::read_doc() {
        crate::shellcfg::ConfigDoc::Parsed(doc) => parse_cfg(&doc),
        _ => IntroCfg::default(),
    }
}

// --- clock ----------------------------------------------------------------------

/// How long after-wake keeps the screen dark after the primary screen's modeset.
pub const WAKE_HOLD: Duration = Duration::from_millis(1500);
/// When nothing has drawn on the primary screen by now, lift the cover anyway.
pub const BACKSTOP: Duration = Duration::from_secs(10);
/// A screen that keeps changing its mode keeps moving the hold; the cover
/// lifts this long after the Core started regardless.
pub const BACKSTOP_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    /// The cover is up; the primary screen has not drawn yet.
    Waiting,
    /// After-wake: dark until `until`, then play.
    Holding {
        until: Instant,
    },
    Playing {
        since: Instant,
    },
    /// The cover is gone (or never went up).
    Lifted {
        at: Instant,
    },
}

#[derive(Debug)]
pub struct IntroClock {
    pub cfg: IntroCfg,
    pub phase: Phase,
    /// `WORKSPACE_ANIMATION_SCALE`: the hold and the word run this many times
    /// slower, so a screenshot can sample them.
    slow: f64,
    /// When the Core started; [`BACKSTOP_LIMIT`] counts from here.
    born: Instant,
    /// The end of the intro the backstop last waited for.
    backstop_end: Option<Instant>,
    /// The startup sound has started.
    sounded: bool,
}

impl IntroClock {
    /// `skip` (reduced animations, or a relaunch after a crash, see
    /// [`is_relaunch`]) skips the intro like `Timing::None`.
    pub fn new(cfg: IntroCfg, skip: bool, now: Instant) -> Self {
        let phase = if skip || cfg.timing == Timing::None {
            Phase::Lifted { at: now }
        } else {
            Phase::Waiting
        };
        Self {
            cfg,
            phase,
            slow: 1.0,
            born: now,
            backstop_end: None,
            sounded: false,
        }
    }

    /// Run the hold and the word `slow` times slower (a debugging aid).
    pub fn slowed(mut self, slow: f64) -> Self {
        if slow.is_finite() && slow > 0.0 {
            self.slow = slow;
        }
        self
    }

    fn hold(&self) -> Duration {
        WAKE_HOLD.mul_f64(self.slow)
    }

    fn length(&self) -> Duration {
        self.cfg.style.duration().mul_f64(self.slow)
    }

    /// The cover is up: hide everything under it, the cursor too.
    pub fn covers(&self) -> bool {
        !matches!(self.phase, Phase::Lifted { .. })
    }

    /// The word is animating and needs a frame every vblank.
    pub fn animating(&self) -> bool {
        matches!(self.phase, Phase::Playing { .. })
    }

    pub fn lifted_at(&self) -> Option<Instant> {
        match self.phase {
            Phase::Lifted { at } => Some(at),
            _ => None,
        }
    }

    /// Milliseconds into the style, while it plays.
    pub fn play_ms(&self, now: Instant) -> Option<f64> {
        match self.phase {
            Phase::Playing { since } => {
                Some(now.saturating_duration_since(since).as_secs_f64() * 1000.0 / self.slow)
            }
            _ => None,
        }
    }

    /// True once, when the startup sound is due.
    pub fn sound_due(&mut self, now: Instant) -> bool {
        let due = !self.sounded
            && self
                .play_ms(now)
                .is_some_and(|ms| ms >= self.cfg.style.sound_ms());
        self.sounded |= due;
        due
    }

    /// The primary screen queued a frame at `now`; `modeset` says that frame
    /// changed its mode. Returns the moment a hold ends when this started or
    /// moved one, so the caller can wake the loop then.
    pub fn note_primary_frame(&mut self, now: Instant, modeset: bool) -> Option<Instant> {
        match self.phase {
            Phase::Waiting if modeset && self.cfg.timing == Timing::AfterWake => {
                let until = now + self.hold();
                self.phase = Phase::Holding { until };
                Some(until)
            }
            Phase::Waiting => {
                self.phase = Phase::Playing { since: now };
                None
            }
            // A second modeset (a saved profile applied late) wakes the screen again.
            Phase::Holding { until } if modeset && now + self.hold() > until => {
                let until = now + self.hold();
                self.phase = Phase::Holding { until };
                Some(until)
            }
            _ => None,
        }
    }

    /// Advance the phase to `now`. True when this call lifted the cover.
    pub fn tick(&mut self, now: Instant) -> bool {
        if let Phase::Holding { until } = self.phase {
            if now >= until {
                self.phase = Phase::Playing { since: until };
            }
        }
        if let Phase::Playing { since } = self.phase {
            let end = since + self.length();
            if now >= end {
                self.phase = Phase::Lifted { at: end.min(now) };
                return true;
            }
        }
        false
    }

    /// Lift the cover now. True when it was up.
    pub fn lift(&mut self, now: Instant) -> bool {
        if self.covers() {
            self.phase = Phase::Lifted { at: now };
            true
        } else {
            false
        }
    }

    /// The backstop timer fired. Lifts when the primary screen never drew.
    /// While a hold or the word is still running it asks to fire again once
    /// they should have ended, and again each time a later modeset moved that
    /// end. It lifts when the end did not move, and at [`BACKSTOP_LIMIT`]
    /// whatever the phase.
    pub fn backstop(&mut self, now: Instant) -> (bool, Option<Duration>) {
        let lifted = self.tick(now);
        let end = match self.phase {
            Phase::Holding { until } => Some(until + self.length()),
            Phase::Playing { since } => Some(since + self.length()),
            _ => None,
        };
        let limit = self.born + BACKSTOP_LIMIT.mul_f64(self.slow);
        match end {
            Some(end) if now < limit && self.backstop_end.is_none_or(|armed| end > armed) => {
                self.backstop_end = Some(end);
                let at = (end + Duration::from_millis(500)).min(limit);
                (lifted, Some(at.saturating_duration_since(now)))
            }
            _ => (lifted | self.lift(now), None),
        }
    }
}

// --- the time functions (intro.js) ----------------------------------------------

fn clamp01(x: f64) -> f64 {
    if x.is_nan() {
        0.0
    } else {
        x.clamp(0.0, 1.0)
    }
}

fn ease_out(x: f64) -> f64 {
    1.0 - (1.0 - clamp01(x)).powi(3)
}

fn ease_in_out(x: f64) -> f64 {
    let c = clamp01(x);
    if c < 0.5 {
        4.0 * c * c * c
    } else {
        1.0 - (-2.0 * c + 2.0).powi(3) / 2.0
    }
}

/// Ease-out with a small overshoot, for the switcher square's arrival.
fn ease_out_back(x: f64, k: f64) -> f64 {
    let c = clamp01(x) - 1.0;
    1.0 + (k + 1.0) * c * c * c + k * c * c
}

fn stagger(t: f64, i: usize, n: usize, overlap: f64) -> f64 {
    let span = 1.0 / (n as f64 - (n as f64 - 1.0) * overlap);
    let start = i as f64 * span * (1.0 - overlap);
    clamp01((t - start) / span)
}

/// Every style fades out over its last `len` milliseconds.
fn exit_alpha(ms: f64, total: f64, len: f64) -> f64 {
    1.0 - ease_in_out((ms - (total - len)) / len)
}

pub const FG: [f64; 3] = [214.0 / 255.0, 212.0 / 255.0, 224.0 / 255.0];
pub const ACCENT: [f64; 3] = [0.36, 0.55, 0.98];
/// The band's blue-white, `ACCENT` lifted toward white.
pub const TINT: [f64; 3] = [ACCENT[0] + 0.35, ACCENT[1] + 0.3, 1.0];
/// The cover: the compositor's clear colour, so the lift has no step.
pub const COVER: [f32; 4] = [0.1, 0.1, 0.1, 1.0];
pub const WORD: &str = "Workspace";

/// The sweep's beats in ms (intro.js `SWEEP`).
const SWEEP_TRAVEL_END: f64 = 1400.0;
const SWEEP_SETTLE_FROM: f64 = 1000.0;
const SWEEP_SETTLE_TO: f64 = 1900.0;
const SWEEP_LIGHT_OUT: f64 = 1750.0;
const SWEEP_HOLD_TO: f64 = 2400.0;
/// How far the sweep's word grows as it leaves.
pub const SWEEP_GROW: f64 = 0.15;
const SWITCHER_TRAVEL: f64 = 1500.0;

/// The word's layout on the screen, in physical pixels from the screen's
/// top-left corner.
#[derive(Debug, Clone, PartialEq)]
pub struct Geom {
    /// The font size.
    pub size: f64,
    /// The top-left corner of the word's line box.
    pub origin: (f64, f64),
    /// The line box: total advance by ascent plus descent.
    pub box_w: f64,
    pub box_h: f64,
    /// Each letter's pen position (absolute) and advance.
    pub cells: Vec<(f64, f64)>,
}

/// The font size a style draws at on a `w`×`h` screen.
pub fn font_size(style: Style, w: f64, h: f64) -> f64 {
    match style {
        // The wordmark stays a quiet label; the longer styles are the event.
        Style::Wordmark => (h * 0.06).round(),
        _ => (w * 0.085).min(h * 0.18).round(),
    }
}

/// The switcher's square: centre x, top y, size and corner radius.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Square {
    pub cx: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    pub radius: f64,
    pub line: f64,
    pub fade: f64,
}

/// The sweep's band of light: its centre and width on the screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    pub centre: f64,
    pub width: f64,
    pub fade: f64,
}

/// What one frame draws.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frame {
    /// The whole word: alpha and scale about the word's centre.
    pub word: Option<(f64, f64)>,
    /// Single letters: index, vertical offset, alpha.
    pub glyphs: Vec<(usize, f64, f64)>,
    pub square: Option<Square>,
    pub band: Option<Band>,
}

/// The switcher square's fixed size, wide enough for the widest letter.
pub fn square_size(g: &Geom) -> (f64, f64, f64, f64) {
    let pad = g.size * 0.16;
    let widest = g.cells.iter().map(|c| c.1).fold(0.0, f64::max);
    (
        widest + pad * 2.0,
        g.box_h + pad,
        g.size * 0.2,
        (g.size * 0.03).max(1.5),
    )
}

pub fn frame(style: Style, ms: f64, g: &Geom) -> Frame {
    let total = style.ms();
    let n = g.cells.len();
    let mut f = Frame::default();
    match style {
        // An eased fade in, a short rest, an eased fade out.
        Style::Wordmark => {
            let a = ease_out(ms / 450.0) * exit_alpha(ms, total, 450.0);
            if a > 0.0 {
                f.word = Some((a, 1.0));
            }
        }
        // Each letter rises a little and fades in, left to right, over the
        // first 1300 ms; the word then rests until the exit.
        Style::Letters => {
            let out = exit_alpha(ms, total, 450.0);
            let st = ms / 1300.0;
            for i in 0..n {
                let p = ease_out(stagger(st, i, n, 0.55));
                if p > 0.0 {
                    f.glyphs.push((i, (1.0 - p) * g.size * 0.12, p * out));
                }
            }
        }
        // A rounded square travels along the word, lighting each letter it
        // passes, and arrives on the last one with a slight overshoot.
        Style::Switcher => {
            let u = clamp01(ms / SWITCHER_TRAVEL);
            let travel = if u < 0.5 {
                ease_in_out(u)
            } else {
                0.5 + 0.5 * ease_out_back((u - 0.5) * 2.0, 0.6)
            };
            let head = travel * n as f64;
            let out = exit_alpha(ms, total, 400.0);
            for i in 0..n {
                let lit = clamp01(head - i as f64 + 0.85);
                if lit > 0.0 {
                    f.glyphs.push((i, 0.0, ease_out(lit) * out));
                }
            }
            let fade = 1.0 - ease_in_out((ms - SWITCHER_TRAVEL) / 350.0);
            if fade > 0.0 && n >= 2 {
                let pos = (travel * (n - 1) as f64).max(0.0);
                let idx = (pos.floor() as usize).min(n - 2);
                let frac = pos - idx as f64;
                let centre = |c: (f64, f64)| c.0 + c.1 / 2.0;
                let (a, b) = (centre(g.cells[idx]), centre(g.cells[idx + 1]));
                let (w, h, radius, line) = square_size(g);
                f.square = Some(Square {
                    cx: a + (b - a) * frac,
                    y: g.origin.1 - g.size * 0.16 / 2.0,
                    w,
                    h,
                    radius,
                    line,
                    fade,
                });
            }
        }
        // A band of light crosses the dim word, the word settles, rests, then
        // grows a little and fades.
        Style::Sweep => {
            let band = g.box_w * 0.5;
            let pos = ease_in_out(ms / SWEEP_TRAVEL_END);
            let centre = g.origin.0 - band / 2.0 + pos * (g.box_w + band);
            let settle = ease_out((ms - SWEEP_SETTLE_FROM) / (SWEEP_SETTLE_TO - SWEEP_SETTLE_FROM));
            let exit = ease_in_out((ms - SWEEP_HOLD_TO) / (total - SWEEP_HOLD_TO));
            let base = ease_out(ms / 250.0);
            let a = (0.12 + 0.88 * settle) * (1.0 - exit) * base;
            if a > 0.0 {
                f.word = Some((a, 1.0 + SWEEP_GROW * exit));
            }
            if ms < SWEEP_LIGHT_OUT {
                f.band = Some(Band {
                    centre,
                    width: band,
                    fade: 1.0 - settle * 0.85,
                });
            }
        }
    }
    f
}

/// The band's gradient at `u` (0 at its left edge, 1 at its right): how much
/// of it is [`TINT`] rather than white, and its alpha before the fade.
pub fn band_at(u: f64) -> (f64, f64) {
    // (position, tint share, alpha), the stops of intro.js's gradient.
    const STOPS: [(f64, f64, f64); 5] = [
        (0.0, 0.0, 0.0),
        (0.35, 1.0, 0.55),
        (0.5, 0.0, 0.95),
        (0.65, 1.0, 0.55),
        (1.0, 0.0, 0.0),
    ];
    if !(0.0..=1.0).contains(&u) {
        return (0.0, 0.0);
    }
    for w in STOPS.windows(2) {
        let ((p0, m0, a0), (p1, m1, a1)) = (w[0], w[1]);
        if u <= p1 {
            let t = (u - p0) / (p1 - p0);
            return (m0 + (m1 - m0) * t, a0 + (a1 - a0) * t);
        }
    }
    (0.0, 0.0)
}

// --- textures -------------------------------------------------------------------

/// Transparent texels around every texture, so a shifted source rectangle
/// never samples past an edge.
const PAD: i32 = 2;
/// Width of one band slice on the screen, in physical pixels.
const SLICE_PX: i32 = 3;

/// A texture and where the content it shows starts inside it.
#[derive(Debug)]
struct Tex {
    buf: MemoryRenderBuffer,
    w: i32,
    h: i32,
    /// Texel position of the content's origin (a glyph's pen position at the
    /// top of the line box, the square's top-left corner).
    origin: (f64, f64),
    /// Texels per physical pixel at scale 1.
    k: f64,
}

impl Tex {
    fn new(rgba: &[u8], w: i32, h: i32, origin: (f64, f64), k: f64) -> Self {
        Self {
            buf: MemoryRenderBuffer::from_slice(
                rgba,
                Fourcc::Abgr8888,
                (w, h),
                1,
                Transform::Normal,
                None,
            ),
            w,
            h,
            origin,
            k,
        }
    }
}

/// Coverage masks merged into one canvas, `PAD` texels around the ink.
struct Canvas {
    w: i32,
    h: i32,
    alpha: Vec<u8>,
    /// Canvas position of the run's origin.
    origin: (i32, i32),
}

fn canvas(masks: &[&crate::text::GlyphMask], origin_x: f32) -> Option<Canvas> {
    let x0 = masks.iter().map(|m| m.x).min()?;
    let y0 = masks.iter().map(|m| m.y).min()?;
    let x1 = masks.iter().map(|m| m.x + m.w as i32).max()?;
    let y1 = masks.iter().map(|m| m.y + m.h as i32).max()?;
    let (w, h) = (x1 - x0 + 2 * PAD, y1 - y0 + 2 * PAD);
    if w <= 0 || h <= 0 || w > 16384 || h > 16384 {
        return None;
    }
    let mut alpha = vec![0u8; (w * h) as usize];
    for m in masks {
        for row in 0..m.h as i32 {
            for col in 0..m.w as i32 {
                let a = m.alpha[(row * m.w as i32 + col) as usize];
                if a == 0 {
                    continue;
                }
                let (cx, cy) = (m.x - x0 + PAD + col, m.y - y0 + PAD + row);
                let i = (cy * w + cx) as usize;
                // Source-over for coverage: kerned neighbours may overlap.
                let d = u16::from(alpha[i]);
                alpha[i] = (u16::from(a) + d - u16::from(a) * d / 255) as u8;
            }
        }
    }
    let ox = (origin_x.round() as i32) - x0 + PAD;
    Some(Canvas {
        w,
        h,
        alpha,
        origin: (ox, PAD - y0),
    })
}

/// Premultiplied RGBA from coverage in `rgb`.
fn colour(alpha: &[u8], rgb: [f64; 3]) -> Vec<u8> {
    let mut out = Vec::with_capacity(alpha.len() * 4);
    for &a in alpha {
        let af = f64::from(a);
        for c in rgb {
            out.push((c.clamp(0.0, 1.0) * af).round() as u8);
        }
        out.push(a);
    }
    out
}

fn tex_from(c: &Canvas, rgb: [f64; 3], k: f64, origin_x: f64) -> Tex {
    // The canvas origin is the rounded pen position; keep the remainder so
    // the texture maps back to the exact pen position.
    let rem = origin_x - origin_x.round();
    Tex::new(
        &colour(&c.alpha, rgb),
        c.w,
        c.h,
        (f64::from(c.origin.0) + rem, f64::from(c.origin.1)),
        k,
    )
}

/// The switcher square: a rounded rectangle, filled at 0.24 and stroked at
/// 0.8 in [`ACCENT`], from a signed distance so its edges are smooth.
fn square_tex(w: f64, h: f64, radius: f64, line: f64) -> Option<Tex> {
    let (tw, th, m, alpha) = square_alpha(w, h, radius, line)?;
    Some(Tex::new(
        &colour(&alpha, ACCENT),
        tw,
        th,
        (f64::from(m), f64::from(m)),
        1.0,
    ))
}

/// The square's coverage: texture size, margin around the rectangle, alpha.
fn square_alpha(w: f64, h: f64, radius: f64, line: f64) -> Option<(i32, i32, i32, Vec<u8>)> {
    let m = (line / 2.0).ceil() as i32 + PAD;
    let (tw, th) = (w.ceil() as i32 + 2 * m, h.ceil() as i32 + 2 * m);
    if tw <= 0 || th <= 0 || tw > 16384 || th > 16384 {
        return None;
    }
    let r = radius.min(w / 2.0).min(h / 2.0);
    let mut alpha = vec![0u8; (tw * th) as usize];
    for y in 0..th {
        for x in 0..tw {
            // Pixel centre relative to the rectangle's centre.
            let px = f64::from(x) + 0.5 - f64::from(m) - w / 2.0;
            let py = f64::from(y) + 0.5 - f64::from(m) - h / 2.0;
            let qx = px.abs() - (w / 2.0 - r);
            let qy = py.abs() - (h / 2.0 - r);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
            let fill = clamp01(0.5 - d) * 0.24;
            let stroke = clamp01(line / 2.0 + 0.5 - d.abs()) * 0.8;
            let a = stroke + fill * (1.0 - stroke);
            alpha[(y * tw + x) as usize] = (a * 255.0).round() as u8;
        }
    }
    Some((tw, th, m, alpha))
}

/// Everything one intro draws with, built once for the primary screen.
#[derive(Debug)]
pub struct IntroGfx {
    /// What it was built for: the output's name and physical size.
    key: (String, i32, i32),
    geom: Geom,
    word: Option<Tex>,
    /// White and tint copies of the word for the sweep's band.
    lit: Option<(Tex, Tex)>,
    glyphs: Vec<Tex>,
    square: Option<Tex>,
    /// Element ids, one per quad drawn in a frame, so the damage tracker can
    /// follow each quad between frames.
    ids: Vec<Id>,
}

impl IntroGfx {
    pub fn build(
        text: &mut crate::text::TextRenderer,
        style: Style,
        output: &str,
        w: i32,
        h: i32,
    ) -> Option<Self> {
        let size = font_size(style, f64::from(w), f64::from(h));
        if size < 1.0 {
            return None;
        }
        let weight = cosmic_text::Weight::LIGHT;
        let run = text.glyph_run(WORD, size as f32, "Cantarell", weight);
        if run.glyphs.is_empty() {
            return None;
        }
        let origin = (
            (f64::from(w) - f64::from(run.width)) / 2.0,
            (f64::from(h) - f64::from(run.height)) / 2.0,
        );
        let geom = Geom {
            size,
            origin,
            box_w: f64::from(run.width),
            box_h: f64::from(run.height),
            cells: run
                .glyphs
                .iter()
                .map(|g| (origin.0 + f64::from(g.pen_x), f64::from(g.advance)))
                .collect(),
        };
        let mut gfx = Self {
            key: (output.to_string(), w, h),
            geom,
            word: None,
            lit: None,
            glyphs: Vec::new(),
            square: None,
            ids: Vec::new(),
        };
        match style {
            Style::Wordmark | Style::Sweep => {
                // Drawn at the largest size the style shows it: the sweep
                // grows as it leaves.
                let k = if style == Style::Sweep {
                    1.0 + SWEEP_GROW
                } else {
                    1.0
                };
                let big = if k == 1.0 {
                    run
                } else {
                    text.glyph_run(WORD, (size * k) as f32, "Cantarell", weight)
                };
                let all: Vec<_> = big.glyphs.iter().collect();
                let c = canvas(&all, 0.0)?;
                gfx.word = Some(tex_from(&c, FG, k, 0.0));
                if style == Style::Sweep {
                    gfx.lit = Some((tex_from(&c, [1.0; 3], k, 0.0), tex_from(&c, TINT, k, 0.0)));
                }
            }
            Style::Letters | Style::Switcher => {
                for g in &run.glyphs {
                    let c = canvas(&[g], g.pen_x)?;
                    gfx.glyphs.push(tex_from(&c, FG, 1.0, f64::from(g.pen_x)));
                }
                if style == Style::Switcher {
                    let (sw, sh, r, line) = square_size(&gfx.geom);
                    gfx.square = square_tex(sw, sh, r, line);
                }
            }
        }
        Some(gfx)
    }

    pub fn built_for(&self, output: &str, w: i32, h: i32) -> bool {
        self.key.0 == output && self.key.1 == w && self.key.2 == h
    }

    /// The quads for one frame, front-most first. `at` is the screen's
    /// top-left corner in the chrome's physical space.
    pub fn elements<R>(
        &mut self,
        renderer: &mut R,
        style: Style,
        ms: f64,
        at: (f64, f64),
    ) -> Vec<IntroQuad<R>>
    where
        R: Renderer + ImportMem,
        R::TextureId: Send + Clone + 'static,
    {
        let f = frame(style, ms, &self.geom);
        let g = &self.geom;
        let mut draws: Vec<Draw<'_>> = Vec::new();
        if let (Some((alpha, scale)), Some(tex)) = (f.word, self.word.as_ref()) {
            // Scaled about the word's centre.
            let (cx, cy) = (g.origin.0 + g.box_w / 2.0, g.origin.1 + g.box_h / 2.0);
            let p = (cx - g.box_w / 2.0 * scale, cy - g.box_h / 2.0 * scale);
            draws.push(Draw {
                tex,
                p,
                scale,
                alpha,
                cols: None,
            });
            if let (Some(b), Some((white, tint))) = (f.band, self.lit.as_ref()) {
                // The band is drawn through the letters in thin slices, each at
                // the gradient's colour and alpha at its centre. White then
                // tint at these alphas composites to exactly the mixed colour.
                let (x0, x1) = tex_span(tex, p.0, scale);
                let left = b.centre - b.width / 2.0;
                let mut sx = x0.max((left.floor() as i32 / SLICE_PX) * SLICE_PX);
                let end = x1.min((left + b.width).ceil() as i32);
                while sx < end {
                    let u = (f64::from(sx) + f64::from(SLICE_PX) / 2.0 - left) / b.width;
                    let (mix, a) = band_at(u);
                    let a = a * b.fade;
                    if a > 0.0 {
                        let at = a * mix;
                        let aw = 1.0 - (1.0 - a) / (1.0 - at).max(1e-6);
                        let cols = Some((sx, sx + SLICE_PX));
                        if aw > 0.0 {
                            draws.push(Draw {
                                tex: white,
                                p,
                                scale,
                                alpha: aw,
                                cols,
                            });
                        }
                        if at > 0.0 {
                            draws.push(Draw {
                                tex: tint,
                                p,
                                scale,
                                alpha: at,
                                cols,
                            });
                        }
                    }
                    sx += SLICE_PX;
                }
            }
        }
        for &(i, dy, alpha) in &f.glyphs {
            if let (Some(tex), Some(&(x, _))) = (self.glyphs.get(i), g.cells.get(i)) {
                draws.push(Draw {
                    tex,
                    p: (x, g.origin.1 + dy),
                    scale: 1.0,
                    alpha,
                    cols: None,
                });
            }
        }
        if let (Some(sq), Some(tex)) = (f.square, self.square.as_ref()) {
            draws.push(Draw {
                tex,
                p: (sq.cx - sq.w / 2.0, sq.y),
                scale: 1.0,
                alpha: sq.fade,
                cols: None,
            });
        }

        while self.ids.len() < draws.len() {
            self.ids.push(Id::new());
        }
        let mut out = Vec::with_capacity(draws.len());
        for (d, id) in draws.iter().zip(self.ids.iter()) {
            if let Some(q) = d.quad(renderer, id.clone(), at) {
                out.push(q);
            }
        }
        // Later draws sit on top; the caller wants front-most first.
        out.reverse();
        out
    }
}

/// One texture placed on the screen: its content origin at `p` (physical,
/// fractional), shown at `scale`, optionally only the screen columns `cols`.
struct Draw<'a> {
    tex: &'a Tex,
    p: (f64, f64),
    scale: f64,
    alpha: f64,
    cols: Option<(i32, i32)>,
}

/// The whole-pixel columns a texture covers when its content origin is at `px`.
fn tex_span(tex: &Tex, px: f64, scale: f64) -> (i32, i32) {
    let m = scale / tex.k;
    (
        (px - tex.origin.0 * m).floor() as i32,
        (px + (f64::from(tex.w) - tex.origin.0) * m).ceil() as i32,
    )
}

/// The integer destination and the matching fractional source rectangle of a
/// texture placed at `p` with `m` physical pixels per texel: texel `u` lands
/// on `p + (u - origin) * m`.
fn place(
    tex_w: i32,
    tex_h: i32,
    origin: (f64, f64),
    p: (f64, f64),
    m: f64,
    cols: Option<(i32, i32)>,
) -> Option<(Rectangle<i32, Physical>, Rectangle<f64, Buffer>)> {
    if !(m.is_finite() && m > 0.0 && p.0.is_finite() && p.1.is_finite()) {
        return None;
    }
    let mut x0 = (p.0 - origin.0 * m).floor() as i32;
    let mut x1 = (p.0 + (f64::from(tex_w) - origin.0) * m).ceil() as i32;
    let y0 = (p.1 - origin.1 * m).floor() as i32;
    let y1 = (p.1 + (f64::from(tex_h) - origin.1) * m).ceil() as i32;
    if let Some((c0, c1)) = cols {
        x0 = x0.max(c0);
        x1 = x1.min(c1);
    }
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    let u0 = origin.0 + (f64::from(x0) - p.0) / m;
    let v0 = origin.1 + (f64::from(y0) - p.1) / m;
    let dst = Rectangle::new(Point::from((x0, y0)), Size::from((x1 - x0, y1 - y0)));
    let src = Rectangle::new(
        Point::from((u0, v0)),
        Size::from((f64::from(x1 - x0) / m, f64::from(y1 - y0) / m)),
    );
    Some((dst, src))
}

impl Draw<'_> {
    fn quad<R>(&self, renderer: &mut R, id: Id, at: (f64, f64)) -> Option<IntroQuad<R>>
    where
        R: Renderer + ImportMem,
        R::TextureId: Send + Clone + 'static,
    {
        let alpha = self.alpha.clamp(0.0, 1.0) as f32;
        if alpha <= 0.0 {
            return None;
        }
        // Columns are screen-local; `at` moves everything into chrome space.
        let p = (self.p.0 + at.0, self.p.1 + at.1);
        let shift = at.0.round() as i32;
        let cols = self.cols.map(|(a, b)| (a + shift, b + shift));
        let m = self.scale / self.tex.k;
        let (dst, src) = place(self.tex.w, self.tex.h, self.tex.origin, p, m, cols)?;
        let inner = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            dst.loc.to_f64(),
            &self.tex.buf,
            Some(alpha),
            None,
            None,
            Kind::Unspecified,
        )
        .ok()?;
        Some(IntroQuad {
            id,
            inner,
            src,
            dst,
            alpha,
        })
    }
}

/// A texture quad with an exact physical destination and a fractional source.
/// Smithay's memory element rounds its position and derives its size from
/// logical units, so it cannot place text between pixels; this wraps one and
/// reports its own geometry and source instead.
pub struct IntroQuad<R: Renderer> {
    id: Id,
    inner: MemoryRenderBufferRenderElement<R>,
    src: Rectangle<f64, Buffer>,
    dst: Rectangle<i32, Physical>,
    alpha: f32,
}

impl<R: Renderer> std::fmt::Debug for IntroQuad<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IntroQuad")
            .field("dst", &self.dst)
            .field("alpha", &self.alpha)
            .finish_non_exhaustive()
    }
}

impl<R: Renderer> Element for IntroQuad<R> {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        self.src
    }
    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.dst
    }
    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if commit != Some(self.current_commit()) {
            DamageSet::from_slice(&[Rectangle::from_size(self.geometry(scale).size)])
        } else {
            DamageSet::default()
        }
    }
    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::default()
    }
    fn alpha(&self) -> f32 {
        self.alpha
    }
    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl<R> RenderElement<R> for IntroQuad<R>
where
    R: Renderer + ImportMem,
    R::TextureId: 'static,
{
    fn draw(
        &self,
        frame: &mut R::Frame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), R::Error> {
        self.inner.draw(frame, src, dst, damage, opaque_regions)
    }

    fn underlying_storage(&self, _renderer: &mut R) -> Option<UnderlyingStorage<'_>> {
        // Never scan this out directly: the plane would ignore our source crop.
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn geom() -> Geom {
        let cells: Vec<(f64, f64)> = (0..9)
            .map(|i| (100.0 + 50.0 * f64::from(i), 50.0))
            .collect();
        Geom {
            size: 100.0,
            origin: (100.0, 300.0),
            box_w: 450.0,
            box_h: 120.0,
            cells,
        }
    }

    #[test]
    fn config_defaults_to_sweep_after_wake_and_takes_each_key_on_its_own() {
        let d = IntroCfg::default();
        assert_eq!((d.style, d.timing), (Style::Sweep, Timing::AfterWake));
        assert_eq!(parse_cfg(&serde_json::json!({})), d);
        let c = parse_cfg(
            &serde_json::json!({ "shell": { "intro": { "style": "letters", "timing": "none" } } }),
        );
        assert_eq!((c.style, c.timing), (Style::Letters, Timing::None));
        let c = parse_cfg(
            &serde_json::json!({ "shell": { "intro": { "style": "fireworks", "timing": "immediate" } } }),
        );
        assert_eq!((c.style, c.timing), (Style::Sweep, Timing::Immediate));
        let c = parse_cfg(
            &serde_json::json!({ "shell": { "intro": { "style": "switcher", "timing": 3 } } }),
        );
        assert_eq!((c.style, c.timing), (Style::Switcher, Timing::AfterWake));
        assert_eq!(
            parse_cfg(&serde_json::json!({ "shell": { "intro": "sweep" } })),
            d
        );
        assert_eq!(parse_cfg(&serde_json::json!({ "shell": [1] })), d);
    }

    #[test]
    fn no_style_runs_past_three_seconds() {
        for s in [
            Style::Wordmark,
            Style::Letters,
            Style::Switcher,
            Style::Sweep,
        ] {
            assert!(s.duration() <= Duration::from_secs(3), "{s:?}");
        }
    }

    #[test]
    fn none_and_reduced_animations_never_cover() {
        let now = Instant::now();
        let none = IntroCfg {
            style: Style::Sweep,
            timing: Timing::None,
        };
        assert_eq!(IntroClock::new(none, false, now).lifted_at(), Some(now));
        assert!(!IntroClock::new(IntroCfg::default(), true, now).covers());
        assert!(IntroClock::new(IntroCfg::default(), false, now).covers());
    }

    #[test]
    fn a_relaunch_after_a_crash_skips_the_intro_and_a_first_start_plays_it() {
        assert!(is_relaunch(Some("1")));
        assert!(is_relaunch(Some(" 1\n")));
        for first in [None, Some(""), Some("0"), Some("yes"), Some("true")] {
            assert!(!is_relaunch(first), "{first:?}");
        }
        let now = Instant::now();
        let relaunch = IntroClock::new(IntroCfg::default(), is_relaunch(Some("1")), now);
        assert_eq!(
            relaunch.lifted_at(),
            Some(now),
            "no cover over the desktop after a crash"
        );
        assert!(IntroClock::new(IntroCfg::default(), is_relaunch(None), now).covers());
    }

    #[test]
    fn the_sound_starts_once_and_ends_with_the_intro() {
        for style in [
            Style::Wordmark,
            Style::Letters,
            Style::Switcher,
            Style::Sweep,
        ] {
            let t0 = Instant::now();
            let cfg = IntroCfg {
                style,
                timing: Timing::Immediate,
            };
            let mut c = IntroClock::new(cfg, false, t0);
            assert!(!c.sound_due(t0), "not before the first frame");
            c.note_primary_frame(t0, false);
            let due: Vec<u64> = (0..style.ms() as u64)
                .step_by(10)
                .filter(|ms| c.sound_due(t0 + Duration::from_millis(*ms)))
                .collect();
            assert_eq!(due, [style.sound_ms() as u64], "{style:?}");
        }
        let mut none = IntroClock::new(IntroCfg::default(), true, Instant::now());
        assert!(!none.sound_due(Instant::now() + BACKSTOP));
    }

    #[test]
    fn after_wake_starts_one_and_a_half_seconds_after_the_modeset() {
        let t0 = Instant::now();
        let mut c = IntroClock::new(IntroCfg::default(), false, t0);
        let modeset = t0 + Duration::from_millis(800);
        assert_eq!(
            c.note_primary_frame(modeset, true),
            Some(modeset + WAKE_HOLD)
        );
        assert!(c.covers() && !c.animating());
        assert!(!c.tick(modeset + Duration::from_millis(1499)));
        assert_eq!(c.play_ms(modeset + Duration::from_millis(1499)), None);
        assert!(!c.tick(modeset + Duration::from_millis(1600)));
        let ms = c.play_ms(modeset + Duration::from_millis(1600)).unwrap();
        assert!(
            (ms - 100.0).abs() < 1e-6,
            "the word started at the hold's end, not at the late frame: {ms}"
        );
        // Sweep: the desktop arrives 4.5 s after the modeset.
        assert!(!c.tick(modeset + Duration::from_millis(4499)));
        assert!(c.tick(modeset + Duration::from_millis(4520)));
        assert_eq!(c.lifted_at(), Some(modeset + Duration::from_millis(4500)));
        assert!(!c.covers());
    }

    #[test]
    fn a_late_modeset_moves_the_hold_and_a_frame_without_one_plays_at_once() {
        let t0 = Instant::now();
        let mut c = IntroClock::new(IntroCfg::default(), false, t0);
        c.note_primary_frame(t0, true);
        let again = t0 + Duration::from_millis(500);
        assert_eq!(c.note_primary_frame(again, true), Some(again + WAKE_HOLD));
        assert_eq!(
            c.note_primary_frame(again + Duration::from_millis(10), false),
            None
        );
        assert!(matches!(c.phase, Phase::Holding { until } if until == again + WAKE_HOLD));

        // No modeset (winit, or a screen already in its mode): play now.
        let mut c = IntroClock::new(IntroCfg::default(), false, t0);
        c.note_primary_frame(t0, false);
        assert!(c.animating());
        // Immediate ignores the modeset.
        let imm = IntroCfg {
            style: Style::Wordmark,
            timing: Timing::Immediate,
        };
        let mut c = IntroClock::new(imm, false, t0);
        c.note_primary_frame(t0, true);
        assert!(c.animating());
        assert!(c.tick(t0 + Duration::from_millis(1600)));
    }

    #[test]
    fn the_animation_scale_slows_the_hold_and_the_word() {
        let t0 = Instant::now();
        let mut c = IntroClock::new(IntroCfg::default(), false, t0).slowed(10.0);
        assert_eq!(
            c.note_primary_frame(t0, true),
            Some(t0 + Duration::from_secs(15))
        );
        assert!(!c.tick(t0 + Duration::from_secs(16)));
        assert!((c.play_ms(t0 + Duration::from_secs(16)).unwrap() - 100.0).abs() < 1e-6);
        assert!(!c.tick(t0 + Duration::from_secs(44)));
        assert!(c.tick(t0 + Duration::from_secs(45)));
    }

    #[test]
    fn the_backstop_lifts_a_screen_that_never_drew_and_waits_out_a_running_intro() {
        let t0 = Instant::now();
        let mut c = IntroClock::new(IntroCfg::default(), false, t0);
        assert_eq!(c.backstop(t0 + BACKSTOP), (true, None));
        assert!(!c.covers());

        let mut c = IntroClock::new(IntroCfg::default(), false, t0);
        let late = t0 + Duration::from_millis(9000);
        c.note_primary_frame(late, true);
        let (lifted, again) = c.backstop(t0 + BACKSTOP);
        assert!(!lifted && c.covers());
        // Hold ends at 10.5 s, sweep at 13.5 s, plus the margin.
        assert_eq!(again, Some(Duration::from_millis(4000)));
        // Second firing lifts, whatever the phase.
        assert!(c.backstop(t0 + Duration::from_millis(14000)).0);
        assert!(!c.covers());
    }

    #[test]
    fn the_backstop_waits_for_a_hold_a_second_modeset_moved() {
        let t0 = Instant::now();
        let ms = |n: u64| t0 + Duration::from_millis(n);
        let mut c = IntroClock::new(IntroCfg::default(), false, t0);
        c.note_primary_frame(ms(9000), true);
        // Hold to 10.5 s, sweep to 13.5 s: fire again at 14.0 s.
        assert_eq!(
            c.backstop(ms(10_000)),
            (false, Some(Duration::from_millis(4000)))
        );
        // A second modeset moves the hold to 11.8 s and the end to 14.8 s.
        assert_eq!(c.note_primary_frame(ms(10_300), true), Some(ms(11_800)));
        // 14.0 s is mid-word: wait for the new end instead of cutting it.
        let (lifted, again) = c.backstop(ms(14_000));
        assert!(!lifted && c.covers(), "the backstop cut the word short");
        assert_eq!(again, Some(Duration::from_millis(1300)));
        // The end did not move again: the next firing lifts.
        assert_eq!(c.backstop(ms(15_300)), (true, None));
        assert!(!c.covers());
    }

    #[test]
    fn a_screen_that_keeps_changing_its_mode_lifts_at_the_limit() {
        let t0 = Instant::now();
        let mut c = IntroClock::new(IntroCfg::default(), false, t0);
        let mut now = t0 + BACKSTOP;
        let mut next = Some(Duration::ZERO);
        while let Some(wait) = next {
            now += wait;
            assert!(
                now <= t0 + BACKSTOP_LIMIT,
                "the backstop fired past its limit"
            );
            // A modeset just before each firing keeps the hold moving.
            c.note_primary_frame(now - Duration::from_millis(1), true);
            next = c.backstop(now).1;
        }
        assert!(!c.covers());
        assert_eq!(now, t0 + BACKSTOP_LIMIT);
    }

    #[test]
    fn every_style_starts_and_ends_on_an_empty_screen() {
        let g = geom();
        for s in [
            Style::Wordmark,
            Style::Letters,
            Style::Switcher,
            Style::Sweep,
        ] {
            let first = frame(s, 0.0, &g);
            let visible = |f: &Frame| {
                f.word.is_some_and(|(a, _)| a > 1e-3)
                    || f.glyphs.iter().any(|&(_, _, a)| a > 1e-3)
                    || f.square.is_some_and(|q| q.fade > 1e-3)
            };
            let last = frame(s, s.ms(), &g);
            assert!(!visible(&last), "{s:?} ends at zero: {last:?}");
            // The sweep's band shows only through the word, which starts at zero.
            assert!(
                first.word.is_none_or(|(a, _)| a < 1e-3),
                "{s:?} fades in: {first:?}"
            );
            let mid = frame(s, s.ms() * 0.6, &g);
            assert!(visible(&mid), "{s:?} shows something in the middle");
        }
    }

    #[test]
    fn letters_rise_in_order_and_settle_on_the_baseline() {
        let g = geom();
        let f = frame(Style::Letters, 300.0, &g);
        let firsts: Vec<f64> = f.glyphs.iter().map(|&(_, _, a)| a).collect();
        assert!(
            firsts.windows(2).all(|w| w[0] >= w[1]),
            "left letters lead: {firsts:?}"
        );
        let rest = frame(Style::Letters, 1400.0, &g);
        assert_eq!(rest.glyphs.len(), 9);
        assert!(rest
            .glyphs
            .iter()
            .all(|&(_, dy, a)| dy.abs() < 1e-9 && (a - 1.0).abs() < 1e-9));
    }

    #[test]
    fn the_switcher_square_overshoots_then_rests_on_the_last_letter() {
        let g = geom();
        let last = g.cells[8].0 + g.cells[8].1 / 2.0;
        let max_cx = (0..1500)
            .step_by(10)
            .filter_map(|ms| frame(Style::Switcher, f64::from(ms), &g).square)
            .map(|q| q.cx)
            .fold(0.0, f64::max);
        assert!(
            max_cx > last + 1.0,
            "overshoots past the last letter: {max_cx} vs {last}"
        );
        let rest = frame(Style::Switcher, 1500.0, &g).square.unwrap();
        assert!((rest.cx - last).abs() < 1e-6);
        assert!(
            frame(Style::Switcher, 1850.0, &g).square.is_none(),
            "faded by 1850 ms"
        );
        let first = frame(Style::Switcher, 0.0, &g).square.unwrap();
        assert!((first.cx - (g.cells[0].0 + 25.0)).abs() < 1e-6);
    }

    #[test]
    fn the_sweep_band_crosses_the_word_and_the_word_grows_as_it_leaves() {
        let g = geom();
        let b0 = frame(Style::Sweep, 0.0, &g).band.unwrap();
        let b1 = frame(Style::Sweep, 1400.0, &g).band.unwrap();
        assert!(
            b0.centre + b0.width / 2.0 <= g.origin.0 + 1e-9,
            "starts left of the word"
        );
        assert!(
            b1.centre - b1.width / 2.0 >= g.origin.0 + g.box_w - 1e-9,
            "ends right of it"
        );
        assert!(frame(Style::Sweep, 1750.0, &g).band.is_none());
        let (a, s) = frame(Style::Sweep, 2000.0, &g).word.unwrap();
        assert!((a - 1.0).abs() < 1e-9 && (s - 1.0).abs() < 1e-9);
        let (_, s) = frame(Style::Sweep, 2999.0, &g).word.unwrap();
        assert!(s > 1.14 && s <= 1.0 + SWEEP_GROW);
    }

    #[test]
    fn the_band_gradient_matches_the_stops_and_peaks_white() {
        assert_eq!(band_at(0.0), (0.0, 0.0));
        assert_eq!(band_at(1.0), (0.0, 0.0));
        assert_eq!(band_at(-0.1), (0.0, 0.0));
        let (m, a) = band_at(0.5);
        assert!(m.abs() < 1e-9 && (a - 0.95).abs() < 1e-9);
        let (m, a) = band_at(0.35);
        assert!((m - 1.0).abs() < 1e-9 && (a - 0.55).abs() < 1e-9);
    }

    #[test]
    fn placement_keeps_the_fraction_in_the_source() {
        // A texture at x = 10.25 with scale 1: whole-pixel destination, the
        // quarter pixel moves into the source origin.
        let (dst, src) = place(40, 20, (2.0, 2.0), (10.25, 5.0), 1.0, None).unwrap();
        assert_eq!((dst.loc.x, dst.loc.y), (8, 3));
        assert!((src.loc.x - (2.0 + (8.0 - 10.25))).abs() < 1e-9);
        assert!((f64::from(dst.size.w) - src.size.w).abs() < 1e-9);
        // Texel 2 (the origin) lands exactly on 10.25.
        let landed =
            f64::from(dst.loc.x) + (2.0 - src.loc.x) * (f64::from(dst.size.w) / src.size.w);
        assert!((landed - 10.25).abs() < 1e-9);
        // Shown at 1/1.15 of a 1.15x texture: the source covers 1.15 texels a pixel.
        let (dst, src) = place(115, 23, (2.0, 2.0), (0.5, 0.5), 1.0 / 1.15, None).unwrap();
        assert!((src.size.w / f64::from(dst.size.w) - 1.15).abs() < 1e-9);
        // Column clipping for band slices keeps the same mapping.
        let (d, s) = place(115, 23, (2.0, 2.0), (0.5, 0.5), 1.0 / 1.15, Some((30, 33))).unwrap();
        assert_eq!((d.loc.x, d.size.w), (30, 3));
        assert!((s.loc.x - (2.0 + (30.0 - 0.5) * 1.15)).abs() < 1e-9);
        assert!(place(10, 10, (0.0, 0.0), (f64::NAN, 0.0), 1.0, None).is_none());
        assert!(place(10, 10, (0.0, 0.0), (0.0, 0.0), 1.0, Some((50, 60))).is_none());
    }

    #[test]
    fn the_square_texture_is_outlined_and_lightly_filled() {
        let (tw, th, m, a) = square_alpha(60.0, 40.0, 8.0, 2.0).unwrap();
        assert_eq!((tw, th), (60 + 2 * m, 40 + 2 * m));
        let at = |x: i32, y: i32| a[(y * tw + x) as usize];
        assert_eq!(at(tw / 2, th / 2), 61, "0.24 fill inside");
        // The stroke over the fill: 0.8 + 0.24 * 0.2.
        assert_eq!(at(tw / 2, m), 216, "the stroke on the edge");
        assert_eq!(at(0, 0), 0, "clear outside");
        assert_eq!(at(m, m), 0, "the corner is rounded off");
        assert!(square_alpha(1e9, 10.0, 1.0, 1.0).is_none());
    }

    #[test]
    fn built_textures_cover_each_style_and_are_only_what_the_style_draws() {
        let mut tr = crate::text::TextRenderer::new();
        let sweep = IntroGfx::build(&mut tr, Style::Sweep, "X-1", 1920, 1080).unwrap();
        assert!(
            sweep.word.is_some()
                && sweep.lit.is_some()
                && sweep.glyphs.is_empty()
                && sweep.square.is_none()
        );
        let wt = sweep.word.as_ref().unwrap();
        assert!((wt.k - 1.15).abs() < 1e-9);
        // The 1.15x texture shown at scale 1 spans the word's line box.
        let (x0, x1) = tex_span(wt, sweep.geom.origin.0, 1.0);
        assert!(
            f64::from(x1 - x0) > sweep.geom.box_w * 0.9
                && f64::from(x1 - x0) < sweep.geom.box_w * 1.2
        );
        assert_eq!(sweep.geom.cells.len(), 9);
        let centred = sweep.geom.origin.0 * 2.0 + sweep.geom.box_w;
        assert!((centred - 1920.0).abs() < 1e-6);

        let sw = IntroGfx::build(&mut tr, Style::Switcher, "X-1", 1920, 1080).unwrap();
        assert!(sw.word.is_none() && sw.glyphs.len() == 9 && sw.square.is_some());
        let wm = IntroGfx::build(&mut tr, Style::Wordmark, "X-1", 1920, 1080).unwrap();
        assert!((wm.geom.size - 65.0).abs() < 1e-9 && wm.lit.is_none());
        assert!(wm.built_for("X-1", 1920, 1080) && !wm.built_for("X-1", 2560, 1440));
        assert!(IntroGfx::build(&mut tr, Style::Letters, "X-1", 0, 0).is_none());
    }
}
