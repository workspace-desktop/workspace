//! Generic scene-overlay layer: translucent shapes (and, later, text/animated
//! actors) drawn ON TOP of the window scene each frame.
//!
//! This is deliberately a reusable seam, not a drop-pill special-case. The render
//! loop ([`winit`](crate::winit)) draws whatever [`OverlayElement`]s are gathered
//! for the frame as `render_output`'s `custom_elements`. Today the only source is
//! the drag-to-tile drop pill ([`drop_pill_elements`]); the intent (per the project
//! direction) is for future shell extensions to push their own overlays here —
//! GNOME-Shell-clutter-style on-screen actors — including animated ones, by
//! interpolating each element's geometry/alpha across frames under the existing
//! on-demand redraw loop.
//!
//! [`OverlayElement`] is a `render_elements!` enum so new kinds (e.g. text via
//! `MemoryRenderBufferRenderElement`) slot in as new variants without changing the
//! render call's element type.

use smithay::backend::renderer::element::{
    render_elements,
    solid::{SolidColorBuffer, SolidColorRenderElement},
    Kind,
};
use smithay::backend::renderer::ImportMem;
use smithay::utils::{Logical, Rectangle, Scale};

use crate::layout::DropZone;

render_elements! {
    pub OverlayElement<R> where R: ImportMem;
    Solid = SolidColorRenderElement,
}

/// Translucency of overlay fills (a pill is a hint, not opaque chrome).
const OVERLAY_ALPHA: f32 = 0.40;

/// Build the drop-pill overlay for the current drag preview, if any. Reuses the
/// caller-owned `buffer` so the render element's id stays stable across frames
/// (correct damage tracking for a moving pill). `scale` is the output scale.
pub fn drop_pill_elements<R: ImportMem>(
    preview: Option<(DropZone, Rectangle<i32, Logical>)>,
    buffer: &mut SolidColorBuffer,
    scale: f64,
) -> Vec<OverlayElement<R>> {
    let Some((zone, rect)) = preview else {
        return Vec::new();
    };
    // Colour by intent: split/move = blue, swap = green. (Alpha applied below.)
    let color = match zone {
        DropZone::Swap { .. } => [0.25, 0.85, 0.45, 1.0],
        _ => [0.30, 0.55, 1.0, 1.0],
    };
    buffer.update(rect.size, color);

    let scale = Scale::from(scale);
    let loc = rect.loc.to_physical_precise_round(scale);
    let elem =
        SolidColorRenderElement::from_buffer(buffer, loc, scale, OVERLAY_ALPHA, Kind::Unspecified);
    vec![OverlayElement::Solid(elem)]
}
