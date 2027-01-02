//! What the kit does not have: a round mark, a ring that always turns, and text that ends with
//! three dots after some lines.

use std::f32::consts::TAU;
use std::sync::Arc;

use workspace_check::checks::State;
use workspace_kit::egui::text::{LayoutJob, TextWrapping};
use workspace_kit::egui::{
    self, Color32, FontId, Galley, Painter, Pos2, Rect, Shape, Stroke, Ui, vec2,
};
use workspace_kit::icon::{self, Icon};
use workspace_kit::style::{self, Kind};

pub fn mark_of(state: State) -> (Icon, Kind) {
    match state {
        State::Works => (icon::GOOD, Kind::Good),
        State::Problem => (icon::WARNING, Kind::Warning),
        State::Missing => (Icon(egui_phosphor::regular::MINUS_CIRCLE), Kind::Plain),
        State::Untested => (Icon(egui_phosphor::regular::CIRCLE_DASHED), Kind::Plain),
    }
}

/// An icon on a round ground of its color.
pub fn bubble(ui: &mut Ui, icon: Icon, kind: Kind, size: f32) {
    let (rect, _) = ui.allocate_exact_size(vec2(size, size), egui::Sense::hover());
    let color = style::color(ui.visuals(), kind);
    ui.painter()
        .circle_filled(rect.center(), size / 2.0, color.gamma_multiply(0.18));
    icon.paint(ui.painter(), rect, size * 0.5, color);
}

/// A ring that turns with every picture. The spinner of the kit stands still when animations
/// are off, and "Drawing speed" measures movement.
pub fn ring(ui: &Ui, middle: Pos2, radius: f32) {
    let color = style::accent(ui.visuals());
    let from = (ui.input(|i| i.time) % 0.9 / 0.9) as f32 * TAU;
    ui.painter()
        .circle_stroke(middle, radius, Stroke::new(2.0, color.gamma_multiply(0.25)));
    let line = (0..=16)
        .map(|n| middle + radius * egui::Vec2::angled(from + n as f32 / 32.0 * TAU))
        .collect();
    ui.painter().add(Shape::line(line, Stroke::new(2.0, color)));
    ui.ctx().request_repaint();
}

/// Text in at most `rows` lines.
pub fn lines(
    painter: &Painter,
    text: &str,
    size: f32,
    color: Color32,
    width: f32,
    rows: usize,
) -> Arc<Galley> {
    let mut job = LayoutJob::simple(text.into(), FontId::proportional(size), color, width);
    job.wrap = TextWrapping {
        max_width: width,
        max_rows: rows,
        break_anywhere: false,
        overflow_character: Some('…'),
    };
    painter.layout_job(job)
}

/// Screens next to each other, each in its own proportions, against the left edge of `rect`.
pub fn screens(ui: &Ui, rect: Rect, sizes: &[(f32, f32)]) {
    const GAP: f32 = 6.0;
    let wide: f32 = sizes.iter().map(|(w, _)| w).sum();
    let high = sizes.iter().map(|(_, h)| *h).fold(0.0, f32::max);
    if wide <= 0.0 || high <= 0.0 {
        return;
    }
    let scale = ((rect.width() - GAP * sizes.len().saturating_sub(1) as f32) / wide)
        .min(rect.height() / high);
    let color = ui.visuals().text_color();
    let mut x = rect.left();
    for (w, h) in sizes {
        let one = Rect::from_min_size(
            egui::pos2(x, rect.bottom() - h * scale),
            vec2(w * scale, h * scale),
        );
        ui.painter()
            .rect_filled(one, style::round(ui.ctx(), 4.0), color.gamma_multiply(0.14));
        ui.painter().rect_stroke(
            one,
            style::round(ui.ctx(), 4.0),
            Stroke::new(1.0, color.gamma_multiply(0.5)),
            egui::StrokeKind::Inside,
        );
        x += w * scale + GAP;
    }
}
