//! The start: whether this computer works well with Workspace, and one tile for each check, in
//! an order that stays.

use workspace_check::checks::{self, State, count};
use workspace_check::js;
use workspace_check::words::{self, TILES, words_of};
use workspace_kit::egui::{
    self, Align, Layout, Rect, Response, Role, Sense, Stroke, StrokeKind, Ui, WidgetInfo, pos2,
    vec2,
};
use workspace_kit::icon::{self, Icon};
use workspace_kit::parts::{Button, banner, steady_label};
use workspace_kit::style::{self, Kind};

use super::paint::{self, bubble, mark_of};
use super::{Do, Network, Page, Window};

const GAP: f32 = 10.0;
/// A tile takes its share of the height, between these two.
const TILE: std::ops::RangeInclusive<f32> = 118.0..=140.0;
/// The narrowest tile.
const WIDE: f32 = 190.0;
const TOP: f32 = 56.0;
/// What the network tile says before the click.
const ASKS: &str = "It asks your router, your DNS servers and the DNS servers of Cloudflare, Quad9 and Google. It sends nothing about you.";

/// How many tiles wide. The network tile has room to say whom it asks, and for its button.
fn span(id: &str) -> usize {
    if id == "network" { 2 } else { 1 }
}

/// The tiles in their rows. Where the wide one does not fit at the end of a row, the next tile
/// that fits goes there first.
fn rows_of(columns: usize) -> Vec<Vec<&'static str>> {
    let mut left = TILES.to_vec();
    let mut rows = Vec::new();
    while !left.is_empty() {
        let (mut row, mut free) = (Vec::new(), columns);
        while let Some(at) = left.iter().position(|id| span(id) <= free) {
            free -= span(left[at]);
            row.push(left.remove(at));
        }
        if row.is_empty() {
            break;
        }
        rows.push(row);
    }
    rows
}

pub fn icon_of(id: &str) -> Icon {
    use egui_phosphor::regular as i;
    Icon(match id {
        "graphics" => i::GRAPHICS_CARD,
        "drawing" => i::GAUGE,
        "sound" => i::SPEAKER_HIGH,
        "screens" => i::MONITOR,
        "recording" => i::RECORD,
        "network" => i::WIFI_HIGH,
        "firmware" => i::DESKTOP_TOWER,
        "bluetooth" => i::BLUETOOTH,
        "power" => i::BATTERY_HIGH,
        "input" => i::KEYBOARD,
        "x11" => i::APP_WINDOW,
        "portals" => i::FOLDER_OPEN,
        "shell" => i::SQUARES_FOUR,
        _ => i::POWER,
    })
}

impl Window {
    pub(super) fn overview(&mut self, ui: &mut Ui) {
        ui.spacing_mut().item_spacing = vec2(GAP, GAP);
        if let Some(asleep) = &self.asleep
            && self
                .tests
                .get("sleep")
                .is_some_and(|t| t["result"] == asleep.result)
        {
            let words = format!(
                "{} It began on {}. The report will say so.",
                words::sleep_words(&self.tests["sleep"]),
                js::when(&asleep.at)
            );
            banner(ui, Kind::Warning, &words, None);
        }
        if self.elsewhere {
            banner(
                ui,
                Kind::Plain,
                "This is another desktop. The check can tell why Workspace did not start, but not how fast it draws.",
                None,
            );
        }
        self.verdict(ui);

        let width = ui.available_width().min(1400.0);
        let columns = (((width + GAP) / (WIDE + GAP)) as usize).clamp(2, 4);
        let each = ((width - GAP * (columns - 1) as f32) / columns as f32).floor();
        let tiles = rows_of(columns);
        let rows = tiles.len() as f32;
        let high = (((ui.available_height() - GAP * (rows - 1.0)) / rows).floor())
            .clamp(*TILE.start(), *TILE.end());
        let mut open = None;
        let mut ask = false;
        for row in tiles {
            ui.horizontal(|ui| {
                for id in row {
                    let wide = each * span(id) as f32 + GAP * (span(id) - 1) as f32;
                    let (tile, asked) = self.tile(ui, id, vec2(wide, high));
                    ask |= asked;
                    if self.focus == Some(id) {
                        tile.request_focus();
                        self.focus = None;
                    }
                    if tile.clicked() && self.results.contains_key(id) {
                        open = Some(id);
                    }
                }
            });
        }
        if ask {
            self.check_network();
        }
        if let Some(id) = open {
            self.go(Page::Details(id));
        }
    }

    /// In large: how it went. Below it the problems, and beside it the button that goes on. All
    /// of it keeps its size while the checks run.
    fn verdict(&mut self, ui: &mut Ui) {
        let bad: Vec<(&str, &str)> = self.problems().map(|(id, title, _)| (id, title)).collect();
        let (title, icon, kind) = match (self.done(), bad.len()) {
            (false, _) => (
                "Checking this computer".to_string(),
                Icon(egui_phosphor::regular::MAGNIFYING_GLASS),
                Kind::Accent,
            ),
            (true, 0) => ("No problems found".into(), icon::GOOD, Kind::Good),
            (true, n) => (
                format!("{} found", count(n as i64, "problem")),
                icon::WARNING,
                Kind::Warning,
            ),
        };
        let button = match self.questions.len() {
            _ if !self.done() => "Answer the questions".to_string(),
            0 => "To the report".into(),
            n => format!("Answer {}", count(n as i64, "question")),
        };
        let mut open = None;
        let mut on = false;
        ui.horizontal(|ui| {
            ui.set_height(TOP);
            bubble(ui, icon, kind, TOP - 8.0);
            let narrow = ui.available_width() < 520.0;
            let words = (ui.available_width() - if narrow { 0.0 } else { 230.0 }).max(100.0);
            ui.allocate_ui_with_layout(vec2(words, TOP), Layout::top_down(Align::LEFT), |ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                ui.add(egui::Label::new(egui::RichText::new(title).size(21.0).strong()).truncate());
                ui.horizontal(|ui| {
                    ui.set_height(24.0);
                    if bad.is_empty() {
                        let dim = style::dim(ui.visuals());
                        ui.visuals_mut().override_text_color = Some(dim);
                        if self.done() {
                            ui.add(egui::Label::new("Select a tile for its details.").truncate());
                            return;
                        }
                        // Until it is allowed and has run, what stands for the network check
                        // does not count.
                        let stands_in = usize::from(self.network != Network::Allowed);
                        let checked = self.results.len().saturating_sub(stands_in);
                        let all =
                            checks::CHECKS.len() - usize::from(self.network == Network::Waits);
                        // The words behind the number stay where they are while it grows.
                        ui.spacing_mut().item_spacing.x = 0.0;
                        steady_label(ui, &checked.to_string(), &all.to_string());
                        let rest = format!(" of {all} checked. Keep this window in view.");
                        ui.add(egui::Label::new(rest).truncate());
                        return;
                    }
                    for (n, (id, title)) in bad.iter().enumerate() {
                        let left = bad.len() - n;
                        // Room for "+3" after the last one that fits.
                        if ui.available_width() < title.len() as f32 * 8.0 + 60.0 && left > 1 {
                            ui.label(format!("+{left} more"));
                            break;
                        }
                        if chip(ui, title).clicked() {
                            open = Some(*id);
                        }
                    }
                });
            });
            if !narrow {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    on = Button::new(button.as_str())
                        .important()
                        .needs(self.done(), "The checks still run")
                        .show(ui);
                });
            }
        });
        // In a narrow window the button has a row of its own.
        if ui.available_width() < 520.0 + TOP {
            on |= Button::new(button.as_str())
                .important()
                .needs(self.done(), "The checks still run")
                .show(ui);
        }
        if let Some(id) = checks::CHECKS
            .iter()
            .map(|c| c.id)
            .find(|id| open == Some(*id))
        {
            self.go(Page::Details(id));
        }
        if on {
            self.act(Do::Forward);
        }
    }

    /// One tile, and whether the button that allows the network check was clicked.
    fn tile(&self, ui: &mut Ui, id: &'static str, size: egui::Vec2) -> (Response, bool) {
        let title = checks::by_id(id).map_or(id, |c| c.title);
        let network = (id == "network").then_some(self.network);
        let asks = network == Some(Network::Waits);
        let busy = self.checking == Some(id) || network == Some(Network::Asking);
        let result = self
            .results
            .get(id)
            .filter(|_| network != Some(Network::Asking));
        let opens = result.is_some() && !asks;
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let item = ui.interact(
            rect,
            ui.scope_id().with(id),
            if opens {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let words = result.map(|r| words_of(id, r));
        let says = match (result, &words) {
            (Some(r), _) if asks => format!("{title}: {}. {ASKS}", r.state.words()),
            (Some(r), Some((large, small))) => {
                format!("{title}: {}. {large}. {small}", r.state.words())
            }
            _ => format!("{title}: checking"),
        };
        item.widget_info(|| WidgetInfo::labeled(Role::Button, opens, &says));
        if !ui.is_rect_visible(rect) {
            return (item, false);
        }
        let visuals = ui.visuals().clone();
        let painter = ui.painter_at(rect);
        let round = style::round(ui.ctx(), 12.0);
        let state = result.map(|r| r.state);
        let part = if item.is_pointer_button_down_on() {
            0.04
        } else if item.hovered() && opens {
            0.13
        } else {
            0.07
        };
        painter.add(style::raised(&painter, &visuals, rect, round, part));
        // A problem is tinted and has a mark, so color is not the only sign.
        let edge = if state == Some(State::Problem) {
            let color = style::color(&visuals, Kind::Warning);
            painter.rect_filled(rect, round, color.gamma_multiply(0.14));
            Stroke::new(1.0, color.gamma_multiply(0.8))
        } else {
            style::rim(&visuals)
        };
        painter.rect_stroke(rect, round, edge, StrokeKind::Inside);
        if style::has_ring(&item) {
            painter.rect_stroke(rect, round, style::ring(&visuals), StrokeKind::Inside);
        }

        let inside = rect.shrink2(vec2(14.0, 11.0));
        let dim = style::dim(&visuals);
        let slot = |x: f32| Rect::from_center_size(pos2(x, inside.top() + 9.0), vec2(18.0, 18.0));
        icon_of(id).paint(&painter, slot(inside.left() + 9.0), 17.0, dim);
        let name = paint::lines(&painter, title, 13.0, dim, inside.width() - 52.0, 1);
        painter.galley(
            pos2(
                inside.left() + 26.0,
                inside.top() + 9.0 - name.size().y / 2.0,
            ),
            name,
            dim,
        );
        let at = slot(inside.right() - 9.0);
        match state {
            Some(state) => {
                let (icon, kind) = mark_of(state);
                icon.paint(&painter, at, 18.0, style::color(&visuals, kind));
            }
            None if busy => paint::ring(ui, at.center(), 7.0),
            None => {}
        }
        let mut top = inside.top() + 26.0;
        if asks {
            let text = paint::lines(&painter, ASKS, 12.5, dim, inside.width(), 2);
            painter.galley(pos2(inside.left(), top), text, dim);
            let at = Rect::from_min_max(pos2(inside.left(), inside.bottom() - 34.0), inside.max);
            let mut below = ui.new_child(egui::UiBuilder::new().max_rect(at));
            let asked = Button::new("Check the network").show(&mut below);
            return (item, asked);
        }
        let (large, small) = match words {
            Some(words) => words,
            None => {
                let large = if busy { "Checking" } else { "Waiting" };
                (large.into(), String::new())
            }
        };
        let color = if result.is_some() {
            visuals.text_color()
        } else {
            dim
        };
        let large = paint::lines(&painter, &held(&large), 16.0, color, inside.width(), 2);
        let high = large.size().y;
        painter.galley(pos2(inside.left(), top), large, color);
        top += high + 2.0;
        let rows = (((inside.bottom() - top) / 15.0) as usize).clamp(1, 3);
        // The list of screens has a line for each.
        let small = small.lines().take(rows).collect::<Vec<_>>().join("\n");
        let small = paint::lines(&painter, &held(&small), 12.5, dim, inside.width(), rows);
        painter.galley(pos2(inside.left(), top), small, dim);
        (item, false)
    }
}

/// A number and its unit stay on one line.
fn held(text: &str) -> String {
    ["ms", "MB", "GB", "Hz"]
        .into_iter()
        .fold(text.to_string(), |text, unit| {
            text.replace(&format!(" {unit}"), &format!("\u{a0}{unit}"))
        })
}

/// A problem by its name, which opens its page.
fn chip(ui: &mut Ui, title: &str) -> Response {
    let galley = ui.painter().layout_no_wrap(
        title.into(),
        egui::FontId::proportional(13.0),
        ui.visuals().text_color(),
    );
    let (rect, item) = ui.allocate_exact_size(vec2(galley.size().x + 20.0, 24.0), Sense::click());
    item.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Problem: {title}")));
    let visuals = ui.visuals();
    let color = style::color(visuals, Kind::Warning);
    let round = style::round(ui.ctx(), 9.0);
    ui.painter().rect_filled(
        rect,
        round,
        color.gamma_multiply(if item.hovered() { 0.3 } else { 0.18 }),
    );
    let edge = if style::has_ring(&item) {
        style::ring(visuals)
    } else {
        Stroke::new(1.0, color.gamma_multiply(0.7))
    };
    ui.painter()
        .rect_stroke(rect, round, edge, StrokeKind::Inside);
    ui.painter().galley(
        rect.center() - galley.size() / 2.0,
        galley,
        visuals.text_color(),
    );
    item.on_hover_cursor(egui::CursorIcon::PointingHand)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tile_has_one_place_in_rows_that_fit() {
        for columns in 2..=4 {
            let rows = rows_of(columns);
            assert!(
                rows.iter()
                    .all(|r| r.iter().map(|id| span(id)).sum::<usize>() <= columns)
            );
            let mut all: Vec<_> = rows.into_iter().flatten().collect();
            all.sort_unstable();
            let mut tiles = TILES.to_vec();
            tiles.sort_unstable();
            assert_eq!(all, tiles);
        }
        assert_eq!(rows_of(4)[1], ["recording", "network", "firmware"]);
    }
}
