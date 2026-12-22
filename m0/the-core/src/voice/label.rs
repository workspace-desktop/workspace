//! The small label of a conversation, and the two buttons that it shares with
//! the card. Everything is cached per display scale. A wider label only moves
//! these pictures, so the words can push it open without new pixels.
use super::{card::Element, indicator::Page};
use crate::text::TextRenderer;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::{SolidColorBuffer, SolidColorRenderElement},
                Kind,
            },
            gles::GlesRenderer,
        },
    },
    utils::{Logical, Point, Rectangle, Size, Transform},
};
use std::time::{Duration, Instant};

type Rect = Rectangle<i32, Logical>;

/// Height of the row with the buttons, on the card and on the label.
pub(super) const ROW: i32 = 46;
/// Width of the label while nothing is said.
pub(super) const REST: i32 = 190;
/// The words never make it wider than this.
pub(super) const WIDEST: i32 = 420;
/// Over a fullscreen app it stays as narrow as the label always was.
pub(super) const TIGHT: i32 = 240;
/// Free space to the edges of the screen.
pub(super) const MARGIN: i32 = 12;
pub(super) const PAD: i32 = 18;
/// Where the text starts beside the W.
pub(super) const FACE: i32 = 50;
/// Height of a line of words at the normal text size.
pub(super) const LINE: i32 = 19;
const BUTTON: i32 = 32;
const EDGE: i32 = (ROW - BUTTON) / 2;
const GAP: i32 = 4;
/// Everything from here to the right edge belongs to one of the buttons.
const CLOSE: i32 = EDGE + BUTTON + GAP / 2;
const MUTE: i32 = CLOSE + GAP / 2 + BUTTON + 6;
/// Half of the height of the row, so the ends are round.
const CAP: i32 = ROW / 2;
/// Words that did not count stay this long, and fade at the end.
pub(super) const WORDS: Duration = Duration::from_secs(2);
const FADE: Duration = Duration::from_millis(450);
/// The label opens into the card in this time.
pub(super) const GROW: Duration = Duration::from_millis(200);
const FRAME: Duration = Duration::from_millis(16);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Button {
    Mute,
    Close,
}

/// The buttons of a panel. A single request has nothing to mute.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Has {
    Both,
    Close,
    None,
}

impl Has {
    /// Width at the right edge that no words may use.
    pub fn room(self) -> i32 {
        match self {
            Self::Both => MUTE + 2,
            Self::Close => CLOSE + 6,
            Self::None => PAD,
        }
    }
}

/// The button under `pos`. `row` is the row of the buttons, over the whole
/// width of the panel. The area is larger than the picture on every side.
pub(super) fn button_at(row: Rect, has: Has, pos: Point<i32, Logical>) -> Option<Button> {
    if !row.contains(pos) || has == Has::None {
        return None;
    }
    match row.loc.x + row.size.w - 1 - pos.x {
        x if x < CLOSE => Some(Button::Close),
        x if x < MUTE && has == Has::Both => Some(Button::Mute),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Icon {
    Dot,
    Mic,
    Muted,
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum State {
    /// No button, only a picture.
    Plain,
    Rest,
    Over,
    Down,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Ink {
    Text,
    Accent,
}

/// One line of text, cut to the width it really has.
pub(super) struct Line {
    pixels: MemoryRenderBuffer,
    pub width: i32,
    height: i32,
}

struct Cached {
    text: String,
    ink: Ink,
    font: f32,
    scale: i32,
    line: Line,
}

/// Pictures for one theme and one accent.
#[derive(Default)]
pub(super) struct Art {
    dark: bool,
    accent: [u8; 3],
    icons: Vec<(Icon, State, i32, MemoryRenderBuffer)>,
    lines: Vec<Cached>,
    caps: Vec<(i32, i32, [MemoryRenderBuffer; 2])>,
}

fn background(dark: bool) -> [u8; 3] {
    if dark {
        [32, 34, 41]
    } else {
        [249, 249, 252]
    }
}

fn foreground(dark: bool) -> [u8; 3] {
    if dark {
        [211, 218, 231]
    } else {
        [57, 64, 78]
    }
}

impl Art {
    /// Forget everything that has the colours of another theme.
    pub fn theme(&mut self, dark: bool) {
        let accent = crate::accent::rgb()
            .map(|c| ((if dark { 0.32 + c * 0.68 } else { c * 0.78 }) * 255.) as u8);
        if (self.dark, self.accent) != (dark, accent) {
            *self = Self {
                dark,
                accent,
                ..Self::default()
            };
        }
    }

    pub fn line(
        &mut self,
        tr: &mut TextRenderer,
        text: &str,
        ink: Ink,
        font: f32,
        scale: i32,
    ) -> &Line {
        let same =
            |c: &Cached| c.text == text && c.ink == ink && c.font == font && c.scale == scale;
        let at = match self.lines.iter().position(same) {
            Some(at) => at,
            None => {
                let rgb = match ink {
                    Ink::Text => foreground(self.dark),
                    Ink::Accent => self.accent,
                };
                // Two texts per display and the words over a button.
                if self.lines.len() >= 12 {
                    self.lines.remove(0);
                }
                self.lines.push(Cached {
                    text: text.into(),
                    ink,
                    font,
                    scale,
                    line: raster(tr, text, font, scale, rgb),
                });
                self.lines.len() - 1
            }
        };
        &self.lines[at].line
    }

    pub fn icon(&mut self, icon: Icon, state: State, scale: i32) -> &MemoryRenderBuffer {
        let same = |i: &(Icon, State, i32, _)| (i.0, i.1, i.2) == (icon, state, scale);
        let at = self.icons.iter().position(same).unwrap_or_else(|| {
            let pixels = draw_icon(icon, state, scale, self.dark, self.accent);
            self.icons.push((icon, state, scale, pixels));
            self.icons.len() - 1
        });
        &self.icons[at].3
    }

    /// The round ends of a label. Between them is one plain colour.
    fn ends(&mut self, height: i32, scale: i32) -> &[MemoryRenderBuffer; 2] {
        let same = |c: &(i32, i32, _)| (c.0, c.1) == (height, scale);
        let at = self.caps.iter().position(same).unwrap_or_else(|| {
            if self.caps.len() >= 6 {
                self.caps.remove(0);
            }
            let pixels = [false, true].map(|right| cap(height, scale, right, self.dark));
            self.caps.push((height, scale, pixels));
            self.caps.len() - 1
        });
        &self.caps[at].2
    }
}

fn buffer(pixels: &[u8], w: i32, h: i32, scale: i32) -> MemoryRenderBuffer {
    let size = (w * scale, h * scale);
    MemoryRenderBuffer::from_slice(
        pixels,
        Fourcc::Abgr8888,
        size,
        scale,
        Transform::Normal,
        None,
    )
}

fn raster(tr: &mut TextRenderer, text: &str, font: f32, scale: i32, rgb: [u8; 3]) -> Line {
    let height = (font * 1.3).ceil() as i32 + 2;
    // No letter of the shell's fonts is wider than this.
    let most = ((text.chars().count() as f32 * font * 1.2) as i32 + 4).min(1200);
    let (w, h) = (most * scale, height * scale);
    let rgba = tr.rasterize(text, w, h, font * scale as f32, rgb, false);
    let last = (0..w)
        .rev()
        .find(|x| (0..h).any(|y| rgba[((y * w + x) * 4 + 3) as usize] > 0));
    let width = (last.unwrap_or(0) / scale + 1).min(most);
    let used = (width * scale * 4) as usize;
    let cut: Vec<u8> = rgba
        .chunks_exact((w * 4).max(1) as usize)
        .flat_map(|row| &row[..used])
        .copied()
        .collect();
    Line {
        pixels: buffer(&cut, width, height, scale),
        width,
        height,
    }
}

fn cap(height: i32, scale: i32, right: bool, dark: bool) -> MemoryRenderBuffer {
    let (w, h) = (CAP * scale, height * scale);
    let radius = w as f32;
    let [r, g, b] = background(dark);
    let mut pixels = vec![0; (w * h * 4) as usize];
    for (i, p) in pixels.chunks_exact_mut(4).enumerate() {
        let (x, y) = (i as i32 % w, i as i32 / w);
        let x = if right { w - 1 - x } else { x };
        let dx = radius - (x as f32 + 0.5);
        let y = y as f32 + 0.5;
        let dy = (radius - y).max(y - (h as f32 - radius)).max(0.);
        let alpha = (radius - dx.hypot(dy) + 0.5).clamp(0., 1.);
        p.copy_from_slice(&[r, g, b, 255].map(|c: u8| (f32::from(c) * alpha) as u8));
    }
    buffer(&pixels, CAP, height, scale)
}

fn draw_icon(
    icon: Icon,
    state: State,
    scale: i32,
    dark: bool,
    accent: [u8; 3],
) -> MemoryRenderBuffer {
    let factor = scale as f32;
    let side = BUTTON * scale;
    let fg = foreground(dark);
    // A muted microphone fills its button, so it looks different at a glance.
    let muted = icon == Icon::Muted && state != State::Plain;
    let fill = match (state, muted) {
        (State::Plain, _) => 0.,
        (State::Rest, false) => 0.11,
        (State::Over, false) => 0.24,
        (State::Down, false) => 0.38,
        (State::Rest, true) => 0.92,
        (State::Over, true) => 0.78,
        (State::Down, true) => 0.62,
    };
    let ink = match icon {
        _ if muted => background(dark),
        Icon::Mic | Icon::Dot => accent,
        Icon::Muted | Icon::Close => fg,
    };
    let coverage = |distance: f32| (0.5 - distance * factor).clamp(0., 1.);
    let mut pixels = vec![0; (side * side * 4) as usize];
    for (i, p) in pixels.chunks_exact_mut(4).enumerate() {
        let half = side as f32 / 2.;
        let x = ((i as i32 % side) as f32 + 0.5 - half) / factor;
        let y = ((i as i32 / side) as f32 + 0.5 - half) / factor;
        let shape = match icon {
            Icon::Dot => x.hypot(y) - 4.,
            Icon::Close => {
                let diagonal = std::f32::consts::FRAC_1_SQRT_2;
                ((x.abs() - y.abs()).abs() * diagonal - 0.9)
                    .max((x.abs() + y.abs() - 10.) * diagonal)
            }
            Icon::Mic | Icon::Muted => {
                let y = y + 0.5;
                let capsule = x.hypot(y - y.clamp(-6., 0.)) - 3.;
                let arc = ((x.hypot(y + 1.) - 6.4).abs() - 0.85).max(-1. - y);
                let stem = (x.abs() - 0.8).max((y - 7.).abs() - 1.6);
                let foot = (x.abs() - 3.6).max((y - 9.).abs() - 0.7);
                let mic = capsule.min(arc).min(stem).min(foot);
                if icon == Icon::Muted {
                    // A stroke through it, with a gap on both sides.
                    let across = (x - y * 0.8) * 0.78;
                    let stroke = (across.abs() - 0.85).max((x + y * 0.8).abs() * 0.78 - 8.5);
                    mic.max(2.2 - across.abs()).min(stroke)
                } else {
                    mic
                }
            }
        };
        let mark = coverage(shape);
        let under = fill * coverage(x.hypot(y) - BUTTON as f32 / 2.) * (1. - mark);
        for c in 0..3 {
            p[c] = (f32::from(ink[c]) * mark + f32::from(fg[c]) * under) as u8;
        }
        p[3] = (255. * (mark + under)) as u8;
    }
    buffer(&pixels, BUTTON, BUTTON, scale)
}

/// Collects the pictures of one display, the one in front first.
pub(super) struct Painter<'a> {
    pub renderer: &'a mut GlesRenderer,
    pub scale: f64,
    pub alpha: f32,
    pub out: &'a mut Vec<Element>,
}

impl Painter<'_> {
    pub fn image(&mut self, b: &MemoryRenderBuffer, at: Point<i32, Logical>) -> bool {
        self.part(b, at, None)
    }

    /// Only `part` of a picture, so that nothing runs under a button.
    pub fn part(
        &mut self,
        b: &MemoryRenderBuffer,
        at: Point<i32, Logical>,
        part: Option<Rect>,
    ) -> bool {
        if part.is_some_and(|r| r.is_empty()) {
            return true;
        }
        MemoryRenderBufferRenderElement::from_buffer(
            self.renderer,
            at.to_physical_precise_round(self.scale),
            b,
            Some(self.alpha),
            part.map(|r| r.to_f64()),
            part.map(|r| r.size),
            Kind::Unspecified,
        )
        .map(|e| self.out.push(Element::Memory(e.into())))
        .is_ok()
    }

    pub fn solid(&mut self, b: &SolidColorBuffer, at: Point<i32, Logical>) {
        let at = at.to_physical_precise_round(self.scale);
        self.out
            .push(Element::Solid(SolidColorRenderElement::from_buffer(
                b,
                at,
                self.scale,
                self.alpha,
                Kind::Unspecified,
            )));
    }

    /// One line of text in the middle of a row. Words keep their end, because
    /// that is what was said last. Everything else keeps its start.
    pub fn line(&mut self, line: &Line, at: Point<i32, Logical>, room: i32, end: bool) -> bool {
        let width = line.width.min(room.max(0));
        let from = if end { line.width - width } else { 0 };
        let at = at + Point::from((0, (ROW - line.height) / 2));
        self.part(
            &line.pixels,
            at,
            Some(Rect::new((from, 0).into(), (width, line.height).into())),
        )
    }

    pub fn page(&mut self, page: &Page, at: Point<i32, Logical>, room: i32) -> bool {
        let width = page.width.min(room.max(0));
        let part = Rect::new((page.width - width, 0).into(), (width, page.height).into());
        self.part(&page.pixels, at, Some(part))
    }

    /// Both buttons in their row, at the right end of `panel`.
    #[allow(clippy::too_many_arguments)]
    pub fn buttons(
        &mut self,
        art: &mut Art,
        row: Rect,
        has: Has,
        muted: bool,
        over: Option<Button>,
        down: Option<Button>,
        scale: i32,
    ) {
        let mic = if muted { Icon::Muted } else { Icon::Mic };
        let right = row.loc.x + row.size.w - EDGE - BUTTON;
        for (button, icon, x, shown) in [
            (Button::Close, Icon::Close, right, has != Has::None),
            (Button::Mute, mic, right - GAP - BUTTON, has == Has::Both),
        ] {
            let state = if down == Some(button) {
                State::Down
            } else if over == Some(button) {
                State::Over
            } else {
                State::Rest
            };
            if shown {
                let at = Point::from((x, row.loc.y + EDGE));
                self.image(art.icon(icon, state, scale), at);
            }
        }
    }

    /// The plain background of a label.
    pub fn panel(&mut self, art: &mut Art, middle: &mut SolidColorBuffer, rect: Rect, scale: i32) {
        let [r, g, b] = background(art.dark).map(|c| f32::from(c) / 255.);
        let [left, right] = art.ends(rect.size.h, scale);
        let x = rect.loc.x + rect.size.w - CAP;
        self.image(left, rect.loc);
        self.image(right, (x, rect.loc.y).into());
        // One pixel under each end, so no display scale leaves a gap.
        let size = Size::from(((rect.size.w - 2 * CAP + 2).max(1), rect.size.h));
        middle.update(size, [r, g, b, 1.]);
        self.solid(middle, rect.loc + Point::from((CAP - 1, 0)));
    }
}

/// Words in the room that are no request. They exist only here and on the
/// screen, and no screenshot or recording has the label.
#[derive(Default)]
pub(super) struct Room {
    pub words: String,
    pub page: Option<Page>,
    /// The widest picture of this sentence. A word that is heard another way
    /// must not make the label shorter and longer again.
    pub width: i32,
    ended: Option<Instant>,
}

impl Room {
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    pub fn hear(&mut self, words: String) {
        if self.ended.take().is_some() {
            self.width = 0;
        }
        self.words = words;
    }

    pub fn show(&mut self, page: Page) {
        self.width = self.width.max(page.width);
        self.page = Some(page);
    }

    /// The sentence is over and did not count.
    pub fn end(&mut self, now: Instant) {
        if !self.is_empty() {
            self.ended.get_or_insert(now);
        }
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn alpha(&self, now: Instant, calm: bool) -> f32 {
        self.ended.filter(|_| !calm).map_or(1., |t| {
            let left = WORDS.saturating_sub(now.saturating_duration_since(t));
            (left.as_secs_f32() / FADE.as_secs_f32()).min(1.)
        })
    }

    /// When the picture changes next, or None once the words are gone.
    pub fn next(&self, now: Instant, calm: bool) -> Option<Instant> {
        let end = self.ended? + WORDS;
        let fade = end - FADE;
        (now < end).then(|| {
            if calm {
                end
            } else if now < fade {
                fade
            } else {
                now + FRAME
            }
        })
    }

    pub fn ended(&self) -> bool {
        self.ended.is_some()
    }
}

/// The label opens into the card, and its words stay for a moment.
pub(super) struct Grow {
    /// Where the label was, on the desktop.
    pub from: Rect,
    pub since: Instant,
    pub page: Option<Page>,
}

impl Grow {
    /// 0 to 1, fast at first.
    pub fn at(&self, now: Instant) -> f32 {
        let t = now.saturating_duration_since(self.since).as_secs_f32() / GROW.as_secs_f32();
        1. - (1. - t.min(1.)).powi(3)
    }
}

/// One step of the width of a label. True while it still moves.
pub(super) fn glide(width: &mut f32, goal: i32, calm: bool) -> bool {
    let left = goal as f32 - *width;
    if calm || left.abs() < 0.75 {
        *width = goal as f32;
        return false;
    }
    *width += left * 0.34;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_click_areas_are_larger_than_the_buttons_and_never_overlap() {
        let row = Rect::new((100, 40).into(), (REST, ROW).into());
        let right = row.loc.x + row.size.w;
        let at = |x, y, has| button_at(row, has, (x, y).into());
        let drawn = |from: i32| from..from + BUTTON;
        let close = drawn(right - EDGE - BUTTON);
        let mute = drawn(right - EDGE - 2 * BUTTON - GAP);
        for y in [row.loc.y, row.loc.y + ROW - 1] {
            for x in row.loc.x..right {
                let hit = at(x, y, Has::Both);
                if close.contains(&x) {
                    assert_eq!(hit, Some(Button::Close));
                    assert_eq!(at(x, y, Has::Close), Some(Button::Close));
                } else if mute.contains(&x) {
                    assert_eq!(hit, Some(Button::Mute));
                    assert_eq!(at(x, y, Has::Close), None);
                } else if x < right - Has::Both.room() {
                    assert_eq!(hit, None);
                }
                assert_eq!(at(x, y, Has::None), None);
            }
            assert_eq!(at(right, y, Has::Both), None);
        }
        assert_eq!(at(right - 20, row.loc.y - 1, Has::Both), None);
    }

    #[test]
    fn words_that_do_not_count_stay_two_seconds() {
        let t = Instant::now();
        let mut room = Room::default();
        room.hear("so I told them".into());
        assert_eq!(room.next(t, false), None, "nothing to draw while they come");
        room.end(t);
        room.end(t + FADE);
        assert_eq!(room.next(t, false), Some(t + WORDS - FADE));
        assert_eq!(room.next(t, true), Some(t + WORDS));
        assert_eq!(room.alpha(t + WORDS / 2, false), 1.);
        let late = t + WORDS - FADE / 2;
        assert!(room.alpha(late, false) < 0.6 && room.alpha(late, true) == 1.);
        assert_eq!(room.next(t + WORDS, false), None);
        room.hear("more".into());
        assert!(!room.ended() && room.alpha(t + WORDS * 2, false) == 1.);
    }
}
