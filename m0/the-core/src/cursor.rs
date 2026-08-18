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
    input::pointer::{CursorImageStatus, CursorImageSurfaceData},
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
