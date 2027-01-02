//! The window: the header bar, and below it the start page, a category, a page or the search.

use crate::appearance::Appearance;
use crate::bars::Bars;
use crate::catalog::{self, PAGES};
use crate::categories::{self, Pictures};
use crate::mark::Mark;
use crate::notifications::Notifications;
use crate::shared::{Files, Shared};
use crate::view::{self, View};
use crate::worker::{Desktop, Event, Events, Worker};
use crate::{old, paths, start, watch};
use std::sync::mpsc::Receiver;
use workspace_kit::egui::{
    self, Context, Frame, Key, Margin, Modifiers, ScrollArea, Ui, ViewportCommand,
};
use workspace_kit::header::Header;
use workspace_kit::icon::{self, Icon};
use workspace_kit::menu::{Command, Item};
use workspace_kit::parts::OneOf;
use workspace_kit::search::{Found, Search};
use workspace_kit::style::{self, Kind};
use workspace_kit::{App, parts::Picture};

/// The pages that this app has. All others open in the old Settings.
const BUILT: [&str; 3] = ["appearance", "bars", "notifications"];

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    Start,
    Search,
    Back,
    Forward,
    OpenOld,
    Quit,
}

#[derive(Clone, Debug)]
enum Hit {
    Page(usize),
    Setting(usize, usize),
}

/// Where the person is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Start,
    /// One of the categories.
    Group(usize),
    Page(usize),
}

pub struct Settings {
    shared: Shared,
    from: Receiver<Event>,
    search: Search,
    place: Place,
    before: Vec<Place>,
    after: Vec<Place>,
    view: View,
    pictures: Pictures,
    mark: Mark,
    appearance: Appearance,
    bars: Bars,
    notifications: Notifications,
}

fn is_built(page: usize) -> bool {
    BUILT.contains(&PAGES[page].id)
}

impl Settings {
    /// `page` and `row` are what the program was started with, as for the old Settings.
    pub fn new(ctx: &Context, page: Option<&str>, row: Option<&str>) -> std::io::Result<Self> {
        let root = paths::root();
        let (events, from) = Events::new(ctx);
        let files = Files::read(&root);
        let watched = paths::config_sources(&root)
            .into_iter()
            .chain([paths::theme()])
            .collect();
        let (theirs, root_too) = (events.clone(), root.clone());
        watch::watch(watched, move || {
            theirs.send(Event::Files(Box::new(Files::read(&root_too))));
        })?;
        let worker = Worker::start(events.clone())?;
        // The screens and workspaces, which two pages offer.
        worker.run(|tools| {
            let screens = crate::worker::read_screens(tools);
            tools.events.send(Event::Screens(screens));
        });
        let shared = Shared {
            root,
            files,
            desktop: Desktop::default(),
            worker,
            events,
            notices: Default::default(),
            pending: 0,
        };
        let mut app = Self {
            shared,
            from,
            search: Search::default(),
            place: Place::Start,
            before: Vec::new(),
            after: Vec::new(),
            view: view::read(),
            pictures: Pictures::default(),
            mark: Mark::default(),
            appearance: Appearance::default(),
            bars: Bars::default(),
            notifications: Notifications::default(),
        };
        if let Some(found) = page.and_then(catalog::page) {
            let settings = PAGES[found].settings;
            let row = row.and_then(|row| settings.iter().find(|it| it.row == row));
            if is_built(found) {
                app.place = Place::Page(found);
                app.mark.set(row.map_or("", |it| it.row));
            } else {
                app.open_old(found, row.map_or("", |it| it.row));
            }
        }
        Ok(app)
    }

    fn take_events(&mut self, ctx: &Context) {
        while let Ok(event) = self.from.try_recv() {
            let shared = &mut self.shared;
            match event {
                Event::Desktop(desktop) => shared.desktop = desktop,
                Event::Failed(why) => shared.fail(why),
                Event::Written(files) => {
                    shared.pending = shared.pending.saturating_sub(1);
                    if shared.pending == 0 {
                        shared.files = *files;
                    }
                }
                Event::Files(files) => {
                    if shared.pending == 0 {
                        shared.files = *files;
                    }
                }
                Event::Notifications(service) => self.notifications.update(service),
                Event::Screens(screens) => {
                    self.bars.set_screens(screens.clone());
                    self.appearance.set_screens(screens);
                }
                Event::Blur(is_active) => self.appearance.set_blur_active(is_active),
            }
            ctx.request_repaint();
        }
    }

    fn open_old(&mut self, page: usize, row: &str) {
        let title = PAGES[page].title;
        match old::open(&self.shared.root, PAGES[page].id, row) {
            Ok(()) => self
                .shared
                .notices
                .tell(Kind::Plain, format!("{title} opens in the old Settings")),
            Err(error) => self
                .shared
                .fail(format!("The old Settings could not start: {error}")),
        }
    }

    fn go(&mut self, place: Place) {
        if place != self.place {
            self.before.push(self.place);
            self.after.clear();
            self.show(place);
        }
    }

    fn show(&mut self, place: Place) {
        if self.place != place {
            self.appearance.leave(&mut self.shared);
            self.place = place;
        }
        self.mark.clear();
    }

    /// Open a page, here or in the old app.
    fn open(&mut self, page: usize, row: &'static str) {
        if is_built(page) {
            self.go(Place::Page(page));
            self.mark.set(row);
        } else {
            self.open_old(page, row);
        }
    }

    fn run(&mut self, ctx: &Context, cmd: Cmd) {
        match cmd {
            Cmd::Start => {
                self.search.close(ctx);
                self.go(Place::Start);
            }
            Cmd::Search => self.search.open(),
            Cmd::Back => {
                if let Some(place) = self.before.pop() {
                    self.after.push(self.place);
                    self.show(place);
                }
            }
            Cmd::Forward => {
                if let Some(place) = self.after.pop() {
                    self.before.push(self.place);
                    self.show(place);
                }
            }
            Cmd::OpenOld => {
                if let Place::Page(page) = self.place {
                    self.open_old(page, "");
                }
            }
            Cmd::Quit => ctx.send_viewport_cmd(ViewportCommand::Close),
        }
    }

    fn header(&mut self, ui: &mut Ui) -> Option<Cmd> {
        let start = Command::new(Cmd::Start, "Start page")
            .icon(icon::TILES)
            .keys(Modifiers::ALT, Key::Home);
        let search = Command::new(Cmd::Search, "Search all settings")
            .icon(icon::SEARCH)
            .keys(Modifiers::COMMAND, Key::K);
        let back = Command::new(Cmd::Back, "Back")
            .icon(icon::BACK)
            .keys(Modifiers::ALT, Key::ArrowLeft)
            .needs(!self.before.is_empty(), "There is no page to go back to");
        let forward = Command::new(Cmd::Forward, "Forward")
            .icon(icon::FORWARD)
            .keys(Modifiers::ALT, Key::ArrowRight)
            .needs(!self.after.is_empty(), "There is no page to go forward to");
        let old = Command::new(Cmd::OpenOld, "Open in the old Settings")
            .icon(Icon(workspace_kit::egui_phosphor::regular::ARROW_UP_RIGHT))
            .needs(matches!(self.place, Place::Page(_)), "Open a page first");
        let quit = Command::new(Cmd::Quit, "Quit")
            .icon(icon::CLOSE)
            .keys(Modifiers::COMMAND, Key::Q);
        let menu: [Item<Cmd>; 6] = [
            start.clone().into(),
            search.clone().into(),
            Item::Line,
            old.into(),
            Item::Line,
            quit.into(),
        ];
        let title = match self.place {
            Place::Page(page) => PAGES[page].title,
            Place::Group(group) => catalog::GROUPS[group].name,
            Place::Start => match self.view {
                View::Categories => "Settings",
                View::All => "All settings",
            },
        };
        Header::new(title, &menu)
            .sidebar(start.checked(self.place == Place::Start && !self.search.is_open()))
            .search(search, "Search all settings", &mut self.search)
            .nav([back, forward])
            .show(ui)
    }

    /// The results above the start page, which marks the pages that have one. (F7)
    fn searching(&mut self, ui: &mut Ui) {
        let matches = catalog::find(self.search.text());
        let mut found: Vec<Found<'static, Hit>> = Vec::new();
        let color = style::dim(ui.visuals());
        // After settings, only pages whose name fits: the others are marked below anyway.
        let query = self.search.text().trim().to_lowercase();
        let is_listed =
            |p: usize| !matches.setting_first || PAGES[p].title.to_lowercase().contains(&query);
        let pages = |found: &mut Vec<Found<'static, Hit>>| {
            for &p in matches.pages.iter().filter(|p| is_listed(**p)).take(6) {
                let page = &PAGES[p];
                let picture = Picture::Icon(Icon(page.icon), color);
                let place = catalog::GROUPS[page.group].name;
                found.push(Found::new("Pages", picture, page.title, Hit::Page(p)).place(place));
            }
        };
        let settings = |found: &mut Vec<Found<'static, Hit>>| {
            for &(p, s) in matches.settings.iter().take(30) {
                let (page, setting) = (&PAGES[p], &PAGES[p].settings[s]);
                let picture = Picture::Icon(Icon(page.icon), color);
                let item = Found::new("Settings", picture, setting.title, Hit::Setting(p, s));
                found.push(item.place(page.title));
            }
        };
        if matches.setting_first {
            settings(&mut found);
            pages(&mut found);
        } else {
            pages(&mut found);
            settings(&mut found);
        }
        let width = ui.available_width();
        let all = ui.available_height();
        // The results get what the start page leaves, but never less than a third of the window.
        let rows = found.len() as f32 * 38.0 + 100.0;
        let below = match self.view {
            View::Categories => categories::height(egui::vec2(width, all)),
            View::All => start::height(width),
        };
        let room = (all - below).max(all * 0.45);
        let high = if found.is_empty() {
            all * 0.45
        } else {
            rows.min(room)
        };
        let mut chosen = None;
        if !self.search.text().is_empty() {
            egui::Panel::top("results")
                .exact_size(high)
                .frame(Frame::NONE)
                .show_separator_line(true)
                .show(ui, |ui| {
                    chosen = self.search.show::<Hit>(ui, &found, &[], "");
                });
        }
        let marked = (!self.search.text().is_empty()).then_some(&matches.marked[..]);
        let view = self.view;
        let pictures = &mut self.pictures;
        let clicked = egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show(ui, |ui| match view {
                View::Categories => categories::show(ui, pictures, marked).map(Place::Group),
                View::All => start_page(ui, marked).map(Place::Page),
            })
            .inner;
        match (chosen, clicked) {
            (Some(Hit::Page(p)), _) => self.open(p, ""),
            (Some(Hit::Setting(p, s)), _) => {
                let row = PAGES[p].settings[s].row;
                self.open(p, row);
            }
            (None, Some(Place::Page(p))) => {
                self.search.close(ui.ctx());
                self.open(p, "");
            }
            (None, Some(place)) => {
                self.search.close(ui.ctx());
                self.go(place);
            }
            (None, None) => {}
        }
    }

    /// The start page in the view that the person uses, with the switch between the two above it.
    fn start(&mut self, ui: &mut Ui) {
        let mut view = self.view;
        egui::Panel::top("view")
            .frame(Frame::NONE.inner_margin(Margin::symmetric(0, 12)))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    let all = [
                        (View::Categories, "Categories"),
                        (View::All, "All settings"),
                    ];
                    OneOf::new("View", &mut view, all).tabs(ui);
                });
            });
        if view != self.view {
            self.view = view;
            self.shared.worker.run(move |tools| {
                if let Err(why) = view::write(view) {
                    let why = format!("The view could not be saved: {why}");
                    tools.events.send(Event::Failed(why));
                }
            });
        }
        egui::CentralPanel::default()
            .frame(Frame::NONE)
            .show(ui, |ui| match self.view {
                View::Categories => {
                    if let Some(group) = categories::show(ui, &mut self.pictures, None) {
                        self.go(Place::Group(group));
                    }
                }
                View::All => {
                    if let Some(page) = start_page(ui, None) {
                        self.open(page, "");
                    }
                }
            });
    }

    fn body(&mut self, ui: &mut Ui) {
        let page = match self.place {
            Place::Start => return self.start(ui),
            Place::Group(group) => {
                if let Some(page) = categories::pages(ui, &mut self.pictures, group) {
                    self.open(page, "");
                }
                return;
            }
            Place::Page(page) => page,
        };
        ScrollArea::vertical()
            .id_salt(PAGES[page].id)
            .auto_shrink(false)
            .show(ui, |ui| {
                Frame::NONE.inner_margin(Margin::same(24)).show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    let (shared, mark) = (&mut self.shared, &mut self.mark);
                    match PAGES[page].id {
                        "appearance" => self.appearance.ui(ui, shared, mark),
                        "bars" => self.bars.ui(ui, shared, mark),
                        _ => self.notifications.ui(ui, shared, mark),
                    }
                });
            });
    }
}

fn start_page(ui: &mut Ui, marked: Option<&[bool]>) -> Option<usize> {
    ScrollArea::vertical()
        .id_salt("start")
        .auto_shrink(false)
        .show(ui, |ui| {
            let margin = Margin::symmetric(12, 16);
            Frame::NONE
                .inner_margin(margin)
                .show(ui, |ui| start::show(ui, marked))
                .inner
        })
        .inner
}

impl App for Settings {
    fn ui(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        self.take_events(&ctx);
        self.appearance.follow_look(&ctx, &self.shared);
        if let Some(cmd) = self.header(ui) {
            self.run(&ctx, cmd);
        }
        if self.search.is_open() {
            self.searching(ui);
        } else {
            egui::CentralPanel::default()
                .frame(Frame::NONE)
                .show(ui, |ui| self.body(ui));
        }
        // (the mouse buttons for back and forward)
        let (back, forward) = ctx.input(|i| {
            let pressed = |button| i.pointer.button_released(button);
            (
                pressed(egui::PointerButton::Extra1),
                pressed(egui::PointerButton::Extra2),
            )
        });
        if back {
            self.run(&ctx, Cmd::Back);
        }
        if forward {
            self.run(&ctx, Cmd::Forward);
        }
        self.appearance.dialog(&ctx, &mut self.shared);
        self.bars.dialog(&ctx, &mut self.shared);
        if self.shared.notices.show(ui).is_some() {}
    }

    fn on_exit(&mut self) {
        self.appearance.leave(&mut self.shared);
    }
}
