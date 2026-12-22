//! Core owns the recording indicator, its stop button and the task menu.
//! Only the menu and the pill have hit regions. Text and note rasters are
//! made off the compositor thread and kept until their contents change.
use super::draw::{Pos, Rect, View};
use crate::overlay::OverlayElement;
use cosmic_text::{
    Align, Attrs, Buffer, Color, Ellipsize, EllipsizeHeightLimit::Lines, FontSystem, Metrics,
    Shaping, SwashCache, Weight, Wrap,
};
use smithay::backend::{
    allocator::Fourcc,
    renderer::{
        element::{
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            Kind,
        },
        gles::GlesRenderer,
    },
};
use smithay::utils::{Point, Transform};
use std::{sync::mpsc, time::Instant};
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, PixmapPaint};
use voice_protocol::live::{Place, Status, TaskId, TaskState};

type Rgb = [u8; 3];
type Job = Box<dyn FnOnce(&mut Fonts) + Send>;

#[derive(Default)]
pub(super) struct Painter(Option<mpsc::SyncSender<Job>>);

impl Painter {
    fn submit<T: Send + 'static>(
        &mut self,
        f: impl FnOnce(&mut Fonts) -> T + Send + 'static,
    ) -> Option<mpsc::Receiver<T>> {
        let queue = self.0.get_or_insert_with(|| {
            let (tx, rx) = mpsc::sync_channel::<Job>(8);
            let _ = std::thread::Builder::new()
                .name("live-labels".into())
                .spawn(move || {
                    let mut fonts = Fonts(FontSystem::new(), SwashCache::new());
                    if fonts
                        .0
                        .db()
                        .faces()
                        .any(|f| f.families.iter().any(|(name, _)| name == "Adwaita Sans"))
                    {
                        fonts.0.db_mut().set_sans_serif_family("Adwaita Sans");
                    }
                    for (i, job) in rx.into_iter().enumerate() {
                        if i % 128 == 127 {
                            fonts.1 = SwashCache::new();
                        }
                        job(&mut fonts);
                    }
                });
            tx
        });
        let (tx, rx) = mpsc::sync_channel(1);
        match queue.try_send(Box::new(move |fonts| {
            let _ = tx.send(f(fonts));
        })) {
            Err(mpsc::TrySendError::Full(_)) => None,
            _ => Some(rx),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Style {
    pub scale: i32,
    pub accent: Rgb,
    dark: bool,
}
impl Style {
    pub fn new(v: &View) -> Self {
        Self {
            scale: (v.scale.ceil() as i32).clamp(1, 3),
            dark: v.dark,
            accent: v.accent.map(|x| (255. * x).round() as u8),
        }
    }
    fn ink(self) -> Rgb {
        if self.dark {
            [249, 249, 251]
        } else {
            [27, 28, 34]
        }
    }
    fn muted(self) -> Rgb {
        if self.dark {
            [181, 183, 193]
        } else {
            [92, 96, 108]
        }
    }
    fn base(self) -> Rgb {
        if self.dark {
            [34, 35, 41]
        } else {
            [253, 253, 254]
        }
    }
    fn red(self) -> Rgb {
        if self.dark {
            [255, 134, 132]
        } else {
            [188, 39, 47]
        }
    }
}

pub(super) fn element(
    renderer: &mut GlesRenderer,
    v: &View,
    out: &mut Vec<OverlayElement>,
    pixels: &MemoryRenderBuffer,
    pos: Pos,
    alpha: f32,
) {
    let p = (pos - v.output.loc.to_f64()).upscale(v.scale);
    if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
        renderer,
        (p.x.round(), p.y.round()),
        pixels,
        Some(alpha),
        None,
        None,
        Kind::Unspecified,
    ) {
        out.push(OverlayElement::Memory(e.into()));
    }
}

pub(super) fn texture(p: &Pixmap, s: i32) -> MemoryRenderBuffer {
    MemoryRenderBuffer::from_slice(
        p.data(),
        Fourcc::Abgr8888,
        (p.width() as i32, p.height() as i32),
        s,
        Transform::Normal,
        None,
    )
}

pub(super) fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
    Rect::new((x, y).into(), (w, h).into())
}

const PAD: i32 = 8;
struct Canvas(Pixmap, Style);
impl Canvas {
    fn new(style: Style, w: i32, h: i32) -> Self {
        Self(
            Pixmap::new((w * style.scale) as u32, (h * style.scale) as u32).unwrap(),
            style,
        )
    }
    fn fill(&mut self, r: Rect, radius: i32, color: Rgb, alpha: u8) {
        let (x, y, w, h, t) = (
            r.loc.x as f32,
            r.loc.y as f32,
            r.size.w as f32,
            r.size.h as f32,
            radius as f32,
        );
        let mut path = PathBuilder::new();
        path.move_to(x + t, y);
        path.line_to(x + w - t, y);
        path.cubic_to(x + w - 0.45 * t, y, x + w, y + 0.45 * t, x + w, y + t);
        path.line_to(x + w, y + h - t);
        path.cubic_to(
            x + w,
            y + h - 0.45 * t,
            x + w - 0.45 * t,
            y + h,
            x + w - t,
            y + h,
        );
        path.line_to(x + t, y + h);
        path.cubic_to(x + 0.45 * t, y + h, x, y + h - 0.45 * t, x, y + h - t);
        path.line_to(x, y + t);
        path.cubic_to(x, y + 0.45 * t, x + 0.45 * t, y, x + t, y);
        path.close();
        let mut paint = Paint::default();
        paint.set_color_rgba8(color[0], color[1], color[2], alpha);
        let s = self.1.scale as f32;
        self.0.fill_path(
            &path.finish().unwrap(),
            &paint,
            FillRule::Winding,
            tiny_skia::Transform::from_scale(s, s),
            None,
        );
    }
    fn panel(&mut self, w: i32, h: i32, r: i32) {
        for i in (1..=6).rev() {
            self.fill(
                rect(PAD - i, PAD + 2 - i, w + 2 * i, h + 2 * i),
                r + i,
                [0, 0, 0],
                (7 - i) as u8 * 2,
            );
        }
        self.fill(rect(7, 7, w + 2, h + 2), r + 1, self.1.ink(), 35);
        self.fill(rect(8, 8, w, h), r, self.1.base(), 255);
    }
    fn blit(&mut self, pixels: &Pixmap, x: i32, y: i32) {
        self.0.draw_pixmap(
            x * self.1.scale,
            y * self.1.scale,
            pixels.as_ref(),
            &PixmapPaint::default(),
            tiny_skia::Transform::identity(),
            None,
        );
    }
    fn finish(self) -> MemoryRenderBuffer {
        texture(&self.0, self.1.scale)
    }
}

struct Fonts(FontSystem, SwashCache);
impl Fonts {
    // Shape both spans together. Splitting into two labels changes the
    // visual order of mixed-direction text and breaks joining scripts.
    fn label(
        &mut self,
        style: Style,
        text: &str,
        read: Option<usize>,
        (width, lines): (i32, usize),
        size: i32,
        color: Rgb,
    ) -> Pixmap {
        let scale = style.scale;
        let line = (size + 5) * scale;
        let mut b = Buffer::new(
            &mut self.0,
            Metrics::new((size * scale) as f32, line as f32),
        );
        let mut buf = b.borrow_with(&mut self.0);
        buf.set_size(Some((width * scale) as f32), None);
        buf.set_wrap(if lines == 1 {
            Wrap::None
        } else {
            Wrap::WordOrGlyph
        });
        buf.set_ellipsize(if read.is_some() {
            Ellipsize::Start(Lines(1))
        } else {
            Ellipsize::End(Lines(lines))
        });
        let clean = |s: &str| {
            s.chars()
                .map(|c| {
                    if voice_protocol::valid_text_char(c) && !matches!(c, '\u{2028}' | '\u{2029}') {
                        c
                    } else {
                        ' '
                    }
                })
                .collect::<String>()
        };
        let (a, b) = text
            .split_at_checked(read.unwrap_or(text.len()))
            .unwrap_or(("", text));
        let (a, b) = (clean(a), clean(b));
        let [r, g, bg] = style.muted();
        let attrs = Attrs::new().weight(Weight::MEDIUM);
        buf.set_rich_text(
            [
                (a.as_str(), attrs.clone()),
                (b.as_str(), attrs.clone().color(Color::rgb(r, g, bg))),
            ],
            &attrs,
            Shaping::Advanced,
            if lines == 1 { Some(Align::Left) } else { None },
        );
        buf.shape_until_scroll(true);
        let count = buf.layout_runs().count().clamp(1, lines);
        let used = buf
            .layout_runs()
            .map(|r| r.line_w.ceil() as i32)
            .max()
            .unwrap_or(0);
        let rtl = lines > 1 && buf.layout_runs().any(|r| r.rtl);
        let width = if rtl {
            width * scale
        } else {
            (used / scale + 1).clamp(1, width) * scale
        };
        let height = line * count as i32;
        let mut result = Pixmap::new(width as u32, height as u32).unwrap();
        let [r, g, b] = color;
        buf.draw(&mut self.1, Color::rgb(r, g, b), |x, y, w, h, c| {
            for j in y.max(0)..(y + h as i32).min(height) {
                for i in x.max(0)..(x + w as i32).min(width) {
                    let p = &mut result.data_mut()[((j * width + i) * 4) as usize..][..4];
                    let a = c.a();
                    if a >= p[3] {
                        let m = |v: u8| (v as u16 * a as u16 / 255) as u8;
                        p.copy_from_slice(&[m(c.r()), m(c.g()), m(c.b()), a]);
                    }
                }
            }
        });
        result
    }
}

#[derive(Default)]
pub(super) struct Note {
    style: Option<(Style, i32)>,
    pending: Option<mpsc::Receiver<(MemoryRenderBuffer, i32, i32)>>,
    image: Option<(MemoryRenderBuffer, i32, i32)>,
}
impl Note {
    pub fn image(
        &mut self,
        painter: &mut Painter,
        style: Style,
        text: &str,
        width: i32,
        redraw: &mut bool,
    ) -> Option<&(MemoryRenderBuffer, i32, i32)> {
        // A full answer needs a wider card than a label beside a button.
        let (widest, lines) = if text.chars().count() > 62 {
            (320, 9)
        } else {
            (202, 4)
        };
        let width = width.clamp(80, widest);
        if self.style != Some((style, width)) {
            let text = text.to_owned();
            self.pending = painter.submit(move |fonts| {
                let words = fonts.label(style, &text, None, (width, lines), 15, style.ink());
                let (w, h) = (
                    words.width() as i32 / style.scale + 44,
                    words.height() as i32 / style.scale + 20,
                );
                let mut card = Canvas::new(style, w + 16, h + 16);
                card.panel(w, h, 16);
                card.fill(rect(8, 8, w, h), 16, style.accent, 16);
                card.fill(rect(20, 24, 8, 8), 4, style.accent, 255);
                card.blit(&words, 37, 18);
                (card.finish(), w + 16, h + 16)
            });
            self.image = None;
            self.style = self.pending.is_some().then_some((style, width));
            *redraw = true;
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Err(mpsc::TryRecvError::Empty) => *redraw = true,
                result => {
                    self.image = result.ok();
                    self.pending = None;
                }
            }
        }
        self.image.as_ref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Menu,
    Stop,
    Show(TaskId),
    Pause(TaskId),
    Resume(TaskId),
    StopTask(TaskId),
}
#[derive(Clone, Copy)]
enum Hit {
    Button(Action),
    Page(usize),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    style: Style,
    width: i32,
    rows: usize,
    listening: bool,
    sharing: bool,
    company: Option<&'static str>,
    words: Option<&'static str>,
    page: Option<usize>,
}
struct Panel {
    listening: bool,
    pixels: MemoryRenderBuffer,
    w: i32,
    h: i32,
    hits: Vec<(Rect, Hit)>,
}
fn headline(status: &Status) -> Option<&voice_protocol::live::TaskLine> {
    status.tasks.last()
}
/// The second line. Pictures only count while a task is at work, and an answer
/// says who got its words.
fn detail(l: &Layout, status: &Status) -> String {
    let destination = l
        .company
        .map_or("On this computer".into(), |c| format!("Pictures go to {c}"));
    let over = |s| matches!(s, TaskState::Done | TaskState::Failed | TaskState::Stopped);
    let runs = l.sharing || status.tasks.iter().any(|t| !over(t.state));
    match (l.listening, l.sharing) {
        (true, true) if l.company.is_some() => format!("Mic on  ·  {destination}"),
        (true, true) => format!("Mic on  ·  Watching  ·  {destination}"),
        (true, false) => "Microphone on".into(),
        _ if l.words.is_some() && runs && l.company.is_some() => {
            format!("{}  ·  {destination}", l.words.unwrap_or_default())
        }
        _ if l.words.is_some() => l.words.unwrap_or_default().into(),
        (false, true) if l.company.is_none() => format!("Watching  ·  {destination}"),
        _ if runs => destination,
        _ => "No task is running".into(),
    }
}
#[test]
fn the_pill_names_who_gets_the_pictures_and_the_words() {
    let status = |state: Option<TaskState>| Status {
        heard: String::new(),
        read: 0,
        tasks: state
            .map(|state| voice_protocol::live::TaskLine {
                task: TaskId(1),
                state,
                title: "Book a room".into(),
                place: None,
            })
            .into_iter()
            .collect(),
    };
    let layout = |company, words, sharing| Layout {
        style: Style {
            scale: 1,
            dark: true,
            accent: [45, 125, 240],
        },
        width: 420,
        rows: 2,
        listening: false,
        sharing,
        company,
        words,
        page: None,
    };
    let works = status(Some(TaskState::Working));
    for name in ["OpenAI", "Anthropic", "an unknown service"] {
        let all = format!("Pictures go to {name}");
        assert_eq!(detail(&layout(Some(name), None, true), &works), all);
        assert_eq!(detail(&layout(Some(name), None, false), &works), all);
    }
    assert_eq!(
        detail(&layout(None, None, false), &works),
        "On this computer"
    );
    // No task is at work, so no picture goes anywhere.
    let here = "Answered on this computer";
    for state in [None, Some(TaskState::Done), Some(TaskState::Failed)] {
        let status = status(state);
        let line = |words| detail(&layout(Some("Anthropic"), words, false), &status);
        assert_eq!(line(Some(here)), here);
        assert_eq!(line(Some("Words sent to Claude")), "Words sent to Claude");
        assert_eq!(line(None), "No task is running");
    }
    // An answer from here while Claude still works on something else.
    assert_eq!(
        detail(&layout(Some("Anthropic"), Some(here), true), &works),
        "Answered on this computer  ·  Pictures go to Anthropic"
    );
}
#[test]
fn older_failure_stays_in_the_list() {
    let line = |id, state| voice_protocol::live::TaskLine {
        task: TaskId(id),
        state,
        title: id.to_string(),
        place: None,
    };
    let status = Status {
        heard: String::new(),
        read: 0,
        tasks: vec![line(1, TaskState::Failed), line(2, TaskState::Done)],
    };
    assert_eq!(headline(&status).unwrap().task, TaskId(2));
}
impl Panel {
    fn build(fonts: &mut Fonts, l: Layout, status: Status, result: Option<String>) -> Self {
        let s = l.style;
        let open = l.page.is_some();
        let task = headline(&status);
        let transcript = l.listening && !status.heard.trim().is_empty();
        let title = if transcript {
            &status.heard
        } else if l.listening {
            "Listening"
        } else if let Some(text) = &result {
            text
        } else if let Some(t) = task {
            match t.state {
                TaskState::Asking => "Waiting for you",
                TaskState::Paused => "Paused",
                TaskState::Failed => "Task failed",
                TaskState::Stopped => "Stopped",
                TaskState::Done => "Done",
                _ => &t.title,
            }
        } else if l.sharing {
            "Voice"
        } else {
            "Tasks"
        };
        let detail = detail(&l, &status);
        let limit = if open { l.width.min(420) } else { l.width };
        let main = fonts.label(
            s,
            title,
            transcript.then_some(status.read),
            (limit - 96, 1),
            15,
            s.ink(),
        );
        let sub = fonts.label(s, &detail, None, (limit - 96, 1), 12, s.muted());
        let w = if open {
            l.width.min(420)
        } else {
            96 + (main.width().max(sub.width()) as i32 / s.scale)
        };
        let n = status.tasks.len();
        let first = l.page.unwrap_or(0).min(n.saturating_sub(1) / l.rows) * l.rows;
        let rows = if open {
            l.rows.min(n.max(1) - first)
        } else {
            0
        };
        let pages = open && n > l.rows;
        let h = 56 + rows as i32 * 58 + if pages { 38 } else { 0 };
        let mut p = Canvas::new(s, w + 16, h + 16);
        p.panel(w, h, if open { 20 } else { 28 });
        p.blit(&main, 56, 17);
        p.blit(&sub, 56, 37);
        p.fill(rect(w - 33, 21, 30, 30), 15, s.red(), 32);
        p.fill(rect(w - 24, 30, 12, 12), 3, s.red(), 255);
        let mut hits = vec![
            (rect(w - 42, 6, 40, 44), Hit::Button(Action::Stop)),
            (rect(0, 0, w, 56), Hit::Button(Action::Menu)),
        ];
        for i in 0..rows {
            let y = 64 + i as i32 * 58;
            p.fill(rect(24, y, w - 32, 1), 0, s.ink(), 26);
            let Some(t) = status.tasks.get(first + i) else {
                let text = fonts.label(s, "No tasks yet", None, (w - 32, 1), 14, s.muted());
                p.blit(&text, 24, y + 18);
                break;
            };
            let state = match t.state {
                TaskState::Thinking => "Thinking",
                TaskState::Working => "Working",
                TaskState::Asking => "Waiting for you",
                TaskState::Paused => "Paused",
                TaskState::Done => "Done",
                TaskState::Failed => "Failed",
                TaskState::Stopped => "Stopped",
            };
            let place = match t.place {
                Some(Place::Hidden { .. }) => "Hidden",
                Some(Place::Window { .. }) => "Window",
                Some(Place::Screen { .. }) => "Screen",
                None => "",
            };
            let state = if place.is_empty() {
                state.to_string()
            } else {
                format!("{state}  ·  {place}")
            };
            let mut right = w - 5;
            let finished = matches!(
                t.state,
                TaskState::Failed | TaskState::Done | TaskState::Stopped
            );
            for (name, action, show) in [
                ("Stop", Action::StopTask(t.task), !finished),
                (
                    "Pause",
                    Action::Pause(t.task),
                    matches!(t.state, TaskState::Thinking | TaskState::Working),
                ),
                (
                    "Resume",
                    Action::Resume(t.task),
                    t.state == TaskState::Paused,
                ),
                ("Show", Action::Show(t.task), t.state != TaskState::Stopped),
            ] {
                if !show {
                    continue;
                }
                let color = if name == "Stop" { s.red() } else { s.ink() };
                let label = fonts.label(s, name, None, (64, 1), 13, color);
                let width = label.width() as i32 / s.scale + 16;
                right -= width;
                p.fill(rect(right, y + 14, width, 30), 10, color, 22);
                p.blit(&label, right + 8, y + 20);
                hits.push((rect(right - 8, y + 2, width, 38), Hit::Button(action)));
                right -= 5;
            }
            let width = (right - 29).max(1);
            let name = fonts.label(s, &t.title, None, (width, 1), 14, s.ink());
            let state = fonts.label(s, &state, None, (width, 1), 12, s.muted());
            p.blit(&name, 24, y + 10);
            p.blit(&state, 24, y + 30);
        }
        if pages {
            let page = first / l.rows;
            let label = format!("{} of {}", page + 1, n.div_ceil(l.rows));
            for (name, x, target) in [
                ("Previous", 24, page.checked_sub(1)),
                (&label, w / 2 - 12, None),
                ("Next", w - 52, (first + l.rows < n).then_some(page + 1)),
            ] {
                if target.is_none() && name != label {
                    continue;
                }
                let text = fonts.label(s, name, None, (74, 1), 13, s.ink());
                p.blit(&text, x, h - 21);
                if let Some(index) = target {
                    hits.push((rect(x - 14, h - 38, 72, 38), Hit::Page(index)));
                }
            }
        }
        Self {
            listening: l.listening,
            pixels: p.finish(),
            w,
            h,
            hits,
        }
    }
    fn fallback(style: Style, dot: bool) -> Self {
        let (w, h) = if dot { (24, 24) } else { (96, 56) };
        let mut p = Canvas::new(style, w + 16, h + 16);
        p.panel(w, h, h / 2);
        let mut hits = vec![(rect(0, 0, w, h), Hit::Button(Action::Menu))];
        if dot {
            p.fill(rect(15, 15, 10, 10), 5, style.accent, 255);
        } else {
            p.fill(rect(w - 24, 30, 12, 12), 3, style.red(), 255);
            hits.insert(0, (rect(w - 42, 6, 40, 44), Hit::Button(Action::Stop)));
        }
        Self {
            listening: false,
            pixels: p.finish(),
            w,
            h,
            hits,
        }
    }
}

struct Logo {
    parts: [MemoryRenderBuffer; 2],
    scale: i32,
    listening: bool,
    since: Instant,
}
impl Logo {
    fn new(scale: i32, listening: bool, now: Instant) -> Self {
        let parts = [
            include_bytes!("../voice/w-base.png").as_slice(),
            include_bytes!("../voice/w-accent.png").as_slice(),
        ]
        .map(|data| {
            let logo = Pixmap::decode_png(data).unwrap();
            let n = (28 * scale) as u32;
            let mut resized = Pixmap::new(n, n).unwrap();
            let k = n as f32 / logo.width() as f32;
            resized.draw_pixmap(
                0,
                0,
                logo.as_ref(),
                &PixmapPaint {
                    quality: tiny_skia::FilterQuality::Bicubic,
                    ..Default::default()
                },
                tiny_skia::Transform::from_scale(k, k),
                None,
            );
            texture(&resized, scale)
        });
        Self {
            parts,
            scale,
            listening,
            since: now,
        }
    }
}

#[derive(Default)]
pub(super) struct Pill {
    pub recording: bool,
    result: Option<String>,
    status: Option<Status>,
    page: Option<usize>,
    layout: Option<Layout>,
    pending: Option<mpsc::Receiver<Panel>>,
    dirty: bool,
    last: Option<Instant>,
    panel: Option<Panel>,
    logo: Option<Logo>,
    /// The 3D W stands in for the flat one.
    pub face: bool,
    /// The 3D W cannot be drawn on this graphics card.
    pub flat: bool,
    pub bounds: Rect,
}
impl Pill {
    pub fn result(&mut self, text: Option<&str>) {
        if self.result.as_deref() != text {
            self.result = text.map(str::to_owned);
            self.pending = None;
            self.dirty = true;
        }
    }

    /// Room for the 3D W, unless the pill is only a dot.
    pub fn face_room(&self) -> Option<Rect> {
        let dot = self.panel.as_ref()?.h == 24;
        (self.face && !dot && !self.bounds.is_empty())
            .then(|| Rect::new(self.bounds.loc + Point::from((10, 12)), (32, 32).into()))
    }

    pub fn toggle_tasks(&mut self) {
        self.page = if self.page.is_some() { None } else { Some(0) };
    }

    pub fn status(&mut self, status: Status) {
        if self.status.as_ref() != Some(&status) {
            self.dirty = true;
            self.status = Some(status);
        }
    }

    pub fn hit(&mut self, pos: Pos) -> Option<Action> {
        if !self.bounds.to_f64().contains(pos) {
            self.page = None;
            return None;
        }
        let local = pos - self.bounds.loc.to_f64();
        for (r, hit) in &self.panel.as_ref()?.hits {
            if !r.to_f64().contains(local) {
                continue;
            }
            match *hit {
                Hit::Page(page) => self.page = Some(page),
                Hit::Button(Action::Menu) => self.toggle_tasks(),
                Hit::Button(action) => return Some(action),
            }
            return Some(Action::Menu);
        }
        Some(Action::Menu)
    }

    pub fn elements(
        &mut self,
        painter: &mut Painter,
        renderer: &mut GlesRenderer,
        v: &View,
        now: Instant,
        out: &mut Vec<OverlayElement>,
    ) -> bool {
        let area = v.work;
        self.recording = false;
        self.bounds = Rect::default();
        if area.size.w < 112 || area.size.h < 72 {
            return false;
        }
        let style = Style::new(v);
        let layout = Layout {
            style,
            width: (area.size.w - 16).clamp(97, 520),
            rows: ((area.size.h - 112) / 58).clamp(1, 5) as usize,
            listening: v.listening,
            sharing: v.sharing,
            company: v.company,
            words: v.words,
            page: self.page,
        };
        let dot = self.result.is_none()
            && self.page.is_none()
            && !v.listening
            && !v.sharing
            && self.status.as_ref().is_none_or(|s| {
                s.tasks
                    .iter()
                    .all(|t| matches!(t.state, TaskState::Done | TaskState::Stopped))
            });
        // Nothing to show but that Voice is there, and its label says so.
        if v.quiet && (dot || v.stay) {
            return false;
        }
        if self.layout != Some(layout) || self.panel.as_ref().is_some_and(|p| (p.h == 24) != dot) {
            self.last = None;
            self.pending = None;
            self.dirty = !dot;
            // Keep the interactive panel in place while the menu raster arrives.
            if dot
                || self.layout.is_none_or(|old| {
                    old.style != layout.style
                        || old.width != layout.width
                        || old.company != layout.company
                        || old.words != layout.words
                        || old.sharing != layout.sharing
                        || old.listening != layout.listening
                })
                || self.panel.as_ref().is_some_and(|p| p.h == 24)
            {
                self.panel = Some(Panel::fallback(style, dot));
            }
            self.layout = Some(layout);
        }
        if let Some(rx) = &self.pending {
            match rx.try_recv() {
                Ok(panel) => {
                    self.panel = Some(panel);
                    self.pending = None;
                }
                Err(mpsc::TryRecvError::Disconnected) => self.pending = None,
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        if dot {
            self.dirty = false;
        }
        if self.dirty
            && self.pending.is_none()
            && self
                .last
                .is_none_or(|t| now.saturating_duration_since(t).as_millis() >= 100)
        {
            let status = self.status.clone().unwrap_or(Status {
                heard: String::new(),
                read: 0,
                tasks: vec![],
            });
            let result = self.result.clone();
            self.pending = painter.submit(move |fonts| Panel::build(fonts, layout, status, result));
            if self.pending.is_some() {
                self.dirty = false;
                self.last = Some(now);
            }
        }
        let mut redraw = self.dirty || self.pending.is_some();
        let Some(p) = &self.panel else {
            return redraw;
        };
        self.bounds = rect(
            area.loc.x + (area.size.w - p.w) / 2,
            area.loc.y + 8,
            p.w,
            p.h,
        );
        let origin = self.bounds.loc.to_f64();
        if !dot && !self.face {
            if self
                .logo
                .as_ref()
                .is_none_or(|logo| logo.scale != style.scale)
            {
                self.logo = Some(Logo::new(style.scale, v.listening, now));
            }
            if let Some(logo) = &mut self.logo {
                if logo.listening != v.listening {
                    logo.since = now;
                    logo.listening = v.listening;
                }
                let t = if v.reduced {
                    1.
                } else {
                    (now.saturating_duration_since(logo.since).as_secs_f64() / 0.18).min(1.)
                };
                redraw |= t < 1.;
                let d = if v.listening {
                    1. - (1. - t).powi(3)
                } else {
                    (1. - t).powi(3)
                };
                for (pixels, k) in logo.parts.iter().zip([-1., 1.]) {
                    element(
                        renderer,
                        v,
                        out,
                        pixels,
                        origin + Point::from((12. + k * d * 2., 14. - k * d)),
                        1.,
                    );
                }
            }
        }
        let before = out.len();
        element(
            renderer,
            v,
            out,
            &p.pixels,
            origin - Point::from((8., 8.)),
            1.,
        );
        self.recording = p.listening && out.len() > before;
        redraw
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use voice_protocol::live::TaskLine;
    #[test]
    fn transcript_and_controls_at_all_scales() {
        let mut fonts = Fonts(FontSystem::new(), SwashCache::new());
        for scale in 1..=3 {
            let style = Style {
                scale,
                dark: scale != 1,
                accent: [45, 125, 240],
            };
            let text = "أين الفندق في London؟";
            let image = fonts.label(
                style,
                text,
                Some("أين الفندق".len()),
                (400, 1),
                16,
                style.ink(),
            );
            for color in [style.ink(), style.muted()] {
                assert!(image.data().chunks_exact(4).any(|p| p[..3] == color));
            }
            let long = fonts.label(style, &"W".repeat(600), None, (210, 4), 15, style.ink());
            assert!(long.width() <= 210 * scale as u32 && long.height() <= 80 * scale as u32);
            let status = Status {
                heard: text.into(),
                read: 2,
                tasks: (0..16)
                    .map(|i| TaskLine {
                        task: TaskId(i),
                        title: "Test".repeat(30),
                        state: TaskState::Working,
                        place: None,
                    })
                    .collect(),
            };
            let panel = Panel::build(
                &mut fonts,
                Layout {
                    style,
                    width: 420,
                    rows: 2,
                    listening: true,
                    sharing: true,
                    company: Some("OpenAI"),
                    words: None,
                    page: Some(1),
                },
                status,
                None,
            );
            let mut pill = Pill {
                bounds: rect(-640, 44, panel.w, panel.h),
                panel: Some(panel),
                ..Pill::default()
            };
            for expected in [
                Action::Stop,
                Action::Show(TaskId(2)),
                Action::Pause(TaskId(3)),
                Action::StopTask(TaskId(3)),
            ] {
                let r = pill
                    .panel
                    .as_ref()
                    .unwrap()
                    .hits
                    .iter()
                    .find(|(_, hit)| matches!(hit,Hit::Button(a) if *a==expected))
                    .unwrap()
                    .0;
                let centre = r.loc + pill.bounds.loc + Point::from((r.size.w / 2, r.size.h / 2));
                assert_eq!(pill.hit(centre.to_f64()), Some(expected));
            }
            assert_eq!(pill.hit((-640., 10.).into()), None);
        }
    }
}
