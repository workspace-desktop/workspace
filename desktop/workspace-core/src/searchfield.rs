//! The window picker's search field: what it looks like and how it is drawn.
//!
//! The app grid draws a GTK search entry in the same spot, and the two must
//! look like one control (user report: "both searches look that differently").
//! Both read their sizes and colours from `workspace-theme/search-field.json`: this
//! file compiles it in, the grid turns it into CSS (`workspace-theme/search-field.js`).
//!
//! The field is a pill with a hairline border, a magnifier on the left, the
//! query or a placeholder, a caret after the query, and while it holds a query
//! a clear icon on the right and a ring in the shell accent. Every raster is
//! made at the screen's buffer scale (rounded up), so the field is as sharp as
//! the GTK one at 125% and 150%, and kept until its size, scale or text changes.

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::memory::{
    MemoryRenderBuffer, MemoryRenderBufferRenderElement,
};
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::Kind;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::utils::{Logical, Point, Rectangle, Transform};

use crate::overview::OverviewElement;

/// The shared look, as written in the repository.
pub const TOKENS_JSON: &str = include_str!("../../workspace-theme/search-field.json");

/// The placeholder text, the same string the app grid's field shows.
pub const PLACEHOLDER: &str = "Type to search";

/// Kept rasters per kind. Screens of different scales each keep their own, so
/// two screens do not redraw them in turn every frame.
const CACHE_MAX: usize = 4;

/// The field's sizes (logical pixels) and colours.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    pub height: i32,
    pub radius: f32,
    pub pad_x: i32,
    pub icon: i32,
    pub icon_gap: i32,
    pub font_px: f32,
    pub border_w: f32,
    pub ring_w: f32,
    /// Straight (not premultiplied) RGBA, 0..1.
    pub fill: [f32; 4],
    pub border: [f32; 4],
    pub text: [u8; 3],
    pub placeholder: [u8; 3],
    pub icon_rgb: [u8; 3],
}

impl Default for Look {
    /// The dark mode look: the same values as `search-field.json` and
    /// search-field.js.
    fn default() -> Self {
        Self {
            height: 36,
            radius: 18.0,
            pad_x: 12,
            icon: 16,
            icon_gap: 8,
            font_px: 15.0,
            border_w: 1.0,
            ring_w: 2.0,
            fill: [1.0, 1.0, 1.0, 0.10],
            border: [1.0, 1.0, 1.0, 0.08],
            text: [230, 232, 238],
            placeholder: [154, 160, 171],
            icon_rgb: [170, 176, 187],
        }
    }
}

impl Look {
    /// The light mode look: the dark one's sizes with the colours of the
    /// file's `light` set.
    pub fn light() -> Self {
        Self {
            fill: [1.0, 1.0, 1.0, 0.70],
            border: [0.0, 0.0, 0.0, 0.12],
            text: [28, 30, 34],
            placeholder: [84, 88, 96],
            icon_rgb: [72, 76, 84],
            ..Self::default()
        }
    }

    fn defaults(dark: bool) -> Self {
        if dark {
            Self::default()
        } else {
            Self::light()
        }
    }
}

/// A colour from the JSON: `[r, g, b]` or `[r, g, b, a]`, channels 0..=255 and
/// alpha 0..=1. `None` for anything else.
fn json_color(v: Option<&serde_json::Value>) -> Option<[f32; 4]> {
    let a = v?.as_array()?;
    if a.len() != 3 && a.len() != 4 {
        return None;
    }
    let num = |i: usize, max: f64| {
        a.get(i)?
            .as_f64()
            .filter(|x| x.is_finite() && (0.0..=max).contains(x))
    };
    let alpha = if a.len() == 4 { num(3, 1.0)? } else { 1.0 };
    Some([
        (num(0, 255.0)? / 255.0) as f32,
        (num(1, 255.0)? / 255.0) as f32,
        (num(2, 255.0)? / 255.0) as f32,
        alpha as f32,
    ])
}

fn rgb8(c: [f32; 4]) -> [u8; 3] {
    [0, 1, 2].map(|i| (c[i] * 255.0).round().clamp(0.0, 255.0) as u8)
}

/// The look from a `search-field.json` document for dark or light mode. The
/// sizes are the same in both; the light colours come from the `light` object.
/// A missing or invalid value takes its default, the same rule search-field.js
/// applies.
pub fn parse_look(json: &str, dark: bool) -> Look {
    let d = Look::defaults(dark);
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(json) else {
        return d;
    };
    let colors = if dark { Some(&doc) } else { doc.get("light") };
    let size = |k: &str, def: f32| {
        doc.get(k)
            .and_then(|x| x.as_f64())
            .filter(|x| x.is_finite() && (0.0..=200.0).contains(x))
            .map_or(def, |x| x as f32)
    };
    let color = |k: &str, def: [f32; 4]| json_color(colors.and_then(|c| c.get(k))).unwrap_or(def);
    let opaque = |c: [u8; 3]| {
        [
            c[0] as f32 / 255.0,
            c[1] as f32 / 255.0,
            c[2] as f32 / 255.0,
            1.0,
        ]
    };
    let height = size("height", d.height as f32).round().max(1.0);
    Look {
        height: height as i32,
        radius: size("radius", d.radius),
        pad_x: size("paddingX", d.pad_x as f32).round() as i32,
        icon: size("iconSize", d.icon as f32).round() as i32,
        icon_gap: size("iconGap", d.icon_gap as f32).round() as i32,
        font_px: size("fontPx", d.font_px).max(1.0),
        border_w: size("borderWidth", d.border_w).min(height / 2.0),
        ring_w: size("ringWidth", d.ring_w).min(height / 2.0),
        fill: color("fill", d.fill),
        border: color("border", d.border),
        text: rgb8(color("text", opaque(d.text))),
        placeholder: rgb8(color("placeholder", opaque(d.placeholder))),
        icon_rgb: rgb8(color("icon", opaque(d.icon_rgb))),
    }
}

/// The compiled-in look for the overview's mode, each parsed once.
pub fn look(dark: bool) -> &'static Look {
    static DARK: std::sync::OnceLock<Look> = std::sync::OnceLock::new();
    static LIGHT: std::sync::OnceLock<Look> = std::sync::OnceLock::new();
    let cell = if dark { &DARK } else { &LIGHT };
    cell.get_or_init(|| parse_look(TOKENS_JSON, dark))
}

/// The field's sizes, which both modes share.
pub fn sizes() -> &'static Look {
    look(true)
}

/// Where a click clears the query: the clear icon plus the padding around it,
/// the whole height of the field.
pub fn clear_rect(field: Rectangle<i32, Logical>) -> Rectangle<i32, Logical> {
    let l = sizes();
    let w = (2 * l.pad_x + l.icon).min(field.size.w).max(0);
    Rectangle::new(
        (field.loc.x + field.size.w - w, field.loc.y).into(),
        (w, field.size.h).into(),
    )
}

/// Signed distance from (`px`, `py`) to a rounded rectangle at (`x0`, `y0`)
/// sized `w`×`h` with corner radius `r`: negative inside.
fn round_rect_sdf(px: f32, py: f32, x0: f32, y0: f32, w: f32, h: f32, r: f32) -> f32 {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let qx = (px - (x0 + w / 2.0)).abs() - (w / 2.0 - r);
    let qy = (py - (y0 + h / 2.0)).abs() - (h / 2.0 - r);
    let (ox, oy) = (qx.max(0.0), qy.max(0.0));
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

/// Distance from `p` to the segment `a`-`b`.
fn segment_dist(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (bax, bay) = (b.0 - a.0, b.1 - a.1);
    let (pax, pay) = (p.0 - a.0, p.1 - a.1);
    let len2 = bax * bax + bay * bay;
    let t = if len2 > 0.0 {
        ((pax * bax + pay * bay) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (dx, dy) = (pax - bax * t, pay - bay * t);
    (dx * dx + dy * dy).sqrt()
}

/// Pixel coverage for a signed distance in pixels (1 px of antialiasing).
fn cov(sdf: f32) -> f32 {
    (0.5 - sdf).clamp(0.0, 1.0)
}

/// Premultiplied RGBA8 (`Abgr8888` byte order) of `w`×`h` pixels, `f(x, y)`
/// giving the colour and its coverage at each pixel centre.
fn raster(w: i32, h: i32, mut f: impl FnMut(f32, f32) -> ([f32; 3], f32)) -> Vec<u8> {
    let (w, h) = (w.max(1), h.max(1));
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let (rgb, a) = f(x as f32 + 0.5, y as f32 + 0.5);
            let a = a.clamp(0.0, 1.0);
            let i = ((y * w + x) * 4) as usize;
            out[i] = (rgb[0] * a * 255.0).round() as u8;
            out[i + 1] = (rgb[1] * a * 255.0).round() as u8;
            out[i + 2] = (rgb[2] * a * 255.0).round() as u8;
            out[i + 3] = (a * 255.0).round() as u8;
        }
    }
    out
}

/// The pill: `fill` under the whole shape and an inner `edge` band `edge_w`
/// wide over it, as GTK paints a background under its border. Sizes in pixels.
fn pill_rgba(w: i32, h: i32, radius: f32, edge_w: f32, fill: [f32; 4], edge: [f32; 4]) -> Vec<u8> {
    let (fw, fh) = (w as f32, h as f32);
    raster(w, h, |x, y| {
        let outer = cov(round_rect_sdf(x, y, 0.0, 0.0, fw, fh, radius));
        let inner = cov(round_rect_sdf(
            x,
            y,
            edge_w,
            edge_w,
            fw - 2.0 * edge_w,
            fh - 2.0 * edge_w,
            radius - edge_w,
        ));
        let band = (outer - inner).max(0.0) * edge[3];
        let under = outer * fill[3];
        // `edge` over `fill`, both straight colours.
        let a = band + under * (1.0 - band);
        if a <= 0.0 {
            return ([0.0; 3], 0.0);
        }
        let mix = |i: usize| (edge[i] * band + fill[i] * under * (1.0 - band)) / a;
        ([mix(0), mix(1), mix(2)], a)
    })
}

/// A magnifier glyph `px` pixels square, drawn on a 16-unit grid like the
/// symbolic icon the GTK field shows.
fn glass_rgba(px: i32, rgb: [f32; 3]) -> Vec<u8> {
    let u = px as f32 / 16.0;
    raster(px, px, |x, y| {
        let p = (x / u, y / u);
        let (cx, cy, r) = (6.5, 6.5, 5.0);
        let d = ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt();
        let ring = cov(((d - r).abs() - 0.95) * u);
        let handle = cov((segment_dist(p, (10.6, 10.6), (14.4, 14.4)) - 1.05) * u);
        (rgb, ring.max(handle))
    })
}

/// Signed distance to the convex polygon `pts` (either winding): the largest
/// distance outside any edge, negative inside. Exact near the edges, which is
/// all the antialiasing needs.
fn convex_sdf(p: (f32, f32), pts: &[(f32, f32)]) -> f32 {
    let n = pts.len() as f32;
    let c = pts
        .iter()
        .fold((0.0, 0.0), |a, q| (a.0 + q.0 / n, a.1 + q.1 / n));
    let mut d = f32::MIN;
    for (i, a) in pts.iter().enumerate() {
        let b = pts[(i + 1) % pts.len()];
        let (ex, ey) = (b.0 - a.0, b.1 - a.1);
        let len = (ex * ex + ey * ey).sqrt().max(1e-6);
        let (mut nx, mut ny) = (ey / len, -ex / len);
        // Point the normal away from the centre.
        if (c.0 - a.0) * nx + (c.1 - a.1) * ny > 0.0 {
            (nx, ny) = (-nx, -ny);
        }
        d = d.max((p.0 - a.0) * nx + (p.1 - a.1) * ny);
    }
    d
}

/// The clear icon, `px` pixels square: a tag pointing left with an X cut out,
/// the shape of the symbolic icon the GTK field shows.
fn clear_rgba(px: i32, rgb: [f32; 3]) -> Vec<u8> {
    let u = px as f32 / 16.0;
    raster(px, px, |x, y| {
        let p = (x / u, y / u);
        let body = cov(round_rect_sdf(p.0, p.1, 5.0, 2.5, 10.5, 11.0, 2.0) * u);
        let point = cov(convex_sdf(p, &[(0.75, 8.0), (6.0, 2.5), (6.0, 13.5)]) * u);
        let (cx, cy, arm) = (10.0, 8.0, 2.4);
        let a = segment_dist(p, (cx - arm, cy - arm), (cx + arm, cy + arm));
        let b = segment_dist(p, (cx + arm, cy - arm), (cx - arm, cy + arm));
        let cross = cov((a.min(b) - 0.8) * u);
        (rgb, body.max(point) * (1.0 - cross))
    })
}

/// How far (logical pixels) to move a query raster made at buffer scale
/// `bscale` so its line sits where a scale-1 raster puts it. The text renderer
/// centres the line and rounds to whole raster pixels, so a 2x raster can land
/// half a logical pixel lower; the GTK field lines up with the scale-1 one.
fn text_shift(h: i32, font_px: f32, bscale: i32) -> f64 {
    let top = |hh: f32, fs: f32| ((hh - fs * 1.3) / 2.0).round();
    let s = bscale.max(1) as f32;
    (top(h as f32, font_px) - top(h as f32 * s, font_px * s) / s) as f64
}

fn rgbf(c: [u8; 3]) -> [f32; 3] {
    c.map(|v| v as f32 / 255.0)
}

fn buffer(rgba: &[u8], px: (i32, i32), scale: i32) -> MemoryRenderBuffer {
    MemoryRenderBuffer::from_slice(rgba, Fourcc::Abgr8888, px, scale, Transform::Normal, None)
}

/// A bounded list of rasters by key: the entry for `key`, made by `make` when
/// missing, the oldest dropped past [`CACHE_MAX`].
fn cached<K: PartialEq>(
    list: &mut Vec<(K, MemoryRenderBuffer)>,
    key: K,
    make: impl FnOnce() -> MemoryRenderBuffer,
) -> &MemoryRenderBuffer {
    let i = match list.iter().position(|(k, _)| *k == key) {
        Some(i) => i,
        None => {
            if list.len() >= CACHE_MAX {
                list.remove(0);
            }
            list.push((key, make()));
            list.len() - 1
        }
    };
    &list[i].1
}

/// What a query raster was made for: text, placeholder or not, logical width,
/// buffer scale, dark mode.
type TextKey = (String, bool, i32, i32, bool);

/// A query raster with its advance width in logical pixels.
type TextEntry = (TextKey, f32, MemoryRenderBuffer);

/// The accent ring's key: width, buffer scale, colour bits.
type RingKey = (i32, i32, [u32; 3]);

/// The field's rasters and the caret, kept across frames so their render
/// element ids stay stable.
#[derive(Debug)]
pub struct Cache {
    /// The query or placeholder.
    text: Vec<TextEntry>,
    /// The pill by (width, buffer scale, dark mode).
    bg: Vec<((i32, i32, bool), MemoryRenderBuffer)>,
    /// The accent ring.
    ring: Vec<(RingKey, MemoryRenderBuffer)>,
    /// The magnifier and the clear icon by (buffer scale, dark mode).
    glass: Vec<((i32, bool), MemoryRenderBuffer)>,
    clear: Vec<((i32, bool), MemoryRenderBuffer)>,
    caret: SolidColorBuffer,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            text: Vec::new(),
            bg: Vec::new(),
            ring: Vec::new(),
            glass: Vec::new(),
            clear: Vec::new(),
            caret: SolidColorBuffer::new((0, 0), [0.0; 4]),
        }
    }
}

impl Cache {
    /// Drop the text rasters: they churn with every query, so a search session
    /// does not keep the last one's.
    pub fn clear_text(&mut self) {
        self.text.clear();
    }

    /// Drop every raster, for an overview that has settled closed. The next
    /// open draws them again.
    pub fn clear_rasters(&mut self) {
        self.text.clear();
        self.bg.clear();
        self.ring.clear();
        self.glass.clear();
        self.clear.clear();
    }
}

/// Inputs for one field drawn on one screen.
pub struct Field<'a> {
    /// Where the field is, in the screen's logical coordinates.
    pub rect: Rectangle<i32, Logical>,
    /// The query; empty shows the placeholder.
    pub query: &'a str,
    /// Draw the text and caret. False while the app grid's own field fades in
    /// over this one: two lines of text cross-fading read as double text.
    pub show_text: bool,
    pub alpha: f32,
    pub output_scale: f64,
    /// The overview's mode, which picks the colour set.
    pub dark: bool,
}

/// Push the field's elements, front to back, onto `out`.
pub fn push_elements(
    cache: &mut Cache,
    text_renderer: &mut crate::text::TextRenderer,
    renderer: &mut GlesRenderer,
    field: Field<'_>,
    out: &mut Vec<OverviewElement>,
) {
    let dark = field.dark;
    let l = look(dark);
    let oscale = field.output_scale;
    let bscale = oscale.ceil().clamp(1.0, 4.0) as i32;
    let (x, y, w, h) = (
        field.rect.loc.x,
        field.rect.loc.y,
        field.rect.size.w.max(1),
        field.rect.size.h.max(1),
    );
    let has_query = !field.query.is_empty();
    let icon_y = y + (h - l.icon) / 2;
    let text_x = x + l.pad_x + l.icon + l.icon_gap;
    let text_end = x + w - l.pad_x - if has_query { l.icon + l.icon_gap } else { 0 };
    let text_w = (text_end - text_x).max(1);
    let alpha = Some(field.alpha);

    let mut push = |buf: &MemoryRenderBuffer, at: (f64, f64), out: &mut Vec<OverviewElement>| {
        if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            Point::<f64, Logical>::from(at).to_physical_precise_round(oscale),
            buf,
            alpha,
            None,
            None,
            Kind::Unspecified,
        ) {
            out.push(OverviewElement::Text(e));
        }
    };

    if field.show_text {
        let shown = if has_query { field.query } else { PLACEHOLDER };
        // Compared in place: no key string is built on the frames that hit.
        let hit = cache.text.iter().position(|((t, p, tw, s, d), _, _)| {
            t == shown && *p != has_query && *tw == text_w && *s == bscale && *d == dark
        });
        let i = match hit {
            Some(i) => i,
            None => {
                let key: TextKey = (shown.to_string(), !has_query, text_w, bscale, dark);
                // One query raster per (width, scale), so each screen keeps its
                // own: the old text for this screen's field is done.
                cache
                    .text
                    .retain(|((_, _, tw, s, _), _, _)| (*tw, *s) != (text_w, bscale));
                if cache.text.len() >= CACHE_MAX {
                    cache.text.remove(0);
                }
                let rgb = if has_query { l.text } else { l.placeholder };
                let rgba = text_renderer.rasterize(
                    shown,
                    text_w * bscale,
                    h * bscale,
                    l.font_px * bscale as f32,
                    rgb,
                    false,
                );
                let advance =
                    text_renderer.measure(shown, l.font_px * bscale as f32) / bscale as f32;
                cache.text.push((
                    key,
                    advance,
                    buffer(&rgba, (text_w * bscale, h * bscale), bscale),
                ));
                cache.text.len() - 1
            }
        };
        // The caret after the query, or at the start before the placeholder:
        // the field takes the typing as soon as it shows, and the GTK one is
        // focused when the grid opens. GTK blinks its caret for the first few
        // seconds; this one stays drawn, so no timer runs.
        let advance = if has_query { cache.text[i].1 } else { 0.0 };
        let caret_h = (l.font_px * 1.2).round() as i32;
        let caret_x = text_x + (advance.round() as i32).min(text_w - 1);
        let c = l.text;
        cache.caret.update(
            (1, caret_h),
            [
                c[0] as f32 / 255.0,
                c[1] as f32 / 255.0,
                c[2] as f32 / 255.0,
                1.0,
            ],
        );
        out.push(OverviewElement::Chrome(
            SolidColorRenderElement::from_buffer(
                &cache.caret,
                Point::<i32, Logical>::from((caret_x, y + (h - caret_h) / 2))
                    .to_physical_precise_round(oscale),
                oscale,
                field.alpha,
                Kind::Unspecified,
            ),
        ));
        push(
            &cache.text[i].2,
            (text_x as f64, y as f64 + text_shift(h, l.font_px, bscale)),
            out,
        );
    }

    let icon_px = l.icon * bscale;
    if has_query {
        let buf = cached(&mut cache.clear, (bscale, dark), || {
            buffer(
                &clear_rgba(icon_px, rgbf(l.icon_rgb)),
                (icon_px, icon_px),
                bscale,
            )
        });
        push(buf, ((x + w - l.pad_x - l.icon) as f64, icon_y as f64), out);
    }
    let buf = cached(&mut cache.glass, (bscale, dark), || {
        buffer(
            &glass_rgba(icon_px, rgbf(l.icon_rgb)),
            (icon_px, icon_px),
            bscale,
        )
    });
    push(buf, ((x + l.pad_x) as f64, icon_y as f64), out);

    let s = bscale as f32;
    if has_query {
        let a = crate::accent::rgb();
        let buf = cached(&mut cache.ring, (w, bscale, crate::accent::key(a)), || {
            let rgba = pill_rgba(
                w * bscale,
                h * bscale,
                l.radius * s,
                l.ring_w * s,
                [0.0; 4],
                [a[0], a[1], a[2], 1.0],
            );
            buffer(&rgba, (w * bscale, h * bscale), bscale)
        });
        push(buf, (x as f64, y as f64), out);
    }
    let buf = cached(&mut cache.bg, (w, bscale, dark), || {
        let rgba = pill_rgba(
            w * bscale,
            h * bscale,
            l.radius * s,
            l.border_w * s,
            l.fill,
            l.border,
        );
        buffer(&rgba, (w * bscale, h * bscale), bscale)
    });
    push(buf, (x as f64, y as f64), out);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shared_file_parses_to_the_defaults() {
        // search-field.json, search-field.js and Look::default() / Look::light()
        // hold the same values; a change to one alone fails here or in the JS test.
        assert_eq!(parse_look(TOKENS_JSON, true), Look::default());
        assert_eq!(parse_look(TOKENS_JSON, false), Look::light());
    }

    /// WCAG contrast ratio between two sRGB colours.
    fn contrast(a: [f32; 3], b: [f32; 3]) -> f32 {
        let lum = |c: [f32; 3]| {
            let lin = |v: f32| {
                if v <= 0.040_45 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
        };
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn text_reads_on_both_backdrops() {
        // The field's fill over a backdrop, then the text over that. The dark
        // set is checked on the flat dark backdrop, the light set on the flat
        // light one and on black, the darkest a dimmed wallpaper can get.
        let over = |fill: [f32; 4], bg: [f32; 3]| {
            [0, 1, 2].map(|i| fill[i] * fill[3] + bg[i] * (1.0 - fill[3]))
        };
        let f = |c: [u8; 3]| rgbf(c);
        let cases = [
            (look(true), [0.13, 0.14, 0.16]),
            (look(false), [0.78, 0.80, 0.83]),
            (look(false), [0.0, 0.0, 0.0]),
        ];
        for (l, bg) in cases {
            let field = over(l.fill, bg);
            assert!(contrast(f(l.text), field) >= 4.5, "text on {bg:?}");
            assert!(
                contrast(f(l.placeholder), field) >= 3.0,
                "placeholder on {bg:?}"
            );
            assert!(contrast(f(l.icon_rgb), field) >= 3.0, "icon on {bg:?}");
        }
    }

    #[test]
    fn broken_values_fall_back() {
        let l = parse_look(
            r#"{ "height": -3, "radius": "big", "fill": [300, 0, 0], "text": [1, 2], "iconSize": 1e9 }"#,
            true,
        );
        let d = Look::default();
        assert_eq!(
            (l.height, l.radius, l.fill, l.text, l.icon),
            (d.height, d.radius, d.fill, d.text, d.icon)
        );
        assert_eq!(parse_look("not json", true), d);
        assert_eq!(parse_look("[]", true), d);
        assert_eq!(parse_look("[]", false), Look::light());
        // A border wider than half the field is clamped.
        assert_eq!(
            parse_look(r#"{ "height": 10, "borderWidth": 9 }"#, true).border_w,
            5.0
        );
        // Light mode takes the sizes from the top level and the colours from
        // `light`, never the dark ones; a broken or missing light set gives
        // the light defaults.
        let l = parse_look(
            r#"{ "height": 40, "text": [1, 2, 3], "light": { "text": [9, 8, 7], "fill": "x" } }"#,
            false,
        );
        assert_eq!(
            (l.height, l.text, l.fill),
            (40, [9, 8, 7], Look::light().fill)
        );
        assert_eq!(
            parse_look(r#"{ "text": [1, 2, 3], "light": 5 }"#, false).text,
            Look::light().text
        );
    }

    #[test]
    fn clear_rect_is_the_right_end() {
        let f = Rectangle::<i32, Logical>::new((100, 50).into(), (360, 36).into());
        let c = clear_rect(f);
        assert_eq!(c.loc.x + c.size.w, 460);
        assert_eq!((c.loc.y, c.size.h), (50, 36));
        assert!(c.size.w >= sizes().icon && c.size.w < 360 / 2);
        // A field narrower than the icon area gives a rect inside it.
        let tiny = clear_rect(Rectangle::new((0, 0).into(), (10, 36).into()));
        assert_eq!((tiny.loc.x, tiny.size.w), (0, 10));
    }

    #[test]
    fn pill_has_a_border_band_over_the_fill() {
        let l = Look::default();
        let (w, h) = (360, 36);
        let px = pill_rgba(w, h, l.radius, l.border_w, l.fill, l.border);
        let at = |x: i32, y: i32| px[((y * w + x) * 4 + 3) as usize];
        // The middle is the fill, the top edge row is the border over the fill,
        // the corner pixel is outside the pill.
        let fill_a = (l.fill[3] * 255.0).round() as u8;
        assert_eq!(at(w / 2, h / 2), fill_a);
        assert!(at(w / 2, 0) > fill_a);
        assert_eq!(at(0, 0), 0);
        // Premultiplied.
        assert!(px
            .chunks_exact(4)
            .all(|c| c[0] <= c[3] && c[1] <= c[3] && c[2] <= c[3]));
    }

    #[test]
    fn icons_have_holes_where_they_should() {
        let rgb = [1.0; 3];
        let g = glass_rgba(32, rgb);
        let a = |v: &[u8], x: i32, y: i32| v[((y * 32 + x) * 4 + 3) as usize];
        // The lens centre is empty, its rim and the handle end are drawn.
        assert_eq!(a(&g, 13, 13), 0);
        assert!(a(&g, 13, 3) > 200, "rim");
        assert!(a(&g, 27, 27) > 200, "handle");
        let c = clear_rgba(32, rgb);
        // The tag's body and point are drawn, the X centre is cut out, the
        // corners are outside.
        assert!(a(&c, 28, 8) > 200, "body");
        assert!(a(&c, 5, 16) > 200, "point");
        assert!(a(&c, 20, 16) < 40, "cut");
        assert_eq!(a(&c, 0, 0), 0);
        assert_eq!(a(&c, 2, 30), 0);
    }

    #[test]
    fn text_shift_lines_up_with_scale_one() {
        assert_eq!(text_shift(36, 15.0, 1), 0.0);
        // 2x: (72 - 39) / 2 = 16.5 rounds to 17, half a logical pixel below
        // the scale-1 line at 8.
        assert_eq!(text_shift(36, 15.0, 2), -0.5);
        assert!(text_shift(36, 15.0, 3).abs() <= 0.5);
    }
}
