//! Software cursor rendering for the udev/DRM backend.
//!
//! The nested winit backend never draws a cursor — the HOST compositor owns the pointer
//! inside the nested window. On a bare TTY nothing draws it for us, so the udev render
//! loop prepends these elements (front-most) to each frame:
//!
//! - [`CursorImageStatus::Surface`] — the client-provided cursor surface (GTK/Qt clients
//!   set one), drawn with its role hotspot;
//! - [`CursorImageStatus::Named`] — the embedded fallback arrow (per-shape icons from an
//!   xcursor theme are a later nicety; an arrow beats an invisible pointer);
//! - [`CursorImageStatus::Hidden`] — nothing.
//!
//! The fallback buffer is built once and cached in [`TheCore`](crate::state::TheCore)
//! so frames re-upload the texture only on GPU-context loss, not every frame.

use smithay::{
    backend::renderer::{
        element::{
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            surface::{render_elements_from_surface_tree, WaylandSurfaceRenderElement},
            Kind,
        },
        gles::GlesRenderer,
        ImportAll, ImportMem,
    },
    input::pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData},
    render_elements,
    utils::{Logical, Point, Rectangle, Transform},
    wayland::compositor::with_states,
};

use smithay::backend::allocator::Fourcc;

/// 64×64 ARGB8888 arrow (the anvil fallback cursor from the smithay repo, which is the
/// same licence as the smithay dependency). Hotspot (0,0) — the arrow tip.
static FALLBACK_CURSOR: &[u8] = include_bytes!("../resources/cursor.rgba");
const FALLBACK_CURSOR_SIZE: (i32, i32) = (64, 64);

/// The resource is STRAIGHT alpha, but smithay's GLES renderer blends imported textures
/// as PREMULTIPLIED (`ONE`, `ONE_MINUS_SRC_ALPHA`) — uploading the bytes unchanged would
/// draw a bright halo around the arrow. Premultiply once, lazily, and import that.
fn premultiplied_cursor() -> &'static [u8] {
    static PREMULT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    PREMULT.get_or_init(|| {
        FALLBACK_CURSOR
            .chunks_exact(4)
            .flat_map(|px| {
                let a = px[3] as u16;
                [
                    ((px[0] as u16 * a + 127) / 255) as u8,
                    ((px[1] as u16 * a + 127) / 255) as u8,
                    ((px[2] as u16 * a + 127) / 255) as u8,
                    px[3],
                ]
            })
            .collect()
    })
}

render_elements! {
    /// Cursor render elements for the udev path — either the client's own cursor
    /// surface or the embedded fallback arrow.
    pub CursorElements<R> where R: ImportAll + ImportMem;
    /// Client-provided cursor surface.
    Surface=WaylandSurfaceRenderElement<R>,
    /// Embedded fallback arrow for named cursors.
    Fallback=MemoryRenderBufferRenderElement<R>,
}

/// Build the fallback buffer lazily (it needs no renderer to construct — the texture
/// upload happens inside `from_buffer`, which also re-uploads after a GPU reset because
/// the damage bag spans the whole buffer until first import).
/// Side of the procedurally drawn resize cursors. The hotspot is the CENTRE (unlike
/// the arrow, whose hotspot is its tip).
pub const RESIZE_CURSOR_SIZE: (i32, i32) = (32, 32);

/// Whether `icon` is one of the resize shapes we draw ourselves.
pub fn is_resize_shape(icon: CursorIcon) -> bool {
    matches!(
        icon,
        CursorIcon::EwResize | CursorIcon::NsResize | CursorIcon::NwseResize | CursorIcon::NeswResize
    )
}

/// A double-headed arrow for `icon`, as premultiplied ARGB.
///
/// The compositor embeds exactly one cursor and loads no xcursor theme, so a resize
/// affordance had nothing to show itself with — which is why a mouse-driven tiling
/// desktop felt like it had no grab points at all ("the cursor never changes and I
/// don't think I can hit any point"). Drawn rather than themed to avoid a new
/// dependency, in the same spirit as the overview's other RGBA helpers. White core,
/// black outline, so it reads against any wallpaper.
fn resize_cursor_rgba(icon: CursorIcon) -> Vec<u8> {
    const LEN: f32 = 13.0; // half-length of the whole arrow
    const HEAD: f32 = 6.0; // length of each arrowhead
    const SHAFT: f32 = 1.6; // half-width of the shaft
    let (w, h) = RESIZE_CURSOR_SIZE;
    let diag = std::f32::consts::FRAC_1_SQRT_2;
    let (dx, dy) = match icon {
        CursorIcon::EwResize => (1.0, 0.0),
        CursorIcon::NsResize => (0.0, 1.0),
        CursorIcon::NwseResize => (diag, diag),
        _ => (diag, -diag), // NeswResize
    };
    let (cx, cy) = (w as f32 / 2.0, h as f32 / 2.0);
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let vx = x as f32 + 0.5 - cx;
            let vy = y as f32 + 0.5 - cy;
            let along = (vx * dx + vy * dy).abs();
            let perp = (-vx * dy + vy * dx).abs();
            // Half-width at this point along the axis: the shaft, flaring into a
            // triangular head over the last HEAD px and tapering to a point.
            let half = if along > LEN - HEAD {
                (LEN - along).max(0.0) * (HEAD - 1.0) / HEAD
            } else {
                SHAFT
            };
            let (v, a) = if along <= LEN && perp <= half {
                (255u8, 255u8)
            } else if along <= LEN + 1.2 && perp <= half + 1.2 {
                (0, 255)
            } else {
                (0, 0)
            };
            out.extend_from_slice(&[v, v, v, a]);
        }
    }
    out
}

/// The cached buffer for a resize shape, drawn on first use. At most four entries,
/// so a linear scan beats hashing.
pub fn resize_buffer<'a>(
    cache: &'a mut Vec<(CursorIcon, MemoryRenderBuffer)>,
    icon: CursorIcon,
) -> &'a MemoryRenderBuffer {
    if let Some(i) = cache.iter().position(|(k, _)| *k == icon) {
        return &cache[i].1;
    }
    let buffer = MemoryRenderBuffer::from_slice(
        &resize_cursor_rgba(icon),
        Fourcc::Argb8888,
        RESIZE_CURSOR_SIZE,
        1,
        Transform::Normal,
        None,
    );
    cache.push((icon, buffer));
    &cache.last().expect("just pushed").1
}

pub fn fallback_buffer(slot: &mut Option<MemoryRenderBuffer>) -> &MemoryRenderBuffer {
    slot.get_or_insert_with(|| {
        MemoryRenderBuffer::from_slice(
            premultiplied_cursor(),
            Fourcc::Argb8888,
            FALLBACK_CURSOR_SIZE,
            1,
            Transform::Normal,
            None,
        )
    })
}

/// The cursor elements for one output, front-most first. Empty when the pointer sits
/// outside `output_geo` (multi-monitor: the cursor exists on exactly one output) or the
/// cursor is hidden. All positions are physical pixels relative to the output.
pub fn cursor_elements(
    renderer: &mut GlesRenderer,
    status: &CursorImageStatus,
    fallback: &mut Option<MemoryRenderBuffer>,
    shapes: &mut Vec<(CursorIcon, MemoryRenderBuffer)>,
    pointer_location: Point<f64, Logical>,
    output_geo: Rectangle<i32, Logical>,
    scale: f64,
) -> Vec<CursorElements<GlesRenderer>> {
    if !output_geo.to_f64().contains(pointer_location) {
        return Vec::new();
    }
    let rel = pointer_location - output_geo.loc.to_f64();
    match status {
        CursorImageStatus::Hidden => Vec::new(),
        CursorImageStatus::Surface(surface) => {
            let hotspot = with_states(surface, |states| {
                states
                    .data_map
                    .get::<CursorImageSurfaceData>()
                    .and_then(|data| data.lock().ok().map(|attrs| attrs.hotspot))
                    .unwrap_or_default()
            });
            let pos = rel - hotspot.to_f64();
            render_elements_from_surface_tree(
                renderer,
                surface,
                pos.to_physical_precise_round(scale),
                scale,
                1.0,
                Kind::Cursor,
            )
        }
        CursorImageStatus::Named(icon) if is_resize_shape(*icon) => {
            // Centre hotspot: a double-headed arrow points at the boundary it moves,
            // so it must straddle the pointer rather than hang below-right of it.
            let (w, h) = RESIZE_CURSOR_SIZE;
            let at = rel - Point::<f64, Logical>::from((w as f64 / 2.0, h as f64 / 2.0));
            let buffer = resize_buffer(shapes, *icon);
            let element = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                at.to_physical(scale),
                buffer,
                None,
                None,
                None,
                Kind::Cursor,
            );
            match element {
                Ok(e) => vec![e.into()],
                Err(e) => {
                    tracing::warn!(error = %e, "udev: resize cursor texture import failed");
                    Vec::new()
                }
            }
        }
        CursorImageStatus::Named(_) => {
            let buffer = fallback_buffer(fallback);
            let element = MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                rel.to_physical(scale),
                buffer,
                None,
                None,
                None,
                Kind::Cursor,
            );
            match element {
                Ok(e) => vec![e.into()],
                Err(e) => {
                    tracing::warn!(error = %e, "udev: fallback cursor texture import failed");
                    Vec::new()
                }
            }
        }
    }
}
