//! The Appearance page: light or dark, the accent color, the wallpaper, the theme, and how windows
//! and the shell look.

mod art;
mod bundled;
mod theme;
mod thumbs;
mod values;

use crate::config::{self, Object};
use crate::mark::Mark;
use crate::shared::{Shared, logged};
use crate::tiles::Tiles;
use crate::wallpaper::{self, Library, Mode, Pair, Scope, Screens};
use crate::{files, old, paths, portal};
use serde_json::Value;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};
use theme::{THEMES, Theme};
use thumbs::{Thumb, Thumbs};
use values::{ButtonSide, set_shell};
use workspace_kit::egui::{self, Color32, Context, Ui, vec2};
use workspace_kit::icon;
use workspace_kit::look::{Look, look, set_look};
use workspace_kit::parts::{self, Button, Check, Dialog, Drops, OneOf, Slider};
use workspace_kit::style;

/// From this width on, there are two columns.
const WIDE: f32 = 760.0;
/// How long a picked theme is tried out.
const TRIAL: Duration = Duration::from_secs(30);

/// A theme that is tried out, and what was there before.
struct Trial {
    name: &'static str,
    css: Option<String>,
    accent: Option<Value>,
    mark: Option<Value>,
    /// The accent color that the theme wrote.
    ours: Option<Value>,
    until: Instant,
}

/// What the file chooser answered.
enum Chosen {
    Image(String),
    Folder(String),
}

#[derive(Default)]
pub struct Appearance {
    thumbs: Option<Thumbs>,
    library: Library,
    scan: Option<Receiver<Library>>,
    chooser: Option<Receiver<Result<Option<Chosen>, String>>>,
    screens: Screens,
    blur_is_active: Option<bool>,
    /// The page was drawn since it was opened.
    is_open: bool,
    /// Which mode, screen and workspace a picked wallpaper is for.
    mode: Option<Mode>,
    scope: Scope,
    trial: Option<Trial>,
    preview: Option<Child>,
    /// The light or dark and accent color that the window has from here.
    looked: Option<(Option<bool>, Color32)>,
    /// The accent colors to pick from, as (name, "#rrggbb").
    palette: Vec<(String, String)>,
    /// Which theme this theme.css is, so that it is not hashed in every frame.
    theme: Option<(Option<String>, &'static str)>,
}

fn color(hex: &str) -> Option<Color32> {
    let digits = hex.strip_prefix('#').filter(|it| it.len() == 6)?;
    let all = u32::from_str_radix(digits, 16).ok()?;
    Some(Color32::from_rgb(
        (all >> 16) as u8,
        (all >> 8) as u8,
        all as u8,
    ))
}

fn apps_follow(doc: &Object) -> bool {
    values::shell_value(doc, "applyAppearanceToApps") != Some(&Value::Bool(false))
}

/// The accent color in config.json.
fn accent_of(doc: &Object) -> String {
    let own = values::shell_value(doc, "accent").and_then(Value::as_str);
    own.filter(|it| color(it).is_some())
        .unwrap_or(values::ACCENT_DEFAULT)
        .to_ascii_lowercase()
}

/// The accent colors to pick from.
fn palette(root: &std::path::Path) -> Vec<(String, String)> {
    let text = files::read(&root.join("config/palette.json"))
        .ok()
        .flatten();
    let doc: Option<Value> = text.and_then(|it| serde_json::from_str(&it).ok());
    let all = doc.as_ref().and_then(|it| it.get("accents")?.as_array());
    (all.into_iter().flatten())
        .filter_map(|it| {
            let name = it.get("name")?.as_str()?;
            let hex = it.get("hex")?.as_str()?.to_ascii_lowercase();
            color(&hex).map(|_| (name.to_owned(), hex))
        })
        .take(24)
        .collect()
}

/// Two columns if there is room, else one below the other.
fn columns(ui: &mut Ui, state: &mut Appearance, sides: [Vec<Section>; 2], page: &mut Page) {
    let [first, second] = sides;
    if ui.available_width() < WIDE {
        for section in first.into_iter().chain(second) {
            parts::line(ui);
            section(state, ui, page);
        }
        return;
    }
    parts::line(ui);
    ui.spacing_mut().item_spacing.x = 40.0;
    ui.columns(2, |sides| {
        for (ui, all) in sides.iter_mut().zip([first, second]) {
            for (n, section) in all.into_iter().enumerate() {
                if n > 0 {
                    parts::line(ui);
                }
                section(state, ui, page);
            }
        }
    });
}

struct Page<'a> {
    shared: &'a mut Shared,
    mark: &'a mut Mark,
}

type Section = fn(&mut Appearance, &mut Ui, &mut Page);

fn switch(ui: &mut Ui, shared: &mut Shared, name: &str, now: bool, change: fn(&mut Object, bool)) {
    let mut on = now;
    if Check::new(name, &mut on).switch(ui) {
        shared.edit(move |doc| {
            change(doc, on);
            true
        });
    }
}

impl Appearance {
    pub fn set_screens(&mut self, screens: Screens) {
        self.screens = screens;
    }

    pub fn set_blur_active(&mut self, is_active: Option<bool>) {
        self.blur_is_active = is_active;
    }

    /// Give this window the light or dark and the accent color that are chosen, also where no
    /// settings portal tells it.
    pub fn follow_look(&mut self, ctx: &Context, shared: &Shared) {
        let doc = shared.doc();
        let accent = match apps_follow(doc) {
            true => color(&accent_of(doc)),
            false => None,
        };
        let accent = accent.unwrap_or(Look::default().accent);
        let now = (shared.desktop.is_dark, accent);
        if self.looked == Some(now) {
            return;
        }
        self.looked = Some(now);
        let mut all = look(ctx);
        all.is_dark = now.0.unwrap_or(all.is_dark);
        all.accent = accent;
        set_look(ctx, all);
    }

    /// Ask for what is not in the files, each time the page is opened.
    fn open(&mut self, ui: &Ui, shared: &mut Shared) {
        self.is_open = true;
        self.palette = palette(&shared.root);
        self.thumbs.get_or_insert_with(|| Thumbs::new(ui.ctx()));
        let (to, from) = channel();
        let ctx = ui.ctx().clone();
        // Without the thread, there are no pictures to pick, which the person can see.
        let _ = std::thread::Builder::new()
            .name("library".into())
            .spawn(move || {
                if to.send(Library::scan()).is_ok() {
                    ctx.request_repaint();
                }
            });
        self.scan = Some(from);
        shared.worker.run(|tools| {
            let core = (
                "org.workspacedesktop.Core",
                "/org/workspacedesktop/Core",
                "org.freedesktop.DBus.Properties",
            );
            let blur: Option<zbus::zvariant::OwnedValue> =
                tools.ask(core, "Get", &("org.workspacedesktop.Core1", "BlurActive"));
            let blur = blur.and_then(|it| bool::try_from(it).ok());
            tools.events.send(crate::worker::Event::Blur(blur));
        });
    }

    /// The person goes away from the page.
    pub fn leave(&mut self, shared: &mut Shared) {
        self.revert(shared);
        self.is_open = false;
    }

    fn take(&mut self, shared: &mut Shared) {
        if let Some(library) = self.scan.as_ref().and_then(|it| it.try_recv().ok()) {
            self.library = library;
            self.scan = None;
        }
        let answer = self.chooser.as_ref().map(|it| it.try_recv());
        match answer {
            Some(Ok(answer)) => {
                self.chooser = None;
                match answer {
                    Ok(Some(chosen)) => self.use_chosen(shared, chosen),
                    Ok(None) => {}
                    Err(why) => shared.fail(why),
                }
            }
            Some(Err(TryRecvError::Disconnected)) => self.chooser = None,
            _ => {}
        }
        if let Some(child) = &mut self.preview
            && !matches!(child.try_wait(), Ok(None))
        {
            self.preview = None;
        }
    }

    pub fn ui(&mut self, ui: &mut Ui, shared: &mut Shared, mark: &mut Mark) {
        if !self.is_open {
            self.open(ui, shared);
        }
        self.take(shared);
        let page = &mut Page { shared, mark };
        ui.spacing_mut().item_spacing.y = 10.0;
        if ui.available_width() < WIDE {
            self.style(ui, page);
            parts::line(ui);
            self.accent(ui, page);
        } else {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 40.0;
                ui.allocate_ui(vec2(340.0, 0.0), |ui| self.style(ui, page));
                ui.vertical(|ui| self.accent(ui, page));
            });
        }
        parts::line(ui);
        self.wallpaper(ui, page);
        parts::line(ui);
        self.themes(ui, page);
        columns(
            ui,
            self,
            [
                vec![Self::translucency, Self::windows, Self::intro],
                vec![Self::buttons, Self::desktop_icons, Self::apps],
            ],
            page,
        );
    }

    // Light or dark.

    fn style(&mut self, ui: &mut Ui, page: &mut Page) {
        let is_dark = page.shared.desktop.is_dark;
        page.mark.around(ui, &["light-or-dark"], |ui| {
            parts::heading(ui, "Style");
            let own = color(&accent_of(page.shared.doc())).unwrap_or(Look::default().accent);
            let tiles = Tiles {
                name: "Light or dark",
                count: 2,
                chosen: is_dark.map(usize::from),
                size: vec2(150.0, 96.0),
                caption: false,
            };
            let workspace = &THEMES[0];
            let picked = ui
                .horizontal(|ui| {
                    ui.add_space(3.0);
                    tiles.show(
                        ui,
                        |n| ["Light", "Dark"][n].to_owned(),
                        |ui, rect, n| {
                            let colors = match n {
                                0 => workspace.colors,
                                _ => workspace.dark.unwrap_or(workspace.colors),
                            };
                            art::desktop(ui.painter(), rect, workspace, colors, own);
                        },
                    )
                })
                .inner;
            let words = match is_dark {
                Some(true) => "Dark",
                Some(false) => "Light",
                None => "Light or dark can't be changed on this computer.",
            };
            ui.label(words);
            if let Some(picked) = picked.filter(|_| is_dark.is_some()) {
                let dark = picked == 1;
                page.shared.desktop.is_dark = Some(dark);
                page.shared.worker.run(move |tools| tools.set_dark(dark));
            }
        });
    }

    // The accent color.

    fn accent(&mut self, ui: &mut Ui, page: &mut Page) {
        page.mark.around(ui, &["accent-color"], |ui| {
            parts::heading(ui, "Accent color");
            let mut all = self.palette.clone();
            let now = accent_of(page.shared.doc());
            if !all.iter().any(|(_, hex)| *hex == now) {
                // A theme or the person brought a color of their own.
                let name = match values::shell(page.shared.doc()) {
                    Some(shell) if theme::accent_is_themes(shell) => "From the theme",
                    _ => "Your color",
                };
                all.push((name.to_owned(), now.clone()));
            }
            // Colors that are written in two ways are one drop.
            let mut drops: Vec<(Color32, &str, &str)> = Vec::new();
            for (name, hex) in &all {
                if let Some(color) = color(hex)
                    && drops.iter().all(|(it, ..)| *it != color)
                {
                    drops.push((color, name, hex));
                }
            }
            let mut picked = color(&now).unwrap_or_default();
            let named = drops.iter().map(|&(color, name, _)| (color, name));
            let is_changed = Drops::new("Accent color", &mut picked, named)
                .bare()
                .show(ui);
            let found = drops.iter().find(|(it, ..)| *it == picked);
            if let Some((_, name, _)) = found {
                ui.label(*name);
            }
            if let Some(hex) = found.map(|(.., hex)| (*hex).to_owned())
                && is_changed
                && hex != now
            {
                page.shared
                    .worker
                    .run(|tools| tools.ask_core("FadeLook", &()));
                page.shared.edit(move |doc| {
                    set_shell(doc, "accent", hex.clone().into());
                    true
                });
            }
        });
    }

    // The wallpaper.

    fn thumb(&mut self, ctx: &Context, path: &str) -> &Thumb {
        let thumbs = self.thumbs.get_or_insert_with(|| Thumbs::new(ctx));
        thumbs.get(ctx, path)
    }

    /// Change `wallpaper` in config.json.
    fn set_wallpaper(
        &mut self,
        shared: &mut Shared,
        change: impl Fn(&mut Object) + Send + 'static,
    ) {
        shared.edit(move |doc| {
            wallpaper::edit(doc, &change);
            true
        });
    }

    fn pick(&mut self, shared: &mut Shared, path: String) {
        let (mode, scope) = (self.mode, self.scope.clone());
        let wp = config::object(shared.doc(), "wallpaper")
            .cloned()
            .unwrap_or_default();
        if scope.screen.is_some() && scope.workspace.is_none() && wallpaper::is_folder(&wp) {
            shared.fail(
                "A folder of pictures is the same on every screen. Pick one picture for all \
                 screens first, or set it for a workspace.",
            );
            return;
        }
        let css = shared.files.theme.as_deref();
        let unpicked = self.library.unpicked(&wp, css).cloned();
        self.set_wallpaper(shared, move |wp| {
            wallpaper::pick(wp, &path, mode, &scope, unpicked.as_ref());
        });
    }

    fn use_chosen(&mut self, shared: &mut Shared, chosen: Chosen) {
        match chosen {
            Chosen::Image(path) => {
                let scope = self.scope.clone();
                if scope == Scope::default() && self.mode.is_none() {
                    self.set_wallpaper(shared, move |wp| wallpaper::choose_image(wp, &path));
                } else {
                    self.pick(shared, path);
                }
            }
            Chosen::Folder(path) => {
                self.set_wallpaper(shared, move |wp| wallpaper::choose_folder(wp, &path));
            }
        }
    }

    fn ask_for(&mut self, ctx: &Context, folder: bool) {
        let (to, from) = channel();
        let ctx = ctx.clone();
        let started = std::thread::Builder::new()
            .name("chooser".into())
            .spawn(move || {
                let title = match folder {
                    true => "Choose wallpaper folder",
                    false => "Choose wallpaper image",
                };
                let answer = portal::choose(title, folder)
                    .map_err(|why| {
                        let words = "The file chooser did not open. Pick a picture from the list, \
                                     or log out and in and try again.";
                        logged(words, why)
                    })
                    .and_then(|path| {
                        match path.and_then(|it| it.into_os_string().into_string().ok()) {
                            None => Ok(None),
                            Some(path) if folder => Ok(Some(Chosen::Folder(path))),
                            // Saving a text file as the wallpaper would leave the desktop blank.
                            Some(path) => match thumbs::small(&path, 64) {
                                Some(_) => Ok(Some(Chosen::Image(path))),
                                None => Err("That file is not a picture.".to_owned()),
                            },
                        }
                    });
                let _ = to.send(answer);
                ctx.request_repaint();
            });
        if started.is_ok() {
            self.chooser = Some(from);
        }
    }

    fn wallpaper(&mut self, ui: &mut Ui, page: &mut Page) {
        let wp = config::object(page.shared.doc(), "wallpaper")
            .cloned()
            .unwrap_or_default();
        let css = page.shared.files.theme.as_deref();
        let unpicked = self.library.unpicked(&wp, css).cloned();
        let now = wallpaper::shown(&wp, &self.scope, unpicked.as_ref());
        let rows = [
            "wallpaper",
            "wallpaper-scaling",
            "scaling",
            "screen",
            "workspace",
            "a-wallpaper-for-each-mode",
        ];
        page.mark.around(ui, &rows, |ui| {
            parts::heading(ui, "Wallpaper");
            if ui.available_width() < WIDE {
                self.preview(ui, page.shared, &now);
                self.wallpaper_controls(ui, page.shared, &wp);
            } else {
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = 24.0;
                    self.preview(ui, page.shared, &now);
                    ui.vertical(|ui| self.wallpaper_controls(ui, page.shared, &wp));
                });
            }
        });
        page.mark.around(ui, &["wallpapers-on-this-system"], |ui| {
            self.gallery(ui, page.shared, &wp, &now);
        });
    }

    /// What is on the screen now: the picture of light mode at the left, that of dark mode at the
    /// right, if they differ.
    fn preview(&mut self, ui: &mut Ui, shared: &Shared, now: &Pair) {
        let wide = ui.available_width().min(340.0);
        let (rect, item) = ui.allocate_exact_size(vec2(wide, wide * 0.6), egui::Sense::hover());
        let name = |path: &Option<String>| match path {
            Some(path) => self.library.label(path),
            None => "No picture".to_owned(),
        };
        let words = match now.light == now.dark {
            true => format!("Wallpaper: {}", name(&now.light)),
            false => format!(
                "Wallpaper: {} in light style, {} in dark style",
                name(&now.light),
                name(&now.dark)
            ),
        };
        item.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, &words));
        if !ui.is_rect_visible(rect) {
            return;
        }
        let accent = color(&accent_of(shared.doc())).unwrap_or(Look::default().accent);
        let plain = art::over(ui.visuals().window_fill, accent, 0.35);
        let halves: &[(&Option<String>, (f32, f32))] = match now.light == now.dark {
            true => &[(&now.light, (0.0, 1.0))],
            false => &[(&now.light, (0.0, 0.5)), (&now.dark, (0.5, 1.0))],
        };
        for (path, part) in halves {
            match path {
                Some(path) => {
                    let thumb = self.thumb(ui.ctx(), path);
                    art::picture(ui.painter(), rect, thumb, *part, plain);
                }
                None => art::fade(
                    ui.painter(),
                    rect,
                    plain,
                    art::over(plain, ui.visuals().window_fill, 0.5),
                ),
            }
        }
        let round = style::round(ui.ctx(), 8.0);
        let rim = style::rim(ui.visuals());
        ui.painter()
            .rect_stroke(rect, round, rim, egui::StrokeKind::Inside);
        item.on_hover_text(words);
    }

    fn wallpaper_controls(&mut self, ui: &mut Ui, shared: &mut Shared, wp: &Object) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let is_asking = self.chooser.is_some();
            let busy = "The file chooser is open";
            if Button::new("Choose image…")
                .icon(icon::Icon(workspace_kit::egui_phosphor::regular::IMAGE))
                .needs(!is_asking, busy)
                .show(ui)
            {
                self.ask_for(ui.ctx(), false);
            }
            if Button::new("Choose folder…")
                .icon(icon::Icon(workspace_kit::egui_phosphor::regular::FOLDER))
                .about("The pictures in it take turns")
                .needs(!is_asking, busy)
                .show(ui)
            {
                self.ask_for(ui.ctx(), true);
            }
        });
        if wp.get("source").and_then(Value::as_str) == Some("folder") {
            ui.label("The pictures of a folder take turns.");
        }
        let mut mode = self.mode;
        let modes = [
            (None, "Light and dark"),
            (Some(Mode::Light), "Light only"),
            (Some(Mode::Dark), "Dark only"),
        ];
        if OneOf::new("A picked picture is for", &mut mode, modes).radios(ui) {
            self.mode = mode;
        }
        const SCALING: [(&str, &str); 5] = [
            ("cover", "Zoom (cover)"),
            ("contain", "Fit (contain)"),
            ("center", "Center"),
            ("stretch", "Stretch"),
            ("tile", "Tile"),
        ];
        let now = wp.get("mode").and_then(Value::as_str);
        let mut scaling = (SCALING.iter().map(|(it, _)| *it))
            .find(|it| Some(*it) == now)
            .unwrap_or("cover");
        if OneOf::new("Scaling", &mut scaling, SCALING).list(ui) {
            self.set_wallpaper(shared, move |wp| {
                wp.insert("mode".into(), scaling.into());
            });
        }
        if self.screens.screens.len() > 1 {
            let mut screen = self.scope.screen.clone();
            let all = std::iter::once((None, "All screens".to_owned())).chain(
                (self.screens.screens.iter())
                    .map(|it| (Some(it.name.clone()), format!("{} ({})", it.label, it.name))),
            );
            if OneOf::new("Screen", &mut screen, all).list(ui) {
                self.scope.screen = screen;
            }
        }
        if self.screens.workspaces > 1 {
            let mut workspace = self.scope.workspace;
            let all = std::iter::once((None, "All workspaces".to_owned())).chain(
                (0..self.screens.workspaces).map(|n| (Some(n), format!("Workspace {}", n + 1))),
            );
            if OneOf::new("Workspace", &mut workspace, all).list(ui) {
                self.scope.workspace = workspace;
            }
        }
        for (scope, path) in wallpaper::overrides(wp) {
            let screen = scope.screen.as_ref().map(|name| {
                let found = self.screens.screens.iter().find(|it| it.name == *name);
                found.map_or(name.clone(), |it| it.label.clone())
            });
            let place = match (scope.workspace, screen) {
                (Some(n), Some(screen)) => format!("Workspace {}, {screen}", n + 1),
                (Some(n), None) => format!("Workspace {}", n + 1),
                (None, screen) => screen.unwrap_or_default(),
            };
            ui.horizontal(|ui| {
                ui.label(format!("{place}: {}", self.library.label(&path)));
                let name = format!("Clear the wallpaper of {place}");
                if Button::only_icon(icon::CLOSE, name).quiet().show(ui) {
                    let scope = scope.clone();
                    self.set_wallpaper(shared, move |wp| wallpaper::clear(wp, &scope));
                }
            });
        }
    }

    /// The pictures of the computer, with "no picture" first.
    fn gallery(&mut self, ui: &mut Ui, shared: &mut Shared, wp: &Object, now: &Pair) {
        let pictures = self.library.pictures.clone();
        let current = match self.mode {
            Some(Mode::Dark) => &now.dark,
            _ => &now.light,
        };
        // No picture can be chosen only for everything at once.
        let has_none = self.scope == Scope::default() && self.mode.is_none();
        let first = usize::from(has_none);
        let is_folder = wp.get("source").and_then(Value::as_str) == Some("folder")
            && self.scope.workspace.is_none();
        let chosen = match current {
            _ if is_folder => None,
            Some(path) => (pictures.iter().position(|(it, _)| it == path)).map(|n| n + first),
            None => has_none.then_some(0),
        };
        let tiles = Tiles {
            name: "Wallpapers on this computer",
            count: pictures.len() + first,
            chosen,
            size: vec2(150.0, 94.0),
            caption: true,
        };
        ui.add_space(3.0);
        let picked = tiles.show(
            ui,
            |n| match n.checked_sub(first) {
                Some(n) => pictures[n].1.clone(),
                None => "No picture".to_owned(),
            },
            |ui, rect, n| {
                let plain = ui.visuals().faint_bg_color;
                match n.checked_sub(first) {
                    Some(n) => {
                        let thumb = self.thumb(ui.ctx(), &pictures[n].0);
                        art::picture(ui.painter(), rect, thumb, (0.0, 1.0), plain);
                    }
                    None => {
                        ui.painter().rect_filled(rect, 8.0, plain);
                        let color = style::dim(ui.visuals());
                        let none = icon::Icon(workspace_kit::egui_phosphor::regular::PROHIBIT);
                        none.paint(ui.painter(), rect, 28.0, color);
                    }
                }
            },
        );
        if let Some(picked) = picked {
            match picked.checked_sub(first) {
                Some(n) => self.pick(shared, pictures[n].0.clone()),
                None => self.set_wallpaper(shared, wallpaper::choose_none),
            }
        }
    }

    // The theme.

    fn themes(&mut self, ui: &mut Ui, page: &mut Page) {
        page.mark.around(ui, &["theme"], |ui| {
            parts::heading(ui, "Theme");
            let css = &page.shared.files.theme;
            let current = match &self.theme {
                Some((of, id)) if of == css => *id,
                _ => {
                    let id = theme::current(&page.shared.root, css.as_deref());
                    self.theme = Some((css.clone(), id));
                    id
                }
            };
            // A theme.css of the person's own has an entry of its own, which can't be picked.
            let all = match current {
                "custom" => &THEMES[..],
                _ => theme::shipped(),
            };
            let own = color(&accent_of(page.shared.doc())).unwrap_or(Look::default().accent);
            let is_dark = ui.visuals().dark_mode;
            let tiles = Tiles {
                name: "Theme",
                count: all.len(),
                chosen: all.iter().position(|it| it.id == current),
                size: vec2(150.0, 96.0),
                caption: true,
            };
            let label = |n: usize| {
                let theme = &all[n];
                match theme.always {
                    Some(mode) => format!("{} (always {mode})", theme.name),
                    None => theme.name.to_owned(),
                }
            };
            ui.add_space(3.0);
            let picked = tiles.show(ui, label, |ui, rect, n| {
                let theme = &all[n];
                let colors = theme.dark.filter(|_| is_dark).unwrap_or(theme.colors);
                art::desktop(ui.painter(), rect, theme, colors, own);
            });
            if let Some(theme) = picked.map(|n| &all[n])
                && theme.id != current
                && theme.id != "custom"
            {
                self.try_theme(page.shared, theme);
            }
        });
    }

    /// Put a theme on for [`TRIAL`], after which the old setup comes back unless the person keeps it.
    fn try_theme(&mut self, shared: &mut Shared, theme: &'static Theme) {
        let Some(source) = theme::source(&shared.root, theme) else {
            shared.fail(format!(
                "The file of the theme {} is not there.",
                theme.name
            ));
            return;
        };
        if shared.files.config.is_broken {
            shared.fail(config::Refused::Broken.to_string());
            return;
        }
        let shell = values::shell(shared.doc()).cloned().unwrap_or_default();
        let next = theme::shell_for_theme(shell.clone(), theme.accent);
        let part = |shell: &Object, key: &str| shell.get(key).cloned();
        let (accent, mark) = (part(&next, "accent"), part(&next, "accentFromTheme"));
        let changes_accent =
            accent != part(&shell, "accent") || mark != part(&shell, "accentFromTheme");
        let first = self.trial.take();
        let is_first = first.is_none();
        let before = first.unwrap_or(Trial {
            name: theme.name,
            css: shared.files.theme.clone(),
            accent: part(&shell, "accent"),
            mark: part(&shell, "accentFromTheme"),
            ours: None,
            until: Instant::now(),
        });
        self.trial = Some(Trial {
            name: theme.name,
            ours: accent.clone(),
            until: Instant::now() + TRIAL,
            ..before
        });
        if changes_accent {
            set_accent(&mut shared.files.config.doc, &accent, &mark);
        }
        shared.files.theme = Some(source.clone());
        let root = shared.root.clone();
        shared.write(move || {
            if is_first {
                let now = gio::glib::DateTime::now_utc()
                    .and_then(|it| it.format("%Y%m%d-%H%M%S"))
                    .map_err(|why| why.to_string())?;
                theme::restore_point(&now)
                    .map_err(|why| format!("No restore point, so nothing changed: {why}"))?;
            }
            write_theme(&source)?;
            if changes_accent {
                config::update(&root, |doc| {
                    set_accent(doc, &accent, &mark);
                    true
                })
                .map_err(|why| why.to_string())?;
            }
            Ok(())
        });
    }

    /// Bring back what was there before the trial.
    fn revert(&mut self, shared: &mut Shared) {
        let Some(trial) = self.trial.take() else {
            return;
        };
        let now = values::shell_value(shared.doc(), "accent").cloned();
        // A color that was picked during the trial stays.
        let restores = now == trial.ours;
        if restores {
            set_accent(&mut shared.files.config.doc, &trial.accent, &trial.mark);
        }
        shared.files.theme = trial.css.clone();
        let root = shared.root.clone();
        shared.write(move || {
            write_theme(trial.css.as_deref().unwrap_or_default())?;
            config::update(&root, |doc| {
                let now = values::shell_value(doc, "accent").cloned();
                if now != trial.ours {
                    return false;
                }
                set_accent(doc, &trial.accent, &trial.mark);
                true
            })
            .map(drop)
            .map_err(|why| why.to_string())
        });
    }

    /// The question of the trial. Call it in each frame.
    pub fn dialog(&mut self, ctx: &Context, shared: &mut Shared) {
        let left =
            (self.trial.as_ref()).map(|it| it.until.saturating_duration_since(Instant::now()));
        let title = match &self.trial {
            Some(trial) => format!("Keep the {} theme?", trial.name),
            None => String::new(),
        };
        let mut is_open = left.is_some_and(|it| !it.is_zero());
        let seconds = left.map_or(0, |it| it.as_secs_f32().ceil() as u64);
        let keep = Dialog::new("theme", &title)
            .action((), Button::new("Keep").important())
            .show(ctx, &mut is_open, |ui| {
                // (the number counts down, and the words around it stay where they are)
                let words = format!("Your old setup comes back in {seconds} seconds.");
                parts::steady_label(ui, &words, &TRIAL.as_secs().to_string());
                ui.label("Cancel brings it back now.");
            });
        if keep.is_some() {
            self.trial = None;
        } else if left.is_some() && !is_open {
            self.revert(shared);
        } else if left.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    // How the shell looks.

    fn translucency(&mut self, ui: &mut Ui, page: &mut Page) {
        let rows = [
            "transparency-and-blur",
            "blur",
            "blur-strength",
            "transparency",
        ];
        let doc = page.shared.doc();
        let read = |key| values::shell_value(doc, key);
        let blur = read("blur").and_then(Value::as_bool).unwrap_or(true);
        let strength = read("blurStrength").and_then(Value::as_f64).unwrap_or(5.0);
        let clear =
            (read("transparency").and_then(Value::as_f64)).unwrap_or(values::TRANSPARENCY_DEFAULT);
        page.mark.around(ui, &rows, |ui| {
            parts::heading(ui, "Transparency and blur");
            let mut percent = (clear.clamp(0.0, 0.8) * 100.0).round();
            if Slider::new("Transparency", &mut percent, 0.0..=80.0)
                .step(5.0)
                .unit("%")
                .show(ui)
            {
                page.shared.edit(move |doc| {
                    set_shell(doc, "transparency", (percent / 100.0).into());
                    true
                });
            }
            switch(ui, page.shared, "Blur what is behind", blur, |doc, on| {
                set_shell(doc, "blur", on.into());
            });
            let mut strength = strength.clamp(1.0, 10.0).round();
            if Slider::new("Blur strength", &mut strength, 1.0..=10.0)
                .step(1.0)
                .needs(blur, "Blur is off")
                .show(ui)
            {
                page.shared.edit(move |doc| {
                    set_shell(doc, "blurStrength", strength.into());
                    true
                });
            }
            if blur && self.blur_is_active == Some(false) {
                ui.label(
                    "Blur is off right now. Workspace turns it off without a graphics card, or \
                     when the card can't keep up.",
                );
            }
        });
    }

    fn windows(&mut self, ui: &mut Ui, page: &mut Page) {
        let rows = [
            "windows",
            "rounded-corners",
            "animate-windows",
            "motion-curve",
        ];
        let doc = page.shared.doc();
        let windows = config::object(doc, "windows");
        let read = |key| windows.and_then(|it| it.get(key));
        let radius = read("radius").and_then(Value::as_f64).unwrap_or(12.0);
        let animate = read("animations").and_then(Value::as_bool).unwrap_or(true);
        const CURVES: [(&str, &str); 4] = [
            ("smooth", "Smooth"),
            ("ease-in-out", "Ease in and out"),
            ("springy", "Springy"),
            ("linear", "Linear"),
        ];
        let now = config::object(doc, "animations").and_then(|it| it.get("curve")?.as_str());
        let mut curve = (CURVES.iter().map(|(it, _)| *it))
            .find(|it| Some(*it) == now)
            .unwrap_or("smooth");
        page.mark.around(ui, &rows, |ui| {
            parts::heading(ui, "Windows");
            let mut radius = radius.clamp(0.0, 64.0).round();
            if Slider::new("Rounded corners", &mut radius, 0.0..=64.0)
                .step(1.0)
                .show(ui)
            {
                page.shared.edit(move |doc| {
                    values::set_in(doc, "windows", "radius", (radius as i64).into());
                    true
                });
            }
            switch(ui, page.shared, "Animate windows", animate, |doc, on| {
                values::set_in(doc, "windows", "animations", on.into());
            });
            if OneOf::new("Motion curve", &mut curve, CURVES).list(ui) {
                page.shared.edit(move |doc| {
                    values::set_in(doc, "animations", "curve", curve.into());
                    true
                });
            }
        });
    }

    fn intro(&mut self, ui: &mut Ui, page: &mut Page) {
        const STYLES: [(&str, &str); 4] = [
            ("sweep", "Sweep"),
            ("wordmark", "Wordmark"),
            ("letters", "Letters"),
            ("switcher", "Switcher"),
        ];
        const TIMINGS: [(&str, &str); 3] = [
            ("after-wake", "After the screen wakes"),
            ("immediate", "Immediately"),
            ("none", "Off"),
        ];
        let doc = page.shared.doc();
        let read = |key: &str, all: &[(&'static str, &str)]| {
            let now = values::intro_value(doc, key);
            let found = all.iter().find(|(it, _)| Some(*it) == now);
            found.map_or(all[0].0, |(it, _)| *it)
        };
        let mut style = read("style", &STYLES);
        let mut timing = read("timing", &TIMINGS);
        page.mark
            .around(ui, &["intro", "style", "play", "preview"], |ui| {
                parts::heading(ui, "Intro at login");
                if OneOf::new("Play", &mut timing, TIMINGS).list(ui) {
                    page.shared.edit(move |doc| {
                        values::set_intro(doc, "timing", timing);
                        true
                    });
                }
                if timing == "none" {
                    return;
                }
                if OneOf::new("Intro style", &mut style, STYLES).list(ui) {
                    page.shared.edit(move |doc| {
                        values::set_intro(doc, "style", style);
                        true
                    });
                }
                if Button::new("Preview")
                    .icon(icon::Icon(workspace_kit::egui_phosphor::regular::PLAY))
                    .show(ui)
                {
                    self.play(page.shared, style);
                }
            });
    }

    /// Play the intro in a window of its own, as the old Settings does.
    fn play(&mut self, shared: &mut Shared, style: &str) {
        if let Some(mut before) = self.preview.take() {
            let _ = before.kill();
            let _ = before.wait();
        }
        let program: PathBuf = shared.root.join("workspace-intro/run-intro.sh");
        let started = Command::new(program)
            .args(["--style", style])
            .stdout(old::output(std::io::stdout()))
            .stderr(old::output(std::io::stderr()))
            .spawn();
        match started {
            Ok(child) => self.preview = Some(child),
            Err(why) => {
                let words = "The intro could not be shown: its program did not start.";
                shared.fail(logged(words, why));
            }
        }
    }

    fn buttons(&mut self, ui: &mut Ui, page: &mut Page) {
        let Some(layout) = page.shared.desktop.buttons.clone() else {
            return;
        };
        let (set, side) = values::buttons(&layout);
        page.mark
            .around(ui, &["title-bar-buttons", "side-of-the-buttons"], |ui| {
                parts::heading(ui, "Title bar buttons");
                let mut now = set;
                let mut all = vec![
                    (Some(0), "Close only"),
                    (Some(1), "Minimise and close"),
                    (Some(2), "Minimise, maximise and close"),
                ];
                if set.is_none() {
                    all.push((None, "Another mix"));
                }
                let picked = OneOf::new("Buttons", &mut now, all).list(ui);
                let mut at = side;
                let sides = [(ButtonSide::Left, "Left"), (ButtonSide::Right, "Right")];
                let moved = OneOf::new("Side", &mut at, sides).radios(ui);
                if (picked && now != set) || (moved && at != side) {
                    let next = values::change_layout(&layout, now, at);
                    page.shared.desktop.buttons = Some(next.clone());
                    page.shared
                        .worker
                        .run(move |tools| tools.set_buttons(&next));
                }
            });
    }

    fn desktop_icons(&mut self, ui: &mut Ui, page: &mut Page) {
        let wp = config::object(page.shared.doc(), "wallpaper");
        let desk = wp.and_then(|it| it.get("desktop"));
        let read = |key| desk.and_then(|it| it.get(key)).and_then(Value::as_bool);
        let (icons, stacks) = (
            read("icons").unwrap_or(false),
            read("stacks").unwrap_or(false),
        );
        let rows = [
            "desktop-icons",
            "desktop",
            "show-desktop-icons",
            "use-stacks",
        ];
        page.mark.around(ui, &rows, |ui| {
            parts::heading(ui, "Desktop");
            switch(ui, page.shared, "Show icons", icons, |doc, on| {
                wallpaper::edit(doc, |wp| values::set_in(wp, "desktop", "icons", on.into()));
            });
            let mut on = stacks;
            if Check::new("Use stacks", &mut on)
                .needs(icons, "The desktop shows no icons")
                .switch(ui)
            {
                page.shared.edit(move |doc| {
                    wallpaper::edit(doc, |wp| {
                        values::set_in(wp, "desktop", "stacks", on.into());
                    });
                    true
                });
            }
        });
    }

    fn apps(&mut self, ui: &mut Ui, page: &mut Page) {
        let doc = page.shared.doc();
        let follow = apps_follow(doc);
        let read = |key| values::shell_value(doc, key) == Some(&Value::Bool(true));
        let (gtk, qt) = (read("styleGtkApps"), read("styleQtApps"));
        let rows = [
            "apply-appearance-to-apps",
            "other-apps",
            "style-gtk-apps",
            "style-qt-apps",
        ];
        page.mark.around(ui, &rows, |ui| {
            parts::heading(ui, "Other apps");
            switch(
                ui,
                page.shared,
                "Give apps the accent color",
                follow,
                |doc, on| {
                    set_shell(doc, "applyAppearanceToApps", on.into());
                },
            );
            switch(
                ui,
                page.shared,
                "Style GTK apps like Workspace",
                gtk,
                |doc, on| {
                    set_shell(doc, "styleGtkApps", on.into());
                },
            );
            switch(
                ui,
                page.shared,
                "Style Qt apps like Workspace",
                qt,
                |doc, on| {
                    set_shell(doc, "styleQtApps", on.into());
                },
            );
        });
    }
}

fn set_accent(doc: &mut Object, accent: &Option<Value>, mark: &Option<Value>) {
    let shell = config::object_mut(doc, "shell");
    for (key, value) in [("accent", accent), ("accentFromTheme", mark)] {
        match value {
            Some(value) => {
                shell.insert(key.into(), value.clone());
            }
            None => {
                shell.shift_remove(key);
            }
        }
    }
}

fn write_theme(text: &str) -> Result<(), String> {
    let failed = |why: std::io::Error| {
        let words = "The theme could not be saved. Check that the disk has room.";
        logged(words, why)
    };
    let path = paths::theme();
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(failed)?;
    }
    let target = files::resolve(&path).ok_or_else(|| "theme.css is a loop of links".to_owned())?;
    files::write(&target.end, text.as_bytes()).map_err(failed)
}
