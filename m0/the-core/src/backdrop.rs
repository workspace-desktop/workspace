//! The overview's backdrop: the wallpaper, blurred and dimmed, behind the
//! workspace cards of the window picker and the app grid.
//!
//! The backdrop does not move, so each output blurs it once and keeps the
//! result. The cache key is the output's physical size and scale, the blur
//! strength, and the wallpaper surfaces with their commit counters. A new
//! wallpaper picture, a mode change or a strength change blurs it again;
//! opening the overview does not. While the overview sits still the backdrop
//! costs one texture read per repainted pixel and no blur passes. An output
//! keeps one texture at a quarter of its size (under 1 MB for 2560x1440) until
//! the output goes or blur turns off. A wallpaper that keeps committing (an
//! animated one, a desktop icon's hover) is blurred again at most once a second;
//! a timer brings the last change in when no other frame does.
//!
//! The same texture rounds the workspace cards. A corner patch draws the
//! backdrop in the square at a card corner, outside the corner's quarter disc,
//! so the card reads as rounded over a backdrop that is not one flat colour.
//! The cards also get a soft shadow, drawn by a small shader in four bands
//! around each card, so the inside of a card costs nothing.
//!
//! [`prepare`] returns `None` while blur is off (`Core1.BlurActive` false:
//! `shell.blur` off, software GL, or the frame-time guard tripped) and while no
//! wallpaper is mapped. The overview then draws its flat grey backdrop with
//! flat corner patches and no shadow, which costs nothing per frame.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
    UniformType,
};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::{ContextId, Renderer, Texture};
use smithay::output::Output;
use smithay::utils::{Buffer as BufferCoords, Logical, Physical, Rectangle, Scale, Size, Transform};

use crate::state::TheCore;

/// The least time between two blurs of a screen's backdrop for new wallpaper
/// content. A new size, scale or strength blurs at once.
const REBLUR_EVERY: Duration = Duration::from_secs(1);

/// How far a card's shadow reaches, in logical pixels.
pub const SHADOW_REACH: i32 = 16;
/// The shadow's alpha right at a card's edge.
const SHADOW_ALPHA: f32 = 0.32;

/// The backdrop: the blurred level the blur chain leaves, grown to full size
/// with the same 8-tap tent as the blur composite, multiplied by `dim`. `corner`
/// turns the draw into a corner patch: `xy` is the centre of the card corner's
/// quarter disc in fractions of the drawn rectangle, `z` its radius in physical
/// pixels, and only what lies outside the disc is drawn.
const BACKDROP_FRAG: &str = r#"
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

uniform vec2 halfpixel;
uniform float offset;
uniform float dim;
uniform vec4 src_uv;
uniform vec3 corner;

void main() {
    float a = 1.0;
    if (corner.z > 0.0) {
        vec2 p = (v_coords - src_uv.xy) / src_uv.zw;
        float d = length((p - corner.xy) * corner.z);
        a = clamp(d - corner.z + 0.5, 0.0, 1.0);
    }
    vec2 o = halfpixel * offset;
    vec4 sum = texture2D(tex, v_coords + vec2(-o.x * 2.0, 0.0));
    sum += texture2D(tex, v_coords + vec2(-o.x, o.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(0.0, o.y * 2.0));
    sum += texture2D(tex, v_coords + vec2(o.x, o.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(o.x * 2.0, 0.0));
    sum += texture2D(tex, v_coords + vec2(o.x, -o.y)) * 2.0;
    sum += texture2D(tex, v_coords + vec2(0.0, -o.y * 2.0));
    sum += texture2D(tex, v_coords + vec2(-o.x, -o.y)) * 2.0;
    gl_FragColor = vec4(sum.rgb / 12.0 * dim, 1.0) * a * alpha;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        gl_FragColor = vec4(0.0, 0.2, 0.0, 0.2) + gl_FragColor * 0.8;
#endif
}
"#;

/// A card's shadow, in one band beside it. `card` is the card in the band's own
/// physical pixels; the shadow fades out over `reach` pixels from the card's
/// rounded outline and is clear inside it.
const SHADOW_FRAG: &str = r#"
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

uniform vec4 card;
uniform float radius;
uniform float reach;
uniform float strength;

void main() {
    vec2 p = v_coords * size;
    vec2 half_size = card.zw * 0.5;
    vec2 q = abs(p - card.xy - half_size) - (half_size - vec2(radius));
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - radius;
    if (d <= 0.0) {
        gl_FragColor = vec4(0.0);
        return;
    }
    float f = 1.0 - smoothstep(0.0, reach, d);
    gl_FragColor = vec4(0.0, 0.0, 0.0, strength * f * f * alpha);
}
"#;

#[derive(Clone)]
struct Programs {
    backdrop: GlesTexProgram,
    shadow: GlesPixelProgram,
}

/// The compiled programs, kept on the renderer's EGL context like the blur's.
/// `None` when they failed to compile: the overview keeps the flat backdrop.
struct BackdropPrograms(Option<Programs>);

fn programs(renderer: &mut GlesRenderer) -> Option<Programs> {
    if let Some(p) = renderer.egl_context().user_data().get::<BackdropPrograms>() {
        return p.0.clone();
    }
    let compiled = (|| {
        let backdrop = renderer.compile_custom_texture_shader(
            BACKDROP_FRAG,
            &[
                UniformName::new("halfpixel", UniformType::_2f),
                UniformName::new("offset", UniformType::_1f),
                UniformName::new("dim", UniformType::_1f),
                UniformName::new("src_uv", UniformType::_4f),
                UniformName::new("corner", UniformType::_3f),
            ],
        )?;
        let shadow = renderer.compile_custom_pixel_shader(
            SHADOW_FRAG,
            &[
                UniformName::new("card", UniformType::_4f),
                UniformName::new("radius", UniformType::_1f),
                UniformName::new("reach", UniformType::_1f),
                UniformName::new("strength", UniformType::_1f),
            ],
        )?;
        Ok::<_, GlesError>(Programs { backdrop, shadow })
    })()
    .map_err(|e| tracing::warn!(error = ?e, "backdrop: the shaders failed to compile; the overview keeps a flat backdrop"))
    .ok();
    renderer.egl_context().user_data().insert_if_missing(|| BackdropPrograms(compiled.clone()));
    compiled
}

// ---------------------------------------------------------------------------
// State

/// One output's blurred wallpaper and what it was made from.
struct Cached {
    context: ContextId<GlesTexture>,
    full: (i32, i32),
    scale: u64,
    strength: u8,
    /// The wallpaper surfaces' element ids and commits, front to back.
    wallpaper: Vec<(Id, CommitCounter)>,
    /// `None` when blurring failed for this key: no retry until the key changes.
    tex: Option<Blurred>,
    generation: u64,
    /// When this was blurred.
    at: Instant,
}

#[derive(Clone)]
struct Blurred {
    tex: GlesTexture,
    /// The physical size the texture stands for.
    full: Size<i32, Physical>,
    offset: f32,
}

/// A drawn element's identity across frames, so the damage tracker repaints it
/// only when something it shows changed.
struct Slot {
    id: Id,
    commit: CommitCounter,
    sig: u64,
}

/// Everything the backdrop keeps between frames.
#[derive(Default)]
pub struct BackdropState {
    outputs: HashMap<String, Cached>,
    /// Element identities per output, by slot number (see [`Prepared`]).
    slots: HashMap<String, Vec<Slot>>,
    generation: u64,
    /// A redraw timer is armed for a wallpaper change held back by [`REBLUR_EVERY`].
    timer_armed: bool,
}

impl BackdropState {
    /// GPU memory the cached backdrops hold, in bytes.
    pub fn texture_bytes(&self) -> usize {
        self.outputs
            .values()
            .filter_map(|c| c.tex.as_ref())
            .map(|b| {
                let s = b.tex.size();
                s.w.max(0) as usize * s.h.max(0) as usize * 4
            })
            .sum()
    }

    fn slot(&mut self, output: &str, index: usize, sig: u64) -> (Id, CommitCounter) {
        if !self.slots.contains_key(output) {
            self.slots.insert(output.to_string(), Vec::new());
        }
        let Some(list) = self.slots.get_mut(output) else {
            return (Id::new(), CommitCounter::default());
        };
        while list.len() <= index {
            list.push(Slot { id: Id::new(), commit: CommitCounter::default(), sig: 0 });
        }
        let slot = &mut list[index];
        if slot.sig != sig {
            slot.sig = sig;
            slot.commit.increment();
        }
        (slot.id.clone(), slot.commit)
    }
}

/// Physical size of `output` in the orientation the scene is composed in.
fn output_full(output: &Output) -> Option<(i32, i32)> {
    let mode = output.current_mode()?;
    let s = output.current_transform().transform_size(mode.size);
    (s.w > 0 && s.h > 0).then_some((s.w, s.h))
}

/// Whether the cached wallpaper list still matches what is mapped now.
fn same_wallpaper(cached: &[(Id, CommitCounter)], now: &[WaylandSurfaceRenderElement<GlesRenderer>]) -> bool {
    cached.len() == now.len()
        && cached.iter().zip(now).all(|((id, commit), e)| id == e.id() && *commit == e.current_commit())
}

/// What one overview frame on one output needs to draw the blurred backdrop.
pub struct Prepared {
    output: String,
    blurred: Blurred,
    programs: Programs,
    generation: u64,
}

/// The blurred backdrop for `output`, blurring the wallpaper first when the
/// cached one no longer matches. `None` while blur is off, while the wallpaper
/// is not mapped, or when the GPU cannot run the shaders: the caller then draws
/// the flat backdrop.
pub fn prepare(state: &mut TheCore, renderer: &mut GlesRenderer, output: &Output) -> Option<Prepared> {
    let space = &state.space;
    let alive = |name: &String| space.outputs().any(|o| o.name() == *name);
    state.backdrop.outputs.retain(|name, _| alive(name));
    state.backdrop.slots.retain(|name, _| alive(name));
    let Some(strength) = crate::blur::static_strength(state, renderer) else {
        // Blur went off: free the textures, a later switch-on blurs again.
        state.backdrop.outputs.clear();
        return None;
    };
    let programs = programs(renderer)?;
    let full = output_full(output)?;
    let scale = output.current_scale().fractional_scale();
    let mut wallpaper = Vec::new();
    crate::overview::wallpaper_elements(renderer, output, 1.0, scale, &mut wallpaper);
    if wallpaper.is_empty() {
        return None;
    }
    let name = output.name();
    let context = renderer.context_id();
    let now = Instant::now();
    // (same frame: size, scale, strength and context; same wallpaper content)
    let (same_frame, same_content, held_back) = match state.backdrop.outputs.get(&name) {
        Some(c) => (
            c.context == context && c.full == full && c.scale == scale.to_bits() && c.strength == strength,
            same_wallpaper(&c.wallpaper, &wallpaper),
            now.saturating_duration_since(c.at) < REBLUR_EVERY,
        ),
        None => (false, false, false),
    };
    let mut fresh = same_frame && same_content;
    if same_frame && !same_content && held_back {
        // New wallpaper content too soon after the last blur: keep the old picture
        // for now and make sure a frame comes when the wait is over.
        fresh = true;
        let wait = state
            .backdrop
            .outputs
            .get(&name)
            .map(|c| REBLUR_EVERY.saturating_sub(now.saturating_duration_since(c.at)))
            .unwrap_or(REBLUR_EVERY);
        if !state.backdrop.timer_armed {
            let armed = state.loop_handle.insert_source(
                smithay::reexports::calloop::timer::Timer::from_duration(wait),
                |_, _, data| {
                    data.state.backdrop.timer_armed = false;
                    if data.state.overview_render_active() {
                        data.state.queue_redraw();
                    }
                    smithay::reexports::calloop::timer::TimeoutAction::Drop
                },
            );
            state.backdrop.timer_armed = armed.is_ok();
        }
    }
    if !fresh {
        let tex = match crate::blur::blur_once(renderer, &wallpaper, scale, full, strength) {
            Ok((tex, tex_full, _, offset)) => {
                state.perf.backdrop_blurs += 1;
                Some(Blurred { tex, full: tex_full, offset })
            }
            Err(e) => {
                tracing::warn!(output = %name, error = ?e, "backdrop: blurring the wallpaper failed; flat backdrop until it changes");
                None
            }
        };
        state.backdrop.generation += 1;
        let cached = Cached {
            context,
            full,
            scale: scale.to_bits(),
            strength,
            wallpaper: wallpaper.iter().map(|e| (e.id().clone(), e.current_commit())).collect(),
            tex,
            generation: state.backdrop.generation,
            at: now,
        };
        state.backdrop.outputs.insert(name.clone(), cached);
    }
    let cached = state.backdrop.outputs.get(&name)?;
    let blurred = cached.tex.clone()?;
    Some(Prepared { output: name, blurred, programs, generation: cached.generation })
}

/// Which corner of a card a patch rounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    pub const ALL: [Corner; 4] = [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight];

    /// The centre of the corner's quarter disc in fractions of the patch: the
    /// patch corner that points into the card.
    fn disc_centre(self) -> (f32, f32) {
        match self {
            Corner::TopLeft => (1.0, 1.0),
            Corner::TopRight => (0.0, 1.0),
            Corner::BottomLeft => (1.0, 0.0),
            Corner::BottomRight => (0.0, 0.0),
        }
    }
}

/// A hash of the values an element's pixels depend on.
fn sig(parts: &[u64]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut h);
    h.finish()
}

fn rect_bits(r: Rectangle<i32, Physical>) -> [u64; 4] {
    [r.loc.x as u64, r.loc.y as u64, r.size.w as u64, r.size.h as u64]
}

impl Prepared {
    fn element(
        &self,
        state: &mut BackdropState,
        slot: usize,
        geo: Rectangle<i32, Physical>,
        dim: f32,
        alpha: f32,
        corner: Option<Corner>,
    ) -> Option<BackdropElement> {
        if geo.is_empty() {
            return None;
        }
        let ts = self.blurred.tex.size();
        let (tw, th) = (ts.w.max(1) as f64, ts.h.max(1) as f64);
        let kx = tw / self.blurred.full.w.max(1) as f64;
        let ky = th / self.blurred.full.h.max(1) as f64;
        let src = Rectangle::<f64, BufferCoords>::new(
            (geo.loc.x as f64 * kx, geo.loc.y as f64 * ky).into(),
            (geo.size.w as f64 * kx, geo.size.h as f64 * ky).into(),
        );
        let corner_uniform = match corner {
            Some(c) => {
                let (cx, cy) = c.disc_centre();
                [cx, cy, geo.size.w.max(1) as f32]
            }
            None => [0.0, 0.0, 0.0],
        };
        let [gx, gy, gw, gh] = rect_bits(geo);
        let [c0, c1, c2] = corner_uniform.map(|v| v.to_bits() as u64);
        let parts = [self.generation, dim.to_bits() as u64, alpha.to_bits() as u64, gx, gy, gw, gh, c0, c1, c2];
        let (id, commit) = state.slot(&self.output, slot, sig(&parts));
        Some(BackdropElement {
            id,
            commit,
            geo,
            src,
            tex: self.blurred.tex.clone(),
            program: self.programs.backdrop.clone(),
            halfpixel: [0.5 / tw as f32, 0.5 / th as f32],
            offset: self.blurred.offset,
            dim,
            corner: corner_uniform,
            alpha,
            opaque: corner.is_none() && alpha >= 1.0,
        })
    }

    /// The whole backdrop for an output of logical `size` at `oscale`. Slot 0.
    pub fn full(&self, state: &mut BackdropState, size: Size<i32, Logical>, oscale: f64, dim: f32, alpha: f32) -> Option<BackdropElement> {
        let geo = Rectangle::<i32, Logical>::from_size(size).to_physical_precise_round(oscale);
        self.element(state, 0, geo, dim, alpha, None)
    }

    /// The four corner patches of `card` (logical, output-local) with corner
    /// radius `radius`, pushed into `out` front to back. `index` numbers the card
    /// within the frame so every patch keeps its identity.
    #[allow(clippy::too_many_arguments)]
    pub fn corners(
        &self,
        state: &mut BackdropState,
        index: usize,
        card: Rectangle<i32, Logical>,
        radius: i32,
        oscale: f64,
        dim: f32,
        out: &mut Vec<BackdropElement>,
    ) {
        if radius <= 0 || card.size.w < 2 * radius || card.size.h < 2 * radius {
            return;
        }
        for (k, corner) in Corner::ALL.into_iter().enumerate() {
            let (x, y) = match corner {
                Corner::TopLeft => (card.loc.x, card.loc.y),
                Corner::TopRight => (card.loc.x + card.size.w - radius, card.loc.y),
                Corner::BottomLeft => (card.loc.x, card.loc.y + card.size.h - radius),
                Corner::BottomRight => (card.loc.x + card.size.w - radius, card.loc.y + card.size.h - radius),
            };
            let geo = Rectangle::<i32, Logical>::new((x, y).into(), (radius, radius).into()).to_physical_precise_round(oscale);
            if let Some(e) = self.element(state, 1 + index * 8 + k, geo, dim, 1.0, Some(corner)) {
                out.push(e);
            }
        }
    }

    /// The shadow around `card` (logical, output-local) with corner radius
    /// `radius`, in four bands, pushed into `out`. `alpha` fades it.
    #[allow(clippy::too_many_arguments)]
    pub fn shadow(
        &self,
        state: &mut BackdropState,
        index: usize,
        card: Rectangle<i32, Logical>,
        radius: i32,
        oscale: f64,
        alpha: f32,
        out: &mut Vec<ShadowElement>,
    ) {
        if alpha <= 0.0 || card.is_empty() {
            return;
        }
        let c = card.to_physical_precise_round(oscale);
        let b = ((SHADOW_REACH as f64) * oscale).round().max(1.0) as i32;
        let r = ((radius.max(0) as f64) * oscale).round() as i32;
        let r = r.min(c.size.w / 2).min(c.size.h / 2).max(0);
        let bands = shadow_bands(c, b, r);
        for (k, band) in bands.into_iter().enumerate() {
            let Some(band) = band else { continue };
            let card_rel = [
                (c.loc.x - band.loc.x) as f32,
                (c.loc.y - band.loc.y) as f32,
                c.size.w as f32,
                c.size.h as f32,
            ];
            let [bx, by, bw, bh] = rect_bits(band);
            let [cx, cy, cw, ch] = rect_bits(c);
            let parts = [alpha.to_bits() as u64, r as u64, b as u64, bx, by, bw, bh, cx, cy, cw, ch];
            let (id, commit) = state.slot(&self.output, 1 + index * 8 + 4 + k, sig(&parts));
            out.push(ShadowElement {
                id,
                commit,
                geo: band,
                program: self.programs.shadow.clone(),
                card: card_rel,
                radius: r as f32,
                reach: b as f32,
                alpha,
            });
        }
    }
}

/// The four bands a card's shadow is drawn in (physical): above and below,
/// each also covering the corner squares, and beside it between those. Only
/// what lies within `reach + radius` of the card's edge is covered, so the
/// inside of a card is never shaded. Pure.
pub fn shadow_bands(card: Rectangle<i32, Physical>, reach: i32, radius: i32) -> [Option<Rectangle<i32, Physical>>; 4] {
    let (x, y, w, h) = (card.loc.x, card.loc.y, card.size.w, card.size.h);
    let rect = |x: i32, y: i32, w: i32, h: i32| (w > 0 && h > 0).then(|| Rectangle::new((x, y).into(), (w, h).into()));
    let side_h = h - 2 * radius;
    [
        rect(x - reach, y - reach, w + 2 * reach, reach + radius),
        rect(x - reach, y + h - radius, w + 2 * reach, reach + radius),
        rect(x - reach, y + radius, reach + radius, side_h),
        rect(x + w - radius, y + radius, reach + radius, side_h),
    ]
}

// ---------------------------------------------------------------------------
// Elements

/// The blurred, dimmed backdrop, or one corner patch of it.
pub struct BackdropElement {
    id: Id,
    commit: CommitCounter,
    geo: Rectangle<i32, Physical>,
    src: Rectangle<f64, BufferCoords>,
    tex: GlesTexture,
    program: GlesTexProgram,
    halfpixel: [f32; 2],
    offset: f32,
    dim: f32,
    corner: [f32; 3],
    alpha: f32,
    opaque: bool,
}

impl Element for BackdropElement {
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

    fn damage_since(&self, _scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
        if commit == Some(self.commit) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.geo.size)])
        }
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        if self.opaque {
            OpaqueRegions::from_slice(&[Rectangle::from_size(self.geo.size)])
        } else {
            OpaqueRegions::default()
        }
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for BackdropElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let ts = self.tex.size();
        let (tw, th) = (ts.w.max(1) as f32, ts.h.max(1) as f32);
        let src_uv = (
            src.loc.x as f32 / tw,
            src.loc.y as f32 / th,
            (src.size.w as f32 / tw).max(1e-6),
            (src.size.h as f32 / th).max(1e-6),
        );
        let opaque: &[Rectangle<i32, Physical>] = if self.opaque { opaque_regions } else { &[] };
        frame.render_texture_from_to(
            &self.tex,
            src,
            dst,
            damage,
            opaque,
            Transform::Normal,
            self.alpha,
            Some(&self.program),
            &[
                Uniform::new("halfpixel", (self.halfpixel[0], self.halfpixel[1])),
                Uniform::new("offset", self.offset),
                Uniform::new("dim", self.dim),
                Uniform::new("src_uv", src_uv),
                Uniform::new("corner", (self.corner[0], self.corner[1], self.corner[2])),
            ],
        )
    }
}

/// One band of a card's soft shadow.
pub struct ShadowElement {
    id: Id,
    commit: CommitCounter,
    geo: Rectangle<i32, Physical>,
    program: GlesPixelProgram,
    card: [f32; 4],
    radius: f32,
    reach: f32,
    alpha: f32,
}

impl Element for ShadowElement {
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

    fn damage_since(&self, _scale: Scale<f64>, commit: Option<CommitCounter>) -> DamageSet<i32, Physical> {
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

impl RenderElement<GlesRenderer> for ShadowElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        _src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let size = Size::<i32, BufferCoords>::from((self.geo.size.w.max(1), self.geo.size.h.max(1)));
        frame.render_pixel_shader_to(
            &self.program,
            Rectangle::from_size((size.w as f64, size.h as f64).into()),
            dst,
            size,
            Some(damage),
            self.alpha,
            &[
                Uniform::new("card", (self.card[0], self.card[1], self.card[2], self.card[3])),
                Uniform::new("radius", self.radius),
                Uniform::new("reach", self.reach),
                Uniform::new("strength", SHADOW_ALPHA),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Physical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    /// The bands cover the ring around a card out to the shadow's reach, and
    /// never reach further into the card than its corner radius.
    #[test]
    fn shadow_bands_ring_the_card() {
        let card = r(100, 100, 400, 200);
        let bands = shadow_bands(card, 16, 10);
        let bands: Vec<_> = bands.into_iter().flatten().collect();
        assert_eq!(bands.len(), 4);
        // Every point of the ring just outside the card is in some band.
        for (px, py) in [(90, 150), (505, 150), (300, 90), (300, 305), (90, 90), (510, 310)] {
            assert!(bands.iter().any(|b| b.contains((px, py))), "({px},{py}) not shaded");
        }
        // The middle of the card is in none.
        assert!(!bands.iter().any(|b| b.contains((300, 200))));
        // A card too small for its radius drops the side bands instead of
        // giving them a negative height.
        let tiny = shadow_bands(r(0, 0, 10, 10), 16, 6);
        assert!(tiny[2].is_none() && tiny[3].is_none());
    }

    fn headless_renderer() -> Option<GlesRenderer> {
        use smithay::backend::allocator::gbm::GbmDevice;
        use smithay::backend::egl::{EGLContext, EGLDisplay};
        let node = std::fs::read_dir("/dev/dri")
            .ok()?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("renderD")))?;
        let file = std::fs::OpenOptions::new().read(true).write(true).open(node).ok()?;
        let gbm = GbmDevice::new(file).ok()?;
        // SAFETY: this test owns the device; nothing else drives it.
        let display = unsafe { EGLDisplay::new(gbm) }.ok()?;
        let context = EGLContext::new(&display).ok()?;
        unsafe { GlesRenderer::new(context) }.ok()
    }

    /// Draw `elements` into a fresh 64x64 texture cleared to transparent and
    /// read it back, row 0 first.
    fn draw<E: RenderElement<GlesRenderer>>(renderer: &mut GlesRenderer, elements: &[E]) -> Vec<[u8; 4]> {
        use smithay::backend::allocator::Fourcc;
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
        let mut out: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, (64, 64).into()).unwrap();
        {
            let mut target = renderer.bind(&mut out).unwrap();
            let mut tracker = OutputDamageTracker::new((64, 64), 1.0, Transform::Normal);
            tracker.render_output(renderer, &mut target, 0, elements, [0.0, 0.0, 0.0, 0.0]).unwrap();
        }
        let mapping = renderer.copy_texture(&out, Rectangle::from_size((64, 64).into()), Fourcc::Abgr8888).unwrap();
        renderer.map_texture(&mapping).unwrap().chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect()
    }

    /// The backdrop on a real GPU: the shaders compile, the dim darkens, a corner
    /// patch draws only outside its quarter disc, and the shadow fades out from
    /// the card's edge and stays off the card.
    #[test]
    fn the_gl_backdrop_dims_rounds_and_shades() {
        use smithay::backend::renderer::element::solid::SolidColorRenderElement;
        let Some(mut renderer) = headless_renderer() else {
            eprintln!("no GPU render node; skipping the GL backdrop test");
            return;
        };
        if crate::blur::renderer_is_software(&mut renderer) {
            eprintln!("software GL; the backdrop would be flat, skipping");
            return;
        }
        let red = SolidColorRenderElement::new(Id::new(), r(0, 0, 64, 64), CommitCounter::default(), [1.0, 0.0, 0.0, 1.0], Kind::Unspecified);
        let (tex, full, _, offset) = crate::blur::blur_once(&mut renderer, &[red], 1.0, (64, 64), 1).expect("the wallpaper blurs");
        let prepared = Prepared {
            output: "T".into(),
            blurred: Blurred { tex, full, offset },
            programs: programs(&mut renderer).expect("the backdrop shaders compile"),
            generation: 1,
        };
        let mut state = BackdropState::default();

        let full_el = prepared.full(&mut state, (64, 64).into(), 1.0, 0.5, 1.0).unwrap();
        let px = draw(&mut renderer, &[full_el]);
        let mid = px[32 * 64 + 32];
        assert!((110..=145).contains(&mid[0]) && mid[1] < 10 && mid[3] == 255, "dimmed red: {mid:?}");

        let card = Rectangle::<i32, Logical>::new((16, 16).into(), (32, 32).into());
        let mut patches = Vec::new();
        prepared.corners(&mut state, 0, card, 12, 1.0, 1.0, &mut patches);
        assert_eq!(patches.len(), 4);
        let px = draw(&mut renderer, &patches);
        let at = |x: usize, y: usize| px[y * 64 + x];
        assert_eq!(at(16, 16)[3], 255, "the outer corner is backdrop");
        assert_eq!(at(26, 26)[3], 0, "inside the disc is the card");
        assert_eq!(at(32, 32)[3], 0, "the middle of the card has no patch");
        assert_eq!(at(47, 47)[3], 255, "bottom right too");

        let mut shadows = Vec::new();
        prepared.shadow(&mut state, 0, card, 4, 1.0, 1.0, &mut shadows);
        let px = draw(&mut renderer, &shadows);
        let at = |x: usize, y: usize| px[y * 64 + x];
        let near = at(15, 32)[3];
        let far = at(2, 32)[3];
        assert!(near > far && near > 20, "the shadow fades out: {near} then {far}");
        assert_eq!(at(32, 32)[3], 0, "no shadow on the card");
        assert_eq!(at(20, 32)[3], 0, "nor just inside its edge");
    }

    #[test]
    fn corner_discs_point_into_the_card() {
        assert_eq!(Corner::TopLeft.disc_centre(), (1.0, 1.0));
        assert_eq!(Corner::BottomRight.disc_centre(), (0.0, 0.0));
        assert_eq!(Corner::TopRight.disc_centre(), (0.0, 1.0));
        assert_eq!(Corner::BottomLeft.disc_centre(), (1.0, 0.0));
    }

    #[test]
    fn slots_keep_their_id_and_bump_only_on_change() {
        let mut s = BackdropState::default();
        let (a, c1) = s.slot("DP-1", 3, 7);
        let (b, c2) = s.slot("DP-1", 3, 7);
        assert_eq!(a, b);
        assert_eq!(c1, c2, "same signature, same commit");
        let (b2, c3) = s.slot("DP-1", 3, 8);
        assert_eq!(a, b2);
        assert_ne!(c2, c3, "a new signature is new damage");
        let (other, _) = s.slot("HDMI-A-1", 3, 7);
        assert_ne!(a, other, "each screen has its own elements");
    }
}
