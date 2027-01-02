//! The first page, in two versions to choose from. A has the wallpaper behind the whole
//! page. B shows a picture of the desktop. Pictures are read off the thread that draws.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};

use workspace_kit::egui::epaint::{Mesh, RectShape};
use workspace_kit::egui::{
    self, Color32, ColorImage, CornerRadius, FontId, Id, Painter, Rect, Role, Sense, Shape, Stroke,
    StrokeKind, TextureHandle, TextureOptions, Ui, WidgetInfo, pos2, vec2,
};
use workspace_kit::look;
use workspace_kit::parts::Button;
use workspace_kit::style;
use workspace_setup::wallpapers;

use super::draw;

const TITLE: &str = "Welcome to Workspace";
const LINE: &str = "A few choices. You can change all of them later.";
const LOGO: f32 = 56.0;
/// The title, the line below it and the button, with the room between them.
const WORDS: f32 = 128.0;
/// Twice the size of the window, so that it is sharp on a dense screen.
const BEHIND: (u32, u32) = (1560, 1280);
/// The shape of the pictures of the desktop in `assets`.
const SHAPE: f32 = 1280.0 / 800.0;

#[derive(Clone, Copy, PartialEq)]
pub enum Version {
    A,
    B,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Art {
    Logo,
    Desktop { dark: bool },
    Wallpaper(String),
}

impl Art {
    fn read(&self) -> Option<ColorImage> {
        let built_in = |bytes: &[u8]| image::load_from_memory(bytes).ok().map(|i| i.to_rgba8());
        let pixels = match self {
            Art::Logo => built_in(include_bytes!("../../assets/logo.png")),
            Art::Desktop { dark: true } => {
                built_in(include_bytes!("../../assets/desktop-dark.webp"))
            }
            Art::Desktop { dark: false } => {
                built_in(include_bytes!("../../assets/desktop-light.webp"))
            }
            Art::Wallpaper(path) => wallpapers::thumbnail(Path::new(path), BEHIND.0, BEHIND.1),
        }?;
        let size = [pixels.width() as usize, pixels.height() as usize];
        Some(ColorImage::from_rgba_unmultiplied(size, &pixels))
    }
}

pub struct Welcome {
    pub version: Version,
    /// `None` until it is read, and for good if it cannot be.
    art: HashMap<Art, Option<TextureHandle>>,
    read: Sender<(Art, Option<ColorImage>)>,
    arrived: Receiver<(Art, Option<ColorImage>)>,
}

impl Welcome {
    pub fn new(version: Version) -> Self {
        let (read, arrived) = channel();
        Self {
            version,
            art: HashMap::new(),
            read,
            arrived,
        }
    }

    /// The picture, once it is there.
    fn art(&mut self, ctx: &egui::Context, art: Art) -> Option<TextureHandle> {
        while let Ok((art, image)) = self.arrived.try_recv() {
            let texture = image.map(|i| ctx.load_texture("welcome", i, TextureOptions::LINEAR));
            self.art.insert(art, texture);
        }
        if let Some(there) = self.art.get(&art) {
            return there.clone();
        }
        self.art.insert(art.clone(), None);
        let (read, ctx) = (self.read.clone(), ctx.clone());
        std::thread::spawn(move || {
            let image = art.read();
            if read.send((art, image)).is_ok() {
                ctx.request_repaint();
            }
        });
        None
    }

    /// Version A: the wallpaper over the whole window, faded where words are. Without a
    /// picture, the color of the plain desktop.
    pub fn behind(
        &mut self,
        ui: &Ui,
        wallpaper: Option<&str>,
        dark: bool,
        accent: Color32,
        opacity: f32,
    ) {
        let ctx = ui.ctx();
        let picture = wallpaper.and_then(|p| self.art(ctx, Art::Wallpaper(p.to_owned())));
        let calm = look::look(ctx).is_calm;
        let there = ctx.animate_bool_with_time(
            Id::unique("welcome-behind"),
            picture.is_some(),
            if calm { 0.0 } else { 0.25 },
        );
        let filled = ctx.input(|i| {
            let view = i.viewport();
            view.maximized.unwrap_or(false) || view.fullscreen.unwrap_or(false)
        });
        let corner = if filled { 0.0 } else { look::look(ctx).corners };
        let window = ui.max_rect();
        let mut painter = ui.painter().clone();
        painter.multiply_opacity(opacity);
        let round = CornerRadius::from(corner);
        match &picture {
            Some(picture) => {
                draw::plain(&painter, window, round, dark, accent);
                let mut faded = painter.clone();
                faded.multiply_opacity(there);
                draw::cover(&faded, window, round, picture);
            }
            None => draw::plain(&painter, window, round, dark, accent),
        }
        veil(&painter, window, corner, dark);
    }

    /// Returns whether the button to go on was pressed.
    pub fn show(&mut self, ui: &mut Ui, height: f32, dark: bool) -> bool {
        match self.version {
            Version::A => self.over_wallpaper(ui, height),
            Version::B => self.below_desktop(ui, height, dark),
        }
    }

    fn over_wallpaper(&mut self, ui: &mut Ui, height: f32) -> bool {
        let logo = self.art(ui.ctx(), Art::Logo);
        ui.vertical_centered(|ui| {
            ui.add_space((height - LOGO - 12.0 - WORDS - 24.0).max(0.0));
            let (rect, item) = ui.allocate_exact_size(vec2(LOGO, LOGO), Sense::hover());
            item.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Workspace"));
            if let Some(logo) = logo {
                let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                let ink = ui.visuals().strong_text_color();
                ui.painter().image(logo.id(), rect, whole, ink);
            }
            ui.add_space(12.0);
            words(ui)
        })
        .inner
    }

    fn below_desktop(&mut self, ui: &mut Ui, height: f32, dark: bool) -> bool {
        let picture = self.art(ui.ctx(), Art::Desktop { dark });
        let most = ui.available_width().min(720.0);
        let high = (height - WORDS - 16.0).min(most / SHAPE).max(90.0);
        let size = vec2(high * SHAPE, high);
        ui.vertical_centered(|ui| {
            ui.add_space(((height - high - 16.0 - WORDS) / 2.0).max(0.0));
            let (rect, item) = ui.allocate_exact_size(size, Sense::hover());
            item.widget_info(|| {
                let says = "The Workspace desktop: a bar on top, a dock and two windows";
                WidgetInfo::labeled(Role::Image, true, says)
            });
            let round = style::round(ui.ctx(), 12.0);
            let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
            let painter = ui.painter();
            match picture {
                Some(picture) => {
                    let shape = RectShape::filled(rect, round, Color32::WHITE);
                    painter.add(shape.with_texture(picture.id(), whole));
                }
                None => {
                    painter.rect_filled(rect, round, style::mark(ui.visuals(), 0.1));
                }
            }
            let edge = Stroke::new(1.0, style::mark(ui.visuals(), 0.25));
            painter.rect_stroke(rect, round, edge, StrokeKind::Outside);
            ui.add_space(16.0);
            words(ui)
        })
        .inner
    }
}

/// The title, the line and the button.
fn words(ui: &mut Ui) -> bool {
    let text = egui::RichText::new(TITLE)
        .font(FontId::proportional(30.0))
        .color(ui.visuals().strong_text_color());
    let item = ui.add(egui::Label::new(text).selectable(false));
    item.widget_info(|| WidgetInfo::labeled(Role::Heading, true, TITLE));
    let text = egui::RichText::new(LINE).color(style::dim(ui.visuals()));
    ui.add(egui::Label::new(text).wrap().selectable(false));
    ui.add_space(16.0);
    Button::new("Start").important().show(ui)
}

/// A soft layer over the wallpaper in the color of the window: light at the top for the
/// header, clear in the upper half and nearly solid behind the words.
fn veil(painter: &Painter, window: Rect, corner: f32, dark: bool) {
    let base = match dark {
        true => [0x0c, 0x0d, 0x10],
        false => [0xf6, 0xf7, 0xf9],
    };
    let tone = |alpha: f32| {
        let [r, g, b] = base;
        Color32::from_rgba_unmultiplied(r, g, b, (alpha * 255.0) as u8)
    };
    // Where, as a part of the height, and how solid.
    const STOPS: [(f32, f32); 6] = [
        (0.0, 0.70),
        (0.16, 0.16),
        (0.38, 0.06),
        (0.58, 0.72),
        (0.72, 0.92),
        (1.0, 0.96),
    ];
    let at = |part: f32| window.top() + part * window.height();
    // The rounded corners of the window: a flat strip at each end, the slope between.
    let (top, bottom) = (window.top() + corner, window.bottom() - corner);
    let mut mesh = Mesh::default();
    for (n, (part, alpha)) in STOPS.into_iter().enumerate() {
        let y = at(part).clamp(top, bottom);
        mesh.colored_vertex(pos2(window.left(), y), tone(alpha));
        mesh.colored_vertex(pos2(window.right(), y), tone(alpha));
        if n > 0 {
            let v = 2 * n as u32;
            mesh.add_triangle(v - 2, v - 1, v);
            mesh.add_triangle(v - 1, v + 1, v);
        }
    }
    painter.add(Shape::mesh(mesh));
    let round = corner as u8;
    let head = Rect::from_min_max(window.min, pos2(window.right(), top));
    let north = CornerRadius {
        nw: round,
        ne: round,
        ..CornerRadius::ZERO
    };
    painter.rect_filled(head, north, tone(STOPS[0].1));
    let foot = Rect::from_min_max(pos2(window.left(), bottom), window.max);
    let south = CornerRadius {
        sw: round,
        se: round,
        ..CornerRadius::ZERO
    };
    painter.rect_filled(foot, south, tone(STOPS[STOPS.len() - 1].1));
}
