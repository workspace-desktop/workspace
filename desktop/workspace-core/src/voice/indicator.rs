//! Text shaping for live words and answers runs on the turn's worker.
use cosmic_text::{Align, Attrs, Buffer, Color, FontSystem, Metrics, Shaping, SwashCache, Wrap};
use smithay::backend::{allocator::Fourcc, renderer::element::memory::MemoryRenderBuffer};
use smithay::utils::Transform;

#[derive(Clone)]
pub(super) struct Text {
    pub words: String,
    pub settled: usize,
    pub answer: bool,
    /// Start beside the W instead of in the middle.
    pub left: bool,
    /// Choices below the first line. Each gets a background.
    pub rows: usize,
    pub offset: usize,
    pub line: i32,
    pub lines: usize,
    pub width: i32,
    /// Words for the small label, not for the card.
    pub room: bool,
}

pub(super) struct Page {
    pub pixels: MemoryRenderBuffer,
    pub height: i32,
    /// How far the longest line goes.
    pub width: i32,
    /// How far one line is from the next.
    pub line: i32,
    pub last: usize,
    pub offset: usize,
    pub room: bool,
}

pub(super) fn raster(
    fonts: &mut FontSystem,
    cache: &mut SwashCache,
    text: Text,
    scale: i32,
    dark: bool,
) -> Page {
    let line = text.line * scale;
    let size = line as f32
        * if text.rows > 0 {
            0.48
        } else if text.answer {
            0.71
        } else {
            0.75
        };
    let width = text.width * scale;
    let mut buffer = Buffer::new(fonts, Metrics::new(size, line as f32));
    let paragraphs;
    let plain = text.answer || text.rows > 0;
    let (fixed, draft) = if plain {
        paragraphs = text.words.replace(['\u{2028}', '\u{2029}'], "\n");
        (paragraphs.as_str(), "")
    } else {
        text.words.split_at(text.settled)
    };
    let muted = if dark {
        Color::rgb(181, 191, 208)
    } else {
        Color::rgb(91, 100, 118)
    };
    let color = if dark {
        Color::rgb(249, 250, 254)
    } else {
        Color::rgb(26, 29, 38)
    };
    let mut buf = buffer.borrow_with(fonts);
    buf.set_size(Some(width as f32), None);
    buf.set_wrap(Wrap::WordOrGlyph);
    buf.set_rich_text(
        [(fixed, Attrs::new()), (draft, Attrs::new().color(muted))],
        &Attrs::new(),
        Shaping::Advanced,
        (!plain && !text.left).then_some(Align::Center),
    );
    buf.shape_until_scroll(true);
    let clipped = text.offset == usize::MAX && buf.layout_runs().count() > text.lines;
    let inset = if clipped { line } else { 0 };
    if clipped {
        buf.set_size(Some((width - inset).max(1) as f32), None);
        buf.shape_until_scroll(true);
    }
    let total = buf.layout_runs().count().max(1);
    let visible = total.min(text.lines);
    let last = total - visible;
    let offset = text.offset.min(last);
    let height = visible as i32 * line;
    let used = buf
        .layout_runs()
        .skip(offset)
        .fold(0f32, |most, run| most.max(run.line_w));
    let used = ((used.ceil() as i32 + inset) / scale + 1).min(text.width);
    let mut pixels = MemoryRenderBuffer::new(
        Fourcc::Abgr8888,
        (width, height),
        scale,
        Transform::Normal,
        None,
    );
    let _ = pixels.render().draw::<_, ()>(|dst| {
        let pad = if text.rows > 0 { 12 * scale } else { 0 };
        for row in 1..=text.rows.min(visible.saturating_sub(1)) as i32 {
            choice_background(
                dst,
                width,
                row * line + 2 * scale,
                line - 4 * scale,
                9 * scale,
                dark,
            );
        }
        if clipped {
            let start = buf
                .layout_runs()
                .nth(offset)
                .and_then(|run| run.glyphs.first().map(|g| g.x as i32))
                .unwrap_or(0);
            for dot in 0..3 {
                let x = start.max(0) + line * (dot + 1) / 4;
                for row in line * 3 / 4..line * 3 / 4 + 2 * scale {
                    for col in x..(x + 2 * scale).min(width) {
                        let i = ((row * width + col) * 4) as usize;
                        dst[i..i + 4].copy_from_slice(&[muted.r(), muted.g(), muted.b(), 255]);
                    }
                }
            }
        }
        buf.draw(cache, color, |x, y, w, h, c| {
            let x = x
                + if y >= line { pad } else { 0 }
                + if y < (offset as i32 + 1) * line {
                    inset
                } else if text.left {
                    0
                } else {
                    inset / 2
                };
            let y = y - offset as i32 * line;
            for row in y.max(0)..(y + h as i32).min(height) {
                for col in x.max(0)..(x + w as i32).min(width) {
                    let i = ((row * width + col) * 4) as usize;
                    let a = c.a();
                    if text.rows > 0 {
                        for (at, v) in [c.r(), c.g(), c.b(), 255].into_iter().enumerate() {
                            let over = u16::from(v) * u16::from(a) / 255;
                            let under = u16::from(dst[i + at]) * (255 - u16::from(a)) / 255;
                            dst[i + at] = (over + under).min(255) as u8;
                        }
                    } else if dst[i + 3] <= a {
                        let premul = |v: u8| (v as u16 * a as u16 / 255) as u8;
                        dst[i..i + 4].copy_from_slice(&[
                            premul(c.r()),
                            premul(c.g()),
                            premul(c.b()),
                            a,
                        ]);
                    }
                }
            }
        });
        Ok(vec![smithay::utils::Rectangle::from_size(
            (width, height).into(),
        )])
    });
    Page {
        pixels,
        height: height / scale,
        width: used,
        line: text.line,
        room: text.room,
        last,
        offset,
    }
}

/// A rounded, faint band behind one choice, in premultiplied pixels.
fn choice_background(dst: &mut [u8], width: i32, top: i32, height: i32, radius: i32, dark: bool) {
    let pixel = if dark {
        [26, 26, 28, 28]
    } else {
        [0, 0, 0, 20]
    };
    for y in 0..height {
        let dy = (radius - y.min(height - 1 - y)).max(0);
        let cut = radius - ((radius * radius - dy * dy).max(0) as f32).sqrt().round() as i32;
        for x in cut..width - cut {
            let i = (((top + y) * width + x) * 4) as usize;
            if let Some(p) = dst.get_mut(i..i + 4) {
                p.copy_from_slice(&pixel);
            }
        }
    }
}

/// Only whole words repeated across two hypotheses look settled.
pub(super) fn settled(previous: &str, current: &str) -> usize {
    let mut end = 0;
    for (old, new) in previous.split_whitespace().zip(current.split_whitespace()) {
        if old.trim_end_matches(['.', '?', '!', ',']) != new.trim_end_matches(['.', '?', '!', ','])
        {
            break;
        }
        let Some(start) = current[end..].find(new) else {
            break;
        };
        end += start + new.len();
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn revisions_only_keep_the_shared_prefix() {
        assert_eq!(settled("Go to two.", "Go to three."), 5);
        assert_eq!(settled("go", "going home"), 0);
        assert_eq!(settled("café.", "café noir"), "café".len());
    }
}
