//! The view "All settings": every page at once, as icons with names in groups. (F6)

use crate::catalog::{GROUPS, Group, PAGES, Page};
use workspace_kit::egui::text::{LayoutJob, TextWrapping};
use workspace_kit::egui::{
    self, Align, Align2, Color32, FontId, Rect, Role, Sense, Stroke, StrokeKind, TextStyle, Ui,
    WidgetInfo, pos2, vec2,
};
use workspace_kit::icon::Icon;
use workspace_kit::style;

const TILE: f32 = 84.0;
const HIGH: f32 = 72.0;
/// Between two tiles.
const APART: f32 = 2.0;
/// The column of the group names, if the window is wide enough for it.
const NAMES: f32 = 146.0;
const PICTURE: f32 = 30.0;

/// Returns the page that was clicked. While people search, `marked` says which pages have a match.
pub fn show(ui: &mut Ui, marked: Option<&[bool]>) -> Option<usize> {
    let mut chosen = None;
    // (names go above their group if there would be room for fewer than six tiles beside them)
    let is_wide = ui.available_width() >= NAMES + 6.0 * (TILE + APART);
    ui.spacing_mut().item_spacing = vec2(APART, 0.0);
    for (group, Group { name, .. }) in GROUPS.iter().enumerate() {
        let pages: Vec<usize> = (0..PAGES.len())
            .filter(|&p| PAGES[p].group == group)
            .collect();
        if group > 0 {
            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), Sense::hover());
            let color = style::mark(ui.visuals(), 0.14);
            ui.painter()
                .hline(line.x_range(), line.center().y, Stroke::new(1.0, color));
        }
        let beside = if is_wide { NAMES } else { 0.0 };
        let room = (ui.available_width() - beside).max(TILE);
        let columns = ((room + APART) / (TILE + APART)).floor().max(1.0) as usize;
        let rows = pages.len().div_ceil(columns);
        let above = if is_wide { 0.0 } else { 24.0 };
        let size = vec2(ui.available_width(), above + rows as f32 * HIGH);
        let (area, _) = ui.allocate_exact_size(size, Sense::hover());
        let place = match is_wide {
            true => Rect::from_min_size(area.min, vec2(NAMES, HIGH)),
            false => Rect::from_min_size(area.min, vec2(area.width(), above)),
        };
        heading(ui, place, name, ("group", group));
        for (n, &p) in pages.iter().enumerate() {
            let at = area.min
                + vec2(
                    beside + (n % columns) as f32 * (TILE + APART),
                    above + (n / columns) as f32 * HIGH,
                );
            let rect = Rect::from_min_size(at, vec2(TILE, HIGH));
            let state = marked.map(|marked| marked[p]);
            if tile(ui, rect, &PAGES[p], state) {
                chosen = Some(p);
            }
        }
    }
    chosen
}

fn heading(ui: &mut Ui, place: Rect, name: &str, id: impl std::hash::Hash + std::fmt::Debug) {
    let font = FontId::proportional(14.0);
    let color = ui.visuals().text_color();
    let words = ui
        .painter()
        .layout(name.to_owned(), font, color, place.width() - 8.0);
    let at =
        Align2::LEFT_CENTER.anchor_size(pos2(place.left() + 4.0, place.center().y), words.size());
    ui.painter().galley(at.min, words, color);
    let item = ui.interact(at, ui.scope_id().with(id), Sense::hover());
    item.widget_info(|| WidgetInfo::labeled(Role::Heading, true, name));
}

/// `state` is whether the page has a match, while people search.
fn tile(ui: &mut Ui, rect: Rect, page: &Page, state: Option<bool>) -> bool {
    let item = ui.interact(rect, ui.scope_id().with(page.id), Sense::click());
    item.widget_info(|| WidgetInfo::labeled(Role::Button, true, page.title));
    if item.has_focus() {
        item.scroll_to_me(None);
    }
    if !ui.is_rect_visible(rect) {
        return item.clicked();
    }
    let visuals = ui.visuals().clone();
    let painter = ui.painter();
    let round = style::round(ui.ctx(), 10.0);
    let shape = rect.shrink(1.0);
    if item.is_pointer_button_down_on() {
        painter.add(style::raised(painter, &visuals, shape, round, 0.14));
    } else if item.hovered() {
        painter.add(style::raised(painter, &visuals, shape, round, 0.08));
    }
    if state == Some(true) {
        style::chosen(painter, &visuals, shape, round);
    }
    if style::has_ring(&item) {
        painter.rect_stroke(shape, round, style::ring(&visuals), StrokeKind::Inside);
    }
    let color = match state {
        Some(false) => style::mark(&visuals, 0.38),
        _ => visuals.text_color(),
    };
    let picture = Rect::from_min_size(
        pos2(rect.center().x - PICTURE / 2.0, rect.top() + 8.0),
        vec2(PICTURE, PICTURE),
    );
    Icon(page.icon).paint(painter, picture, PICTURE, color);
    name(ui, rect, page.title, color);
    item.clicked()
}

/// The name under the icon, in up to two lines.
fn name(ui: &Ui, tile: Rect, title: &str, color: Color32) {
    let mut font = TextStyle::Button.resolve(ui.style());
    font.size = font.size.min(13.0);
    let mut job = LayoutJob::simple(title.to_owned(), font, color, tile.width() - 4.0);
    job.halign = Align::Center;
    job.wrap = TextWrapping {
        max_width: tile.width() - 4.0,
        max_rows: 2,
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    let words = ui.painter().layout_job(job);
    let at = pos2(tile.center().x, tile.top() + 8.0 + PICTURE + 3.0);
    ui.painter().galley(at, words, color);
}

/// How high the start page is, so that the results above it leave it room.
pub fn height(width: f32) -> f32 {
    let is_wide = width >= NAMES + 6.0 * (TILE + APART);
    let beside = if is_wide { NAMES } else { 0.0 };
    let columns = ((width - beside + APART) / (TILE + APART)).floor().max(1.0) as usize;
    let mut height = 0.0;
    for group in 0..GROUPS.len() {
        let count = PAGES.iter().filter(|it| it.group == group).count();
        let above = if is_wide { 0.0 } else { 24.0 };
        height += above + count.div_ceil(columns) as f32 * HIGH + 9.0;
    }
    height - 9.0 + egui::Margin::same(16).sum().y
}
