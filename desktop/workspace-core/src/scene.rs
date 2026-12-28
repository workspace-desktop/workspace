//! The 1:1 window scene with polish: rounded corners on client windows, and the
//! open, close and move animations that keep windows from snapping into place.
//!
//! Both backends and the screenshot path used to hand `space_render_elements` the
//! whole space. They now take [`scene_elements`], which walks the same layers and
//! windows in the same order but draws every window surface through [`Clipped`].
//! `Clipped` uses a texture shader that cuts the corners round, with the app's own
//! shadow around them, and carries a fade for a closing window. A window in
//! flight (opening, gliding between two arrangements, or closing) is scaled and
//! moved around the rectangle the layout gave it, so input keeps going by the
//! real rectangle while the picture catches up.
//!
//! Settings come from `config.json`: `windows.radius` (logical pixels, 0 keeps
//! windows square) and `windows.animations` (false turns every animation here
//! off, as does the session's reduced-animations flag).

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;

use smithay::backend::renderer::element::surface::{
    render_elements_from_surface_tree, WaylandSurfaceRenderElement,
};
use smithay::backend::renderer::element::utils::{
    Relocate, RelocateRenderElement, RescaleRenderElement,
};
use smithay::backend::renderer::element::{AsRenderElements, Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesRenderer, GlesTexProgram, Uniform, UniformName, UniformType,
};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::desktop::{layer_map_for_output, LayerSurface, Window};
use smithay::output::Output;
use smithay::utils::{
    Buffer as BufferCoords, Logical, Physical, Point, Rectangle, Scale, Size, Transform,
};
use smithay::wayland::shell::wlr_layer::Layer;

use crate::layout::WinId;
use crate::popuporder::is_lower_layer;
use crate::state::WorkspaceCore;

/// How long a window takes to grow in.
pub const OPEN_MS: u64 = 160;
/// How long a closed window's last picture takes to shrink away.
pub const CLOSE_MS: u64 = 130;
/// How long a window glides between two arrangements.
pub const MOVE_MS: u64 = 180;
/// The scale a window opens from and closes to.
const END_SCALE: f64 = 0.92;
/// The scale a window opens from on the springy curve. Starting lower makes
/// the curve's 5.6 % overshoot show as about 1.1 % past the window's size,
/// where 0.92 left it at 0.45 %.
const SPRINGY_OPEN_SCALE: f64 = 0.80;
/// How long the wallpaper takes to fade in from black and settle from its
/// zoom at login.
pub const WALLPAPER_ENTRY_MS: u64 = 750;
/// The zoom the login wallpaper settles from, about the screen's centre.
const WALLPAPER_ENTRY_ZOOM: f64 = 1.05;
/// A wallpaper first drawn later than this after the session intro lifted (a
/// monitor plugged in mid-session, a restarted wallpaper client) shows at once.
const WALLPAPER_ENTRY_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);

// ---------------------------------------------------------------------------
// Settings

/// `config.json` `windows`: what this module reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowsCfg {
    /// Corner radius in logical pixels; 0 keeps windows square.
    pub radius: i32,
    /// Whether windows animate on open, close and move.
    pub animations: bool,
    /// `animations.curve`: the motion curve every timed animation uses.
    pub curve: crate::easing::Curve,
}

impl Default for WindowsCfg {
    fn default() -> Self {
        Self {
            radius: 12,
            animations: true,
            curve: crate::easing::Curve::Smooth,
        }
    }
}

/// Parse the `windows` object of a config document, and `animations.curve`
/// with it (one cached read serves both). A missing or malformed value falls
/// back to its default, as everywhere else in the config.
pub fn parse_windows_cfg(doc: &serde_json::Value) -> WindowsCfg {
    let curve = doc
        .get("animations")
        .and_then(|a| a.get("curve"))
        .and_then(|c| c.as_str())
        .map(crate::easing::Curve::parse)
        .unwrap_or_default();
    let d = WindowsCfg {
        curve,
        ..WindowsCfg::default()
    };
    let Some(w) = doc.get("windows") else {
        return d;
    };
    WindowsCfg {
        curve,
        radius: w
            .get("radius")
            .and_then(|r| r.as_i64())
            .map(|r| r.clamp(0, 64) as i32)
            .unwrap_or(d.radius),
        animations: w
            .get("animations")
            .and_then(|a| a.as_bool())
            .unwrap_or(d.animations),
    }
}

/// The `windows` settings, re-read from disk only after [`crate::cfgwatch`]
/// reports a change (or every two seconds while it polls), like
/// [`crate::state::layout_config`].
pub fn windows_config() -> WindowsCfg {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<WindowsCfg>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, |doc| {
        doc.map(parse_windows_cfg).unwrap_or_default()
    })
}

// ---------------------------------------------------------------------------
// Easing

/// The motion curve the config picks now (`animations.curve`), for code that
/// starts an animation outside the scene pass.
pub fn curve() -> crate::easing::Curve {
    windows_config().curve
}

/// `WORKSPACE_ANIMATION_SCALE`: every duration here is multiplied by it. A
/// debugging and accessibility aid (10 slows the animations ten times so a
/// screenshot can catch them); read once, 1 when unset or not a number.
pub(crate) fn animation_scale() -> f64 {
    use std::sync::OnceLock;
    static SCALE: OnceLock<f64> = OnceLock::new();
    *SCALE.get_or_init(|| {
        std::env::var("WORKSPACE_ANIMATION_SCALE")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v.clamp(0.1, 100.0))
            .unwrap_or(1.0)
    })
}

/// What every animation length is multiplied by: [`animation_scale`], and the
/// extra time the springy curve needs ([`crate::easing::Curve::stretch`]).
pub(crate) fn time_scale() -> f64 {
    animation_scale() * curve().stretch()
}

/// Progress of an animation `len` ms long that started at `since`, in `[0, 1]`.
pub(crate) fn progress(since: Instant, len: u64, now: Instant) -> f64 {
    let ms = now.saturating_duration_since(since).as_secs_f64() * 1000.0;
    (ms / (len as f64 * time_scale())).clamp(0.0, 1.0)
}

/// Where a glide from `from` to `to` draws the window `t` of the way: its
/// place moves, and it keeps `to`'s size.
fn glide_rect(
    from: Rectangle<i32, Logical>,
    to: Rectangle<i32, Logical>,
    t: f64,
) -> Rectangle<i32, Logical> {
    Rectangle::new(lerp_rect(from, to, t).loc, to.size)
}

/// The rectangle `t` of the way from `a` to `b`.
pub fn lerp_rect(
    a: Rectangle<i32, Logical>,
    b: Rectangle<i32, Logical>,
    t: f64,
) -> Rectangle<i32, Logical> {
    let l = |x: i32, y: i32| (x as f64 + (y - x) as f64 * t).round() as i32;
    Rectangle::new(
        (l(a.loc.x, b.loc.x), l(a.loc.y, b.loc.y)).into(),
        (l(a.size.w, b.size.w).max(1), l(a.size.h, b.size.h).max(1)).into(),
    )
}

// ---------------------------------------------------------------------------
// Animation state

/// A window gliding from where the last arrangement put it to where this one did.
#[derive(Debug, Clone, Copy)]
pub struct Tween {
    pub from: Rectangle<i32, Logical>,
    pub to: Rectangle<i32, Logical>,
    pub since: Instant,
}

/// A window's picture from the last frame it was drawn on: the elements built for
/// it, output-local, with the rectangle they stood for. Kept so a closed window
/// can shrink away after its surface is gone; the elements hold the textures.
pub struct Snapshot {
    pub output: String,
    /// The GL context that imported the textures: only a renderer sharing it
    /// may draw them, since a texture name means nothing to another context.
    pub context:
        smithay::backend::renderer::ContextId<smithay::backend::renderer::gles::GlesTexture>,
    pub rect: Rectangle<i32, Logical>,
    /// How many windows were above it in the stack when it was drawn: a covered
    /// window that closes shrinks away behind what covered it.
    pub depth: usize,
    /// The corner radius it was drawn with (physical pixels): a maximised window
    /// is square and stays square while it shrinks away.
    pub radius: f32,
    pub elements: Vec<Rc<WaylandSurfaceRenderElement<GlesRenderer>>>,
}

pub struct Closing {
    pub snap: Snapshot,
    pub since: Instant,
}

/// Everything the scene keeps between frames.
#[derive(Default)]
pub struct Polish {
    /// Keep a late buffer at its requested size after the slide ends.
    /// This stores no texture and never schedules a frame.
    pub(crate) home_resize: Option<(WinId, Rectangle<i32, Logical>)>,
    /// The open animation per window: None until the first frame draws it (a
    /// client may take a while between its toplevel and its first buffer), then
    /// the moment it was first drawn; dropped once the animation is done.
    pub opened: HashMap<WinId, Option<Instant>>,
    /// Windows gliding between two arrangements.
    pub tweens: HashMap<WinId, Tween>,
    /// Where the last layout pass put each window, to notice a move.
    pub last_arranged: HashMap<WinId, Rectangle<i32, Logical>>,
    /// Each drawn window's picture from the last frame, per output it was drawn
    /// on (a window across two screens shrinks away on both), for the close
    /// animation.
    pub snapshots: HashMap<(WinId, String), Snapshot>,
    /// The corner radius each output's last live frame was drawn with: a change
    /// repaints every window on that output once, since a window at rest reports
    /// no damage of its own. Per output, because each has its own damage tracker;
    /// a screenshot pass neither reads nor updates it.
    pub radius_seen: HashMap<String, f32>,
    /// Windows shrinking away.
    pub closing: Vec<Closing>,
    /// The wallpaper's login entry per output name: the moment the first live
    /// frame drew the wallpaper there. Kept after it ends, so the entry plays
    /// once per output and compositor run.
    pub wallpaper_entry: HashMap<String, Instant>,
    /// The motion curve, refreshed from the config at the start of every
    /// scene pass.
    pub curve: crate::easing::Curve,
}

impl Polish {
    /// A window mapped: it grows in from the first frame that draws it.
    pub fn note_opened(&mut self, id: WinId, animate: bool) {
        if animate {
            self.opened.insert(id, None);
        }
    }

    /// The open animation's progress for a window drawn now: a live pass starts
    /// it on the first draw and forgets it once done; a capture (`live` false)
    /// only reads what is under way. None when not opening. Under the springy
    /// curve it goes past 1 for a moment: fine for the scale, not for the fade.
    fn opening(&mut self, id: WinId, now: Instant, live: bool) -> Option<f64> {
        let since = match self.opened.get_mut(&id) {
            None => return None,
            Some(Some(since)) => *since,
            Some(slot) if live => *slot.insert(now),
            Some(_) => return None,
        };
        let t = progress(since, OPEN_MS, now);
        if t >= 1.0 {
            if live {
                self.opened.remove(&id);
            }
            return None;
        }
        Some(self.curve.ease(t))
    }

    /// Where window `id` is drawn, without changing anything: what a capture
    /// uses, so a screenshot neither starts a glide nor moves its baseline.
    pub(crate) fn peek_rect(
        &self,
        id: WinId,
        actual: Rectangle<i32, Logical>,
        now: Instant,
    ) -> Rectangle<i32, Logical> {
        if let Some((_, target)) = self
            .home_resize
            .filter(|(w, r)| *w == id && r.loc == actual.loc)
        {
            return target;
        }
        match self.tweens.get(&id) {
            Some(tw) if tw.to.loc == actual.loc => {
                let t = progress(tw.since, MOVE_MS, now);
                if t >= 1.0 {
                    actual
                } else {
                    glide_rect(tw.from, actual, self.curve.ease(t))
                }
            }
            _ => actual,
        }
    }

    /// A layout pass finished: windows no longer placed are forgotten. The
    /// glides themselves start at frame time (see [`Self::presented_rect`]),
    /// since geometry changes on more paths than the layout pass.
    pub fn note_arranged(&mut self, placed: &[(WinId, Rectangle<i32, Logical>)]) {
        let seen: HashSet<WinId> = placed.iter().map(|(id, _)| *id).collect();
        self.home_resize = self.home_resize.filter(|(id, _)| seen.contains(id));
        self.last_arranged.retain(|id, _| seen.contains(id));
        self.tweens.retain(|id, _| seen.contains(id));
        self.opened.retain(|id, _| seen.contains(id));
        self.snapshots.retain(|(id, _), _| seen.contains(id));
    }

    /// Something other than this scene drew the windows (the overview, whose
    /// leave zooms each one to the place the layout has for it): those places
    /// are where the pictures were, so the next glide starts from there and
    /// none is under way. Without this, a window the overview moved (a drop on
    /// another screen, another workspace or a layout in another mode) glides a
    /// second time from its old place on the first desktop frame.
    pub fn follow_layout(&mut self, placed: &[(WinId, Rectangle<i32, Logical>)]) {
        for (id, rect) in placed {
            self.last_arranged.insert(*id, *rect);
            self.tweens.remove(id);
        }
    }

    /// Where window `id` is drawn this frame, given the rectangle the layout has
    /// for it now. The first time a window is seen it takes its place. A window
    /// found somewhere else than last frame starts a glide from there, unless
    /// `glide` is off (animations off, or a pointer grab moving things, whose
    /// windows follow the hand at once). A glide whose target moved again is
    /// re-aimed from where the picture is. Only the place glides: the window is
    /// drawn at its own size all along, so one that changes size, alone or while
    /// it glides, is never drawn stretched, and a size change alone starts no
    /// glide.
    pub fn presented_rect(
        &mut self,
        id: WinId,
        actual: Rectangle<i32, Logical>,
        now: Instant,
        glide: bool,
    ) -> Rectangle<i32, Logical> {
        let prev = self.last_arranged.insert(id, actual);
        if !glide {
            self.tweens.remove(&id);
            return actual;
        }
        let shown = match self.tweens.get(&id).copied() {
            Some(tw) if tw.to.loc == actual.loc => {
                let t = progress(tw.since, MOVE_MS, now);
                if t >= 1.0 {
                    self.tweens.remove(&id);
                    actual
                } else {
                    glide_rect(tw.from, actual, self.curve.ease(t))
                }
            }
            Some(tw) => {
                // Re-aimed: from where the picture is right now.
                let t = progress(tw.since, MOVE_MS, now);
                let from = if t >= 1.0 {
                    tw.to
                } else {
                    glide_rect(tw.from, tw.to, self.curve.ease(t))
                };
                let from = Rectangle::new(from.loc, actual.size);
                self.tweens.insert(
                    id,
                    Tween {
                        from,
                        to: actual,
                        since: now,
                    },
                );
                from
            }
            // A window seen before its first buffer had no size: that was no
            // place to glide from. Its first sized frame takes its place, wherever
            // the layout put it then (Chill places new windows on that commit).
            None => match prev {
                Some(p) if p.loc != actual.loc && p.size.w > 0 && p.size.h > 0 => {
                    let from = Rectangle::new(p.loc, actual.size);
                    self.tweens.insert(
                        id,
                        Tween {
                            from,
                            to: actual,
                            since: now,
                        },
                    );
                    from
                }
                _ => actual,
            },
        };
        shown
    }

    /// The window is going: its last pictures shrink away, when `animate` and it
    /// was drawn recently.
    pub fn note_closed(&mut self, id: WinId, animate: bool) {
        self.home_resize = self.home_resize.filter(|(w, _)| *w != id);
        self.opened.remove(&id);
        self.tweens.remove(&id);
        self.last_arranged.remove(&id);
        let gone: Vec<(WinId, String)> = self
            .snapshots
            .keys()
            .filter(|(w, _)| *w == id)
            .cloned()
            .collect();
        let now = Instant::now();
        for key in gone {
            if let Some(snap) = self.snapshots.remove(&key) {
                if animate {
                    self.closing.push(Closing { snap, since: now });
                }
            }
        }
    }

    /// End of `output`'s live pass: drop its pictures of windows that pass did
    /// not draw (`drawn` holds the ones it did). A window moved to another
    /// screen otherwise kept a texture on the old one until it closed, and its
    /// close animation played on a screen it had already left.
    pub fn prune_snapshots(&mut self, output: &str, drawn: &HashSet<WinId>) {
        self.snapshots
            .retain(|(w, o), _| o != output || drawn.contains(w));
    }

    /// A screen stopped drawing the 1:1 scene (the overview or a workspace slide
    /// took over): drop its close pictures. Each one holds the client buffers of
    /// the frame it was taken from, and only a live 1:1 pass renews it. Kept
    /// through the overview, it held one buffer of every window on screen for
    /// as long as the overview stayed open, and a client that waits for that
    /// buffer to come back stopped drawing: Chromium's miniatures froze. The
    /// next 1:1 frame takes new pictures.
    pub fn release_pictures(&mut self, output: &str) {
        if self.snapshots.keys().any(|(_, o)| o == output) {
            self.prune_snapshots(output, &HashSet::new());
        }
    }

    /// Drop every screen's close pictures and closing animations (for example
    /// while the session is locked and no 1:1 desktop frame is drawn). Each
    /// picture pins client buffers until the next live 1:1 pass renews it.
    pub fn release_all_pictures(&mut self) {
        self.snapshots.clear();
        self.closing.clear();
    }

    /// Forget a window without animating (stashed with its workspace, minimised):
    /// its next map is a fresh arrival, not a move from where it used to be.
    pub fn forget(&mut self, id: WinId) {
        self.home_resize = self.home_resize.filter(|(w, _)| *w != id);
        self.opened.remove(&id);
        self.tweens.remove(&id);
        self.last_arranged.remove(&id);
        self.snapshots.retain(|(w, _), _| *w != id);
    }

    /// Whether anything here still needs frames. A window waiting for its first
    /// buffer needs none: its first commit brings a frame by itself.
    pub fn anim_active(&self, now: Instant) -> bool {
        self.opened
            .values()
            .any(|s| s.is_some_and(|s| progress(s, OPEN_MS, now) < 1.0))
            || self
                .tweens
                .values()
                .any(|t| progress(t.since, MOVE_MS, now) < 1.0)
            || self
                .closing
                .iter()
                .any(|c| progress(c.since, CLOSE_MS, now) < 1.0)
            || self
                .wallpaper_entry
                .values()
                .any(|&since| progress(since, WALLPAPER_ENTRY_MS, now) < 1.0)
    }

    /// The wallpaper entry's progress on `output`, in `[0, 1)`, or None when
    /// none is playing there. `start` is true for a live pass that may begin
    /// the entry: the first such pass that draws a wallpaper buffer starts the
    /// clock. A capture or a mirror only reads an entry under way.
    fn wallpaper_entry_progress(&mut self, output: &str, now: Instant, start: bool) -> Option<f64> {
        let since = match self.wallpaper_entry.get(output) {
            Some(&since) => since,
            None if start => *self
                .wallpaper_entry
                .entry(output.to_string())
                .or_insert(now),
            None => return None,
        };
        let t = progress(since, WALLPAPER_ENTRY_MS, now);
        (t < 1.0).then_some(t)
    }

    /// Start the wallpaper entry on `output` at `now`, unless it already ran.
    fn start_wallpaper_entry(&mut self, output: &str, now: Instant) {
        self.wallpaper_entry
            .entry(output.to_string())
            .or_insert(now);
    }
}

/// The session intro lifted at `now`: start the wallpaper entry on every screen
/// whose wallpaper already has a buffer. The frame that drops the cover then
/// draws the entry's first frame, and so does a capture taken before a screen's
/// next live frame, which would otherwise show the wallpaper at full strength
/// for one frame. A wallpaper with no buffer yet starts on its first live draw.
pub fn start_wallpaper_entries(state: &mut WorkspaceCore, now: Instant) {
    if state.reduced_animations {
        return;
    }
    let outputs: Vec<Output> = state.space.outputs().cloned().collect();
    for output in outputs {
        let ready = {
            let map = layer_map_for_output(&output);
            let ready = map.layers().any(|l| {
                is_wallpaper_namespace(l.namespace())
                    && smithay::backend::renderer::utils::with_renderer_surface_state(
                        l.wl_surface(),
                        |s| s.buffer().is_some(),
                    )
                    .unwrap_or(false)
            });
            ready
        };
        if ready {
            state.polish.start_wallpaper_entry(&output.name(), now);
        }
    }
}

// ---------------------------------------------------------------------------
// The clipping shader

const CLIP_FRAG: &str = r#"
#version 100

//_DEFINES_

#if defined(EXTERNAL)
#extension GL_OES_EGL_image_external : require
#endif

// Half floats miss the arc of a wide window by a pixel and more.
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

// The drawn size in pixels, the source crop in texture units (x, y, w, h), the
// rounded rectangle and the whole surface relative to the drawn rectangle (x, y, w, h),
// the corner radius, and an extra fade for an opening or closing window. `whole` is
// empty for a surface that is only a part of the window.
uniform vec2 size;
uniform vec4 src_uv;
uniform vec4 clip;
uniform vec4 whole;
uniform float radius;
uniform float fade;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

vec4 texel(vec2 uv) {
    vec4 color = texture2D(tex, uv);
#if defined(NO_ALPHA)
    color.a = 1.0;
#endif
    return color;
}

// What the app drew at q, in pixels from the corner of the rounded rectangle.
vec4 drawn(vec2 q) {
    vec2 at = q + clip.xy;
    vec2 end = whole.xy + whole.zw;
    if (at.x < whole.x || at.y < whole.y || at.x > end.x || at.y > end.y)
        return vec4(0.0);
    return texel(src_uv.xy + at / size * src_uv.zw);
}

void main() {
    vec4 color = texel(v_coords);

    // v_coords are texture units over the source crop; back to drawn pixels.
    vec2 p = (v_coords - src_uv.xy) / src_uv.zw * size - clip.xy;
    // A radius larger than half the rectangle would turn clamp's bounds around.
    float r = min(radius, 0.5 * min(clip.z, clip.w));
    // From the middle of the corner's arc. Both parts count only in a corner, in and
    // outside of the rectangle.
    vec2 c = vec2(clamp(p.x, r, clip.z - r), clamp(p.y, r, clip.w - r));
    vec2 v = p - c;
    float d = length(v) - r;
    if (r > 0.0 && v.x != 0.0 && v.y != 0.0 && d > -0.5) {
        float gone = smoothstep(-0.5, 0.5, d);
        vec4 beside = vec4(0.0);
        if (whole.z > 0.0) {
            vec2 s = sign(v);
            // The window inside of the corner, and at both edges a little further along. In
            // a see-through window one of them can be on a letter.
            vec2 along = min(vec2(2.0 * r), 0.5 * clip.zw - r);
            float body = min(drawn(c).a, min(drawn(c + s * vec2(-along.x, r - 1.5)).a,
                                             drawn(c + s * vec2(r - 1.5, -along.y)).a));
            if (drawn(c + s * 0.7071 * r).a < 0.92 * body) {
                // Less than all of it on the arc: the app rounds this corner as much itself,
                // or more, and has drawn the shadow for it too.
                gone = 0.0;
            } else {
                // The app drew the shadow of a square corner. Bend the shadow beside the two
                // edges around the arc, each point as far away from it as from the edge.
                float e = r + max(d, 0.5);
                vec2 w = v * v / dot(v, v);
                beside = w.x * drawn(vec2(c.x + s.x * e, c.y))
                    + w.y * drawn(vec2(c.x, c.y + s.y * e));
            }
        } else if (p.x < 0.0 || p.y < 0.0 || p.x > clip.z || p.y > clip.w) {
            // A strip of the shadow, or a menu that hangs over the corner.
            gone = 0.0;
        }
        color = mix(color, beside, gone);
    }
    color = color * alpha * fade;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
"#;

/// The compiled clip shader, kept on the renderer's EGL context so it is built
/// once per GPU and goes with it.
struct ClipProgram(Option<GlesTexProgram>);

pub(crate) fn clip_program(renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
    if let Some(p) = renderer.egl_context().user_data().get::<ClipProgram>() {
        return p.0.clone();
    }
    let compiled = renderer
        .compile_custom_texture_shader(
            CLIP_FRAG,
            &[
                UniformName::new("size", UniformType::_2f),
                UniformName::new("src_uv", UniformType::_4f),
                UniformName::new("clip", UniformType::_4f),
                UniformName::new("whole", UniformType::_4f),
                UniformName::new("radius", UniformType::_1f),
                UniformName::new("fade", UniformType::_1f),
            ],
        )
        .map_err(|e| tracing::warn!(error = ?e, "scene: the corner shader failed to compile; windows stay square"))
        .ok();
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| ClipProgram(compiled.clone()));
    compiled
}

// ---------------------------------------------------------------------------
// The clipped element

/// A window surface drawn through the clip shader: the corners of `clip`
/// rounded by `radius`, the whole picture multiplied by `fade`.
///
/// A window at rest keeps the inner element's id and damage, so the damage
/// tracker repaints only what changed in it. A fading window, or any window on
/// a frame after the radius changed, gets an id of its own for the frame, which
/// repaints its whole area.
pub struct Clipped {
    /// Shared with the snapshot kept for the close animation.
    inner: Rc<WaylandSurfaceRenderElement<GlesRenderer>>,
    program: Option<GlesTexProgram>,
    /// The inner element's geometry at the output scale, output-local physical.
    natural: Rectangle<i32, Physical>,
    /// The rounded rectangle, output-local physical.
    clip: Rectangle<i32, Physical>,
    radius: f32,
    fade: f32,
    own_id: Option<Id>,
}

impl Clipped {
    pub fn new(
        inner: Rc<WaylandSurfaceRenderElement<GlesRenderer>>,
        program: Option<GlesTexProgram>,
        scale: f64,
        clip: Rectangle<i32, Physical>,
        radius: f32,
        fade: f32,
        fresh: bool,
    ) -> Self {
        let natural = inner.geometry(Scale::from(scale));
        let own_id = (fade < 1.0 || fresh).then(Id::new);
        Self {
            inner,
            program,
            natural,
            clip,
            radius,
            fade,
            own_id,
        }
    }

    /// A surface drawn as it is, in a list that also holds rounded windows.
    pub fn plain(inner: WaylandSurfaceRenderElement<GlesRenderer>) -> Self {
        Self {
            inner: Rc::new(inner),
            program: None,
            natural: Rectangle::default(),
            clip: Rectangle::default(),
            radius: 0.0,
            fade: 1.0,
            own_id: None,
        }
    }

    /// Whether this surface is as large as the window, give or take a rounded pixel. Only
    /// then the shader can take the shadow for a corner from beside the edges.
    fn covers(&self) -> bool {
        let clip = self.clip;
        self.natural
            .intersection(clip)
            .is_some_and(|s| s.size.w + 2 >= clip.size.w && s.size.h + 2 >= clip.size.h)
    }
}

/// `clip` in pixels of a drawn rectangle of size `dst`, and how much smaller
/// than `natural` the surface is drawn. `full` is the surface's whole source
/// and `src` the part of it that `dst` shows: less than all of it under a crop.
fn clip_in(
    full: Rectangle<f64, BufferCoords>,
    src: Rectangle<f64, BufferCoords>,
    dst: Size<i32, Physical>,
    natural: Rectangle<i32, Physical>,
    clip: Rectangle<i32, Physical>,
) -> (Rectangle<f64, Physical>, f64, f64) {
    // Drawn pixels per source unit, and per pixel of the natural size.
    let sx = dst.w as f64 / src.size.w.max(1e-6);
    let sy = dst.h as f64 / src.size.h.max(1e-6);
    let rx = sx * full.size.w / natural.size.w.max(1) as f64;
    let ry = sy * full.size.h / natural.size.h.max(1) as f64;
    let rect = Rectangle::new(
        (
            (clip.loc.x - natural.loc.x) as f64 * rx - (src.loc.x - full.loc.x) * sx,
            (clip.loc.y - natural.loc.y) as f64 * ry - (src.loc.y - full.loc.y) * sy,
        )
            .into(),
        (clip.size.w as f64 * rx, clip.size.h as f64 * ry).into(),
    );
    (rect, rx, ry)
}

fn parts(r: Rectangle<f64, Physical>) -> (f32, f32, f32, f32) {
    let [x, y, w, h] = [r.loc.x, r.loc.y, r.size.w, r.size.h].map(|v| v as f32);
    (x, y, w, h)
}

impl Element for Clipped {
    fn id(&self) -> &Id {
        self.own_id.as_ref().unwrap_or_else(|| self.inner.id())
    }

    fn current_commit(&self) -> CommitCounter {
        self.inner.current_commit()
    }

    fn src(&self) -> Rectangle<f64, BufferCoords> {
        self.inner.src()
    }

    fn geometry(&self, scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.inner.geometry(scale)
    }

    fn transform(&self) -> Transform {
        self.inner.transform()
    }

    fn damage_since(
        &self,
        scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        let damage = self.inner.damage_since(scale, commit);
        let r = self.radius.ceil() as i32;
        if r <= 0 || damage.is_empty() || !self.covers() {
            return damage;
        }
        // The shader draws a corner from pixels beside it, so it changes along with them.
        let geo = self.inner.geometry(scale);
        let start = self.clip.loc - geo.loc;
        let end = start + self.clip.size;
        let size = geo.size.to_point();
        let mut all: Vec<_> = damage.into_iter().collect();
        let given = all.len();
        for (x0, x1) in [(0, start.x + r + 1), (end.x - r - 1, size.x)] {
            for (y0, y1) in [(0, start.y + r + 1), (end.y - r - 1, size.y)] {
                // It looks up to 3 r along the edges.
                let near = Rectangle::<i32, Physical>::from_extremities(
                    (x0 - 2 * r, y0 - 2 * r),
                    (x1 + 2 * r, y1 + 2 * r),
                );
                if all[..given].iter().any(|d| d.overlaps(near)) {
                    all.push(Rectangle::from_extremities((x0, y0), (x1, y1)));
                }
            }
        }
        DamageSet::from_slice(&all)
    }

    fn opaque_regions(&self, scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        // The corners are see-through now, and a fading window is all the way.
        if self.fade < 1.0 {
            return OpaqueRegions::default();
        }
        let r = self.radius.ceil() as i32;
        if r <= 0 {
            return self.inner.opaque_regions(scale);
        }
        // A 1x1 clipboard window has no opaque interior. Check before
        // constructing the inset since Smithay requires nonnegative sizes.
        if self.clip.size.w <= 2 * r || self.clip.size.h <= 2 * r {
            return OpaqueRegions::default();
        }
        // Opaque regions are element-relative; the clip is output-local.
        let geo = self.inner.geometry(scale);
        let inset = Rectangle::<i32, Physical>::new(
            (
                self.clip.loc.x - geo.loc.x + r,
                self.clip.loc.y - geo.loc.y + r,
            )
                .into(),
            (self.clip.size.w - 2 * r, self.clip.size.h - 2 * r).into(),
        );
        let kept: Vec<Rectangle<i32, Physical>> = self
            .inner
            .opaque_regions(scale)
            .iter()
            .filter_map(|o| o.intersection(inset))
            .collect();
        OpaqueRegions::from_slice(&kept)
    }

    fn alpha(&self) -> f32 {
        self.inner.alpha()
    }

    fn kind(&self) -> Kind {
        self.inner.kind()
    }
}

impl RenderElement<GlesRenderer> for Clipped {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        // A rotated or flipped buffer maps texture units to another corner of
        // the drawn rectangle; those (rare) windows are drawn square.
        let Some(program) = self
            .program
            .as_ref()
            .filter(|_| self.inner.transform() == Transform::Normal)
        else {
            return self.inner.draw(frame, src, dst, damage, opaque_regions);
        };
        let tex = match self.inner.texture() {
            // The same goes for one that is upside down.
            smithay::backend::renderer::element::surface::WaylandSurfaceTexture::Texture(t)
                if !t.is_y_inverted() =>
            {
                smithay::backend::renderer::Texture::size(t)
            }
            _ => return self.inner.draw(frame, src, dst, damage, opaque_regions),
        };
        let (tw, th) = (tex.w.max(1) as f32, tex.h.max(1) as f32);
        let src_uv = (
            src.loc.x as f32 / tw,
            src.loc.y as f32 / th,
            (src.size.w as f32 / tw).max(1e-6),
            (src.size.h as f32 / th).max(1e-6),
        );
        // `dst` is the natural geometry, or a scaled and cropped copy of it: the
        // clip follows the same scaling and the same crop.
        let full = self.inner.src();
        let (clip, rx, ry) = clip_in(full, src, dst.size, self.natural, self.clip);
        let whole = if self.covers() {
            clip_in(full, src, dst.size, self.natural, self.natural).0
        } else {
            Rectangle::default()
        };
        let uniforms = vec![
            Uniform::new("size", (dst.size.w as f32, dst.size.h as f32)),
            Uniform::new("src_uv", src_uv),
            Uniform::new("clip", parts(clip)),
            Uniform::new("whole", parts(whole)),
            Uniform::new(
                "radius",
                ((self.radius as f64 * rx.min(ry)) as f32)
                    .min(0.5 * clip.size.w.min(clip.size.h) as f32),
            ),
            Uniform::new("fade", self.fade),
        ];
        frame.override_default_tex_program(program.clone(), uniforms);
        let r = self.inner.draw(frame, src, dst, damage, opaque_regions);
        frame.clear_tex_program_override();
        r
    }

    fn underlying_storage(
        &self,
        renderer: &mut GlesRenderer,
    ) -> Option<smithay::backend::renderer::element::UnderlyingStorage<'_>> {
        // A rounded or fading window cannot go on a hardware plane as it is.
        if self.radius > 0.0 || self.fade < 1.0 {
            return None;
        }
        self.inner.underlying_storage(renderer)
    }
}

smithay::backend::renderer::element::render_elements! {
    /// One frame's worth of the 1:1 scene.
    pub SceneElement<=GlesRenderer>;
    /// A layer surface, a popup, or a window the shader cannot serve: drawn as is.
    Surface = WaylandSurfaceRenderElement<GlesRenderer>,
    /// A window surface with rounded corners, in place.
    Clipped = Clipped,
    /// A window surface in flight: scaled and moved to where the animation has it.
    Moved = RelocateRenderElement<RescaleRenderElement<Clipped>>,
    /// The wallpaper during its login entry, zoomed about the screen's centre.
    Entering = RescaleRenderElement<WaylandSurfaceRenderElement<GlesRenderer>>,
    /// The blurred backdrop of a shell surface (see `crate::blur`).
    Blur = crate::blur::BlurElement,
    Magic = crate::magic::wave::Band,
    MagicTrail = crate::magic::trail::TrailElement,
    Plain = smithay::backend::renderer::element::solid::SolidColorRenderElement,
}

// ---------------------------------------------------------------------------
// The scene

/// A window's surface elements scaled to `shown` and drawn there, where `rect`
/// is the rectangle the elements were built for. Both output-local physical.
pub(crate) fn in_flight(
    clipped: Clipped,
    rect: Rectangle<i32, Physical>,
    shown: Rectangle<i32, Physical>,
    extra: f64,
) -> SceneElement {
    let sx = shown.size.w as f64 / rect.size.w.max(1) as f64 * extra;
    let sy = shown.size.h as f64 / rect.size.h.max(1) as f64 * extra;
    let scaled = RescaleRenderElement::from_element(clipped, rect.loc, Scale { x: sx, y: sy });
    // Scaling about `rect.loc` leaves the picture spanning `rect.size * s` from
    // there; shift it so its centre sits on `shown`'s centre.
    let scaled_w = (rect.size.w as f64 * sx).round() as i32;
    let scaled_h = (rect.size.h as f64 * sy).round() as i32;
    let dx = shown.loc.x + shown.size.w / 2 - (rect.loc.x + scaled_w / 2);
    let dy = shown.loc.y + shown.size.h / 2 - (rect.loc.y + scaled_h / 2);
    SceneElement::Moved(RelocateRenderElement::from_element(
        scaled,
        (dx, dy),
        Relocate::Relative,
    ))
}

pub(crate) fn lower_layer_popup_elements<'a>(
    renderer: &'a mut GlesRenderer,
    map: &smithay::desktop::LayerMap,
    surface: &LayerSurface,
    scale: f64,
) -> impl Iterator<Item = WaylandSurfaceRenderElement<GlesRenderer>> + 'a {
    crate::popuporder::lower_layer_popups(map, surface).flat_map(move |(popup, loc)| {
        render_elements_from_surface_tree::<_, WaylandSurfaceRenderElement<_>>(
            renderer,
            popup.wl_surface(),
            loc.to_physical_precise_round(scale),
            scale,
            1.0,
            Kind::Unspecified,
        )
    })
}

/// The wallpaper's alpha and zoom `t` of the way through its login entry:
/// it fades in from black while it settles from a slight zoom, on `curve`.
fn wallpaper_entry_look(t: f64, curve: crate::easing::Curve) -> (f32, f64) {
    // Kept in [0, 1]: past 1 the alpha breaks, and a zoom below 1 would show
    // black edges around the wallpaper.
    let e = curve.ease_unit(t);
    (
        e as f32,
        WALLPAPER_ENTRY_ZOOM - (WALLPAPER_ENTRY_ZOOM - 1.0) * e,
    )
}

/// Whether a layer surface is one of workspace-wallpaper's per-output backgrounds.
fn is_wallpaper_namespace(namespace: &str) -> bool {
    namespace.starts_with("workspace-wallpaper:")
}

/// Bottom and background surface trees with the wallpaper's login entry.
#[allow(clippy::too_many_arguments)]
fn lower_layer_elements<'a>(
    polish: &mut Polish,
    renderer: &mut GlesRenderer,
    map: &smithay::desktop::LayerMap,
    layers: impl IntoIterator<Item = &'a LayerSurface>,
    scale: f64,
    output: &str,
    may_start_entry: bool,
    now: Instant,
    out: &mut Vec<SceneElement>,
) {
    for surface in layers {
        let Some(geo) = map.layer_geometry(surface) else {
            continue;
        };
        let entry = if is_wallpaper_namespace(surface.namespace()) {
            let has_buffer = may_start_entry
                && smithay::backend::renderer::utils::with_renderer_surface_state(
                    surface.wl_surface(),
                    |s| s.buffer().is_some(),
                )
                .unwrap_or(false);
            polish.wallpaper_entry_progress(output, now, has_buffer)
        } else {
            None
        };
        let loc: smithay::utils::Point<i32, Physical> = geo.loc.to_physical_precise_round(scale);
        let (alpha, zoom) = entry.map_or((1.0, 1.0), |t| wallpaper_entry_look(t, polish.curve));
        let elements: Vec<WaylandSurfaceRenderElement<_>> = render_elements_from_surface_tree(
            renderer,
            surface.wl_surface(),
            loc,
            scale,
            alpha,
            Kind::Unspecified,
        );
        if entry.is_none() {
            out.extend(elements.into_iter().map(SceneElement::Surface));
            continue;
        }
        let size: smithay::utils::Size<i32, Physical> = geo.size.to_physical_precise_round(scale);
        let centre =
            smithay::utils::Point::<i32, Physical>::from((loc.x + size.w / 2, loc.y + size.h / 2));
        out.extend(elements.into_iter().map(|e| {
            SceneElement::Entering(RescaleRenderElement::from_element(
                e,
                centre,
                Scale::from(zoom),
            ))
        }));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScenePass {
    Primary,
    Mirror,
    Capture,
}

/// Only the primary renderer keeps window snapshots for the close animation.
/// Mirrors still need the visible crop outline. Captures omit all effects.
pub fn scene_elements(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    pass: ScenePass,
) -> Vec<SceneElement> {
    let record = pass == ScenePass::Primary;
    let scale = output.current_scale().fractional_scale();
    let Some(output_geo) = state.space.output_geometry(output) else {
        return Vec::new();
    };
    let cfg = windows_config();
    state.polish.curve = cfg.curve;
    let animate = cfg.animations && !state.reduced_animations;
    // No glide while a pointer grab is moving things (a drag, a gutter): the
    // windows follow the hand at once.
    let grabbed = state.seat.get_pointer().is_some_and(|p| p.is_grabbed());
    let radius = cfg.radius as f32 * scale as f32;
    let max_inset = maximized_inset();
    let program = if cfg.radius > 0 || animate {
        clip_program(renderer)
    } else {
        None
    };
    let now = Instant::now();
    let out_name = output.name();
    let mut out: Vec<SceneElement> = Vec::new();

    // A fullscreen window on this screen covers its bars (`crate::barhide`). This
    // scene only draws with no overview and no workspace slide, where the bars
    // are all the way in or all the way out, so there is no position to slide.
    let has_popups = state.has_popups();
    let bars_hidden = crate::barhide::hidden(state, output) > 0.0;
    let map = layer_map_for_output(output);
    // The system modal is left out: the frame builder draws it above everything
    // (`crate::overview::modal_elements`).
    let buckets = crate::popuporder::LayerBuckets::from_map_rev(&map, |s| {
        !(crate::overview::is_live_modal(state, s.wl_surface())
            || state.reveal.hidden(s)
            || crate::overview::grid_put_away(state, s.namespace())
            || (pass == ScenePass::Capture && state.is_prompt_surface(s.wl_surface()))
            || (state.capture_hides_shot && state.is_shot_surface(s.wl_surface()))
            // A picture without the marks leaves the whole Magic Cursor sheet
            // out, not just its glow.
            || (pass == ScenePass::Capture
                && !state.capture_marks
                && s.namespace() == crate::magic::NAMESPACE))
    });
    let mut magic_layer = None;
    for chrome in buckets.chrome_passes(has_popups) {
        let kind = chrome.layer();
        if (bars_hidden && kind == Layer::Top) || (!has_popups && is_lower_layer(kind)) {
            continue;
        }
        for surface in buckets.on(chrome) {
            if is_lower_layer(kind) {
                out.extend(
                    lower_layer_popup_elements(renderer, &map, surface, scale)
                        .map(SceneElement::Surface),
                );
            } else if let Some(geo) = map.layer_geometry(surface) {
                let loc = if kind == Layer::Top {
                    state.reveal.place(surface, geo, output_geo.size, 0.0).0
                } else {
                    geo.loc
                };
                crate::overview::push_surface_tree_with_popups(
                    renderer,
                    surface.wl_surface(),
                    loc,
                    state.magic_alpha(surface, record),
                    scale,
                    has_popups,
                    &mut out,
                    SceneElement::Surface,
                );
                if (pass != ScenePass::Capture || state.capture_marks)
                    && state.magic.sheet_open()
                    && surface.namespace() == "workspace-magic"
                {
                    magic_layer = Some(out.len());
                }
            }
        }
    }

    // A radius change repaints every window once: at rest they report no damage.
    // Only a live pass consumes the change, for its own output's tracker.
    let fresh = record && state.polish.radius_seen.get(&out_name) != Some(&radius);
    if record {
        state.polish.radius_seen.insert(out_name.clone(), radius);
    }

    // Closing pictures go back in at the depth they had: a covered window that
    // closes shrinks away behind what covered it, a top one above everything.
    state
        .polish
        .closing
        .retain(|c| progress(c.since, CLOSE_MS, now) < 1.0);
    let context = smithay::backend::renderer::Renderer::context_id(renderer);
    let mut closing: Vec<(usize, Vec<SceneElement>)> = Vec::new();
    for c in state
        .polish
        .closing
        .iter()
        .filter(|c| c.snap.output == out_name && c.snap.context == context)
    {
        // The scale may go a little past END_SCALE on the springy curve; the
        // fade stays in [0, 1].
        let t = cfg.curve.ease(progress(c.since, CLOSE_MS, now));
        let fade = (1.0 - t).clamp(0.0, 1.0) as f32;
        let k = 1.0 - (1.0 - END_SCALE) * t;
        let rect = c.snap.rect.to_physical_precise_round(scale);
        let mut els = Vec::with_capacity(c.snap.elements.len());
        for e in &c.snap.elements {
            let clipped = Clipped::new(
                Rc::clone(e),
                program.clone(),
                scale,
                rect,
                c.snap.radius,
                fade,
                true,
            );
            els.push(in_flight(clipped, rect, rect, k));
        }
        closing.push((c.snap.depth, els));
    }
    closing.sort_by_key(|(d, _)| *d);
    let mut closing = closing.into_iter().peekable();

    // The stack, top-most first, windows on this output only.
    let windows: Vec<Window> = state.space.elements().rev().cloned().collect();
    let mut depth = 0usize;
    // The windows this pass draws, so pictures of the others can be dropped.
    let mut drawn: HashSet<WinId> = HashSet::new();
    for window in windows {
        while closing.peek().is_some_and(|(d, _)| *d <= depth) {
            let (_, els) = closing.next().unwrap();
            out.extend(els);
        }
        let Some(actual) = state.space.element_geometry(&window) else {
            continue;
        };
        if !state.shown_on(&window, &out_name) {
            continue;
        }
        // Popups count: one may reach this output while its window does not.
        let mut placed_bbox = window.bbox_with_popups();
        placed_bbox.loc += actual.loc - window.geometry().loc;
        // A window gliding over from another screen is still drawn where its
        // picture is, so the animated rect counts for the cull as well.
        let id = crate::layout::window_state(&window).map(|s| s.id);
        let waiting = state.polish.home_resize.filter(|(w, _)| Some(*w) == id);
        let mut resize = None;
        if let Some((_, target)) = waiting {
            if actual.loc == target.loc
                && actual.size != target.size
                && window.toplevel().is_some_and(|t| {
                    t.current_state().size != Some(target.size)
                        && t.with_pending_state(|s| s.size) == Some(target.size)
                })
            {
                if !output_geo.overlaps(target) {
                    continue;
                }
                resize = Some(target);
            } else if record {
                state.polish.home_resize = None;
            }
        }
        let gliding = id
            .filter(|_| animate)
            .map(|id| state.polish.peek_rect(id, actual, now));
        if !output_geo.overlaps(placed_bbox) && !gliding.is_some_and(|g| output_geo.overlaps(g)) {
            continue;
        }
        depth += 1;
        if animate {
            if let Some(id) = id {
                drawn.insert(id);
            }
        }
        // Render location: the surface's origin, output-local physical.
        let loc =
            (actual.loc - window.geometry().loc - output_geo.loc).to_physical_precise_round(scale);
        let Some(toplevel) = window.toplevel() else {
            // Not an xdg toplevel (an X11 window): drawn as before, square.
            out.extend(
                AsRenderElements::<GlesRenderer>::render_elements::<
                    WaylandSurfaceRenderElement<GlesRenderer>,
                >(&window, renderer, loc, Scale::from(scale), 1.0)
                .into_iter()
                .map(SceneElement::Surface),
            );
            continue;
        };
        let surface = toplevel.wl_surface().clone();
        let square = is_square(&window, max_inset);
        let radius = if square { 0.0 } else { radius };

        // Popups first (in front), never clipped: a menu hangs outside the window.
        if has_popups {
            for (popup, offset) in crate::popuporder::popups_front_first_iter(&surface) {
                let off = (window.geometry().loc + offset - popup.geometry().loc)
                    .to_physical_precise_round(scale);
                out.extend(
                    render_elements_from_surface_tree::<
                        GlesRenderer,
                        WaylandSurfaceRenderElement<GlesRenderer>,
                    >(
                        renderer,
                        popup.wl_surface(),
                        loc + off,
                        Scale::from(scale),
                        1.0,
                        Kind::Unspecified,
                    )
                    .into_iter()
                    .map(SceneElement::Surface),
                );
            }
        }

        let rect = Rectangle::new(actual.loc - output_geo.loc, actual.size)
            .to_physical_precise_round(scale);
        let elements: Vec<Rc<WaylandSurfaceRenderElement<GlesRenderer>>> =
            render_elements_from_surface_tree::<
                GlesRenderer,
                WaylandSurfaceRenderElement<GlesRenderer>,
            >(
                renderer,
                &surface,
                loc,
                Scale::from(scale),
                1.0,
                Kind::Unspecified,
            )
            .into_iter()
            .map(Rc::new)
            .collect();

        let (presented, opening) = match id {
            _ if resize.is_some() => (resize.unwrap_or(actual), None),
            Some(id) if animate => {
                if record && !elements.is_empty() {
                    // The picture for a later close: the same elements, shared.
                    state.polish.snapshots.insert(
                        (id, out_name.clone()),
                        Snapshot {
                            output: out_name.clone(),
                            context: context.clone(),
                            rect: Rectangle::new(actual.loc - output_geo.loc, actual.size),
                            depth: depth - 1,
                            radius,
                            elements: elements.iter().map(Rc::clone).collect(),
                        },
                    );
                }
                let presented = if record {
                    state.polish.presented_rect(id, actual, now, !grabbed)
                } else {
                    state.polish.peek_rect(id, actual, now)
                };
                let opening = if elements.is_empty() {
                    None
                } else {
                    state.polish.opening(id, now, record)
                };
                (presented, opening)
            }
            Some(id) => {
                // Animations are off for this frame: a window registered for an
                // open animation is shown as it is, and stays so should they come
                // back on before it would have finished.
                if record {
                    state.polish.opened.remove(&id);
                }
                (actual, None)
            }
            None => (actual, None),
        };

        let fade = opening.map_or(1.0, |t| t.clamp(0.0, 1.0) as f32);
        let moving = presented != actual || opening.is_some();
        for e in elements {
            let clipped = Clipped::new(e, program.clone(), scale, rect, radius, fade, fresh);
            if !moving {
                out.push(SceneElement::Clipped(clipped));
                continue;
            }
            let shown = Rectangle::new(presented.loc - output_geo.loc, presented.size)
                .to_physical_precise_round(scale);
            let k = opening.map_or(1.0, |t| open_scale(t, square, cfg.curve));
            out.push(in_flight(clipped, rect, shown, k));
        }
    }
    for (_, els) in closing {
        out.extend(els);
    }
    if record {
        state.polish.prune_snapshots(&out_name, &drawn);
    }

    // Only a live pass starts the wallpaper entry, and only in the first
    // seconds after the session intro lifted (crate::intro).
    let may_start_entry = record
        && !state.reduced_animations
        && state
            .intro
            .lifted_at()
            .is_some_and(|at| at.elapsed() < WALLPAPER_ENTRY_WINDOW);
    lower_layer_elements(
        &mut state.polish,
        renderer,
        &map,
        buckets.lower(),
        scale,
        &out_name,
        may_start_entry,
        now,
        &mut out,
    );
    drop(map);
    // No wallpaper yet, or none at all: the plain colour the overview shows too.
    // An element, not the clear colour, so that a change of style repaints it.
    if let Some(color) = state.bare_color(output) {
        use smithay::backend::renderer::element::solid::{
            SolidColorBuffer, SolidColorRenderElement,
        };
        let bare = state
            .bare_desktop
            .entry(out_name.clone())
            .or_insert_with(|| SolidColorBuffer::new((0, 0), color));
        // A pixel over the edge, for the rounding at a fractional scale.
        bare.update((output_geo.size.w + 1, output_geo.size.h + 1), color);
        out.push(SceneElement::Plain(SolidColorRenderElement::from_buffer(
            bare,
            (0, 0),
            scale,
            1.0,
            Kind::Unspecified,
        )));
    } else {
        state.bare_desktop.remove(&out_name);
    }
    let marks = record || pass == ScenePass::Capture && state.capture_marks;
    if marks && animate && state.magic.enabled() {
        state.draw_magic_comet(renderer, output, &mut out);
    }
    if record && state.magic.enabled() {
        state.draw_magic_trail(renderer, output, &mut out);
    }
    if let Some(at) = magic_layer {
        state.draw_magic_wave(renderer, output, &mut out, at, pass != ScenePass::Primary);
    }
    out
}

/// How a window that is opening looks in a scene other than the 1:1 one (the
/// overview, a workspace slide): its fade and its scale, `(1, 1)` for a window
/// that stands. All scenes share one clock, which starts on the first live frame
/// that draws the window in any of them. Were it left to the 1:1 scene, a window
/// the overview had already shown whole would start from nothing again on the
/// first desktop frame.
pub(crate) fn opening_look(state: &mut WorkspaceCore, window: &Window, live: bool) -> (f32, f64) {
    const STANDS: (f32, f64) = (1.0, 1.0);
    let Some(id) = crate::layout::window_state(window).map(|s| s.id) else {
        return STANDS;
    };
    if !state.polish.opened.contains_key(&id) {
        return STANDS;
    }
    if !state.window_animations() {
        if live {
            state.polish.opened.remove(&id);
        }
        return STANDS;
    }
    // Nothing to draw yet: the clock waits for the first buffer.
    let has_picture = window.toplevel().is_some_and(|t| {
        smithay::backend::renderer::utils::with_renderer_surface_state(t.wl_surface(), |s| {
            s.buffer().is_some()
        }) == Some(true)
    });
    if !has_picture {
        return STANDS;
    }
    let curve = curve();
    state.polish.curve = curve;
    state
        .polish
        .opening(id, Instant::now(), live)
        .map_or(STANDS, |t| {
            let square = is_square(window, maximized_inset());
            (t.clamp(0.0, 1.0) as f32, open_scale(t, square, curve))
        })
}

/// `rect` scaled by `k` about its centre.
pub(crate) fn scaled_about_centre(
    rect: Rectangle<i32, Logical>,
    k: f64,
) -> Rectangle<i32, Logical> {
    let at = |v: i32| (f64::from(v) * k).round() as i32;
    let size = Size::from((at(rect.size.w), at(rect.size.h)));
    let loc = rect.loc + Point::from(((rect.size.w - size.w) / 2, (rect.size.h - size.h) / 2));
    Rectangle::new(loc, size)
}

/// The scale of a window `t` of the way through its open animation. On the
/// springy curve `t` goes a little past 1, and so does the scale: a window
/// with a gap around it grows a few pixels past its frame and settles back.
/// One that fills its screen edge to edge (`square`) stops at 1, so its
/// edges never leave the screen. The springy curve starts from
/// [`SPRINGY_OPEN_SCALE`], every other curve from [`END_SCALE`].
fn open_scale(t: f64, square: bool, curve: crate::easing::Curve) -> f64 {
    let from = match curve {
        crate::easing::Curve::Springy => SPRINGY_OPEN_SCALE,
        _ => END_SCALE,
    };
    let t = if square { t.min(1.0) } else { t };
    from + (1.0 - from) * t
}

/// Whether `window` is drawn square. A fullscreen or maximised window fills its
/// screen edge to edge: square, and free to go on a hardware plane. One
/// maximised with the edge gap (`max_inset`) keeps its corners.
fn is_square(window: &Window, max_inset: bool) -> bool {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
    let Some(toplevel) = window.toplevel() else {
        return true;
    };
    let states = toplevel.current_state().states;
    square_corners(
        states.contains(XdgState::Fullscreen) || crate::compositor_fullscreen::is_on(window),
        states.contains(XdgState::Maximized),
        max_inset,
    )
}

/// Whether a maximised window keeps the screen edge gap. It does not touch the
/// edges then, so it keeps its rounded corners.
fn maximized_inset() -> bool {
    let l = crate::state::layout_config();
    l.maximize_gap && crate::layout::tiled::even_px(l.edge_margin) > 0
}

/// The corner radius `window` is drawn with, in physical pixels.
pub(crate) fn window_radius(window: &Window, scale: f64) -> f32 {
    if is_square(window, maximized_inset()) {
        0.0
    } else {
        windows_config().radius as f32 * scale as f32
    }
}

/// Whether a window is drawn with square corners. A fullscreen window is, in
/// either mode: compositor fullscreen wears the maximised state but fills the
/// whole screen, so the maximise gap never applies to it. A maximised one is,
/// unless it keeps the edge gap (`max_inset`).
fn square_corners(fullscreen: bool, maximized: bool, max_inset: bool) -> bool {
    fullscreen || (maximized && !max_inset)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// The overview draws a window at a third of its size and may cut it at the
    /// card's edge. The corners stay on the window's own corners.
    #[test]
    fn the_corners_follow_a_scaled_and_cropped_window() {
        let full = Rectangle::new((20.0, 10.0).into(), (900.0, 600.0).into());
        let natural = Rectangle::new((100, 50).into(), (900, 600).into());
        let clip = Rectangle::new((112, 62).into(), (876, 576).into());
        let (r, rx, ry) = clip_in(full, full, (300, 200).into(), natural, clip);
        assert!((rx - 1.0 / 3.0).abs() < 1e-9 && (ry - 1.0 / 3.0).abs() < 1e-9);
        assert_eq!((r.loc.x, r.loc.y), (4.0, 4.0));
        assert_eq!((r.size.w, r.size.h), (292.0, 192.0));
        // The right half of the same picture: the clip starts off to the left.
        let half = Rectangle::new((470.0, 10.0).into(), (450.0, 600.0).into());
        let (cut, rx, _) = clip_in(full, half, (150, 200).into(), natural, clip);
        assert!((rx - 1.0 / 3.0).abs() < 1e-9);
        assert_eq!((cut.loc.x, cut.loc.y), (-146.0, 4.0));
        assert_eq!((cut.size.w, cut.size.h), (292.0, 192.0));
    }

    #[test]
    fn fullscreen_is_square_even_with_the_maximise_gap() {
        assert!(
            square_corners(true, true, true),
            "compositor fullscreen wears maximised"
        );
        assert!(square_corners(true, false, true));
        assert!(square_corners(false, true, false), "maximised, no gap");
        assert!(
            !square_corners(false, true, true),
            "maximised with the gap keeps its corners"
        );
        assert!(!square_corners(false, false, false));
    }

    #[test]
    fn config_defaults_and_clamps() {
        let d = parse_windows_cfg(&serde_json::json!({}));
        assert_eq!(
            d,
            WindowsCfg {
                radius: 12,
                animations: true,
                curve: crate::easing::Curve::Smooth
            }
        );
        let c = parse_windows_cfg(
            &serde_json::json!({ "windows": { "radius": 200, "animations": false } }),
        );
        assert_eq!(
            c,
            WindowsCfg {
                radius: 64,
                animations: false,
                curve: crate::easing::Curve::Smooth
            }
        );
        let n = parse_windows_cfg(&serde_json::json!({ "windows": { "radius": -3 } }));
        assert_eq!(n.radius, 0);
        let junk = parse_windows_cfg(
            &serde_json::json!({ "windows": { "radius": "big", "animations": 1 } }),
        );
        assert_eq!(junk, WindowsCfg::default());
    }

    #[test]
    fn the_curve_comes_from_animations_curve() {
        use crate::easing::Curve;
        let read = |v: serde_json::Value| parse_windows_cfg(&v).curve;
        assert_eq!(read(serde_json::json!({})), Curve::Smooth);
        assert_eq!(
            read(serde_json::json!({ "animations": { "curve": "springy" } })),
            Curve::Springy
        );
        assert_eq!(
            read(
                serde_json::json!({ "animations": { "curve": "linear" }, "windows": { "radius": 4 } })
            ),
            Curve::Linear
        );
        assert_eq!(
            read(serde_json::json!({ "animations": { "curve": "ease-in-out" }, "windows": {} })),
            Curve::EaseInOut
        );
        // Unknown or wrong-typed values fall back to smooth.
        assert_eq!(
            read(serde_json::json!({ "animations": { "curve": "wobbly" } })),
            Curve::Smooth
        );
        assert_eq!(
            read(serde_json::json!({ "animations": { "curve": 3 } })),
            Curve::Smooth
        );
        assert_eq!(
            read(serde_json::json!({ "animations": "linear" })),
            Curve::Smooth
        );
    }

    #[test]
    fn wallpaper_entry_fades_in_from_black_and_settles_from_its_zoom() {
        let smooth = crate::easing::Curve::Smooth;
        assert_eq!(
            wallpaper_entry_look(0.0, smooth),
            (0.0, WALLPAPER_ENTRY_ZOOM)
        );
        assert_eq!(wallpaper_entry_look(1.0, smooth), (1.0, 1.0));
        let (alpha, zoom) = wallpaper_entry_look(0.5, smooth);
        assert!(
            alpha > 0.5 && alpha < 1.0,
            "eased out: past half way at the midpoint"
        );
        assert!(zoom > 1.0 && zoom < WALLPAPER_ENTRY_ZOOM);
        assert!(is_wallpaper_namespace("workspace-wallpaper:DP-3"));
        assert!(!is_wallpaper_namespace("workspace-bar:garden-top"));
        assert!(!is_wallpaper_namespace("workspace-dash:garden-dash"));
    }

    /// The springy curve bounces past 1: the wallpaper's alpha stays at most 1
    /// and its zoom never drops below 1 (that would show black edges).
    #[test]
    fn springy_wallpaper_entry_neither_overshoots_alpha_nor_zooms_out() {
        let springy = crate::easing::Curve::Springy;
        for i in 0..=1000 {
            let (alpha, zoom) = wallpaper_entry_look(i as f64 / 1000.0, springy);
            assert!((0.0..=1.0).contains(&alpha), "{i}: {alpha}");
            assert!((1.0..=WALLPAPER_ENTRY_ZOOM).contains(&zoom), "{i}: {zoom}");
        }
    }

    /// Opening on the springy curve: a window with a gap around it starts at
    /// 80 % and grows a few pixels past its frame, one that fills the screen
    /// stops at 1, and neither ever goes below the start scale.
    #[test]
    fn open_scale_overshoots_only_where_it_has_room() {
        let springy = crate::easing::Curve::Springy;
        assert_eq!(
            open_scale(springy.ease(0.0), false, springy),
            SPRINGY_OPEN_SCALE
        );
        let mut peak: f64 = 0.0;
        for i in 0..=1000 {
            let t = springy.ease(i as f64 / 1000.0);
            let k = open_scale(t, false, springy);
            assert!(k >= SPRINGY_OPEN_SCALE - 1e-12, "{i}: {k}");
            peak = peak.max(k);
            let full = open_scale(t, true, springy);
            assert!(
                (SPRINGY_OPEN_SCALE - 1e-12..=1.0).contains(&full),
                "{i}: {full}"
            );
        }
        // About 1.1 %: 11 px on a 1000 px window, 5 to 6 px on each side.
        assert!(peak > 1.010 && peak < 1.012, "{peak}");
        assert_eq!(open_scale(1.0, false, springy), 1.0);
        assert_eq!(open_scale(1.0, true, springy), 1.0);
    }

    /// Every curve but springy opens from END_SCALE and never passes 1.
    #[test]
    fn other_curves_open_from_end_scale() {
        for curve in [
            crate::easing::Curve::Smooth,
            crate::easing::Curve::EaseInOut,
            crate::easing::Curve::Linear,
        ] {
            assert_eq!(open_scale(curve.ease(0.0), false, curve), END_SCALE);
            for i in 0..=1000 {
                let k = open_scale(curve.ease(i as f64 / 1000.0), false, curve);
                assert!((END_SCALE - 1e-12..=1.0 + 1e-12).contains(&k), "{i}: {k}");
            }
        }
    }

    #[test]
    fn wallpaper_entry_starts_on_the_first_live_draw_and_plays_once() {
        let mut p = Polish::default();
        let t0 = Instant::now();
        // A capture or a pass before the wallpaper has a buffer starts nothing.
        assert_eq!(p.wallpaper_entry_progress("DP-3", t0, false), None);
        assert!(!p.anim_active(t0));
        // The first live draw starts the clock, per output.
        assert_eq!(p.wallpaper_entry_progress("DP-3", t0, true), Some(0.0));
        assert!(p.anim_active(t0), "the entry keeps frames coming");
        let mid = t0 + Duration::from_millis(WALLPAPER_ENTRY_MS / 2);
        let t = p
            .wallpaper_entry_progress("DP-3", mid, false)
            .expect("a capture reads the entry under way");
        assert!(t > 0.4 && t < 0.6);
        assert_eq!(
            p.wallpaper_entry_progress("DP-1", mid, true),
            Some(0.0),
            "each screen has its own clock"
        );
        // Done: no replay, even for a later live draw (a restarted wallpaper).
        let end = t0 + Duration::from_millis(WALLPAPER_ENTRY_MS);
        assert_eq!(p.wallpaper_entry_progress("DP-3", end, true), None);
        let later = end + Duration::from_millis(WALLPAPER_ENTRY_MS);
        assert_eq!(p.wallpaper_entry_progress("DP-1", later, true), None);
        assert!(!p.anim_active(later), "an idle desktop stops repainting");
    }

    #[test]
    fn an_entry_started_at_the_lift_reads_its_first_frame_in_a_capture() {
        let t0 = Instant::now();
        let mut p = Polish::default();
        // A capture before any live pass used to read None: full strength.
        p.start_wallpaper_entry("DP-3", t0);
        assert_eq!(p.wallpaper_entry_progress("DP-3", t0, false), Some(0.0));
        // A later start does not restart an entry under way.
        let mid = t0 + Duration::from_millis(WALLPAPER_ENTRY_MS / 2);
        p.start_wallpaper_entry("DP-3", mid);
        assert!(p
            .wallpaper_entry_progress("DP-3", mid, true)
            .is_some_and(|t| t > 0.0));
    }

    #[test]
    fn lerp() {
        let a = Rectangle::<i32, Logical>::new((0, 0).into(), (100, 100).into());
        let b = Rectangle::<i32, Logical>::new((100, 50).into(), (200, 300).into());
        assert_eq!(lerp_rect(a, b, 0.0), a);
        assert_eq!(lerp_rect(a, b, 1.0), b);
        let m = lerp_rect(a, b, 0.5);
        assert_eq!((m.loc.x, m.loc.y, m.size.w, m.size.h), (50, 25, 150, 200));
    }

    #[test]
    fn a_move_glides_and_a_grab_does_not() {
        let mut p = Polish::default();
        let a = Rectangle::<i32, Logical>::new((0, 0).into(), (100, 100).into());
        let b = Rectangle::<i32, Logical>::new((300, 0).into(), (100, 100).into());
        let now = Instant::now();
        assert_eq!(
            p.presented_rect(1, a, now, true),
            a,
            "a first placement is not a move"
        );
        assert!(p.tweens.is_empty());
        // Moved by the layout: the picture starts where it was and lags the target.
        assert_eq!(p.presented_rect(1, b, now, true), a);
        assert_eq!(p.tweens.get(&1).map(|t| (t.from, t.to)), Some((a, b)));
        let later = now + Duration::from_millis(MOVE_MS / 2);
        let shown = p.presented_rect(1, b, later, true);
        assert!(shown.loc.x > a.loc.x && shown.loc.x < b.loc.x, "mid-glide");
        assert!(p.anim_active(later));
        // Moved again mid-glide: re-aimed from where the picture is.
        let c = Rectangle::<i32, Logical>::new((50, 50).into(), (100, 100).into());
        let shown2 = p.presented_rect(1, c, later, true);
        assert_eq!(shown2, shown);
        assert_eq!(p.tweens.get(&1).map(|t| t.to), Some(c));
        // A grab moving the window: it follows the hand at once, no tween.
        let d = Rectangle::<i32, Logical>::new((70, 70).into(), (100, 100).into());
        assert_eq!(p.presented_rect(1, d, later, false), d);
        assert!(p.tweens.is_empty());
        // Done gliding: the picture is at the target and the tween is gone.
        let done = later + Duration::from_millis(MOVE_MS * 2);
        assert_eq!(
            p.presented_rect(1, b, done, true),
            d,
            "a new move starts from the last place"
        );
        assert_eq!(
            p.presented_rect(1, b, done + Duration::from_millis(MOVE_MS * 2), true),
            b
        );
        assert!(p.tweens.is_empty());
    }

    #[test]
    fn only_the_place_glides_and_the_window_keeps_its_size() {
        let mut p = Polish::default();
        let now = Instant::now();
        let a = Rectangle::<i32, Logical>::new((0, 0).into(), (400, 300).into());
        p.presented_rect(1, a, now, true);
        // A new size in the same place, a resize's last commit: no glide, and
        // no picture stretched from the old size.
        let bigger = Rectangle::<i32, Logical>::new((0, 0).into(), (600, 450).into());
        assert_eq!(p.presented_rect(1, bigger, now, true), bigger);
        assert!(p.tweens.is_empty());
        // Moved and resized at once: the place glides, the size is the new one.
        let moved = Rectangle::<i32, Logical>::new((300, 0).into(), (500, 450).into());
        assert_eq!(
            p.presented_rect(1, moved, now, true),
            Rectangle::new(bigger.loc, moved.size)
        );
        let mid = now + Duration::from_millis(MOVE_MS / 2);
        let shown = p.presented_rect(1, moved, mid, true);
        assert!(shown.loc.x > 0 && shown.loc.x < 300);
        assert_eq!(shown.size, moved.size);
        // A size change mid-glide keeps the glide going rather than restarting it.
        let resized = Rectangle::<i32, Logical>::new(moved.loc, (520, 460).into());
        let still = p.presented_rect(1, resized, mid, true);
        assert_eq!((still.loc, still.size), (shown.loc, resized.size));
        assert_eq!(p.peek_rect(1, resized, mid), still);
    }

    #[test]
    fn a_window_without_a_size_yet_does_not_glide_to_its_first_place() {
        let mut p = Polish::default();
        let now = Instant::now();
        let no_size = Rectangle::<i32, Logical>::new((0, 32).into(), (0, 0).into());
        let placed = Rectangle::<i32, Logical>::new((560, 256).into(), (800, 600).into());
        assert_eq!(p.presented_rect(1, no_size, now, true), no_size);
        assert_eq!(
            p.presented_rect(1, placed, now, true),
            placed,
            "no glide from the corner"
        );
        assert!(p.tweens.is_empty());
    }

    /// Every motion curve, the springy one with its bounce included.
    const CURVES: [crate::easing::Curve; 4] = [
        crate::easing::Curve::Smooth,
        crate::easing::Curve::EaseInOut,
        crate::easing::Curve::Springy,
        crate::easing::Curve::Linear,
    ];

    #[test]
    fn a_window_dropped_on_another_screen_in_the_overview_does_not_glide_again() {
        // Left screen at x 0, right screen at x 1920. The overview moves the
        // window across and its leave zooms it to its new place; the desktop
        // then draws it there at once.
        let on_left = Rectangle::<i32, Logical>::new((200, 100).into(), (800, 600).into());
        let on_right = Rectangle::<i32, Logical>::new((2120, 100).into(), (800, 600).into());
        for curve in CURVES {
            let mut p = Polish {
                curve,
                ..Polish::default()
            };
            let now = Instant::now();
            assert_eq!(p.presented_rect(1, on_left, now, true), on_left);
            // Overview frames: the drop hands the window over, the arrange puts
            // it on the right screen, and each overview frame follows the layout.
            p.note_arranged(&[(1, on_right)]);
            p.follow_layout(&[(1, on_right)]);
            // First desktop frame after the leave.
            let after = now + Duration::from_millis(400);
            assert_eq!(
                p.presented_rect(1, on_right, after, true),
                on_right,
                "{curve:?}"
            );
            assert!(p.tweens.is_empty(), "{curve:?}: no second glide");
            assert!(!p.anim_active(after), "{curve:?}");
            // A later layout change on the desktop still glides, on the curve.
            let tiled = Rectangle::<i32, Logical>::new((1930, 10).into(), (940, 1060).into());
            assert_eq!(
                p.presented_rect(1, tiled, after, true),
                Rectangle::new(on_right.loc, tiled.size)
            );
            let mid = after + Duration::from_millis(MOVE_MS / 2);
            let t = progress(after, MOVE_MS, mid);
            assert_eq!(
                p.presented_rect(1, tiled, mid, true),
                glide_rect(
                    Rectangle::new(on_right.loc, tiled.size),
                    tiled,
                    curve.ease(t)
                ),
                "{curve:?}"
            );
        }
    }

    #[test]
    fn without_following_the_overview_the_desktop_glides_from_the_old_screen() {
        // The bug this guards against: the last desktop frame left the window on
        // the left screen, so the first one after the overview started a glide.
        let mut p = Polish::default();
        let now = Instant::now();
        let on_left = Rectangle::<i32, Logical>::new((200, 100).into(), (800, 600).into());
        let on_right = Rectangle::<i32, Logical>::new((2120, 100).into(), (800, 600).into());
        p.presented_rect(1, on_left, now, true);
        p.note_arranged(&[(1, on_right)]);
        assert_eq!(p.presented_rect(1, on_right, now, true), on_left);
        assert!(p.tweens.contains_key(&1));
    }

    #[test]
    fn the_overview_ends_a_glide_that_was_under_way() {
        // A window mid-glide when the overview opens: the overview draws it at
        // its target, and so does the desktop after it.
        let mut p = Polish::default();
        let now = Instant::now();
        let a = Rectangle::<i32, Logical>::new((0, 0).into(), (400, 300).into());
        let b = Rectangle::<i32, Logical>::new((600, 0).into(), (400, 300).into());
        p.presented_rect(1, a, now, true);
        p.presented_rect(1, b, now, true);
        assert!(p.tweens.contains_key(&1));
        p.follow_layout(&[(1, b)]);
        let mid = now + Duration::from_millis(MOVE_MS / 4);
        assert_eq!(p.presented_rect(1, b, mid, true), b);
        assert!(p.tweens.is_empty());
        assert_eq!(p.peek_rect(1, b, mid), b);
    }

    #[test]
    fn overview_drops_to_another_workspace_or_layout_mode_land_in_place() {
        let now = Instant::now();
        let after = now + Duration::from_millis(400);
        let tiled = Rectangle::<i32, Logical>::new((8, 40).into(), (952, 1032).into());
        let chill = Rectangle::<i32, Logical>::new((560, 240).into(), (800, 600).into());

        // Dropped on another workspace of the same screen: the window leaves the
        // space and the arrange forgets it. Picking that workspace in the
        // overview brings it back where its Chill layout puts it.
        let mut p = Polish::default();
        p.presented_rect(1, tiled, now, true);
        p.note_arranged(&[]);
        p.note_arranged(&[(1, chill)]);
        p.follow_layout(&[(1, chill)]);
        assert_eq!(p.presented_rect(1, chill, after, true), chill);
        assert!(p.tweens.is_empty());

        // Dropped on the visible workspace of a screen in another mode: it stays
        // mapped and only its place and size change.
        let mut p = Polish::default();
        p.presented_rect(1, tiled, now, true);
        p.note_arranged(&[(1, chill)]);
        p.follow_layout(&[(1, chill)]);
        assert_eq!(p.presented_rect(1, chill, after, true), chill);
        assert!(p.tweens.is_empty());
    }

    #[test]
    fn windows_that_leave_are_forgotten() {
        let mut p = Polish::default();
        let a = Rectangle::<i32, Logical>::new((0, 0).into(), (10, 10).into());
        p.note_opened(1, true);
        p.note_opened(2, true);
        let now = Instant::now();
        p.presented_rect(1, a, now, true);
        p.presented_rect(2, a, now, true);
        p.note_arranged(&[(1, a), (2, a)]);
        p.note_arranged(&[(1, a)]);
        assert!(!p.opened.contains_key(&2));
        assert!(!p.last_arranged.contains_key(&2));
        p.note_closed(1, true);
        assert!(
            p.closing.is_empty(),
            "no picture was kept, so nothing shrinks"
        );
        assert!(p.opened.is_empty());
    }

    fn snap(output: &str) -> Snapshot {
        Snapshot {
            output: output.to_string(),
            context: smithay::backend::renderer::ContextId::new(),
            rect: Rectangle::new((0, 0).into(), (10, 10).into()),
            depth: 0,
            radius: 0.0,
            elements: Vec::new(),
        }
    }

    #[test]
    fn a_screen_showing_the_overview_lets_go_of_its_close_pictures() {
        let mut p = Polish::default();
        p.snapshots.insert((1, "A".into()), snap("A"));
        p.snapshots.insert((2, "A".into()), snap("A"));
        p.snapshots.insert((1, "B".into()), snap("B"));
        // A draws the overview: none of its pictures may hold client buffers.
        p.release_pictures("A");
        assert!(!p.snapshots.keys().any(|(_, o)| o == "A"));
        // B still draws the desktop and keeps its own.
        assert!(p.snapshots.contains_key(&(1, "B".into())));
        // A window closed now shrinks away only where a picture is left.
        p.note_closed(2, true);
        assert!(p.closing.is_empty());
        p.note_closed(1, true);
        assert_eq!(p.closing.len(), 1);
        assert_eq!(p.closing[0].snap.output, "B");
    }

    #[test]
    fn a_window_that_left_a_screen_loses_its_picture_there() {
        let mut p = Polish::default();
        // Window 1 was drawn on both screens (it straddled them), window 2 on A.
        p.snapshots.insert((1, "A".into()), snap("A"));
        p.snapshots.insert((1, "B".into()), snap("B"));
        p.snapshots.insert((2, "A".into()), snap("A"));
        // Window 1 moved fully onto B: A's pass draws only window 2.
        p.prune_snapshots("A", &HashSet::from([2]));
        assert!(
            !p.snapshots.contains_key(&(1, "A".into())),
            "stale picture on A dropped"
        );
        assert!(
            p.snapshots.contains_key(&(1, "B".into())),
            "B's picture is B's pass to judge"
        );
        assert!(p.snapshots.contains_key(&(2, "A".into())));
        // B's pass draws window 1: nothing on B goes.
        p.prune_snapshots("B", &HashSet::from([1]));
        assert!(p.snapshots.contains_key(&(1, "B".into())));
        // Closing now shrinks it away on B only.
        p.note_closed(1, true);
        assert_eq!(p.closing.len(), 1);
        assert_eq!(p.closing[0].snap.output, "B");
    }
}
