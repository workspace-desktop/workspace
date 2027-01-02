//! The drawn pictures: a small desktop in each theme, in light and dark, and of a wallpaper.

use super::theme::{Colors, Theme};
use crate::appearance::thumbs::Thumb;
use workspace_kit::egui::epaint::{Mesh, RectShape};
use workspace_kit::egui::{
    Color32, CornerRadius, Painter, Rect, Shape, Stroke, StrokeKind, pos2, vec2,
};

/// `top` over `base`, `part` of it.
pub fn over(base: Color32, top: Color32, part: f32) -> Color32 {
    let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * part).round() as u8;
    Color32::from_rgb(
        mix(base.r(), top.r()),
        mix(base.g(), top.g()),
        mix(base.b(), top.b()),
    )
}

/// A rectangle of one color that fades into another from the left to the right.
pub fn fade(painter: &Painter, rect: Rect, left: Color32, right: Color32) {
    let mut mesh = Mesh::default();
    for (point, color) in [
        (rect.left_top(), left),
        (rect.right_top(), right),
        (rect.right_bottom(), right),
        (rect.left_bottom(), left),
    ] {
        mesh.colored_vertex(point, color);
    }
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(mesh));
}

/// A small desktop with a bar and a window in the colors of a theme. `theme` gives it its shape.
pub fn desktop(painter: &Painter, rect: Rect, theme: &Theme, colors: Colors, own: Color32) {
    let accent = colors.accent.unwrap_or(own);
    let unit = (rect.width() / 150.0).min(rect.height() / 96.0);
    let radius = |most: f32| {
        let most = match theme.id {
            "river" => 0.0,
            "garden" => most * 1.75,
            _ => most,
        };
        CornerRadius::same((most * unit).round() as u8)
    };
    let at = |x: f32, y: f32, w: f32, h: f32| {
        Rect::from_min_size(rect.min + vec2(x, y) * unit, vec2(w, h) * unit)
    };
    let back = over(colors.back, accent, 0.26);
    painter.rect_filled(rect, CornerRadius::same(8), back);
    let (wide, high) = (rect.width() / unit, rect.height() / unit);
    painter.rect_filled(at(6.0, 6.0, wide - 12.0, 12.0), radius(4.0), colors.bar);
    for n in 0..3 {
        let middle = rect.min + vec2(14.0 + n as f32 * 9.0, 12.0) * unit;
        let color = if n == 0 {
            accent
        } else {
            colors.bar_text.gamma_multiply(0.45)
        };
        painter.circle_filled(middle, 2.5 * unit, color);
    }
    let window = at(16.0, 25.0, wide - 32.0, high - 33.0);
    painter.rect_filled(window, radius(6.0), colors.back);
    if theme.id == "workspace" {
        // the sheen of glass
        let sheen = at(16.0, 25.0, wide - 32.0, 10.0);
        painter.rect_filled(sheen, radius(6.0), colors.text.gamma_multiply(0.06));
    }
    let edge = Stroke::new(1.0, colors.text.gamma_multiply(0.16));
    painter.rect_stroke(window, radius(6.0), edge, StrokeKind::Inside);
    let line = |y: f32, w: f32, strong: f32| {
        let color = colors.text.gamma_multiply(strong);
        painter.rect_filled(at(26.0, y, w, 4.0), radius(2.0), color);
    };
    line(34.0, 52.0, 0.85);
    line(43.0, 82.0, 0.35);
    line(51.0, 66.0, 0.35);
    let bottom = high - 24.0;
    painter.rect_filled(at(wide - 58.0, bottom, 32.0, 10.0), radius(4.0), accent);
    let other = colors.text.gamma_multiply(0.18);
    painter.rect_filled(at(wide - 96.0, bottom, 32.0, 10.0), radius(4.0), other);
}

/// The picture filling `rect`, cut off where it is too wide or too high. `part` is what of `rect` is
/// painted, from 0.0 at the left to 1.0.
pub fn picture(painter: &Painter, rect: Rect, thumb: &Thumb, part: (f32, f32), empty: Color32) {
    let shown = Rect::from_min_max(
        pos2(rect.left() + rect.width() * part.0, rect.top()),
        pos2(rect.left() + rect.width() * part.1, rect.bottom()),
    );
    let corner = |is_end: bool| if is_end { 8 } else { 0 };
    let (left, right) = (corner(part.0 <= 0.0), corner(part.1 >= 1.0));
    let round = CornerRadius {
        nw: left,
        sw: left,
        ne: right,
        se: right,
    };
    let Thumb::Ready(texture) = thumb else {
        painter.rect_filled(shown, round, empty);
        return;
    };
    let size = texture.resolution_vec2();
    let (ours, theirs) = (rect.width() / rect.height(), size.x / size.y);
    let seen = if theirs > ours {
        vec2(ours / theirs, 1.0)
    } else {
        vec2(1.0, theirs / ours)
    };
    let from = (vec2(1.0, 1.0) - seen) / 2.0;
    let uv = Rect::from_min_max(
        pos2(from.x + seen.x * part.0, from.y),
        pos2(from.x + seen.x * part.1, from.y + seen.y),
    );
    let shape = RectShape::filled(shown, round, Color32::WHITE).with_texture(texture.id(), uv);
    painter.add(shape);
}
