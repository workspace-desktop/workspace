//! What the low memory screen looks like. The Core draws it, because a program
//! that starts when memory is full comes too late. The font, the pictures and
//! their textures exist from login on. Each part is drawn again only when
//! something on it changes.

use super::Kind;
use crate::overlay::OverlayElement;
use crate::text::TextRenderer;
use cosmic_text::Weight;
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::element::{
    memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
    Kind as Use,
};
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::output::{Output, WeakOutput};
use smithay::utils::{Logical, Point, Rectangle, Size, Transform};
use tiny_skia::{
    Color, FillRule, GradientStop, LinearGradient, Paint, Path, PathBuilder, Pixmap, Shader,
    SpreadMode, Stroke, Transform as Turn,
};

type Rect = Rectangle<i32, Logical>;
type Rgb = [u8; 3];

/// Five programs and the rest.
pub(super) const ROWS: usize = 6;
const HEAD: usize = ROWS;
const BAR: usize = ROWS + 1;
const FOOT: usize = ROWS + 2;
const PARTS: usize = ROWS + 3;
/// The buttons below the password take the place of the first row.
const ANSWER: usize = 0;
const RED: Rgb = [214, 58, 62];
const AMBER: Rgb = [245, 165, 36];
const BLUE: Rgb = [74, 144, 226];
const PINK: Rgb = [226, 92, 140];
const GREEN: Rgb = [58, 170, 110];
const VIOLET: Rgb = [150, 112, 222];
/// Pixels of the light behind the title. The graphics card makes it larger.
const GLOW: (i32, i32) = (96, 48);

/// What the button of a row does.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Act {
    #[default]
    None,
    /// Ask the program to end.
    Stop,
    /// End it now. It did not answer.
    Force,
    /// Another user runs it, so this needs a password.
    Ask,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Line {
    pub id: u64,
    pub name: String,
    pub note: String,
    pub bytes: u64,
    pub act: Act,
}

/// One look at the programs, from the thread that lists them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub used: u64,
    /// None until the first look is done. The screen does not wait for it.
    pub rows: Option<Vec<Line>>,
    /// A program that Linux closed meanwhile.
    pub closed: Option<String>,
    /// It knows what came of this many presses on Stop.
    pub done: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Hit {
    /// The button below the list. "Back" while a password is asked for.
    Keep,
    /// Send the password.
    Go,
    Row(u64),
}

/// The password for a program of another user.
#[derive(Clone, Copy)]
pub(super) struct Question<'a> {
    /// The program to stop.
    pub name: &'a str,
    pub more: &'a str,
    pub label: &'a str,
    /// How much is typed already.
    pub dots: usize,
    /// The answer itself, if it is no secret.
    pub plain: &'a str,
}

/// What the screen shows now.
#[derive(Clone, Copy)]
pub(super) struct Shown<'a> {
    pub question: Option<Question<'a>>,
    pub kind: Kind,
    pub total: u64,
    pub view: &'a View,
    pub enough: bool,
    pub hint: &'static str,
    pub hover: Option<Hit>,
    /// The choice of the keyboard. Its outline shows once the keyboard was used.
    pub focus: Option<Hit>,
}

impl Shown<'_> {
    fn rows(&self) -> &[Line] {
        if self.enough || self.question.is_some() {
            return &[];
        }
        let rows = self.view.rows.as_deref().unwrap_or(&[]);
        &rows[..rows.len().min(ROWS)]
    }
}

/// Where everything is, in logical pixels of the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Layout {
    size: Size<i32, Logical>,
    factor: f64,
    parts: [Rect; PARTS],
    keep: Rect,
    /// The two buttons below the password.
    go: Rect,
    back: Rect,
}

impl Layout {
    pub fn new(size: Size<i32, Logical>) -> Self {
        let factor = (f64::from(size.w) / 1366.)
            .min(f64::from(size.h) / 768.)
            .clamp(1., 1.25)
            // Smaller where the last row and the button would not fit, as on a
            // 1366x768 laptop at 200 %.
            .min(f64::from(size.w) / 692.)
            .min(f64::from(size.h) / 560.);
        let px = |n: i32| (f64::from(n) * factor).round() as i32;
        let width = px(660).min(size.w - 32).max(1);
        let (head, bar, foot, gap) = (px(72), px(78), px(48), px(20));
        let room = size.h - 32 - head - bar - foot - 3 * gap;
        let row = (room / ROWS as i32).clamp(px(46), px(58));
        let height = head + bar + foot + 3 * gap + row * ROWS as i32;
        let x = (size.w - width) / 2;
        let mut y = ((size.h - height) / 2).max(0);
        let mut place = |h: i32, gap: i32| {
            let rect = Rect::new((x, y).into(), (width, h).into());
            y += h + gap;
            rect
        };
        let mut parts = [Rect::default(); PARTS];
        parts[HEAD] = place(head, gap);
        parts[BAR] = place(bar, gap);
        for slot in &mut parts[..ROWS] {
            *slot = place(row, 0);
        }
        parts[FOOT] = place(foot + gap, 0);
        let at = parts[FOOT].loc + Point::from((0, gap));
        let below = parts[ANSWER].loc;
        let half = Size::from((px(148).min(width / 2 - 6), px(44).min(row)));
        Self {
            size,
            factor,
            parts,
            keep: Rect::new(at, (px(236).min(width), foot).into()),
            go: Rect::new(below, half),
            back: Rect::new(below + Point::from((half.w + px(12), 0)), half),
        }
    }

    fn px(&self, n: i32) -> i32 {
        (f64::from(n) * self.factor).round() as i32
    }

    /// The button of row `i`. All are as wide, so none jumps when a text changes.
    fn button(&self, i: usize) -> Rect {
        let row = self.parts[i];
        let (w, h) = (self.px(118), self.px(38).min(row.size.h - 6));
        Rect::new(
            row.loc + Point::from((row.size.w - w, (row.size.h - h) / 2)),
            (w, h).into(),
        )
    }

    pub fn hit(&self, shown: &Shown, pos: Point<i32, Logical>) -> Option<Hit> {
        if shown.enough {
            return self.go.contains(pos).then_some(Hit::Keep);
        }
        if shown.question.is_some() {
            return [(self.go, Hit::Go), (self.back, Hit::Keep)]
                .into_iter()
                .find_map(|(rect, hit)| rect.contains(pos).then_some(hit));
        }
        if self.keep.contains(pos) {
            return Some(Hit::Keep);
        }
        shown
            .rows()
            .iter()
            .enumerate()
            .find(|(i, line)| line.act != Act::None && self.button(*i).contains(pos))
            .map(|(_, line)| Hit::Row(line.id))
    }
}

pub(super) fn background(dark: bool) -> Rgb {
    if dark {
        [26, 27, 32]
    } else {
        [250, 250, 252]
    }
}

fn mix(a: Rgb, b: Rgb, part: f32) -> Rgb {
    std::array::from_fn(|i| (f32::from(a[i]) * (1. - part) + f32::from(b[i]) * part).round() as u8)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Colors {
    back: Rgb,
    text: Rgb,
    accent: Rgb,
    on_accent: Rgb,
}

impl Colors {
    fn new(dark: bool, accent: [f32; 3]) -> Self {
        let on_accent = if crate::accent::wants_dark_text(accent) {
            [0; 3]
        } else {
            [255; 3]
        };
        let accent = accent.map(|c| (c.clamp(0., 1.) * 255.).round() as u8);
        let text = if dark { [240, 241, 245] } else { [36, 38, 46] };
        Self {
            back: background(dark),
            text,
            accent,
            on_accent,
        }
    }

    fn quiet(&self) -> Rgb {
        mix(self.back, self.text, 0.72)
    }

    /// The colour of row `i`, in the list and in the bar.
    fn row(&self, i: usize) -> Rgb {
        match i {
            0 => self.accent,
            1..=3 => {
                // None that looks like the accent.
                let far = |rgb: &&Rgb| apart(**rgb, self.accent) >= 45.;
                let mut others = [AMBER, BLUE, PINK, GREEN, VIOLET]
                    .iter()
                    .filter(far)
                    .copied();
                mix(others.nth(i - 1).unwrap_or(AMBER), self.back, 0.12)
            }
            4 => mix(self.back, self.text, 0.75),
            _ => mix(self.back, self.text, 0.4),
        }
    }
}

/// How far two hues are from each other, up to 180. A grey is far from all.
fn apart(a: Rgb, b: Rgb) -> f32 {
    let hue = |c: Rgb| {
        let [r, g, b] = c.map(f32::from);
        let (top, low) = (r.max(g).max(b), r.min(g).min(b));
        let turn = if top - low < 24. {
            return None;
        } else if top == r {
            (g - b) / (top - low)
        } else if top == g {
            (b - r) / (top - low) + 2.
        } else {
            (r - g) / (top - low) + 4.
        };
        Some((turn * 60.).rem_euclid(360.))
    };
    hue(a).zip(hue(b)).map_or(180., |(a, b)| {
        let far = (a - b).abs();
        far.min(360. - far)
    })
}

fn size(bytes: u64) -> String {
    const MIB: u64 = 1 << 20;
    if bytes < MIB << 10 {
        return format!("{} MB", bytes.div_ceil(MIB));
    }
    let tenths = (bytes as f64 / (MIB << 10) as f64 * 10.).round() / 10.;
    format!("{tenths} GB")
}

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Path> {
    let r = r.min(w / 2.).min(h / 2.).max(0.);
    // The distance of the control points that makes a quarter of a circle.
    let k = r * 0.447_715;
    let (right, low) = (x + w, y + h);
    let mut p = PathBuilder::new();
    p.move_to(x + r, y);
    p.line_to(right - r, y);
    p.cubic_to(right - k, y, right, y + k, right, y + r);
    p.line_to(right, low - r);
    p.cubic_to(right, low - k, right - k, low, right - r, low);
    p.line_to(x + r, low);
    p.cubic_to(x + k, low, x, low - k, x, low - r);
    p.line_to(x, y + r);
    p.cubic_to(x, y + k, x + k, y, x + r, y);
    p.close();
    p.finish()
}

fn paint(rgb: Rgb) -> Paint<'static> {
    let mut paint = Paint::default();
    paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
    paint.anti_alias = true;
    paint
}

/// One part while it is drawn. Coordinates are logical, from its corner.
struct Sheet<'a> {
    map: Pixmap,
    scale: f32,
    text: &'a mut TextRenderer,
}

#[derive(Clone, Copy)]
struct Style {
    px: i32,
    rgb: Rgb,
    weight: Weight,
}

impl Sheet<'_> {
    fn fill(&mut self, rect: (f32, f32, f32, f32), radius: f32, paint: &Paint) {
        let (x, y, w, h) = rect;
        if let Some(path) = rounded(x, y, w, h, radius) {
            let turn = Turn::from_scale(self.scale, self.scale);
            self.map
                .fill_path(&path, paint, FillRule::Winding, turn, None);
        }
    }

    fn outline(&mut self, rect: (f32, f32, f32, f32), radius: f32, rgb: Rgb) {
        let (x, y, w, h) = rect;
        if let Some(path) = rounded(x + 1.5, y + 1.5, w - 3., h - 3., radius - 1.5) {
            let stroke = Stroke {
                width: 3.,
                ..Stroke::default()
            };
            let turn = Turn::from_scale(self.scale, self.scale);
            self.map
                .stroke_path(&path, &paint(rgb), &stroke, turn, None);
        }
    }

    /// One line in `rect`. `side`: 0 at its left, 0.5 in the middle, 1 at its right.
    /// Returns the width it needed.
    fn line(&mut self, words: &str, rect: (f32, f32, f32, f32), style: Style, side: f32) -> f32 {
        let (x, y, w, h) = rect;
        let at = |v: f32| (v * self.scale).round() as i32;
        let (room, height) = (at(w), at(h));
        let font = style.px as f32 * self.scale;
        let (wide, pixels) =
            self.text
                .rasterize_weighted(words, room, height, font, style.rgb, style.weight);
        let left = at(x) + ((room - wide) as f32 * side).round() as i32;
        let (map_w, map_h) = (self.map.width() as i32, self.map.height() as i32);
        let data = self.map.data_mut();
        for row in 0..height {
            for col in 0..wide {
                let (px, py) = (left + col, at_row(y, self.scale) + row);
                if px < 0 || py < 0 || px >= map_w || py >= map_h {
                    continue;
                }
                let from = ((row * wide + col) * 4) as usize;
                let to = ((py * map_w + px) * 4) as usize;
                let under = 255 - u32::from(pixels[from + 3]);
                for i in 0..4 {
                    let old = (u32::from(data[to + i]) * under + 127) / 255;
                    data[to + i] = (u32::from(pixels[from + i]) + old).min(255) as u8;
                }
            }
        }
        wide as f32 / self.scale
    }
}

fn at_row(y: f32, scale: f32) -> i32 {
    (y * scale).round() as i32
}

/// Everything the screen is made of, set aside at login.
pub(super) struct Kit {
    text: TextRenderer,
    glow: MemoryRenderBuffer,
    /// The light behind the title goes with the danger.
    warns: bool,
    /// The displays differ in size and scale. Those with parts of the same size share them.
    sets: Vec<Set>,
    /// The set in use.
    at: usize,
}

struct Set {
    layout: Layout,
    scale: f64,
    parts: Vec<(Option<Key>, MemoryRenderBuffer)>,
}

impl Set {
    fn new(layout: Layout, scale: f64) -> Self {
        let empty = |(w, h)| {
            let size = Size::from((w, h));
            MemoryRenderBuffer::new(Fourcc::Abgr8888, size, 1, Transform::Normal, None)
        };
        let parts = sizes(&layout, scale).map(|size| (None, empty(size)));
        Self {
            layout,
            scale,
            parts: parts.into(),
        }
    }

    fn fits(&self, layout: &Layout, scale: f64) -> bool {
        self.scale == scale
            && self.layout.factor == layout.factor
            && sizes(&self.layout, scale) == sizes(layout, scale)
    }
}

fn sizes(layout: &Layout, scale: f64) -> [(i32, i32); PARTS] {
    layout.parts.map(|rect| pixels(rect.size, scale))
}

/// A display that has the textures for the warning.
pub(super) struct Ready {
    pub output: WeakOutput,
    pub size: Size<i32, Logical>,
    pub scale: f64,
}

impl Ready {
    pub fn is(&self, output: &Output, size: Size<i32, Logical>, scale: f64) -> bool {
        self.output == *output && self.size == size && self.scale == scale
    }
}

/// All that a part shows. Drawn again when it differs.
#[derive(Clone, Debug, PartialEq)]
enum Key {
    /// The two lines, and whether the danger is over.
    Head(Colors, String, String, bool),
    Bar(Colors, u64, u64, Vec<(usize, u64)>),
    Row(Colors, usize, Line, bool, bool),
    Words(Colors, &'static str),
    /// The label, the number of dots, an answer that is no secret.
    Field(Colors, String, usize, String),
    /// "Stop" and "Back", with the one under the pointer and the one the keyboard
    /// chose. Only "Close" once the danger is over.
    Answer(Colors, Option<Hit>, Option<Hit>, bool),
    Foot(Colors, &'static str, bool, bool),
    Empty,
}

impl std::fmt::Debug for Kit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kit").finish_non_exhaustive()
    }
}

impl Kit {
    pub fn new(from: &TextRenderer) -> Self {
        Self::from_fonts(from.clone_db())
    }

    pub fn from_fonts(fonts: (String, cosmic_text::fontdb::Database)) -> Self {
        let (w, h) = GLOW;
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let dx = (x as f32 + 0.5) / w as f32 * 2. - 1.;
                let dy = (y as f32 + 0.5) / h as f32;
                let far = (dx * dx + dy * dy).sqrt().min(1.);
                let alpha = 0.34 * (1. - far) * (1. - far);
                let rgb = mix(AMBER, RED, 0.55);
                pixels.extend(rgb.map(|c| (f32::from(c) * alpha).round() as u8));
                pixels.push((alpha * 255.).round() as u8);
            }
        }
        Self {
            text: TextRenderer::resident(fonts),
            glow: MemoryRenderBuffer::from_slice(
                &pixels,
                Fourcc::Abgr8888,
                GLOW,
                1,
                Transform::Normal,
                None,
            ),
            warns: true,
            sets: Vec::new(),
            at: 0,
        }
    }

    /// Forget the parts that none of these displays uses.
    pub fn keep(&mut self, ready: &[Ready]) {
        self.sets.retain(|set| {
            let mut ready = ready.iter();
            ready.any(|r| set.fits(&Layout::new(r.size), r.scale))
        });
        self.at = 0;
    }

    /// Make room for a screen of this size, and draw every letter once, so the
    /// first real warning has them ready.
    pub fn fit(&mut self, screen: Size<i32, Logical>, scale: f64) {
        let layout = Layout::new(screen);
        if let Some(at) = self.sets.iter().position(|set| set.fits(&layout, scale)) {
            self.at = at;
            self.sets[at].layout = layout;
            return;
        }
        self.at = self.sets.len();
        self.sets.push(Set::new(layout, scale));
        let letters: String = (' '..='~').collect();
        for (px, weight) in [
            (28, Weight::BOLD),
            (15, Weight::NORMAL),
            (15, Weight::SEMIBOLD),
            (13, Weight::NORMAL),
        ] {
            let font = (layout.px(px) as f64 * scale) as f32;
            self.text
                .rasterize_weighted(&letters, 8192, 8, font, [0; 3], weight);
        }
    }

    /// Bring every part up to date.
    pub fn draw(&mut self, shown: &Shown, dark: bool, accent: [f32; 3]) {
        let colors = Colors::new(dark, accent);
        self.warns = !shown.enough;
        let rows = shown.rows();
        let (title, more) = words(shown);
        let marks = |hit| (shown.hover == Some(hit), shown.focus == Some(hit));
        let mut keys = vec![Key::Empty; PARTS];
        keys[HEAD] = Key::Head(colors, title, more, shown.enough);
        if shown.enough {
            keys[ANSWER] = Key::Answer(colors, shown.hover, shown.focus, true);
            self.update(keys);
            return;
        }
        if let Some(q) = &shown.question {
            keys[BAR] = Key::Field(colors, q.label.into(), q.dots, q.plain.into());
            keys[ANSWER] = Key::Answer(colors, shown.hover, shown.focus, false);
            self.update(keys);
            return;
        }
        let bars = rows.iter().enumerate().map(|(i, l)| (tint(i, l), l.bytes));
        keys[BAR] = Key::Bar(colors, shown.view.used, shown.total, bars.collect());
        for (i, line) in rows.iter().enumerate() {
            let (hover, focus) = marks(Hit::Row(line.id));
            keys[i] = Key::Row(colors, i, line.clone(), hover, focus);
        }
        if shown.view.rows.is_none() {
            keys[0] = Key::Words(colors, "Looking for the biggest programs");
        }
        let (hover, focus) = marks(Hit::Keep);
        keys[FOOT] = Key::Foot(colors, shown.hint, hover, focus);
        self.update(keys);
    }

    fn update(&mut self, keys: Vec<Key>) {
        for (i, key) in keys.into_iter().enumerate() {
            let set = self.sets.get(self.at);
            if set.is_some_and(|set| set.parts[i].0.as_ref() != Some(&key)) {
                self.part(i, key);
            }
        }
    }

    fn part(&mut self, i: usize, key: Key) {
        let Set {
            layout,
            scale,
            parts,
        } = &mut self.sets[self.at];
        let rect = layout.parts[i];
        let (w, h) = pixels(rect.size, *scale);
        let Some(map) = Pixmap::new(w as u32, h as u32) else {
            return;
        };
        let layout = *layout;
        let mut sheet = Sheet {
            map,
            scale: *scale as f32,
            text: &mut self.text,
        };
        match &key {
            Key::Head(colors, title, more, over) => {
                head(&mut sheet, &layout, colors, title, more, *over)
            }
            Key::Bar(colors, used, total, rows) => {
                bar(&mut sheet, &layout, colors, *used, *total, rows)
            }
            Key::Row(colors, i, line, hover, focus) => {
                row(&mut sheet, &layout, colors, *i, line, *hover, *focus)
            }
            Key::Words(colors, words) => {
                let style = Style {
                    px: layout.px(15),
                    rgb: colors.quiet(),
                    weight: Weight::NORMAL,
                };
                let room = (0., 0., rect.size.w as f32, rect.size.h as f32);
                sheet.line(words, room, style, 0.);
            }
            Key::Field(colors, label, dots, plain) => {
                field(&mut sheet, &layout, colors, label, *dots, plain)
            }
            Key::Answer(colors, hover, focus, over) => {
                answer(&mut sheet, &layout, colors, [*hover, *focus], *over)
            }
            Key::Foot(colors, hint, hover, focus) => {
                foot(&mut sheet, &layout, colors, hint, *hover, *focus)
            }
            Key::Empty => {}
        }
        let map = sheet.map;
        let (drawn, buffer) = &mut parts[i];
        *drawn = Some(key);
        let _ = buffer.render().draw::<_, ()>(|pixels| {
            let n = pixels.len().min(map.data().len());
            pixels[..n].copy_from_slice(&map.data()[..n]);
            Ok(vec![Rectangle::from_size((w, h).into())])
        });
    }

    /// The parts for one frame, the front one first. Also uploads them, so this
    /// runs once at login to have the textures. False if a part is missing, because
    /// the graphics card had no room for it.
    pub fn elements(&self, renderer: &mut GlesRenderer, out: &mut Vec<OverlayElement>) -> bool {
        let Some(set) = self.sets.get(self.at) else {
            return false;
        };
        let mut whole = true;
        // `drawn` is how many pixels the buffer has. Without it only a part of the
        // buffer shows when the display has a scale, because Smithay then takes as
        // many pixels as the place has logical ones.
        let mut push = |buffer: &MemoryRenderBuffer, rect: Rect, drawn: (i32, i32)| {
            let at = rect
                .loc
                .to_f64()
                .to_physical(set.scale)
                .to_i32_round::<i32>();
            match MemoryRenderBufferRenderElement::from_buffer(
                renderer,
                at.to_f64(),
                buffer,
                None,
                Some(Rectangle::from_size(Size::from(drawn).to_f64())),
                Some(rect.size),
                Use::Unspecified,
            ) {
                Ok(e) => out.push(OverlayElement::Memory(e.into())),
                Err(_) => whole = false,
            }
        };
        for ((key, buffer), rect) in set.parts.iter().zip(set.layout.parts) {
            if key.as_ref() != Some(&Key::Empty) {
                push(buffer, rect, pixels(rect.size, set.scale));
            }
        }
        let size = set.layout.size;
        // A small picture for a large place. The graphics card makes it smooth.
        if self.warns {
            let place = Rect::from_size((size.w, size.h / 2).into());
            push(&self.glow, place, GLOW);
        }
        whole
    }
}

fn pixels(size: Size<i32, Logical>, scale: f64) -> (i32, i32) {
    let px = |n: i32| ((f64::from(n) * scale).round() as i32).max(1);
    (px(size.w), px(size.h))
}

/// The rest of the memory is grey, whatever row it is in.
fn tint(i: usize, line: &Line) -> usize {
    if line.id == 0 {
        ROWS - 1
    } else {
        i.min(ROWS - 2)
    }
}

fn words(shown: &Shown) -> (String, String) {
    if let Some(q) = &shown.question {
        return (format!("Stop {}?", q.name), q.more.into());
    }
    if shown.enough {
        let more = match &shown.view.closed {
            Some(name) => format!("Linux closed {name} to make room."),
            None => "You can carry on.".into(),
        };
        return ("There is enough room again".into(), more);
    }
    let title = match shown.kind {
        Kind::Gpu => "Your graphics memory is almost full",
        Kind::Ram => "Your memory is almost full",
    };
    let more = match &shown.view.closed {
        Some(name) => format!("Linux closed {name} to make room, but it was not enough."),
        None => "Stop something you do not need, before apps close by themselves.".into(),
    };
    (title.into(), more)
}

fn head(sheet: &mut Sheet, layout: &Layout, colors: &Colors, title: &str, more: &str, over: bool) {
    let [icon, w, top] = [layout.px(52), layout.parts[HEAD].size.w, layout.px(6)].map(|n| n as f32);
    if over {
        tick(sheet, colors, icon, top);
    } else {
        triangle(sheet, icon, top);
    }
    let x = icon + layout.px(20) as f32;
    let tall = layout.px(38) as f32;
    let style = Style {
        px: layout.px(28),
        rgb: colors.text,
        weight: Weight::BOLD,
    };
    sheet.line(title, (x, 0., w - x, tall), style, 0.);
    let style = Style {
        px: layout.px(15),
        rgb: colors.quiet(),
        weight: Weight::NORMAL,
    };
    let below = (x, tall + layout.px(4) as f32, w - x, layout.px(24) as f32);
    sheet.line(more, below, style, 0.);
}

/// A circle in the accent colour with a tick.
fn tick(sheet: &mut Sheet, colors: &Colors, icon: f32, top: f32) {
    let wide = icon * 0.92;
    sheet.fill((0., top, wide, wide), wide / 2., &paint(colors.accent));
    let mut p = PathBuilder::new();
    p.move_to(wide * 0.3, top + wide * 0.52);
    p.line_to(wide * 0.45, top + wide * 0.67);
    p.line_to(wide * 0.72, top + wide * 0.37);
    if let Some(path) = p.finish() {
        let stroke = Stroke {
            width: wide * 0.09,
            line_cap: tiny_skia::LineCap::Round,
            line_join: tiny_skia::LineJoin::Round,
            ..Stroke::default()
        };
        let turn = Turn::from_scale(sheet.scale, sheet.scale);
        let ink = paint(colors.on_accent);
        sheet.map.stroke_path(&path, &ink, &stroke, turn, None);
    }
}

fn triangle(sheet: &mut Sheet, icon: f32, top: f32) {
    // A triangle with round corners: its outline is as thick as they are round.
    let round = icon * 0.16;
    let mut p = PathBuilder::new();
    p.move_to(icon / 2., top + round);
    p.line_to(icon - round, top + icon * 0.9 - round);
    p.line_to(round, top + icon * 0.9 - round);
    p.close();
    if let Some(path) = p.finish() {
        let mut fill = paint(AMBER);
        if let Some(shader) = LinearGradient::new(
            tiny_skia::Point::from_xy(0., top),
            tiny_skia::Point::from_xy(0., top + icon),
            vec![
                GradientStop::new(0., Color::from_rgba8(255, 190, 70, 255)),
                GradientStop::new(1., Color::from_rgba8(232, 98, 48, 255)),
            ],
            SpreadMode::Pad,
            Turn::identity(),
        ) {
            fill.shader = shader;
        }
        let turn = Turn::from_scale(sheet.scale, sheet.scale);
        let stroke = Stroke {
            width: round * 1.6,
            line_join: tiny_skia::LineJoin::Round,
            ..Stroke::default()
        };
        sheet
            .map
            .fill_path(&path, &fill, FillRule::Winding, turn, None);
        sheet.map.stroke_path(&path, &fill, &stroke, turn, None);
    }
    let dark = paint([48, 26, 8]);
    let (thick, middle) = (icon * 0.095, icon / 2.);
    let stem = (middle - thick / 2., top + icon * 0.31, thick, icon * 0.29);
    sheet.fill(stem, thick / 2., &dark);
    let dot = (
        middle - thick * 0.6,
        top + icon * 0.67,
        thick * 1.2,
        thick * 1.2,
    );
    sheet.fill(dot, thick, &dark);
}

fn bar(
    sheet: &mut Sheet,
    layout: &Layout,
    colors: &Colors,
    used: u64,
    total: u64,
    rows: &[(usize, u64)],
) {
    let [w, h, r] = [layout.parts[BAR].size.w, layout.px(48), layout.px(12)].map(|n| n as f32);
    let track = paint(mix(colors.back, colors.text, 0.1));
    sheet.fill((0., 0., w, h), r, &track);
    let listed: u64 = rows.iter().map(|r| r.1).sum();
    let all = used.max(listed).max(1) as f32;
    let long = w * (used as f32 / total.max(1) as f32).min(1.);
    // One gradient per program, cut to the round shape of the whole bar.
    let mut stops = Vec::new();
    let mut at = 0.;
    for (tint, bytes) in rows {
        let rgb = colors.row(*tint);
        let part = *bytes as f32 / all;
        for (pos, rgb) in [(at, mix(rgb, [255; 3], 0.12)), (at + part, rgb)] {
            let [r, g, b] = rgb;
            stops.push(GradientStop::new(
                pos.min(1.),
                Color::from_rgba8(r, g, b, 255),
            ));
        }
        at += part;
    }
    if long >= 1. {
        let mut fill = paint(mix(colors.back, colors.text, 0.4));
        if let Some(shader) = (!stops.is_empty())
            .then(|| {
                LinearGradient::new(
                    tiny_skia::Point::from_xy(0., 0.),
                    tiny_skia::Point::from_xy(long, 0.),
                    stops,
                    SpreadMode::Pad,
                    Turn::identity(),
                )
            })
            .flatten()
        {
            fill.shader = shader;
        }
        sheet.fill((0., 0., long, h), r, &fill);
        fill.shader = Shader::SolidColor(Color::from_rgba8(0, 0, 0, 255));
        // A gap between two programs, in the colour behind the bar.
        let mut at = 0.;
        let gap = paint(colors.back);
        for (_, bytes) in &rows[..rows.len().saturating_sub(1)] {
            at += *bytes as f32 / all * long;
            if at > r && at < long - r {
                sheet.fill((at - 1., 0., 2., h), 0., &gap);
            }
        }
    }
    let style = Style {
        px: layout.px(13),
        rgb: colors.quiet(),
        weight: Weight::NORMAL,
    };
    let under = (0., h + layout.px(6) as f32, w, layout.px(22) as f32);
    sheet.line(&format!("{} used", size(used)), under, style, 0.);
    sheet.line(&size(total), under, style, 1.);
}

fn field(
    sheet: &mut Sheet,
    layout: &Layout,
    colors: &Colors,
    label: &str,
    dots: usize,
    plain: &str,
) {
    let [w, h, r, side] = [
        layout.parts[BAR].size.w,
        layout.px(48),
        layout.px(12),
        layout.px(16),
    ]
    .map(|n| n as f32);
    sheet.fill(
        (0., 0., w, h),
        r,
        &paint(mix(colors.back, colors.text, 0.08)),
    );
    sheet.outline((0., 0., w, h), r, colors.accent);
    let style = Style {
        px: layout.px(15),
        rgb: colors.quiet(),
        weight: Weight::NORMAL,
    };
    let inside = (side, 0., w - 2. * side, h);
    if dots == 0 {
        sheet.line(label, inside, style, 0.);
        return;
    }
    let strong = Style {
        rgb: colors.text,
        ..style
    };
    if !plain.is_empty() {
        sheet.line(plain, inside, strong, 0.);
        return;
    }
    let (dot, step) = (layout.px(9) as f32, layout.px(15) as f32);
    let room = (inside.2 / step) as usize;
    let ink = paint(colors.text);
    for i in 0..dots.min(room) {
        let x = side + i as f32 * step;
        sheet.fill((x, (h - dot) / 2., dot, dot), dot, &ink);
    }
}

fn answer(
    sheet: &mut Sheet,
    layout: &Layout,
    colors: &Colors,
    [hover, focus]: [Option<Hit>; 2],
    over: bool,
) {
    let from = layout.parts[ANSWER].loc;
    let plain = mix(colors.back, colors.text, 0.12);
    let buttons = if over {
        vec![(layout.go, Hit::Keep, ("Close", plain, colors.text))]
    } else {
        vec![
            (
                layout.go,
                Hit::Go,
                ("Stop", colors.accent, colors.on_accent),
            ),
            (layout.back, Hit::Keep, ("Back", plain, colors.text)),
        ]
    };
    for (rect, hit, face) in buttons {
        let at = rect.loc - from;
        let place = [at.x, at.y, rect.size.w, rect.size.h].map(|n| n as f32);
        press(
            sheet,
            layout,
            colors,
            place.into(),
            face,
            hover == Some(hit),
            focus == Some(hit),
        );
    }
}

fn row(
    sheet: &mut Sheet,
    layout: &Layout,
    colors: &Colors,
    i: usize,
    line: &Line,
    hover: bool,
    focus: bool,
) {
    let rect = layout.parts[i];
    let button = layout.button(i);
    let [w, h, dot] = [rect.size.w, rect.size.h, layout.px(14)].map(|n| n as f32);
    let rule = paint(mix(colors.back, colors.text, 0.12));
    sheet.fill((0., h - 1., w, 1.), 0., &rule);
    let spot = paint(colors.row(tint(i, line)));
    sheet.fill((0., (h - dot) / 2., dot, dot), 4., &spot);

    let strong = Style {
        px: layout.px(15),
        rgb: colors.text,
        weight: Weight::SEMIBOLD,
    };
    let plain = Style {
        weight: Weight::NORMAL,
        ..strong
    };
    let small = Style {
        px: layout.px(13),
        rgb: colors.quiet(),
        weight: Weight::NORMAL,
    };
    let right = (button.loc.x - rect.loc.x - layout.px(16)) as f32;
    let wide = layout.px(84) as f32;
    sheet.line(&size(line.bytes), (right - wide, 0., wide, h), plain, 1.);
    let x = dot + layout.px(14) as f32;
    let room = right - wide - x - layout.px(8) as f32;
    let (one, two) = (layout.px(22) as f32, layout.px(18) as f32);
    if line.note.is_empty() {
        sheet.line(&line.name, (x, 0., room, h), strong, 0.);
    } else {
        let top = ((h - one - two) / 2.).max(0.);
        sheet.line(&line.name, (x, top, room, one), strong, 0.);
        sheet.line(&line.note, (x, top + one, room, two), small, 0.);
    }

    let label = match line.act {
        Act::None => return,
        Act::Stop => "Stop",
        Act::Force => "Force stop",
        Act::Ask => "Stop\u{2026}",
    };
    let (back, text) = if line.act == Act::Force {
        (RED, [255; 3])
    } else if i == 0 {
        (colors.accent, colors.on_accent)
    } else {
        (mix(colors.back, colors.text, 0.12), colors.text)
    };
    let at = button.loc - rect.loc;
    let place = (
        at.x as f32,
        at.y as f32,
        button.size.w as f32,
        button.size.h as f32,
    );
    press(
        sheet,
        layout,
        colors,
        place,
        (label, back, text),
        hover,
        focus,
    );
}

/// A button. Only its colour changes under the pointer, never its shape.
fn press(
    sheet: &mut Sheet,
    layout: &Layout,
    colors: &Colors,
    place: (f32, f32, f32, f32),
    (label, back, text): (&str, Rgb, Rgb),
    hover: bool,
    focus: bool,
) {
    let radius = layout.px(10) as f32;
    let back = if hover { mix(back, text, 0.14) } else { back };
    sheet.fill(place, radius, &paint(back));
    if focus {
        sheet.outline(place, radius, colors.text);
    }
    let style = Style {
        px: layout.px(15),
        rgb: text,
        weight: Weight::SEMIBOLD,
    };
    sheet.line(label, place, style, 0.5);
}

fn foot(sheet: &mut Sheet, layout: &Layout, colors: &Colors, hint: &str, hover: bool, focus: bool) {
    let at = layout.keep.loc - layout.parts[FOOT].loc;
    let [x, y, w, h] = [at.x, at.y, layout.keep.size.w, layout.keep.size.h].map(|n| n as f32);
    let back = mix(colors.back, colors.text, 0.12);
    let face = ("Keep everything running", back, colors.text);
    press(sheet, layout, colors, (x, y, w, h), face, hover, focus);
    let left = x + w + layout.px(18) as f32;
    let room = layout.parts[FOOT].size.w as f32 - left;
    let style = Style {
        px: layout.px(13),
        rgb: colors.quiet(),
        weight: Weight::NORMAL,
    };
    sheet.line(hint, (left, y, room, h), style, 0.);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(id: u64, act: Act) -> Line {
        Line {
            id,
            name: format!("App {id}"),
            note: "Started by T3 Code".into(),
            bytes: id << 30,
            act,
        }
    }

    fn shown(view: &View) -> Shown<'_> {
        Shown {
            question: None,
            kind: Kind::Ram,
            total: 64 << 30,
            view,
            enough: false,
            hint: "",
            hover: None,
            focus: None,
        }
    }

    #[test]
    fn every_part_fits_on_small_and_large_screens() {
        for (w, h) in [
            (1024, 600),
            (1024, 768),
            (1280, 720),
            (2560, 1440),
            (1080, 1920),
            // At 200 %: Full HD, the same upright, 1366x768, 1280x720, 1024x768.
            (960, 540),
            (540, 960),
            (683, 384),
            (640, 360),
            (512, 384),
        ] {
            let layout = Layout::new((w, h).into());
            let screen = Rect::from_size((w, h).into());
            let mut low = 0;
            for i in [HEAD, BAR, 0, 1, 2, 3, 4, 5, FOOT] {
                let part = layout.parts[i];
                assert!(screen.contains_rect(part), "{w}x{h}: part {i} at {part:?}");
                assert!(part.loc.y >= low, "{w}x{h}: part {i} overlaps");
                low = part.loc.y + part.size.h;
            }
            for i in 0..ROWS {
                assert!(layout.parts[i].contains_rect(layout.button(i)));
                // Room for two lines of text and the line below them.
                assert!(layout.parts[i].size.h >= layout.px(44), "{w}x{h}");
            }
            assert!(layout.parts[ANSWER].contains_rect(layout.go));
            assert!(layout.parts[ANSWER].contains_rect(layout.back));
            assert!(!layout.go.overlaps(layout.back));
        }
    }

    #[test]
    fn only_buttons_that_do_something_take_a_click() {
        let layout = Layout::new((1920, 1080).into());
        let rows = vec![line(7, Act::Ask), line(8, Act::None), line(9, Act::Stop)];
        let view = View {
            used: 60 << 30,
            rows: Some(rows),
            ..View::default()
        };
        let middle = |i: usize| {
            let b = layout.button(i);
            b.loc + Point::from((b.size.w / 2, b.size.h / 2))
        };
        let mut now = shown(&view);
        assert_eq!(layout.hit(&now, middle(0)), Some(Hit::Row(7)));
        assert_eq!(layout.hit(&now, middle(1)), None);
        assert_eq!(layout.hit(&now, middle(2)), Some(Hit::Row(9)));
        assert_eq!(layout.hit(&now, middle(3)), None);
        assert_eq!(layout.hit(&now, layout.keep.loc), Some(Hit::Keep));
        assert_eq!(layout.hit(&now, layout.parts[0].loc), None);
        now.enough = true;
        assert_eq!(layout.hit(&now, middle(0)), None);
        assert_eq!(layout.hit(&now, layout.keep.loc), None);
        assert_eq!(layout.hit(&now, layout.go.loc), Some(Hit::Keep));
    }

    #[test]
    fn while_a_password_is_asked_for_the_list_takes_no_click() {
        let layout = Layout::new((1920, 1080).into());
        let view = View {
            rows: Some(vec![line(7, Act::Ask), line(8, Act::Stop)]),
            ..View::default()
        };
        let asks = Shown {
            question: Some(Question {
                name: "script",
                more: "",
                label: "Password",
                dots: 0,
                plain: "",
            }),
            ..shown(&view)
        };
        assert_eq!(layout.hit(&asks, layout.go.loc), Some(Hit::Go));
        assert_eq!(layout.hit(&asks, layout.back.loc), Some(Hit::Keep));
        for place in [layout.button(0).loc, layout.button(1).loc, layout.keep.loc] {
            assert_eq!(layout.hit(&asks, place), None);
        }
    }

    #[test]
    fn a_part_is_drawn_again_only_when_it_changes() {
        let mut kit = Kit::new(&TextRenderer::new());
        kit.fit((1280, 800).into(), 1.);
        let mut view = View {
            used: 60 << 30,
            rows: Some(vec![line(1, Act::Stop), line(2, Act::Stop)]),
            ..View::default()
        };
        let keys = |kit: &Kit| {
            kit.sets[kit.at]
                .parts
                .iter()
                .map(|p| p.0.clone())
                .collect::<Vec<_>>()
        };
        let green = [0.2, 0.7, 0.4];
        kit.draw(&shown(&view), true, green);
        let first = keys(&kit);
        assert!(first.iter().all(Option::is_some));
        assert_eq!(first[5], Some(Key::Empty));
        kit.draw(
            &Shown {
                hover: Some(Hit::Row(2)),
                ..shown(&view)
            },
            true,
            green,
        );
        let hover = keys(&kit);
        let changed = |a: &[Option<Key>], b: &[Option<Key>]| {
            (0..PARTS).filter(|i| a[*i] != b[*i]).collect::<Vec<_>>()
        };
        assert_eq!(changed(&first, &hover), [1]);
        view.closed = Some("script".into());
        kit.draw(&shown(&view), true, green);
        assert_eq!(changed(&first, &keys(&kit)), [HEAD]);
    }

    /// Needs a graphics card, like the other tests that draw with it.
    #[test]
    fn every_part_shows_whole_at_every_scale() {
        use smithay::backend::renderer::element::Element;
        let Some(mut renderer) = crate::switcher::tests::headless_renderer() else {
            return;
        };
        let view = View {
            used: 60 << 30,
            rows: Some((1..=6).map(|id| line(id, Act::Stop)).collect()),
            ..View::default()
        };
        for scale in [1., 1.25, 1.5, 2.] {
            let mut kit = Kit::new(&TextRenderer::new());
            kit.fit((1024, 768).into(), scale);
            kit.draw(&shown(&view), true, [0.2, 0.7, 0.4]);
            let mut out = Vec::new();
            assert!(kit.elements(&mut renderer, &mut out));
            let set = &kit.sets[kit.at];
            let used = set.parts.iter().zip(set.layout.parts);
            let places: Vec<_> = used
                .filter(|((key, _), _)| key.as_ref() != Some(&Key::Empty))
                .map(|(_, rect)| rect)
                .collect();
            // The glow is the last one.
            assert_eq!(out.len(), places.len() + 1);
            for (e, place) in out.iter().zip(places) {
                let (w, h) = pixels(place.size, scale);
                assert_eq!(e.src().size, (f64::from(w), f64::from(h)).into());
                let shown = e.geometry(scale.into()).size;
                assert!((shown.w - w).abs() <= 1 && (shown.h - h).abs() <= 1);
            }
            let glow = out[out.len() - 1].src().size;
            assert_eq!(glow, (f64::from(GLOW.0), f64::from(GLOW.1)).into());
        }
    }

    #[test]
    fn no_two_programs_have_the_same_colour() {
        // Green, blue, amber, red, violet, grey.
        for accent in [
            [0.23, 0.6, 0.3],
            [0.2, 0.5, 0.9],
            [0.9, 0.6, 0.1],
            [0.85, 0.2, 0.25],
            [0.5, 0.3, 0.8],
            [0.5; 3],
        ] {
            let colors = Colors::new(true, accent);
            let row: Vec<_> = (0..4).map(|i| colors.row(i)).collect();
            for (i, a) in row.iter().enumerate() {
                for b in &row[i + 1..] {
                    assert!(apart(*a, *b) >= 35., "{accent:?}: {a:?} and {b:?}");
                }
            }
        }
    }

    #[test]
    fn displays_share_what_has_the_same_size() {
        let mut kit = Kit::new(&TextRenderer::new());
        let output = |size: (i32, i32), scale| Ready {
            output: WeakOutput::default(),
            size: size.into(),
            scale,
        };
        // Two landscape displays, one on its side, and one with a scale.
        let all = [
            output((1920, 1080), 1.),
            output((2560, 1440), 1.),
            output((1080, 1920), 1.),
            output((1920, 1080), 2.),
        ];
        let used: Vec<_> = all
            .iter()
            .map(|r| (kit.fit(r.size, r.scale), kit.at).1)
            .collect();
        assert_eq!(used, [0, 0, 1, 2]);
        // The parts are shared, but not where they are.
        assert_eq!(kit.sets[0].layout, Layout::new((2560, 1440).into()));
        kit.fit((1920, 1080).into(), 1.);
        assert_eq!(kit.sets[0].layout, Layout::new((1920, 1080).into()));
        // The one with the scale is gone.
        kit.keep(&all[..3]);
        assert_eq!(kit.sets.len(), 2);
        kit.fit((1080, 1920).into(), 1.);
        assert_eq!((kit.at, kit.sets.len()), (1, 2));
    }

    #[test]
    fn sizes_read_like_the_monitor() {
        assert_eq!(size(617 << 20), "617 MB");
        assert_eq!(size(64 << 30), "64 GB");
        assert_eq!(size(56_142_540 << 10), "53.5 GB");
    }
}
