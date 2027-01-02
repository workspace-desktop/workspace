//! The window: one page at a time, the way back and forward, and what the pages share.

mod draw;
mod pages;
mod welcome;
mod worker;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

use serde_json::Value;
use workspace_kit::egui::{
    self, Align, Color32, Frame, Key, Layout, Margin, Modifiers, Panel, Rect, Role, ScrollArea,
    Sense, TextureHandle, TextureOptions, Ui, UiBuilder, ViewportCommand, WidgetInfo, pos2, vec2,
};
use workspace_kit::header::Header;
use workspace_kit::menu::{Command, Item};
use workspace_kit::parts::{Button, banner};
use workspace_kit::{icon, look, style};
use workspace_setup::answers::{self, Choice, Pair, Touched};
use workspace_setup::files::{self, Dirs};
use workspace_setup::session::{self, Desk};
use workspace_setup::{desktop, wallpapers};

use welcome::Welcome;
use worker::{Answers, Done, Job, Loaded, Loader, Worker};

const ID: &str = "org.workspacedesktop.Setup";
const PAGES: usize = 6;
const WELCOME: usize = 0;
const LAYOUT: usize = 1;
const COLORS: usize = 2;
const WALLPAPER: usize = 3;
const EXTRAS: usize = 4;
const DONE: usize = 5;
/// Tiles of pictures, with the one for no picture.
const PICTURES: usize = 11;
/// How wide the content gets. In a wider window it stays in the middle.
const WIDEST: f32 = 840.0;
/// How long one page takes to make way for the next, in seconds.
const MOVE: f32 = 0.16;
const DEFAULT_ACCENT: &str = "#3a944a";

pub fn run(desk: Desk) -> workspace_kit::eframe::Result {
    let size = vec2(780.0, 640.0);
    workspace_kit::run(ID, "Set up Workspace", size, move |ctx| {
        Wizard::new(ctx, desk)
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Cmd {
    Back,
    Next,
    Skip,
}

/// Where the choice of a wallpaper goes.
#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Both,
    Light,
    Dark,
}

struct Wizard {
    dirs: Dirs,
    presets: Vec<answers::Preset>,
    accents: Vec<(String, Color32, String)>,
    packs: Vec<wallpapers::Pack>,
    labels: HashMap<String, String>,
    /// The config from before the setup.
    baseline: Option<Value>,
    /// theme.css from before the setup.
    theme_before: String,
    /// Nobody has set this desktop up yet.
    fresh: bool,
    tour: bool,
    dry_run: bool,

    answers: Answers,
    /// The config that the answers describe.
    cfg: Value,
    /// The pictures the desktop shows with it, and whether it shows none.
    shown: Pair,
    shows_plain: bool,

    is_dark: bool,
    style_writable: bool,
    /// Animations are off.
    calm: bool,

    page: usize,
    /// When the page changed, and which way.
    moved: Option<(Instant, f32)>,
    saving: bool,
    save_failed: bool,
    /// Everything is saved, and closing keeps it.
    saved: bool,
    problem: Option<&'static str>,

    mode: Mode,
    offered: Vec<String>,
    /// The folders have been read.
    looked: bool,
    /// `None` until the small copy is there.
    textures: HashMap<String, Option<TextureHandle>>,
    chosen_file: Option<Receiver<Option<PathBuf>>>,
    /// A file from the chooser that has to turn out to be a picture.
    trying: Option<String>,

    screens: usize,
    scratch_ready: bool,
    runners: Option<Receiver<bool>>,
    has_runners: bool,

    loader: Option<Loader>,
    worker: Worker,
    welcome: Welcome,
}

impl Wizard {
    fn new(ctx: &egui::Context, mut desk: Desk) -> Self {
        let mut choice = Choice::default();
        // Before anything is written: this is what skipping goes back to.
        desk.seed(&mut choice);
        let dirs = desk.dirs.clone();
        let dry_run = desk.dry_run;
        let style = desktop::style();
        let accents = session::accents(&dirs)
            .into_iter()
            .filter_map(|(name, hex)| {
                let [r, g, b] = session::parse_hex(&hex)?;
                Some((name, Color32::from_rgb(r, g, b), hex))
            })
            .collect();
        let packs = wallpapers::packs(&dirs);
        let theme = files::read(&dirs.theme_file).unwrap_or_default();
        let baseline = desk.baseline.clone();
        let tour = baseline.as_ref().is_some_and(answers::tour_on)
            && is_program(&dirs.root.join("workspace-tour/run-tour.sh"));
        let (found, runners) = channel();
        let root = dirs.root.clone();
        let wake = ctx.clone();
        std::thread::spawn(move || {
            let _ = found.send(desktop::has_runners(&root));
            wake.request_repaint();
        });
        let mut wizard = Self {
            presets: desk.presets.clone(),
            accents,
            labels: wallpapers::labels(&packs),
            packs,
            theme_before: String::from_utf8_lossy(&theme).into_owned(),
            fresh: desk.is_default_config(),
            tour,
            dry_run,
            answers: Answers {
                choice,
                touched: Touched::default(),
            },
            cfg: Value::Null,
            shown: Pair::default(),
            shows_plain: false,
            is_dark: style.as_deref() == Some("prefer-dark"),
            style_writable: style.is_some() && desktop::style_writable(),
            calm: desktop::animations_off(),
            page: WELCOME,
            moved: None,
            saving: false,
            save_failed: false,
            saved: false,
            problem: None,
            mode: Mode::Both,
            offered: Vec::new(),
            looked: false,
            textures: HashMap::new(),
            chosen_file: None,
            trying: None,
            screens: desktop::screens(),
            scratch_ready: session::scratch_ready(&dirs),
            runners: Some(runners),
            has_runners: false,
            loader: None,
            worker: Worker::new(desk, ctx),
            welcome: Welcome::new(),
            baseline,
            dirs,
        };
        wizard.compose();
        wizard.look(ctx, style.is_some());
        wizard
    }

    /// The window looks like what is chosen, also where no desktop portal says it.
    fn look(&self, ctx: &egui::Context, has_style: bool) {
        let mut look = look::look(ctx);
        if has_style {
            look.is_dark = self.is_dark;
        }
        let [r, g, b] = self.accent_rgb();
        look.accent = Color32::from_rgb(r, g, b);
        look.is_calm |= self.calm || self.cfg.pointer("/windows/animations") == Some(&false.into());
        look::set_look(ctx, look);
    }

    fn accent_hex(&self) -> &str {
        let chosen = self.cfg.pointer("/shell/accent").and_then(Value::as_str);
        chosen
            .filter(|hex| session::parse_hex(hex).is_some())
            .unwrap_or(DEFAULT_ACCENT)
    }

    fn accent_rgb(&self) -> [u8; 3] {
        session::parse_hex(self.accent_hex()).unwrap_or([0x3a, 0x94, 0x4a])
    }

    fn accent(&self) -> Color32 {
        let [r, g, b] = self.accent_rgb();
        Color32::from_rgb(r, g, b)
    }

    fn preset(&self) -> Option<&answers::Preset> {
        let id = self.answers.choice.preset.as_deref()?;
        self.presets.iter().find(|p| p.id == id)
    }

    /// Work out what the answers make of the config, and which picture that shows.
    fn compose(&mut self) {
        let Answers { choice, touched } = &self.answers;
        self.cfg = answers::compose(self.baseline.as_ref(), self.preset(), choice, touched);
        let null = Value::Null;
        let wp = self.cfg.get("wallpaper").unwrap_or(&null);
        let css = self.preset().and_then(|p| p.theme_css.as_deref());
        let painted = wallpapers::theme_paints_desktop(css.unwrap_or(&self.theme_before));
        let shown = wallpapers::unpicked(wp, &self.packs, painted, &self.dirs).or_else(|| {
            let folder = wp.get("source").and_then(Value::as_str) == Some("folder");
            (!folder).then(|| wallpapers::themed_pair(wp.get("default")))
        });
        self.shown = shown.unwrap_or_default();
        self.shows_plain = wallpapers::shows_plain(wp, &self.packs, painted, &self.dirs);
        let pair = [self.shown.light.clone(), self.shown.dark.clone()];
        for path in pair.into_iter().flatten() {
            self.want(&path);
        }
    }

    /// An answer was given: show it on the desktop.
    fn answered(&mut self, ctx: &egui::Context) {
        let accent = self.accent_hex().to_owned();
        self.compose();
        let fade = self.accent_hex() != accent;
        if fade {
            self.look(ctx, false);
        }
        self.worker.send(Job::Preview(self.answers.clone(), fade));
    }

    fn set_style(&mut self, ctx: &egui::Context, dark: bool) {
        self.answers.choice.theme = Some(if dark { "dark" } else { "light" }.to_owned());
        self.answers.touched.theme = true;
        self.is_dark = dark;
        self.look(ctx, true);
        self.worker.send(Job::Style(dark));
        self.answered(ctx);
    }

    /// The picture of the mode that is on now.
    fn picture_for(&self, dark: bool) -> Option<&TextureHandle> {
        if self.shows_plain {
            return None;
        }
        let path = match dark {
            true => &self.shown.dark,
            false => &self.shown.light,
        };
        self.textures.get(path.as_ref()?)?.as_ref()
    }

    /// Ask for the small copy of a picture.
    fn want(&mut self, path: &str) {
        if let Some(loader) = &self.loader
            && !self.textures.contains_key(path)
        {
            self.textures.insert(path.to_owned(), None);
            let _ = loader.wanted.send(path.to_owned());
        }
    }

    /// Start reading pictures, once the size of the screen is known.
    fn start_loader(&mut self, ctx: &egui::Context) {
        if self.loader.is_some() {
            return;
        }
        let screen = ctx.input(|i| i.viewport().monitor_size);
        let aspect = screen
            .filter(|s| s.x > 0.0 && s.y > 0.0)
            .map_or(16.0 / 9.0, |s| (s.x / s.y).clamp(1.0, 2.4));
        let size = (560, (560.0 / aspect) as u32);
        self.loader = Some(Loader::new(self.dirs.clone(), PICTURES, size, ctx));
        let pair = [self.shown.light.clone(), self.shown.dark.clone()];
        for path in pair.into_iter().flatten() {
            self.want(&path);
        }
    }

    /// Take in what the other threads found.
    fn receive(&mut self, ctx: &egui::Context) {
        while let Some(loaded) = self.loader.as_ref().and_then(|l| l.loaded.try_recv().ok()) {
            match loaded {
                Loaded::Offered(found) => {
                    let pair = [self.shown.light.clone(), self.shown.dark.clone()];
                    let mut all: Vec<String> = Vec::new();
                    // The ones in use come first, wherever they are.
                    for path in pair.into_iter().flatten().chain(found) {
                        if all.len() < PICTURES && !all.contains(&path) {
                            all.push(path);
                        }
                    }
                    for path in &all {
                        self.want(path);
                    }
                    self.offered = all;
                    self.looked = true;
                }
                Loaded::Picture(path, image) => {
                    let tried = self.trying.as_deref() == Some(path.as_str());
                    if tried {
                        self.trying = None;
                    }
                    match image {
                        Some(image) => {
                            let texture = ctx.load_texture(&path, image, TextureOptions::LINEAR);
                            self.textures.insert(path.clone(), Some(texture));
                            if tried {
                                self.offered.retain(|p| *p != path);
                                self.offered.insert(0, path.clone());
                                self.offered.truncate(PICTURES);
                                self.pick(ctx, Some(path));
                            }
                        }
                        None => {
                            self.offered.retain(|p| *p != path);
                            if tried {
                                self.problem =
                                    Some("This file is not a picture Workspace can show.");
                            }
                        }
                    }
                }
            }
        }
        if let Some(chosen) = &self.chosen_file
            && let Ok(path) = chosen.try_recv()
        {
            self.chosen_file = None;
            if let Some(path) = path.and_then(|p| p.to_str().map(str::to_owned)) {
                // Ask again even if this file was tried before.
                self.textures.remove(&path);
                self.trying = Some(path.clone());
                self.want(&path);
            }
        }
        if let Some(runners) = &self.runners
            && let Ok(found) = runners.try_recv()
        {
            self.has_runners = found;
            self.runners = None;
        }
        while let Ok(done) = self.worker.done.try_recv() {
            match done {
                Done::Saved(true) => {
                    self.saving = false;
                    self.saved = true;
                    self.go(DONE);
                }
                Done::Saved(false) => {
                    self.saving = false;
                    self.save_failed = true;
                }
                Done::Baseline(baseline) => {
                    self.baseline = baseline;
                    self.compose();
                }
                Done::Style(true) => {}
                Done::Style(false) => {
                    let dark = desktop::style().as_deref() == Some("prefer-dark");
                    self.is_dark = dark;
                    self.look(ctx, true);
                    self.problem = Some("The style could not be changed.");
                }
            }
        }
    }

    /// Use a picture in the chosen mode, or none at all.
    fn pick(&mut self, ctx: &egui::Context, path: Option<String>) {
        let mode = match self.mode {
            Mode::Both => None,
            Mode::Light => Some(false),
            Mode::Dark => Some(true),
        };
        self.answers.choice.wallpaper = Some(match path {
            Some(path) => wallpapers::with_pick(&self.shown, &path, mode),
            None => Pair::default(),
        });
        self.answers.touched.wallpaper = true;
        self.answered(ctx);
    }

    fn choose_file(&mut self, ctx: &egui::Context) {
        if self.chosen_file.is_some() {
            return;
        }
        self.problem = None;
        let (send, receive) = channel();
        self.chosen_file = Some(receive);
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let path = desktop::choose_picture().unwrap_or_else(|error| {
                eprintln!("workspace-setup: no file chooser: {error}");
                None
            });
            let _ = send.send(path);
            ctx.request_repaint();
        });
    }

    /// Start a program of the desktop, or open an address.
    fn open(&mut self, argv: &[&str]) {
        self.problem = None;
        if self.dry_run {
            println!("dry run, would open {}", argv.join(" "));
        } else if let Err(error) = desktop::start(argv) {
            eprintln!("workspace-setup: {error}");
            self.problem = Some("That could not be opened.");
        }
    }

    fn open_settings(&mut self, page: Option<&str>) {
        let script = self.dirs.root.join("workspace-settings/run-settings.sh");
        let script = script.to_string_lossy().into_owned();
        match page {
            Some(page) => self.open(&[&script, page]),
            None => self.open(&[&script]),
        }
    }

    fn go(&mut self, to: usize) {
        let way = if to > self.page { 1.0 } else { -1.0 };
        self.moved = Some((Instant::now(), way));
        self.page = to;
        self.problem = None;
        self.save_failed = false;
    }

    fn back(&mut self) {
        if self.page > WELCOME && self.page < DONE && !self.saving {
            self.go(self.page - 1);
        }
    }

    fn next(&mut self, ctx: &egui::Context) {
        match self.page {
            DONE => ctx.send_viewport_cmd(ViewportCommand::Close),
            // Saved on the way to the last page, not after it: its buttons open
            // Settings, and what is changed there must not be written over.
            EXTRAS => {
                if !self.saving {
                    self.saving = true;
                    self.save_failed = false;
                    self.worker.send(Job::Save(self.answers.clone()));
                }
            }
            page => self.go(page + 1),
        }
    }

    fn header(&mut self, ui: &mut Ui) -> Option<Cmd> {
        let last = self.page == DONE;
        let skip = Command::new(Cmd::Skip, if last { "Close" } else { "Skip setup" })
            .keys(Modifiers::NONE, Key::Escape);
        let menu = vec![
            Item::Command(
                Command::new(Cmd::Back, "Back")
                    .icon(icon::BACK)
                    .keys(Modifiers::ALT, Key::ArrowLeft)
                    .needs(
                        self.page > WELCOME && !last,
                        "There is nothing to go back to",
                    ),
            ),
            Item::Command(
                Command::new(Cmd::Next, if last { "Finish" } else { "Continue" })
                    .icon(icon::FORWARD),
            ),
            Item::Line,
            Item::Command(skip.clone()),
        ];
        let header = Header::new("", &menu);
        match last {
            true => header.show(ui),
            false => header.actions([skip]).show(ui),
        }
    }

    /// The way back, how far this is, and the way forward.
    fn footer(&mut self, ui: &mut Ui) {
        let (back, dots, next) = (self.page > WELCOME && self.page < DONE, PAGES, self.page);
        let row = middle(ui.max_rect()).shrink2(vec2(24.0, 14.0));
        let left = UiBuilder::new()
            .max_rect(row)
            .layout(Layout::left_to_right(Align::Center));
        let mut go_back = false;
        // The choices are saved by the time of the last page, so it has no way back.
        if back {
            ui.scope_builder(left, |ui| {
                go_back = Button::new("Back").quiet().show(ui);
            });
        }
        progress(ui, row, next, dots);
        let right = UiBuilder::new()
            .max_rect(row)
            .layout(Layout::right_to_left(Align::Center));
        let mut go_on = false;
        ui.scope_builder(right, |ui| {
            let name = match self.page {
                DONE => "Finish",
                _ => "Continue",
            };
            go_on = Button::new(name)
                .important()
                .room_for(&["Continue", "Finish"])
                .busy(self.saving)
                .show(ui);
        });
        if go_back {
            self.back();
        }
        if go_on {
            self.next(ui.ctx());
        }
    }
}

/// The part of `area` that the content uses.
fn middle(area: Rect) -> Rect {
    let side = ((area.width() - WIDEST) / 2.0).max(0.0);
    area.shrink2(vec2(side, 0.0))
}

/// What of a page fits into `body` without scrolling.
fn page_height(body: Rect) -> f32 {
    body.height() - 2.0 * welcome::PAGE_TOP
}

/// A dot for each page, with a longer one for this one.
fn progress(ui: &mut Ui, row: Rect, page: usize, pages: usize) {
    const DOT: f32 = 7.0;
    const LONG: f32 = 20.0;
    const GAP: f32 = 7.0;
    let width = (pages - 1) as f32 * (DOT + GAP) + LONG;
    let rect = Rect::from_center_size(row.center(), vec2(width, DOT));
    let item = ui.interact(rect, ui.scope_id().with("progress"), Sense::hover());
    let says = format!("Step {} of {pages}", page + 1);
    item.widget_info(|| WidgetInfo::labeled(Role::Label, true, &says));
    let (painter, visuals) = (ui.painter(), ui.visuals());
    let mut x = rect.left();
    for n in 0..pages {
        let (long, color) = match n == page {
            true => (LONG, style::accent(visuals)),
            false => (DOT, style::mark(visuals, if n < page { 0.5 } else { 0.25 })),
        };
        let dot = Rect::from_min_size(pos2(x, rect.top()), vec2(long, DOT));
        painter.rect_filled(dot, DOT / 2.0, color);
        x += long + GAP;
    }
}

fn is_program(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

impl workspace_kit::App for Wizard {
    fn ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.start_loader(&ctx);
        self.receive(&ctx);
        // Enter goes on while nothing else has the keyboard, so that pressing it
        // through every page works. A button that has it takes Enter itself.
        let enter = ctx.memory(|m| m.focused().is_none())
            && !egui::Popup::is_any_open(&ctx)
            && ctx.input(|i| i.key_pressed(Key::Enter) && i.modifiers.is_none());

        // A new page slides in and fades in.
        let calm = look::look(&ctx).is_calm;
        let (mut shift, mut opacity, mut forward) = (0.0, 1.0, false);
        if let Some((at, way)) = self.moved {
            let part = at.elapsed().as_secs_f32() / MOVE;
            if part >= 1.0 || calm {
                self.moved = None;
            } else {
                let rest = (1.0 - part).powi(3);
                (shift, opacity, forward) = (way * 48.0 * rest, 1.0 - rest, way > 0.0);
                ctx.request_repaint();
            }
        }
        match self.header(ui) {
            Some(Cmd::Back) => self.back(),
            Some(Cmd::Next) => self.next(&ctx),
            Some(Cmd::Skip) => ctx.send_viewport_cmd(ViewportCommand::Close),
            None => {}
        }
        // The wallpaper of the first page, below the header bar. It fades out under
        // the next page.
        let behind = match self.page {
            WELCOME => opacity,
            LAYOUT if forward => 1.0 - opacity,
            _ => 0.0,
        };
        if behind > 0.0 {
            let area = ui.available_rect_before_wrap();
            let pair = match self.is_dark {
                true => &self.shown.dark,
                false => &self.shown.light,
            };
            let wallpaper = pair.as_deref().filter(|_| !self.shows_plain);
            let accent = self.accent();
            let height = page_height(area);
            self.welcome
                .behind(ui, area, height, wallpaper, accent, behind);
        }
        // The first page has its own button, and nothing to go back to.
        if self.page != WELCOME {
            Panel::bottom("footer")
                .exact_size(64.0)
                .show_separator_line(false)
                .frame(Frame::NONE)
                .show(ui, |ui| self.footer(ui));
        }
        if self.save_failed {
            let path = self.dirs.config_file.display();
            let words = format!(
                "Could not save your choices. Check that {path} can be written and that there is free space."
            );
            banner(ui, style::Kind::Bad, &words, None);
        } else if let Some(problem) = self.problem {
            banner(ui, style::Kind::Bad, problem, None);
        }

        let page = self.page;
        let body = ui.available_rect_before_wrap();
        let place = UiBuilder::new().max_rect(body.translate(vec2(shift, 0.0)));
        ui.scope_builder(place, |ui| {
            ui.set_clip_rect(body);
            ui.multiply_opacity(opacity);
            ScrollArea::vertical()
                .id_salt(page)
                .auto_shrink(false)
                .show(ui, |ui| {
                    let margin = Margin::symmetric(24, welcome::PAGE_TOP as i8);
                    let column = middle(ui.available_rect_before_wrap());
                    ui.scope_builder(UiBuilder::new().max_rect(column), |ui| {
                        Frame::NONE.inner_margin(margin).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            pages::show(self, ui, page, page_height(body));
                        });
                    });
                });
        });

        if enter && page == self.page {
            self.next(&ctx);
        }
    }

    fn on_exit(&mut self) {
        let job = Job::Close(self.answers.clone(), self.saved);
        self.worker.close(job);
    }
}
