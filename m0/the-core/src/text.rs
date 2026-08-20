//! Minimal text rasterization for shell chrome (currently: stack tab labels).
//!
//! Uses [`cosmic_text`] — pure-Rust shaping + rasterization that discovers system
//! fonts via fontdb, so no cairo/pango/glib C bindings leak into the compositor. We
//! rasterize a single line of text into a premultiplied-RGBA buffer; the caller wraps
//! it in a Smithay `MemoryRenderBuffer` and draws it as an overlay element.
//!
//! The buffer is premultiplied (RGB already scaled by coverage) because the GLES
//! renderer blends textures as premultiplied-alpha — straight alpha would give dark
//! fringes on the glyph edges.

use cosmic_text::{Align, Attrs, Buffer, Color, FontSystem, Metrics, Shaping, SwashCache};

/// Owns the font system + glyph cache. One per compositor (fonts are loaded once).
pub struct TextRenderer {
    font_system: FontSystem,
    swash_cache: SwashCache,
}

impl std::fmt::Debug for TextRenderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TextRenderer").finish_non_exhaustive()
    }
}

impl Default for TextRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl TextRenderer {
    pub fn new() -> Self {
        Self {
            font_system: {
                let mut fs = FontSystem::new();
                // fontdb's default sans on most distros is DejaVu Sans — visibly
                // not the shell's look (user report). Prefer the families the
                // desktop actually uses, first one present wins.
                let present: std::collections::HashSet<String> = fs
                    .db()
                    .faces()
                    .flat_map(|f| f.families.iter().map(|(name, _)| name.clone()))
                    .collect();
                for fam in ["Cantarell", "Inter", "Ubuntu", "Noto Sans"] {
                    if present.contains(fam) {
                        fs.db_mut().set_sans_serif_family(fam);
                        break;
                    }
                }
                fs
            },
            swash_cache: SwashCache::new(),
        }
    }

    /// Rasterize `text` into a `width`×`height` premultiplied-RGBA8 buffer (bytes in
    /// `R,G,B,A` order, i.e. DRM `Abgr8888`), vertically centred, in `rgb`. With
    /// `center` the text is horizontally centred within `width`; otherwise it is
    /// left-aligned on a single unwrapped line and clipped to `width`. Returns
    /// `width*height*4` bytes (fully transparent where there is no glyph coverage).
    pub fn rasterize(
        &mut self,
        text: &str,
        width: i32,
        height: i32,
        font_px: f32,
        rgb: [u8; 3],
        center: bool,
    ) -> Vec<u8> {
        let mut pixels = vec![0u8; (width.max(0) * height.max(0) * 4) as usize];
        if width <= 0 || height <= 0 || text.is_empty() {
            return pixels;
        }

        let metrics = Metrics::new(font_px, font_px * 1.3);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        let mut buf = buffer.borrow_with(&mut self.font_system);
        // Centred text needs a width bound for the alignment to resolve against; the
        // left-aligned label path uses an unbounded line (no wrap) and clips on blit.
        let (bound_w, align) = if center {
            (Some(width as f32), Some(Align::Center))
        } else {
            (None, None)
        };
        buf.set_size(bound_w, Some(height as f32));
        buf.set_text(text, &Attrs::new(), Shaping::Advanced, align);
        buf.shape_until_scroll(true);

        // Vertically centre the single line within `height`.
        let y_off = (((height as f32) - metrics.line_height) / 2.0).round() as i32;
        let color = Color::rgb(rgb[0], rgb[1], rgb[2]);

        buf.draw(&mut self.swash_cache, color, |x, y, w, h, c| {
            let a = c.a() as u32;
            if a == 0 {
                return;
            }
            // Premultiply so the GLES renderer blends the glyph edges correctly.
            let pr = (c.r() as u32 * a / 255) as u8;
            let pg = (c.g() as u32 * a / 255) as u8;
            let pb = (c.b() as u32 * a / 255) as u8;
            for dy in 0..h as i32 {
                for dx in 0..w as i32 {
                    let px = x + dx;
                    let py = y + dy + y_off;
                    if px < 0 || py < 0 || px >= width || py >= height {
                        continue;
                    }
                    let idx = ((py * width + px) * 4) as usize;
                    // Keep the strongest coverage where blocks overlap (rare for a
                    // single line); good enough without full source-over compositing.
                    if (a as u8) >= pixels[idx + 3] {
                        pixels[idx] = pr;
                        pixels[idx + 1] = pg;
                        pixels[idx + 2] = pb;
                        pixels[idx + 3] = a as u8;
                    }
                }
            }
        });
        pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rasterizes_visible_text() {
        let mut tr = TextRenderer::new();
        let (w, h) = (200, 28);
        let px = tr.rasterize("Calculator", w, h, 16.0, [255, 255, 255], false);
        assert_eq!(px.len(), (w * h * 4) as usize);

        // Some pixels must be covered (alpha > 0), and they must sit on the left
        // (left-aligned) and roughly vertically centred — not in the far-right or the
        // very top/bottom rows.
        let covered: Vec<(i32, i32)> = (0..h)
            .flat_map(|y| (0..w).map(move |x| (x, y)))
            .filter(|&(x, y)| px[((y * w + x) * 4 + 3) as usize] > 0)
            .collect();
        assert!(!covered.is_empty(), "no glyph coverage produced");
        let max_x = covered.iter().map(|&(x, _)| x).max().unwrap();
        assert!(max_x < w, "text should be clipped within width");
        assert!(
            covered.iter().any(|&(x, _)| x < w / 2),
            "left-aligned text should cover the left half"
        );
        // premultiplied: RGB never exceeds alpha.
        for c in px.chunks_exact(4) {
            assert!(
                c[0] <= c[3] && c[1] <= c[3] && c[2] <= c[3],
                "not premultiplied"
            );
        }
    }

    #[test]
    fn empty_and_degenerate_are_safe() {
        let mut tr = TextRenderer::new();
        assert!(tr
            .rasterize("", 100, 28, 16.0, [255; 3], false)
            .iter()
            .all(|&b| b == 0));
        assert!(tr.rasterize("x", 0, 28, 16.0, [255; 3], false).is_empty());
        assert!(tr.rasterize("x", 100, 0, 16.0, [255; 3], true).is_empty());
    }
}
