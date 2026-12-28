//! The perspective styles of the Alt+Tab switcher: the flip stack and the
//! flow row (`switcher.style` = `"flip"` or `"flow"`, see [`crate::switcher`]).
//!
//! Each window is a flat card placed in a small 3D scene and seen through a
//! pinhole camera. A card is a rectangle, so its picture on screen is the
//! image of the unit square under one 3x3 homography, which this module
//! builds straight from the card's position and turn.
//!
//! Smithay's GL renderer only draws affine quads, so a card is drawn as its
//! screen bounding box with a texture shader ([`CARD_FRAG`]) that maps every
//! pixel back through the inverse homography to the window's texture,
//! clears what falls outside the rounded card, and takes four samples per
//! pixel so a shrunken window does not shimmer while it moves. That is one
//! draw per surface, which for nearly every window is one draw per window;
//! a window with subsurfaces gets one draw per subsurface, each mapped
//! through the same card. The surface textures are the ones the scene
//! already imported, so the switcher allocates no textures of its own.
//!
//! The view position is a real number of items: whole numbers are rest
//! positions and a step glides between them (`scene::MOVE_MS`, eased). The
//! damage tracker gets the same element ids every frame while nothing
//! moves, so a still switcher repaints a card only when its window commits.

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::surface::{
    render_elements_from_surface_tree, WaylandSurfaceRenderElement, WaylandSurfaceTexture,
};
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement, UnderlyingStorage};
use smithay::backend::renderer::gles::{
    GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
    UniformType, UniformValue,
};
use smithay::backend::renderer::utils::{CommitCounter, DamageSet, OpaqueRegions};
use smithay::backend::renderer::Texture;
use smithay::utils::{
    Buffer as BufferCoords, Logical, Physical, Point, Rectangle, Scale, Size, Transform,
};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

use crate::iconload::{IconKey, IconLookup, Requested};
use crate::layout::WinId;
use crate::overlay::OverlayElement;
use crate::state::WorkspaceCore;
use crate::switcher::{format_caption, icon_lookup_name, SwitcherStyle};

/// Most window cards drawn at once; the rest are counted under the caption.
pub const MAX_CARDS: usize = 10;

/// Surface elements one card may draw. A client could commit a huge subsurface
/// tree on a window the switcher shows; past this many surfaces its card shows
/// the app icon instead, so one client cannot make every frame expensive.
const MAX_CARD_SURFACES: usize = 64;
/// Card areas one card may fill across all its surfaces. The front surface
/// fills one; the rest share the remainder, so ten cards of stacked
/// full-window subsurfaces cost at most forty card areas of shading.
const MAX_CARD_FILL: i64 = 4;

/// Camera focal length as a share of the output width. A card at this depth
/// is drawn at its world size; smaller values bend the perspective harder.
const FOCAL: f64 = 1.2;
/// Corner radius of a card in world pixels (on screen at the front depth).
const CARD_RADIUS: f64 = 14.0;

// Flip stack: the box the front card fits in (share of the output), where it
// sits, and how far each further slot moves right, up and back.
const FLIP_BOX: (f64, f64) = (0.50, 0.50);
const FLIP_FRONT: (f64, f64) = (-0.10, -0.02);
const FLIP_STEP: (f64, f64, f64) = (0.062, -0.040, 0.115);
/// The turn of every card in the stack, radians; its right edge recedes.
const FLIP_YAW: f64 = 0.40;
/// How far a card leaving the front moves left, down and towards the viewer
/// before it reappears at the back.
const FLIP_EXIT: (f64, f64, f64) = (-0.26, 0.10, -0.28);

// Flow row: the selected card's box, its height on screen, the spacing of the
// side cards and how they turn and recede.
const FLOW_BOX: (f64, f64) = (0.36, 0.48);
const FLOW_Y: f64 = -0.05;
/// World x of the first side card's centre, share of the output width.
const FLOW_SIDE_X: f64 = 0.40;
/// Extra world x per further side card.
const FLOW_STEP_X: f64 = 0.055;
/// Depth of the first side card and of each further one, share of the focal length.
const FLOW_SIDE_Z: f64 = 0.35;
const FLOW_STEP_Z: f64 = 0.12;
const FLOW_YAW: f64 = 1.0;

/// Caption panel under the cards, in logical pixels.
const CAP_W: i32 = 520;
const CAP_ICON: i32 = 40;
const CAP_PAD: i32 = 14;
const CAP_GAP: i32 = 8;
const CAP_TITLE_H: i32 = 24;
const CAP_MORE_H: i32 = 18;
const CAP_RADIUS: f32 = 18.0;
const TITLE_FONT: f32 = 14.0;
const MORE_FONT: f32 = 12.0;

/// Row-major 3x3 matrix.
pub type Mat3 = [[f64; 3]; 3];

/// One window card in the scene. World x and y are logical pixels from the
/// output centre (y down), z is the distance from the eye.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Card {
    /// The item this card shows, an index into the switcher's list.
    pub index: usize,
    pub center: [f64; 3],
    /// World width and height.
    pub size: (f64, f64),
    /// Turn about the vertical axis, radians; positive pushes the right edge back.
    pub yaw: f64,
    pub alpha: f64,
    /// Brightness factor, 1 for the selected card.
    pub dim: f64,
}

/// A pinhole camera at the origin looking down +z at an output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub focal: f64,
    /// The output centre in global logical coordinates.
    pub center: (f64, f64),
}

impl Camera {
    pub fn for_output(geo: Rectangle<i32, Logical>) -> Self {
        Self {
            focal: FOCAL * geo.size.w.max(1) as f64,
            center: (
                geo.loc.x as f64 + geo.size.w as f64 / 2.0,
                geo.loc.y as f64 + geo.size.h as f64 / 2.0,
            ),
        }
    }
}

/// The homography taking card coordinates (`u`, `v` in `[0, 1]`, origin top
/// left) to global logical screen coordinates.
pub fn card_homography(card: &Card, cam: &Camera) -> Mat3 {
    let (s, c) = card.yaw.sin_cos();
    let u = [c * card.size.0, 0.0, s * card.size.0];
    let v = [0.0, card.size.1, 0.0];
    let o = [
        card.center[0] - 0.5 * u[0],
        card.center[1] - 0.5 * v[1],
        card.center[2] - 0.5 * u[2],
    ];
    // Project through K = [[f, 0, cx], [0, f, cy], [0, 0, 1]]: a point
    // o + a u + b v lands at K (o + a u + b v), which is linear in (a, b, 1).
    let k = |p: [f64; 3]| {
        [
            cam.focal * p[0] + cam.center.0 * p[2],
            cam.focal * p[1] + cam.center.1 * p[2],
            p[2],
        ]
    };
    let (ku, kv, ko) = (k(u), k(v), k(o));
    [
        [ku[0], kv[0], ko[0]],
        [ku[1], kv[1], ko[1]],
        [ku[2], kv[2], ko[2]],
    ]
}

/// `m` applied to the point (`x`, `y`), or `None` behind the eye.
pub fn apply(m: &Mat3, x: f64, y: f64) -> Option<(f64, f64)> {
    let w = m[2][0] * x + m[2][1] * y + m[2][2];
    if w <= 1e-9 || !w.is_finite() {
        return None;
    }
    Some((
        (m[0][0] * x + m[0][1] * y + m[0][2]) / w,
        (m[1][0] * x + m[1][1] * y + m[1][2]) / w,
    ))
}

/// The card's corners on screen, clockwise from the top left, or `None` when
/// a corner is behind the eye.
pub fn card_corners(m: &Mat3) -> Option<[(f64, f64); 4]> {
    Some([
        apply(m, 0.0, 0.0)?,
        apply(m, 1.0, 0.0)?,
        apply(m, 1.0, 1.0)?,
        apply(m, 0.0, 1.0)?,
    ])
}

pub fn mul(a: &Mat3, b: &Mat3) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for (r, row) in out.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            *cell = (0..3).map(|k| a[r][k] * b[k][c]).sum();
        }
    }
    out
}

/// The inverse of `m`, or `None` when it is singular.
pub fn invert(m: &Mat3) -> Option<Mat3> {
    let [[a, b, c], [d, e, f], [g, h, i]] = *m;
    let co = [
        [e * i - f * h, c * h - b * i, b * f - c * e],
        [f * g - d * i, a * i - c * g, c * d - a * f],
        [d * h - e * g, b * g - a * h, a * e - b * d],
    ];
    let det = a * co[0][0] + b * co[1][0] + c * co[2][0];
    if det.abs() < 1e-12 || !det.is_finite() {
        return None;
    }
    let mut out = co;
    for row in out.iter_mut() {
        for cell in row.iter_mut() {
            *cell /= det;
        }
    }
    Some(out)
}

/// Whether `p` lies inside the convex quad `q` (either winding).
pub fn quad_contains(q: &[(f64, f64); 4], p: (f64, f64)) -> bool {
    let mut sign = 0.0f64;
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        let cross = (b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0);
        if cross.abs() < 1e-9 {
            continue;
        }
        if sign == 0.0 {
            sign = cross.signum();
        } else if cross.signum() != sign {
            return false;
        }
    }
    // A quad with no area (a card scaled to a point) contains nothing.
    sign != 0.0
}

/// Fit a window of `win` size into `bx`, keeping its aspect.
fn fit(win: (f64, f64), bx: (f64, f64)) -> (f64, f64) {
    let (w, h) = (win.0.max(1.0), win.1.max(1.0));
    let s = (bx.0 / w).min(bx.1 / h);
    (w * s, h * s)
}

/// Keep at most [`MAX_CARDS`] cards, dropping the faintest (only a card
/// fading in or out mid-step can be over), then sort them front first.
fn finish(mut cards: Vec<Card>) -> Vec<Card> {
    if cards.len() > MAX_CARDS {
        cards.sort_by(|a, b| b.alpha.total_cmp(&a.alpha));
        cards.truncate(MAX_CARDS);
    }
    cards.sort_by(|a, b| a.center[2].total_cmp(&b.center[2]));
    cards
}

/// The flip stack for `n` items with the view at `view`, on an output of
/// logical size `out`. `size_of(i)` is item `i`'s window size. Front first.
///
/// Slot 0 is the selected window, in front; each later item in list order
/// sits one slot further back and up to the right. A step forward moves every
/// card one slot closer; the front card leaves towards the viewer, fading,
/// and fades in again at the back.
pub fn flip_cards(
    n: usize,
    view: f64,
    out: (f64, f64),
    size_of: impl Fn(usize) -> (f64, f64),
) -> Vec<Card> {
    if n == 0 {
        return Vec::new();
    }
    let (w, h) = out;
    let focal = FOCAL * w;
    let nf = n as f64;
    let cap = n.min(MAX_CARDS) as f64;
    let mut cards = Vec::new();
    for index in 0..n {
        let s = (index as f64 - view).rem_euclid(nf);
        // Between the last slot and a full turn, the card is on its way from
        // the front to the back: the first half leaves the front, the second
        // half arrives at the back.
        let (pos, mut alpha) = if n > 1 && s > nf - 1.0 {
            let wrap = s - (nf - 1.0);
            if wrap > 0.5 {
                let e = (1.0 - wrap) * 2.0;
                (-e, 1.0 - e)
            } else {
                (nf - 1.0 + 2.0 * wrap, 1.0 - 2.0 * wrap)
            }
        } else {
            (s, 1.0)
        };
        alpha *= (cap - pos).clamp(0.0, 1.0);
        if alpha <= 1e-3 {
            continue;
        }
        let center = if pos >= 0.0 {
            [
                w * (FLIP_FRONT.0 + FLIP_STEP.0 * pos),
                h * (FLIP_FRONT.1 + FLIP_STEP.1 * pos),
                focal * (1.0 + FLIP_STEP.2 * pos),
            ]
        } else {
            let e = -pos;
            [
                w * (FLIP_FRONT.0 + FLIP_EXIT.0 * e),
                h * (FLIP_FRONT.1 + FLIP_EXIT.1 * e),
                focal * (1.0 + FLIP_EXIT.2 * e),
            ]
        };
        cards.push(Card {
            index,
            center,
            size: fit(size_of(index), (w * FLIP_BOX.0, h * FLIP_BOX.1)),
            yaw: FLIP_YAW,
            alpha: alpha.clamp(0.0, 1.0),
            dim: (1.0 - 0.07 * pos.max(0.0)).max(0.5),
        });
    }
    finish(cards)
}

/// The lowest offset of a row of `count` cards: rest offsets are the whole
/// numbers in `[low, low + count)`, with one more card right of the middle
/// than left of it when `count` is even.
fn flow_low(count: usize) -> f64 {
    -(((count.max(1) - 1) / 2) as f64) - 0.5
}

/// The flow row for `n` items with the view at `view`. Front first.
///
/// The selected window faces the viewer in the middle; the others sit to
/// either side in list order, turned away and smaller with distance. The
/// row wraps: a card leaving one end fades out there and fades in at the
/// other end.
pub fn flow_cards(
    n: usize,
    view: f64,
    out: (f64, f64),
    size_of: impl Fn(usize) -> (f64, f64),
) -> Vec<Card> {
    if n == 0 {
        return Vec::new();
    }
    let (w, h) = out;
    let focal = FOCAL * w;
    let nf = n as f64;
    let shown = n.min(MAX_CARDS);
    let low_n = flow_low(n);
    let low = flow_low(shown);
    let high = low + shown as f64;
    let mut cards = Vec::new();
    for index in 0..n {
        let o = (index as f64 - view - low_n).rem_euclid(nf) + low_n;
        let alpha = ((o - low).min(high - o) * 2.0).clamp(0.0, 1.0);
        if alpha <= 1e-3 {
            continue;
        }
        let a = o.clamp(-1.0, 1.0);
        let far = (o.abs() - 1.0).max(0.0);
        let x = if o.abs() <= 1.0 {
            o * FLOW_SIDE_X
        } else {
            o.signum() * (FLOW_SIDE_X + far * FLOW_STEP_X)
        };
        cards.push(Card {
            index,
            center: [
                w * x,
                h * FLOW_Y,
                focal * (1.0 + FLOW_SIDE_Z * a.abs() + FLOW_STEP_Z * far),
            ],
            size: fit(size_of(index), (w * FLOW_BOX.0, h * FLOW_BOX.1)),
            yaw: -a * FLOW_YAW,
            alpha,
            dim: (1.0 - 0.10 * o.abs()).max(0.55),
        });
    }
    finish(cards)
}

// ---------------------------------------------------------------------------
// The card shader

/// Draws one surface of a card. `v_coords` arrive as the position inside the
/// drawn bounding box, 0 to 1 (see [`CardElement::draw`]).
const CARD_FRAG: &str = r#"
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

// inv maps a box position to homogeneous card coordinates (0 to 1 across the
// window). surf is this surface's rectangle in card coordinates, texm maps
// surface coordinates to texture coordinates (crop, buffer transform, y
// flip). card is the card size and radius the corner radius, both in card
// pixels. px is one output pixel in box units. dim darkens the picture, and
// edge (premultiplied) is the thin outline that sets the card off the dimmed
// desktop.
uniform mat3 inv;
uniform mat3 texm;
uniform vec4 surf;
uniform vec2 card;
uniform float radius;
uniform vec2 px;
uniform float dim;
uniform vec4 edge;

#if defined(DEBUG_FLAGS)
uniform float tint;
#endif

vec2 to_card(vec2 q) {
    vec3 h = inv * vec3(q, 1.0);
    return h.xy / h.z;
}

vec4 sample_at(vec2 uv) {
    vec2 s = (uv - surf.xy) / surf.zw;
    vec4 c = texture2D(tex, (texm * vec3(s, 1.0)).xy);
#if defined(NO_ALPHA)
    c = vec4(c.rgb, 1.0);
#endif
    vec2 inside = step(vec2(0.0), s) * step(s, vec2(1.0));
    return c * inside.x * inside.y;
}

void main() {
    vec3 h = inv * vec3(v_coords, 1.0);
    if (h.z <= 0.0)
        discard;
    vec2 uv = h.xy / h.z;
    // One output pixel's step in card coordinates, for the edge softening
    // and the four samples.
    vec2 dx = to_card(v_coords + vec2(px.x, 0.0)) - uv;
    vec2 dy = to_card(v_coords + vec2(0.0, px.y)) - uv;

    vec2 half_size = 0.5 * card;
    float r = min(radius, min(half_size.x, half_size.y));
    vec2 q = abs(uv * card - half_size) - (half_size - vec2(r));
    float d = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
    float soft = max(length(dx * card), length(dy * card));
    float keep = 1.0 - smoothstep(-0.5 * soft, 0.5 * soft, d);
    if (keep <= 0.0)
        discard;

    vec4 color = 0.25 * (sample_at(uv + 0.25 * (dx + dy)) + sample_at(uv + 0.25 * (dx - dy))
        + sample_at(uv - 0.25 * (dx - dy)) + sample_at(uv - 0.25 * (dx + dy)));
    color.rgb *= dim;
    // The outer pixel and a half of the card.
    float ring = smoothstep(-2.0 * soft, -0.5 * soft, d);
    color = color * (1.0 - ring * edge.a) + edge * ring;
    color = color * alpha * keep;

#if defined(DEBUG_FLAGS)
    if (tint == 1.0)
        color = vec4(0.0, 0.2, 0.0, 0.2) + color * 0.8;
#endif

    gl_FragColor = color;
}
"#;

/// The compiled card shader, kept on the renderer's EGL context so it is built
/// once per GPU, on the first perspective switcher, and goes with the context.
struct CardProgram(Option<GlesTexProgram>);

fn card_program(renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
    if let Some(p) = renderer.egl_context().user_data().get::<CardProgram>() {
        return p.0.clone();
    }
    let compiled = renderer
        .compile_custom_texture_shader(
            CARD_FRAG,
            &[
                UniformName::new("inv", UniformType::Matrix3x3),
                UniformName::new("texm", UniformType::Matrix3x3),
                UniformName::new("surf", UniformType::_4f),
                UniformName::new("card", UniformType::_2f),
                UniformName::new("radius", UniformType::_1f),
                UniformName::new("px", UniformType::_2f),
                UniformName::new("dim", UniformType::_1f),
                UniformName::new("edge", UniformType::_4f),
            ],
        )
        .map_err(|e| tracing::warn!(error = ?e, "switcher: the card shader failed to compile; Alt+Tab uses the icon row"))
        .ok();
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| CardProgram(compiled.clone()));
    compiled
}

/// Mark the card shader as failed on `renderer`'s context, as on a GPU that
/// cannot compile it.
#[cfg(test)]
pub(crate) fn fail_card_program(renderer: &mut GlesRenderer) {
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| CardProgram(None));
}

/// Texture coordinates for surface coordinates (`s`, `t` in `[0, 1]` over the
/// surface), as Smithay's own texture matrix maps a drawn rectangle: the
/// source crop, the buffer transform and a y-inverted texture.
fn surface_tex_matrix(
    src: Rectangle<f64, BufferCoords>,
    tex: Size<i32, BufferCoords>,
    transform: Transform,
    y_inverted: bool,
) -> cgmath::Matrix3<f32> {
    use cgmath::{Matrix3, Vector2};
    let d = transform.transform_size(src.size);
    let (dw, dh) = (d.w as f32, d.h as f32);
    let mut m = Matrix3::from_nonuniform_scale(dw, dh);
    m = transform.matrix() * m;
    let shift = match transform {
        Transform::Normal | Transform::Flipped90 => (0.0, 0.0),
        Transform::_90 => (0.0, dw),
        Transform::_180 => (dw, dh),
        Transform::_270 => (dh, 0.0),
        Transform::Flipped => (dw, 0.0),
        Transform::Flipped180 => (0.0, dh),
        Transform::Flipped270 => (dh, dw),
    };
    m = Matrix3::from_translation(Vector2::new(shift.0, shift.1)) * m;
    m = Matrix3::from_translation(Vector2::new(src.loc.x as f32, src.loc.y as f32)) * m;
    m = Matrix3::from_nonuniform_scale(1.0 / tex.w.max(1) as f32, 1.0 / tex.h.max(1) as f32) * m;
    if y_inverted {
        // Columns: (1, 0, 0), (0, -1, 0), (0, 1, 1), so y becomes 1 - y.
        m = Matrix3::new(1.0, 0.0, 0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 1.0) * m;
    }
    m
}

/// Row-major [`Mat3`] as the column-major array GL takes.
fn gl_columns(m: &Mat3) -> [f32; 9] {
    [
        m[0][0] as f32,
        m[1][0] as f32,
        m[2][0] as f32,
        m[0][1] as f32,
        m[1][1] as f32,
        m[2][1] as f32,
        m[0][2] as f32,
        m[1][2] as f32,
        m[2][2] as f32,
    ]
}

/// Everything one card element draws from: the surface's commit and the
/// shader inputs. The surface's commit counter moves only with a new buffer,
/// so a subsurface that moves or changes its viewport keeps it; comparing the
/// inputs catches that.
type CardInputs = (
    CommitCounter,
    Rectangle<f64, BufferCoords>,
    [f32; 9],
    [f32; 9],
    [f32; 4],
    (f32, f32),
    (f32, f32, f32),
    [f32; 4],
);

/// A still card element's id and damage revision, kept across frames. The
/// revision moves when any of its inputs change, so the damage tracker
/// repaints the card then and only then.
#[derive(Clone, Debug)]
pub(crate) struct CardSlot {
    pub(crate) id: Id,
    inputs: Option<CardInputs>,
    rev: CommitCounter,
}

impl CardSlot {
    pub(crate) fn new() -> Self {
        CardSlot {
            id: Id::new(),
            inputs: None,
            rev: CommitCounter::default(),
        }
    }

    /// The revision for a frame drawn from `inputs`: the last one when they
    /// match the last frame's, a new one when they do not.
    fn revision(&mut self, inputs: CardInputs) -> CommitCounter {
        if self.inputs.as_ref() != Some(&inputs) {
            if self.inputs.is_some() {
                self.rev.increment();
            }
            self.inputs = Some(inputs);
        }
        self.rev
    }
}

/// One surface of a window card, drawn in perspective through [`CARD_FRAG`].
pub struct CardElement {
    id: Id,
    /// The surface's texture, shared with the scene (a reference, not a copy).
    tex: GlesTexture,
    src: Rectangle<f64, BufferCoords>,
    commit: CommitCounter,
    program: GlesTexProgram,
    /// The card's bounding box on screen, global physical pixels.
    bbox: Rectangle<i32, Physical>,
    /// Box position (0 to 1) to homogeneous card coordinates.
    inv: [f32; 9],
    /// Surface coordinates to texture coordinates.
    texm: [f32; 9],
    surf: [f32; 4],
    card: (f32, f32),
    radius: f32,
    alpha: f32,
    dim: f32,
    /// Outline colour, premultiplied.
    edge: [f32; 4],
}

impl Element for CardElement {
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
        self.bbox
    }

    fn damage_since(
        &self,
        _scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        // Surface damage does not map onto a card in a useful shape; a commit
        // repaints the card's whole box. Damage is element-relative.
        if commit == Some(self.current_commit()) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.bbox.size)])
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

impl RenderElement<GlesRenderer> for CardElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        _src: Rectangle<f64, BufferCoords>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        use cgmath::{Matrix3, Vector2};
        if dst.size.w <= 0 || dst.size.h <= 0 {
            return Ok(());
        }
        let (w, h) = (dst.size.w as f32, dst.size.h as f32);
        // The vertices are damage rectangles in pixels from the box corner;
        // this texture matrix turns them into box units for the shader.
        let matrix = Matrix3::from_translation(Vector2::new(dst.loc.x as f32, dst.loc.y as f32));
        let tex_matrix = Matrix3::from_nonuniform_scale(1.0 / w, 1.0 / h);
        let instances = damage.iter().flat_map(|rect| {
            let loc = rect.loc.constrain(Rectangle::from_size(dst.size));
            let size = rect
                .size
                .clamp((0, 0), (dst.size.to_point() - loc).to_size());
            [loc.x as f32, loc.y as f32, size.w as f32, size.h as f32]
        });
        let uniforms = [
            Uniform::new(
                "inv",
                UniformValue::Matrix3x3 {
                    matrices: vec![self.inv],
                    transpose: false,
                },
            ),
            Uniform::new(
                "texm",
                UniformValue::Matrix3x3 {
                    matrices: vec![self.texm],
                    transpose: false,
                },
            ),
            Uniform::new(
                "surf",
                (self.surf[0], self.surf[1], self.surf[2], self.surf[3]),
            ),
            Uniform::new("card", self.card),
            Uniform::new("radius", self.radius),
            Uniform::new("px", (1.0 / w, 1.0 / h)),
            Uniform::new("dim", self.dim),
            Uniform::new(
                "edge",
                (self.edge[0], self.edge[1], self.edge[2], self.edge[3]),
            ),
        ];
        frame.render_texture(
            &self.tex,
            tex_matrix,
            matrix,
            Some(instances),
            self.alpha,
            Some(&self.program),
            &uniforms,
        )
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// Box units (0 to 1 across `bbox`) to homogeneous card coordinates, for the
/// shader: the inverse homography after the box's own placement on screen.
/// `hom_phys` maps card coordinates to the same physical pixels as `bbox`.
fn box_inverse(hom_phys: &Mat3, bbox: Rectangle<i32, Physical>) -> Option<[f32; 9]> {
    let place = [
        [bbox.size.w as f64, 0.0, bbox.loc.x as f64],
        [0.0, bbox.size.h as f64, bbox.loc.y as f64],
        [0.0, 0.0, 1.0],
    ];
    invert(hom_phys).map(|i| gl_columns(&mul(&i, &place)))
}

/// The whole physical pixels covering a card whose corners are at `corners`
/// (global logical).
fn card_bbox(corners: &[(f64, f64); 4], oscale: f64) -> Rectangle<i32, Physical> {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(x, y) in corners {
        x0 = x0.min(x * oscale);
        y0 = y0.min(y * oscale);
        x1 = x1.max(x * oscale);
        y1 = y1.max(y * oscale);
    }
    let (x0, y0) = (x0.floor(), y0.floor());
    Rectangle::new(
        (x0 as i32, y0 as i32).into(),
        (
            ((x1.ceil() - x0) as i32).max(1),
            ((y1.ceil() - y0) as i32).max(1),
        )
            .into(),
    )
}

/// The physical pixels a surface covers on a card: `surf`, its rectangle in
/// card coordinates (0 to 1 across the window), cut to the card, projected
/// through `hom_phys` and cut to the card's box `bbox`. `None` when none of
/// it is on the card.
fn surface_box(
    hom_phys: &Mat3,
    surf: [f64; 4],
    bbox: Rectangle<i32, Physical>,
) -> Option<Rectangle<i32, Physical>> {
    let (u0, v0) = (surf[0].max(0.0), surf[1].max(0.0));
    let (u1, v1) = ((surf[0] + surf[2]).min(1.0), (surf[1] + surf[3]).min(1.0));
    if u0 >= u1 || v0 >= v1 {
        return None;
    }
    let corners = [
        apply(hom_phys, u0, v0)?,
        apply(hom_phys, u1, v0)?,
        apply(hom_phys, u1, v1)?,
        apply(hom_phys, u0, v1)?,
    ];
    card_bbox(&corners, 1.0).intersection(bbox)
}

/// Whether the surface tree under `surface` is small enough for a live card.
/// It counts from the top and stops one past the cap, so a huge tree costs no
/// more than the cap before the card falls back to its icon.
fn tree_fits_card(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
) -> bool {
    let mut surfaces = 0usize;
    smithay::wayland::compositor::with_surface_tree_downward(
        surface,
        (),
        |_, _, _| {
            surfaces += 1;
            if surfaces > MAX_CARD_SURFACES {
                smithay::wayland::compositor::TraversalAction::Break
            } else {
                smithay::wayland::compositor::TraversalAction::DoChildren(())
            }
        },
        |_, _, _| {},
        |_, _, _| true,
    );
    surfaces <= MAX_CARD_SURFACES
}

/// Answer the frame callbacks of the surfaces a live card draws: the toplevel
/// `surface` and its subsurfaces, not its popups, and none when the tree is
/// over the cap (the card shows the icon then).
pub(crate) fn send_card_frames(
    surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    time: std::time::Duration,
) {
    if !tree_fits_card(surface) {
        return;
    }
    let ms = time.as_millis() as u32;
    smithay::wayland::compositor::with_surface_tree_downward(
        surface,
        (),
        |_, _, _| smithay::wayland::compositor::TraversalAction::DoChildren(()),
        |_, states, _| {
            for callback in states
                .cached_state
                .get::<smithay::wayland::compositor::SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(ms);
            }
        },
        |_, _, _| true,
    );
}

/// The card elements of one window, front first, or empty when it has no
/// texture to show (the caller then draws its icon on a plain card).
#[allow(clippy::too_many_arguments)]
fn window_cards(
    renderer: &mut GlesRenderer,
    program: &GlesTexProgram,
    window: &smithay::desktop::Window,
    win_id: WinId,
    card: &Card,
    hom_phys: &Mat3,
    bbox: Rectangle<i32, Physical>,
    oscale: f64,
    moving: bool,
    edge: [f32; 4],
    ids: &mut HashMap<(WinId, Id), CardSlot>,
    used: &mut HashSet<(WinId, Id)>,
    out: &mut Vec<OverlayElement>,
) -> bool {
    let Some(surface) = window.toplevel().map(|t| t.wl_surface().clone()) else {
        return false;
    };
    let geo = window.geometry();
    let (gw, gh) = (
        geo.size.w.max(1) as f64 * oscale,
        geo.size.h.max(1) as f64 * oscale,
    );
    let loc =
        Point::<i32, Logical>::from((-geo.loc.x, -geo.loc.y)).to_physical_precise_round(oscale);
    if !tree_fits_card(&surface) {
        return false;
    }
    let elems: Vec<WaylandSurfaceRenderElement<GlesRenderer>> =
        render_elements_from_surface_tree(renderer, &surface, loc, oscale, 1.0, Kind::Unspecified);
    // Card pixels are window pixels: the corner radius scales with the card
    // so every card shows the same rounding in the scene.
    let radius = (CARD_RADIUS * geo.size.w.max(1) as f64 / card.size.0.max(1.0)) as f32;
    let mut drew = false;
    // Pixels this card has filled so far. Subsurfaces may all cover the whole
    // window, so the surface cap alone does not bound the fill work; past
    // MAX_CARD_FILL card areas the surfaces further back are left out.
    let area = |b: Rectangle<i32, Physical>| b.size.w.max(0) as i64 * b.size.h.max(0) as i64;
    let budget = area(bbox).saturating_mul(MAX_CARD_FILL);
    let mut filled = 0i64;
    for e in elems {
        let WaylandSurfaceTexture::Texture(tex) = e.texture() else {
            continue;
        };
        let r = e.geometry(Scale::from(oscale));
        if r.size.w <= 0 || r.size.h <= 0 {
            continue;
        }
        let surf = [
            r.loc.x as f64 / gw,
            r.loc.y as f64 / gh,
            r.size.w as f64 / gw,
            r.size.h as f64 / gh,
        ];
        // The front surface fills the whole card box and draws the outline
        // once, over everything; on every surface it would darken once per
        // surface. Each other surface fills only the pixels it covers, so a
        // window with many small subsurfaces costs its own area, not one
        // card's worth of samples per surface.
        let (ebox, edge) = if drew {
            let Some(b) = surface_box(hom_phys, surf, bbox) else {
                continue;
            };
            (b, [0.0; 4])
        } else {
            (bbox, edge)
        };
        if drew && filled.saturating_add(area(ebox)) > budget {
            continue;
        }
        let Some(inv) = box_inverse(hom_phys, ebox) else {
            continue;
        };
        filled = filled.saturating_add(area(ebox));
        let texm = surface_tex_matrix(e.src(), tex.size(), e.transform(), tex.is_y_inverted());
        let texm: [f32; 9] = *AsRef::<[f32; 9]>::as_ref(&texm);
        let inner_id = e.id().clone();
        let surf = surf.map(|v| v as f32);
        let card_size = (geo.size.w.max(1) as f32, geo.size.h.max(1) as f32);
        let (alpha, dim) = (card.alpha as f32, card.dim as f32);
        let (id, commit) = if moving {
            (Id::new(), e.current_commit())
        } else {
            let slot = ids
                .entry((win_id, inner_id.clone()))
                .or_insert_with(CardSlot::new);
            let inputs = (
                e.current_commit(),
                e.src(),
                inv,
                texm,
                surf,
                card_size,
                (radius, alpha, dim),
                edge,
            );
            (slot.id.clone(), slot.revision(inputs))
        };
        used.insert((win_id, inner_id));
        out.push(OverlayElement::Card(CardElement {
            id,
            tex: tex.clone(),
            src: e.src(),
            commit,
            program: program.clone(),
            bbox: ebox,
            inv,
            texm,
            surf,
            card: card_size,
            radius,
            alpha,
            dim,
            edge,
        }));
        drew = true;
    }
    drew
}

/// A memory element drawn at `rect` (global logical), scaled to fit it.
fn memory_at(
    renderer: &mut GlesRenderer,
    buf: &MemoryRenderBuffer,
    rect: Rectangle<i32, Logical>,
    scale: Scale<f64>,
    alpha: Option<f32>,
) -> Option<OverlayElement> {
    // Smithay takes a missing source as the destination size, which crops or
    // stretches the edge of a buffer drawn at another size. The source must be
    // the whole buffer, so read its logical size from an element at its own
    // size first (the texture import is cached, so this costs a lookup).
    let native = MemoryRenderBufferRenderElement::<GlesRenderer>::from_buffer(
        renderer,
        (0.0, 0.0),
        buf,
        None,
        None,
        None,
        Kind::Unspecified,
    )
    .ok()?
    .geometry(Scale::from(1.0))
    .size;
    let src = Rectangle::<f64, Logical>::from_size((native.w as f64, native.h as f64).into());
    MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        rect.loc.to_f64().to_physical(scale),
        buf,
        alpha,
        Some(src),
        Some(rect.size),
        Kind::Unspecified,
    )
    .ok()
    .map(|e| OverlayElement::Memory(e.into()))
}

/// Rasterize `text` into `slot` unless it already holds the same key.
#[allow(clippy::too_many_arguments)]
fn ensure_text(
    state_text: &mut crate::text::TextRenderer,
    slot: &mut Option<crate::switcher::TextSlot>,
    text: &str,
    w: i32,
    h: i32,
    font: f32,
    bscale: u8,
    dark: bool,
) {
    let key = (text.to_owned(), w, bscale, dark);
    if slot.as_ref().is_some_and(|(k, _)| *k == key) {
        return;
    }
    let b = bscale as i32;
    let (tw, th) = ((w * b).max(1), (h * b).max(1));
    let rgb = if dark {
        [240u8, 242, 247]
    } else {
        [24u8, 26, 32]
    };
    let rgba = state_text.rasterize(text, tw, th, font * bscale as f32, rgb, true);
    let buf = MemoryRenderBuffer::from_slice(
        &rgba,
        Fourcc::Abgr8888,
        (tw, th),
        b,
        Transform::Normal,
        None,
    );
    *slot = Some((key, buf));
}

/// Build front-to-back elements for an open flip or flow switcher on the
/// output at `geo`. `None` when the card shader is unavailable, so the caller
/// draws the icon row instead. Only a `record` pass (the target output's live
/// pass) stores the drawn cards, their still ids and the owed rest frame; see
/// [`crate::switcher::switcher_elements`].
pub fn perspective_elements(
    state: &mut WorkspaceCore,
    renderer: &mut GlesRenderer,
    oscale: f64,
    geo: Rectangle<i32, Logical>,
    style: SwitcherStyle,
    record: bool,
) -> Option<Vec<OverlayElement>> {
    let program = card_program(renderer)?;
    let now = Instant::now();
    let (view, moving, ids): (f64, bool, Vec<WinId>) = {
        let active = state.switcher.active.as_ref()?;
        (
            active.view_at(now),
            active.moving(now),
            active.items.iter().map(|i| i.id).collect(),
        )
    };
    let n = ids.len();
    let out_size = (geo.size.w.max(1) as f64, geo.size.h.max(1) as f64);
    let size_of = |i: usize| {
        ids.get(i)
            .and_then(|id| state.switcher_window(*id))
            .map(|w| {
                let g = w.geometry().size;
                (g.w.max(1) as f64, g.h.max(1) as f64)
            })
            .unwrap_or((16.0, 10.0))
    };
    let cards = match style {
        SwitcherStyle::Flow => flow_cards(n, view, out_size, size_of),
        _ => flip_cards(n, view, out_size, size_of),
    };
    let cam = Camera::for_output(geo);
    let scale = Scale::from(oscale);
    let dark = state.overview.dark;
    let bscale = IconKey::buffer_scale(oscale);
    let to_phys = [[oscale, 0.0, 0.0], [0.0, oscale, 0.0], [0.0, 0.0, 1.0]];
    let edge = if dark {
        [0.26, 0.26, 0.26, 0.26]
    } else {
        [0.0, 0.0, 0.0, 0.20]
    };

    let mut card_elems = Vec::new();
    let mut quads = Vec::with_capacity(cards.len());
    let mut live = Vec::with_capacity(cards.len());
    let mut used = HashSet::new();
    // Another pass reuses the live pass's still ids on a copy, so its cards
    // stay still too without changing what the live pass keeps.
    let mut card_ids = if record {
        std::mem::take(&mut state.switcher.active.as_mut()?.cache.card_ids)
    } else {
        state.switcher.active.as_ref()?.cache.card_ids.clone()
    };
    let output_phys = geo.to_physical_precise_round(oscale);
    for card in &cards {
        let Some(&win_id) = ids.get(card.index) else {
            continue;
        };
        let hom = card_homography(card, &cam);
        let Some(corners) = card_corners(&hom) else {
            continue;
        };
        let hom_phys = mul(&to_phys, &hom);
        let bbox = card_bbox(&corners, oscale);
        if bbox.intersection(output_phys).is_none() {
            continue;
        }
        let window = state.switcher_window(win_id);
        let drew = window.as_ref().is_some_and(|w| {
            window_cards(
                renderer,
                &program,
                w,
                win_id,
                card,
                &hom_phys,
                bbox,
                oscale,
                moving,
                edge,
                &mut card_ids,
                &mut used,
                &mut card_elems,
            )
        });
        if drew {
            quads.push((corners, win_id));
            live.push(win_id);
        } else {
            // No picture (yet): the app icon on a plain card, upright, over
            // the card's box.
            let lb: Rectangle<i32, Logical> = bbox.to_f64().to_logical(oscale).to_i32_round();
            // This card is drawn upright over the box, so clicks go by the box.
            let (x0, y0) = (lb.loc.x as f64, lb.loc.y as f64);
            let (x1, y1) = (x0 + lb.size.w as f64, y0 + lb.size.h as f64);
            quads.push(([(x0, y0), (x1, y0), (x1, y1), (x0, y1)], win_id));
            let app = state
                .switcher
                .active
                .as_ref()
                .and_then(|a| a.items.get(card.index))
                .map(|i| i.app_id.clone())
                .unwrap_or_default();
            let icon_px = (lb.size.h.min(lb.size.w) * 2 / 5).clamp(16, 128);
            let key = IconKey::for_app_id(icon_lookup_name(&app), 64, oscale)
                .with_accent(crate::accent::name());
            // A known miss stays a plain card: asking again would redraw
            // every time the worker repeats the miss.
            match state.icons.lookup(&key) {
                IconLookup::Ready(buf) => {
                    let r = Rectangle::new(
                        (
                            lb.loc.x + (lb.size.w - icon_px) / 2,
                            lb.loc.y + (lb.size.h - icon_px) / 2,
                        )
                            .into(),
                        (icon_px, icon_px).into(),
                    );
                    if let Some(e) = memory_at(renderer, buf, r, scale, Some(card.alpha as f32)) {
                        card_elems.push(e);
                    }
                }
                IconLookup::Missing => {}
                IconLookup::Unknown => request_icon(state, key, now),
            }
            let active = state.switcher.active.as_mut()?;
            let pkey = (bscale, dark);
            if active
                .cache
                .card_bg
                .as_ref()
                .is_none_or(|(k, _)| *k != pkey)
            {
                let px = 96 * bscale as i32;
                let col = if dark {
                    [0.20, 0.20, 0.24, 0.96]
                } else {
                    [0.97, 0.97, 0.99, 0.96]
                };
                let rgba = crate::overview::rounded_rect_rgba(px, px, 14.0 * bscale as f32, col);
                let buf = MemoryRenderBuffer::from_slice(
                    &rgba,
                    Fourcc::Abgr8888,
                    (px, px),
                    bscale as i32,
                    Transform::Normal,
                    None,
                );
                active.cache.card_bg = Some((pkey, buf));
            }
            if let Some((_, buf)) = active.cache.card_bg.as_ref() {
                if let Some(e) = memory_at(renderer, buf, lb, scale, Some(card.alpha as f32)) {
                    card_elems.push(e);
                }
            }
        }
    }
    // Drop the ids of surfaces no longer drawn (a closed subsurface).
    card_ids.retain(|k, _| used.contains(k));

    let mut out = Vec::new();
    // Caption under the cards: the selected window's icon and title, and how
    // many windows did not fit.
    let shown = n.min(MAX_CARDS);
    let more = n - shown;
    let cap_w = CAP_W.min(geo.size.w - 32).max(120);
    let cap_h = CAP_PAD
        + CAP_ICON
        + CAP_GAP
        + CAP_TITLE_H
        + if more > 0 { CAP_MORE_H } else { 0 }
        + CAP_PAD;
    let cap = Rectangle::<i32, Logical>::new(
        (
            geo.loc.x + (geo.size.w - cap_w) / 2,
            (geo.loc.y + (geo.size.h as f64 * 0.83) as i32 - cap_h / 2)
                .min(geo.loc.y + geo.size.h - cap_h - 16),
        )
            .into(),
        (cap_w, cap_h).into(),
    );
    let (sel_app, caption) = {
        let active = state.switcher.active.as_ref()?;
        let sel = active.items.get(active.selected)?;
        let max_chars = ((cap_w - 2 * CAP_PAD) as f32 / (TITLE_FONT * 0.56)) as usize;
        (
            sel.app_id.clone(),
            format_caption(sel, active.active_workspace, max_chars.clamp(8, 96)),
        )
    };
    let title_rect = Rectangle::<i32, Logical>::new(
        (
            cap.loc.x + CAP_PAD,
            cap.loc.y + CAP_PAD + CAP_ICON + CAP_GAP,
        )
            .into(),
        (cap_w - 2 * CAP_PAD, CAP_TITLE_H).into(),
    );
    {
        let active = state.switcher.active.as_mut()?;
        ensure_text(
            &mut state.text_renderer,
            &mut active.cache.title,
            &caption,
            title_rect.size.w,
            title_rect.size.h,
            TITLE_FONT,
            bscale,
            dark,
        );
        if let Some((_, buf)) = active.cache.title.as_ref() {
            if let Some(e) = memory_at(renderer, buf, title_rect, scale, None) {
                out.push(e);
            }
        }
        if more > 0 {
            let text = if more == 1 {
                "1 more window".to_owned()
            } else {
                format!("{more} more windows")
            };
            let r = Rectangle::<i32, Logical>::new(
                (title_rect.loc.x, title_rect.loc.y + CAP_TITLE_H).into(),
                (title_rect.size.w, CAP_MORE_H).into(),
            );
            ensure_text(
                &mut state.text_renderer,
                &mut active.cache.more,
                &text,
                r.size.w,
                r.size.h,
                MORE_FONT,
                bscale,
                dark,
            );
            if let Some((_, buf)) = active.cache.more.as_ref() {
                if let Some(e) = memory_at(renderer, buf, r, scale, Some(0.7)) {
                    out.push(e);
                }
            }
        }
    }
    let icon_rect = Rectangle::<i32, Logical>::new(
        (cap.loc.x + (cap_w - CAP_ICON) / 2, cap.loc.y + CAP_PAD).into(),
        (CAP_ICON, CAP_ICON).into(),
    );
    let key = IconKey::for_app_id(icon_lookup_name(&sel_app), CAP_ICON as u16, oscale)
        .with_accent(crate::accent::name());
    match state.icons.lookup(&key) {
        IconLookup::Ready(buf) => {
            if let Some(e) = memory_at(renderer, buf, icon_rect, scale, None) {
                out.push(e);
            }
        }
        IconLookup::Missing => {}
        IconLookup::Unknown => request_icon(state, key, now),
    }
    {
        let active = state.switcher.active.as_mut()?;
        let pkey = (cap.size.w, cap.size.h, bscale, dark);
        if active.cache.panel.as_ref().is_none_or(|(k, _)| *k != pkey) {
            let (pw, ph) = (cap.size.w * bscale as i32, cap.size.h * bscale as i32);
            let fill = if dark {
                [0.10, 0.10, 0.13, 0.90]
            } else {
                [0.95, 0.96, 0.98, 0.92]
            };
            let rgba = crate::overview::rounded_rect_rgba(pw, ph, CAP_RADIUS * bscale as f32, fill);
            let buf = MemoryRenderBuffer::from_slice(
                &rgba,
                Fourcc::Abgr8888,
                (pw, ph),
                bscale as i32,
                Transform::Normal,
                None,
            );
            active.cache.panel = Some((pkey, buf));
        }
        if let Some((_, buf)) = active.cache.panel.as_ref() {
            if let Some(e) = memory_at(renderer, buf, cap, scale, None) {
                out.push(e);
            }
        }
    }

    out.extend(card_elems);

    // The dim over the desktop, behind the cards.
    let active = state.switcher.active.as_mut()?;
    let color = if dark {
        [0.0, 0.0, 0.0, 0.62]
    } else {
        [0.0, 0.0, 0.0, 0.40]
    };
    let dim = active
        .cache
        .dim
        .get_or_insert_with(|| SolidColorBuffer::new((0, 0), [0.0; 4]));
    dim.update(geo.size, color);
    out.push(OverlayElement::Solid(SolidColorRenderElement::from_buffer(
        dim,
        geo.loc.to_physical_precise_round(scale),
        scale,
        1.0,
        Kind::Unspecified,
    )));
    if record {
        active.cache.card_ids = card_ids;
        active.rest_frame_owed = moving;
        // A click on the caption keeps the switcher open, as on the icon row's panel.
        active.displayed = Some(crate::switcher::DisplayedSwitcher {
            panel: Some(cap),
            tiles: Vec::new(),
            quads,
            live,
        });
    }
    Some(out)
}

fn request_icon(state: &mut WorkspaceCore, key: IconKey, now: Instant) {
    if state.icons.may_request(&key, now) {
        match state.icon_worker.request(&key, &state.loop_handle) {
            Requested::Queued => state.icons.mark_pending(key),
            Requested::Busy => {}
            Requested::Unavailable => state.icons.insert(key, None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OUT: (f64, f64) = (1920.0, 1080.0);

    fn geo() -> Rectangle<i32, Logical> {
        Rectangle::new((0, 0).into(), (1920, 1080).into())
    }

    fn any_size(_: usize) -> (f64, f64) {
        (1280.0, 800.0)
    }

    fn screen_corners(card: &Card) -> [(f64, f64); 4] {
        card_corners(&card_homography(card, &Camera::for_output(geo())))
            .expect("card in front of the eye")
    }

    fn within_output(c: &[(f64, f64); 4]) -> bool {
        c.iter()
            .all(|&(x, y)| (0.0..=1920.0).contains(&x) && (0.0..=1080.0).contains(&y))
    }

    #[test]
    fn a_square_card_facing_the_eye_projects_to_its_own_size() {
        let cam = Camera::for_output(geo());
        let card = Card {
            index: 0,
            center: [0.0, 0.0, cam.focal],
            size: (400.0, 300.0),
            yaw: 0.0,
            alpha: 1.0,
            dim: 1.0,
        };
        let c = card_corners(&card_homography(&card, &cam)).unwrap();
        let near =
            |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6;
        assert!(near(c[0], (760.0, 390.0)), "{:?}", c[0]);
        assert!(near(c[2], (1160.0, 690.0)), "{:?}", c[2]);
        // Twice as far is half the size, about the same centre.
        let far = Card {
            center: [0.0, 0.0, 2.0 * cam.focal],
            ..card
        };
        let c = card_corners(&card_homography(&far, &cam)).unwrap();
        assert!(
            near(c[0], (860.0, 465.0)) && near(c[2], (1060.0, 615.0)),
            "{c:?}"
        );
    }

    #[test]
    fn a_surface_fills_only_its_own_part_of_the_card() {
        let cam = Camera::for_output(geo());
        let card = Card {
            index: 0,
            center: [0.0, 0.0, cam.focal],
            size: (400.0, 300.0),
            yaw: 0.0,
            alpha: 1.0,
            dim: 1.0,
        };
        // At scale 2 the card covers (1520, 780) to (2320, 1380) physical.
        let hom_phys = mul(
            &[[2.0, 0.0, 0.0], [0.0, 2.0, 0.0], [0.0, 0.0, 1.0]],
            &card_homography(&card, &cam),
        );
        let bbox = card_bbox(&card_corners(&card_homography(&card, &cam)).unwrap(), 2.0);
        assert_eq!(bbox, Rectangle::new((1520, 780).into(), (800, 600).into()));
        // A quarter in the top left fills a quarter of the box.
        let b = surface_box(&hom_phys, [0.0, 0.0, 0.5, 0.5], bbox).unwrap();
        assert_eq!(b, Rectangle::new((1520, 780).into(), (400, 300).into()));
        // A tiny subsurface fills a few pixels, not the card.
        let b = surface_box(&hom_phys, [0.5, 0.5, 0.01, 0.01], bbox).unwrap();
        assert!(b.size.w <= 10 && b.size.h <= 8, "{b:?}");
        // A shadow reaching past the window is cut to the card, and a surface
        // wholly off the card draws nothing.
        assert_eq!(
            surface_box(&hom_phys, [-0.1, -0.1, 1.2, 1.2], bbox),
            Some(bbox)
        );
        assert_eq!(surface_box(&hom_phys, [1.0, 0.0, 0.2, 1.0], bbox), None);
        assert_eq!(surface_box(&hom_phys, [0.2, -0.3, 0.5, 0.3], bbox), None);
    }

    #[test]
    fn a_turned_card_has_its_receding_edge_shorter() {
        let cam = Camera::for_output(geo());
        let card = Card {
            index: 0,
            center: [0.0, 0.0, cam.focal],
            size: (400.0, 300.0),
            yaw: 0.5,
            alpha: 1.0,
            dim: 1.0,
        };
        let c = card_corners(&card_homography(&card, &cam)).unwrap();
        let left = c[3].1 - c[0].1;
        let right = c[2].1 - c[1].1;
        assert!(
            right < left,
            "positive yaw pushes the right edge back: {left} vs {right}"
        );
    }

    #[test]
    fn the_inverse_homography_maps_screen_corners_back_to_the_unit_square() {
        let cam = Camera::for_output(geo());
        for card in flow_cards(6, 0.3, OUT, any_size)
            .iter()
            .chain(flip_cards(6, 1.7, OUT, any_size).iter())
        {
            let m = card_homography(card, &cam);
            let inv = invert(&m).unwrap();
            let c = card_corners(&m).unwrap();
            for (corner, want) in c
                .iter()
                .zip([(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)])
            {
                let back = apply(&inv, corner.0, corner.1).unwrap();
                assert!(
                    (back.0 - want.0).abs() < 1e-6 && (back.1 - want.1).abs() < 1e-6,
                    "{back:?} vs {want:?}"
                );
            }
            // The card's middle maps inside its quad, and a far point does not.
            let mid = apply(&m, 0.5, 0.5).unwrap();
            assert!(quad_contains(&c, mid));
            assert!(!quad_contains(&c, (-10.0, -10.0)));
        }
        // A card collapsed to a point takes no clicks.
        assert!(!quad_contains(&[(5.0, 5.0); 4], (300.0, 40.0)));
        assert!(!quad_contains(&[(5.0, 5.0); 4], (5.0, 5.0)));
    }

    #[test]
    fn flip_stack_puts_the_selection_in_front_and_recedes_in_list_order() {
        for n in 1..=14 {
            for sel in 0..n {
                let cards = flip_cards(n, sel as f64, OUT, any_size);
                assert_eq!(cards.len(), n.min(MAX_CARDS), "n={n}");
                assert_eq!(cards[0].index, sel, "selected window in front");
                assert!(cards[0].dim == 1.0 && cards[0].alpha == 1.0);
                for (k, card) in cards.iter().enumerate() {
                    assert_eq!(
                        card.index,
                        (sel + k) % n,
                        "slot {k} holds the k-th next window"
                    );
                    assert!(
                        within_output(&screen_corners(card)),
                        "n={n} slot {k} on screen"
                    );
                }
                for pair in cards.windows(2) {
                    assert!(pair[0].center[2] < pair[1].center[2], "front first");
                    // Each further card sits up and to the right.
                    assert!(
                        pair[1].center[0] > pair[0].center[0]
                            && pair[1].center[1] < pair[0].center[1]
                    );
                }
            }
        }
    }

    #[test]
    fn flip_steps_move_the_front_card_to_the_back_and_back_again() {
        let n = 5;
        // Halfway through Tab from item 0: item 0 is leaving, item 1 is coming forward.
        let mid = flip_cards(n, 0.25, OUT, any_size);
        let leaving = mid.iter().find(|c| c.index == 0).unwrap();
        assert!(
            leaving.alpha < 1.0 && leaving.center[2] < FOCAL * OUT.0,
            "front card leaves towards the viewer"
        );
        let late = flip_cards(n, 0.75, OUT, any_size);
        let arriving = late.iter().find(|c| c.index == 0).unwrap();
        assert!(arriving.alpha < 1.0);
        assert_eq!(late.last().unwrap().index, 0, "it fades in at the back");
        // After Tab, item 0 is at the back; after Shift+Tab it is in front again.
        let after = flip_cards(n, 1.0, OUT, any_size);
        assert_eq!(after[0].index, 1);
        assert_eq!(after.last().unwrap().index, 0);
        let back = flip_cards(n, 0.0, OUT, any_size);
        assert_eq!(back[0].index, 0);
        // Shift+Tab from 0 animates towards view -1: item 4 comes to the front.
        let rev = flip_cards(n, -1.0, OUT, any_size);
        assert_eq!(rev[0].index, 4);
        // Positions are continuous through a step.
        let a = flip_cards(n, 0.499, OUT, any_size);
        let b = flip_cards(n, 0.501, OUT, any_size);
        let pick = |v: &[Card], i: usize| *v.iter().find(|c| c.index == i).unwrap();
        for i in 1..n {
            let (p, q) = (pick(&a, i), pick(&b, i));
            assert!(
                (p.center[2] - q.center[2]).abs() < 10.0,
                "item {i} moves smoothly"
            );
        }
    }

    #[test]
    fn flow_row_centres_the_selection_and_shrinks_with_distance() {
        for n in 1..=14 {
            for sel in 0..n {
                let cards = flow_cards(n, sel as f64, OUT, any_size);
                assert_eq!(cards.len(), n.min(MAX_CARDS), "n={n}");
                let front = cards[0];
                assert_eq!(front.index, sel);
                assert!(
                    front.yaw == 0.0 && front.center[0] == 0.0,
                    "selected faces the viewer in the middle"
                );
                for card in &cards {
                    assert!(
                        within_output(&screen_corners(card)),
                        "n={n} sel={sel} card {} on screen",
                        card.index
                    );
                    assert!(card.alpha == 1.0, "every card at rest is fully drawn");
                }
                // The next window sits right of the middle, the previous left.
                if n >= 2 {
                    let next = cards.iter().find(|c| c.index == (sel + 1) % n).unwrap();
                    assert!(
                        next.center[0] > 0.0 && next.yaw < 0.0,
                        "next is right, turned away"
                    );
                }
                if n >= 3 {
                    let prev = cards.iter().find(|c| c.index == (sel + n - 1) % n).unwrap();
                    assert!(
                        prev.center[0] < 0.0 && prev.yaw > 0.0,
                        "previous is left, turned away"
                    );
                }
                // Further from the middle is further back.
                let mut by_x: Vec<Card> = cards
                    .iter()
                    .copied()
                    .filter(|c| c.center[0] > 0.0)
                    .collect();
                by_x.sort_by(|a, b| a.center[0].total_cmp(&b.center[0]));
                for pair in by_x.windows(2) {
                    assert!(pair[1].center[2] > pair[0].center[2]);
                }
            }
        }
    }

    #[test]
    fn flow_steps_slide_the_row_by_one() {
        let n = 6;
        let at = |v: f64, i: usize| {
            *flow_cards(n, v, OUT, any_size)
                .iter()
                .find(|c| c.index == i)
                .unwrap()
        };
        // Tab: item 1 slides from the right into the middle.
        assert!(at(0.0, 1).center[0] > 0.0);
        let half = at(0.5, 1);
        assert!(half.center[0] > 0.0 && half.center[0] < at(0.0, 1).center[0]);
        assert_eq!(at(1.0, 1).center[0], 0.0);
        // Shift+Tab: the previous item slides in from the left.
        assert!(at(0.0, n - 1).center[0] < 0.0);
        assert_eq!(at(-1.0, n - 1).center[0], 0.0);
        // The card crossing the row's seam fades rather than jumping in view.
        let seam = flow_cards(n, 0.3, OUT, any_size);
        assert!(seam.iter().any(|c| c.alpha < 1.0));
    }

    #[test]
    fn at_most_ten_cards_even_mid_step() {
        for flow in [false, true] {
            for k in 0..=20 {
                let view = k as f64 * 0.05;
                let cards = if flow {
                    flow_cards(40, view, OUT, any_size)
                } else {
                    flip_cards(40, view, OUT, any_size)
                };
                assert!(
                    cards.len() <= MAX_CARDS,
                    "{} cards at view {view}",
                    cards.len()
                );
            }
        }
    }

    #[test]
    fn gl_card_shader_draws_a_turned_window_and_a_still_card_adds_no_damage() {
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::{Bind, ExportMem, ImportMem, Offscreen};

        let Some(mut renderer) = crate::switcher::tests::headless_renderer() else {
            return;
        };
        let program = card_program(&mut renderer).expect("the card shader compiles");
        // A 64x32 window picture: left half red, right half green.
        let mut pixels = vec![0u8; 64 * 32 * 4];
        for (i, px) in pixels.chunks_exact_mut(4).enumerate() {
            let left = i % 64 < 32;
            px.copy_from_slice(if left {
                &[255, 0, 0, 255]
            } else {
                &[0, 255, 0, 255]
            });
        }
        let tex = renderer
            .import_memory(&pixels, Fourcc::Abgr8888, (64, 32).into(), false)
            .unwrap();

        let out = Rectangle::<i32, Logical>::new((0, 0).into(), (640, 360).into());
        let cam = Camera::for_output(out);
        let card = Card {
            index: 0,
            center: [0.0, 0.0, cam.focal],
            size: (320.0, 160.0),
            yaw: 0.6,
            alpha: 1.0,
            dim: 1.0,
        };
        let hom = card_homography(&card, &cam);
        let corners = card_corners(&hom).unwrap();
        let bbox = card_bbox(&corners, 1.0);
        let src = Rectangle::<f64, BufferCoords>::from_size((64.0, 32.0).into());
        let make = |id: Id, commit: CommitCounter| CardElement {
            id,
            tex: tex.clone(),
            src,
            commit,
            program: program.clone(),
            bbox,
            inv: box_inverse(&hom, bbox).unwrap(),
            texm: *AsRef::<[f32; 9]>::as_ref(&surface_tex_matrix(
                src,
                (64, 32).into(),
                Transform::Normal,
                false,
            )),
            surf: [0.0, 0.0, 1.0, 1.0],
            card: (64.0, 32.0),
            radius: 4.0,
            alpha: 1.0,
            dim: 1.0,
            edge: [0.0; 4],
        };
        let id = Id::new();
        let commit = CommitCounter::default();

        let mut target: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, (640, 360).into())
            .unwrap();
        let mut tracker = OutputDamageTracker::new((640, 360), 1.0, Transform::Normal);
        let bg = [0.0, 0.0, 0.0, 1.0];
        let r1 = {
            let mut fb = renderer.bind(&mut target).unwrap();
            tracker
                .render_output(&mut renderer, &mut fb, 0, &[make(id.clone(), commit)], bg)
                .unwrap()
        };
        assert!(r1.damage.is_some(), "the first frame paints the card");

        let pixels = {
            let fb = renderer.bind(&mut target).unwrap();
            let map = renderer
                .copy_framebuffer(
                    &fb,
                    Rectangle::from_size((640, 360).into()),
                    Fourcc::Abgr8888,
                )
                .unwrap();
            renderer.map_texture(&map).unwrap().to_vec()
        };
        let at = |x: f64, y: f64| {
            let (x, y) = (x.round() as usize, y.round() as usize);
            let i = (y * 640 + x) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
        };
        // The card's middle row stays on the screen's middle row, so these
        // probes do not depend on which way the read-back rows run.
        let (lx, ly) = apply(&hom, 0.25, 0.5).unwrap();
        let (rx, ry) = apply(&hom, 0.75, 0.5).unwrap();
        let red = at(lx, ly);
        let green = at(rx, ry);
        assert!(
            red[0] > 200 && red[1] < 40,
            "left of the card is red: {red:?}"
        );
        assert!(
            green[1] > 200 && green[0] < 40,
            "right of the card is green: {green:?}"
        );
        // The turned card is shorter at its far (right) edge: the box corner
        // above it is outside the card and keeps the background.
        let corner = at(
            (bbox.loc.x + bbox.size.w - 2) as f64,
            (bbox.loc.y + 1) as f64,
        );
        assert!(
            corner[0] < 10 && corner[1] < 10,
            "outside the card stays clear: {corner:?}"
        );
        // Perspective, not an affine squeeze: the card's middle sits right of
        // the midpoint of its left and right edges.
        let (mx, _) = apply(&hom, 0.5, 0.5).unwrap();
        assert!(mx > (corners[0].0 + corners[1].0) / 2.0 + 1.0);

        let r2 = {
            let mut fb = renderer.bind(&mut target).unwrap();
            tracker
                .render_output(&mut renderer, &mut fb, 1, &[make(id.clone(), commit)], bg)
                .unwrap()
        };
        assert!(r2.damage.is_none(), "a still card adds no damage");

        let r3 = {
            let mut fb = renderer.bind(&mut target).unwrap();
            let mut next = commit;
            next.increment();
            tracker
                .render_output(&mut renderer, &mut fb, 1, &[make(id, next)], bg)
                .unwrap()
        };
        assert!(r3.damage.is_some(), "a window commit repaints its card");
    }

    #[test]
    fn a_card_slot_repaints_when_its_mapping_changes_without_a_commit() {
        let src = Rectangle::<f64, BufferCoords>::from_size((64.0, 32.0).into());
        let commit = CommitCounter::default();
        let inputs = |surf: [f32; 4]| {
            (
                commit,
                src,
                [0.0; 9],
                [0.0; 9],
                surf,
                (64.0, 32.0),
                (4.0, 1.0, 1.0),
                [0.0; 4],
            )
        };
        let mut slot = CardSlot::new();
        let first = slot.revision(inputs([0.0, 0.0, 1.0, 1.0]));
        assert_eq!(
            slot.revision(inputs([0.0, 0.0, 1.0, 1.0])),
            first,
            "the same frame keeps its revision"
        );
        // A subsurface changed its viewport: no new buffer, a wider mapping.
        let wider = slot.revision(inputs([0.0, 0.0, 1.5, 1.0]));
        assert_ne!(wider, first, "a new mapping repaints the card");
        assert_eq!(slot.revision(inputs([0.0, 0.0, 1.5, 1.0])), wider);
    }

    #[test]
    fn gl_memory_at_scales_the_whole_buffer_into_its_rect() {
        use smithay::backend::renderer::damage::OutputDamageTracker;
        use smithay::backend::renderer::{Bind, ExportMem, Offscreen};

        let Some(mut renderer) = crate::switcher::tests::headless_renderer() else {
            return;
        };
        // An 8x8 buffer, left half red and right half green, drawn into a
        // 64x32 rect: each half must fill half the rect.
        let mut pixels = vec![0u8; 8 * 8 * 4];
        for (i, px) in pixels.chunks_exact_mut(4).enumerate() {
            px.copy_from_slice(if i % 8 < 4 {
                &[255, 0, 0, 255]
            } else {
                &[0, 255, 0, 255]
            });
        }
        let buf = MemoryRenderBuffer::from_slice(
            &pixels,
            Fourcc::Abgr8888,
            (8, 8),
            1,
            Transform::Normal,
            None,
        );
        let rect = Rectangle::<i32, Logical>::new((0, 0).into(), (64, 32).into());
        let elem = memory_at(&mut renderer, &buf, rect, Scale::from(1.0), None)
            .expect("the element imports");

        let mut target: GlesTexture = renderer
            .create_buffer(Fourcc::Abgr8888, (64, 32).into())
            .unwrap();
        let mut tracker = OutputDamageTracker::new((64, 32), 1.0, Transform::Normal);
        {
            let mut fb = renderer.bind(&mut target).unwrap();
            tracker
                .render_output(&mut renderer, &mut fb, 0, &[elem], [0.0, 0.0, 0.0, 1.0])
                .unwrap();
        }
        let pixels = {
            let fb = renderer.bind(&mut target).unwrap();
            let map = renderer
                .copy_framebuffer(&fb, Rectangle::from_size((64, 32).into()), Fourcc::Abgr8888)
                .unwrap();
            renderer.map_texture(&map).unwrap().to_vec()
        };
        let at = |x: usize, y: usize| {
            let i = (y * 64 + x) * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2]]
        };
        for y in [4, 16, 28] {
            let (red, green) = (at(16, y), at(48, y));
            assert!(
                red[0] > 200 && red[1] < 40,
                "the left half is red at row {y}: {red:?}"
            );
            assert!(
                green[1] > 200 && green[0] < 40,
                "the right half is green at row {y}: {green:?}"
            );
        }
    }

    #[test]
    fn surface_matrix_maps_corners_like_smithay() {
        use cgmath::Vector3;
        let src = Rectangle::<f64, BufferCoords>::new((10.0, 20.0).into(), (100.0, 50.0).into());
        let tex = Size::<i32, BufferCoords>::from((200, 100));
        let m = surface_tex_matrix(src, tex, Transform::Normal, false);
        let tl = m * Vector3::new(0.0f32, 0.0, 1.0);
        let br = m * Vector3::new(1.0f32, 1.0, 1.0);
        assert!((tl.x - 0.05).abs() < 1e-6 && (tl.y - 0.2).abs() < 1e-6);
        assert!((br.x - 0.55).abs() < 1e-6 && (br.y - 0.7).abs() < 1e-6);
        // A y-inverted texture reads the same crop from the bottom up.
        let inv = surface_tex_matrix(src, tex, Transform::Normal, true);
        let tl = inv * Vector3::new(0.0f32, 0.0, 1.0);
        assert!((tl.x - 0.05).abs() < 1e-6 && (tl.y - 0.8).abs() < 1e-6);
        // A buffer rotated by 90 degrees still covers the same texels.
        let rot = surface_tex_matrix(
            Rectangle::from_size((50.0, 100.0).into()),
            (50, 100).into(),
            Transform::_90,
            false,
        );
        let pts: Vec<(f32, f32)> = [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)]
            .iter()
            .map(|&(u, v)| {
                let p = rot * Vector3::new(u, v, 1.0f32);
                (p.x, p.y)
            })
            .collect();
        for corner in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            assert!(
                pts.iter()
                    .any(|p| (p.0 - corner.0).abs() < 1e-5 && (p.1 - corner.1).abs() < 1e-5),
                "{pts:?}"
            );
        }
    }
}
