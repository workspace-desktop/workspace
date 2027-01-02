//! The six pages. Each asks one thing and shows it.

use std::path::Path;

use serde_json::Value;
use workspace_kit::egui::{
    self, Align, Color32, CornerRadius, FontId, Id, Key, Layout, Painter, Rect, Response, RichText,
    Role, Sense, Ui, Vec2, ViewportCommand, WidgetInfo, vec2,
};
use workspace_kit::parts::{self, Button, Check, OneOf};
use workspace_kit::tip::Tip;
use workspace_kit::{egui_phosphor, icon, style};
use workspace_setup::answers;

use super::draw::{self, Shot, Tile};
use super::{COLORS, DONE, EXTRAS, LAYOUT, Mode, WALLPAPER, WELCOME, Wizard};

const GAP: f32 = 12.0;
/// The layout the desktop starts with. Somebody new keeps it instead of picking it.
const NORMAL: &str = "workspace-2";
const STAR: &str = "https://github.com/workspace-desktop/workspace";
const KEYS: f32 = 170.0;

/// `height` is what fits on the screen without scrolling.
pub fn show(w: &mut Wizard, ui: &mut Ui, page: usize, height: f32) {
    ui.spacing_mut().item_spacing = vec2(GAP, 8.0);
    match page {
        WELCOME => welcome(w, ui, height),
        LAYOUT => layout(w, ui),
        COLORS => colors(w, ui),
        WALLPAPER => wallpaper(w, ui),
        EXTRAS => extras(w, ui),
        DONE => done(w, ui),
        _ => {}
    }
}

/// The question of a page, and at most one line below it.
fn title(ui: &mut Ui, words: &str, about: &str) {
    let text = RichText::new(words).font(FontId::proportional(24.0));
    let item = ui.add(egui::Label::new(text).selectable(false));
    item.widget_info(|| WidgetInfo::labeled(Role::Heading, true, words));
    if !about.is_empty() {
        dim(ui, about);
    }
    ui.add_space(8.0);
}

fn dim(ui: &mut Ui, words: &str) {
    let color = style::dim(ui.visuals());
    let text = RichText::new(words).color(color);
    ui.add(egui::Label::new(text).wrap().selectable(false));
}

/// Whether a tile that was chosen already got Enter, which goes on.
fn entered(ui: &Ui, item: &Response) -> bool {
    item.clicked() && ui.input(|i| i.key_pressed(Key::Enter))
}

fn welcome(w: &mut Wizard, ui: &mut Ui, height: f32) {
    const WORDS: f32 = 92.0;
    let aspect = w.picture_for(w.is_dark).map_or(16.0 / 9.0, |p| {
        p.resolution_vec2().x / p.resolution_vec2().y
    });
    let most = ui.available_width().min(640.0);
    let high = (height - WORDS).min(most / aspect).max(100.0);
    let size = vec2(high * aspect, high);
    ui.vertical_centered(|ui| {
        ui.add_space(((height - WORDS - high) / 2.0).max(0.0));
        let (rect, item) = ui.allocate_exact_size(size, Sense::hover());
        item.widget_info(|| WidgetInfo::labeled(Role::Image, true, "Your desktop"));
        let shot = Shot {
            cfg: &w.cfg,
            picture: w.picture_for(w.is_dark),
            dark: w.is_dark,
            accent: w.accent(),
        };
        draw::desktop(ui.painter(), rect, style::round(ui.ctx(), 12.0), &shot);
        ui.add_space(12.0);
        let words = "Welcome to Workspace";
        let text = RichText::new(words).font(FontId::proportional(28.0));
        let item = ui.add(egui::Label::new(text).selectable(false));
        item.widget_info(|| WidgetInfo::labeled(Role::Heading, true, words));
        dim(ui, "A few choices. You can change all of them later.");
    });
}

/// How many tiles fit in a row, and how large the picture of each is.
fn grid(ui: &Ui, least: f32, most: usize, aspect: f32) -> (usize, Vec2) {
    // Room for the scroll bar, which is over the content otherwise.
    let width = ui.available_width() - 6.0;
    let columns = (((width + GAP) / (least + GAP)) as usize).clamp(2, most);
    let tile = (width - GAP * (columns - 1) as f32) / columns as f32;
    let picture = (tile - 8.0).floor();
    (columns, vec2(picture, (picture / aspect).round()))
}

struct Offer<'a> {
    id: Option<&'a str>,
    name: &'a str,
    note: &'a str,
    about: &'a str,
    cfg: &'a Value,
}

/// The layouts to choose from, with "keep what is there" first.
fn offers(w: &Wizard) -> Vec<Offer<'_>> {
    const EMPTY: &Value = &Value::Null;
    let normal = w.presets.iter().find(|p| p.id == NORMAL);
    let recommended = |yes: bool| if yes { "Recommended" } else { "" };
    let keep = match w.fresh {
        true => Offer {
            id: None,
            name: "Workspace",
            note: recommended(normal.is_some_and(|p| p.recommended)),
            about: normal.map_or("", |p| &p.description),
            cfg: w
                .baseline
                .as_ref()
                .or(normal.map(|p| &p.config))
                .unwrap_or(EMPTY),
        },
        false => Offer {
            id: None,
            name: "What you have now",
            note: "",
            about: "Keeps your bars and docks as they are.",
            cfg: w.baseline.as_ref().unwrap_or(EMPTY),
        },
    };
    let mut rest: Vec<_> = w
        .presets
        .iter()
        .filter(|p| !w.fresh || p.id != NORMAL)
        .collect();
    rest.sort_by_key(|p| p.id != NORMAL);
    let rest = rest.into_iter().map(|p| Offer {
        id: Some(&p.id),
        name: &p.name,
        note: recommended(p.recommended),
        about: &p.description,
        cfg: &p.config,
    });
    std::iter::once(keep).chain(rest).collect()
}

fn layout(w: &mut Wizard, ui: &mut Ui) {
    let offers = offers(w);
    let chosen = w.answers.choice.preset.as_deref();
    let mut now = offers.iter().position(|o| o.id == chosen).unwrap_or(0);
    let about = offers.get(now).map_or("", |o| o.about);
    title(ui, "Choose a layout", "");
    // Room for two lines, so that the tiles stay where they are.
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
    let place = egui::UiBuilder::new().max_rect(rect);
    ui.scope_builder(place, |ui| dim(ui, about));

    let (columns, size) = grid(ui, 170.0, 4, 16.0 / 9.0);
    let group = Id::unique("layouts");
    let mut picked = draw::arrows(ui, group, offers.len(), columns);
    now = picked.unwrap_or(now);
    let mut on = false;
    let (dark, accent) = (w.is_dark, w.accent());
    for row in 0..offers.len().div_ceil(columns) {
        ui.horizontal(|ui| {
            for n in (row * columns..offers.len()).take(columns) {
                let offer = &offers[n];
                let tile = Tile {
                    id: group.with(n),
                    name: offer.name,
                    note: offer.note,
                    on: n == now,
                    tab_stop: n == now,
                    missing: None,
                };
                let item = tile.show(ui, size, true, |painter, rect, round| {
                    let shot = Shot {
                        cfg: offer.cfg,
                        picture: None,
                        dark,
                        accent,
                    };
                    draw::desktop(painter, rect, round, &shot);
                });
                if n == now && entered(ui, &item) && picked.is_none() {
                    on = true;
                } else if item.clicked() {
                    picked = Some(n);
                }
                item.tip(offer.about);
            }
        });
    }
    let picked = picked.map(|n| offers[n].id.map(str::to_owned));
    if let Some(id) = picked
        && id != w.answers.choice.preset
    {
        w.answers.choice.preset = id;
        w.answered(ui.ctx());
    }
    if on {
        w.next(ui.ctx());
    }
}

fn colors(w: &mut Wizard, ui: &mut Ui) {
    title(ui, "Pick your colors", "Apps that support it follow along.");
    let (_, fitting) = grid(ui, 240.0, 2, 16.0 / 9.0);
    let width = fitting.x.min(340.0);
    let size = vec2(width, (width * 9.0 / 16.0).round());
    let group = Id::unique("style");
    let missing = (!w.style_writable).then_some("The style is locked on this computer");
    let mut picked = draw::arrows(ui, group, 2, 2).filter(|_| missing.is_none());
    let mut on = false;
    let now = usize::from(w.is_dark);
    ui.horizontal(|ui| {
        for (n, name) in ["Light", "Dark"].into_iter().enumerate() {
            let dark = n == 1;
            let tile = Tile {
                id: group.with(n),
                name,
                note: "",
                on: n == picked.unwrap_or(now),
                tab_stop: n == picked.unwrap_or(now),
                missing,
            };
            let shot = Shot {
                cfg: &w.cfg,
                picture: w.picture_for(dark),
                dark,
                accent: w.accent(),
            };
            let item = tile.show(ui, size, true, |painter, rect, round| {
                draw::desktop(painter, rect, round, &shot);
            });
            if n == now && entered(ui, &item) && picked.is_none() {
                on = true;
            } else if item.clicked() && missing.is_none() {
                picked = Some(n);
            }
            if let Some(missing) = missing {
                item.tip(missing);
            }
        }
    });
    if let Some(n) = picked
        && (n != now || !w.answers.touched.theme)
    {
        w.set_style(ui.ctx(), n == 1);
    }

    ui.add_space(12.0);
    ui.label("Accent color");
    let group = Id::unique("accent");
    let hex = w.accent_hex();
    let mut now = w
        .accents
        .iter()
        .position(|(.., h)| h.eq_ignore_ascii_case(hex));
    let mut picked = draw::arrows(ui, group, w.accents.len(), w.accents.len());
    now = picked.or(now);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        for (n, (name, color, _)) in w.accents.iter().enumerate() {
            let chosen = now == Some(n);
            let tab_stop = n == now.unwrap_or(0);
            let item = draw::swatch(ui, group.with(n), name, *color, chosen, tab_stop);
            if chosen && entered(ui, &item) && picked.is_none() {
                on = true;
            } else if item.clicked() {
                picked = Some(n);
            }
        }
    });
    if let Some(n) = picked
        && let Some((.., hex)) = w.accents.get(n)
    {
        w.answers.choice.accent = Some(hex.clone());
        w.answers.touched.accent = true;
        w.answered(ui.ctx());
    }
    if on {
        w.next(ui.ctx());
    }
}

/// The sun or the moon on a picture that is for one mode only.
fn badge(painter: &Painter, picture: Rect, glyph: &'static str) {
    let rect = Rect::from_center_size(picture.left_bottom() + vec2(15.0, -15.0), Vec2::splat(22.0));
    painter.rect_filled(rect, CornerRadius::same(11), Color32::from_black_alpha(190));
    icon::Icon(glyph).paint(painter, rect, 14.0, Color32::WHITE);
}

fn wallpaper(w: &mut Wizard, ui: &mut Ui) {
    title(ui, "Pick a wallpaper", "");
    ui.horizontal_wrapped(|ui| {
        let modes = [
            (Mode::Both, "Light and dark"),
            (Mode::Light, "Light only"),
            (Mode::Dark, "Dark only"),
        ];
        let _ = OneOf::new("Use the picture for", &mut w.mode, modes).tabs(ui);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let open = w.chosen_file.is_some() || w.trying.is_some();
            let choose = Button::new("Choose a picture…").icon(icon::OPEN).busy(open);
            if choose.show(ui) {
                w.choose_file(ui.ctx());
            }
        });
    });
    ui.add_space(4.0);

    let aspect = w
        .offered
        .iter()
        .find_map(|p| w.textures.get(p)?.as_ref())
        .map_or(16.0 / 9.0, |t| {
            t.resolution_vec2().x / t.resolution_vec2().y
        });
    let (columns, size) = grid(ui, 160.0, 4, aspect);
    let (light, dark) = (w.shown.light.as_deref(), w.shown.dark.as_deref());
    let is_on = |path: &str| {
        !w.shows_plain
            && match w.mode {
                Mode::Both => light == Some(path) || dark == Some(path),
                Mode::Light => light == Some(path),
                Mode::Dark => dark == Some(path),
            }
    };
    let now = match w.shows_plain {
        true => Some(0),
        false => w.offered.iter().position(|p| is_on(p)).map(|n| n + 1),
    };
    let count = w.offered.len() + 1;
    let group = Id::unique("wallpapers");
    // Moving goes over the pictures, choosing is Enter or the space bar. Every picture
    // that the arrows pass would otherwise be put on the desktop.
    let moved = draw::arrows(ui, group, count, columns);
    let stop = moved
        .or_else(|| (0..count).find(|n| ui.memory(|m| m.has_focus(group.with(*n)))))
        .or(now)
        .unwrap_or(0);
    let mut picked: Option<usize> = None;
    let mut on = false;
    let (is_dark, accent) = (w.is_dark, w.accent());
    for row in 0..count.div_ceil(columns) {
        ui.horizontal(|ui| {
            for n in (row * columns..count).take(columns) {
                let path = n.checked_sub(1).map(|i| w.offered[i].as_str());
                let name = match path {
                    None => "No picture",
                    Some(path) => w.labels.get(path).map_or_else(
                        || {
                            let file = Path::new(path).file_stem().and_then(|f| f.to_str());
                            file.unwrap_or(path)
                        },
                        String::as_str,
                    ),
                };
                let chosen = path.map_or(w.shows_plain, is_on);
                let tile = Tile {
                    id: group.with(n),
                    name,
                    note: "",
                    on: chosen,
                    tab_stop: n == stop,
                    missing: (path.is_none() && w.mode != Mode::Both)
                        .then_some("Only for light and dark together"),
                };
                let can = tile.missing.is_none();
                let item = tile.show(ui, size, false, |painter, rect, round| match path {
                    None => draw::plain(painter, rect, round, is_dark, accent),
                    Some(path) => {
                        match w.textures.get(path).and_then(Option::as_ref) {
                            Some(picture) => draw::cover(painter, rect, round, picture),
                            None => draw::plain(painter, rect, round, is_dark, Color32::GRAY),
                        }
                        // Which of the two it is, when light and dark differ.
                        if w.mode == Mode::Both && light != dark && chosen {
                            let sun = light == Some(path);
                            let glyph = match sun {
                                true => egui_phosphor::regular::SUN,
                                false => egui_phosphor::regular::MOON,
                            };
                            badge(painter, rect, glyph);
                        }
                    }
                });
                if chosen && entered(ui, &item) {
                    on = true;
                } else if item.clicked() && can {
                    picked = Some(n);
                }
                if path.is_none() && w.mode != Mode::Both {
                    item.tip("Only for light and dark together");
                } else {
                    item.tip(name);
                }
            }
        });
    }
    if w.looked && w.offered.is_empty() {
        dim(ui, "Pictures in Pictures/Wallpapers show up here.");
    }
    if let Some(n) = picked {
        let path = n.checked_sub(1).and_then(|i| w.offered.get(i).cloned());
        w.pick(ui.ctx(), path);
    }
    if on {
        w.next(ui.ctx());
    }
}

/// A switch with one line about it. Returns whether the person changed it.
fn option(ui: &mut Ui, name: &str, about: &str, on: &mut bool, labs: bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        changed = Check::new(name, on).switch(ui);
        if labs {
            parts::badge(ui, style::Kind::Plain, "Labs");
        }
    });
    indented(ui, about);
    changed
}

/// A line below the name beside a switch.
fn indented(ui: &mut Ui, words: &str) {
    ui.horizontal(|ui| {
        ui.add_space(37.0);
        dim(ui, words);
    });
}

fn extras(w: &mut Wizard, ui: &mut Ui) {
    title(ui, "Anything extra?", "All of this is in Settings too.");
    let is_on = |cfg: &Value, at: &str| cfg.pointer(at) == Some(&Value::Bool(true));
    let mut magic = is_on(&w.cfg, "/agent/magicCursor/enabled");
    let mut scratch = w.answers.choice.scratch;
    let mut agents = is_on(&w.cfg, "/agentWorkspaces/enabled");
    let mut pad = is_on(&w.cfg, "/gamepad/enabled");
    let mut runners = answers::runners_on(&w.cfg);
    let mut main_only = is_on(&w.cfg, "/layout/workspacesOnlyOnPrimary");
    let mut changed = false;
    parts::card(ui, |ui| {
        if option(
            ui,
            "Magic Cursor",
            "Shake the pointer to select something and ask an AI about it.",
            &mut magic,
            false,
        ) {
            w.answers.choice.magic_cursor = magic;
            w.answers.touched.magic_cursor = true;
            changed = true;
        }
        parts::line(ui);
        let about = "A drive or folder for temporary files that cleans itself up.";
        if w.scratch_ready {
            ui.label("Scratch space is already set up");
            dim(ui, about);
        } else if option(ui, "Scratch space", about, &mut scratch, false) {
            // Not a setting: the last page offers the page that makes one.
            w.answers.choice.scratch = scratch;
        }
        parts::line(ui);
        let about = "AI agents open and test apps on a hidden screen.";
        if option(ui, "AI workspaces", about, &mut agents, true) {
            w.answers.choice.agent_workspaces = agents;
            w.answers.touched.agent_workspaces = true;
            changed = true;
        }
        parts::line(ui);
        let about = "Use the desktop from the sofa, made for the Steam Controller.";
        if option(ui, "Game controller", about, &mut pad, false) {
            w.answers.choice.gamepad = pad;
            w.answers.touched.gamepad = true;
            changed = true;
        }
        if w.has_runners {
            parts::line(ui);
            let about = "See and control the runners on this computer in the bar.";
            if option(ui, "GitHub runners", about, &mut runners, false) {
                w.answers.choice.runners = runners;
                w.answers.touched.runners = true;
                changed = true;
            }
        }
        if w.screens > 1 {
            parts::line(ui);
            let name = "Switch workspaces on the main screen only";
            let about = "Your other screens then keep their windows in view.";
            if option(ui, name, about, &mut main_only, false) {
                w.answers.choice.only_primary = main_only;
                w.answers.touched.only_primary = true;
                changed = true;
            }
        }
    });
    if changed {
        w.answered(ui.ctx());
    }
}

/// Key caps, and what they do.
fn keys(ui: &mut Ui, caps: &[&str], how: &str, what: &str) {
    ui.horizontal(|ui| {
        let size = vec2(KEYS.min(ui.available_width() * 0.45), 30.0);
        let left = Layout::left_to_right(Align::Center);
        ui.allocate_ui_with_layout(size, left, |ui| {
            ui.set_min_size(size);
            ui.spacing_mut().item_spacing.x = 6.0;
            for cap in caps {
                draw::key_cap(ui, cap);
            }
            if !how.is_empty() {
                ui.label(how);
            }
        });
        ui.add(egui::Label::new(what).wrap());
    });
}

/// A thing that still needs a step in Settings, with the button that takes it.
fn follow_up(ui: &mut Ui, what: &str, button: &str) -> bool {
    let mut pressed = false;
    ui.horizontal(|ui| {
        ui.label(what);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            pressed = Button::new(button).show(ui);
        });
    });
    pressed
}

fn done(w: &mut Wizard, ui: &mut Ui) {
    title(
        ui,
        "You're all set",
        "Super is the key with the logo, beside Alt.",
    );
    let mode = w
        .cfg
        .pointer("/layout/newWorkspaces")
        .and_then(Value::as_str)
        .unwrap_or("chill");
    let dock = w
        .cfg
        .get("bars")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .any(|bar| {
            let text = |key: &str| bar.get(key).and_then(Value::as_str);
            text("edge") == Some("left")
                && text("reveal") == Some("dodge")
                && bar.get("enabled") != Some(&Value::Bool(false))
        });
    keys(ui, &["Super"], "", "See your windows, and type to search");
    keys(ui, &["Super", "Super"], "", "All apps");
    keys(ui, &["Super"], "+ drag", "Move a window");
    parts::fold(ui, "More keys", "", false, |ui| {
        keys(ui, &["Super"], "+ wheel", "Switch workspace");
        if mode == "chill" || mode == "floating" {
            keys(ui, &["Super"], "+ right drag", "Resize a window");
        }
        if dock {
            keys(
                ui,
                &["Left edge"],
                "",
                "Rest the pointer there for the dock",
            );
        }
        if mode == "chill" {
            dim(
                ui,
                "Windows keep the size you give them. The rest line up around the middle.",
            );
        }
    });

    let agent = w
        .cfg
        .pointer("/agent/default")
        .is_some_and(Value::is_string);
    let touched = w.answers.touched;
    let choice = &w.answers.choice;
    let magic = touched.magic_cursor && choice.magic_cursor && !agent;
    let scratch = choice.scratch;
    let agents = touched.agent_workspaces && choice.agent_workspaces;
    let pad = touched.gamepad && choice.gamepad;
    let mut page = None;
    if magic || scratch || agents || pad {
        ui.add_space(4.0);
        parts::card(ui, |ui| {
            parts::heading(ui, "Finish setting these up");
            if magic && follow_up(ui, "Magic Cursor: choose which AI answers", "Choose AI") {
                page = Some("assistants");
            }
            if scratch && follow_up(ui, "Scratch space: choose where it goes", "Set up") {
                page = Some("scratch");
            }
            if agents && follow_up(ui, "AI workspaces: tell your agents", "Show how") {
                page = Some("agent-workspaces");
            }
            if pad && follow_up(ui, "Game controller: see the buttons", "Show buttons") {
                page = Some("gamepad");
            }
        });
    }
    if let Some(page) = page {
        w.open_settings(Some(page));
    }

    ui.add_space(8.0);
    ui.horizontal_wrapped(|ui| {
        if w.tour && Button::new("Take the tour").about("Still in Labs").show(ui) {
            let script = w.dirs.root.join("workspace-tour/run-tour.sh");
            w.open(&[&script.to_string_lossy()]);
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }
        if Button::new("Open Settings").icon(icon::SETTINGS).show(ui) {
            w.open_settings(None);
        }
        let star = Button::new("Star on GitHub").quiet().about(STAR);
        if star.show(ui) {
            w.open(&["xdg-open", STAR]);
        }
    });
}
