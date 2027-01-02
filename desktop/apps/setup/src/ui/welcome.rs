//! The first page: the wallpaper from below the header bar to the bottom of the window, and
//! the logo, the title and the button on it. Pictures are read off the thread that draws.
//!
//! The wallpaper is the one the desktop shows. By default that is `leaves.jpg` in light
//! mode and `rain-at-night.jpg` in dark mode, both from the `workspace-wallpapers`
//! package, by cadenwolfgang, CC BY 4.0. Settings names them on its Credits page.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};

use workspace_kit::egui::epaint::Mesh;
use workspace_kit::egui::{
    self, Color32, ColorImage, CornerRadius, FontId, Id, Painter, Rect, Role, Sense, Shape,
    TextureHandle, TextureOptions, Ui, WidgetInfo, pos2, vec2,
};
use workspace_kit::look;
use workspace_kit::parts::Button;
use workspace_kit::style;
use workspace_setup::wallpapers;

use super::draw;

const TITLE: &str = "Welcome to Workspace";
const LINE: &str = "A few choices. You can change all of them later.";
const LOGO: f32 = 56.0;
/// The room above the content of a page.
pub const PAGE_TOP: f32 = 8.0;
/// The title, the line below it and the button, with the room between them.
const WORDS: f32 = 128.0;
/// Twice the size of the window, so that it is sharp on a dense screen.
const BEHIND: (u32, u32) = (1560, 1188);

/// How far down the logo starts in a space this high.
fn logo_at(height: f32) -> f32 {
    (height - LOGO - 12.0 - WORDS - 24.0).max(0.0)
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Art {
    Logo,
    Wallpaper(String),
}

impl Art {
    fn read(&self) -> Option<ColorImage> {
        let pixels = match self {
            Art::Logo => image::load_from_memory(include_bytes!("../../assets/logo.png"))
                .ok()
                .map(|i| i.to_rgba8()),
            Art::Wallpaper(path) => wallpapers::thumbnail(Path::new(path), BEHIND.0, BEHIND.1),
        }?;
        let size = [pixels.width() as usize, pixels.height() as usize];
        Some(ColorImage::from_rgba_unmultiplied(size, &pixels))
    }
}

pub struct Welcome {
    /// `None` until it is read, and for good if it cannot be.
    art: HashMap<Art, Option<TextureHandle>>,
    read: Sender<(Art, Option<ColorImage>)>,
    arrived: Receiver<(Art, Option<ColorImage>)>,
}

impl Welcome {
    pub fn new() -> Self {
        let (read, arrived) = channel();
        Self {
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

    /// The wallpaper in `area`, which is what is below the header bar, faded where the
    /// words are. Without a picture, the color of the plain desktop. `height` is the
    /// one that `show` gets.
    pub fn behind(
        &mut self,
        ui: &Ui,
        area: Rect,
        height: f32,
        wallpaper: Option<&str>,
        accent: Color32,
        opacity: f32,
    ) {
        let ctx = ui.ctx();
        let dark = ui.visuals().dark_mode;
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
        // Only the lower corners are corners of the window.
        let corner = if filled { 0.0 } else { look::look(ctx).corners };
        let round = CornerRadius {
            sw: corner as u8,
            se: corner as u8,
            ..CornerRadius::ZERO
        };
        let mut painter = ui.painter().clone();
        painter.multiply_opacity(opacity);
        draw::plain(&painter, area, round, dark, accent);
        if let Some(picture) = &picture {
            let mut faded = painter.clone();
            faded.multiply_opacity(there);
            draw::cover(&faded, area, round, picture);
        }
        let logo = area.top() + PAGE_TOP + logo_at(height);
        veil(&painter, area, corner, logo, dark);
    }

    /// Returns whether the button to go on was pressed.
    pub fn show(&mut self, ui: &mut Ui, height: f32) -> bool {
        let logo = self.art(ui.ctx(), Art::Logo);
        ui.vertical_centered(|ui| {
            ui.add_space(logo_at(height));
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

/// A soft layer over the wallpaper in the color of the window: clear at the top and
/// nearly solid from the logo down. Text keeps a contrast of at least 7:1 on it, also
/// over a white spot in a dark picture or a black one in a light picture (C3).
fn veil(painter: &Painter, area: Rect, corner: f32, logo: f32, dark: bool) {
    let base = match dark {
        true => [0x0c, 0x0d, 0x10],
        false => [0xf6, 0xf7, 0xf9],
    };
    let tone = |alpha: f32| {
        let [r, g, b] = base;
        Color32::from_rgba_unmultiplied(r, g, b, (alpha * 255.0) as u8)
    };
    // The layer starts higher in a tall window, so that no edge shows.
    let ramp = (area.height() * 0.3).clamp(130.0, 320.0);
    // Where, and how solid.
    let stops = [
        (area.top(), 0.0),
        (logo - ramp, 0.0),
        (logo - ramp * 0.4, 0.5),
        (logo + 6.0, 0.84),
        (logo + 64.0, 0.93),
        (area.bottom(), 0.96),
    ];
    // The rounded corners of the window: a flat strip at the end, the slope above it.
    let bottom = area.bottom() - corner;
    let mut mesh = Mesh::default();
    for (n, (y, alpha)) in stops.into_iter().enumerate() {
        let y = y.clamp(area.top(), bottom);
        mesh.colored_vertex(pos2(area.left(), y), tone(alpha));
        mesh.colored_vertex(pos2(area.right(), y), tone(alpha));
        if n > 0 {
            let v = 2 * n as u32;
            mesh.add_triangle(v - 2, v - 1, v);
            mesh.add_triangle(v - 1, v + 1, v);
        }
    }
    painter.add(Shape::mesh(mesh));
    let foot = Rect::from_min_max(pos2(area.left(), bottom), area.max);
    let round = CornerRadius {
        sw: corner as u8,
        se: corner as u8,
        ..CornerRadius::ZERO
    };
    painter.rect_filled(foot, round, tone(stops[stops.len() - 1].1));
}
