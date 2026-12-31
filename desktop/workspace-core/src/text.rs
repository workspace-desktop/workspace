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

use cosmic_text::{
    Align, Attrs, Buffer, Color, Ellipsize, EllipsizeHeightLimit, Family, FontSystem, Metrics,
    Shaping, SwashCache, SwashContent, Weight, Wrap,
};

/// Reset the internal glyph raster cache after this many rasterize calls so
/// long sessions do not grow SwashCache memory without bound. Callers cache
/// their own `MemoryRenderBuffer`s for visible chrome.
const SWASH_RESET_EVERY: u32 = 256;

/// Owns the font system and glyph cache. One per compositor; fonts load once.
pub struct TextRenderer {
    font_system: FontSystem,
    swash_cache: SwashCache,
    raster_ops: u32,
    system_fonts_loaded: bool,
}

/// Common paths for the preferred UI sans families, in the same priority order
/// as [`select_preferred_sans`]. Used by [`TextRenderer::new_single_sans`] so
/// short-lived clients such as `workspace-lock` avoid scanning hundreds of system
/// fonts at startup.
const SINGLE_SANS_PATHS: &[&str] = &[
    "/usr/share/fonts/Adwaita/AdwaitaSans-Regular.ttf",
    "/usr/share/fonts/truetype/adwaita/AdwaitaSans-Regular.ttf",
    "/usr/share/fonts/cantarell/Cantarell-VF.otf",
    "/usr/share/fonts/cantarell/Cantarell-Regular.otf",
    "/usr/share/fonts/OTF/Cantarell-Regular.otf",
    "/usr/share/fonts/inter/Inter-Regular.otf",
    "/usr/share/fonts/inter/InterVariable.ttf",
    "/usr/share/fonts/truetype/ubuntu/Ubuntu-R.ttf",
    "/usr/share/fonts/ubuntu/Ubuntu-R.ttf",
    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/TTF/DejaVuSans.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
];

fn select_preferred_sans(db: &mut cosmic_text::fontdb::Database) {
    // fontdb's default sans on most distros is DejaVu Sans. Prefer the
    // families the desktop actually uses, first one present wins.
    let present: std::collections::HashSet<String> = db
        .faces()
        .flat_map(|f| f.families.iter().map(|(name, _)| name.clone()))
        .collect();
    // Adwaita Sans is GTK's default UI font since GNOME 48, so text the
    // Core draws next to GTK chrome comes out in the same face.
    for fam in ["Adwaita Sans", "Cantarell", "Inter", "Ubuntu", "Noto Sans"] {
        if present.contains(fam) {
            db.set_sans_serif_family(fam);
            break;
        }
    }
}

fn locale_tag() -> String {
    for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(var) {
            let base = val.split('.').next().unwrap_or("");
            let base = base.split('@').next().unwrap_or("");
            if !base.is_empty() && base != "C" && base != "POSIX" {
                return base.replace('_', "-");
            }
        }
    }
    "en-US".to_string()
}

fn has_missing_glyph(buffer: &Buffer) -> bool {
    buffer
        .layout_runs()
        .any(|r| r.glyphs.iter().any(|g| g.glyph_id == 0))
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
                select_preferred_sans(fs.db_mut());
                fs
            },
            swash_cache: SwashCache::new(),
            raster_ops: 0,
            system_fonts_loaded: true,
        }
    }

    /// Load only the first matching UI sans font file instead of scanning every
    /// installed font directory. Falls back to loading all system fonts on
    /// demand if any shaped text hits a missing glyph, or immediately if none
    /// of the standard paths exist.
    pub fn new_single_sans() -> Self {
        for path in SINGLE_SANS_PATHS {
            let mut db = cosmic_text::fontdb::Database::new();
            if db.load_font_file(path).is_ok() {
                let family = db
                    .faces()
                    .next()
                    .and_then(|f| f.families.first().map(|(name, _)| name.clone()));
                if let Some(family) = family {
                    db.set_sans_serif_family(family);
                    return Self {
                        font_system: FontSystem::new_with_locale_and_db(locale_tag(), db),
                        swash_cache: SwashCache::new(),
                        raster_ops: 0,
                        system_fonts_loaded: false,
                    };
                }
            }
        }
        Self::new()
    }

    /// A renderer that holds the UI font itself in memory instead of a mapping of
    /// its file. When memory is full, Linux drops mapped files first, and text
    /// would wait for the disk. `fonts` comes from [`Self::clone_db`], and its
    /// other fonts still draw what this one cannot.
    pub(crate) fn resident(fonts: (String, cosmic_text::fontdb::Database)) -> Self {
        use cosmic_text::fontdb::{Query, Source};
        let (locale, mut db) = fonts;
        let ui = Query {
            families: &[Family::SansSerif],
            ..Query::default()
        };
        let file = db.query(&ui).and_then(|id| match db.face_source(id)?.0 {
            Source::File(path) | Source::SharedFile(path, _) => Some(path),
            Source::Binary(_) => None,
        });
        if let Some((path, data)) = file.and_then(|p| Some((p.clone(), std::fs::read(p).ok()?))) {
            let mapped: Vec<_> = db
                .faces()
                .filter(|f| match &f.source {
                    Source::File(p) | Source::SharedFile(p, _) => *p == path,
                    Source::Binary(_) => false,
                })
                .map(|f| f.id)
                .collect();
            for id in mapped {
                db.remove_face(id);
            }
            db.load_font_source(Source::Binary(std::sync::Arc::new(data)));
        }
        Self {
            font_system: FontSystem::new_with_locale_and_db(locale, db),
            swash_cache: SwashCache::new(),
            raster_ops: 0,
            system_fonts_loaded: true,
        }
    }

    fn load_system_fonts(&mut self) {
        if self.system_fonts_loaded {
            return;
        }
        self.font_system.db_mut().load_system_fonts();
        select_preferred_sans(self.font_system.db_mut());
        self.system_fonts_loaded = true;
    }

    /// Drop cached rasterized glyphs from `SwashCache`. Callers that keep
    /// visible text on screen hold their own `MemoryRenderBuffer`s.
    pub fn clear_cache(&mut self) {
        self.swash_cache = SwashCache::new();
        self.raster_ops = 0;
    }

    /// Every raster adds glyphs. The cache starts over now and then, or window titles
    /// could fill it without end.
    fn count_raster(&mut self) {
        self.raster_ops = self.raster_ops.wrapping_add(1);
        if self.raster_ops >= SWASH_RESET_EVERY {
            self.clear_cache();
        }
    }

    pub(crate) fn clone_db(&self) -> (String, cosmic_text::fontdb::Database) {
        (
            self.font_system.locale().to_owned(),
            self.font_system.db().clone(),
        )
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
        self.count_raster();

        let metrics = Metrics::new(font_px, font_px * 1.3);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        // Centred text needs a width bound for the alignment to resolve against; the
        // left-aligned label path uses an unbounded line (no wrap) and clips on blit.
        let (bound_w, align) = if center {
            (Some(width as f32), Some(Align::Center))
        } else {
            (None, None)
        };
        {
            let mut buf = buffer.borrow_with(&mut self.font_system);
            buf.set_size(bound_w, Some(height as f32));
            buf.set_text(text, &Attrs::new(), Shaping::Advanced, align);
            buf.shape_until_scroll(true);
        }
        if !self.system_fonts_loaded && has_missing_glyph(&buffer) {
            self.load_system_fonts();
            let mut buf = buffer.borrow_with(&mut self.font_system);
            buf.set_text(text, &Attrs::new(), Shaping::Advanced, align);
            buf.shape_until_scroll(true);
        }

        let y_off = (((height as f32) - metrics.line_height) / 2.0).round() as i32;
        let color = Color::rgb(rgb[0], rgb[1], rgb[2]);

        let mut buf = buffer.borrow_with(&mut self.font_system);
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

    /// Rasterize `text` directly onto an existing premultiplied-RGBA8 surface
    /// (`dst_w` x `dst_h`) at vertical offset `dst_y`, avoiding a temporary
    /// per-label buffer allocation and full-strip alpha blend.
    #[allow(clippy::too_many_arguments)]
    pub fn rasterize_onto(
        &mut self,
        text: &str,
        dst: &mut [u8],
        dst_w: i32,
        dst_h: i32,
        dst_y: i32,
        width: i32,
        height: i32,
        font_px: f32,
        rgb: [u8; 3],
        center: bool,
    ) {
        if width <= 0
            || height <= 0
            || dst_w <= 0
            || dst_h <= 0
            || text.is_empty()
            || dst.len() < (dst_w as usize) * (dst_h as usize) * 4
        {
            return;
        }
        self.count_raster();

        let metrics = Metrics::new(font_px, font_px * 1.3);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        let (bound_w, align) = if center {
            (Some(width as f32), Some(Align::Center))
        } else {
            (None, None)
        };
        {
            let mut buf = buffer.borrow_with(&mut self.font_system);
            buf.set_size(bound_w, Some(height as f32));
            buf.set_text(text, &Attrs::new(), Shaping::Advanced, align);
            buf.shape_until_scroll(true);
        }
        if !self.system_fonts_loaded && has_missing_glyph(&buffer) {
            self.load_system_fonts();
            let mut buf = buffer.borrow_with(&mut self.font_system);
            buf.set_text(text, &Attrs::new(), Shaping::Advanced, align);
            buf.shape_until_scroll(true);
        }

        let y_off = (((height as f32) - metrics.line_height) / 2.0).round() as i32;
        let color = Color::rgb(rgb[0], rgb[1], rgb[2]);

        let mut buf = buffer.borrow_with(&mut self.font_system);
        buf.draw(&mut self.swash_cache, color, |x, y, w, h, c| {
            let a = c.a() as u32;
            if a == 0 {
                return;
            }
            let pr = c.r() as u32 * a / 255;
            let pg = c.g() as u32 * a / 255;
            let pb = c.b() as u32 * a / 255;
            let inv = 255 - a;
            for dy in 0..h as i32 {
                let ly = y + dy + y_off;
                if ly < 0 || ly >= height {
                    continue;
                }
                let py = dst_y + ly;
                if py < 0 || py >= dst_h {
                    continue;
                }
                let row = (py * dst_w) as usize;
                for dx in 0..w as i32 {
                    let px = x + dx;
                    if px < 0 || px >= width || px >= dst_w {
                        continue;
                    }
                    let idx = (row + px as usize) * 4;
                    let da = u32::from(dst[idx + 3]);
                    if da == 0 {
                        dst[idx] = pr as u8;
                        dst[idx + 1] = pg as u8;
                        dst[idx + 2] = pb as u8;
                        dst[idx + 3] = a as u8;
                    } else {
                        dst[idx] = (pr + (u32::from(dst[idx]) * inv + 127) / 255).min(255) as u8;
                        dst[idx + 1] =
                            (pg + (u32::from(dst[idx + 1]) * inv + 127) / 255).min(255) as u8;
                        dst[idx + 2] =
                            (pb + (u32::from(dst[idx + 2]) * inv + 127) / 255).min(255) as u8;
                        dst[idx + 3] = (a + (da * inv + 127) / 255).min(255) as u8;
                    }
                }
            }
        });
    }

    /// Shape a single line of text within `max_width` pixels, ending with an
    /// ellipsis when it overflows, and rasterize it into a tightly fitted
    /// `used_w` by `height` premultiplied RGBA8 buffer. Returns `(0, Vec::new())`
    /// when nothing can be drawn.
    pub fn rasterize_ellipsized(
        &mut self,
        text: &str,
        max_width: i32,
        height: i32,
        font_px: f32,
        rgb: [u8; 3],
    ) -> (i32, Vec<u8>) {
        self.rasterize_weighted(text, max_width, height, font_px, rgb, Weight::NORMAL)
    }

    /// [`Self::rasterize_ellipsized`] in another weight.
    pub(crate) fn rasterize_weighted(
        &mut self,
        text: &str,
        max_width: i32,
        height: i32,
        font_px: f32,
        rgb: [u8; 3],
        weight: Weight,
    ) -> (i32, Vec<u8>) {
        let Some((metrics, mut buffer, used_w)) =
            self.shape_ellipsized(text, max_width, height, font_px, weight)
        else {
            return (0, Vec::new());
        };
        self.count_raster();
        let mut buf = buffer.borrow_with(&mut self.font_system);
        let mut pixels = vec![0u8; (used_w * height * 4) as usize];
        let y_off = (((height as f32) - metrics.line_height) / 2.0).round() as i32;
        let color = Color::rgb(rgb[0], rgb[1], rgb[2]);

        buf.draw(&mut self.swash_cache, color, |x, y, w, h, c| {
            let a = c.a() as u32;
            if a == 0 {
                return;
            }
            let pr = (c.r() as u32 * a / 255) as u8;
            let pg = (c.g() as u32 * a / 255) as u8;
            let pb = (c.b() as u32 * a / 255) as u8;
            for dy in 0..h as i32 {
                for dx in 0..w as i32 {
                    let px = x + dx;
                    let py = y + dy + y_off;
                    if px < 0 || py < 0 || px >= used_w || py >= height {
                        continue;
                    }
                    let idx = ((py * used_w + px) * 4) as usize;
                    if (a as u8) >= pixels[idx + 3] {
                        pixels[idx] = pr;
                        pixels[idx + 1] = pg;
                        pixels[idx + 2] = pb;
                        pixels[idx + 3] = a as u8;
                    }
                }
            }
        });
        (used_w, pixels)
    }

    fn shape_ellipsized(
        &mut self,
        text: &str,
        max_width: i32,
        height: i32,
        font_px: f32,
        weight: Weight,
    ) -> Option<(Metrics, Buffer, i32)> {
        if max_width <= 0 || height <= 0 {
            return None;
        }
        // Normalize hard line breaks before shaping so measurement and painting
        // always operate on a single line even when height fits multiple lines.
        let single: std::borrow::Cow<'_, str> = if text.contains(['\n', '\r']) {
            std::borrow::Cow::Owned(text.replace(['\r', '\n'], " "))
        } else {
            std::borrow::Cow::Borrowed(text)
        };
        if single.trim().is_empty() {
            return None;
        }

        let metrics = Metrics::new(font_px, font_px * 1.3);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        {
            let mut buf = buffer.borrow_with(&mut self.font_system);
            buf.set_wrap(Wrap::None);
            buf.set_ellipsize(Ellipsize::End(EllipsizeHeightLimit::Lines(1)));
            buf.set_size(Some(max_width as f32), Some(height as f32));
            // Force left alignment so RTL runs also start at x=0 inside the tight
            // `used_w` raster before callers centre it inside a pill.
            buf.set_text(
                single.as_ref(),
                &Attrs::new().weight(weight),
                Shaping::Advanced,
                Some(Align::Left),
            );
            buf.shape_until_scroll(true);
        }

        let line_w = buffer.layout_runs().next().map(|r| r.line_w).unwrap_or(0.0);
        if !line_w.is_finite() || line_w <= 0.0 {
            return None;
        }
        let used_w = ((line_w.ceil() as i32) + 1).clamp(1, max_width);
        Some((metrics, buffer, used_w))
    }

    /// The advance width of `text` on one unwrapped line at `font_px`, in the
    /// same units [`Self::rasterize`] draws in. 0 for empty text.
    pub fn measure(&mut self, text: &str, font_px: f32) -> f32 {
        if text.is_empty() || !font_px.is_finite() || font_px <= 0.0 {
            return 0.0;
        }
        let metrics = Metrics::new(font_px, font_px * 1.3);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        let mut buf = buffer.borrow_with(&mut self.font_system);
        buf.set_size(None, None);
        buf.set_text(text, &Attrs::new(), Shaping::Advanced, None);
        buf.shape_until_scroll(true);
        buf.layout_runs().map(|r| r.line_w).fold(0.0, f32::max)
    }
}

/// One shaped glyph as a coverage mask, for callers that move glyphs one by
/// one (the session intro). Positions are in pixels from the run's origin:
/// x from the pen start, y from the top of the line.
#[derive(Debug, Clone)]
pub struct GlyphMask {
    /// Where the pen stood for this glyph.
    pub pen_x: f32,
    /// The glyph's advance.
    pub advance: f32,
    /// The mask's top-left corner.
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    /// `w * h` coverage bytes, row by row.
    pub alpha: Vec<u8>,
}

/// A single line of text shaped and rasterized glyph by glyph.
#[derive(Debug, Clone)]
pub struct GlyphRun {
    /// The total advance, the line's logical width.
    pub width: f32,
    /// Ascent plus descent, the line's logical height.
    pub height: f32,
    pub glyphs: Vec<GlyphMask>,
}

impl TextRenderer {
    /// Shape `text` on one line at `font_px` and rasterize every glyph into its
    /// own coverage mask. `family` is tried first, then the default sans. The
    /// masks bypass the glyph cache: large one-off sizes would otherwise stay
    /// in it for the life of the compositor.
    pub fn glyph_run(
        &mut self,
        text: &str,
        font_px: f32,
        family: &str,
        weight: Weight,
    ) -> GlyphRun {
        let mut run = GlyphRun {
            width: 0.0,
            height: 0.0,
            glyphs: Vec::new(),
        };
        if text.is_empty() || !(font_px.is_finite() && font_px > 0.0) {
            return run;
        }
        let has_family = self
            .font_system
            .db()
            .faces()
            .any(|f| f.families.iter().any(|(name, _)| name == family));
        let attrs = if has_family {
            Attrs::new().family(Family::Name(family)).weight(weight)
        } else {
            Attrs::new().weight(weight)
        };
        let metrics = Metrics::new(font_px, font_px * 1.3);
        let mut buffer = Buffer::new(&mut self.font_system, metrics);
        let (line_w, glyphs) = {
            let mut buf = buffer.borrow_with(&mut self.font_system);
            buf.set_size(None, None);
            buf.set_text(text, &attrs, Shaping::Advanced, None);
            buf.shape_until_scroll(true);
            let Some(line) = buf.layout_runs().next() else {
                return run;
            };
            let glyphs: Vec<_> = line
                .glyphs
                .iter()
                .map(|g| {
                    (
                        g.x,
                        g.w,
                        g.font_id,
                        g.font_weight,
                        g.physical((0.0, 0.0), 1.0),
                    )
                })
                .collect();
            (line.line_w, glyphs)
        };
        // The line box from the font's own ascent and descent, as Pango
        // measures it; the run's line height is only the metrics we asked for.
        let (ascent, descent) = glyphs
            .first()
            .and_then(|&(_, _, id, weight, _)| self.font_system.get_font(id, weight))
            .map(|font| {
                let m = font.as_swash().metrics(&[]);
                let per_px = font_px / f32::from(m.units_per_em.max(1));
                (m.ascent * per_px, m.descent.abs() * per_px)
            })
            .unwrap_or((font_px * 0.95, font_px * 0.25));
        // Glyph images hang from the baseline, which sits `ascent` below the
        // top of the line box.
        let baseline = ascent.round() as i32;
        run.width = line_w;
        run.height = ascent + descent;
        for (pen_x, advance, _, _, phys) in glyphs {
            let Some(img) = self
                .swash_cache
                .get_image_uncached(&mut self.font_system, phys.cache_key)
            else {
                continue;
            };
            let (w, h) = (img.placement.width, img.placement.height);
            let alpha: Vec<u8> = match img.content {
                SwashContent::Mask => img.data,
                SwashContent::Color => img.data.chunks_exact(4).map(|p| p[3]).collect(),
                // Each pixel holds three coverages; their mean is the grey one.
                SwashContent::SubpixelMask => img
                    .data
                    .chunks_exact(4)
                    .map(|p| ((u16::from(p[0]) + u16::from(p[1]) + u16::from(p[2])) / 3) as u8)
                    .collect(),
            };
            if alpha.len() != (w * h) as usize {
                continue;
            }
            run.glyphs.push(GlyphMask {
                pen_x,
                advance,
                x: phys.x + img.placement.left,
                y: baseline + phys.y - img.placement.top,
                w,
                h,
                alpha,
            });
        }
        run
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
        assert_eq!(
            tr.rasterize_ellipsized("", 100, 24, 13.0, [255; 3]),
            (0, Vec::new())
        );
        assert_eq!(
            tr.rasterize_ellipsized("   ", 100, 24, 13.0, [255; 3]),
            (0, Vec::new())
        );
        assert_eq!(
            tr.rasterize_ellipsized("Files", 0, 24, 13.0, [255; 3]),
            (0, Vec::new())
        );
        assert_eq!(
            tr.rasterize_ellipsized("Files", 100, 0, 13.0, [255; 3]),
            (0, Vec::new())
        );
    }

    #[test]
    fn ellipsized_text_fits_tightly_and_truncates_long_labels() {
        let mut tr = TextRenderer::new();
        let (short_w, short_px) = tr.rasterize_ellipsized("Files", 240, 24, 13.0, [242, 244, 247]);
        assert!(
            short_w > 0 && short_w < 200,
            "short text fits tightly: {short_w}"
        );
        assert_eq!(short_px.len(), (short_w * 24 * 4) as usize);
        assert!(
            short_px.chunks_exact(4).any(|c| c[3] > 0),
            "draws visible glyphs"
        );
        for c in short_px.chunks_exact(4) {
            assert!(
                c[0] <= c[3] && c[1] <= c[3] && c[2] <= c[3],
                "not premultiplied"
            );
        }

        let long = "Workspace Settings and a Very Long Window Title That Must Ellipsize Cleanly";
        let (long_w, long_px) = tr.rasterize_ellipsized(long, 110, 24, 13.0, [242, 244, 247]);
        assert!(
            long_w > 0 && long_w <= 110,
            "long text stays within max width: {long_w}"
        );
        assert_eq!(long_px.len(), (long_w * 24 * 4) as usize);
        assert!(
            long_px.chunks_exact(4).any(|c| c[3] > 0),
            "draws visible truncated glyphs"
        );
        for c in long_px.chunks_exact(4) {
            assert!(
                c[0] <= c[3] && c[1] <= c[3] && c[2] <= c[3],
                "not premultiplied"
            );
        }

        // Verify shaping emits an ellipsis for overflowing text and omits it
        // for text that already fits.
        let (_, short_buf, _) = tr
            .shape_ellipsized("Files", 240, 24, 13.0, Weight::NORMAL)
            .unwrap();
        let short_has_ellipsis = short_buf.layout_runs().any(|r| {
            r.text.contains('\u{2026}')
                || r.glyphs
                    .iter()
                    .any(|g| g.glyph_id != 0 && r.text.get(g.start..g.end) == Some("..."))
        });
        assert!(!short_has_ellipsis, "short label must not ellipsize");

        let (_, long_buf, _) = tr
            .shape_ellipsized(long, 110, 24, 13.0, Weight::NORMAL)
            .unwrap();
        let long_runs: Vec<_> = long_buf.layout_runs().collect();
        assert_eq!(long_runs.len(), 1);
        assert!(
            long_runs[0].text.len() > long_runs[0].glyphs.last().map(|g| g.end).unwrap_or(0)
                || long_runs[0].glyphs.iter().any(|g| g.start == g.end),
            "overflowing label must shape an ellipsis glyph rather than all input characters"
        );

        // Hard line breaks stay on one shaped line even on a tall canvas.
        let (_, multiline_buf, multi_w) = tr
            .shape_ellipsized("A\nB", 200, 100, 13.0, Weight::NORMAL)
            .unwrap();
        assert_eq!(multiline_buf.layout_runs().count(), 1);
        let (_, spaced_buf, spaced_w) = tr
            .shape_ellipsized("A B", 200, 100, 13.0, Weight::NORMAL)
            .unwrap();
        assert_eq!(spaced_buf.layout_runs().count(), 1);
        assert_eq!(multi_w, spaced_w);

        // Short RTL text must render visible glyphs inside the tight raster
        // instead of right-aligning past `used_w`.
        for rtl in ["שלום", "مرحبا"] {
            let (rw, rpx) = tr.rasterize_ellipsized(rtl, 240, 24, 13.0, [242, 244, 247]);
            assert!(rw > 0 && rw < 200, "rtl {rtl} fits tightly: {rw}");
            assert!(
                rpx.chunks_exact(4).any(|c| c[3] > 0),
                "rtl {rtl} must cover visible pixels inside used_w={rw}"
            );
        }
    }

    #[test]
    fn swash_cache_resets_cleanly_and_keeps_drawing() {
        let mut tr = TextRenderer::new();
        for _ in 0..SWASH_RESET_EVERY {
            let _ = tr.rasterize("A", 32, 24, 14.0, [255; 3], false);
        }
        assert_eq!(tr.raster_ops, 0);
        let px = tr.rasterize("B", 32, 24, 14.0, [255; 3], false);
        assert!(px.chunks_exact(4).any(|c| c[3] > 0));
        tr.clear_cache();
        assert_eq!(tr.raster_ops, 0);
        // Window titles count as well.
        let _ = tr.rasterize_ellipsized("title", 64, 24, 14.0, [255; 3]);
        assert_eq!(tr.raster_ops, 1);
    }

    #[test]
    fn measure_grows_with_the_text() {
        let mut tr = TextRenderer::new();
        assert_eq!(tr.measure("", 15.0), 0.0);
        assert_eq!(tr.measure("x", f32::NAN), 0.0);
        let short = tr.measure("fi", 15.0);
        let long = tr.measure("files and folders", 15.0);
        assert!(short > 0.0 && long > short, "{short} vs {long}");
        // Twice the font size is about twice as wide.
        let double = tr.measure("files and folders", 30.0);
        assert!((double / long - 2.0).abs() < 0.15, "{long} vs {double}");
    }
    #[test]
    fn glyph_run_gives_one_mask_per_letter_inside_the_line_box() {
        let mut tr = TextRenderer::new();
        let run = tr.glyph_run("Workspace", 64.0, "Cantarell", Weight::LIGHT);
        assert_eq!(run.glyphs.len(), 9);
        assert!(run.width > 64.0 * 3.0 && run.height > 64.0);
        let mut last = -1.0;
        for g in &run.glyphs {
            assert!(g.pen_x > last, "pens go left to right");
            last = g.pen_x;
            assert_eq!(g.alpha.len(), (g.w * g.h) as usize);
            assert!(g.alpha.iter().any(|&a| a > 0));
            assert!(
                g.y >= -2 && (g.y + g.h as i32) as f32 <= run.height + 2.0,
                "inside the line box"
            );
        }
        // The weight reaches the rasterizer: Light strokes cover less than Bold.
        let ink = |r: &GlyphRun| {
            r.glyphs
                .iter()
                .flat_map(|g| &g.alpha)
                .map(|&a| u64::from(a))
                .sum::<u64>()
        };
        let bold = tr.glyph_run("Workspace", 64.0, "Cantarell", Weight::BOLD);
        assert!(
            ink(&run) < ink(&bold),
            "light {} bold {}",
            ink(&run),
            ink(&bold)
        );
        assert!(tr
            .glyph_run("", 64.0, "Cantarell", Weight::LIGHT)
            .glyphs
            .is_empty());
        assert!(tr
            .glyph_run("x", f32::NAN, "Cantarell", Weight::LIGHT)
            .glyphs
            .is_empty());
    }

    #[test]
    fn single_sans_matches_full_renderer_and_falls_back_on_missing_glyphs() {
        let mut full = TextRenderer::new();
        let mut slim = TextRenderer::new_single_sans();
        // Without any of the single faces the slim renderer is the full one.
        let single = !slim.system_fonts_loaded;
        if single {
            assert!(slim.font_system.db().len() <= 2);
        }
        let a = full.rasterize("12:34 •••", 240, 48, 24.0, [255; 3], true);
        let b = slim.rasterize("12:34 •••", 240, 48, 24.0, [255; 3], true);
        assert_eq!(a, b);
        assert_eq!(slim.system_fonts_loaded, !single);

        // A script absent from the single Latin sans face triggers system font fallback.
        let cjk = slim.rasterize("日本語", 240, 48, 24.0, [255; 3], true);
        assert!(slim.system_fonts_loaded);
        assert!(cjk.chunks_exact(4).any(|p| p[3] > 0));
    }

    #[test]
    fn rasterize_onto_matches_rasterize_on_transparent_target() {
        let mut tr = TextRenderer::new_single_sans();
        let expected = tr.rasterize("Password", 200, 32, 16.0, [205; 3], true);
        let mut direct = vec![0u8; (200 * 64 * 4) as usize];
        tr.rasterize_onto(
            "Password",
            &mut direct,
            200,
            64,
            16,
            200,
            32,
            16.0,
            [205; 3],
            true,
        );
        let slice = &direct[(16 * 200 * 4) as usize..(48 * 200 * 4) as usize];
        let max_diff = expected
            .iter()
            .zip(slice.iter())
            .map(|(&a, &b)| a.abs_diff(b))
            .max()
            .unwrap();
        assert!(max_diff <= 1, "rasterize_onto differed by {max_diff}");
    }
}
