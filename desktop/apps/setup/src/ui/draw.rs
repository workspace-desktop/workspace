//! What the kit does not have: a small picture of the desktop, a choice that is shown as
//! a picture, color swatches and key caps.

use serde_json::Value;
use workspace_kit::egui::epaint::RectShape;
use workspace_kit::egui::{
    self, Align2, Color32, CornerRadius, EventFilter, FontId, Id, Key, Painter, Rect, Response,
    Role, Sense, Stroke, StrokeKind, TextureHandle, Ui, Vec2, WidgetInfo, pos2, vec2,
};
use workspace_kit::style::{self, Kind, Lift};
use workspace_kit::tip::Tip;
use workspace_kit::{egui_phosphor, icon};
use workspace_setup::answers::{Part, layout_picture};

/// The corners of a tile, the same in every state.
const ROUND: f32 = 10.0;
/// Between the picture of a tile and its ring.
const AROUND: f32 = 4.0;
const NAME: f32 = 22.0;

/// A small desktop.
pub struct Shot<'a> {
    pub cfg: &'a Value,
    /// The wallpaper, or none for a plain color.
    pub picture: Option<&'a TextureHandle>,
    pub dark: bool,
    pub accent: Color32,
}

/// Fill `rect` with `picture`, cut around its middle.
pub fn cover(painter: &Painter, rect: Rect, round: CornerRadius, picture: &TextureHandle) {
    let size = picture.resolution_vec2();
    let (want, have) = (rect.width() / rect.height(), size.x / size.y);
    let part = match have > want {
        true => vec2(want / have, 1.0),
        false => vec2(1.0, have / want),
    };
    let uv = Rect::from_center_size(pos2(0.5, 0.5), part);
    painter.add(RectShape::filled(rect, round, Color32::WHITE).with_texture(picture.id(), uv));
}

/// The desktop without a picture: a color that comes from the accent.
pub fn plain(painter: &Painter, rect: Rect, round: CornerRadius, dark: bool, accent: Color32) {
    let base = match dark {
        true => Color32::from_rgb(0x14, 0x16, 0x1b),
        false => Color32::from_rgb(0xea, 0xec, 0xf0),
    };
    let fill = base.lerp_to_gamma(accent, if dark { 0.22 } else { 0.26 });
    painter.rect_filled(rect, round, fill);
}

pub fn desktop(painter: &Painter, rect: Rect, round: CornerRadius, shot: &Shot) {
    match shot.picture {
        Some(picture) => {
            cover(painter, rect, round, picture);
            // Calmer, so that the bars and windows stand out from a busy picture.
            let calm = match shot.dark {
                true => Color32::from_black_alpha(0x50),
                false => Color32::from_white_alpha(0x28),
            };
            painter.rect_filled(rect, round, calm);
        }
        None => plain(painter, rect, round, shot.dark, shot.accent),
    }
    let (window, bar, ink) = match shot.dark {
        true => (
            Color32::from_rgb(0x2b, 0x2e, 0x36),
            Color32::from_rgba_unmultiplied(0x4a, 0x4f, 0x5b, 0xf0),
            Color32::from_gray(0xe6),
        ),
        false => (
            Color32::from_rgb(0xfb, 0xfb, 0xfc),
            Color32::from_rgba_unmultiplied(0xff, 0xff, 0xff, 0xf0),
            Color32::from_gray(0x30),
        ),
    };
    let scale = (rect.width() / 200.0).max(1.0);
    let mut first = true;
    for part in layout_picture(shot.cfg, rect.width(), rect.height()) {
        let at = Rect::from_min_size(rect.min + vec2(part.x, part.y), vec2(part.w, part.h));
        let round = corners(at, part.r * scale.min(2.5), rect, round);
        match part.part {
            Part::Window => {
                painter.rect_filled(at, round, window);
                // The window in use has the accent around it.
                let edge = match first {
                    true => Stroke::new(1.5, shot.accent),
                    false => Stroke::new(1.0, ink.gamma_multiply(0.18)),
                };
                first = false;
                painter.rect_stroke(at, round, edge, StrokeKind::Inside);
            }
            Part::Bar => {
                painter.rect_filled(at, round, bar);
            }
            Part::Mark => {
                painter.rect_filled(at, round, ink.gamma_multiply(0.75));
            }
        }
    }
}

/// The corners of `part`. One that lies in a corner of the whole picture is as round as
/// that, or it would stick out.
fn corners(part: Rect, own: f32, whole: Rect, round: CornerRadius) -> CornerRadius {
    let near = |a: f32, b: f32| (a - b).abs() < 1.0;
    let left = near(part.left(), whole.left());
    let right = near(part.right(), whole.right());
    let top = near(part.top(), whole.top());
    let bottom = near(part.bottom(), whole.bottom());
    let pick = |lies: bool, whole: u8| if lies { whole } else { own as u8 };
    CornerRadius {
        nw: pick(left && top, round.nw),
        ne: pick(right && top, round.ne),
        sw: pick(left && bottom, round.sw),
        se: pick(right && bottom, round.se),
    }
}

/// Arrow keys in a group of which `columns` are in a row. The group is one stop for the
/// Tab key, and the arrows move the choice in it. Returns what they moved to, which gets
/// the keyboard.
pub fn arrows(ui: &Ui, group: Id, count: usize, columns: usize) -> Option<usize> {
    let at = (0..count).find(|n| ui.memory(|m| m.has_focus(group.with(*n))))?;
    let keys = EventFilter {
        horizontal_arrows: true,
        vertical_arrows: true,
        ..Default::default()
    };
    ui.memory_mut(|m| m.set_focus_lock_filter(group.with(at), keys));
    let pressed = |key| ui.input(|i| i.key_pressed(key));
    let to = if pressed(Key::ArrowLeft) {
        at.checked_sub(1)
    } else if pressed(Key::ArrowRight) {
        Some(at + 1)
    } else if pressed(Key::ArrowUp) {
        at.checked_sub(columns)
    } else if pressed(Key::ArrowDown) {
        Some(at + columns)
    } else {
        None
    }
    .filter(|to| *to < count)?;
    ui.memory_mut(|m| m.request_focus(group.with(to)));
    Some(to)
}

/// Only what is chosen can be reached with the Tab key.
fn sense(tab_stop: bool) -> Sense {
    match tab_stop {
        true => Sense::click(),
        false => Sense::CLICK,
    }
}

/// One choice shown as a picture with its name below.
pub struct Tile<'a> {
    pub id: Id,
    pub name: &'a str,
    /// A word or two on the picture.
    pub note: &'a str,
    pub on: bool,
    pub tab_stop: bool,
    /// What is missing, for a choice that can't be made now.
    pub missing: Option<&'a str>,
}

impl Tile<'_> {
    /// `picture` is the size of the picture. `named` puts the name below it.
    pub fn show(
        self,
        ui: &mut Ui,
        picture: Vec2,
        named: bool,
        paint: impl FnOnce(&Painter, Rect, CornerRadius),
    ) -> Response {
        let below = if named { NAME } else { 0.0 };
        let size = picture + vec2(2.0 * AROUND, 2.0 * AROUND + below);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let item = ui.interact(rect, self.id, sense(self.tab_stop));
        let can = self.missing.is_none();
        let label = match self.note.is_empty() {
            true => self.name.to_owned(),
            false => format!("{}, {}", self.name, self.note.to_lowercase()),
        };
        item.widget_info(|| WidgetInfo::selected(Role::RadioButton, can, self.on, &label));
        if item.gained_focus() {
            item.scroll_to_me(None);
        }
        if !ui.is_rect_visible(rect) {
            return item;
        }
        let (painter, visuals) = (ui.painter(), ui.visuals());
        let round = style::round(ui.ctx(), ROUND);
        let shot = Rect::from_min_size(rect.min + Vec2::splat(AROUND), picture);
        paint(painter, shot, round);
        painter.rect_stroke(
            shot,
            round,
            Stroke::new(1.0, style::mark(visuals, 0.2)),
            StrokeKind::Inside,
        );
        if !can {
            let veil = visuals.window_fill.gamma_multiply(0.65);
            painter.rect_filled(shot, round, veil);
        }
        let outer = shot.expand(AROUND);
        let outer_round = round + CornerRadius::same(AROUND as u8);
        if self.on {
            // An outline and a check mark, so that color is not the only sign.
            let line = Stroke::new(2.5, style::accent(visuals));
            painter.rect_stroke(outer, outer_round, line, StrokeKind::Inside);
            check(painter, visuals, shot.right_top() + vec2(-14.0, 14.0));
        } else if item.hovered() && can {
            let line = Stroke::new(1.5, style::mark(visuals, 0.45));
            painter.rect_stroke(outer, outer_round, line, StrokeKind::Inside);
        }
        if style::has_ring(&item) {
            let ring = style::ring(visuals);
            painter.rect_stroke(outer.expand(2.0), outer_round, ring, StrokeKind::Outside);
        }
        if !self.note.is_empty() {
            let text = painter.layout_no_wrap(
                self.note.to_owned(),
                FontId::proportional(11.5),
                visuals.text_color(),
            );
            let middle = shot.center_bottom() - vec2(0.0, shot.height() * 0.28);
            let pill = Rect::from_center_size(middle, text.size() + vec2(14.0, 6.0));
            let round = CornerRadius::from(pill.height() / 2.0);
            painter.rect_filled(pill, round, visuals.window_fill);
            let line = Stroke::new(1.0, style::accent(visuals));
            painter.rect_stroke(pill, round, line, StrokeKind::Inside);
            let at = Align2::CENTER_CENTER.anchor_size(pill.center(), text.size());
            painter.galley(at.min, text, visuals.text_color());
        }
        if named {
            let font = FontId::proportional(14.0);
            let color = if can {
                visuals.text_color()
            } else {
                style::off(visuals)
            };
            let line = pos2(shot.left() + 2.0, rect.bottom() - NAME / 2.0);
            let mut job = egui::text::LayoutJob::simple_singleline(self.name.into(), font, color);
            job.wrap = egui::text::TextWrapping::truncate_at_width(picture.x - 4.0);
            let name = painter.layout_job(job);
            let at = Align2::LEFT_CENTER.anchor_size(line, name.size());
            painter.galley(at.min, name, color);
        }
        item
    }
}

/// A check mark in a dot of the accent color.
fn check(painter: &Painter, visuals: &egui::Visuals, at: egui::Pos2) {
    let rect = Rect::from_center_size(at, Vec2::splat(20.0));
    let round = CornerRadius::same(10);
    let ink = style::block(painter, visuals, rect, round, Kind::Accent, Lift::Rest);
    icon::Icon(egui_phosphor::regular::CHECK).paint(painter, rect, 13.0, ink);
}

/// A dot of one accent color.
pub fn swatch(
    ui: &mut Ui,
    id: Id,
    name: &str,
    color: Color32,
    on: bool,
    tab_stop: bool,
) -> Response {
    const SIZE: f32 = 36.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(SIZE), Sense::hover());
    let item = ui.interact(rect, id, sense(tab_stop));
    item.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, on, name));
    let (painter, visuals) = (ui.painter(), ui.visuals());
    let middle = rect.center();
    painter.circle_filled(middle, 12.0, color);
    if on {
        painter.circle_stroke(middle, 16.0, Stroke::new(2.0, visuals.text_color()));
        let light = color.r() as u32 * 3 + color.g() as u32 * 6 + color.b() as u32;
        let ink = if light > 1500 {
            Color32::BLACK
        } else {
            Color32::WHITE
        };
        icon::Icon(egui_phosphor::regular::CHECK).paint(painter, rect, 14.0, ink);
    } else if item.hovered() {
        painter.circle_stroke(middle, 15.0, Stroke::new(1.5, style::mark(visuals, 0.45)));
    }
    if style::has_ring(&item) {
        painter.circle_stroke(middle, 19.0, style::ring(visuals));
    }
    item.clone().tip(name);
    item
}

/// The name of a key as it is on the keyboard.
pub fn key_cap(ui: &mut Ui, words: &str) {
    let color = ui.visuals().text_color();
    let text = ui
        .painter()
        .layout_no_wrap(words.to_owned(), FontId::proportional(13.0), color);
    let size = vec2((text.size().x + 18.0).max(30.0), 28.0);
    let (rect, item) = ui.allocate_exact_size(size, Sense::hover());
    item.widget_info(|| WidgetInfo::labeled(Role::Label, true, words));
    let (painter, visuals) = (ui.painter(), ui.visuals());
    let round = style::round(ui.ctx(), 7.0);
    let ink = style::block(painter, visuals, rect, round, Kind::Plain, Lift::Rest);
    let at = Align2::CENTER_CENTER.anchor_size(rect.center(), text.size());
    painter.galley_with_override_text_color(at.min, text, ink);
}
