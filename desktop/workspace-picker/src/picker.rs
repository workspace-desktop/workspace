//! What the window knows and does. `window` shows it.

use crate::ask::{self, plain, Ask, What};
use crate::folders::{self, Memory, Place};
use crate::list::{merge, By, Entry, Loader, News, Order, Source, Takes};
use crate::look::{Fonts, Look};
use crate::stars::Stars;
use crate::thumbs::Thumbs;
use eframe::egui::{self, Context, Id, Key, Modifiers};
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Keys and clicks count only after this time without any, once the window is there. Somebody
/// who was typing when it opened does not confirm it that way.
pub const QUIET: Duration = Duration::from_millis(400);

type Then = Box<dyn FnOnce(&mut Picker, &Context) + Send>;

enum Message {
    News(News),
    /// The end of a job on a thread, with its number.
    Done(u64, Then),
    Drives(Vec<Place>),
}

/// The text fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Search,
    Path,
    Name,
    NewFolder,
}

impl Field {
    pub fn id(self) -> Id {
        Id::new(match self {
            Field::Search => "search",
            Field::Path => "path",
            Field::Name => "name",
            Field::NewFolder => "new-folder",
        })
    }
}

/// A question in front of the window.
#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    Replace(PathBuf),
    NewFolder(String),
}

pub struct Picker {
    pub ask: Ask,
    pub look: Look,
    fonts: Fonts,
    pub thumbs: Thumbs,
    pub stars: Stars,
    pub places: Vec<Vec<Place>>,
    pub memory: Memory,

    pub source: Source,
    before: Vec<Source>,
    loader: Loader,
    load: u64,
    pub loading: bool,
    /// When the list was asked for.
    pub since: Instant,
    /// Why the folder can't be shown.
    pub wrong: Option<String>,
    files: Vec<Entry>,
    /// The numbers of the files to show.
    view: Vec<u32>,
    stale: bool,
    /// Where the cursor was before the list changed.
    kept: Option<PathBuf>,
    takes: Takes,
    pub order: Order,
    letters: BTreeSet<char>,

    pub chosen: HashSet<PathBuf>,
    /// The place in the view that the arrow keys start from.
    pub cursor: Option<usize>,
    anchor: usize,
    /// Files to choose as soon as they are there.
    awaited: Vec<PathBuf>,
    /// Scroll to the cursor.
    pub reveal: bool,
    /// Files in one row, and rows that fit, as they were last shown.
    pub columns: usize,
    pub page: usize,

    pub query: String,
    pub path: Option<String>,
    pub name: String,
    pub question: Option<Question>,
    /// Something that went wrong, until the next action.
    pub note: Option<String>,
    job: u64,
    pub busy: Option<Instant>,

    quiet: Option<Instant>,
    had_focus: Option<bool>,
    pub grabbed: bool,
    tx: mpsc::Sender<Message>,
    rx: mpsc::Receiver<Message>,
    /// The line for the app. `Some(None)` if the person cancelled.
    pub result: Option<Option<String>>,
}

/// What the window reads before it opens.
pub struct Known {
    memory: Memory,
    places: Vec<Vec<Place>>,
    stars: Stars,
    takes: Takes,
}

impl Known {
    pub fn read(ask: &Ask, memory: Memory) -> Self {
        Self {
            memory,
            places: folders::places(),
            stars: Stars::load(),
            takes: Takes::new(ask.filters.get(ask.filter)),
        }
    }
}

impl Picker {
    pub fn new(ctx: &Context, ask: Ask, known: Known, look: Look, fonts: Fonts) -> Self {
        let (tx, rx) = mpsc::channel();
        let Known {
            memory,
            places,
            stars,
            takes,
        } = known;
        let last = ask
            .folder
            .clone()
            .or_else(|| memory.folder(&ask.app).map(Path::to_owned));
        let beside = ask
            .chosen
            .first()
            .and_then(|path| path.parent())
            .map(Path::to_owned);
        let source = match beside.or(last) {
            Some(folder) => Source::Folder(folder),
            None if matches!(ask.what, What::File | What::Files) => Source::Recent,
            None => Source::Folder(folders::home()),
        };
        let mut picker = Self {
            takes,
            thumbs: Thumbs::new(ctx),
            stars,
            places,
            name: ask.name.clone(),
            awaited: ask.chosen.clone(),
            ask,
            look,
            fonts,
            memory,
            source: source.clone(),
            before: Vec::new(),
            loader: Loader::default(),
            load: 0,
            loading: false,
            since: Instant::now(),
            wrong: None,
            files: Vec::new(),
            view: Vec::new(),
            stale: false,
            kept: None,
            order: Order::default(),
            letters: BTreeSet::new(),
            chosen: HashSet::new(),
            cursor: None,
            anchor: 0,
            reveal: false,
            columns: 1,
            page: 10,
            query: String::new(),
            path: None,
            question: None,
            note: None,
            job: 0,
            busy: None,
            quiet: None,
            had_focus: None,
            grabbed: false,
            tx,
            rx,
            result: None,
        };
        if picker.ask.what == What::Save {
            picker.places[0].retain(|place| place.kind != folders::Kind::Recent);
            select_stem(ctx, &picker.name);
            focus(ctx, Field::Name);
        }
        picker.show(ctx, source);
        picker.letters.extend(
            picker
                .ask
                .title
                .chars()
                .chain(picker.name.chars())
                .filter(|c| !c.is_ascii()),
        );
        picker.watch_drives(ctx);
        picker
    }

    // ---- what there is to see

    pub fn len(&self) -> usize {
        self.view.len()
    }

    pub fn file(&self, at: usize) -> Option<&Entry> {
        self.files.get(*self.view.get(at)? as usize)
    }

    /// Whether the folder has files, but all of them are left out.
    pub fn all_left_out(&self) -> bool {
        self.view.is_empty() && !self.files.is_empty()
    }

    pub fn folder(&self) -> Option<&Path> {
        match &self.source {
            Source::Folder(path) => Some(path),
            _ => None,
        }
    }

    /// The one file that is chosen.
    pub fn single(&self) -> Option<&Entry> {
        let file = self.file(self.cursor?)?;
        (self.chosen.len() == 1 && self.chosen.contains(&file.path)).then_some(file)
    }

    pub fn can_go_back(&self) -> bool {
        !self.before.is_empty()
    }

    /// Whether the button that accepts has something to do.
    pub fn ready(&self) -> bool {
        match self.ask.what {
            What::View => true,
            What::File | What::Files => !self.chosen.is_empty(),
            What::Folder | What::Folders => !self.chosen.is_empty() || self.folder().is_some(),
            What::Save => self.folder().is_some() && !self.name.trim().is_empty(),
            What::SaveInto => self.folder().is_some() || self.chosen.len() == 1,
        }
    }

    // ---- lists

    /// The folder that is shown, once more.
    fn show(&mut self, ctx: &Context, source: Source) {
        let same = self.source == source;
        self.order.by = match (&source, self.order.by) {
            (Source::Recent, by) if !same || by == By::Used => By::Used,
            (_, By::Used) => By::Name,
            (_, by) => by,
        };
        if self.load == 0 && source == Source::Recent {
            self.order.by = By::Used;
        }
        self.source = source.clone();
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        let stars = self
            .stars
            .own
            .iter()
            .chain(&self.stars.filespace)
            .cloned()
            .collect();
        self.load = self.loader.load(source, stars, self.order, move |news| {
            let _ = tx.send(Message::News(news));
            ctx.request_repaint();
        });
        self.loading = true;
        self.since = Instant::now();
        self.wrong = None;
        self.files.clear();
        self.view.clear();
    }

    pub fn go(&mut self, ctx: &Context, source: Source) {
        self.before.push(self.source.clone());
        self.enter(ctx, source);
    }

    fn enter(&mut self, ctx: &Context, source: Source) {
        self.chosen.clear();
        self.awaited.clear();
        self.cursor = None;
        self.query.clear();
        self.path = None;
        self.note = None;
        self.reveal = false;
        self.show(ctx, source);
        if self.ask.what == What::Save {
            focus(ctx, Field::Name);
        } else {
            leave_fields(ctx);
        }
    }

    pub fn back(&mut self, ctx: &Context) {
        if let Some(source) = self.before.pop() {
            self.enter(ctx, source);
        }
    }

    pub fn up(&mut self, ctx: &Context) {
        let Some(here) = self.folder().map(Path::to_owned) else {
            return;
        };
        if let Some(above) = here.parent() {
            self.go(ctx, Source::Folder(above.to_owned()));
            self.awaited = vec![here];
        }
    }

    /// Look again, for example after another program had the keyboard.
    fn again(&mut self, ctx: &Context) {
        self.awaited = self.chosen.iter().cloned().collect();
        self.show(ctx, self.source.clone());
        self.reveal = false;
    }

    pub fn sort(&mut self, by: By) {
        self.order = Order {
            by,
            down: self.order.by == by && !self.order.down,
        };
        let order = self.order;
        self.outdated();
        self.files.sort_by(|a, b| order.compare(a, b));
    }

    pub fn set_filter(&mut self, number: usize) {
        self.ask.filter = number;
        self.takes = Takes::new(self.ask.filters.get(number));
        self.outdated();
    }

    /// Before the list changes: remember the file with the cursor.
    fn outdated(&mut self) {
        if !std::mem::replace(&mut self.stale, true) {
            self.kept = self.at_cursor();
        }
    }

    fn at_cursor(&self) -> Option<PathBuf> {
        Some(self.file(self.cursor?)?.path.clone())
    }

    pub fn search(&mut self, query: &str) {
        self.query = query.to_owned();
        self.refresh();
        self.chosen.clear();
        self.cursor = None;
        if !query.is_empty() && !self.view.is_empty() {
            self.choose(0, Modifiers::NONE);
        }
        self.reveal = true;
    }

    fn refresh(&mut self) {
        let before = if std::mem::take(&mut self.stale) {
            self.kept.take()
        } else {
            self.at_cursor()
        };
        let words: Vec<String> = self
            .query
            .to_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let shown = |file: &Entry| {
            (self.memory.hidden || !file.is_hidden() || self.folder().is_none())
                && (file.is_folder() || !self.ask.what.folders() && self.takes.takes(file))
                && file.matches(&words)
        };
        let mut view = Vec::with_capacity(self.files.len());
        let mut cursor = None;
        // What is not to be seen is not chosen either.
        let mut chosen = HashSet::new();
        for (n, file) in self
            .files
            .iter()
            .enumerate()
            .filter(|(_, file)| shown(file))
        {
            if before.as_ref() == Some(&file.path) {
                cursor = Some(view.len());
            }
            if self.chosen.contains(&file.path) {
                chosen.insert(file.path.clone());
            }
            view.push(n as u32);
        }
        (self.view, self.cursor, self.chosen) = (view, cursor, chosen);
    }

    // ---- choosing

    pub fn choose(&mut self, at: usize, keys: Modifiers) {
        let Some(file) = self.file(at) else { return };
        let (path, name, folder) = (file.path.clone(), file.name.clone(), file.is_folder());
        self.note = None;
        // The person was faster than the drive.
        self.awaited.clear();
        if self.ask.what.several() && keys.shift {
            let from = self.anchor.min(self.len() - 1);
            let range = from.min(at)..=from.max(at);
            self.chosen = range
                .filter_map(|at| self.file(at))
                .map(|file| file.path.clone())
                .collect();
        } else if self.ask.what.several() && keys.command {
            if !self.chosen.remove(&path) {
                self.chosen.insert(path);
            }
            self.anchor = at;
        } else {
            self.chosen = HashSet::from([path]);
            self.anchor = at;
            if self.ask.what == What::Save && !folder {
                self.name = name;
            }
        }
        self.cursor = Some(at);
    }

    fn move_by(&mut self, step: isize, keys: Modifiers) {
        if self.len() == 0 {
            return;
        }
        let last = self.len() as isize - 1;
        let to = match self.cursor {
            Some(at) => (at as isize).saturating_add(step).clamp(0, last),
            None if step == isize::MAX => last,
            None => 0,
        };
        self.choose(
            to as usize,
            Modifiers {
                command: false,
                ctrl: false,
                ..keys
            },
        );
        self.reveal = true;
    }

    fn choose_all(&mut self) {
        if self.ask.what.several() {
            let folders = self.ask.what.folders();
            let files = (0..self.len()).filter_map(|at| self.file(at));
            self.chosen = files
                .filter(|file| file.is_folder() == folders)
                .map(|file| file.path.clone())
                .collect();
        }
    }

    /// Double click, or Enter on a file.
    pub fn open(&mut self, ctx: &Context, at: usize) {
        let Some(file) = self.file(at) else { return };
        if file.is_folder() {
            let path = file.path.clone();
            self.go(ctx, Source::Folder(path));
        } else {
            self.choose(at, Modifiers::NONE);
            self.accept(ctx);
        }
    }

    pub fn accept(&mut self, ctx: &Context) {
        self.note = None;
        if !self.ready() {
            return;
        }
        match self.ask.what {
            What::View => self.result = Some(None),
            What::File | What::Files => {
                let chosen = (0..self.len()).filter_map(|at| self.file(at));
                let chosen: Vec<&Entry> = chosen
                    .filter(|file| self.chosen.contains(&file.path))
                    .collect();
                let files: Vec<PathBuf> = chosen
                    .iter()
                    .filter(|f| !f.is_folder())
                    .map(|f| f.path.clone())
                    .collect();
                match (files.is_empty(), chosen.first()) {
                    (false, _) => self.finish(files),
                    (true, Some(folder)) => self.go(ctx, Source::Folder(folder.path.clone())),
                    _ => {}
                }
            }
            What::Folder | What::Folders => {
                let mut folders: Vec<PathBuf> = self.chosen.iter().cloned().collect();
                folders.sort();
                if folders.is_empty() {
                    folders.extend(self.folder().map(Path::to_owned));
                }
                self.finish(folders);
            }
            What::Save => self.save(ctx),
            What::SaveInto => self.save_into(ctx),
        }
    }

    fn save(&mut self, ctx: &Context) {
        let typed = self.name.trim().to_owned();
        // The name that is shown need not be the exact one, for example without a line break.
        let known = self.single().filter(|file| file.name == typed);
        let known = known.filter(|file| !file.is_folder());
        if known.is_none() && (typed == "~" || typed.contains('/')) {
            return self.go_to(ctx, &typed);
        }
        let name = ask::file_name(OsStr::new(&typed));
        let path = match (known, self.folder(), name) {
            (Some(file), ..) => file.path.clone(),
            (_, Some(folder), Some(name)) => folder.join(name),
            _ => {
                self.note = Some("A file can't have this name.".into());
                return;
            }
        };
        self.run(ctx, move || {
            let there = path.symlink_metadata().is_ok();
            if path.is_dir() {
                return Box::new(|picker, _| {
                    picker.note = Some("There is a folder with this name.".into());
                });
            }
            let wrong = may_write(if there {
                &path
            } else {
                path.parent().unwrap_or(&path)
            });
            Box::new(move |picker, _| match wrong {
                Some(wrong) => picker.note = Some(wrong),
                None if there => picker.ask_first(Question::Replace(path)),
                None => picker.finish(vec![path]),
            })
        });
    }

    fn save_into(&mut self, ctx: &Context) {
        let chosen = self.chosen.iter().next().cloned();
        let Some(folder) = chosen.or_else(|| self.folder().map(Path::to_owned)) else {
            return;
        };
        let files = self.ask.files.clone();
        self.run(ctx, move || {
            let wrong = may_write(&folder);
            // Two files of the same name get different ones, and none is replaced.
            let paths = ask::free_names(&folder, &files, |path| path.symlink_metadata().is_ok());
            Box::new(move |picker, _| match wrong {
                Some(wrong) => picker.note = Some(wrong),
                None => picker.finish(paths),
            })
        });
    }

    pub fn replace(&mut self) {
        if let Some(Question::Replace(path)) = self.question.take() {
            self.finish(vec![path]);
        }
    }

    fn ask_first(&mut self, question: Question) {
        self.question = Some(question);
        self.quiet = Some(Instant::now() + QUIET);
    }

    fn finish(&mut self, paths: Vec<PathBuf>) {
        let folder = match self.ask.what {
            What::Folder | What::Folders | What::SaveInto => self.folder().map(Path::to_owned),
            _ => paths
                .first()
                .and_then(|path| path.parent())
                .map(Path::to_owned),
        };
        // Without a name, apps would share a folder.
        if let Some(folder) = folder.filter(|_| !self.ask.app.is_empty()) {
            self.memory.set_folder(&self.ask.app, &folder);
        }
        self.result = Some(Some(self.ask.answer(&paths)));
    }

    // ---- other actions

    /// Do `work` on a thread, because a drive can take long to answer or never do.
    fn run(&mut self, ctx: &Context, work: impl FnOnce() -> Then + Send + 'static) {
        self.job += 1;
        self.busy = Some(Instant::now());
        let (job, tx, ctx) = (self.job, self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Message::Done(job, work()));
            ctx.request_repaint();
        });
    }

    /// Follow a path that was typed.
    pub fn go_to(&mut self, ctx: &Context, typed: &str) {
        let path = self.full(typed);
        let saves = self.ask.what == What::Save;
        self.run(ctx, move || {
            let folder = path.is_dir();
            let there = folder || path.exists();
            let above = path
                .parent()
                .filter(|above| above.is_dir())
                .map(Path::to_owned);
            Box::new(move |picker, ctx| match above {
                _ if folder => picker.go(ctx, Source::Folder(path)),
                Some(above) if saves => {
                    picker.go(ctx, Source::Folder(above));
                    picker.name =
                        plain(&path.file_name().unwrap_or_default().to_string_lossy(), 255);
                }
                Some(_) if there && matches!(picker.ask.what, What::File | What::Files) => {
                    picker.finish(vec![path])
                }
                Some(above) if there => {
                    picker.go(ctx, Source::Folder(above));
                    picker.awaited = vec![path];
                }
                _ => picker.note = Some("There is no such file or folder.".into()),
            })
        });
    }

    fn full(&self, typed: &str) -> PathBuf {
        let typed = typed.trim();
        if typed.starts_with("file:") {
            return folders::path_of(typed).unwrap_or_default();
        }
        let base = self.folder().map_or_else(folders::home, Path::to_owned);
        folders::tidy(&match typed.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                folders::home().join(rest.trim_start_matches('/'))
            }
            _ => base.join(typed),
        })
    }

    /// Tab in the path field: add what is certain.
    fn complete(&mut self, ctx: &Context) {
        let Some(typed) = self.path.clone() else {
            return;
        };
        let (shown, start) = typed.rsplit_once('/').unwrap_or(("", &typed));
        let (shown, start) = (
            if typed.contains('/') {
                format!("{shown}/")
            } else {
                String::new()
            },
            start.to_owned(),
        );
        let folder = self.full(if shown.is_empty() { "." } else { &shown });
        self.run(ctx, move || {
            let mut names: Vec<String> = Vec::new();
            for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with(&start) && (!start.is_empty() || !name.starts_with('.')) {
                    names.push(name);
                }
            }
            let mut common = names.first().cloned().unwrap_or_default();
            for name in &names {
                while !name.starts_with(&common) {
                    common.pop();
                }
            }
            if names.len() == 1 && folder.join(&common).is_dir() {
                common.push('/');
            }
            Box::new(move |picker, ctx| {
                if common.len() > start.len() && picker.path.as_ref() == Some(&typed) {
                    let text = shown + &common;
                    place_cursor(ctx, Field::Path, text.chars().count(), text.chars().count());
                    picker.path = Some(text);
                }
            })
        });
    }

    pub fn type_path(&mut self, ctx: &Context, start: Option<&str>) {
        let here = self.folder().map(|path| {
            let path = path.to_string_lossy();
            if path.ends_with('/') {
                path.into_owned()
            } else {
                format!("{path}/")
            }
        });
        let text = start.map(str::to_owned).or(here).unwrap_or_default();
        place_cursor(ctx, Field::Path, text.chars().count(), text.chars().count());
        self.path = Some(text);
        focus(ctx, Field::Path);
    }

    pub fn ask_new_folder(&mut self, ctx: &Context) {
        if self.ask.what.saves() || self.ask.what.folders() {
            self.question = Some(Question::NewFolder(String::new()));
            focus(ctx, Field::NewFolder);
        }
    }

    pub fn make_folder(&mut self, ctx: &Context) {
        let Some(Question::NewFolder(name)) = &self.question else {
            return;
        };
        let name = ask::file_name(OsStr::new(name.trim()));
        let (Some(folder), Some(name)) = (self.folder(), name) else {
            return;
        };
        let path = folder.join(name);
        self.run(ctx, move || {
            let made = std::fs::create_dir(&path);
            Box::new(move |picker, ctx| {
                picker.question = None;
                match made {
                    Ok(()) => picker.go(ctx, Source::Folder(path)),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                        picker.note = Some("There is something with this name already.".into());
                    }
                    Err(_) => picker.note = Some("The folder can't be made here.".into()),
                }
            })
        });
    }

    /// Give a file its star, or take it.
    pub fn star(&mut self, ctx: &Context, path: &Path) {
        if self.stars.filespace.iter().any(|star| star == path) {
            self.note = Some("This star is from Filespace. Take it away there.".into());
            return;
        }
        let on = !self.stars.has(path);
        // Seen at once, written on a thread.
        if on {
            self.stars.own.push(path.to_owned());
        } else {
            self.stars.own.retain(|star| star != path);
        }
        let (mut stars, path) = (self.stars.clone(), path.to_owned());
        self.run(ctx, move || {
            let written = stars.set(&path, on);
            Box::new(move |picker, _| {
                if written.is_err() {
                    picker.note = Some("The star can't be saved.".into());
                }
                picker.stars = stars;
            })
        });
    }

    fn watch_drives(&self, ctx: &Context) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            use std::os::fd::AsRawFd;
            let Ok(file) = std::fs::File::open("/proc/self/mountinfo") else {
                return;
            };
            let mut poll = libc::pollfd {
                fd: file.as_raw_fd(),
                events: libc::POLLPRI,
                revents: 0,
            };
            // SAFETY: one valid entry, and the file is open for as long as this runs.
            while unsafe { libc::poll(&mut poll, 1, -1) } > 0 {
                if tx.send(Message::Drives(folders::drives())).is_err() {
                    return;
                }
                ctx.request_repaint();
                // Something that mounts all the time must not keep the window busy.
                std::thread::sleep(Duration::from_millis(500));
            }
        });
    }

    // ---- each frame

    /// Before egui sees them: leave out keys and clicks that come too early.
    pub fn filter_input(&mut self, input: &mut egui::RawInput) {
        use egui::Event;
        let now = Instant::now();
        input.events.retain(|event| {
            let press = match event {
                Event::Key { pressed, .. } | Event::PointerButton { pressed, .. } => *pressed,
                Event::Text(_) | Event::Paste(_) | Event::Cut | Event::Copy | Event::Ime(_) => true,
                _ => false,
            };
            if !press {
                return true;
            }
            match self.quiet {
                Some(until) if now >= until => true,
                _ => {
                    self.quiet = self.quiet.map(|_| now + QUIET);
                    false
                }
            }
        });
        if std::mem::take(&mut self.grabbed) {
            // The desktop moves the window from here on, and egui never hears of the release.
            input.events.push(Event::PointerButton {
                pos: egui::Pos2::ZERO,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::NONE,
            });
        }
    }

    /// The window has been on the screen.
    pub fn shown(&mut self) {
        self.quiet.get_or_insert_with(|| Instant::now() + QUIET);
    }

    pub fn update(&mut self, ctx: &Context) {
        let focused = ctx.input(|input| input.viewport().focused.unwrap_or(false));
        match self.had_focus {
            // Somebody may be typing still.
            None if focused => {
                self.quiet = self.quiet.map(|until| until.max(Instant::now() + QUIET))
            }
            // Another program may have changed something.
            Some(false) if focused => self.again(ctx),
            _ => {}
        }
        if focused || self.had_focus.is_some() {
            self.had_focus = Some(focused);
        }

        while let Ok(message) = self.rx.try_recv() {
            match message {
                Message::News(news) => self.hear(ctx, news),
                Message::Done(job, then) if job == self.job => {
                    self.busy = None;
                    then(self, ctx);
                }
                Message::Done(..) => {}
                Message::Drives(drives) => self.places[2] = drives,
            }
        }
        if self.stale {
            self.refresh();
            self.choose_awaited();
        }
        if self.fonts.ready(ctx) {
            // egui has the new font from the next frame on.
            ctx.request_repaint();
        } else {
            self.fonts.need(ctx, &mut self.letters);
        }
        self.keys(ctx);
    }

    fn hear(&mut self, ctx: &Context, news: News) {
        match news {
            News::Files {
                load,
                files,
                letters,
            } if load == self.load => {
                self.outdated();
                merge(&mut self.files, files, self.order);
                self.letters.extend(letters);
            }
            News::End { load, wrong } if load == self.load => {
                self.loading = false;
                self.wrong = wrong;
                if self.wrong.is_some() && load == 1 && self.ask.what != What::View {
                    // What the app proposed, or the last folder, is gone.
                    return self.enter(ctx, Source::Folder(folders::home()));
                }
                self.outdated();
            }
            _ => {}
        }
    }

    /// Choose the files that were waited for, as soon as all of them are there.
    fn choose_awaited(&mut self) {
        let awaited: HashSet<&Path> = self.awaited.iter().map(PathBuf::as_path).collect();
        if awaited.is_empty() {
            return;
        }
        let is_one = |at: &usize| self.file(*at).is_some_and(|f| awaited.contains(&*f.path));
        let found: Vec<usize> = (0..self.len()).filter(is_one).collect();
        if self.loading && found.len() < awaited.len() {
            return;
        }
        let paths = found.iter().filter_map(|at| self.file(*at));
        let paths: Vec<PathBuf> = paths.map(|file| file.path.clone()).collect();
        self.awaited.clear();
        let Some(first) = found.first() else { return };
        let name = self.name.clone();
        self.choose(*first, Modifiers::NONE);
        self.name = name;
        if self.ask.what.several() || self.ask.what == What::View {
            self.chosen.extend(paths);
        }
        self.reveal = true;
    }

    // ---- the keyboard

    fn keys(&mut self, ctx: &Context) {
        if egui::Popup::is_any_open(ctx) {
            return;
        }
        let at = ctx.memory(|memory| memory.focused());
        let fields = [Field::Search, Field::Path, Field::Name, Field::NewFolder];
        let field = fields.into_iter().find(|field| at == Some(field.id()));
        // A button that Tab went to. Enter and Space are for that.
        let button = at.is_some() && field.is_none();
        if let Some(question) = &self.question {
            let (escape, enter) = ctx.input(|input| {
                let once = |wanted: Key| {
                    let is_it = |event: &egui::Event| matches!(event, egui::Event::Key { key, pressed: true, repeat: false, .. } if *key == wanted);
                    input.events.iter().any(is_it)
                };
                (once(Key::Escape), once(Key::Enter))
            });
            let new_folder = matches!(question, Question::NewFolder(_));
            if escape {
                self.question = None;
                if self.ask.what == What::Save {
                    focus(ctx, Field::Name);
                }
            } else if enter && new_folder && !button {
                self.make_folder(ctx);
            }
            return;
        }
        let mut pressed = Vec::new();
        let mut typed = String::new();
        ctx.input_mut(|input| {
            input.events.retain(|event| match event {
                egui::Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } => {
                    let ours = ours(*key, *modifiers, field, button);
                    if ours {
                        pressed.push((*key, *modifiers, *repeat));
                    }
                    !ours
                }
                egui::Event::Text(text) if field.is_none() && !button => {
                    typed.push_str(text);
                    false
                }
                _ => true,
            });
        });
        for (key, keys, repeat) in pressed {
            self.press(ctx, key, keys, repeat, field);
        }
        if typed.starts_with(['/', '~']) && self.query.is_empty() {
            self.type_path(ctx, Some(&typed));
        } else if !typed.trim().is_empty() {
            let query = format!("{}{typed}", self.query);
            place_cursor(
                ctx,
                Field::Search,
                query.chars().count(),
                query.chars().count(),
            );
            self.search(&query);
            focus(ctx, Field::Search);
        }
    }

    fn press(
        &mut self,
        ctx: &Context,
        key: Key,
        keys: Modifiers,
        repeat: bool,
        field: Option<Field>,
    ) {
        let columns = if self.memory.icons {
            self.columns.max(1) as isize
        } else {
            1
        };
        let page = self.page.max(1) as isize * columns;
        match key {
            // A key that is held down must not go through one question after the other.
            Key::Escape | Key::Enter if repeat => {}
            Key::Escape if self.path.is_some() => {
                self.path = None;
                leave_fields(ctx);
            }
            Key::Escape if !self.query.is_empty() => {
                self.search("");
                leave_fields(ctx);
            }
            Key::Escape => self.result = Some(None),
            Key::Enter if field == Some(Field::Path) => {
                if let Some(path) = self.path.clone() {
                    self.go_to(ctx, &path);
                }
            }
            Key::Enter => match self
                .single()
                .filter(|file| file.is_folder())
                .and(self.cursor)
            {
                // "Open" for a folder is to go into it, unless Ctrl says that it is the answer.
                Some(at) if !keys.command => self.open(ctx, at),
                _ => self.accept(ctx),
            },
            Key::Tab => self.complete(ctx),
            Key::ArrowUp if keys.alt => self.up(ctx),
            Key::ArrowLeft if keys.alt => self.back(ctx),
            Key::ArrowUp => self.move_by(-columns, keys),
            Key::ArrowDown if self.cursor.is_none() => self.move_by(0, keys),
            Key::ArrowDown => self.move_by(columns, keys),
            Key::ArrowLeft => self.move_by(-1, keys),
            Key::ArrowRight => self.move_by(1, keys),
            Key::PageUp => self.move_by(-page, keys),
            Key::PageDown => self.move_by(page, keys),
            Key::Home => self.move_by(-(isize::MAX / 2), keys),
            Key::End => self.move_by(isize::MAX, keys),
            Key::Backspace => self.up(ctx),
            Key::A => self.choose_all(),
            Key::D => {
                if let Some(path) = self.single().map(|file| file.path.clone()) {
                    self.star(ctx, &path);
                }
            }
            Key::F => focus(ctx, Field::Search),
            Key::H => {
                self.memory.hidden = !self.memory.hidden;
                self.outdated();
            }
            Key::L => self.type_path(ctx, None),
            Key::N => self.ask_new_folder(ctx),
            Key::Num1 => self.memory.icons = false,
            Key::Num2 => self.memory.icons = true,
            _ => {}
        }
    }
}

/// Whether the window itself takes this key, and not the field or button that has the keyboard.
fn ours(key: Key, keys: Modifiers, field: Option<Field>, button: bool) -> bool {
    let free = field.is_none();
    match key {
        Key::Escape | Key::ArrowUp | Key::ArrowDown | Key::PageUp | Key::PageDown => true,
        Key::Enter => !button,
        Key::ArrowLeft => keys.alt || free,
        Key::ArrowRight | Key::Home | Key::End | Key::Backspace => free,
        Key::A => keys.command && free,
        Key::Tab => field == Some(Field::Path) && !keys.shift,
        Key::N => keys.command && keys.shift,
        Key::D | Key::F | Key::H | Key::L | Key::Num1 | Key::Num2 => keys.command,
        _ => false,
    }
}

fn may_write(path: &Path) -> Option<String> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: a text that ends with a zero, which `access` only reads.
    if unsafe { libc::access(path.as_ptr(), libc::W_OK) } == 0 {
        return None;
    }
    Some(match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::EROFS) => "Nothing can be saved on this drive.".into(),
        Some(libc::ENOENT) => "This folder is gone.".into(),
        _ => "You are not allowed to save here.".into(),
    })
}

pub fn focus(ctx: &Context, field: Field) {
    ctx.memory_mut(|memory| memory.request_focus(field.id()));
}

fn leave_fields(ctx: &Context) {
    ctx.memory_mut(|memory| {
        if let Some(id) = memory.focused() {
            memory.surrender_focus(id);
        }
    });
}

/// Mark the letters from `from` to `to` in a field, or put the cursor there.
fn place_cursor(ctx: &Context, field: Field, from: usize, to: usize) {
    use egui::text::{CCursor, CCursorRange};
    let mut state = egui::text_edit::TextEditState::default();
    state.cursor.set_char_range(Some(CCursorRange::two(
        CCursor::new(from),
        CCursor::new(to),
    )));
    state.store(ctx, field.id());
}

/// The name without its end, ready to be typed over.
fn select_stem(ctx: &Context, name: &str) {
    let stem = Path::new(name)
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy();
    place_cursor(ctx, Field::Name, 0, stem.chars().count());
}

// The whole window without a screen: keys and clicks go in, the line for the app comes out.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::{any, family};
    use eframe::egui::{vec2, Event, RawInput, Rect};
    use serde_json::{json, Value};

    struct Desk {
        ctx: Context,
        picker: Picker,
        folder: PathBuf,
    }

    impl Desk {
        /// A window for `call` in a folder with these files. A name that ends with "/" is a folder.
        fn new(test: &str, files: &[&str], call: Value) -> Self {
            let folder = std::env::temp_dir().join(format!("picker-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir_all(&folder).unwrap();
            for file in files {
                match file.strip_suffix('/') {
                    Some(name) => std::fs::create_dir_all(folder.join(name)).unwrap(),
                    None => std::fs::write(folder.join(file), "x").unwrap(),
                }
            }
            let mut call = call;
            call["folder"] = json!(crate::folders::address_of(&folder));
            let ask = Ask::read(&call.to_string()).unwrap();
            let ctx = Context::default();
            let known = Known::read(&ask, Memory::load());
            let look = Look::new(&ask.look);
            look.apply(&ctx);
            let fonts = Fonts::new(&ctx, family("sans").or_else(any).expect("a font"));
            let mut desk = Self {
                picker: Picker::new(&ctx, ask, known, look, fonts),
                ctx,
                folder,
            };
            desk.picker.memory.icons = false;
            desk.picker.memory.hidden = false;
            desk.frame(vec![]);
            desk.until(|picker| !picker.loading);
            desk
        }

        /// Past the time in which the window takes no keys.
        fn ready(test: &str, files: &[&str], call: Value) -> Self {
            let mut desk = Self::new(test, files, call);
            std::thread::sleep(QUIET);
            desk.frame(vec![]);
            desk
        }

        fn frame(&mut self, events: Vec<Event>) {
            let mut input = RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 600.0))),
                events,
                ..Default::default()
            };
            self.picker.filter_input(&mut input);
            let picker = &mut self.picker;
            let _ = self.ctx.run_ui(input, |ui| {
                let ctx = ui.ctx().clone();
                picker.update(&ctx);
                picker.draw(ui);
                picker.shown();
            });
        }

        fn until(&mut self, done: impl Fn(&Picker) -> bool) {
            let end = Instant::now() + Duration::from_secs(5);
            while !done(&self.picker) {
                assert!(Instant::now() < end, "nothing happened");
                self.frame(vec![]);
                std::thread::sleep(Duration::from_millis(2));
            }
            self.frame(vec![]);
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            for pressed in [true, false] {
                self.frame(vec![Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers,
                }]);
            }
        }

        fn press(&mut self, key: Key) {
            self.key(key, Modifiers::NONE);
        }

        fn type_in(&mut self, text: &str) {
            self.frame(vec![Event::Text(text.into())]);
            self.frame(vec![]);
        }

        /// The names that the app gets, once there is an answer.
        fn answer(&mut self) -> Option<Vec<String>> {
            self.until(|picker| picker.result.is_some());
            let line = self.picker.result.take().unwrap()?;
            let answer: Value = serde_json::from_str(&line).unwrap();
            let uris = answer["uris"].as_array().unwrap().iter();
            let paths = uris.map(|uri| crate::folders::path_of(uri.as_str().unwrap()).unwrap());
            let name = |path: PathBuf| match path.strip_prefix(&self.folder) {
                Ok(path) => path.to_string_lossy().into_owned(),
                Err(_) => path.to_string_lossy().into_owned(),
            };
            Some(paths.map(name).collect())
        }

        fn asked(&self) -> bool {
            self.picker.result.is_some() || self.picker.busy.is_some()
        }

        fn names(&self) -> Vec<String> {
            let files = (0..self.picker.len()).filter_map(|at| self.picker.file(at));
            files
                .map(|file| {
                    file.path
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        }
    }

    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    #[test]
    fn keys_that_were_meant_for_another_window_do_nothing() {
        let mut desk = Desk::new("early", &["a.txt"], json!({"what": "open"}));
        desk.picker.choose(0, Modifiers::NONE);
        desk.press(Key::Enter);
        assert!(!desk.asked());
        // Each key starts the wait again: somebody is typing.
        std::thread::sleep(QUIET * 2 / 3);
        desk.press(Key::Enter);
        std::thread::sleep(QUIET * 2 / 3);
        desk.press(Key::Enter);
        assert!(!desk.asked());
        std::thread::sleep(QUIET);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["a.txt"]);
    }

    #[test]
    fn typing_searches_and_enter_opens() {
        let files = ["alpha.txt", "beta.txt", "beta.png", "sub/", "sub/in.txt"];
        let mut desk = Desk::ready("search", &files, json!({"what": "open"}));
        assert_eq!(desk.names(), ["sub", "alpha.txt", "beta.png", "beta.txt"]);
        // Nothing is chosen, so Enter has nothing to answer.
        desk.press(Key::Enter);
        assert!(!desk.asked());
        desk.type_in("bet");
        assert_eq!(desk.names(), ["beta.png", "beta.txt"]);
        // The first Escape ends the search, not the window.
        desk.press(Key::Escape);
        assert_eq!((desk.names().len(), desk.asked()), (4, false));
        desk.press(Key::ArrowDown);
        desk.press(Key::Enter);
        let sub = desk.folder.join("sub");
        desk.until(|picker| picker.folder() == Some(&sub) && !picker.loading);
        assert_eq!(desk.names(), ["in.txt"]);
        assert!(desk.picker.can_go_back());
        desk.press(Key::ArrowDown);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["sub/in.txt"]);
    }

    #[test]
    fn escape_cancels() {
        let mut desk = Desk::ready("escape", &["a"], json!({"what": "open"}));
        desk.picker.choose(0, Modifiers::NONE);
        desk.press(Key::Escape);
        assert_eq!(desk.answer(), None);
    }

    #[test]
    fn several_files_only_when_the_app_wants_them() {
        let files = ["a", "b", "c", ".hidden"];
        let mut desk = Desk::ready("one", &files, json!({"what": "open"}));
        desk.key(Key::A, Modifiers::COMMAND);
        desk.picker.choose(0, Modifiers::NONE);
        desk.picker.choose(2, Modifiers::COMMAND);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["c"]);

        let several = json!({"what": "open", "several": true});
        let mut desk = Desk::ready("several", &files, several);
        desk.press(Key::ArrowDown);
        desk.key(Key::ArrowDown, Modifiers::SHIFT);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["a", "b"]);
        desk.key(Key::A, Modifiers::COMMAND);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["a", "b", "c"]);
        desk.key(Key::H, Modifiers::COMMAND);
        assert_eq!(desk.names().len(), 4);
    }

    #[test]
    fn a_folder() {
        let call = json!({"what": "open", "folders": true});
        let mut desk = Desk::ready("folder", &["sub/", "file"], call);
        assert_eq!(desk.names(), ["sub"]);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), [""], "the folder that is shown");
        desk.press(Key::ArrowDown);
        desk.key(Key::Enter, Modifiers::COMMAND);
        assert_eq!(desk.answer().unwrap(), ["sub"]);
    }

    #[test]
    fn a_typed_path() {
        let mut desk = Desk::ready("path", &["sub/", "sub/x.txt"], json!({"what": "open"}));
        let path = desk.folder.join("sub/x.txt");
        desk.type_in("/");
        assert_eq!(desk.picker.path.as_deref(), Some("/"));
        desk.picker.path = Some(path.to_string_lossy().into_owned());
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["sub/x.txt"]);
        desk.key(Key::L, Modifiers::COMMAND);
        desk.picker.path = Some("/there/is/nothing".into());
        desk.press(Key::Enter);
        desk.until(|picker| picker.note.is_some());
        assert!(desk.picker.result.is_none());
    }

    #[test]
    fn saving() {
        let call = json!({"what": "save", "name": "new.txt"});
        let mut desk = Desk::ready("save", &["old.txt", "sub/"], call);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["new.txt"]);
        // The name is the field with the keyboard, and only the part before the ending is marked.
        desk.type_in("other");
        assert_eq!(desk.picker.name, "other.txt");
        for wrong in ["", "..", "."] {
            desk.picker.name = wrong.into();
            desk.press(Key::Enter);
            assert!(!desk.asked(), "{wrong}");
        }
        desk.picker.name = "sub".into();
        desk.press(Key::Enter);
        desk.until(|picker| picker.note.is_some());
        assert!(desk.picker.result.is_none(), "a folder is not replaced");
    }

    #[test]
    fn a_file_is_replaced_only_after_the_question() {
        let call = json!({"what": "save", "name": "old.txt"});
        let mut desk = Desk::ready("replace", &["old.txt"], call);
        let path = desk.folder.join("old.txt");
        desk.press(Key::Enter);
        desk.until(|picker| picker.question.is_some());
        assert_eq!(desk.picker.question, Some(Question::Replace(path)));
        // Neither a second Enter at once nor one a moment later says yes.
        desk.press(Key::Enter);
        std::thread::sleep(QUIET);
        desk.press(Key::Enter);
        assert!(desk.picker.question.is_some() && !desk.asked());
        desk.press(Key::Escape);
        assert!(desk.picker.question.is_none() && !desk.asked());
        desk.press(Key::Enter);
        desk.until(|picker| picker.question.is_some());
        std::thread::sleep(QUIET);
        desk.frame(vec![]);
        desk.picker.replace();
        assert_eq!(desk.answer().unwrap(), ["old.txt"]);
    }

    #[test]
    fn a_name_is_the_exact_one() {
        // The window shows one space where this file has two.
        let mut desk = Desk::ready("exact", &["a  b.txt"], json!({"what": "save"}));
        desk.picker.choose(0, Modifiers::NONE);
        assert_eq!(desk.picker.name, "a b.txt");
        desk.press(Key::Enter);
        desk.until(|picker| picker.question.is_some());
        let path = desk.folder.join("a  b.txt");
        assert_eq!(desk.picker.question, Some(Question::Replace(path)));
        // Only `~` alone and `~/` are the home folder.
        let call = json!({"what": "save", "name": "~notes.txt"});
        let mut desk = Desk::ready("tilde", &[], call);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["~notes.txt"]);
    }

    #[test]
    fn the_choice_and_the_cursor_stay_on_their_files() {
        let call = json!({"what": "open", "several": true});
        let mut desk = Desk::ready("stay", &["a", "b", "c", "d"], call);
        let at = |desk: &Desk| {
            let picker = &desk.picker;
            picker.file(picker.cursor.unwrap()).unwrap().name.clone()
        };
        desk.picker.choose(1, Modifiers::NONE);
        desk.picker.choose(3, Modifiers::COMMAND);
        desk.picker.choose(0, Modifiers::COMMAND);
        assert_eq!(at(&desk), "a");
        desk.picker.sort(By::Name);
        desk.frame(vec![]);
        assert_eq!((at(&desk), desk.picker.chosen.len()), ("a".into(), 3));
        assert_eq!(desk.picker.cursor, Some(3));
        // Another program had the keyboard, and one of the files is gone.
        std::fs::remove_file(desk.folder.join("d")).unwrap();
        let ctx = desk.ctx.clone();
        desk.picker.again(&ctx);
        desk.until(|picker| !picker.loading);
        let mut chosen: Vec<_> = desk.picker.chosen.iter().collect();
        chosen.sort();
        assert_eq!(chosen, [&desk.folder.join("a"), &desk.folder.join("b")]);
    }

    #[test]
    fn several_files_to_save_replace_nothing() {
        let call = json!({"what": "save-into", "files": ["a.txt", "b.txt"]});
        let mut desk = Desk::ready("into", &["a.txt"], call);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["a (1).txt", "b.txt"]);
    }

    #[test]
    fn a_new_folder() {
        let mut desk = Desk::ready("make", &["taken/"], json!({"what": "save", "name": "x"}));
        desk.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        desk.type_in("made");
        desk.press(Key::Enter);
        let made = desk.folder.join("made");
        desk.until(|picker| picker.folder() == Some(&made) && !picker.loading);
        assert!(made.is_dir());
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["made/x"]);
    }

    #[test]
    fn a_folder_that_cannot_be_read_says_so() {
        let mut desk = Desk::ready("gone", &["a"], json!({"what": "open"}));
        let ctx = desk.ctx.clone();
        desk.picker
            .go(&ctx, Source::Folder(Path::new("/there/is/nothing").into()));
        desk.until(|picker| !picker.loading);
        assert!(desk.picker.wrong.is_some());
        // The way back is open.
        desk.key(Key::ArrowLeft, Modifiers::ALT);
        desk.until(|picker| !picker.loading);
        assert_eq!(desk.names(), ["a"]);
    }
}
