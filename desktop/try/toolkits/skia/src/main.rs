//! Throwaway: a renderer of our own on the processor. It keeps what each surface shows, draws only
//! the parts that changed and reports those as damage.

use cosmic_text::{Attrs, Buffer, Color as TextColor, FontSystem, Metrics, Shaping, SwashCache};
use std::collections::HashMap;
use taffy::prelude::*;
use try_shell::sctk::shm::{Shm, slot::SlotPool};
use try_shell::spec::{self, *};
use try_shell::tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, Paint, Path, PathBuilder, Pixmap, PixmapPaint,
    PremultipliedColorU8, Transform,
};
use try_shell::wayland_client::protocol::{wl_shm, wl_surface::WlSurface};
use try_shell::{App, Ask, Ev, Surf};

// The canvas is kept as blue, green, red, alpha, as wl_shm wants it. So colors are written with red
// and blue swapped.
fn color(r: u8, g: u8, b: u8, a: u8) -> Color {
    Color::from_rgba8(b, g, r, a)
}

fn paint(c: Color) -> Paint<'static> {
    let mut p = Paint { anti_alias: true, ..Default::default() };
    p.set_color(c);
    p
}

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Path {
    let k = r * 0.447_715;
    let mut p = PathBuilder::new();
    p.move_to(x + r, y);
    p.line_to(x + w - r, y);
    p.cubic_to(x + w - k, y, x + w, y + k, x + w, y + r);
    p.line_to(x + w, y + h - r);
    p.cubic_to(x + w, y + h - k, x + w - k, y + h, x + w - r, y + h);
    p.line_to(x + r, y + h);
    p.cubic_to(x + k, y + h, x, y + h - k, x, y + h - r);
    p.line_to(x, y + r);
    p.cubic_to(x, y + k, x + k, y, x + r, y);
    p.close();
    p.finish().unwrap()
}

fn panel() -> Paint<'static> {
    let mut p = paint(color(24, 24, 28, 191));
    p.blend_mode = BlendMode::Source;
    p
}

struct Text {
    fonts: FontSystem,
    cache: SwashCache,
    shaped: HashMap<String, Buffer>,
}

impl Text {
    /// Draw one line with its top left corner at `x`, `y`, inside `clip` (top, bottom).
    fn draw(&mut self, to: &mut Pixmap, text: &str, x: i32, y: i32, width: f32, clip: (i32, i32)) {
        let fonts = &mut self.fonts;
        let buffer = self.shaped.entry(text.to_owned()).or_insert_with(|| {
            let mut b = Buffer::new(fonts, Metrics::new(14.0, 20.0));
            b.set_size(Some(width), Some(20.0));
            b.set_text(text, &Attrs::new(), Shaping::Advanced, None);
            b.shape_until_scroll(fonts, false);
            b
        });
        let (w, h) = (to.width() as i32, to.height() as i32);
        let pixels = to.pixels_mut();
        buffer.draw(fonts, &mut self.cache, TextColor::rgb(230, 230, 230), |gx, gy, gw, gh, c| {
            let a = u32::from(c.a());
            if a == 0 {
                return;
            }
            for py in y + gy..y + gy + gh as i32 {
                for px in x + gx..x + gx + gw as i32 {
                    if px < 0 || px >= w || py < clip.0.max(0) || py >= clip.1.min(h) {
                        continue;
                    }
                    let at = &mut pixels[(py * w + px) as usize];
                    let mix = |new: u8, old: u8| {
                        ((u32::from(new) * a + u32::from(old) * (255 - a)) / 255) as u8
                    };
                    let alpha = (a + u32::from(at.alpha()) * (255 - a) / 255) as u8;
                    // Channels in the order of the canvas: blue first.
                    let (r, g, b) = (
                        mix(c.b(), at.red()).min(alpha),
                        mix(c.g(), at.green()).min(alpha),
                        mix(c.r(), at.blue()).min(alpha),
                    );
                    *at = PremultipliedColorU8::from_rgba(r, g, b, alpha).unwrap();
                }
            }
        });
    }
}

/// x, y, width, height
type Area = (i32, i32, i32, i32);

/// The places of the 12 icons and of the clock, laid out by taffy.
fn bar_layout(width: f32) -> ([Area; 12], Area) {
    let mut tree: TaffyTree = TaffyTree::new();
    let fixed = |w: f32| Style { size: Size { width: length(w), height: length(40.0) }, ..Default::default() };
    let mut children: Vec<_> = (0..12).map(|_| tree.new_leaf(fixed(CELL)).unwrap()).collect();
    let mut clock = fixed(64.0);
    clock.position = Position::Absolute;
    clock.inset.right = length(8.0);
    children.push(tree.new_leaf(clock).unwrap());
    let root = tree
        .new_with_children(
            Style {
                justify_content: Some(JustifyContent::Center),
                gap: Size { width: length(GAP), height: length(0.0) },
                ..fixed(width)
            },
            &children,
        )
        .unwrap();
    tree.compute_layout(root, Size::MAX_CONTENT).unwrap();
    let area = |n| {
        let l = tree.layout(n).unwrap();
        (l.location.x as i32, l.location.y as i32, l.size.width as i32, l.size.height as i32)
    };
    (std::array::from_fn(|i| area(children[i])), area(children[12]))
}

/// The places of the text field and the list.
fn popup_layout(w: f32, h: f32) -> (Area, Area) {
    let mut tree: TaffyTree = TaffyTree::new();
    let field = tree
        .new_leaf(Style { size: Size { width: auto(), height: length(28.0) }, flex_shrink: 0.0, ..Default::default() })
        .unwrap();
    let list = tree.new_leaf(Style { flex_grow: 1.0, ..Default::default() }).unwrap();
    let root = tree
        .new_with_children(
            Style {
                flex_direction: FlexDirection::Column,
                size: Size { width: length(w), height: length(h) },
                padding: Rect::length(8.0),
                gap: Size { width: length(0.0), height: length(8.0) },
                ..Default::default()
            },
            &[field, list],
        )
        .unwrap();
    tree.compute_layout(root, Size::MAX_CONTENT).unwrap();
    let area = |n| {
        let l = tree.layout(n).unwrap();
        (l.location.x as i32, l.location.y as i32, l.size.width as i32, l.size.height as i32)
    };
    (area(field), area(list))
}

#[derive(Default)]
struct Canvas {
    pixmap: Option<Pixmap>,
    /// What is on it now.
    sizes: [f32; 12],
    clock: String,
    field: Option<String>,
    offset: Option<f32>,
}

struct Skia {
    pool: SlotPool,
    text: Text,
    icons: Vec<Pixmap>,
    canvas: [Canvas; 3],
    hover: [Option<usize>; 3],
    grow: [Grow; 3],
    typed: String,
    offset: f32,
    width: f32,
}

impl Skia {
    fn new(shm: &Shm) -> Self {
        let icons = ICONS
            .iter()
            .map(|name| {
                let tree = try_shell::resvg_tree(&std::fs::read(icon_path(name)).unwrap());
                let mut icon = try_shell::render_icon(&tree, 64);
                for p in icon.data_mut().chunks_exact_mut(4) {
                    p.swap(0, 2);
                }
                icon
            })
            .collect();
        Self {
            pool: SlotPool::new(1280 * 40 * 4, shm).unwrap(),
            text: Text { fonts: FontSystem::new(), cache: SwashCache::new(), shaped: HashMap::new() },
            icons,
            canvas: Default::default(),
            hover: Default::default(),
            grow: Default::default(),
            typed: String::new(),
            offset: 0.0,
            width: 0.0,
        }
    }

    fn bar(&mut self, s: Surf, w: u32, h: u32, damage: &mut Vec<Area>) -> bool {
        let i = s as usize;
        let moving = self.grow[i].step(self.hover[i]);
        let canvas = &mut self.canvas[i];
        let (cells, clock) = bar_layout(w as f32);
        if canvas.pixmap.is_none() {
            let mut pixmap = Pixmap::new(w, h).unwrap();
            let path = rounded(0.0, 0.0, w as f32, h as f32, RADIUS);
            let mut p = panel();
            p.blend_mode = BlendMode::SourceOver;
            pixmap.fill_path(&path, &p, FillRule::Winding, Transform::identity(), None);
            canvas.pixmap = Some(pixmap);
            damage.push((0, 0, w as i32, h as i32));
        }
        let pixmap = canvas.pixmap.as_mut().unwrap();
        let clear = |pixmap: &mut Pixmap, (x, y, w, h): Area| {
            let rect = try_shell::tiny_skia::Rect::from_xywh(x as f32, y as f32, w as f32, h as f32);
            pixmap.fill_rect(rect.unwrap(), &panel(), Transform::identity(), None);
        };
        for (n, &cell) in cells.iter().enumerate() {
            let size = self.grow[i].size(n);
            if canvas.sizes[n] == size {
                continue;
            }
            canvas.sizes[n] = size;
            clear(pixmap, cell);
            let scale = size / 64.0;
            let at = Transform::from_row(
                scale, 0.0, 0.0, scale,
                cell.0 as f32 + (CELL - size) / 2.0,
                (h as f32 - size) / 2.0,
            );
            let quality = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
            pixmap.draw_pixmap(0, 0, self.icons[n].as_ref(), &quality, at, None);
            damage.push(cell);
        }
        if s == Surf::Bar {
            let now = spec::clock_text();
            if canvas.clock != now {
                clear(pixmap, clock);
                self.text.draw(pixmap, &now, clock.0 + 14, 10, 64.0, (0, h as i32));
                canvas.clock = now;
                damage.push(clock);
            }
        }
        moving
    }

    fn popup(&mut self, w: u32, h: u32, damage: &mut Vec<Area>) -> bool {
        let (field, list) = popup_layout(w as f32, h as f32);
        if spec::bench("scroll") && self.canvas[2].offset.is_some() {
            self.offset = (self.offset + 4.0) % (ROWS as f32 * ROW_H - list.3 as f32);
        }
        let canvas = &mut self.canvas[2];
        if canvas.pixmap.is_none() {
            let mut pixmap = Pixmap::new(w, h).unwrap();
            let path = rounded(0.0, 0.0, w as f32, h as f32, RADIUS);
            let mut p = panel();
            p.blend_mode = BlendMode::SourceOver;
            pixmap.fill_path(&path, &p, FillRule::Winding, Transform::identity(), None);
            canvas.pixmap = Some(pixmap);
            damage.push((0, 0, w as i32, h as i32));
        }
        let pixmap = canvas.pixmap.as_mut().unwrap();
        let rect = |(x, y, w, h): Area| {
            try_shell::tiny_skia::Rect::from_xywh(x as f32, y as f32, w as f32, h as f32).unwrap()
        };
        if canvas.field.as_ref() != Some(&self.typed) {
            let mut white = paint(color(60, 60, 68, 255));
            white.blend_mode = BlendMode::Source;
            pixmap.fill_rect(rect(field), &white, Transform::identity(), None);
            let shown = if self.typed.is_empty() { "Search" } else { &self.typed };
            let y = field.1 + 4;
            self.text.draw(pixmap, shown, field.0 + 8, y, field.2 as f32 - 16.0, (y, y + 20));
            canvas.field = Some(self.typed.clone());
            damage.push(field);
        }
        if canvas.offset != Some(self.offset) {
            pixmap.fill_rect(rect(list), &panel(), Transform::identity(), None);
            let first = (self.offset / ROW_H) as usize;
            for i in first..ROWS.min(first + (list.3 as f32 / ROW_H) as usize + 2) {
                let y = list.1 + (i as f32 * ROW_H - self.offset) as i32;
                let clip = (list.1, list.1 + list.3);
                self.text.draw(pixmap, &spec::row(i), list.0 + 4, y + 2, list.2 as f32 - 8.0, clip);
            }
            canvas.offset = Some(self.offset);
            damage.push(list);
        }
        spec::bench("scroll")
    }
}

impl App for Skia {
    type Msg = ();

    fn event(&mut self, s: Surf, ev: Ev) -> Ask {
        let i = s as usize;
        match ev {
            Ev::Motion(x, _) if s != Surf::Popup => {
                let hover = icon_at(x, self.width);
                if std::mem::replace(&mut self.hover[i], hover) == hover {
                    return Ask::Nothing;
                }
            }
            Ev::Leave => self.hover[i] = None,
            Ev::Press(x, _) if s == Surf::Bar && x > clock(self.width).0 => {
                return Ask::OpenPopup(self.width as i32 - 8);
            }
            Ev::Scroll(d) if s == Surf::Popup => {
                self.offset = (self.offset + d).clamp(0.0, ROWS as f32 * ROW_H - 436.0);
            }
            Ev::Escape => return Ask::ClosePopup,
            Ev::Backspace => {
                self.typed.pop();
            }
            Ev::Text(t) if self.typed.len() < 200 => self.typed.push_str(&t),
            _ => return Ask::Nothing,
        }
        Ask::Redraw
    }

    fn draw(&mut self, s: Surf, wl: &WlSurface, (w, h): (u32, u32), _: f32) -> bool {
        let mut damage = Vec::new();
        if s != Surf::Popup {
            self.width = w as f32;
        }
        let moving = match s {
            Surf::Popup => self.popup(w, h, &mut damage),
            _ => self.bar(s, w, h, &mut damage),
        };
        if !damage.is_empty() {
            let (buffer, bytes) = self
                .pool
                .create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Argb8888)
                .unwrap();
            bytes.copy_from_slice(self.canvas[s as usize].pixmap.as_ref().unwrap().data());
            buffer.attach_to(wl).unwrap();
            for (x, y, w, h) in damage {
                wl.damage_buffer(x, y, w, h);
            }
        }
        wl.commit();
        moving
    }

    fn closed(&mut self, s: Surf) {
        if s == Surf::Popup {
            self.canvas[2] = Canvas::default();
            self.typed.clear();
            self.offset = 0.0;
        }
    }
}

fn main() {
    try_shell::run(|_, shm, _| Skia::new(shm));
}
