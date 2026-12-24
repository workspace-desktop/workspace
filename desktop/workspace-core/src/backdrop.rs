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
//! The app grid owns its screen, so the wallpaper there reads as frosted glass:
//! a second blur at a higher strength ([`grid_strength`]) is kept per output
//! that showed the grid, blurred once by the same rules, and cross-fades in
//! with the grid's motion ([`prepare_grid`]). It costs one more texture of the
//! same size, and nothing per frame beyond the texture read.
//!
//! The same texture rounds the workspace cards. A corner patch draws the
//! backdrop in the square at a card corner, outside the corner's quarter disc,
//! so the card reads as rounded over a backdrop that is not one flat colour.
//! The cards also get a soft shadow, drawn by a small shader in four bands
//! around each card, so the inside of a card costs nothing.
//!
//! Workspaces with their own wallpaper (`wallpaper.workspaces` in config.json)
//! need their own picture in their card, but the wallpaper surface only ever
//! shows the current workspace's. So while a workspace is current, a small copy
//! of its wallpaper (at most 800 pixels wide, about 1.4 MB) is kept per screen
//! and per distinct picture, at most 16 per screen and drawing context (least
//! recently shown go first), and the card of a workspace that is not current
//! shows that copy ([`card_picture`]). Workspaces that share a picture use the
//! live wallpaper, and without any override nothing is kept at all.
//!
//! [`prepare`] returns `None` while blur is off (`Core1.BlurActive` false:
//! `shell.blur` off, software GL, or the frame-time guard tripped) and while no
//! wallpaper is mapped. The overview then draws its flat grey backdrop with
//! flat corner patches and no shadow, which costs nothing per frame.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::backend::renderer::element::surface::WaylandSurfaceRenderElement;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, GlesTexProgram, GlesTexture, Uniform,
    UniformName, UniformType,
};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::{ContextId, Renderer, Texture};
use smithay::output::Output;
use smithay::utils::{
    Buffer as BufferCoords, Logical, Physical, Rectangle, Scale, Size, Transform,
};

use crate::state::WorkspaceCore;

/// Element slots of the app grid's backdrop start here, clear of the overview's
/// own (slot 0 and the card patches) and of the copies ([`SNAPSHOT_SLOT_BASE`]).
const GRID_SLOT_BASE: usize = 1 << 19;

/// The blur strength of the app grid's backdrop for the overview's `base`
/// strength: clearly stronger, so the wallpaper reads as frosted glass under
/// the grid's sheet, whatever the bars use.
pub fn grid_strength(base: u8) -> u8 {
    base.saturating_add(4).clamp(7, 10)
}

/// Which of an output's two blurred backdrops.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    /// Behind the window picker, at the configured strength.
    Overview,
    /// Behind the app grid, at [`grid_strength`].
    AppGrid,
}

/// The least time between two blurs of a screen's backdrop for new wallpaper
/// content. A new size, scale or strength blurs at once.
const REBLUR_EVERY: Duration = Duration::from_secs(1);

/// How long after a failed blur the backdrop tries again, when nothing it
/// depends on changed in the meantime.
const RETRY_FAILED: Duration = Duration::from_secs(5);
/// The most wallpaper copies one screen keeps per drawing context; the least
/// recently shown go first.
const MAX_COPIES_PER_CONTEXT: usize = 16;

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
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| BackdropPrograms(compiled.clone()));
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
    /// Owns the texture for the blur's cleanup: whatever drops this entry (a
    /// re-blur, an eviction, a sweep, blur off) marks the renderers to delete
    /// it (crate::blur::OwnedTex).
    _owner: Option<crate::blur::OwnedTex>,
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

/// A cache key: the output (by [`crate::blur::output_key`], so a screen that
/// went and came back under the same connector name is a new one) and the
/// renderer context drawing it. A mirror on another GPU draws its source output
/// with its own context, and one key per output made the two replace each
/// other's textures on every frame.
type OutKey = (String, ContextId<GlesTexture>);

// --- Cache rules --------------------------------------------------------------
//
// Every cache here (blurred backdrops, wallpaper copies, the watches that time
// the copies, element slots, wake-ups) follows the same rules, in one place
// ([`BackdropState::sweep`]):
//  - it is keyed by `OutKey` (the output's `output_key` and the renderer context);
//  - a context is live for an output while it draws anything of it; one that drew
//    nothing for [`CONTEXT_IDLE`] is retired with all its entries, except the
//    output's most recently seen context, which the next overview reuses;
//  - an output that is gone takes all its entries (on the one output-change
//    path, `crate::blur::outputs_changed`, and on every sweep);
//  - entries are checked against what they show when used: a backdrop against
//    the wallpaper surfaces, a copy against the picture key (the workspace's
//    override, or the global wallpaper config for workspaces without one);
//  - copies are capped per `OutKey` ([`MAX_COPIES_PER_CONTEXT`]), least recently
//    shown first.
// Textures are owned through `crate::blur::OwnedTex`, so every removal has the
// renderers delete them.

/// A context that drew nothing of an output this long is taken as gone (a
/// rebuilt renderer, a mirror switched off).
const CONTEXT_IDLE: Duration = Duration::from_secs(30);
/// The most contexts one output keeps, for renderers churning within
/// [`CONTEXT_IDLE`]; the least recently seen go first.
const MAX_CONTEXTS_PER_OUTPUT: usize = 8;

/// Everything the backdrop keeps between frames.
#[derive(Default)]
pub struct BackdropState {
    outputs: HashMap<OutKey, Cached>,
    /// The app grid's stronger backdrop, per output that showed the grid.
    grid: HashMap<OutKey, Cached>,
    /// Element identities per output, by slot number (see [`Prepared`]). A map,
    /// not a list: slot numbers are sparse (the copies start at
    /// [`SNAPSHOT_SLOT_BASE`]), and a list grew to a million entries per screen.
    /// Keyed like the textures, per output and context: a mirror drawing the
    /// same output on another GPU has its own damage tracker and elements.
    slots: HashMap<OutKey, HashMap<usize, Slot>>,
    generation: u64,
    /// When a frame is wanted: a held-back re-blur, a failed blur's or copy's
    /// retry, a copy that is due. One timer runs, for the earliest of them, and
    /// re-arms for the next when it fires, so no deadline swallows a later one.
    wakeups: Wakeups,
    wake_armed: Option<(Instant, smithay::reexports::calloop::RegistrationToken)>,
    /// Per-workspace wallpaper copies by (output and context, override text,
    /// dark theme).
    snaps: HashMap<(OutKey, String, bool), Snap>,
    /// What each output's wallpaper showed last, per drawing context, for the copies.
    watch: HashMap<OutKey, SnapWatch>,
    /// When each output and context last drew anything of the backdrop: what
    /// decides that a context is live (see the cache rules above).
    seen: HashMap<OutKey, Instant>,
    /// Outputs (by `output_key`) whose backdrop ran the blur chain in the frame
    /// being composed, for the frame-time guard (`crate::blur::apply`).
    redrew: Vec<String>,
}

impl BackdropState {
    /// GPU memory the cached backdrops hold, in bytes.
    pub fn texture_bytes(&self) -> usize {
        let bytes = |t: &GlesTexture| {
            let s = t.size();
            s.w.max(0) as usize * s.h.max(0) as usize * 4
        };
        self.outputs
            .values()
            .chain(self.grid.values())
            .filter_map(|c| c.tex.as_ref())
            .map(|b| bytes(&b.tex))
            .sum::<usize>()
            + self.snaps.values().map(|s| bytes(&s.tex.0)).sum::<usize>()
    }

    /// Drop every screen's blurred backdrop: blur went off. The wallpaper
    /// copies stay, they are not blur.
    pub fn release_blurred(&mut self) {
        self.outputs.clear();
        self.grid.clear();
    }

    /// Whether any screen holds a blurred backdrop.
    pub fn has_blurred(&self) -> bool {
        !(self.outputs.is_empty() && self.grid.is_empty())
    }

    /// The screens (by `output_key`) with a blurred backdrop that worked.
    pub fn blurred_outputs(&self) -> impl Iterator<Item = &str> {
        self.outputs
            .iter()
            .filter(|(_, c)| c.tex.is_some())
            .map(|((o, _), _)| o.as_str())
    }

    /// Whether `output`'s backdrop ran the blur chain in this frame; clears it.
    pub fn take_redrew(&mut self, output: &str) -> bool {
        let before = self.redrew.len();
        self.redrew.retain(|o| o != output);
        self.redrew.len() != before
    }

    /// Whether any cache holds an entry.
    pub fn holds_anything(&self) -> bool {
        !(self.outputs.is_empty()
            && self.grid.is_empty()
            && self.snaps.is_empty()
            && self.watch.is_empty()
            && self.slots.is_empty())
    }

    /// `key` drew something now.
    fn touch(&mut self, key: &OutKey, now: Instant) {
        self.seen.insert(key.clone(), now);
    }

    /// Apply the cache rules (see above): keep only entries of `live` outputs
    /// and of contexts that are live for them. Returns the next moment a context
    /// may go idle, for a wake-up.
    pub fn sweep(&mut self, live: &[String], now: Instant) -> Option<Instant> {
        self.seen.retain(|(o, _), _| live.contains(o));
        let keep = retained_keys(&self.seen, now);
        let keep_key = |k: &OutKey| keep.contains(k);
        self.outputs.retain(|k, _| keep_key(k));
        self.grid.retain(|k, _| keep_key(k));
        self.slots.retain(|k, _| keep_key(k));
        self.snaps.retain(|(k, _, _), _| keep_key(k));
        self.watch.retain(|k, _| keep_key(k));
        self.wakeups
            .due
            .retain(|(o, _), _| o == ALL_OUTPUTS || live.contains(o));
        self.redrew.retain(|o| live.contains(o));
        self.seen.retain(|k, _| keep_key(k));
        next_idle(&self.seen)
    }

    fn slot(&mut self, output: &OutKey, index: usize, sig: u64) -> (Id, CommitCounter) {
        let slot = self
            .slots
            .entry(output.clone())
            .or_default()
            .entry(index)
            .or_insert_with(|| Slot {
                id: Id::new(),
                commit: CommitCounter::default(),
                sig: 0,
            });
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
fn same_wallpaper(
    cached: &[(Id, CommitCounter)],
    now: &[WaylandSurfaceRenderElement<GlesRenderer>],
) -> bool {
    cached.len() == now.len()
        && cached
            .iter()
            .zip(now)
            .all(|((id, commit), e)| id == e.id() && *commit == e.current_commit())
}

/// What one overview frame on one output needs to draw the blurred backdrop.
pub struct Prepared {
    output: OutKey,
    blurred: Blurred,
    programs: Programs,
    generation: u64,
    /// Added to every element slot, so the two backdrops never share one.
    slot_base: usize,
}

impl BackdropState {
    fn cache(&mut self, look: Look) -> &mut HashMap<OutKey, Cached> {
        match look {
            Look::Overview => &mut self.outputs,
            Look::AppGrid => &mut self.grid,
        }
    }
}

/// The blurred backdrop for `output`, blurring the wallpaper first when the
/// cached one no longer matches. `None` while blur is off, while the wallpaper
/// is not mapped, or when the GPU cannot run the shaders: the caller then draws
/// the flat backdrop.
pub fn prepare(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
) -> Option<Prepared> {
    prepare_in(state, renderer, output, Look::Overview)
}

/// The app grid's stronger backdrop for `output`, like [`prepare`]. Asked only
/// while the grid shows on `output`, so a screen that never showed it keeps no
/// second texture.
pub fn prepare_grid(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
) -> Option<Prepared> {
    prepare_in(state, renderer, output, Look::AppGrid)
}

fn prepare_in(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    look: Look,
) -> Option<Prepared> {
    state.backdrop.touch(
        &(crate::blur::output_key(output), renderer.context_id()),
        Instant::now(),
    );
    sweep(state);
    let Some(base) = crate::blur::static_strength(state, renderer) else {
        // Blur is off for this renderer: free this screen's textures, a later
        // switch-on blurs again. The other screens keep theirs; each is asked
        // when it is drawn.
        let key = (crate::blur::output_key(output), renderer.context_id());
        state.backdrop.outputs.remove(&key);
        state.backdrop.grid.remove(&key);
        return None;
    };
    let (strength, slot_base) = match look {
        Look::Overview => (base, 0),
        Look::AppGrid => (grid_strength(base), GRID_SLOT_BASE),
    };
    let programs = programs(renderer)?;
    let full = output_full(output)?;
    let scale = output.current_scale().fractional_scale();
    let name = crate::blur::output_key(output);
    let context = renderer.context_id();
    let mut wallpaper = Vec::new();
    crate::overview::wallpaper_elements(renderer, output, 1.0, scale, &mut wallpaper);
    if wallpaper.is_empty() {
        // No wallpaper (its client exited or shows nothing): its blur is of a
        // picture that is gone. Drop it; the OwnedTex has it deleted.
        let key = (name, context);
        state.backdrop.outputs.remove(&key);
        state.backdrop.grid.remove(&key);
        return None;
    }
    let okey: OutKey = (name.clone(), context.clone());
    let now = Instant::now();
    // (same frame: size, scale, strength and context; same wallpaper content)
    let (same_frame, same_content, held_back) = match state.backdrop.cache(look).get(&okey) {
        Some(c) => (
            // A failed blur counts as stale again after RETRY_FAILED.
            c.context == context
                && c.full == full
                && c.scale == scale.to_bits()
                && c.strength == strength
                && (c.tex.is_some() || now.saturating_duration_since(c.at) < RETRY_FAILED),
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
            .cache(look)
            .get(&okey)
            .map(|c| REBLUR_EVERY.saturating_sub(now.saturating_duration_since(c.at)))
            .unwrap_or(REBLUR_EVERY);
        wake_in(state, &name, Wake::Reblur, wait);
    }
    if !fresh {
        let mut owner = None;
        // The chain runs now, whatever comes of it: frame-time guard work.
        if !state.backdrop.redrew.contains(&name) {
            state.backdrop.redrew.push(name.clone());
        }
        let tex = match crate::blur::blur_once(renderer, &wallpaper, scale, full, strength) {
            Ok((tex, tex_full, _, offset)) => {
                state.perf.backdrop_blurs += 1;
                owner = Some(crate::blur::OwnedTex(tex.clone()));
                Some(Blurred {
                    tex,
                    full: tex_full,
                    offset,
                })
            }
            Err(e) => {
                tracing::warn!(output = %name, error = ?e, "backdrop: blurring the wallpaper failed; flat backdrop, trying again in a while");
                // The overview may sit still by then: bring the frame that retries.
                wake_in(
                    state,
                    &name,
                    Wake::Retry,
                    RETRY_FAILED + Duration::from_millis(20),
                );
                None
            }
        };
        state.backdrop.generation += 1;
        let cached = Cached {
            context,
            full,
            scale: scale.to_bits(),
            strength,
            wallpaper: wallpaper
                .iter()
                .map(|e| (e.id().clone(), e.current_commit()))
                .collect(),
            tex,
            generation: state.backdrop.generation,
            at: now,
            _owner: owner,
        };
        state.backdrop.cache(look).insert(okey.clone(), cached);
    }
    let cached = state.backdrop.cache(look).get(&okey)?;
    let blurred = cached.tex.clone()?;
    Some(Prepared {
        output: okey,
        blurred,
        programs,
        generation: cached.generation,
        slot_base,
    })
}

/// The keys that stay, from when each was last seen: per output, its most
/// recently seen context, and every context seen within [`CONTEXT_IDLE`], at
/// most [`MAX_CONTEXTS_PER_OUTPUT`] (the most recently seen). Pure.
fn retained_keys(seen: &HashMap<OutKey, Instant>, now: Instant) -> Vec<OutKey> {
    let mut by_output: HashMap<&str, Vec<(&OutKey, Instant)>> = HashMap::new();
    for (k, at) in seen {
        by_output.entry(k.0.as_str()).or_default().push((k, *at));
    }
    let mut keep = Vec::new();
    for (_, mut ks) in by_output {
        // Newest first: the newest always stays, the rest while not idle, up to the cap.
        ks.sort_by_key(|(_, at)| std::cmp::Reverse(*at));
        for (i, (k, at)) in ks.into_iter().enumerate() {
            if i >= MAX_CONTEXTS_PER_OUTPUT {
                break;
            }
            if i == 0 || now.saturating_duration_since(at) <= CONTEXT_IDLE {
                keep.push(k.clone());
            }
        }
    }
    keep
}

/// When the next context that is not its output's newest goes idle. Pure.
fn next_idle(seen: &HashMap<OutKey, Instant>) -> Option<Instant> {
    let mut newest: HashMap<&str, Instant> = HashMap::new();
    for (k, at) in seen {
        let e = newest.entry(k.0.as_str()).or_insert(*at);
        if *at > *e {
            *e = *at;
        }
    }
    seen.iter()
        .filter(|(k, at)| newest.get(k.0.as_str()).is_some_and(|n| **at < *n))
        .map(|(_, at)| *at + CONTEXT_IDLE)
        .min()
}

/// Run the cache rules for the session: the live outputs from the space, a
/// wake-up when the next context goes idle. Called on every backdrop frame, on
/// the one output-change path, and by the wake-up timer.
pub fn sweep(state: &mut WorkspaceCore) {
    let live: Vec<String> = state.space.outputs().map(crate::blur::output_key).collect();
    let now = Instant::now();
    if let Some(due) = state.backdrop.sweep(&live, now) {
        wake_in_at(state, Wake::Idle, due + Duration::from_millis(50));
    }
}

/// The sweep for a change of screens (`crate::blur::outputs_changed`, which runs
/// the renderers' cleanup after it).
pub fn sweep_outputs(state: &mut WorkspaceCore) {
    sweep(state);
}

/// Why the backdrop wants a frame later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Wake {
    /// A re-blur held back by [`REBLUR_EVERY`] is due.
    Reblur,
    /// A failed blur is tried again.
    Retry,
    /// A wallpaper copy is due, or tried again.
    Copy,
    /// A context of a screen may have gone idle (see [`sweep_idle`]).
    Idle,
}

/// The frames the backdrop wants, at most one per screen and purpose: asking
/// again for the same moves it to the earlier time while it is still to come.
/// Each frame asks for the same deadline again, so a list grew with near
/// copies and pushed the later ones out.
#[derive(Debug, Default)]
pub struct Wakeups {
    due: HashMap<(String, Wake), Instant>,
}

impl Wakeups {
    /// Want a frame for `output` and `kind` at `at`.
    pub fn want(&mut self, output: &str, kind: Wake, at: Instant, now: Instant) {
        match self.due.get_mut(&(output.to_string(), kind)) {
            Some(d) if *d > now && *d <= at => {}
            Some(d) => *d = at,
            None => {
                self.due.insert((output.to_string(), kind), at);
            }
        }
    }

    /// Forget what is past at `now`; the earliest deadline still to come.
    pub fn next(&mut self, now: Instant) -> Option<Instant> {
        self.due.retain(|_, d| *d > now);
        self.due.values().min().copied()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.due.len()
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.due.is_empty()
    }
}

/// Bring a frame in `wait` for `output`, on a screen that paints none
/// meanwhile: a held-back re-blur, a retry or a wallpaper copy is due then.
fn wake_in(state: &mut WorkspaceCore, output: &str, kind: Wake, wait: Duration) {
    let now = Instant::now();
    state.backdrop.wakeups.want(output, kind, now + wait, now);
    arm_next_wake(state);
}

/// The output name session-wide wake-ups (the idle sweep) are kept under.
const ALL_OUTPUTS: &str = "*";

/// Bring a frame at `at` for something that is not one screen's.
fn wake_in_at(state: &mut WorkspaceCore, kind: Wake, at: Instant) {
    let now = Instant::now();
    state.backdrop.wakeups.want(ALL_OUTPUTS, kind, at, now);
    arm_next_wake(state);
}

/// Arm the one timer for the earliest wanted frame still to come; it re-arms
/// for the next after it fires.
fn arm_next_wake(state: &mut WorkspaceCore) {
    use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
    let Some(next) = state.backdrop.wakeups.next(Instant::now()) else {
        return;
    };
    if let Some((at, token)) = state.backdrop.wake_armed {
        if at <= next {
            return;
        }
        state.loop_handle.remove(token);
        state.backdrop.wake_armed = None;
    }
    let armed = state
        .loop_handle
        .insert_source(Timer::from_deadline(next), |_, _, data| {
            data.state.backdrop.wake_armed = None;
            data.state.queue_redraw();
            // Idle contexts go also with the overview closed, when no frame of it
            // would run the sweep; their OwnedTex marks the renderers.
            sweep(&mut data.state);
            crate::blur::clean_dropped(&mut data.state, None);
            // Outside any frame: publish at once when the limit allows.
            crate::blur::sync_blur_stats(&mut data.state, true);
            arm_next_wake(&mut data.state);
            TimeoutAction::Drop
        });
    if let Ok(token) = armed {
        state.backdrop.wake_armed = Some((next, token));
    }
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
    pub const ALL: [Corner; 4] = [
        Corner::TopLeft,
        Corner::TopRight,
        Corner::BottomLeft,
        Corner::BottomRight,
    ];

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
    [
        r.loc.x as u64,
        r.loc.y as u64,
        r.size.w as u64,
        r.size.h as u64,
    ]
}

/// Where the patch over one corner of `card` is drawn. It starts from the card's
/// edges as drawn: rounding the patch by itself left a line of the card beside
/// it on a fractional scale.
pub(crate) fn corner_patch(
    card: Rectangle<i32, Logical>,
    radius: i32,
    oscale: f64,
    corner: Corner,
) -> Rectangle<i32, Physical> {
    let card = card.to_physical_precise_round(oscale);
    let r = (f64::from(radius) * oscale).round() as i32;
    let (right, bottom) = (card.loc.x + card.size.w - r, card.loc.y + card.size.h - r);
    let at = match corner {
        Corner::TopLeft => card.loc,
        Corner::TopRight => (right, card.loc.y).into(),
        Corner::BottomLeft => (card.loc.x, bottom).into(),
        Corner::BottomRight => (right, bottom).into(),
    };
    Rectangle::new(at, (r, r).into())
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
        let parts = [
            self.generation,
            dim.to_bits() as u64,
            alpha.to_bits() as u64,
            gx,
            gy,
            gw,
            gh,
            c0,
            c1,
            c2,
        ];
        let (id, commit) = state.slot(&self.output, self.slot_base + slot, sig(&parts));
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
    pub fn full(
        &self,
        state: &mut BackdropState,
        size: Size<i32, Logical>,
        oscale: f64,
        dim: f32,
        alpha: f32,
    ) -> Option<BackdropElement> {
        let geo = Rectangle::<i32, Logical>::from_size(size).to_physical_precise_round(oscale);
        self.element(state, 0, geo, dim, alpha, None)
    }

    /// The four corner patches of `card` (logical, output-local) with corner
    /// radius `radius`, at the backdrop's `dim` and `alpha`, pushed into `out`
    /// front to back. `index` numbers the card
    /// within the frame so every patch keeps its identity.
    #[allow(clippy::too_many_arguments)]
    pub fn corners(
        &self,
        state: &mut BackdropState,
        index: usize,
        card: Rectangle<i32, Logical>,
        clip: Rectangle<i32, Logical>,
        radius: i32,
        oscale: f64,
        dim: f32,
        alpha: f32,
        out: &mut Vec<BackdropElement>,
    ) {
        if radius <= 0 || card.size.w < 2 * radius || card.size.h < 2 * radius {
            return;
        }
        let clip = clip.to_physical_precise_round(oscale);
        for (k, corner) in Corner::ALL.into_iter().enumerate() {
            let geo = corner_patch(card, radius, oscale, corner);
            // A corner cut off by the clip is not drawn: the patch would show outside it.
            if !clip.contains_rect(geo) {
                continue;
            }
            if let Some(e) = self.element(state, 1 + index * 8 + k, geo, dim, alpha, Some(corner)) {
                out.push(e);
            }
        }
    }

    /// The shadow around `card` (logical, output-local) with corner radius
    /// `radius`, in four bands cut to `clip`, pushed into `out`. `alpha` fades it.
    #[allow(clippy::too_many_arguments)]
    pub fn shadow(
        &self,
        state: &mut BackdropState,
        index: usize,
        card: Rectangle<i32, Logical>,
        clip: Rectangle<i32, Logical>,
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
        let clip = clip.to_physical_precise_round(oscale);
        let bands = shadow_bands(c, b, r);
        for (k, band) in bands.into_iter().enumerate() {
            let Some(band) = band.and_then(|b| b.intersection(clip)) else {
                continue;
            };
            let card_rel = [
                (c.loc.x - band.loc.x) as f32,
                (c.loc.y - band.loc.y) as f32,
                c.size.w as f32,
                c.size.h as f32,
            ];
            let [bx, by, bw, bh] = rect_bits(band);
            let [cx, cy, cw, ch] = rect_bits(c);
            let parts = [
                alpha.to_bits() as u64,
                r as u64,
                b as u64,
                bx,
                by,
                bw,
                bh,
                cx,
                cy,
                cw,
                ch,
            ];
            let (id, commit) = state.slot(
                &self.output,
                self.slot_base + 1 + index * 8 + 4 + k,
                sig(&parts),
            );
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
pub fn shadow_bands(
    card: Rectangle<i32, Physical>,
    reach: i32,
    radius: i32,
) -> [Option<Rectangle<i32, Physical>>; 4] {
    let (x, y, w, h) = (card.loc.x, card.loc.y, card.size.w, card.size.h);
    let rect = |x: i32, y: i32, w: i32, h: i32| {
        (w > 0 && h > 0).then(|| Rectangle::new((x, y).into(), (w, h).into()))
    };
    let side_h = h - 2 * radius;
    [
        rect(x - reach, y - reach, w + 2 * reach, reach + radius),
        rect(x - reach, y + h - radius, w + 2 * reach, reach + radius),
        rect(x - reach, y + radius, reach + radius, side_h),
        rect(x + w - radius, y + radius, reach + radius, side_h),
    ]
}

// ---------------------------------------------------------------------------
// Per-workspace wallpaper copies

/// The widest a workspace's wallpaper copy gets, in physical pixels.
const SNAPSHOT_MAX_W: f64 = 800.0;
/// A new wallpaper picture must stand this long before it is copied: workspace-wallpaper
/// crossfades between pictures.
const SNAPSHOT_SETTLE: Duration = Duration::from_millis(400);
/// After a workspace switch that brought no new picture, how long until the one
/// showing counts as the new workspace's.
const SNAPSHOT_SWITCH_WAIT: Duration = Duration::from_millis(1500);
/// How long after a failed copy the next try is.
const SNAPSHOT_RETRY: Duration = Duration::from_secs(5);
/// Element slots for the copies, after the backdrop's own.
const SNAPSHOT_SLOT_BASE: usize = 1 << 20;

/// The `wallpaper` config, resolved the way workspace-wallpaper resolves it
/// (`contentKey` in workspace-wallpaper/wallpaper.js): what a workspace shows on a
/// screen in a theme. Two workspaces with the same [`WsWallpapers::key`] show the
/// same picture there, and a copy keyed by it is stale once it is no one's.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WsWallpapers {
    /// The `wallpaper` object (`Null` without one).
    wp: serde_json::Value,
    /// Some workspace has an override (copies are needed at all).
    any: bool,
}

/// One image entry for `theme`: a string for both themes, or `{ light, dark }`
/// (the theme's, else light, else dark). As pickThemed in wallpaper.js.
fn pick_themed(entry: Option<&serde_json::Value>, theme: &str) -> Option<String> {
    match entry? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Object(o) => [theme, "light", "dark"]
            .iter()
            .find_map(|k| o.get(*k).and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
            .map(str::to_string),
        _ => None,
    }
}

/// A `{ default, outputs }` scope for a screen and theme: the screen's entry,
/// else the default. As imageInScope in wallpaper.js.
fn image_in_scope(
    scope: Option<&serde_json::Value>,
    connector: &str,
    theme: &str,
) -> Option<String> {
    let scope = scope?.as_object()?;
    let outputs = scope.get("outputs").and_then(|o| o.as_object());
    pick_themed(outputs.and_then(|o| o.get(connector)), theme)
        .or_else(|| pick_themed(scope.get("default"), theme))
}

impl WsWallpapers {
    /// The theme the wallpaper resolves in: its own `theme` when set, else the
    /// desktop's.
    fn theme(&self, dark: bool) -> &'static str {
        match self.wp.get("theme").and_then(|t| t.as_str()) {
            Some("dark") => "dark",
            Some("light") => "light",
            _ if dark => "dark",
            _ => "light",
        }
    }

    /// What workspace `ws` shows on the screen `connector` in the desktop theme
    /// (`dark`): its override for that screen and theme, else the global source
    /// (a folder, or the screen's image).
    pub fn key(&self, ws: usize, connector: &str, dark: bool) -> String {
        // How the picture is laid on the screen is part of what it shows: a
        // copy taken in `cover` is not the picture in `tile`.
        format!(
            "{}|mode:{}",
            self.source_key(ws, connector, dark),
            self.mode()
        )
    }

    /// The scaling mode, as normalizeMode in wallpaper.js reads it.
    fn mode(&self) -> &'static str {
        match self.wp.get("mode").and_then(|m| m.as_str()) {
            Some("contain" | "fit") => "contain",
            Some("fill" | "stretch") => "fill",
            Some("center" | "centered") => "center",
            Some("tile" | "tiled") => "tile",
            _ => "cover",
        }
    }

    /// [`Self::key`] without the mode.
    fn source_key(&self, ws: usize, connector: &str, dark: bool) -> String {
        let theme = self.theme(dark);
        let wss = self.wp.get("workspaces").and_then(|w| w.as_object());
        if let Some(path) =
            image_in_scope(wss.and_then(|w| w.get(&ws.to_string())), connector, theme)
        {
            return format!("ws:{path}");
        }
        let source = match self.wp.get("source").and_then(|s| s.as_str()) {
            Some("folder") => "folder",
            Some("image") => "image",
            _ => {
                let any_image = pick_themed(self.wp.get("default"), "light").is_some()
                    || self
                        .wp
                        .get("outputs")
                        .and_then(|o| o.as_object())
                        .is_some_and(|o| {
                            o.values().any(|v| pick_themed(Some(v), "light").is_some())
                        });
                if any_image {
                    "image"
                } else {
                    "folder"
                }
            }
        };
        if source == "folder" {
            let folder = self.wp.get("folder");
            let dir = folder
                .and_then(|f| f.get(theme))
                .and_then(|d| d.as_str())
                .unwrap_or("");
            let rotation = folder
                .and_then(|f| f.get("rotation"))
                .and_then(|r| r.as_str())
                .unwrap_or("");
            return format!("folder:{theme}:{dir}:{rotation}");
        }
        format!(
            "img:{}",
            image_in_scope(Some(&self.wp), connector, theme).unwrap_or_default()
        )
    }

    pub fn any(&self) -> bool {
        self.any
    }

    /// Whether workspaces `a` and `b` show the same picture on `connector`.
    pub fn same_picture(&self, a: usize, b: usize, connector: &str, dark: bool) -> bool {
        a == b || !self.any || self.key(a, connector, dark) == self.key(b, connector, dark)
    }
}

/// Read the `wallpaper` config. A workspace override counts when its key is a
/// workspace index and its value not null; at most 64 are looked at.
pub fn parse_ws_wallpapers(doc: &serde_json::Value) -> WsWallpapers {
    let wp = doc
        .get("wallpaper")
        .filter(|w| w.is_object())
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let any = wp
        .get("workspaces")
        .and_then(|w| w.as_object())
        .is_some_and(|m| {
            m.iter()
                .take(64)
                .any(|(k, v)| k.parse::<usize>().is_ok() && !v.is_null())
        });
    WsWallpapers { wp, any }
}

/// The per-workspace wallpaper overrides, re-read after a config change.
pub fn ws_wallpapers() -> Arc<WsWallpapers> {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<crate::cfgwatch::Cached<Arc<WsWallpapers>>>> = Mutex::new(None);
    let mut guard = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    crate::cfgwatch::cached(&mut guard, |doc| {
        Arc::new(doc.map(parse_ws_wallpapers).unwrap_or_default())
    })
}

/// A workspace's wallpaper, copied while it was current.
struct Snap {
    /// Owned for the blur's cleanup, like the backdrop (crate::blur::OwnedTex).
    tex: crate::blur::OwnedTex,
    /// The output's physical size (as composed) the copy was taken at.
    full: (i32, i32),
    context: ContextId<GlesTexture>,
    generation: u64,
    /// When a card last showed it (or it was taken), for dropping the oldest.
    used: Instant,
}

/// What an output's wallpaper surface showed at the last frame.
struct SnapWatch {
    seen: Vec<(Id, CommitCounter)>,
    changed_at: Instant,
    active: usize,
    switched_at: Instant,
    /// A switch happened and no new picture came yet.
    waiting: bool,
    /// The picture showing now is copied.
    kept: bool,
}

/// An element drawn at `k` times its size around the origin, by reference: how
/// the wallpaper goes into its small copy.
struct Scaled<'a, E>(&'a E, f64);

impl<E: Element> Element for Scaled<'_, E> {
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
        let r = self.0.geometry(scale);
        let f = |v: i32| (v as f64 * self.1).round() as i32;
        let (x0, y0) = (f(r.loc.x), f(r.loc.y));
        let (x1, y1) = (
            f(r.loc.x.saturating_add(r.size.w)),
            f(r.loc.y.saturating_add(r.size.h)),
        );
        Rectangle::new((x0, y0).into(), ((x1 - x0).max(0), (y1 - y0).max(0)).into())
    }

    fn alpha(&self) -> f32 {
        self.0.alpha()
    }

    fn kind(&self) -> Kind {
        self.0.kind()
    }
}

impl<R: Renderer, E: RenderElement<R>> RenderElement<R> for Scaled<'_, E> {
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

/// The size of a copy of a `full`-sized wallpaper, at most [`SNAPSHOT_MAX_W`] wide.
pub fn snapshot_size(full: (i32, i32)) -> (i32, i32, f64) {
    let k = (SNAPSHOT_MAX_W / full.0.max(1) as f64).min(1.0);
    let w = ((full.0 as f64 * k).round() as i32).max(1);
    let h = ((full.1 as f64 * k).round() as i32).max(1);
    (w, h, k)
}

fn render_snapshot<E: RenderElement<GlesRenderer>>(
    renderer: &mut GlesRenderer,
    wallpaper: &[E],
    full: (i32, i32),
    scale: f64,
) -> Result<GlesTexture, GlesError> {
    use smithay::backend::allocator::Fourcc;
    use smithay::backend::renderer::damage::OutputDamageTracker;
    use smithay::backend::renderer::{Bind, Offscreen};
    let (w, h, k) = snapshot_size(full);
    let mut tex: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, (w, h).into())?;
    let scaled: Vec<Scaled<'_, E>> = wallpaper.iter().map(|e| Scaled(e, k)).collect();
    let mut target = renderer.bind(&mut tex)?;
    let mut tracker = OutputDamageTracker::new((w, h), scale, Transform::Normal);
    tracker
        .render_output(renderer, &mut target, 0, &scaled, [0.0, 0.0, 0.0, 1.0])
        .map_err(|e| match e {
            smithay::backend::renderer::damage::Error::Rendering(e) => e,
            smithay::backend::renderer::damage::Error::OutputNoMode(_) => {
                GlesError::FramebufferBindingError
            }
        })?;
    drop(target);
    Ok(tex)
}

/// Keep the current workspace's wallpaper copy on `output` up to date. Called by
/// both backends on every frame they build; with no per-workspace overrides it
/// returns at once and keeps nothing. A copy is taken once a new picture stood
/// for [`SNAPSHOT_SETTLE`], or [`SNAPSHOT_SWITCH_WAIT`] after a switch that
/// brought none; a timer brings that frame on an idle desktop.
pub fn snapshot_tick(state: &mut WorkspaceCore, renderer: &mut GlesRenderer, output: &Output) {
    let cfg = ws_wallpapers();
    if !cfg.any() && (!state.backdrop.snaps.is_empty() || !state.backdrop.watch.is_empty()) {
        // The copies' OwnedTex marks the renderers, which delete them at the
        // end of this frame's blur pass.
        state.backdrop.snaps.clear();
        state.backdrop.watch.clear();
    }
    let name = crate::blur::output_key(output);
    let okey: OutKey = (name.clone(), renderer.context_id());
    // The cache rules first, on every frame that holds anything: a renderer
    // rebuilt while the overview is closed retires the old context's entries
    // here, whatever this frame returns early for below.
    if state.backdrop.holds_anything() {
        state.backdrop.touch(&okey, Instant::now());
        sweep(state);
    }
    // Nothing held for this screen and nothing to copy: no work on this frame.
    if !cfg.any()
        && !state.backdrop.outputs.contains_key(&okey)
        && !state.backdrop.grid.contains_key(&okey)
    {
        return;
    }
    // Without copies to take, only a wallpaper that went away matters.
    if !cfg.any() && crate::overview::wallpaper_shown(output) {
        return;
    }
    let Some(full) = output_full(output) else {
        return;
    };
    let scale = output.current_scale().fractional_scale();
    let mut wallpaper = Vec::new();
    crate::overview::wallpaper_elements(renderer, output, 1.0, scale, &mut wallpaper);
    if wallpaper.is_empty() {
        // The wallpaper went away (its client exited, or shows nothing), also
        // with the overview closed: what was made from it goes, the blurred
        // backdrop and this screen's copies, and the sweep runs.
        state.backdrop.outputs.remove(&okey);
        state.backdrop.grid.remove(&okey);
        state.backdrop.snaps.retain(|(k, _, _), _| *k != okey);
        state.backdrop.watch.remove(&okey);
        sweep(state);
        return;
    }
    if !cfg.any() {
        return;
    }
    let now = Instant::now();
    // (Outputs and contexts went by the cache rules above.) Copies of pictures
    // no workspace shows any more (an override or the global wallpaper
    // changed), and of the other theme (an override can name a picture per
    // theme; the next switch back takes fresh ones), go.
    state.backdrop.touch(&okey, now);
    {
        let connector = output.name();
        let dark = state.overview.dark;
        let keys: Vec<String> = (0..state.workspaces.len())
            .map(|i| cfg.key(i, &connector, dark))
            .collect();
        // Only this screen's copies are judged here: the keys are this screen's
        // pictures, and another screen's copies (another wallpaper) are its own
        // frame's business. This screen's copies of another size (a mode or
        // rotation change) would stretch: they go too, and are taken again.
        let dropped = purge_copies(
            &mut state.backdrop.snaps,
            &name,
            &keys,
            dark,
            |k, snap: &Snap| *k == okey && snap.full != full,
        );
        if dropped {
            // What was dropped may be the picture showing now: take it again
            // once it is steady.
            for (k, w) in state.backdrop.watch.iter_mut() {
                if k.0 == name {
                    w.kept = false;
                }
            }
        }
    }
    let active = state.active_workspace;
    let watch = state
        .backdrop
        .watch
        .entry(okey.clone())
        .or_insert_with(|| SnapWatch {
            seen: Vec::new(),
            changed_at: now,
            active,
            switched_at: now,
            waiting: false,
            kept: false,
        });
    if watch.active != active {
        watch.active = active;
        watch.switched_at = now;
        watch.waiting = true;
        watch.kept = false;
    }
    if !same_wallpaper(&watch.seen, &wallpaper) {
        watch.seen = wallpaper
            .iter()
            .map(|e| (e.id().clone(), e.current_commit()))
            .collect();
        watch.changed_at = now;
        watch.waiting = false;
        watch.kept = false;
    }
    // Kept means a copy of the picture showing now exists for this renderer; the
    // purge above may have dropped it.
    let showing_key = (
        okey.clone(),
        cfg.key(active, &output.name(), state.overview.dark),
        state.overview.dark,
    );
    if watch.kept && state.backdrop.snaps.contains_key(&showing_key) {
        return;
    }
    watch.kept = false;
    let due = if watch.waiting {
        watch.switched_at + SNAPSHOT_SWITCH_WAIT
    } else {
        watch.changed_at + SNAPSHOT_SETTLE
    };
    if now < due {
        wake_in(state, &name, Wake::Copy, due - now);
        return;
    }
    let key = showing_key;
    match render_snapshot(renderer, &wallpaper, full, scale) {
        Ok(tex) => {
            if let Some(w) = state.backdrop.watch.get_mut(&okey) {
                w.kept = true;
            }
            state.backdrop.generation += 1;
            let snap = Snap {
                tex: crate::blur::OwnedTex(tex),
                full,
                context: renderer.context_id(),
                generation: state.backdrop.generation,
                used: now,
            };
            state.backdrop.snaps.insert(key, snap);
            // Bounded per screen and context (each context needs its own copy of
            // every picture it shows): the least recently shown go first.
            cap_copies(&mut state.backdrop.snaps, &okey, MAX_COPIES_PER_CONTEXT);
        }
        Err(e) => {
            // Not kept: try again after SNAPSHOT_RETRY (the timer brings a frame).
            tracing::warn!(output = %name, error = ?e, "backdrop: copying a workspace wallpaper failed");
            if let Some(w) = state.backdrop.watch.get_mut(&okey) {
                w.changed_at = now + SNAPSHOT_RETRY;
                w.waiting = false;
            }
            wake_in(state, &name, Wake::Copy, SNAPSHOT_RETRY + SNAPSHOT_SETTLE);
        }
    }
}

/// Drop `output`'s copies whose picture key is not one of `keys` (no workspace
/// shows it on that screen any more), of the other theme, or that `stale`
/// rejects; other screens' copies stay. Returns whether anything went. Pure.
fn purge_copies<T>(
    snaps: &mut HashMap<(OutKey, String, bool), T>,
    output: &str,
    keys: &[String],
    dark: bool,
    stale: impl Fn(&OutKey, &T) -> bool,
) -> bool {
    let before = snaps.len();
    snaps.retain(|(k, key, d), snap| {
        k.0 != output || (*d == dark && keys.contains(key) && !stale(k, snap))
    });
    snaps.len() != before
}

/// Keep at most `cap` copies for `key` (one output and context), dropping the
/// least recently shown. Generic over the copy so the rule can be tested. Pure.
fn cap_copies<T: HasUsed>(
    snaps: &mut HashMap<(OutKey, String, bool), T>,
    key: &OutKey,
    cap: usize,
) {
    loop {
        let mine = snaps.iter().filter(|((k, _, _), _)| k == key);
        if mine.clone().count() <= cap {
            break;
        }
        let Some(oldest) = mine.min_by_key(|(_, s)| s.used()).map(|(k, _)| k.clone()) else {
            break;
        };
        snaps.remove(&oldest);
    }
}

/// Something with a last-shown time, for [`cap_copies`].
trait HasUsed {
    fn used(&self) -> Instant;
}

impl HasUsed for Snap {
    fn used(&self) -> Instant {
        self.used
    }
}

/// What a workspace card that is not the current one shows as its wallpaper.
pub enum CardPicture {
    /// The live wallpaper: the workspace has the same picture as the current one.
    Live,
    /// Its own picture, from the copy taken while it was current.
    Copy(SnapshotElement),
    /// Its own picture, never seen this session: the card's plain fill.
    Unknown,
}

/// The wallpaper of workspace `ws`'s card at `card` (logical, output-local).
/// A collapsing card can share its old workspace index with a surviving card.
/// Each needs a distinct slot for damage tracking.
#[allow(clippy::too_many_arguments)]
pub fn card_picture(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    output: &Output,
    ws: usize,
    slot: usize,
    card: Rectangle<i32, Logical>,
    visible: Rectangle<i32, Logical>,
    oscale: f64,
) -> CardPicture {
    let cfg = ws_wallpapers();
    let connector = output.name();
    if cfg.same_picture(ws, state.active_workspace, &connector, state.overview.dark) {
        return CardPicture::Live;
    }
    let name = crate::blur::output_key(output);
    let context = renderer.context_id();
    state
        .backdrop
        .touch(&(name.clone(), context.clone()), Instant::now());
    let key = (
        (name.clone(), context.clone()),
        cfg.key(ws, &connector, state.overview.dark),
        state.overview.dark,
    );
    let full = output_full(output);
    let Some(snap) = state
        .backdrop
        .snaps
        .get_mut(&key)
        .filter(|s| s.context == context && Some(s.full) == full)
    else {
        return CardPicture::Unknown;
    };
    snap.used = Instant::now();
    let geo = visible.to_physical_precise_round(oscale);
    let (tex, generation) = (snap.tex.0.clone(), snap.generation);
    // The part of the copy the visible part of the card shows.
    let ts = tex.size();
    let (kx, ky) = (
        ts.w as f64 / card.size.w.max(1) as f64,
        ts.h as f64 / card.size.h.max(1) as f64,
    );
    let src = Rectangle::<f64, BufferCoords>::new(
        (
            f64::from(visible.loc.x - card.loc.x) * kx,
            f64::from(visible.loc.y - card.loc.y) * ky,
        )
            .into(),
        (
            f64::from(visible.size.w) * kx,
            f64::from(visible.size.h) * ky,
        )
            .into(),
    );
    let [gx, gy, gw, gh] = rect_bits(geo);
    let src_bits = [
        src.loc.x.to_bits(),
        src.loc.y.to_bits(),
        src.size.w.to_bits(),
        src.size.h.to_bits(),
    ];
    let (id, commit) = state.backdrop.slot(
        &(name, context),
        SNAPSHOT_SLOT_BASE + slot,
        sig(&[
            generation,
            gx,
            gy,
            gw,
            gh,
            src_bits[0],
            src_bits[1],
            src_bits[2],
            src_bits[3],
        ]),
    );
    CardPicture::Copy(SnapshotElement {
        id,
        commit,
        geo,
        src,
        tex,
    })
}

// ---------------------------------------------------------------------------
// Elements

/// A workspace's wallpaper copy, scaled into its card.
pub struct SnapshotElement {
    id: Id,
    commit: CommitCounter,
    geo: Rectangle<i32, Physical>,
    /// The part of the copy shown, in its pixels.
    src: Rectangle<f64, BufferCoords>,
    tex: GlesTexture,
}

impl Element for SnapshotElement {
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
        if commit == Some(self.commit) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.geo.size)])
        }
    }

    fn opaque_regions(&self, _scale: Scale<f64>) -> OpaqueRegions<i32, Physical> {
        OpaqueRegions::from_slice(&[Rectangle::from_size(self.geo.size)])
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for SnapshotElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        frame.render_texture_from_to(
            &self.tex,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            1.0,
            None,
            &[],
        )
    }
}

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

impl RenderElement<GlesRenderer> for ShadowElement {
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
                    "card",
                    (self.card[0], self.card[1], self.card[2], self.card[3]),
                ),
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

    /// No pixel of the card shows past its corner patches on any scale.
    #[test]
    fn corner_patches_meet_the_drawn_edges() {
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            for x in 270..290 {
                for w in 1360..1370 {
                    let card = Rectangle::new((x, 205).into(), (w, 769).into());
                    let drawn: Rectangle<i32, Physical> = card.to_physical_precise_round(scale);
                    let patch = corner_patch(card, 21, scale, Corner::BottomRight);
                    assert_eq!(patch.loc.x + patch.size.w, drawn.loc.x + drawn.size.w);
                    assert_eq!(patch.loc.y + patch.size.h, drawn.loc.y + drawn.size.h);
                    let patch = corner_patch(card, 21, scale, Corner::TopLeft);
                    assert_eq!(patch.loc, drawn.loc);
                }
            }
        }
    }

    /// The app grid's backdrop always blurs further than the overview's, up to
    /// the strongest setting, and reads as frosted even at the weakest.
    #[test]
    fn the_app_grid_blurs_further_than_the_overview() {
        let reach = |s: u8| {
            let (n, o) = crate::blur::strength_params(s);
            crate::blur::reach_px(n, o)
        };
        for base in 1..=10u8 {
            let grid = grid_strength(base);
            assert!((7..=10).contains(&grid), "{base} gives {grid}");
            if base < 10 {
                assert!(reach(grid) > reach(base), "{base} gives {grid}");
            }
        }
        assert_eq!(grid_strength(3), 7);
        assert_eq!(grid_strength(0), 7);
        assert_eq!(grid_strength(u8::MAX), 10);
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
        for (px, py) in [
            (90, 150),
            (505, 150),
            (300, 90),
            (300, 305),
            (90, 90),
            (510, 310),
        ] {
            assert!(
                bands.iter().any(|b| b.contains((px, py))),
                "({px},{py}) not shaded"
            );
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

    /// Draw `elements` into a fresh 64x64 texture cleared to transparent and
    /// read it back, row 0 first.
    fn draw<E: RenderElement<GlesRenderer>>(
        renderer: &mut GlesRenderer,
        elements: &[E],
    ) -> Vec<[u8; 4]> {
        use smithay::backend::allocator::Fourcc;
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::{Bind, ExportMem, Offscreen};
        let mut out: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, (64, 64).into())
            .unwrap();
        {
            let mut target = renderer.bind(&mut out).unwrap();
            let mut tracker = OutputDamageTracker::new((64, 64), 1.0, Transform::Normal);
            tracker
                .render_output(renderer, &mut target, 0, elements, [0.0, 0.0, 0.0, 0.0])
                .unwrap();
        }
        let mapping = renderer
            .copy_texture(
                &out,
                Rectangle::from_size((64, 64).into()),
                Fourcc::Abgr8888,
            )
            .unwrap();
        renderer
            .map_texture(&mapping)
            .unwrap()
            .chunks_exact(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect()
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
        let red = SolidColorRenderElement::new(
            Id::new(),
            r(0, 0, 64, 64),
            CommitCounter::default(),
            [1.0, 0.0, 0.0, 1.0],
            Kind::Unspecified,
        );
        let (tex, full, _, offset) =
            crate::blur::blur_once(&mut renderer, &[red], 1.0, (64, 64), 1)
                .expect("the wallpaper blurs");
        let prepared = Prepared {
            output: ("T".into(), renderer.context_id()),
            blurred: Blurred { tex, full, offset },
            programs: programs(&mut renderer).expect("the backdrop shaders compile"),
            generation: 1,
            slot_base: 0,
        };
        let mut state = BackdropState::default();

        let full_el = prepared
            .full(&mut state, (64, 64).into(), 1.0, 0.5, 1.0)
            .unwrap();
        let px = draw(&mut renderer, &[full_el]);
        let mid = px[32 * 64 + 32];
        assert!(
            (110..=145).contains(&mid[0]) && mid[1] < 10 && mid[3] == 255,
            "dimmed red: {mid:?}"
        );

        let card = Rectangle::<i32, Logical>::new((16, 16).into(), (32, 32).into());
        let mut patches = Vec::new();
        let screen = Rectangle::<i32, Logical>::from_size((64, 64).into());
        prepared.corners(&mut state, 0, card, screen, 12, 1.0, 1.0, 1.0, &mut patches);
        assert_eq!(patches.len(), 4);
        let px = draw(&mut renderer, &patches);
        let at = |x: usize, y: usize| px[y * 64 + x];
        assert_eq!(at(16, 16)[3], 255, "the outer corner is backdrop");
        assert_eq!(at(26, 26)[3], 0, "inside the disc is the card");
        assert_eq!(at(32, 32)[3], 0, "the middle of the card has no patch");
        assert_eq!(at(47, 47)[3], 255, "bottom right too");

        // A neighbour card hanging off the top of the screen, as above a side
        // strip's current card: only the screen cuts it, so its two bottom
        // corners are rounded and the two off screen are not drawn.
        let upper = Rectangle::<i32, Logical>::new((16, -20).into(), (32, 40).into());
        patches.clear();
        prepared.corners(
            &mut state,
            1,
            upper,
            screen,
            12,
            1.0,
            1.0,
            1.0,
            &mut patches,
        );
        assert_eq!(patches.len(), 2, "the on-screen corners only");
        let px = draw(&mut renderer, &patches);
        let at = |x: usize, y: usize| px[y * 64 + x];
        assert_eq!(at(16, 19)[3], 255, "the bottom left corner is rounded");
        assert_eq!(at(47, 19)[3], 255, "the bottom right one too");
        assert_eq!(at(32, 10)[3], 0, "the card itself has no patch");

        let mut shadows = Vec::new();
        prepared.shadow(&mut state, 0, card, screen, 4, 1.0, 1.0, &mut shadows);
        let px = draw(&mut renderer, &shadows);
        let at = |x: usize, y: usize| px[y * 64 + x];
        let near = at(15, 32)[3];
        let far = at(2, 32)[3];
        assert!(
            near > far && near > 20,
            "the shadow fades out: {near} then {far}"
        );
        assert_eq!(at(32, 32)[3], 0, "no shadow on the card");
        assert_eq!(at(20, 32)[3], 0, "nor just inside its edge");
    }

    /// A workspace wallpaper copy keeps the picture the right way up, at its
    /// capped size, and draws into a card.
    #[test]
    fn the_gl_wallpaper_copy_keeps_the_picture() {
        use smithay::backend::renderer::element::solid::SolidColorRenderElement;
        let Some(mut renderer) = headless_renderer() else {
            eprintln!("no GPU render node; skipping the GL copy test");
            return;
        };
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
        let tex =
            render_snapshot(&mut renderer, &[red, blue], (64, 64), 1.0).expect("the copy renders");
        assert_eq!(tex.size(), (64, 64).into(), "under the cap, full size");
        let src = Rectangle::from_size((64.0, 64.0).into());
        let el = SnapshotElement {
            id: Id::new(),
            commit: CommitCounter::default(),
            geo: r(0, 0, 64, 64),
            src,
            tex,
        };
        let px = draw(&mut renderer, &[el]);
        let top = px[4 * 64 + 32];
        let bottom = px[60 * 64 + 32];
        assert!(top[0] > 200 && top[2] < 50, "top stays red: {top:?}");
        assert!(
            bottom[2] > 200 && bottom[0] < 50,
            "bottom stays blue: {bottom:?}"
        );
    }

    #[test]
    fn copies_are_capped_in_width() {
        assert_eq!(snapshot_size((2560, 1440)).0, 800);
        assert_eq!(snapshot_size((2560, 1440)).1, 450);
        assert_eq!(snapshot_size((640, 480)), (640, 480, 1.0));
        let (w, h, _) = snapshot_size((0, 0));
        assert!(w >= 1 && h >= 1);
    }

    #[test]
    fn workspace_overrides_from_config() {
        let doc = serde_json::json!({ "wallpaper": { "default": "/g.png", "workspaces": {
            "1": { "default": "/a.png" },
            "2": { "default": "/a.png" },
            "x": { "default": "/b.png" },
            "3": null
        } } });
        let w = parse_ws_wallpapers(&doc);
        assert!(w.any());
        let key = |ws| w.key(ws, "DP-1", true);
        assert_eq!(
            key(0),
            "img:/g.png|mode:cover",
            "no override shows the global wallpaper"
        );
        assert_eq!(key(1), "ws:/a.png|mode:cover");
        assert_eq!(key(1), key(2), "the same override is the same picture");
        assert_eq!(key(3), key(0), "null is no override");
        assert!(!parse_ws_wallpapers(&serde_json::json!({})).any());
        assert!(!parse_ws_wallpapers(
            &serde_json::json!({ "wallpaper": { "workspaces": [1, 2] } })
        )
        .any());
    }

    /// The picture is resolved per screen and theme, as workspace-wallpaper does: an
    /// override for another screen leaves this one on the global wallpaper, and
    /// a themed entry follows the theme.
    #[test]
    fn pictures_resolve_per_screen_and_theme() {
        let w = parse_ws_wallpapers(&serde_json::json!({ "wallpaper": {
            "default": { "light": "/day.png", "dark": "/night.png" },
            "workspaces": { "1": { "outputs": { "HDMI-A-1": "/side.png" } } }
        } }));
        assert!(
            w.same_picture(0, 1, "DP-1", true),
            "an override for another screen changes nothing here"
        );
        assert!(!w.same_picture(0, 1, "HDMI-A-1", true));
        assert_eq!(w.key(0, "DP-1", true), "img:/night.png|mode:cover");
        assert_eq!(w.key(0, "DP-1", false), "img:/day.png|mode:cover");
        // An explicit wallpaper theme wins over the desktop's.
        let fixed = parse_ws_wallpapers(&serde_json::json!({ "wallpaper": {
            "theme": "light", "default": { "light": "/day.png", "dark": "/night.png" } } }));
        assert_eq!(fixed.key(0, "DP-1", true), "img:/day.png|mode:cover");
        // A new scaling mode is a new picture: the copies are taken again.
        let tiled = parse_ws_wallpapers(&serde_json::json!({ "wallpaper": {
            "theme": "light", "mode": "tiled", "default": { "light": "/day.png", "dark": "/night.png" } } }));
        assert_eq!(tiled.key(0, "DP-1", true), "img:/day.png|mode:tile");
        // No image configured: the folder source.
        let folder = parse_ws_wallpapers(
            &serde_json::json!({ "wallpaper": { "folder": { "dark": "/walls" } } }),
        );
        assert!(folder
            .key(0, "DP-1", true)
            .starts_with("folder:dark:/walls"));
    }

    #[test]
    fn corner_discs_point_into_the_card() {
        assert_eq!(Corner::TopLeft.disc_centre(), (1.0, 1.0));
        assert_eq!(Corner::BottomRight.disc_centre(), (0.0, 0.0));
        assert_eq!(Corner::TopRight.disc_centre(), (0.0, 1.0));
        assert_eq!(Corner::BottomLeft.disc_centre(), (1.0, 0.0));
    }

    /// Sparse slot numbers cost one entry each, not a list up to the number.
    #[test]
    fn sparse_slots_stay_small() {
        let mut s = BackdropState::default();
        let dp1: OutKey = ("DP-1".into(), ContextId::default());
        s.slot(&dp1, SNAPSHOT_SLOT_BASE + 3, 1);
        s.slot(&dp1, 0, 1);
        assert_eq!(s.slots[&dp1].len(), 2);
    }

    /// Blurring the backdrop and copying a wallpaper over and over leaves the
    /// process size where it was: every round's textures are freed. Run on the
    /// GPU's render node; llvmpipe keeps textures in process memory, where a
    /// leak shows the most.
    #[test]
    fn the_gl_reblur_and_copies_do_not_grow() {
        let _rss = crate::RSS_TEST_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        use smithay::backend::renderer::element::solid::SolidColorRenderElement;
        let Some(mut renderer) = headless_renderer() else {
            eprintln!("no GPU render node; skipping the GL churn test");
            return;
        };
        let rss_kib = || {
            std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|s| {
                    s.lines()
                        .find(|l| l.starts_with("VmRSS:"))
                        .map(str::to_string)
                })
                .and_then(|l| {
                    l.split_whitespace()
                        .nth(1)
                        .and_then(|v| v.parse::<i64>().ok())
                })
                .unwrap_or(0)
        };
        let scene = [SolidColorRenderElement::new(
            Id::new(),
            r(0, 0, 1024, 768),
            CommitCounter::default(),
            [0.3, 0.5, 0.7, 1.0],
            Kind::Unspecified,
        )];
        let mut kept = None;
        let mut round = |renderer: &mut GlesRenderer, strength: u8| {
            let (tex, _, _, _) =
                crate::blur::blur_once(renderer, &scene, 1.0, (1024, 768), strength)
                    .expect("blurs");
            let copy = render_snapshot(renderer, &scene, (1024, 768), 1.0).expect("copies");
            // What the cache does: the new picture replaces the old one.
            kept = Some((tex, copy));
            // A frame's end, where smithay deletes dropped textures.
            let _ = renderer.cleanup_texture_cache();
        };
        for i in 0..50 {
            round(&mut renderer, 1 + (i % 10) as u8);
        }
        let before = rss_kib();
        for i in 0..200 {
            round(&mut renderer, 1 + (i % 10) as u8);
        }
        let grown = rss_kib() - before;
        eprintln!("GL churn: {grown} KiB after 200 rounds");
        assert!(kept.is_some());
        assert!(
            grown < 16 * 1024,
            "200 re-blurs grew the process by {grown} KiB"
        );
    }

    /// A retry seconds away survives any number of short wake-ups for other
    /// screens and purposes, and asking for the same frame every render keeps
    /// one entry.
    #[test]
    fn a_retry_survives_many_short_wakes() {
        let t0 = Instant::now();
        let mut w = Wakeups::default();
        w.want("DP-1", Wake::Retry, t0 + Duration::from_secs(5), t0);
        for i in 0..500u64 {
            let now = t0 + Duration::from_millis(i);
            // Every render asks for the same copy deadline again.
            w.want("DP-1", Wake::Copy, t0 + Duration::from_millis(400), now);
            w.want(
                &format!("OUT-{}", i % 3),
                Wake::Reblur,
                now + Duration::from_millis(20),
                now,
            );
        }
        assert!(
            w.len() <= 5,
            "one deadline per screen and purpose: {}",
            w.len()
        );
        let first = w.next(t0).expect("a short wake-up is pending");
        assert!(
            first < t0 + Duration::from_secs(1),
            "the earliest comes first"
        );
        // Past the short ones, the retry is still there.
        assert_eq!(
            w.next(t0 + Duration::from_secs(1)),
            Some(t0 + Duration::from_secs(5))
        );
        assert_eq!(w.len(), 1);
        assert_eq!(w.next(t0 + Duration::from_secs(6)), None);
        assert!(w.is_empty());
    }

    /// Cache rule: every context still drawing an output stays (three mirrors
    /// on three GPUs keep theirs); one idle past CONTEXT_IDLE goes, unless it is
    /// the output's most recently seen one.
    #[test]
    fn live_contexts_stay_idle_ones_go() {
        let now = Instant::now() + Duration::from_secs(600);
        let ctx: Vec<ContextId<GlesTexture>> = (0..4).map(|_| ContextId::default()).collect();
        let key = |o: &str, i: usize| -> OutKey { (o.to_string(), ctx[i].clone()) };
        let mut seen = HashMap::new();
        seen.insert(key("DP-1/1", 0), now);
        seen.insert(key("DP-1/1", 1), now - Duration::from_secs(1));
        seen.insert(key("DP-1/1", 2), now - Duration::from_secs(2));
        seen.insert(key("DP-1/1", 3), now - Duration::from_secs(60));
        // A screen whose only context has been idle for long (the overview was
        // closed): its newest stays, the next overview reuses it.
        seen.insert(key("HDMI-A-1/2", 0), now - Duration::from_secs(500));
        let kept = retained_keys(&seen, now);
        assert!(
            kept.contains(&key("DP-1/1", 0))
                && kept.contains(&key("DP-1/1", 1))
                && kept.contains(&key("DP-1/1", 2))
        );
        assert!(
            !kept.contains(&key("DP-1/1", 3)),
            "the context that stopped drawing goes"
        );
        assert!(
            kept.contains(&key("HDMI-A-1/2", 0)),
            "an output's newest context is never retired"
        );
        // The next idle deadline is the oldest non-newest context's.
        assert_eq!(
            next_idle(&seen),
            Some(now - Duration::from_secs(60) + CONTEXT_IDLE)
        );
    }

    /// Cache rule: renderers churning faster than CONTEXT_IDLE still leave at
    /// most MAX_CONTEXTS_PER_OUTPUT contexts per output, the most recent.
    #[test]
    fn contexts_are_capped_per_output() {
        let now = Instant::now() + Duration::from_secs(600);
        let mut seen = HashMap::new();
        let mut keys = Vec::new();
        for i in 0..20u64 {
            let k: OutKey = ("DP-1/1".into(), ContextId::default());
            seen.insert(k.clone(), now - Duration::from_millis(i * 100));
            keys.push(k);
        }
        let kept = retained_keys(&seen, now);
        assert_eq!(kept.len(), MAX_CONTEXTS_PER_OUTPUT);
        for k in &keys[..MAX_CONTEXTS_PER_OUTPUT] {
            assert!(kept.contains(k), "the most recently seen stay");
        }
        assert!(!kept.contains(&keys[MAX_CONTEXTS_PER_OUTPUT]));
    }

    /// Cache rule: a sweep drops every entry of an output that is gone and of a
    /// retired context, in every cache that holds no texture (slots, watches,
    /// wake-ups) the same way as in the texture caches.
    #[test]
    fn a_sweep_applies_to_every_cache() {
        let now = Instant::now() + Duration::from_secs(600);
        let (a, b) = (ContextId::default(), ContextId::default());
        let mut st = BackdropState::default();
        let live_key: OutKey = ("DP-1/1".into(), a.clone());
        let retired: OutKey = ("DP-1/1".into(), b.clone());
        let gone: OutKey = ("DP-2/3".into(), a.clone());
        st.touch(&live_key, now);
        st.touch(&retired, now - Duration::from_secs(90));
        st.touch(&gone, now);
        for k in [&live_key, &retired, &gone] {
            st.slot(k, 1, 1);
        }
        st.wakeups
            .want("DP-2/3", Wake::Copy, now + Duration::from_secs(1), now);
        st.wakeups
            .want(ALL_OUTPUTS, Wake::Idle, now + Duration::from_secs(1), now);
        st.redrew.push("DP-2/3".into());
        let next = st.sweep(&["DP-1/1".to_string()], now);
        assert!(st.slots.contains_key(&live_key));
        assert!(
            !st.slots.contains_key(&retired),
            "a retired context's slots go"
        );
        assert!(!st.slots.contains_key(&gone), "a gone output's slots go");
        assert_eq!(st.seen.len(), 1);
        assert!(st.wakeups.due.keys().all(|(o, _)| o != "DP-2/3"));
        assert!(st
            .wakeups
            .due
            .contains_key(&(ALL_OUTPUTS.to_string(), Wake::Idle)));
        assert!(st.redrew.is_empty());
        assert_eq!(next, None, "one context left: nothing to go idle");
    }

    /// Cache rule: copies are capped per output and context, so two mirrors of
    /// one output each keep a full set.
    #[test]
    fn copies_are_capped_per_context() {
        struct T(Instant);
        impl HasUsed for T {
            fn used(&self) -> Instant {
                self.0
            }
        }
        let t0 = Instant::now();
        let (a, b) = (ContextId::default(), ContextId::default());
        let ka: OutKey = ("DP-1/1".into(), a);
        let kb: OutKey = ("DP-1/1".into(), b);
        let mut snaps: HashMap<(OutKey, String, bool), T> = HashMap::new();
        for i in 0..20u64 {
            snaps.insert(
                (ka.clone(), format!("ws:{i}"), true),
                T(t0 + Duration::from_secs(i)),
            );
            snaps.insert(
                (kb.clone(), format!("ws:{i}"), true),
                T(t0 + Duration::from_secs(i)),
            );
        }
        cap_copies(&mut snaps, &ka, 16);
        cap_copies(&mut snaps, &kb, 16);
        assert_eq!(snaps.keys().filter(|(k, _, _)| *k == ka).count(), 16);
        assert_eq!(
            snaps.keys().filter(|(k, _, _)| *k == kb).count(),
            16,
            "the other context keeps its own set"
        );
        assert!(
            !snaps.contains_key(&(ka.clone(), "ws:0".into(), true)),
            "the least recently shown went"
        );
        assert!(snaps.contains_key(&(ka, "ws:19".into(), true)));
    }

    /// Cache rule: two screens with different wallpapers keep each other's
    /// copies; each screen's frame judges only its own.
    #[test]
    fn screens_keep_each_others_copies() {
        let (a, b) = (ContextId::default(), ContextId::default());
        let left: OutKey = ("DP-1/1".into(), a);
        let right: OutKey = ("HDMI-A-1/2".into(), b);
        let mut snaps: HashMap<(OutKey, String, bool), u8> = HashMap::new();
        snaps.insert((left.clone(), "ws:/left.png".into(), true), 0);
        snaps.insert((right.clone(), "ws:/right.png".into(), true), 0);
        let never = |_: &OutKey, _: &u8| false;
        for _ in 0..10 {
            // Each screen's frame, with its own keys.
            assert!(!purge_copies(
                &mut snaps,
                "DP-1/1",
                &["ws:/left.png".into()],
                true,
                never
            ));
            assert!(!purge_copies(
                &mut snaps,
                "HDMI-A-1/2",
                &["ws:/right.png".into()],
                true,
                never
            ));
        }
        assert_eq!(snaps.len(), 2, "both screens keep their copies");
        // A picture no workspace shows on that screen any more goes, there only.
        assert!(purge_copies(
            &mut snaps,
            "DP-1/1",
            &["ws:/other.png".into()],
            true,
            never
        ));
        assert_eq!(snaps.len(), 1);
        assert!(snaps.contains_key(&(right, "ws:/right.png".into(), true)));
    }

    /// Cache rule: a copy is keyed by what the workspace shows, so a change of
    /// the global wallpaper makes the copies of workspaces without an override
    /// stale (their key is no one's any more).
    #[test]
    fn picture_keys_follow_the_global_wallpaper() {
        let one = parse_ws_wallpapers(&serde_json::json!({ "wallpaper": {
            "default": "/a.png", "workspaces": { "1": { "default": "/b.png" } } } }));
        let two = parse_ws_wallpapers(&serde_json::json!({ "wallpaper": {
            "default": "/c.png", "workspaces": { "1": { "default": "/b.png" } } } }));
        assert_ne!(
            one.key(0, "DP-1", true),
            two.key(0, "DP-1", true),
            "a new global wallpaper is a new picture"
        );
        assert_eq!(
            one.key(1, "DP-1", true),
            two.key(1, "DP-1", true),
            "an override that stayed is the same picture"
        );
        assert!(one.same_picture(0, 2, "DP-1", true) && !one.same_picture(0, 1, "DP-1", true));
    }

    #[test]
    fn slots_keep_their_id_and_bump_only_on_change() {
        let mut s = BackdropState::default();
        let ctx = ContextId::default();
        let dp1: OutKey = ("DP-1".into(), ctx.clone());
        let (a, c1) = s.slot(&dp1, 3, 7);
        let (b, c2) = s.slot(&dp1, 3, 7);
        assert_eq!(a, b);
        assert_eq!(c1, c2, "same signature, same commit");
        let (b2, c3) = s.slot(&dp1, 3, 8);
        assert_eq!(a, b2);
        assert_ne!(c2, c3, "a new signature is new damage");
        let (other, _) = s.slot(&("HDMI-A-1".into(), ctx), 3, 7);
        assert_ne!(a, other, "each screen has its own elements");
        // A mirror drawing DP-1 with another context gets elements of its own,
        // and drawing it leaves DP-1's alone.
        let (mirror, _) = s.slot(&("DP-1".into(), ContextId::default()), 3, 9);
        assert_ne!(a, mirror);
        let (again, c4) = s.slot(&dp1, 3, 8);
        assert_eq!(again, a);
        assert_eq!(c4, c3, "the mirror's frame bumped no damage here");
    }
}
