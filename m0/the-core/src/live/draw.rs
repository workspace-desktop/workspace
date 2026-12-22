//! Per-session live overlays. Coordinates enter and leave through Picture.
//! Core supplies only checked pictures and the visible windows in front-to-back order.
use super::pill::{self, element, rect, Note, Painter, Pill, Style};
use crate::overlay::OverlayElement;
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{element::memory::MemoryRenderBuffer, gles::GlesRenderer},
    },
    utils::{Logical, Point, Rectangle, Transform},
};
use std::time::Instant;
use voice_protocol::live::{Area, Point as Pixel, Shape, TaskId, ToHelper, MAX_POINTS, MAX_SHAPES};

pub(super) type Rect = Rectangle<i32, Logical>;
pub(super) type Pos = Point<f64, Logical>;
type Window = (u64, Rect);

pub(super) struct View<'a> {
    pub output: Rect,
    pub work: Rect,
    pub scale: f64,
    pub dark: bool,
    pub accent: [f32; 3],
    pub reduced: bool,
    pub windows: &'a [Window],
    pub primary: bool,
    pub listening: bool,
    /// Voice's own label or card is on a screen. That alone says that Voice
    /// listens, and the pill only shows work.
    pub quiet: bool,
    /// The label of a conversation shows. It says what the tasks do, so the
    /// pill stays away on every screen.
    pub stay: bool,
    pub sharing: bool,
    /// Who gets the pictures. None only if they stay on this computer.
    pub company: Option<&'static str>,
    /// Who got the words of the answer that shows.
    pub words: Option<&'static str>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Picture {
    pub frame: u64,
    pub rect: Rect,
    pub width: u32,
    pub height: u32,
}

impl Picture {
    fn valid(self) -> bool {
        self.width > 0
            && self.height > 0
            && self.rect.size.w > 0
            && self.rect.size.h > 0
            && self.rect.size.w <= 32768
            && self.rect.size.h <= 32768
    }
    fn map(self, p: Pixel) -> Option<Pos> {
        if !self.valid()
            || !(0. ..=self.width as f32).contains(&p.x)
            || !(0. ..=self.height as f32).contains(&p.y)
        {
            return None;
        }
        Some(
            self.rect.loc.to_f64()
                + Point::from((
                    p.x as f64 * self.rect.size.w as f64 / self.width as f64,
                    p.y as f64 * self.rect.size.h as f64 / self.height as f64,
                )),
        )
    }
    fn area(self, a: Area) -> Option<Rect> {
        let start = self.map(Pixel { x: a.x, y: a.y })?;
        let end = self.map(Pixel {
            x: a.x + a.w,
            y: a.y + a.h,
        })?;
        Some(Rect::from_extremities(
            start.to_i32_floor(),
            end.to_i32_ceil(),
        ))
    }
    fn pixel(self, pos: Pos) -> Option<Pixel> {
        if !self.valid() || !self.rect.to_f64().contains(pos) {
            return None;
        }
        let local = pos - self.rect.loc.to_f64();
        Some(Pixel {
            x: (local.x * self.width as f64 / self.rect.size.w as f64).min((self.width - 1) as f64)
                as f32,
            y: (local.y * self.height as f64 / self.rect.size.h as f64)
                .min((self.height - 1) as f64) as f32,
        })
    }
}

#[derive(Clone, Copy)]
struct Anchor {
    target: Rect,
    owner: Option<Window>,
}
impl Anchor {
    fn new(target: Rect, windows: &[Window]) -> Self {
        let centre = target.loc + Point::from((target.size.w / 2, target.size.h / 2));
        Self {
            target,
            owner: windows.iter().find(|(_, r)| r.contains(centre)).copied(),
        }
    }
    fn locate<'a>(&self, v: &View<'a>) -> Option<(Rect, &'a [Window])> {
        let mut r = self.target;
        let above = if let Some((id, old)) = self.owner {
            let i = v.windows.iter().position(|(w, _)| *w == id)?;
            let current = v.windows[i].1;
            // A reflow needs a new picture.
            if current.size != old.size {
                return None;
            }
            r.loc += current.loc - old.loc;
            &v.windows[..i]
        } else {
            v.windows
        };
        if !v.output.overlaps(r) || above.iter().any(|(_, window)| window.overlaps(r)) {
            return None;
        }
        Some((r, above))
    }
}

fn place_note(
    area: Rect,
    target: Rect,
    w: i32,
    h: i32,
    above: &[Window],
    avoid: &[Rect],
) -> Option<Rect> {
    if area.size.w < w || area.size.h < h {
        return None;
    }
    let x = target.loc.x;
    let y = target.loc.y;
    let right = x + target.size.w;
    let bottom = y + target.size.h;
    let cx = (x + right - w) / 2;
    let cy = (y + bottom - h) / 2;
    // A row has little room at either end. Prefer the space just below
    // it, then above it, before moving the note toward a screen edge.
    let row = target.size.w >= 3 * target.size.h && target.size.w >= w;
    let gap = if row {
        12
    } else {
        18 + target.size.w.max(target.size.h).min(225) / 10
    };
    let sides = [(right + gap, cy), (x - w - gap, cy)];
    let vertical = [(cx, bottom + gap), (cx, y - h - gap)];
    let (first, second) = if row {
        (vertical, sides)
    } else {
        (sides, vertical)
    };
    [
        first[0],
        first[1],
        second[0],
        second[1],
        (right + gap, y),
        (x - w - gap, y),
        (x, bottom + gap),
        (x, y - h - gap),
        (right - w, bottom + gap),
        (right - w, y - h - gap),
    ]
    .into_iter()
    .map(|(x, y)| {
        rect(
            x.clamp(area.loc.x, area.loc.x + area.size.w - w),
            y.clamp(area.loc.y, area.loc.y + area.size.h - h),
            w,
            h,
        )
    })
    .find(|r| {
        !r.overlaps(target)
            && !above.iter().any(|(_, window)| r.overlaps(*window))
            && !avoid.iter().any(|other| r.overlaps(*other))
    })
}

// Stamp a round nib along short segments into sparse tiles. A diagonal across
// a 4K screen must not allocate or upload a 4K transparent texture.
const TILE: i32 = 64;
const MAX_TILES: usize = 160;
const MAX_SAMPLES: usize = 4096;
#[derive(Default)]
struct Trace {
    points: Vec<Pos>,
    bounds: Option<Rect>,
    tiles: Vec<((i32, i32), MemoryRenderBuffer)>,
    style: Option<Style>,
    painted: usize,
}
impl Trace {
    fn push(&mut self, p: Pos) -> bool {
        let last = self.points.last().copied().unwrap_or(p);
        let d = p - last;
        let n = (d.x.hypot(d.y) / 6.).ceil().max(1.) as usize;
        if self.points.len() + n > MAX_SAMPLES {
            return false;
        }
        let dot = Rect::new(p.to_i32_floor() - Point::from((3, 3)), (7, 7).into());
        self.bounds = Some(self.bounds.map_or(dot, |r| r.merge(dot)));
        self.points
            .extend((1..=n).map(|i| last + d.upscale(i as f64 / n as f64)));
        true
    }
    fn advance(&mut self, style: Style, t: f64, budget: &mut usize, free: &mut usize) -> bool {
        // A window can straddle differently scaled outputs. Keep the sharper raster.
        let mut style = style;
        if let Some(old) = self.style {
            style.scale = old.scale.max(style.scale);
        }
        if self.style != Some(style) {
            *free += self.tiles.len();
            self.tiles.clear();
            self.painted = 0;
            self.style = Some(style);
        }
        let limit = (self.points.len() as f64 * t).ceil() as usize;
        let scale = style.scale;
        while self.painted < limit && *budget > 0 {
            let b = self.points[self.painted];
            let a = self.points[self.painted.saturating_sub(1)];
            let range = |a: f64, b: f64| {
                ((a.min(b) - 4.).floor() as i32).div_euclid(TILE)
                    ..=((a.max(b) + 4.).ceil() as i32).div_euclid(TILE)
            };
            for y in range(a.y, b.y) {
                for x in range(a.x, b.x) {
                    let i = match self.tiles.iter().position(|(k, _)| *k == (x, y)) {
                        Some(i) => i,
                        None if *free > 0 => {
                            *free -= 1;
                            let size = TILE * scale;
                            self.tiles.push((
                                (x, y),
                                MemoryRenderBuffer::new(
                                    Fourcc::Abgr8888,
                                    (size, size),
                                    scale,
                                    Transform::Normal,
                                    None,
                                ),
                            ));
                            self.tiles.len() - 1
                        }
                        None => continue,
                    };
                    let origin = Point::from(((x * TILE) as f64, (y * TILE) as f64));
                    let _ = self.tiles[i]
                        .1
                        .render()
                        .draw::<_, ()>(|dst| Ok(vec![segment(dst, a - origin, b - origin, style)]));
                }
            }
            self.painted += 1;
            *budget -= 1;
        }
        self.painted < limit || t < 1.
    }

    fn emit(
        &self,
        renderer: &mut GlesRenderer,
        v: &View,
        out: &mut Vec<OverlayElement>,
        delta: Pos,
        alpha: f32,
    ) {
        for &((x, y), ref pixels) in &self.tiles {
            element(
                renderer,
                v,
                out,
                pixels,
                delta + Point::from(((x * TILE) as f64, (y * TILE) as f64)),
                alpha,
            );
        }
    }
}

fn segment(dst: &mut [u8], a: Pos, b: Pos, style: Style) -> Rectangle<i32, smithay::utils::Buffer> {
    let s = style.scale as f64;
    let size = TILE * style.scale;
    let a = a.upscale(s);
    let b = b.upscale(s);
    let delta = b - a;
    let length2 = (delta.x * delta.x + delta.y * delta.y).max(0.00001);
    let radius = 2.8 * s + 0.5;
    let range = |a: f64, b: f64| {
        ((a.min(b) - radius).floor() as i32).clamp(0, size)
            ..((a.max(b) + radius).ceil() as i32).clamp(0, size)
    };
    let xs = range(a.x, b.x);
    let ys = range(a.y, b.y);
    let rim = if crate::accent::wants_dark_text(style.accent.map(|v| v as f32 / 255.)) {
        12.
    } else {
        255.
    };
    for y in ys.clone() {
        for x in xs.clone() {
            let u = x as f64 + 0.5 - a.x;
            let v = y as f64 + 0.5 - a.y;
            let t = ((u * delta.x + v * delta.y) / length2).clamp(0., 1.);
            let d = (u - t * delta.x).hypot(v - t * delta.y);
            let ink = (1.65 * s + 0.5 - d).clamp(0., 1.);
            let edge = (radius - d).clamp(0., 1.) * 0.88 * (1. - ink);
            let alpha = ((ink + edge) * 255.) as u8;
            let i = ((y * size + x) * 4) as usize;
            if alpha > dst[i + 3] {
                dst[i..i + 3]
                    .copy_from_slice(&style.accent.map(|c| (c as f64 * ink + rim * edge) as u8));
                dst[i + 3] = alpha;
            }
        }
    }
    Rectangle::new(
        (xs.start, ys.start).into(),
        (xs.len() as i32, ys.len() as i32).into(),
    )
}

#[derive(Default)]
pub(super) struct Ink {
    picture: Option<Picture>,
    strokes: Vec<Vec<Pixel>>,
    trace: Vec<Trace>,
    drawing: bool,
    split: bool,
    count: usize,
}
impl Ink {
    pub fn start(&mut self, picture: Picture, pos: Pos) {
        if self.picture != Some(picture) {
            *self = Self::default();
        }
        self.picture = Some(picture);
        self.drawing = true;
        self.split = true;
        self.motion(pos);
    }
    pub fn motion(&mut self, pos: Pos) {
        if !self.drawing {
            return;
        }
        let Some(p) = self.picture.and_then(|pic| pic.pixel(pos)) else {
            self.split = true;
            return;
        };
        if self.count >= 1024 {
            return;
        }
        if self.split || self.strokes.last().is_some_and(|s| s.len() >= MAX_POINTS) {
            if self.strokes.len() >= 32 {
                return;
            }
            self.strokes.push(Vec::new());
            self.trace.push(Trace::default());
            self.split = false;
        }
        let Some((stroke, path)) = self.strokes.last_mut().zip(self.trace.last_mut()) else {
            return;
        };
        if stroke.len() >= MAX_POINTS || stroke.last() == Some(&p) {
            return;
        }
        if path.push(pos) {
            stroke.push(p);
            self.count += 1;
        }
    }
    pub fn end(&mut self) {
        self.drawing = false;
    }
    pub fn take(&mut self) -> Option<ToHelper> {
        let ink = std::mem::take(self);
        if ink.count == 0 {
            return None;
        }
        Some(ToHelper::Ink {
            frame: ink.picture?.frame,
            strokes: ink.strokes,
        })
    }
}

enum Kind {
    Note(String, Note),
    Path(Trace),
}
struct Mark {
    anchor: Anchor,
    kind: Kind,
}
impl Mark {
    fn new(pic: Picture, shape: &Shape, windows: &[Window]) -> Option<Self> {
        if !shape.valid() {
            return None;
        }
        let mut trace = Trace::default();
        let mut push = |p| trace.push(p).then_some(());
        let target = match shape {
            Shape::Note { beside, text } => {
                return Some(Self {
                    anchor: Anchor::new(pic.area(*beside)?, windows),
                    kind: Kind::Note(text.clone(), Note::default()),
                })
            }
            Shape::Circle { around } => {
                let r = pic.area(*around)?;
                let (w, h) = (r.size.w as f64 / 2., r.size.h as f64 / 2.);
                // A slightly uneven superellipse clears the corners of a button.
                for i in 0..=96 {
                    let a = -1.05 + std::f64::consts::TAU * 1.03 * i as f64 / 96.;
                    let (y, x) = a.sin_cos();
                    let k = (x.powi(4) + y.powi(4)).powf(-0.25);
                    push(
                        r.loc.to_f64()
                            + Point::from((
                                w + x * k * (w * 1.19 + 7.) + y * 1.5,
                                h + y * k * (h * 1.19 + 6.) - x * 1.5,
                            )),
                    )?;
                }
                r
            }
            Shape::Highlight { area } => {
                let r = pic.area(*area)?;
                let (w, h) = (r.size.w as f64, r.size.h as f64);
                for p in [
                    (-4., -4.),
                    (w + 4., -4.),
                    (w + 4., h + 4.),
                    (-4., h + 4.),
                    (-4., -4.),
                ] {
                    push(r.loc.to_f64() + Point::from(p))?;
                }
                r
            }
            Shape::Line { points } => {
                let mut r = Rect::new(pic.map(points[0])?.to_i32_floor(), (1, 1).into());
                for p in points {
                    let pos = pic.map(*p)?;
                    push(pos)?;
                    r = r.merge(Rect::new(pos.to_i32_floor(), (1, 1).into()));
                }
                r
            }
            Shape::Arrow { from, to } => {
                let a = pic.map(*from)?;
                let b = pic.map(*to)?;
                let d = b - a;
                let arm = d.upscale((14. / d.x.hypot(d.y).max(1.)).min(0.4));
                let wing = Point::from((-arm.y * 0.5, arm.x * 0.5));
                for p in [a, b, b - arm + wing, b, b - arm - wing] {
                    push(p)?;
                }
                Rect::new(b.to_i32_floor(), (1, 1).into())
            }
        };
        Some(Self {
            anchor: Anchor::new(target, windows),
            kind: Kind::Path(trace),
        })
    }
}

struct Layer {
    task: TaskId,
    marks: Vec<Mark>,
    start: Instant,
    clear: Option<Instant>,
}

struct Pointer {
    anchor: Anchor,
    from: Pos,
    to: Pos,
    start: Instant,
    image: Option<(Style, MemoryRenderBuffer)>,
}
impl Pointer {
    fn position(&self, now: Instant, reduced: bool) -> Pos {
        let t = if reduced {
            1.
        } else {
            (now.saturating_duration_since(self.start).as_secs_f64() / 0.14).min(1.)
        };
        self.to + (self.from - self.to).upscale((1. - t).powi(3))
    }
    fn image(style: Style) -> MemoryRenderBuffer {
        use tiny_skia::*;
        let s = style.scale;
        let mut pixels = Pixmap::new((32 * s) as u32, (32 * s) as u32).unwrap();
        let mut p = PathBuilder::new();
        p.move_to(4., 4.);
        p.line_to(26., 13.);
        p.line_to(17., 17.);
        p.line_to(13., 26.);
        p.close();
        let path = p.finish().unwrap();
        let mut paint = Paint::default();
        let transform = Transform::from_scale(s as f32, s as f32);
        for (width, c) in [(6., [24, 24, 30]), (4., [255, 255, 255])] {
            paint.set_color_rgba8(c[0], c[1], c[2], 255);
            pixels.stroke_path(
                &path,
                &paint,
                &Stroke {
                    width,
                    line_join: LineJoin::Round,
                    ..Default::default()
                },
                transform,
                None,
            );
        }
        let [r, g, b] = style.accent;
        paint.set_color_rgba8(r, g, b, 255);
        pixels.fill_path(&path, &paint, FillRule::Winding, transform, None);
        pill::texture(&pixels, s)
    }
}

#[derive(Default)]
pub(super) struct Ui {
    pub pill: Pill,
    pub ink: Ink,
    pub(super) painter: Painter,
    layers: Vec<Layer>,
    pointer: Option<Pointer>,
    /// Where the notes are, so that the W does not cover them.
    pub notes: Vec<Rect>,
}

impl Ui {
    /// Only call after Core has checked the grant and the picture. Reject the
    /// entire batch on a bad coordinate, leaving the previous drawing intact.
    pub fn replace(
        &mut self,
        task: TaskId,
        picture: Picture,
        shapes: &[Shape],
        windows: &[Window],
        now: Instant,
    ) -> bool {
        if shapes.is_empty() {
            self.clear(task, now);
            return true;
        }
        if shapes.len()
            + self
                .layers
                .iter()
                .filter(|l| l.task != task)
                .map(|l| l.marks.len())
                .sum::<usize>()
            > MAX_SHAPES
        {
            return false;
        }
        let Some(marks) = shapes
            .iter()
            .map(|shape| Mark::new(picture, shape, windows))
            .collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        self.layers.retain(|l| l.task != task);
        self.layers.push(Layer {
            task,
            marks,
            start: now,
            clear: None,
        });
        true
    }
    /// The place it drew on or pointed at last.
    /// The flag tells that a note will stand beside it.
    pub fn drawn(&self) -> Option<(Rect, bool)> {
        let marks = &self.layers.last()?.marks;
        let note = marks.iter().any(|m| matches!(m.kind, Kind::Note(..)));
        Some((marks.first()?.anchor.target, note))
    }
    pub fn pointed(&self) -> Option<(Rect, bool)> {
        Some((self.pointer.as_ref()?.anchor.target, false))
    }
    pub fn clear(&mut self, task: TaskId, now: Instant) {
        for layer in &mut self.layers {
            if layer.task == task {
                layer.clear.get_or_insert(now);
            }
        }
    }
    pub fn point(&mut self, picture: Picture, to: Pixel, windows: &[Window], now: Instant) {
        let Some(to) = picture.map(to) else {
            return;
        };
        let old = self.pointer.take();
        let from = old
            .as_ref()
            .map(|p| p.position(now, false))
            .unwrap_or(to + Point::from((-60., 36.)));
        self.pointer = Some(Pointer {
            anchor: Anchor::new(Rect::new(to.to_i32_floor(), (1, 1).into()), windows),
            from,
            to,
            start: now,
            image: old.and_then(|p| p.image),
        });
    }
    /// Append front to back. Request another frame only while this returns true.
    pub fn elements(
        &mut self,
        renderer: &mut GlesRenderer,
        v: View,
        now: Instant,
        out: &mut Vec<OverlayElement>,
    ) -> bool {
        let mut redraw = v.primary
            && self
                .pill
                .elements(&mut self.painter, renderer, &v, now, out);
        self.notes.retain(|r| !r.overlaps(v.output));
        self.layers.retain(|l| {
            l.clear
                .is_none_or(|t| !v.reduced && now.saturating_duration_since(t).as_millis() < 140)
        });
        if self.layers.is_empty() && self.pointer.is_none() && self.ink.trace.is_empty() {
            return redraw;
        }
        let style = Style::new(&v);
        let mut avoid = Vec::new();
        if v.primary {
            avoid.push(self.pill.bounds);
        }
        if let Some(p) = &mut self.pointer {
            let time = now.saturating_duration_since(p.start).as_secs_f64();
            if time >= 0.58 {
                self.pointer = None;
            } else {
                redraw = true;
                if let Some((r, _)) = p.anchor.locate(&v) {
                    let pos = p.position(now, v.reduced) + (r.loc - p.anchor.target.loc).to_f64();
                    if p.image.as_ref().is_none_or(|(s, _)| *s != style) {
                        p.image = Some((style, Pointer::image(style)));
                    }
                    if let Some((_, img)) = &p.image {
                        let alpha = if v.reduced {
                            1.
                        } else {
                            ((0.58 - time) / 0.14).min(1.) as f32
                        };
                        element(renderer, &v, out, img, pos - Point::from((4., 4.)), alpha);
                    }
                    avoid.push(Rect::new(pos.to_i32_floor(), (30, 30).into()));
                }
            }
        }
        let mut free = MAX_TILES;
        for layer in &self.layers {
            for mark in &layer.marks {
                if let Kind::Path(trace) = &mark.kind {
                    free = free.saturating_sub(trace.tiles.len());
                }
                if let Some((r, _)) = mark.anchor.locate(&v) {
                    avoid.push(r);
                }
            }
        }
        for path in &self.ink.trace {
            free = free.saturating_sub(path.tiles.len());
        }
        let mut budget = 384;
        if self.ink.picture.is_some_and(|p| p.rect.overlaps(v.output)) {
            for path in &mut self.ink.trace {
                redraw |= path.advance(style, 1., &mut budget, &mut free);
                path.emit(renderer, &v, out, Pos::default(), 1.);
            }
        }
        for layer in &mut self.layers {
            let elapsed = now.saturating_duration_since(layer.start).as_secs_f64();
            let t = if v.reduced {
                1.
            } else {
                (elapsed / 0.23).min(1.)
            };
            let alpha = if let Some(clear) = layer.clear {
                redraw = true;
                (1. - now.saturating_duration_since(clear).as_secs_f32() / 0.14).max(0.)
            } else {
                1.
            };
            for mark in &mut layer.marks {
                let Some((target, above)) = mark.anchor.locate(&v) else {
                    continue;
                };
                match &mut mark.kind {
                    Kind::Note(text, note) => {
                        let centre =
                            target.loc + Point::from((target.size.w / 2, target.size.h / 2));
                        if !v.output.contains(centre) {
                            continue;
                        }
                        let Some((image, w, h)) = note.image(
                            &mut self.painter,
                            style,
                            text,
                            v.work.size.w - 48,
                            &mut redraw,
                        ) else {
                            continue;
                        };
                        if let Some(r) = place_note(v.work, target, *w, *h, above, &avoid) {
                            avoid.push(r);
                            self.notes.push(r);
                            let amount = (t * 1.6).min(1.);
                            redraw |= amount < 1.;
                            element(
                                renderer,
                                &v,
                                out,
                                image,
                                r.loc.to_f64() + Point::from((0., (1. - amount) * 4.)),
                                amount as f32 * alpha,
                            );
                        }
                    }
                    Kind::Path(path) => {
                        let delta = target.loc - mark.anchor.target.loc;
                        if let Some(mut bounds) = path.bounds {
                            bounds.loc += delta;
                            if above.iter().any(|(_, window)| window.overlaps(bounds))
                                || bounds
                                    .intersection(v.output)
                                    .is_some_and(|r| !v.work.contains_rect(r))
                            {
                                continue;
                            }
                        }
                        redraw |=
                            path.advance(style, 1. - (1. - t).powi(2), &mut budget, &mut free);
                        path.emit(renderer, &v, out, delta.to_f64(), alpha);
                    }
                }
            }
        }
        redraw
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn picture() -> Picture {
        Picture {
            frame: 5,
            rect: rect(-800, 25, 800, 400),
            width: 1200,
            height: 600,
        }
    }
    fn view(windows: &[Window]) -> View<'_> {
        View {
            output: picture().rect,
            work: rect(-800, 60, 800, 365),
            windows,
            scale: 1.5,
            primary: true,
            listening: false,
            quiet: false,
            stay: false,
            sharing: true,
            company: None,
            words: None,
            reduced: false,
            dark: true,
            accent: crate::accent::DEFAULT,
        }
    }

    #[test]
    fn moves_with_visible_owner_and_hides_under_other_windows() {
        let w = (73, rect(-700, 75, 400, 300));
        let a = Anchor::new(rect(-650, 90, 90, 45), &[w]);
        let moved = (73, rect(-500, 95, 400, 300));
        assert_eq!(
            a.locate(&view(&[moved])).unwrap().0,
            rect(-450, 110, 90, 45)
        );
        let cover = (1, rect(-400, 110, 40, 40));
        assert!(a.locate(&view(&[cover, moved])).is_none());
        assert!(a.locate(&view(&[moved, cover])).is_some());
        assert!(a.locate(&view(&[])).is_none());
        assert!(a.locate(&view(&[(73, rect(-500, 95, 360, 290))])).is_none());
    }

    #[test]
    fn a_full_row_keeps_its_note_close_even_next_to_the_pill() {
        let area = rect(0, 0, 1920, 1080);
        let target = rect(110, 125, 1700, 42);
        let note = place_note(area, target, 240, 72, &[], &[rect(770, 8, 380, 64)]).unwrap();
        assert!(!note.overlaps(target));
        assert!(note.loc.y >= 167 && note.loc.y <= 183);
        assert!(note.loc.x > 700 && note.loc.x < 1020);
    }

    #[test]
    fn cards_dodge_edges_other_targets_and_the_panel_or_stay_hidden() {
        let area = view(&[]).work;
        for target in [
            rect(-799, 61, 100, 60),
            rect(-120, 350, 100, 60),
            rect(-430, 190, 115, 40),
        ] {
            let first = place_note(area, target, 240, 72, &[], &[]).unwrap();
            let second = place_note(area, target, 240, 72, &[], &[first]).unwrap();
            assert!(area.contains_rect(first) && area.contains_rect(second));
            assert!(!first.overlaps(second) && !second.overlaps(target) && !first.overlaps(target));
        }
        assert!(place_note(area, area, 170, 54, &[], &[]).is_none());
    }

    #[test]
    fn ink_is_bounded_and_stays_with_the_picture() {
        let mut ink = Ink::default();
        ink.start(picture(), (-700., 125.).into());
        ink.motion((-600., 165.).into());
        ink.motion((1., 250.).into());
        ink.motion((-200., 190.).into());
        ink.end();
        ink.motion((-300., 250.).into());
        let Some(ToHelper::Ink { frame, strokes }) = ink.take() else {
            panic!()
        };
        assert_eq!(frame, 5);
        assert_eq!(
            strokes,
            vec![
                vec![Pixel { x: 150., y: 150. }, Pixel { x: 300., y: 210. }],
                vec![Pixel { x: 900., y: 247.5 }]
            ]
        );
        assert!(ink.take().is_none());
        ink.start(picture(), (-800., 25.).into());
        for i in 0..5000 {
            ink.motion(((-700 + i % 50) as f64, 250.).into());
        }
        assert!(ink.count <= 1024 && ink.strokes.iter().all(|s| s.len() <= MAX_POINTS));
        assert!(
            serde_json::to_vec(&ink.take().unwrap()).unwrap().len()
                < voice_protocol::live::MAX_LIVE_BYTES
        );
    }

    #[test]
    fn bad_replacements_leave_both_tasks_alone() {
        let now = Instant::now();
        let mut ui = Ui::default();
        let a = Area {
            x: 80.,
            y: 110.,
            w: 92.,
            h: 66.,
        };
        let shape = Shape::Circle { around: a };
        let line = Shape::Line {
            points: vec![Pixel { x: 0., y: 0. }, Pixel { x: 105., y: 4. }],
        };
        assert!(ui.replace(TaskId(1), picture(), &[shape, line], &[], now));
        assert!(ui.replace(
            TaskId(2),
            picture(),
            &[Shape::Highlight { area: a }],
            &[],
            now
        ));
        for x in [f32::NAN, -1., 1201.] {
            assert!(!ui.replace(
                TaskId(1),
                picture(),
                &[Shape::Arrow {
                    from: Pixel { x, y: 0. },
                    to: Pixel { x: 2., y: 4. }
                }],
                &[],
                now
            ));
        }
        assert_eq!(ui.layers.len(), 2);
        assert_eq!(ui.layers[0].marks.len(), 2);
        ui.clear(TaskId(1), now);
        assert_eq!(ui.layers[0].clear, Some(now));
        assert_eq!(ui.layers[1].clear, None);
    }

    #[test]
    fn pointer_lands_on_the_picture_pixel_and_skips_motion_when_requested() {
        let now = Instant::now();
        let mut ui = Ui::default();
        ui.point(picture(), Pixel { x: 600., y: 390. }, &[], now);
        let cursor = ui.pointer.unwrap();
        assert_eq!(cursor.position(now, true), (-400., 285.).into());
        assert_ne!(cursor.position(now, false), cursor.to);
        assert_eq!(
            cursor.position(now + std::time::Duration::from_millis(150), false),
            cursor.to
        );
    }

    #[test]
    fn traces_stop_work_and_keep_high_resolution_across_outputs() {
        let mut path = Trace::default();
        path.push((-702., 25.).into());
        path.push((-10., 396.).into());
        let mut free = MAX_TILES;
        for scale in [1., 1.25, 3., 1.] {
            let style = Style::new(&View { scale, ..view(&[]) });
            let mut budget = 384;
            assert!(!path.advance(style, 1., &mut budget, &mut free));
            assert_eq!(path.tiles.len() + free, MAX_TILES);
            let remaining = budget;
            assert!(!path.advance(style, 1., &mut budget, &mut free));
            assert_eq!(remaining, budget);
        }
        assert_eq!(path.style.unwrap().scale, 3);
    }
}
