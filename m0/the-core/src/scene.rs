//! The 1:1 window scene with polish: rounded corners on client windows, and the
//! open, close and move animations that keep windows from snapping into place.
//!
//! Both backends and the screenshot path used to hand `space_render_elements` the
//! whole space. They now take [`scene_elements`], which walks the same layers and
//! windows in the same order but draws every window surface through [`Clipped`].
//! `Clipped` uses a texture shader that fades out the corner pixels outside a
//! rounded rectangle, and carries a fade for a closing window. A window in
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
use smithay::desktop::{layer_map_for_output, LayerSurface, PopupManager, Window};
use smithay::output::Output;
use smithay::utils::{Buffer as BufferCoords, Logical, Physical, Rectangle, Scale, Transform};
use smithay::wayland::shell::wlr_layer::Layer;

use crate::layout::WinId;
use crate::state::TheCore;

/// How long a window takes to grow in.
pub const OPEN_MS: u64 = 160;
/// How long a closed window's last picture takes to shrink away.
pub const CLOSE_MS: u64 = 130;
/// How long a window glides between two arrangements.
pub const MOVE_MS: u64 = 180;
/// The scale a window opens from and closes to.
const END_SCALE: f64 = 0.92;

// ---------------------------------------------------------------------------
// Settings

/// `config.json` `windows`: what this module reads.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowsCfg {
    /// Corner radius in logical pixels; 0 keeps windows square.
    pub radius: i32,
    /// Whether windows animate on open, close and move.
    pub animations: bool,
}

impl Default for WindowsCfg {
    fn default() -> Self {
        Self { radius: 12, animations: true }
    }
}

/// Parse the `windows` object of a config document. A missing or malformed
/// value falls back to its default, as everywhere else in the config.
pub fn parse_windows_cfg(doc: &serde_json::Value) -> WindowsCfg {
    let d = WindowsCfg::default();
    let Some(w) = doc.get("windows") else {
        return d;
    };
    WindowsCfg {
        radius: w
            .get("radius")
            .and_then(|r| r.as_i64())
            .map(|r| r.clamp(0, 64) as i32)
            .unwrap_or(d.radius),
        animations: w.get("animations").and_then(|a| a.as_bool()).unwrap_or(d.animations),
    }
}

/// The `windows` settings, re-read from disk only after [`crate::cfgwatch`]
/// reports a change (or every two seconds while it polls), like
/// [`crate::state::layout_config`].
pub fn windows_config() -> WindowsCfg {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<WindowsCfg>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, |doc| doc.map(parse_windows_cfg).unwrap_or_default())
}

// ---------------------------------------------------------------------------
// Easing

/// Ease-out cubic on `t` in `[0, 1]`: fast, then settling.
pub fn ease_out(t: f64) -> f64 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

/// `THESHELL_ANIMATION_SCALE`: every duration here is multiplied by it. A
/// debugging and accessibility aid (10 slows the animations ten times so a
/// screenshot can catch them); read once, 1 when unset or not a number.
pub(crate) fn animation_scale() -> f64 {
    use std::sync::OnceLock;
    static SCALE: OnceLock<f64> = OnceLock::new();
    *SCALE.get_or_init(|| {
        std::env::var("THESHELL_ANIMATION_SCALE")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|v| v.clamp(0.1, 100.0))
            .unwrap_or(1.0)
    })
}

/// Progress of an animation `len` ms long that started at `since`, in `[0, 1]`.
fn progress(since: Instant, len: u64, now: Instant) -> f64 {
    let ms = now.saturating_duration_since(since).as_secs_f64() * 1000.0;
    (ms / (len as f64 * animation_scale())).clamp(0.0, 1.0)
}

/// The rectangle `t` of the way from `a` to `b`.
pub fn lerp_rect(a: Rectangle<i32, Logical>, b: Rectangle<i32, Logical>, t: f64) -> Rectangle<i32, Logical> {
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
    pub context: smithay::backend::renderer::ContextId<smithay::backend::renderer::gles::GlesTexture>,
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
    /// only reads what is under way. None when not opening.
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
        Some(ease_out(t))
    }

    /// Where window `id` is drawn, without changing anything: what a capture
    /// uses, so a screenshot neither starts a glide nor moves its baseline.
    fn peek_rect(&self, id: WinId, actual: Rectangle<i32, Logical>, now: Instant) -> Rectangle<i32, Logical> {
        match self.tweens.get(&id) {
            Some(tw) if tw.to == actual => {
                let t = progress(tw.since, MOVE_MS, now);
                if t >= 1.0 { actual } else { lerp_rect(tw.from, tw.to, ease_out(t)) }
            }
            _ => actual,
        }
    }

    /// A layout pass finished: windows no longer placed are forgotten. The
    /// glides themselves start at frame time (see [`Self::presented_rect`]),
    /// since geometry changes on more paths than the layout pass.
    pub fn note_arranged(&mut self, placed: &[(WinId, Rectangle<i32, Logical>)]) {
        let seen: HashSet<WinId> = placed.iter().map(|(id, _)| *id).collect();
        self.last_arranged.retain(|id, _| seen.contains(id));
        self.tweens.retain(|id, _| seen.contains(id));
        self.opened.retain(|id, _| seen.contains(id));
        self.snapshots.retain(|(id, _), _| seen.contains(id));
    }

    /// Where window `id` is drawn this frame, given the rectangle the layout has
    /// for it now. The first time a window is seen it takes its place. A window
    /// found somewhere else than last frame starts a glide from there, unless
    /// `glide` is off (animations off, or a pointer grab moving things, whose
    /// windows follow the hand at once). A glide whose target moved again is
    /// re-aimed from where the picture is.
    pub fn presented_rect(&mut self, id: WinId, actual: Rectangle<i32, Logical>, now: Instant, glide: bool) -> Rectangle<i32, Logical> {
        let prev = self.last_arranged.insert(id, actual);
        if !glide {
            self.tweens.remove(&id);
            return actual;
        }
        let shown = match self.tweens.get(&id).copied() {
            Some(tw) if tw.to == actual => {
                let t = progress(tw.since, MOVE_MS, now);
                if t >= 1.0 {
                    self.tweens.remove(&id);
                    actual
                } else {
                    lerp_rect(tw.from, tw.to, ease_out(t))
                }
            }
            Some(tw) => {
                // Re-aimed: from where the picture is right now.
                let t = progress(tw.since, MOVE_MS, now);
                let from = if t >= 1.0 { tw.to } else { lerp_rect(tw.from, tw.to, ease_out(t)) };
                self.tweens.insert(id, Tween { from, to: actual, since: now });
                from
            }
            None => match prev {
                Some(p) if p != actual => {
                    self.tweens.insert(id, Tween { from: p, to: actual, since: now });
                    p
                }
                _ => actual,
            },
        };
        shown
    }

    /// The window is going: its last pictures shrink away, when `animate` and it
    /// was drawn recently.
    pub fn note_closed(&mut self, id: WinId, animate: bool) {
        self.opened.remove(&id);
        self.tweens.remove(&id);
        self.last_arranged.remove(&id);
        let gone: Vec<(WinId, String)> = self.snapshots.keys().filter(|(w, _)| *w == id).cloned().collect();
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
        self.snapshots.retain(|(w, o), _| o != output || drawn.contains(w));
    }

    /// Forget a window without animating (stashed with its workspace, minimised):
    /// its next map is a fresh arrival, not a move from where it used to be.
    pub fn forget(&mut self, id: WinId) {
        self.opened.remove(&id);
        self.tweens.remove(&id);
        self.last_arranged.remove(&id);
        self.snapshots.retain(|(w, _), _| *w != id);
    }

    /// Whether anything here still needs frames. A window waiting for its first
    /// buffer needs none: its first commit brings a frame by itself.
    pub fn anim_active(&self, now: Instant) -> bool {
        self.opened.values().any(|s| s.is_some_and(|s| progress(s, OPEN_MS, now) < 1.0))
            || self.tweens.values().any(|t| progress(t.since, MOVE_MS, now) < 1.0)
            || self.closing.iter().any(|c| progress(c.since, CLOSE_MS, now) < 1.0)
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

precision mediump float;
#if defined(EXTERNAL)
uniform samplerExternalOES tex;
#else
uniform sampler2D tex;
#endif

uniform float alpha;
varying vec2 v_coords;

// The drawn size in pixels, the source crop in texture units (x, y, w, h), the
// rounded rectangle relative to the drawn rectangle (x, y, w, h), the corner
// radius, and an extra fade for an opening or closing window.
uniform vec2 size;
uniform vec4 src_uv;
uniform vec4 clip;
uniform float radius;
uniform float fade;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

void main() {
    vec4 color = texture2D(tex, v_coords);

#if defined(NO_ALPHA)
    color = vec4(color.rgb, 1.0);
#endif

    // Only the corner squares of the rectangle are touched: a popup or a
    // shadow drawn outside it keeps every pixel.
    float keep = 1.0;
    // v_coords are texture units over the source crop; back to drawn pixels.
    vec2 p = (v_coords - src_uv.xy) / src_uv.zw * size - clip.xy;
    // A radius larger than half the rectangle would turn clamp's bounds around.
    float r = min(radius, 0.5 * min(clip.z, clip.w));
    if (r > 0.0 && p.x >= 0.0 && p.y >= 0.0 && p.x <= clip.z && p.y <= clip.w) {
        vec2 c = vec2(clamp(p.x, r, clip.z - r), clamp(p.y, r, clip.w - r));
        float d = length(p - c) - r;
        keep = 1.0 - smoothstep(-0.5, 0.5, d);
    }
    color = color * alpha * fade * keep;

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

fn clip_program(renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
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
        Self { inner, program, natural, clip, radius, fade, own_id }
    }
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

    fn damage_since(&self, scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        self.inner.damage_since(scale, commit)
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
        // Opaque regions are element-relative; the clip is output-local.
        let geo = self.inner.geometry(scale);
        let inset = Rectangle::<i32, Physical>::new(
            (self.clip.loc.x - geo.loc.x + r, self.clip.loc.y - geo.loc.y + r).into(),
            (self.clip.size.w - 2 * r, self.clip.size.h - 2 * r).into(),
        );
        if inset.size.w <= 0 || inset.size.h <= 0 {
            return OpaqueRegions::default();
        }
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
        let Some(program) = self.program.as_ref().filter(|_| self.inner.transform() == Transform::Normal) else {
            return self.inner.draw(frame, src, dst, damage, opaque_regions);
        };
        let tex = match self.inner.texture() {
            smithay::backend::renderer::element::surface::WaylandSurfaceTexture::Texture(t) => {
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
        // `dst` is the natural geometry, or a scaled copy of it under a rescale
        // wrapper: the clip follows the same scaling.
        let rx = dst.size.w as f64 / self.natural.size.w.max(1) as f64;
        let ry = dst.size.h as f64 / self.natural.size.h.max(1) as f64;
        let uniforms = vec![
            Uniform::new("size", (dst.size.w as f32, dst.size.h as f32)),
            Uniform::new("src_uv", src_uv),
            Uniform::new(
                "clip",
                (
                    ((self.clip.loc.x - self.natural.loc.x) as f64 * rx) as f32,
                    ((self.clip.loc.y - self.natural.loc.y) as f64 * ry) as f32,
                    (self.clip.size.w as f64 * rx) as f32,
                    (self.clip.size.h as f64 * ry) as f32,
                ),
            ),
            Uniform::new(
                "radius",
                ((self.radius as f64 * rx.min(ry)) as f32)
                    .min(0.5 * (self.clip.size.w as f64 * rx).min(self.clip.size.h as f64 * ry) as f32),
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
    /// The blurred backdrop of a shell surface (see `crate::blur`).
    Blur = crate::blur::BlurElement,
}

// ---------------------------------------------------------------------------
// The scene

/// A window's surface elements scaled to `shown` and drawn there, where `rect`
/// is the rectangle the elements were built for. Both output-local physical.
fn in_flight(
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
    SceneElement::Moved(RelocateRenderElement::from_element(scaled, (dx, dy), Relocate::Relative))
}

fn layer_elements(
    renderer: &mut GlesRenderer,
    map: &smithay::desktop::LayerMap,
    layers: &[&LayerSurface],
    scale: f64,
    out: &mut Vec<SceneElement>,
) {
    for surface in layers {
        let Some(geo) = map.layer_geometry(surface) else { continue };
        out.extend(
            AsRenderElements::<GlesRenderer>::render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(
                *surface,
                renderer,
                geo.loc.to_physical_precise_round(scale),
                Scale::from(scale),
                1.0,
            )
            .into_iter()
            .map(SceneElement::Surface),
        );
    }
}

/// The 1:1 scene for `output`, front to back: overlay and top layers, the closing
/// pictures, the window stack (top-most first), then bottom and background
/// layers. What `space_render_elements` gave, with the polish. `record` keeps the
/// windows' pictures for the close animation: only the output's own render pass
/// on its own renderer passes true, since a texture belongs to the GL context
/// that imported it and a mirror or a screenshot may run on another.
pub fn scene_elements(state: &mut TheCore, renderer: &mut GlesRenderer, output: &Output, record: bool) -> Vec<SceneElement> {
    let scale = output.current_scale().fractional_scale();
    let Some(output_geo) = state.space.output_geometry(output) else {
        return Vec::new();
    };
    let cfg = windows_config();
    let animate = cfg.animations && !state.reduced_animations;
    // No glide while a pointer grab is moving things (a drag, a gutter): the
    // windows follow the hand at once.
    let grabbed = state.seat.get_pointer().is_some_and(|p| p.is_grabbed());
    let radius = cfg.radius as f32 * scale as f32;
    let program = if cfg.radius > 0 || animate { clip_program(renderer) } else { None };
    let now = Instant::now();
    let out_name = output.name();
    let mut out: Vec<SceneElement> = Vec::new();

    // A fullscreen window on this screen covers its bars (`crate::barhide`). This
    // scene only draws with no overview and no workspace slide, where the bars
    // are all the way in or all the way out, so there is no position to slide.
    let bars_hidden = crate::barhide::hidden(state, output) > 0.0;
    let map = layer_map_for_output(output);
    // The system modal is left out: the frame builder draws it above everything
    // (`crate::overview::modal_elements`).
    let (lower, upper): (Vec<&LayerSurface>, Vec<&LayerSurface>) = map
        .layers()
        .rev()
        .filter(|s| !crate::overview::is_live_modal(state, s.wl_surface()))
        .filter(|s| !(bars_hidden && s.layer() == Layer::Top))
        .filter(|s| !crate::overview::grid_put_away(state, s.namespace()))
        .partition(|s| matches!(s.layer(), Layer::Background | Layer::Bottom));
    layer_elements(renderer, &map, &upper, scale, &mut out);

    // A radius change repaints every window once: at rest they report no damage.
    // Only a live pass consumes the change, for its own output's tracker.
    let fresh = record && state.polish.radius_seen.get(&out_name) != Some(&radius);
    if record {
        state.polish.radius_seen.insert(out_name.clone(), radius);
    }

    // Closing pictures go back in at the depth they had: a covered window that
    // closes shrinks away behind what covered it, a top one above everything.
    state.polish.closing.retain(|c| progress(c.since, CLOSE_MS, now) < 1.0);
    let context = smithay::backend::renderer::Renderer::context_id(renderer);
    let mut closing: Vec<(usize, Vec<SceneElement>)> = Vec::new();
    for c in state
        .polish
        .closing
        .iter()
        .filter(|c| c.snap.output == out_name && c.snap.context == context)
    {
        let t = ease_out(progress(c.since, CLOSE_MS, now));
        let fade = (1.0 - t) as f32;
        let k = 1.0 - (1.0 - END_SCALE) * t;
        let rect = c.snap.rect.to_physical_precise_round(scale);
        let mut els = Vec::with_capacity(c.snap.elements.len());
        for e in &c.snap.elements {
            let clipped = Clipped::new(Rc::clone(e), program.clone(), scale, rect, c.snap.radius, fade, true);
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
        let Some(actual) = state.space.element_geometry(&window) else { continue };
        // Popups count: one may reach this output while its window does not.
        let mut placed_bbox = window.bbox_with_popups();
        placed_bbox.loc += actual.loc - window.geometry().loc;
        // A window gliding over from another screen is still drawn where its
        // picture is, so the animated rect counts for the cull as well.
        let id = crate::layout::window_state(&window).map(|s| s.id);
        let gliding = id.filter(|_| animate).map(|id| state.polish.peek_rect(id, actual, now));
        if !output_geo.overlaps(placed_bbox) && !gliding.is_some_and(|g| output_geo.overlaps(g)) {
            continue;
        }
        depth += 1;
        if let Some(id) = id {
            drawn.insert(id);
        }
        // Render location: the surface's origin, output-local physical.
        let loc = (actual.loc - window.geometry().loc - output_geo.loc).to_physical_precise_round(scale);
        let Some(toplevel) = window.toplevel() else {
            // Not an xdg toplevel (an X11 window): drawn as before, square.
            out.extend(
                AsRenderElements::<GlesRenderer>::render_elements::<WaylandSurfaceRenderElement<GlesRenderer>>(
                    &window, renderer, loc, Scale::from(scale), 1.0,
                )
                .into_iter()
                .map(SceneElement::Surface),
            );
            continue;
        };
        let surface = toplevel.wl_surface().clone();
        // A fullscreen or maximised window fills its screen edge to edge: square,
        // and free to go on a hardware plane.
        let radius = {
            use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
            let states = toplevel.current_state().states;
            if states.contains(XdgState::Fullscreen) || states.contains(XdgState::Maximized) { 0.0 } else { radius }
        };

        // Popups first (in front), never clipped: a menu hangs outside the window.
        for (popup, offset) in PopupManager::popups_for_surface(&surface) {
            let off = (window.geometry().loc + offset - popup.geometry().loc).to_physical_precise_round(scale);
            out.extend(
                render_elements_from_surface_tree::<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>(
                    renderer, popup.wl_surface(), loc + off, Scale::from(scale), 1.0, Kind::Unspecified,
                )
                .into_iter()
                .map(SceneElement::Surface),
            );
        }

        let rect = Rectangle::new(actual.loc - output_geo.loc, actual.size).to_physical_precise_round(scale);
        let elements: Vec<Rc<WaylandSurfaceRenderElement<GlesRenderer>>> =
            render_elements_from_surface_tree::<GlesRenderer, WaylandSurfaceRenderElement<GlesRenderer>>(
                renderer, &surface, loc, Scale::from(scale), 1.0, Kind::Unspecified,
            )
            .into_iter()
            .map(Rc::new)
            .collect();

        let (presented, opening) = match id {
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
                let opening = if elements.is_empty() { None } else { state.polish.opening(id, now, record) };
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

        let fade = opening.map_or(1.0, |t| t as f32);
        let moving = presented != actual || opening.is_some();
        for e in elements {
            let clipped = Clipped::new(e, program.clone(), scale, rect, radius, fade, fresh);
            if !moving {
                out.push(SceneElement::Clipped(clipped));
                continue;
            }
            let shown = Rectangle::new(presented.loc - output_geo.loc, presented.size).to_physical_precise_round(scale);
            let k = opening.map_or(1.0, |t| END_SCALE + (1.0 - END_SCALE) * t);
            out.push(in_flight(clipped, rect, shown, k));
        }
    }
    for (_, els) in closing {
        out.extend(els);
    }
    if record {
        state.polish.prune_snapshots(&out_name, &drawn);
    }

    layer_elements(renderer, &map, &lower, scale, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn config_defaults_and_clamps() {
        let d = parse_windows_cfg(&serde_json::json!({}));
        assert_eq!(d, WindowsCfg { radius: 12, animations: true });
        let c = parse_windows_cfg(&serde_json::json!({ "windows": { "radius": 200, "animations": false } }));
        assert_eq!(c, WindowsCfg { radius: 64, animations: false });
        let n = parse_windows_cfg(&serde_json::json!({ "windows": { "radius": -3 } }));
        assert_eq!(n.radius, 0);
        let junk = parse_windows_cfg(&serde_json::json!({ "windows": { "radius": "big", "animations": 1 } }));
        assert_eq!(junk, WindowsCfg::default());
    }

    #[test]
    fn easing_and_lerp() {
        assert_eq!(ease_out(0.0), 0.0);
        assert_eq!(ease_out(1.0), 1.0);
        assert!(ease_out(0.5) > 0.5);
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
        assert_eq!(p.presented_rect(1, a, now, true), a, "a first placement is not a move");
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
        assert_eq!(p.presented_rect(1, b, done, true), d, "a new move starts from the last place");
        assert_eq!(p.presented_rect(1, b, done + Duration::from_millis(MOVE_MS * 2), true), b);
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
        assert!(p.closing.is_empty(), "no picture was kept, so nothing shrinks");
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
    fn a_window_that_left_a_screen_loses_its_picture_there() {
        let mut p = Polish::default();
        // Window 1 was drawn on both screens (it straddled them), window 2 on A.
        p.snapshots.insert((1, "A".into()), snap("A"));
        p.snapshots.insert((1, "B".into()), snap("B"));
        p.snapshots.insert((2, "A".into()), snap("A"));
        // Window 1 moved fully onto B: A's pass draws only window 2.
        p.prune_snapshots("A", &HashSet::from([2]));
        assert!(!p.snapshots.contains_key(&(1, "A".into())), "stale picture on A dropped");
        assert!(p.snapshots.contains_key(&(1, "B".into())), "B's picture is B's pass to judge");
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
