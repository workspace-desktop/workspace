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
    // SECURITY: app_id / icon-name is RAW client input (xdg_toplevel.set_app_id,
    // or an Icon= field from a user-writable .desktop). freedesktop-icons' final
    // fallback treats a name containing a path as a literal file path with a
    // client-chosen PARENT directory, so an app_id like "/tmp/x/fifo" makes the
    // compositor fs::read an arbitrary path on the render thread — a FIFO hangs
    // it forever, /dev/zero exhausts memory. An icon NAME per the spec is never
    // a path: reject anything with a separator, a `..`, or a leading dot.
    if app_id.contains('/')
        || app_id.contains("..")
        || app_id.starts_with('.')
        || app_id.contains('\0')
    {
        return None;
    }
    let path = freedesktop_icons::lookup(app_id)
        .with_size(size)
        .with_scale(1)
        .find()?;
    // Defence in depth: even a clean name must resolve to a REGULAR file of
    // bounded size — never a FIFO/device/socket (blocking read) — and the read
    // is capped so a hostile theme file can't balloon memory on the render
    // thread.
    // Open NON-BLOCKING first, then stat the OPEN fd. A path-level stat-then-open
    // is a TOCTOU: a user-writable icon theme could swap the file for a FIFO
    // between the check and open(), and a blocking open() of a reader-less FIFO
    // hangs the render thread. O_NONBLOCK makes the open return immediately for
    // a FIFO, and fstat on the fd (not the path) then rejects anything that
    // isn't a regular file — no window between the check and the file we read.
    use std::os::unix::fs::OpenOptionsExt;
    const MAX_ICON_BYTES: u64 = 8 * 1024 * 1024;
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(&path)
        .ok()?;
    let opened_meta = f.metadata().ok()?;
    if !opened_meta.is_file() || opened_meta.len() > MAX_ICON_BYTES {
        return None;
    }
    // Drop O_NONBLOCK for the read itself (a regular file ignores it either way,
    // but keep the read semantics ordinary).
    use std::io::Read;
    let mut data = Vec::new();
    f.take(MAX_ICON_BYTES).read_to_end(&mut data).ok()?;
    let mut target = Pixmap::new(size as u32, size as u32)?;
    let dim = size as f32;

    // Icon themes ship SVG or PNG (the Icon Theme spec also allows legacy XPM, which
    // is effectively extinct and which we don't decode). Dispatch on the extension so
    // an unsupported format is an explicit "no icon" rather than a silent PNG-decode
    // failure on a file that wasn't a PNG in the first place.
    let ext = path
        .extension()
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if ext == "svg" || ext == "svgz" {
        let tree = usvg::Tree::from_data(&data, &usvg::Options::default()).ok()?;
        let s = tree.size();
        let scale = dim / s.width().max(s.height());
        let tx = (dim - s.width() * scale) / 2.0;
        let ty = (dim - s.height() * scale) / 2.0;
        let transform = Transform::from_scale(scale, scale).post_translate(tx, ty);
        resvg::render(&tree, transform, &mut target.as_mut());
    } else if ext == "png" {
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
    } else {
        return None; // unsupported icon format (e.g. XPM)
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
    fn rejects_path_injected_app_ids() {
        // Client-controlled app_id must never be treated as a filesystem path
        // (a FIFO/device there would block the render thread forever).
        for bad in [
            "/etc/passwd",
            "/tmp/x/fifo",
            "../../etc/hostname",
            "./relative",
            "foo/bar",
            "a/../b",
        ] {
            assert!(
                render_app_icon(bad, 24).is_none(),
                "path-like app_id must be rejected: {bad}"
            );
        }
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
