//! The colors and the font of the desktop, and the symbols. `workspace-portal` reads the theme and sends the
//! same colors that Workspace gives GTK and Qt apps.

use eframe::egui::{
    self, pos2, Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, FontId,
    FontTweak, Mesh, Painter, Pos2, Rect, Shadow, Shape, Stroke, StrokeKind, TextStyle,
};
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};
use std::f32::consts::{FRAC_PI_2, TAU};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc};

#[derive(Clone, Debug)]
pub struct Look {
    pub dark: bool,
    pub back: Color32,
    /// The title bar, as in the apps that take the colors of the desktop.
    pub header: Color32,
    pub view: Color32,
    pub raised: Color32,
    pub button: Color32,
    pub border: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub accent_text: Color32,
    /// The height of the text, in pixels at a scale of 1.
    pub size: f32,
    pub family: String,
    /// The side of the button that closes a window.
    pub close_left: bool,
}

impl Look {
    pub fn new(sent: &Value) -> Self {
        let dark = sent["dark"].as_bool().unwrap_or(false);
        let color = |name: &str, dark_one: u32, light_one: u32| {
            let sent = sent[name]
                .as_str()
                .and_then(|hex| u32::from_str_radix(hex.strip_prefix('#')?, 16).ok());
            let [_, r, g, b] = sent
                .unwrap_or(if dark { dark_one } else { light_one })
                .to_be_bytes();
            Color32::from_rgb(r, g, b)
        };
        let font = sent["font"].as_str().unwrap_or("");
        let (family, points) = font_name(font);
        let scale = sent["text_scale"].as_f64().unwrap_or(1.0).clamp(0.5, 3.0) as f32;
        Self {
            dark,
            back: color("bg", 0x222226, 0xfafafb),
            header: color("header", 0x2d2d31, 0xf1f1f2),
            view: color("view", 0x1c1c1f, 0xfefefe),
            raised: color("popover", 0x38383c, 0xfefeff),
            button: color("button", 0x434347, 0xe4e4e5),
            border: color("border", 0x4e4e51, 0xd3d3d4),
            text: color("fg", 0xffffff, 0x202024),
            muted: color("muted", 0x9b9b9d, 0x6b6b6f),
            accent: color("accent", 0x3584e4, 0x3584e4),
            on_accent: color("accentFg", 0xffffff, 0xffffff),
            accent_text: color("accentText", 0x78aeed, 0x1a5fb4),
            size: (points.clamp(6.0, 30.0) * 96.0 / 72.0 * scale).round(),
            family,
            close_left: sent["close_left"].as_bool().unwrap_or(false),
        }
    }

    /// The text color, or a part of it, over whatever is below.
    pub fn tint(&self, share: f32) -> Color32 {
        self.text.gamma_multiply(share)
    }

    pub fn apply(&self, ctx: &Context) {
        ctx.set_theme(if self.dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
        ctx.all_styles_mut(|style| {
            let font = |size: f32| FontId::new(size, FontFamily::Proportional);
            for (kind, size) in [
                (TextStyle::Body, self.size),
                (TextStyle::Button, self.size),
                (TextStyle::Monospace, self.size),
                (TextStyle::Heading, self.size),
                (TextStyle::Small, (self.size * 0.87).round()),
            ] {
                style.text_styles.insert(kind, font(size));
            }
            style.spacing.button_padding = egui::vec2(12.0, 6.0);
            style.spacing.item_spacing = egui::vec2(8.0, 6.0);
            style.spacing.interact_size.y = 32.0;
            style.spacing.combo_height = 320.0;
            style.spacing.window_margin = egui::Margin::same(18);
            style.spacing.icon_width = 18.0;
            style.spacing.icon_width_inner = 11.0;
            style.spacing.icon_spacing = 8.0;
            style.interaction.selectable_labels = false;
            style.animation_time = 0.0;
            let v = &mut style.visuals;
            v.dark_mode = self.dark;
            v.override_text_color = None;
            v.weak_text_color = Some(self.muted);
            v.window_fill = self.raised;
            v.panel_fill = self.back;
            v.window_stroke = Stroke::new(1.0, self.border);
            v.window_corner_radius = CornerRadius::same(12);
            v.menu_corner_radius = CornerRadius::same(10);
            v.window_shadow = Shadow {
                offset: [0, 6],
                blur: 24,
                spread: 0,
                color: Color32::from_black_alpha(70),
            };
            v.popup_shadow = Shadow {
                offset: [0, 3],
                blur: 12,
                spread: 0,
                color: Color32::from_black_alpha(60),
            };
            v.extreme_bg_color = self.view;
            v.text_edit_bg_color = Some(self.view);
            v.selection.bg_fill = self.accent;
            v.selection.stroke = Stroke::new(1.0, self.on_accent);
            // The text cursor stands still, so that an open window takes no processor time.
            v.text_cursor.blink = false;
            v.text_cursor.stroke = Stroke::new(1.5, self.text);
            // The states differ in color alone.
            let states = &mut v.widgets;
            for (state, fill) in [
                (&mut states.noninteractive, self.back),
                (&mut states.inactive, self.button),
                (&mut states.hovered, self.button.blend(self.tint(0.08))),
                (&mut states.active, self.button.blend(self.tint(0.16))),
                (&mut states.open, self.button.blend(self.tint(0.08))),
            ] {
                state.bg_fill = fill;
                state.weak_bg_fill = fill;
                state.bg_stroke = Stroke::NONE;
                state.fg_stroke = Stroke::new(1.0, self.text);
                state.corner_radius = CornerRadius::same(8);
                state.expansion = 0.0;
            }
            states.noninteractive.bg_stroke = Stroke::new(1.0, self.border);
        });
    }
}

/// "Adwaita Sans Bold 11" is a family, perhaps styles, and a size in points.
fn font_name(text: &str) -> (String, f32) {
    let mut words: Vec<&str> = text.split_whitespace().collect();
    let size = words.last().and_then(|word| word.parse::<f32>().ok());
    if size.is_some() {
        words.pop();
    }
    const STYLES: &str =
        " Regular Bold Light Medium Italic Oblique Semi-Bold SemiBold Book Thin Black ";
    while words.len() > 1 && STYLES.contains(&format!(" {} ", words[words.len() - 1])) {
        words.pop();
    }
    (
        words.join(" ").trim_end_matches(',').to_owned(),
        size.unwrap_or(11.0),
    )
}

/// The fonts in use. egui wants all of them at once when one is added.
pub struct Fonts {
    all: FontDefinitions,
    /// Letters that no font so far has, and which were looked for.
    missed: HashSet<char>,
    /// How many were looked for, and whether one is being looked for now.
    asked: usize,
    busy: bool,
    tx: mpsc::Sender<Option<Font>>,
    rx: mpsc::Receiver<Option<Font>>,
}

pub struct Font {
    file: String,
    data: FontData,
}

/// Most fonts for letters that the one of the desktop does not have.
const OTHERS: usize = 12;
/// Most letters to look for. Each takes a run of fontconfig.
const LETTERS: usize = 40;

impl Fonts {
    /// `first` comes from [`find`]. Without any font there is nothing to show.
    pub fn new(ctx: &Context, first: Font) -> Self {
        let (tx, rx) = mpsc::channel();
        let all = FontDefinitions {
            font_data: Default::default(),
            families: Default::default(),
        };
        let mut fonts = Self {
            all,
            missed: HashSet::new(),
            asked: 0,
            busy: false,
            tx,
            rx,
        };
        fonts.add(first);
        ctx.set_fonts(fonts.all.clone());
        fonts
    }

    fn add(&mut self, font: Font) -> bool {
        if self.all.font_data.len() > OTHERS || self.all.font_data.contains_key(&font.file) {
            return false;
        }
        for family in [FontFamily::Proportional, FontFamily::Monospace] {
            self.all
                .families
                .entry(family)
                .or_default()
                .push(font.file.clone());
        }
        self.all.font_data.insert(font.file, Arc::new(font.data));
        true
    }

    /// Look for a font for those of `letters` that none has yet, one after the other, because
    /// the font for one often has the rest too. Only those that wait stay in `letters`.
    pub fn need(&mut self, ctx: &Context, letters: &mut BTreeSet<char>) {
        if self.busy || letters.is_empty() {
            return;
        }
        if self.asked == LETTERS || self.all.font_data.len() > OTHERS {
            letters.clear();
            return;
        }
        let id = TextStyle::Body.resolve(&ctx.global_style());
        ctx.fonts_mut(|fonts| {
            letters.retain(|c| !self.missed.contains(c) && !fonts.has_glyph(&id, *c));
        });
        if let Some(letter) = letters.pop_first() {
            self.missed.insert(letter);
            self.asked += 1;
            self.busy = true;
            let (tx, ctx) = (self.tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                let _ = tx.send(find(&format!(
                    ":charset={:x}:outline=true:color=false",
                    letter as u32
                )));
                ctx.request_repaint();
            });
        }
    }

    /// Take the font that was looked for. True if the next letter can be looked at.
    pub fn ready(&mut self, ctx: &Context) -> bool {
        let Ok(font) = self.rx.try_recv() else {
            return false;
        };
        self.busy = false;
        if font.is_some_and(|font| self.add(font)) {
            ctx.set_fonts(self.all.clone());
        }
        true
    }
}

/// The font of a family. fontconfig gives a sign such as `-` a meaning.
pub fn family(name: &str) -> Option<Font> {
    let name: String = name
        .chars()
        .flat_map(|c| r"\-:,=".contains(c).then_some('\\').into_iter().chain([c]))
        .collect();
    find(if name.is_empty() { "sans" } else { &name })
}

/// The font file that fontconfig has for this pattern.
fn find(pattern: &str) -> Option<Font> {
    let mut ask = Command::new("fc-match");
    ask.args(["-f", "%{file}\t%{index}", "--", pattern])
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    let answer = String::from_utf8(ask.output().ok()?.stdout).ok()?;
    let (file, index) = answer.split_once('\t')?;
    // The upper half of the number is a named style of a variable font.
    font(file, index.trim().parse::<u32>().unwrap_or(0) & 0xffff)
}

/// Some font, if fontconfig does not answer. That with the shortest name of the plain ones,
/// because those for a single script have it in their name.
pub fn any() -> Option<Font> {
    let mut folders = vec![PathBuf::from("/usr/share/fonts")];
    let mut found = Vec::new();
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                folders.push(path);
            } else {
                let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                found.push((!name.contains("sans"), name.len(), path));
            }
        }
    }
    found.sort();
    let mut fonts = found.iter();
    fonts.find_map(|(.., path)| font(&path.to_string_lossy(), 0))
}

fn font(file: &str, index: u32) -> Option<Font> {
    let end = file.rsplit_once('.')?.1.to_ascii_lowercase();
    if !matches!(end.as_str(), "ttf" | "otf" | "ttc" | "otc") {
        return None;
    }
    let open = std::fs::File::open(file).ok()?;
    // SAFETY: a font of the system. Packages put a new file in the place of an old one and never
    // write into it.
    let map = unsafe { memmap2::Mmap::map(&open) }.ok()?;
    // egui panics at a font that it can't read.
    if !matches!(map.get(..4)?, [0, 1, 0, 0] | b"OTTO" | b"true" | b"ttcf") {
        return None;
    }
    // The window needs it until the end.
    let bytes: &'static [u8] = Box::leak(Box::new(map));
    let mut data = FontData::from_static(bytes);
    data.index = index;
    data.tweak = FontTweak::default();
    Some(Font {
        file: format!("{file}#{index}"),
        data,
    })
}

// ---- the symbols, drawn with lines on a grid of 16 by 16. They need no icon theme and no file

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Star,
    StarFull,
    Clock,
    Home,
    Desktop,
    Document,
    Download,
    Music,
    Picture,
    Video,
    Folder,
    Drive,
    Archive,
    Code,
    Page,
    Up,
    Back,
    Search,
    List,
    Grid,
    NewFolder,
    Cross,
}

pub fn draw(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let unit = rect.width() / 16.0;
    let at = |x: f32, y: f32| rect.min + unit * pos2(x, y).to_vec2();
    let stroke = Stroke::new((1.35 * unit).max(1.0), color);
    let line = |points: &[(f32, f32)]| {
        let points = points.iter().map(|(x, y)| at(*x, *y)).collect();
        painter.add(Shape::line(points, stroke));
    };
    let closed = |points: &[(f32, f32)]| {
        let points = points.iter().map(|(x, y)| at(*x, *y)).collect();
        painter.add(Shape::closed_line(points, stroke));
    };
    let frame = |x: f32, y: f32, x2: f32, y2: f32, round: f32| {
        let rect = Rect::from_min_max(at(x, y), at(x2, y2));
        painter.rect_stroke(
            rect,
            CornerRadius::same((round * unit) as u8),
            stroke,
            StrokeKind::Middle,
        );
    };
    let dot = |x: f32, y: f32, r: f32| {
        painter.circle_filled(at(x, y), r * unit, color);
    };
    match icon {
        Icon::Star => closed(&star(7.0)),
        Icon::StarFull => fill_star(
            painter,
            at(8.0, 8.4),
            &star(7.4).map(|(x, y)| at(x, y)),
            color,
        ),
        Icon::Clock => {
            painter.circle_stroke(at(8.0, 8.0), 6.2 * unit, stroke);
            line(&[(8.0, 4.4), (8.0, 8.2), (10.6, 9.8)]);
        }
        Icon::Home => {
            line(&[(1.8, 8.2), (8.0, 2.4), (14.2, 8.2)]);
            line(&[(3.6, 7.0), (3.6, 13.6), (12.4, 13.6), (12.4, 7.0)]);
            line(&[(8.0, 13.6), (8.0, 9.8)]);
        }
        Icon::Desktop => {
            frame(1.8, 2.8, 14.2, 11.2, 1.5);
            line(&[(5.4, 13.8), (10.6, 13.8)]);
            line(&[(8.0, 11.2), (8.0, 13.8)]);
        }
        Icon::Page | Icon::Document | Icon::Code => {
            closed(&[
                (3.4, 1.8),
                (9.4, 1.8),
                (12.8, 5.2),
                (12.8, 14.2),
                (3.4, 14.2),
            ]);
            line(&[(9.2, 2.0), (9.2, 5.4), (12.6, 5.4)]);
            match icon {
                Icon::Document => {
                    line(&[(5.8, 8.4), (10.4, 8.4)]);
                    line(&[(5.8, 11.0), (10.4, 11.0)]);
                }
                Icon::Code => {
                    line(&[(6.9, 8.0), (5.4, 9.8), (6.9, 11.6)]);
                    line(&[(9.3, 8.0), (10.8, 9.8), (9.3, 11.6)]);
                }
                _ => {}
            }
        }
        Icon::Download => {
            line(&[(8.0, 2.0), (8.0, 10.0)]);
            line(&[(4.6, 7.0), (8.0, 10.4), (11.4, 7.0)]);
            line(&[(2.6, 11.0), (2.6, 13.8), (13.4, 13.8), (13.4, 11.0)]);
        }
        Icon::Music => {
            line(&[(5.8, 12.2), (5.8, 3.4), (12.8, 2.2), (12.8, 10.8)]);
            dot(4.2, 12.4, 1.9);
            dot(11.2, 11.0, 1.9);
        }
        Icon::Picture => {
            frame(1.8, 2.8, 14.2, 13.2, 1.5);
            line(&[
                (2.4, 11.6),
                (6.2, 7.6),
                (9.0, 10.6),
                (10.8, 8.9),
                (13.8, 11.6),
            ]);
            dot(10.6, 5.8, 1.1);
        }
        Icon::Video => {
            frame(1.8, 2.8, 14.2, 13.2, 1.5);
            let points = vec![at(6.6, 5.4), at(10.8, 8.0), at(6.6, 10.6)];
            painter.add(Shape::convex_polygon(points, color, Stroke::NONE));
        }
        Icon::Folder | Icon::NewFolder => {
            closed(&[
                (1.8, 3.2),
                (6.2, 3.2),
                (7.8, 5.0),
                (14.2, 5.0),
                (14.2, 13.0),
                (1.8, 13.0),
            ]);
            if icon == Icon::NewFolder {
                line(&[(8.0, 6.9), (8.0, 11.1)]);
                line(&[(5.9, 9.0), (10.1, 9.0)]);
            }
        }
        Icon::Drive => {
            frame(1.8, 4.4, 14.2, 11.6, 1.5);
            dot(11.6, 8.0, 0.9);
            line(&[(4.2, 8.0), (8.4, 8.0)]);
        }
        Icon::Archive => {
            frame(2.4, 2.6, 13.6, 13.4, 1.5);
            for y in [3.6, 6.0, 8.4] {
                line(&[(8.0, y), (8.0, y + 1.2)]);
            }
            dot(8.0, 11.0, 1.1);
        }
        Icon::Up => line(&[(3.6, 10.0), (8.0, 5.6), (12.4, 10.0)]),
        Icon::Back => line(&[(9.8, 3.6), (5.4, 8.0), (9.8, 12.4)]),
        Icon::Search => {
            painter.circle_stroke(at(7.0, 7.0), 4.4 * unit, stroke);
            line(&[(10.3, 10.3), (13.8, 13.8)]);
        }
        Icon::List => {
            for y in [4.0, 8.0, 12.0] {
                dot(3.0, y, 0.9);
                line(&[(5.8, y), (13.8, y)]);
            }
        }
        Icon::Grid => {
            for (x, y) in [(2.4, 2.4), (9.0, 2.4), (2.4, 9.0), (9.0, 9.0)] {
                frame(x, y, x + 4.6, y + 4.6, 1.0);
            }
        }
        Icon::Cross => {
            line(&[(4.0, 4.0), (12.0, 12.0)]);
            line(&[(12.0, 4.0), (4.0, 12.0)]);
        }
    }
}

fn star(radius: f32) -> [(f32, f32); 10] {
    std::array::from_fn(|n| {
        let angle = TAU * n as f32 / 10.0 - FRAC_PI_2;
        let r = if n % 2 == 0 { radius } else { radius * 0.45 };
        (8.0 + r * angle.cos(), 8.4 + r * angle.sin())
    })
}

/// A star is not convex, so it is filled from its middle.
fn fill_star(painter: &Painter, middle: Pos2, points: &[Pos2], color: Color32) {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(middle, color);
    for point in points {
        mesh.colored_vertex(*point, color);
    }
    let count = points.len() as u32;
    for n in 0..count {
        mesh.add_triangle(0, n + 1, (n + 1) % count + 1);
    }
    painter.add(mesh);
    painter.add(Shape::closed_line(points.to_vec(), Stroke::new(1.0, color)));
}

/// The large folder of the view with icons.
pub fn folder(painter: &Painter, rect: Rect, color: Color32) {
    let (w, h) = (rect.width(), rect.height());
    let round = CornerRadius::same((h * 0.09) as u8);
    let back = color.lerp_to_gamma(Color32::BLACK, 0.22);
    let tab = Rect::from_min_size(rect.min, eframe::egui::vec2(w * 0.44, h * 0.4));
    painter.rect_filled(tab, round, back);
    painter.rect_filled(rect.with_min_y(rect.top() + h * 0.12), round, back);
    painter.rect_filled(rect.with_min_y(rect.top() + h * 0.26), round, color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_font_of_the_desktop_has_a_name_and_a_size() {
        assert_eq!(font_name("Adwaita Sans 11"), ("Adwaita Sans".into(), 11.0));
        assert_eq!(
            font_name("Inter, Semi-Bold Italic 10.5"),
            ("Inter".into(), 10.5)
        );
        assert_eq!(font_name("Bold"), ("Bold".into(), 11.0));
        assert_eq!(font_name(""), (String::new(), 11.0));
    }

    #[test]
    fn colors_come_from_the_portal_or_are_the_usual_ones() {
        let look = Look::new(
            &json!({"dark": true, "bg": "#102030", "fg": "red", "font": "X 12", "text_scale": 99}),
        );
        assert_eq!(
            (look.back, look.text),
            (Color32::from_rgb(16, 32, 48), Color32::WHITE)
        );
        // Without a color for the title bar it gets the usual one.
        assert_eq!(look.header, Color32::from_rgb(0x2d, 0x2d, 0x31));
        assert_eq!(look.size, 48.0);
        assert!(!Look::new(&Value::Null).dark);
    }
}
