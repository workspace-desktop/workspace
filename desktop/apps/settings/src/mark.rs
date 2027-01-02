//! Marks the setting that somebody chose in the search, on its page. (F7)

use workspace_kit::egui::{self, Ui};
use workspace_kit::style;

#[derive(Default)]
pub struct Mark {
    /// The row id of the setting.
    row: Option<&'static str>,
    /// It still has to be scrolled into view.
    is_new: bool,
}

impl Mark {
    pub fn set(&mut self, row: &'static str) {
        *self = Self {
            row: Some(row).filter(|row| !row.is_empty()),
            is_new: true,
        };
    }

    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Show what `add` draws, with a ring around it if it has one of these row ids.
    pub fn around<R>(&mut self, ui: &mut Ui, rows: &[&str], add: impl FnOnce(&mut Ui) -> R) -> R {
        // (the mark goes with the first click or key that comes after it)
        let is_done = !self.is_new
            && ui.input(|i| {
                i.pointer.any_pressed()
                    || (i.events.iter())
                        .any(|it| matches!(it, egui::Event::Key { pressed: true, .. }))
            });
        if is_done {
            self.clear();
        }
        let shown = ui.vertical(add);
        if self.row.is_some_and(|row| rows.contains(&row)) {
            let rect = shown.response.rect.expand(8.0);
            let ring = egui::Stroke::new(2.0, style::accent(ui.visuals()));
            let round = style::round(ui.ctx(), 10.0);
            ui.painter()
                .rect_stroke(rect, round, ring, egui::StrokeKind::Outside);
            if std::mem::take(&mut self.is_new) {
                ui.scroll_to_rect(rect, Some(egui::Align::Center));
            }
        }
        shown.inner
    }
}
