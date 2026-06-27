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

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::{
    memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
    render_elements,
    solid::{SolidColorBuffer, SolidColorRenderElement},
    Kind,
};
use smithay::backend::renderer::ImportMem;
use smithay::utils::{Logical, Point, Rectangle, Scale, Transform};
use std::collections::HashMap;

use crate::layout::{DropZone, TabBar, WinId, TAB_DETACH_W};
use crate::text::TextRenderer;

render_elements! {
    pub OverlayElement<R> where R: ImportMem;
    Solid = SolidColorRenderElement,
    Memory = MemoryRenderBufferRenderElement<R>,
}

/// Translucency of overlay fills at full progress (a pill is a hint, not opaque).
const OVERLAY_ALPHA: f32 = 0.40;
/// Pill scale at the start of the appear animation (grows to 1.0).
const APPEAR_SCALE: f32 = 0.92;

/// Ease-out cubic on `t` in `[0, 1]` — fast then settling, the standard "appear"
/// curve. A reusable building block for any [`OverlayElement`] animation.
pub fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

/// Shrink `rect` toward its own centre by `factor` (`1.0` = identity). Used to grow
/// the pill in from a slightly smaller size.
fn scaled_about_center(rect: Rectangle<i32, Logical>, factor: f32) -> Rectangle<i32, Logical> {
    let nw = (rect.size.w as f32 * factor).round() as i32;
    let nh = (rect.size.h as f32 * factor).round() as i32;
    let dx = (rect.size.w - nw) / 2;
    let dy = (rect.size.h - nh) / 2;
    Rectangle::new(
        (rect.loc.x + dx, rect.loc.y + dy).into(),
        (nw.max(1), nh.max(1)).into(),
    )
}

/// Build the drop-pill overlay for the current drag preview, if any, at animation
/// `progress` in `[0, 1]` (the pill fades + scales in). Reuses the caller-owned
/// `buffer` so the render element's id stays stable across frames (correct damage
/// tracking for a moving pill). `scale` is the output scale.
pub fn drop_pill_elements<R: ImportMem>(
    preview: Option<(DropZone, Rectangle<i32, Logical>)>,
    buffer: &mut SolidColorBuffer,
    scale: f64,
    progress: f32,
) -> Vec<OverlayElement<R>> {
    let Some((zone, rect)) = preview else {
        return Vec::new();
    };
    let t = ease_out_cubic(progress);
    let alpha = OVERLAY_ALPHA * t;
    let rect = scaled_about_center(rect, APPEAR_SCALE + (1.0 - APPEAR_SCALE) * t);

    // Colour by intent: split/move = blue, swap = green. (Alpha applied below.)
    let color = match zone {
        DropZone::Swap { .. } => [0.25, 0.85, 0.45, 1.0],
        _ => [0.30, 0.55, 1.0, 1.0],
    };
    buffer.update(rect.size, color);

    let scale = Scale::from(scale);
    let loc = rect.loc.to_physical_precise_round(scale);
    let elem = SolidColorRenderElement::from_buffer(buffer, loc, scale, alpha, Kind::Unspecified);
    vec![OverlayElement::Solid(elem)]
}

/// Active-tab accent fill and the dimmer inactive-tab fill (opaque chrome).
const TAB_ACTIVE: [f32; 4] = [0.30, 0.55, 1.00, 1.0];
const TAB_INACTIVE: [f32; 4] = [0.18, 0.18, 0.20, 1.0];

/// Build the stack tab-strip overlays: one solid segment per tab, the active one
/// accented. `buffers` is a caller-owned per-window cache so each tab's render
/// element keeps a STABLE id across frames (HashMap key = window, so it's immune to
/// tree-iteration order) — required for correct damage tracking. No text yet.
pub fn tab_bar_elements<R: ImportMem>(
    bars: &[TabBar],
    buffers: &mut HashMap<WinId, SolidColorBuffer>,
    scale: f64,
) -> Vec<OverlayElement<R>> {
    // Drop cached buffers for windows that are no longer tabs (closed/unstacked) so
    // the cache can't grow unbounded — WinIds are never reused.
    let live: std::collections::HashSet<WinId> = bars
        .iter()
        .flat_map(|b| b.tabs.iter().map(|t| t.win))
        .collect();
    buffers.retain(|win, _| live.contains(win));

    let scale = Scale::from(scale);
    let mut out = Vec::new();
    for bar in bars {
        for tab in &bar.tabs {
            let color = if tab.active { TAB_ACTIVE } else { TAB_INACTIVE };
            let buf = buffers
                .entry(tab.win)
                .or_insert_with(|| SolidColorBuffer::new((0, 0), color));
            buf.update(tab.rect.size, color);
            let loc = tab.rect.loc.to_physical_precise_round(scale);
            out.push(OverlayElement::Solid(SolidColorRenderElement::from_buffer(
                buf,
                loc,
                scale,
                1.0,
                Kind::Unspecified,
            )));
        }
    }
    out
}

/// Tab-label text color (light, legible on both the active accent and inactive fill).
const TAB_LABEL_RGB: [u8; 3] = [235, 235, 240];
/// Dimmer color for the detach ("×") button glyph.
const TAB_DETACH_RGB: [u8; 3] = [205, 205, 215];
/// Left/right padding inside a tab segment before the label, and the label font size.
const TAB_LABEL_PAD: i32 = 10;
const TAB_LABEL_FONT_PX: f32 = 14.0;

/// One cached rasterized label per window: the (title, label width) it was rendered
/// for, plus the GPU-importable buffer. Re-rasterized only when the title or the
/// available width changes (not every frame).
pub type LabelCache = HashMap<WinId, (String, i32, MemoryRenderBuffer)>;

/// Build the stack tab LABEL + detach-button overlays: a title text element per tab,
/// plus a centred "×" detach button on the right of each segment that's wide enough.
/// Drawn on top of the solid tab background from [`tab_bar_elements`]. `cache` (per
/// window) and `detach_glyph` (one shared "×") are caller-owned so text is rasterized
/// only when it changes. Needs the `renderer` (to import the textures), so unlike the
/// solid elements this is built inside the render pass.
#[allow(clippy::too_many_arguments)]
pub fn tab_label_elements<R>(
    renderer: &mut R,
    bars: &[TabBar],
    titles: &HashMap<WinId, String>,
    text: &mut TextRenderer,
    cache: &mut LabelCache,
    detach_glyph: &mut Option<MemoryRenderBuffer>,
    scale: f64,
) -> Vec<OverlayElement<R>>
where
    R: ImportMem,
    R::TextureId: Send + Clone + 'static,
{
    // Drop cached labels for windows that are no longer tabs.
    let live: std::collections::HashSet<WinId> = bars
        .iter()
        .flat_map(|b| b.tabs.iter().map(|t| t.win))
        .collect();
    cache.retain(|win, _| live.contains(win));

    let sscale = Scale::from(scale);
    let mut out = Vec::new();
    for bar in bars {
        for tab in &bar.tabs {
            let seg_h = tab.rect.size.h;
            // Reserve room for the detach button only when the segment is wide enough
            // to also show some label (matches `Layout::tab_detach`'s hit-test).
            let has_button = tab.rect.size.w > TAB_DETACH_W + TAB_LABEL_PAD;
            let reserved = if has_button { TAB_DETACH_W } else { 0 };
            let label_w = tab.rect.size.w - TAB_LABEL_PAD * 2 - reserved;
            if label_w > 0 && seg_h > 0 {
                let title = titles.get(&tab.win).cloned().unwrap_or_default();
                // (Re)rasterize only when the title or available width changed.
                let stale =
                    !matches!(cache.get(&tab.win), Some((t, w, _)) if t == &title && *w == label_w);
                if stale {
                    let rgba = text.rasterize(
                        &title,
                        label_w,
                        seg_h,
                        TAB_LABEL_FONT_PX,
                        TAB_LABEL_RGB,
                        false,
                    );
                    let buffer = MemoryRenderBuffer::from_slice(
                        &rgba,
                        Fourcc::Abgr8888,
                        (label_w, seg_h),
                        1,
                        Transform::Normal,
                        None,
                    );
                    cache.insert(tab.win, (title, label_w, buffer));
                }
                if let Some((_, _, buffer)) = cache.get(&tab.win) {
                    let loc = Point::<i32, Logical>::from((
                        tab.rect.loc.x + TAB_LABEL_PAD,
                        tab.rect.loc.y,
                    ))
                    .to_physical_precise_round(sscale);
                    if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        loc,
                        buffer,
                        Some(1.0),
                        None,
                        None,
                        Kind::Unspecified,
                    ) {
                        out.push(OverlayElement::Memory(elem));
                    }
                }
            }

            // Detach "×" button (same glyph for every tab; rasterized once).
            if has_button {
                if detach_glyph.is_none() {
                    let rgba = text.rasterize(
                        "×",
                        TAB_DETACH_W,
                        seg_h,
                        TAB_LABEL_FONT_PX,
                        TAB_DETACH_RGB,
                        true,
                    );
                    *detach_glyph = Some(MemoryRenderBuffer::from_slice(
                        &rgba,
                        Fourcc::Abgr8888,
                        (TAB_DETACH_W, seg_h),
                        1,
                        Transform::Normal,
                        None,
                    ));
                }
                if let Some(glyph) = detach_glyph.as_ref() {
                    let bx = tab.rect.loc.x + tab.rect.size.w - TAB_DETACH_W;
                    let loc = Point::<i32, Logical>::from((bx, tab.rect.loc.y))
                        .to_physical_precise_round(sscale);
                    if let Ok(elem) = MemoryRenderBufferRenderElement::from_buffer(
                        renderer,
                        loc,
                        glyph,
                        Some(1.0),
                        None,
                        None,
                        Kind::Unspecified,
                    ) {
                        out.push(OverlayElement::Memory(elem));
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
        Rectangle::new((x, y).into(), (w, h).into())
    }

    #[test]
    fn ease_out_cubic_endpoints_and_monotonic() {
        assert!(ease_out_cubic(0.0).abs() < 1e-6);
        assert!((ease_out_cubic(1.0) - 1.0).abs() < 1e-6);
        // clamps out-of-range
        assert_eq!(ease_out_cubic(-1.0), 0.0);
        assert_eq!(ease_out_cubic(2.0), 1.0);
        // monotonic non-decreasing
        let mut prev = 0.0;
        for i in 0..=10 {
            let v = ease_out_cubic(i as f32 / 10.0);
            assert!(v >= prev - 1e-6, "not monotonic at {i}");
            prev = v;
        }
        // ease-OUT: past the halfway value by t=0.5
        assert!(ease_out_cubic(0.5) > 0.5);
    }

    #[test]
    fn scaled_about_center_identity_and_shrink() {
        let r = rect(100, 50, 200, 80);
        assert_eq!(scaled_about_center(r, 1.0), r, "factor 1.0 is identity");
        let s = scaled_about_center(r, 0.5);
        // same centre (±1px rounding), strictly smaller, inside the original
        let c0 = (r.loc.x + r.size.w / 2, r.loc.y + r.size.h / 2);
        let c1 = (s.loc.x + s.size.w / 2, s.loc.y + s.size.h / 2);
        assert!(
            (c0.0 - c1.0).abs() <= 1 && (c0.1 - c1.1).abs() <= 1,
            "centre preserved"
        );
        assert!(s.size.w < r.size.w && s.size.h < r.size.h, "shrunk");
        assert!(s.loc.x >= r.loc.x && s.loc.y >= r.loc.y, "stays inside");
    }
}
