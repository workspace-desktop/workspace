//! The content keeps to a width that is comfortable to read, in the middle of a wider window.

use workspace_kit::egui::{Ui, UiBuilder, vec2};

/// The widest that the content gets.
const WIDEST: f32 = 1040.0;

/// Show what `add` draws in the middle, not wider than [`WIDEST`]. It belongs inside a scroll area,
/// so that the scroll bar stays at the edge of the window.
pub fn middle<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let room = ui.available_rect_before_wrap();
    let side = ((room.width() - WIDEST) / 2.0).max(0.0).floor();
    let rect = room.shrink2(vec2(side, 0.0));
    ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
        ui.set_width(rect.width());
        add(ui)
    })
    .inner
}
