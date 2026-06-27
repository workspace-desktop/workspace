//! App-icon resolution + rasterization for shell chrome (stack tab icons).
//!
//! Resolves a window's `app_id` to an icon file via the freedesktop icon theme, then
//! rasterizes it to a premultiplied-RGBA buffer the caller wraps in a Smithay
//! `MemoryRenderBuffer` (same path as the text labels in [`crate::text`]). SVG icons
//! render at the exact target size (via `resvg`); raster icons are decoded and scaled
//! to fit (via `tiny_skia`). Output is premultiplied RGBA (`R,G,B,A` bytes) so the
//! GLES renderer blends it correctly — matching [`crate::text`].

use resvg::tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
use resvg::usvg;

/// Resolve `app_id` to an icon and rasterize it into a `size`×`size`
/// premultiplied-RGBA buffer (`size*size*4` bytes), or `None` if no icon is found or
/// it can't be decoded. The icon is scaled to fit and centred within the square.
pub fn render_app_icon(app_id: &str, size: u16) -> Option<Vec<u8>> {
    if app_id.is_empty() || size == 0 {
        return None;
    }
    let path = freedesktop_icons::lookup(app_id)
        .with_size(size)
        .with_scale(1)
        .find()?;
    let data = std::fs::read(&path).ok()?;
    let mut target = Pixmap::new(size as u32, size as u32)?;
    let dim = size as f32;

    if path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
    {
        let tree = usvg::Tree::from_data(&data, &usvg::Options::default()).ok()?;
        let s = tree.size();
        let scale = dim / s.width().max(s.height());
        let tx = (dim - s.width() * scale) / 2.0;
        let ty = (dim - s.height() * scale) / 2.0;
        let transform = Transform::from_scale(scale, scale).post_translate(tx, ty);
        resvg::render(&tree, transform, &mut target.as_mut());
    } else {
        let src = Pixmap::decode_png(&data).ok()?;
        let (sw, sh) = (src.width() as f32, src.height() as f32);
        let scale = (dim / sw).min(dim / sh);
        let tx = (dim - sw * scale) / 2.0;
        let ty = (dim - sh * scale) / 2.0;
        let paint = PixmapPaint {
            quality: FilterQuality::Bilinear,
            ..Default::default()
        };
        let transform = Transform::from_scale(scale, scale).post_translate(tx, ty);
        target
            .as_mut()
            .draw_pixmap(0, 0, src.as_ref(), &paint, transform, None);
    }

    // tiny_skia stores premultiplied RGBA — exactly what the overlay wants.
    Some(target.data().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degenerate_inputs_are_none() {
        // Deterministic regardless of the host icon theme.
        assert!(render_app_icon("", 24).is_none());
        assert!(render_app_icon("org.gnome.Calculator", 0).is_none());
        assert!(render_app_icon("definitely-not-a-real-app-id-xyz-12345", 24).is_none());
    }

    #[test]
    fn resolved_icon_has_expected_size() {
        // Only assert shape *if* an icon resolves — the CI image may have no themes.
        if let Some(px) = render_app_icon("org.gnome.Calculator", 24) {
            assert_eq!(
                px.len(),
                24 * 24 * 4,
                "premultiplied RGBA at the requested size"
            );
            assert!(px.iter().any(|&b| b != 0), "icon is not fully transparent");
        }
    }
}
