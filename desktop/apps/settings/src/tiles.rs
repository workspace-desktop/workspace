//! A group of pictures of which one is chosen, such as the themes. It is one stop for the Tab key,
//! and the arrow keys move through it. Space or Enter chooses. (K5) The kit's tile list scrolls by
//! itself, which does not fit into a page that scrolls.

use workspace_kit::egui::{
    self, Align2, EventFilter, FontId, Key, Rect, Role, Sense, Stroke, StrokeKind, Ui, WidgetInfo,
    pos2, vec2,
};
use workspace_kit::style;
use workspace_kit::{egui_phosphor, icon::Icon, tip::Tip};

const CHECK: Icon = Icon(egui_phosphor::regular::CHECK);
const GAP: f32 = 14.0;
const CAPTION: f32 = 20.0;

pub struct Tiles<'a> {
    pub name: &'a str,
    pub count: usize,
    pub chosen: Option<usize>,
    /// Of the picture. With a caption it is the smallest size, and the tiles fill the width.
    pub size: egui::Vec2,
    pub caption: bool,
}

impl Tiles<'_> {
    /// `label` is the name of a tile, `paint` draws its picture. Returns what the person chose.
    pub fn show(
        self,
        ui: &mut Ui,
        label: impl Fn(usize) -> String,
        mut paint: impl FnMut(&mut Ui, Rect, usize),
    ) -> Option<usize> {
        let group = ui.make_persistent_id(self.name);
        let wide = ui.available_width();
        let fit = ((wide + GAP) / (self.size.x + GAP)).floor().max(1.0);
        let (columns, size) = if self.caption {
            let width = (wide - GAP * (fit - 1.0)) / fit;
            let size = vec2(width, (width * self.size.y / self.size.x).round());
            (fit as usize, size)
        } else {
            ((fit as usize).min(self.count), self.size)
        };
        let id = |n: usize| group.with(n);
        let mut focused = (0..self.count).find(|n| ui.memory(|m| m.has_focus(id(*n))));
        if let Some(at) = focused {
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
            };
            if let Some(to) = to.filter(|to| *to < self.count) {
                ui.memory_mut(|m| m.request_focus(id(to)));
                focused = Some(to);
                ui.ctx().data_mut(|d| d.insert_temp(group, true));
            }
        }
        let has_moved = ui
            .ctx()
            .data_mut(|d| d.remove_temp::<bool>(group))
            .is_some();
        let stop = focused.unwrap_or_else(|| self.chosen.unwrap_or(0));
        let high = size.y + if self.caption { CAPTION + 6.0 } else { 0.0 };
        let rows = self.count.div_ceil(columns.max(1));
        let all = vec2(wide, rows as f32 * (high + GAP) - GAP);
        let (space, _) = ui.allocate_exact_size(all.max(vec2(wide, 0.0)), Sense::hover());
        ui.ctx().accesskit_node_builder(group, |node| {
            node.set_role(Role::RadioGroup);
            node.set_label(self.name);
        });
        let mut picked = None;
        for n in 0..self.count {
            let (column, row) = (n % columns, n / columns);
            let min = space.min + vec2(column as f32 * (size.x + GAP), row as f32 * (high + GAP));
            let rect = Rect::from_min_size(min, vec2(size.x, high));
            let sense = match n == stop {
                true => Sense::click(),
                false => Sense::CLICK,
            };
            let item = ui.interact(rect, id(n), sense);
            if item.has_focus() {
                let arrows = EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    ..Default::default()
                };
                ui.memory_mut(|m| m.set_focus_lock_filter(id(n), arrows));
                if has_moved {
                    ui.scroll_to_rect(rect, None);
                }
            }
            if item.clicked() {
                picked = Some(n);
                item.request_focus();
            }
            let is_chosen = self.chosen == Some(n);
            item.widget_info(|| {
                WidgetInfo::selected(egui::Role::RadioButton, true, is_chosen, label(n))
            });
            if !ui.is_rect_visible(rect.expand(4.0)) {
                continue;
            }
            let picture = Rect::from_min_size(min, size);
            paint(ui, picture, n);
            let (painter, visuals) = (ui.painter(), ui.visuals());
            let round = style::round(ui.ctx(), 8.0);
            painter.rect_stroke(picture, round, style::rim(visuals), StrokeKind::Inside);
            if item.hovered() && !is_chosen {
                let edge = Stroke::new(2.0, style::dim(visuals));
                painter.rect_stroke(picture, round, edge, StrokeKind::Inside);
            }
            if is_chosen {
                // An outline all around and a check mark, not only a color. (C2)
                let accent = style::accent(visuals);
                let outline = Stroke::new(3.0, accent);
                painter.rect_stroke(picture, round, outline, StrokeKind::Outside);
                // (in the corner, so that it does not cover the picture; a swatch has no corner)
                let middle = match size.x > 60.0 {
                    true => picture.right_bottom() - vec2(16.0, 16.0),
                    false => picture.center(),
                };
                let mark = Rect::from_center_size(middle, vec2(20.0, 20.0));
                painter.circle_filled(middle, 10.0, accent);
                // (white, unless it has less than 3:1 on this color)
                let ink = match egui::Rgba::from(accent).intensity() > 0.3 {
                    true => egui::Color32::BLACK,
                    false => egui::Color32::WHITE,
                };
                CHECK.paint(painter, mark, 13.0, ink);
            }
            if style::has_ring(&item) {
                let around = picture.expand(if is_chosen { 6.0 } else { 3.0 });
                let round = style::round(ui.ctx(), 11.0);
                painter.rect_stroke(around, round, style::ring(visuals), StrokeKind::Outside);
            }
            if self.caption {
                let at = pos2(picture.center().x, picture.bottom() + 6.0);
                let font = FontId::proportional(13.0);
                let color = match is_chosen {
                    true => visuals.strong_text_color(),
                    false => visuals.text_color(),
                };
                let mut job = egui::text::LayoutJob::simple_singleline(label(n), font, color);
                job.wrap = egui::text::TextWrapping::truncate_at_width(size.x);
                let words = ui.fonts_mut(|f| f.layout_job(job));
                let words_at = Align2::CENTER_TOP.anchor_size(at, words.size());
                ui.painter().galley(words_at.min, words, color);
            } else {
                item.tip(label(n));
            }
        }
        picked
    }
}
