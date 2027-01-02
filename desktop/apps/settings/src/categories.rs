//! The view "Categories", which the app starts with: six large entries in the middle of the window,
//! and behind each of them its pages with a line about each.

use crate::catalog::{GROUPS, Group, PAGES};
use workspace_kit::egui::{
    self, Color32, FontId, Rect, Role, ScrollArea, Sense, StrokeKind, TextureHandle,
    TextureOptions, Ui, WidgetInfo, pos2, vec2,
};
use workspace_kit::icon::Icon;
use workspace_kit::style;

/// How the categories are drawn: with the drawn icons, or with the line icons of the kit.
/// Silas picks one of them; `WORKSPACE_SETTINGS_ICONS=lines` shows the second.
pub struct Pictures {
    drawn: Option<[Option<TextureHandle>; 6]>,
}

impl Default for Pictures {
    fn default() -> Self {
        let lines = std::env::var_os("WORKSPACE_SETTINGS_ICONS").is_some_and(|it| it == "lines");
        Self {
            drawn: (!lines).then(Default::default),
        }
    }
}

impl Pictures {
    fn paint(&mut self, ui: &Ui, rect: Rect, group: usize, faded: bool) {
        let Group { icon, picture, .. } = &GROUPS[group];
        let Some(drawn) = &mut self.drawn else {
            let color = match faded {
                true => style::mark(ui.visuals(), 0.38),
                false => ui.visuals().text_color(),
            };
            Icon(icon).paint(ui.painter(), rect, rect.width() * 0.75, color);
            return;
        };
        let texture = drawn[group].get_or_insert_with(|| {
            // (the PNG files are part of the program, so they are as they should be)
            let picture = image::load_from_memory(picture).map(|it| it.into_rgba8());
            let picture = picture.unwrap_or_else(|_| image::RgbaImage::new(1, 1));
            let size = [picture.width() as usize, picture.height() as usize];
            let picture = egui::ColorImage::from_rgba_unmultiplied(size, picture.as_raw());
            let options = TextureOptions {
                mipmap_mode: Some(egui::TextureFilter::Linear),
                ..TextureOptions::LINEAR
            };
            ui.ctx().load_texture(GROUPS[group].name, picture, options)
        });
        let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        let tint = match faded {
            true => Color32::WHITE.gamma_multiply(0.3),
            false => Color32::WHITE,
        };
        ui.painter().image(texture.id(), rect, whole, tint);
    }
}

/// Between two columns, and between two rows.
const APART: egui::Vec2 = vec2(24.0, 12.0);

/// Columns of entries in the middle of the window.
#[derive(Clone, Copy)]
struct Grid {
    columns: usize,
    wide: f32,
    high: f32,
}

impl Grid {
    fn new(room: f32, most: f32, least: f32, high: f32) -> Self {
        let columns = if room >= 2.0 * least + APART.x { 2 } else { 1 };
        let wide = ((room - APART.x * (columns - 1) as f32) / columns as f32).min(most);
        Self {
            columns,
            wide,
            high,
        }
    }

    fn height(&self, count: usize) -> f32 {
        let rows = count.div_ceil(self.columns) as f32;
        rows * (self.high + APART.y) - APART.y
    }

    /// The place of each of `count` entries, in the middle of the width.
    fn place(&self, ui: &mut Ui, count: usize) -> Vec<Rect> {
        let room = ui.available_width();
        let all = self.columns as f32 * (self.wide + APART.x) - APART.x;
        let (area, _) = ui.allocate_exact_size(vec2(room, self.height(count)), Sense::hover());
        let left = area.left() + ((room - all) / 2.0).max(0.0).floor();
        (0..count)
            .map(|n| {
                let at = vec2(
                    (n % self.columns) as f32 * (self.wide + APART.x),
                    (n / self.columns) as f32 * (self.high + APART.y),
                );
                let min = pos2(left, area.top()) + at;
                Rect::from_min_size(min, vec2(self.wide, self.high))
            })
            .collect()
    }
}

fn categories_grid(size: egui::Vec2) -> Grid {
    // (closer together in a small window, so that more than two can be seen)
    let high = match (size.x < 700.0, size.y < 400.0) {
        (_, true) => 68.0,
        (true, false) => 84.0,
        (false, false) => 112.0,
    };
    Grid::new(size.x - 32.0, 430.0, 340.0, high)
}

/// How high the categories are, so that search results above them leave them room.
pub fn height(size: egui::Vec2) -> f32 {
    categories_grid(size).height(GROUPS.len()) + 32.0
}

/// The categories. Returns the one that was chosen. While people search, `marked` says which pages
/// have a match.
pub fn show(ui: &mut Ui, pictures: &mut Pictures, marked: Option<&[bool]>) -> Option<usize> {
    let mut chosen = None;
    ScrollArea::vertical()
        .id_salt("categories")
        .auto_shrink(false)
        .show(ui, |ui| {
            let grid = categories_grid(vec2(ui.available_width(), ui.available_height()));
            let free = ui.available_height() - grid.height(GROUPS.len());
            // (a little above the middle, where the eye takes it to be)
            ui.add_space((free * 0.4).max(16.0).floor());
            let places = grid.place(ui, GROUPS.len());
            for (n, (group, rect)) in GROUPS.iter().zip(places).enumerate() {
                let state = marked.map(|marked| {
                    (PAGES.iter().zip(marked)).any(|(page, &found)| page.group == n && found)
                });
                let side = if grid.high < 100.0 { 48.0 } else { 64.0 };
                let words = Words {
                    name: group.name,
                    about: group.about,
                    size: 18.0,
                    picture: side,
                    // (beside each other, the names of a row stand at one height)
                    lines: grid.columns,
                };
                let is_clicked = entry(ui, rect, words, state, |ui, place| {
                    pictures.paint(ui, place, n, state == Some(false));
                });
                if is_clicked {
                    chosen = Some(n);
                }
            }
            ui.add_space(16.0);
        });
    chosen
}

/// The pages of one category. Returns the one that was chosen.
pub fn pages(ui: &mut Ui, pictures: &mut Pictures, group: usize) -> Option<usize> {
    let mut chosen = None;
    let pages: Vec<usize> = (0..PAGES.len())
        .filter(|&p| PAGES[p].group == group)
        .collect();
    ScrollArea::vertical()
        .id_salt(("category", group))
        .auto_shrink(false)
        .show(ui, |ui| {
            let grid = Grid::new(ui.available_width() - 32.0, 400.0, 300.0, 68.0);
            ui.add_space(32.0);
            let (area, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), 56.0), Sense::hover());
            let picture = Rect::from_center_size(area.center(), vec2(56.0, 56.0));
            pictures.paint(ui, picture, group, false);
            ui.add_space(8.0);
            ui.vertical_centered(|ui| {
                let color = style::dim(ui.visuals());
                ui.label(egui::RichText::new(GROUPS[group].about).color(color));
            });
            ui.add_space(24.0);
            let places = grid.place(ui, pages.len());
            for (&p, rect) in pages.iter().zip(places) {
                let page = &PAGES[p];
                let words = Words {
                    name: page.title,
                    about: page.about,
                    size: 15.0,
                    picture: 30.0,
                    lines: 1,
                };
                let is_clicked = entry(ui, rect, words, None, |ui, place| {
                    let color = ui.visuals().text_color();
                    Icon(page.icon).paint(ui.painter(), place, 28.0, color);
                });
                if is_clicked {
                    chosen = Some(p);
                }
            }
            ui.add_space(24.0);
        });
    chosen
}

struct Words {
    name: &'static str,
    about: &'static str,
    /// Of the letters of the name.
    size: f32,
    /// The side of the picture.
    picture: f32,
    /// How many lines the line below the name has room for, even if it needs fewer.
    lines: usize,
}

/// A picture with a name and a line beside it, all of which is one button.
fn entry(
    ui: &mut Ui,
    rect: Rect,
    words: Words,
    state: Option<bool>,
    paint: impl FnOnce(&Ui, Rect),
) -> bool {
    let item = ui.interact(rect, ui.scope_id().with(words.name), Sense::click());
    item.widget_info(|| {
        WidgetInfo::labeled(
            Role::Button,
            true,
            format!("{}. {}", words.name, words.about),
        )
    });
    if item.has_focus() {
        item.scroll_to_me(None);
    }
    if !ui.is_rect_visible(rect) {
        return item.clicked();
    }
    let visuals = ui.visuals().clone();
    let painter = ui.painter();
    let round = style::round(ui.ctx(), 14.0);
    if item.is_pointer_button_down_on() {
        painter.add(style::raised(painter, &visuals, rect, round, 0.14));
    } else if item.hovered() {
        painter.add(style::raised(painter, &visuals, rect, round, 0.08));
    }
    if state == Some(true) {
        style::chosen(painter, &visuals, rect, round);
    }
    if style::has_ring(&item) {
        painter.rect_stroke(rect, round, style::ring(&visuals), StrokeKind::Inside);
    }
    let side = words.picture;
    let left = pos2(rect.left() + 16.0, rect.center().y - side / 2.0);
    paint(ui, Rect::from_min_size(left, vec2(side, side)));
    let faded = state == Some(false);
    let (strong, dim) = match faded {
        true => {
            let color = style::mark(&visuals, 0.38);
            (color, color)
        }
        false => (visuals.strong_text_color(), style::dim(&visuals)),
    };
    let text_left = left.x + side + 16.0;
    let room = (rect.right() - 12.0 - text_left).max(40.0);
    let painter = ui.painter();
    let name = painter.layout(
        words.name.to_owned(),
        FontId::proportional(words.size),
        strong,
        room,
    );
    let about = painter.layout(
        words.about.to_owned(),
        FontId::proportional(13.0),
        dim,
        room,
    );
    let line = about.rows.first().map_or(0.0, |row| row.height());
    let reserved = about.size().y.max(line * words.lines as f32);
    let top = rect.center().y - (name.size().y + 4.0 + reserved) / 2.0;
    let below = top + name.size().y + 4.0;
    painter.galley(pos2(text_left, top), name, strong);
    painter.galley(pos2(text_left, below), about, dim);
    item.clicked()
}
