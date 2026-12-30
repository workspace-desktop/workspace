//! What the window knows and does. `window` shows it.

use crate::ask::{self, plain, Ask, What};
use crate::folders::{self, Memory, Place};
use crate::list::{merge, By, Entry, Loader, News, Order, Source, Takes, STEPS};
use crate::look::{Fonts, Look};
use crate::stars::Stars;
use crate::thumbs::Thumbs;
use eframe::egui::{self, Context, Id, Key, Modifiers};
use std::collections::{BTreeSet, HashSet};
use std::ffi::OsStr;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Keys and clicks count only after this time without any, once the window is there. Somebody
/// who was typing when it opened does not confirm it that way.
const QUIET: Duration = Duration::from_millis(400);

type Then = Box<dyn FnOnce(&mut Picker, &Context) + Send>;

enum Message {
    News(News),
    /// The end of a job on a thread, with its number.
    Done(u64, Then),
    /// The stars as they are in the file after one was given or taken, and whether that worked.
    Stars(Stars, bool),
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
    Replace {
        path: PathBuf,
        /// It is a link that leads nowhere, so there is nothing to lose.
        dead_link: bool,
    },
    NewFolder(String),
}

/// How a person accepts.
#[derive(Clone, Copy, Debug)]
pub enum Way {
    /// Also a double click on a file.
    Button,
    /// With the keyboard in this field, and whether Ctrl is held.
    Enter(Option<Field>, bool),
}

/// What accepting does.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Nothing,
    /// The window was only there to look.
    Close,
    /// Follow a path that was typed.
    Follow(PathBuf),
    /// Go into a folder of the list.
    Open(PathBuf),
    /// The app gets all that is chosen.
    Chosen,
    /// The app gets the folder that is shown.
    Shown(PathBuf),
    /// Save under the name in the field, in this folder.
    Save(PathBuf),
    SaveInto(PathBuf),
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
    /// Recent is shown because nobody said where to start, and nothing in it fits so far.
    unsure: bool,
    /// Where the cursor was before the list changed.
    kept: Option<PathBuf>,
    takes: Takes,
    pub order: Order,
    letters: BTreeSet<char>,

    pub chosen: HashSet<PathBuf>,
    /// The place in the view that the arrow keys start from.
    pub cursor: Option<usize>,
    /// The file that Shift chooses from.
    anchor: Option<PathBuf>,
    /// The file that was clicked last, and when.
    pub clicked: Option<(PathBuf, f64)>,
    /// The keys that were held when the mouse button went down.
    pub held_keys: Modifiers,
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
    /// A question has just closed.
    closed: bool,
    /// Something that went wrong, until the next action.
    pub note: Option<String>,
    job: u64,
    /// The last job that the path field asked for.
    path_job: u64,
    pub busy: Option<Instant>,
    /// One thread writes the stars, so that quick clicks stay in their order.
    star_writer: Option<mpsc::Sender<(PathBuf, bool)>>,
    stars_on_the_way: usize,

    quiet: Option<Instant>,
    /// Input for the next frame.
    held: Vec<egui::Event>,
    had_focus: Option<bool>,
    pub grabbed: bool,
    /// Frames that have been drawn, up to two.
    pub drawn: u8,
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
        let loader = Loader::new(ask.recent_since.clone());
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
            unsure: source == Source::Recent,
            source: source.clone(),
            before: Vec::new(),
            loader,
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
            anchor: None,
            clicked: None,
            held_keys: Modifiers::NONE,
            reveal: false,
            columns: 1,
            page: 10,
            query: String::new(),
            path: None,
            question: None,
            closed: false,
            note: None,
            job: 0,
            path_job: 0,
            busy: None,
            star_writer: None,
            stars_on_the_way: 0,
            quiet: None,
            held: Vec::new(),
            had_focus: None,
            grabbed: false,
            drawn: 0,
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

    /// The one file that is chosen. The cursor can be on another one, which somebody took back.
    pub fn single(&self) -> Option<&Entry> {
        let path = self
            .chosen
            .iter()
            .next()
            .filter(|_| self.chosen.len() == 1)?;
        let is_it = |file: &&Entry| file.path.as_os_str() == path.as_os_str();
        let at_cursor = self.cursor.and_then(|at| self.file(at)).filter(is_it);
        at_cursor.or_else(|| (0..self.len()).filter_map(|at| self.file(at)).find(is_it))
    }

    pub fn can_go_back(&self) -> bool {
        !self.before.is_empty()
    }

    /// Whether the button that accepts has something to do.
    pub fn ready(&self) -> bool {
        self.next(Way::Button) != Next::Nothing
    }

    /// What accepting does now. Only this decides it, so that the app gets what the window shows
    /// as chosen, whichever way somebody accepts.
    fn next(&self, way: Way) -> Next {
        let what = self.ask.what;
        let (field, into) = match way {
            Way::Button => (None, false),
            Way::Enter(field, command) => (field, !command),
        };
        if self.question.is_some() {
            return Next::Nothing;
        }
        if what == What::View && matches!(way, Way::Button) {
            return Next::Close;
        }
        if let Some(typed) = &self.path {
            if typed.trim().is_empty() {
                return Next::Nothing;
            }
            let path = self.full(typed);
            if field == Some(Field::Path) || self.folder() != Some(&path) {
                return Next::Follow(path);
            }
        }
        // Before all chosen files are there again, the app would get only some of them, or the
        // folder that is shown.
        let missing = match what {
            What::View => false,
            What::Save => self.awaited.iter().any(|path| self.chosen.contains(path)),
            _ => !self.awaited.is_empty(),
        };
        if missing {
            return Next::Nothing;
        }
        // Enter goes into a folder, unless Ctrl says that it is the answer. Where no folder can be
        // the answer, the button goes into it too.
        let into = into || matches!(what, What::File | What::Files | What::Save);
        if let Some(folder) = self.single().filter(|file| into && file.is_folder()) {
            return Next::Open(folder.path.clone());
        }
        // Somebody who searches wants something from the list, and not the folder around it.
        let searches = field == Some(Field::Search) || !self.query.trim().is_empty();
        let shown = self.folder().map(Path::to_owned);
        let next = match what {
            What::View => Some(Next::Close),
            What::File | What::Files | What::Folder | What::Folders if !self.chosen.is_empty() => {
                Some(Next::Chosen)
            }
            What::File | What::Files => None,
            What::Folder | What::Folders => shown.filter(|_| !searches).map(Next::Shown),
            // The name is not from the list, so it also counts while the list shows results.
            What::Save if field == Some(Field::Search) && self.chosen.is_empty() => None,
            What::Save if self.name.trim().is_empty() => None,
            // Starred and Recent are no folders. There it is the one of the chosen file.
            What::Save => shown
                .or_else(|| Some(self.single()?.path.parent()?.to_owned()))
                .map(Next::Save),
            What::SaveInto => {
                let chosen = self.chosen.iter().next().cloned();
                chosen.or(shown.filter(|_| !searches)).map(Next::SaveInto)
            }
        };
        next.unwrap_or(Next::Nothing)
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
        self.drop_check();
        self.unsure = false;
        self.chosen.clear();
        self.awaited.clear();
        self.cursor = None;
        self.anchor = None;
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

    /// Recent has nothing to start with, for example on a new computer. The home folder has. What
    /// somebody has typed by now stays.
    fn start_at_home(&mut self, ctx: &Context) {
        if !self.unsure {
            return;
        }
        let mut steps = STEPS;
        let fits = self.files.iter().any(|file| self.fits(file, &mut steps));
        self.unsure = self.loading && !fits;
        if !self.loading && !fits {
            self.show(ctx, Source::Folder(folders::home()));
        }
    }

    /// The same search, but in the home folder.
    pub fn search_home(&mut self, ctx: &Context) {
        let query = std::mem::take(&mut self.query);
        self.go(ctx, Source::Folder(folders::home()));
        self.query = query;
        focus(ctx, Field::Search);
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
        self.awaited.extend(self.chosen.iter().cloned());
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
        self.drop_check();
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
        self.drop_check();
        self.awaited.clear();
        self.query = query.to_owned();
        self.refresh();
        self.chosen.clear();
        self.cursor = None;
        self.anchor = None;
        if !query.is_empty() && !self.view.is_empty() {
            self.choose(0, Modifiers::NONE);
        }
        self.reveal = true;
    }

    /// Whether the list has this file while nobody searches.
    fn fits(&self, file: &Entry, steps: &mut u32) -> bool {
        (self.memory.hidden || !file.is_hidden() || self.folder().is_none())
            && (file.is_folder() || !self.ask.what.folders() && self.takes.takes(file, steps))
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
        let mut steps = STEPS;
        let mut shown = |file: &Entry| self.fits(file, &mut steps) && file.matches(&words);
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
        if self.loading {
            // These may only not be there yet.
            let awaited = self
                .awaited
                .iter()
                .filter(|path| self.chosen.contains(*path));
            chosen.extend(awaited.cloned());
        }
        (self.view, self.cursor, self.chosen) = (view, cursor, chosen);
    }

    // ---- choosing

    pub fn choose(&mut self, at: usize, keys: Modifiers) {
        let Some(file) = self.file(at) else { return };
        let (path, name, folder) = (file.path.clone(), file.name.clone(), file.is_folder());
        self.note = None;
        self.drop_check();
        if self.ask.what.several() && keys.command {
            self.awaited.retain(|other| *other != path);
        } else {
            // The person was faster than the drive.
            self.awaited.clear();
        }
        if self.ask.what.several() && keys.shift {
            let anchor = self.anchor.as_ref();
            let from = anchor.map_or(Some(0), |anchor| {
                (0..self.len()).find(|at| self.file(*at).is_some_and(|f| f.path == *anchor))
            });
            let from = from.unwrap_or(at);
            let range = from.min(at)..=from.max(at);
            self.chosen = range
                .filter_map(|at| self.file(at))
                .map(|file| file.path.clone())
                .collect();
        } else if self.ask.what.several() && keys.command {
            if !self.chosen.remove(&path) {
                self.chosen.insert(path.clone());
            }
            self.anchor = Some(path);
        } else {
            self.chosen = HashSet::from([path.clone()]);
            self.anchor = Some(path);
            if self.ask.what == What::Save && !folder {
                self.name = name;
            }
        }
        self.keep_files(at);
        self.cursor = Some(at);
    }

    /// The app gets no folders here, so they are not chosen together with files. If there are only
    /// folders, the one at `at` stays, to go into.
    fn keep_files(&mut self, at: usize) {
        if self.ask.what != What::Files || self.chosen.len() < 2 {
            return;
        }
        for at in &self.view {
            let file = &self.files[*at as usize];
            if file.is_folder() {
                self.chosen.remove(&file.path);
            }
        }
        if self.chosen.is_empty() {
            let folder = self.file(at).map(|file| file.path.clone());
            self.chosen.extend(folder);
        }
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

    /// Double click.
    pub fn open(&mut self, ctx: &Context, at: usize) {
        let Some(file) = self.file(at) else { return };
        if file.is_folder() {
            let path = file.path.clone();
            self.go(ctx, Source::Folder(path));
        } else {
            self.choose(at, Modifiers::NONE);
            self.accept(ctx, Way::Button);
        }
    }

    pub fn accept(&mut self, ctx: &Context, way: Way) {
        self.note = None;
        let next = self.next(way);
        if !matches!(next, Next::Nothing | Next::Follow(_)) {
            self.path = None;
        }
        match next {
            Next::Nothing => {}
            Next::Close => self.result = Some(None),
            Next::Follow(path) => {
                self.go_to(ctx, path);
                self.path_job = self.job;
                // The button has taken the keyboard. The path stays, in case it leads nowhere.
                focus(ctx, Field::Path);
            }
            Next::Open(folder) => self.go(ctx, Source::Folder(folder)),
            Next::Chosen => {
                // The app only gets the kind that it asked for.
                let folders = self.ask.what.folders();
                let chosen = (0..self.len()).filter_map(|at| self.file(at));
                let chosen = chosen.filter(|file| self.chosen.contains(&file.path));
                let chosen = chosen.filter(|file| file.is_folder() == folders);
                let chosen: Vec<PathBuf> = chosen.map(|file| file.path.clone()).collect();
                if !chosen.is_empty() {
                    self.finish(chosen);
                }
            }
            Next::Shown(folder) => self.finish(vec![folder]),
            Next::Save(folder) => self.save(ctx, &folder),
            Next::SaveInto(folder) => self.save_into(ctx, folder),
        }
    }

    fn save(&mut self, ctx: &Context, folder: &Path) {
        let typed = self.name.trim().to_owned();
        // The name that is shown need not be the exact one, for example without a line break.
        let known = self.single().filter(|file| file.name == typed);
        let known = known.filter(|file| !file.is_folder());
        if known.is_none() && (typed == "~" || typed.contains('/')) {
            return self.go_to(ctx, full_in(folder, &typed));
        }
        let name = ask::file_name(OsStr::new(&typed));
        // Neither need the name of the file that the app has open be text.
        let theirs = self.ask.raw_name.clone();
        let name = theirs
            .filter(|raw| ask::proposed_name(&raw.to_string_lossy()) == typed)
            .or(name);
        let path = match (known, name) {
            (Some(file), _) => file.path.clone(),
            (_, Some(name)) => folder.join(name),
            _ => {
                self.note = Some("A file can't have this name.".into());
                return;
            }
        };
        self.run(ctx, move || {
            let found = look_at(&path);
            Box::new(move |picker, _| match found {
                Err(wrong) => picker.note = Some(wrong),
                Ok(There::Nothing) => picker.finish(vec![path]),
                Ok(there) => picker.ask_first(Question::Replace {
                    path,
                    dead_link: there == There::DeadLink,
                }),
            })
        });
    }

    fn save_into(&mut self, ctx: &Context, folder: PathBuf) {
        let files = self.ask.files.clone();
        self.run(ctx, move || {
            // Two files of the same name get different ones, and none is replaced.
            let paths = may_write(&folder).map_or(Ok(()), Err).and_then(|()| {
                let there = |path: &Path| metadata(path.symlink_metadata()).map(|m| m.is_some());
                ask::free_names(&folder, &files, there)
            });
            Box::new(move |picker, _| match paths {
                Err(wrong) => picker.note = Some(wrong),
                Ok(paths) => picker.finish(paths),
            })
        });
    }

    pub fn replace(&mut self) {
        if let Some(Question::Replace { path, .. }) = self.question.take() {
            self.finish(vec![path]);
        }
    }

    /// The person said no.
    pub fn close_question(&mut self, ctx: &Context) {
        // A slow drive may still make the new folder. The window then stays where it is.
        self.drop_check();
        self.question = None;
        self.closed = true;
        ctx.request_repaint();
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

    /// What a job finds out no longer counts, because it asked for something else.
    fn drop_check(&mut self) {
        self.job += 1;
        self.busy = None;
    }

    /// The person typed in the field for the name.
    pub fn renamed(&mut self) {
        self.drop_check();
        // Enter now saves and does not go into the folder that was chosen before.
        self.awaited.clear();
        if self.single().is_none_or(Entry::is_folder) {
            self.chosen.clear();
        }
    }

    /// The person typed in the field for the path.
    pub fn path_changed(&mut self) {
        self.drop_check();
    }

    /// The keyboard went somewhere else, so nobody wants to go to the path any more.
    pub fn path_left(&mut self) {
        // Another check, such as the one before saving, goes on.
        if self.job == self.path_job {
            self.drop_check();
        }
        self.path = None;
    }

    /// Follow a path that was typed.
    fn go_to(&mut self, ctx: &Context, path: PathBuf) {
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
        // The field shows a name that is no text with other signs. What was not changed still means
        // this folder.
        if let (Some(folder), Some(shown)) = (self.folder(), self.shown_path()) {
            if let Some(rest) = typed.strip_prefix(&shown) {
                // A name can start with a space.
                return folders::tidy(&folder.join(rest.trim_end().trim_start_matches('/')));
            }
        }
        full_in(self.folder().unwrap_or(&folders::home()), typed)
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
        self.path_job = self.job;
    }

    /// The folder that is shown, as the field for a path has it at first.
    fn shown_path(&self) -> Option<String> {
        let path = self.folder()?.to_string_lossy();
        Some(if path.ends_with('/') {
            path.into_owned()
        } else {
            format!("{path}/")
        })
    }

    pub fn type_path(&mut self, ctx: &Context, start: Option<&str>) {
        let text = start.map(str::to_owned).or_else(|| self.shown_path());
        let text = text.unwrap_or_default();
        let end = text.chars().count();
        // The folder that is shown is marked, so that a path typed or pasted now replaces it.
        place_cursor(ctx, Field::Path, start.map_or(0, |_| end), end);
        self.path = Some(text);
        focus(ctx, Field::Path);
    }

    pub fn ask_new_folder(&mut self, ctx: &Context) {
        // Starred and Recent are no places for one.
        let place = self.folder().is_some();
        if place && (self.ask.what.saves() || self.ask.what.folders()) {
            self.drop_check();
            self.question = Some(Question::NewFolder(String::new()));
            focus(ctx, Field::NewFolder);
        }
    }

    /// Whether no folder can have the name that was typed for a new one.
    pub fn folder_name_is_wrong(&self) -> bool {
        matches!(&self.question, Some(Question::NewFolder(name))
            if !name.trim().is_empty() && ask::file_name(OsStr::new(name.trim())).is_none())
    }

    pub fn make_folder(&mut self, ctx: &Context) {
        let Some(Question::NewFolder(name)) = &self.question else {
            return;
        };
        let name = ask::file_name(OsStr::new(name.trim()));
        let (Some(folder), Some(name)) = (self.folder(), name) else {
            return;
        };
        if self.busy.is_some() {
            return; // Enter a second time
        }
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
        let writer = self.star_writer.get_or_insert_with(|| {
            let (writer, clicks) = mpsc::channel::<(PathBuf, bool)>();
            let (mut stars, tx, ctx) = (self.stars.clone(), self.tx.clone(), ctx.clone());
            std::thread::spawn(move || {
                for (path, on) in clicks {
                    let written = stars.set(&path, on).is_ok();
                    if tx.send(Message::Stars(stars.clone(), written)).is_err() {
                        return;
                    }
                    ctx.request_repaint();
                }
            });
            writer
        });
        if writer.send((path.to_owned(), on)).is_ok() {
            self.stars_on_the_way += 1;
        }
        // Seen at once, before it is written.
        if on {
            self.stars.own.push(path.to_owned());
        } else {
            self.stars.own.retain(|star| star != path);
        }
    }

    fn starred(&mut self, stars: Stars, written: bool) {
        if !written {
            self.note = Some("The star can't be saved.".into());
        }
        self.stars_on_the_way -= 1;
        // A click that is still on the way is not in the file yet.
        if self.stars_on_the_way == 0 {
            self.stars = stars;
        }
    }

    /// Before the program ends: let the last stars get to their file.
    pub fn wait_for_stars(&mut self, most: Duration) {
        let end = Instant::now() + most;
        while self.stars_on_the_way > 0 {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            match self.rx.recv_timeout(left) {
                Ok(Message::Stars(stars, written)) => self.starred(stars, written),
                Ok(_) => {}
                Err(_) => return,
            }
        }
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
    pub fn filter_input(&mut self, ctx: &Context, input: &mut egui::RawInput) {
        use egui::Event;
        let now = Instant::now();
        let at = ctx.memory(|memory| memory.focused());
        let names = self.question.is_none() && at == Some(Field::Name.id());
        let mut events = std::mem::take(&mut self.held);
        events.append(&mut input.events);
        input.events = events;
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
                    // A new name can be typed at once, because that alone confirms nothing.
                    let name = names
                        && !matches!(
                            event,
                            Event::PointerButton { .. }
                                | Event::Key {
                                    key: Key::Enter | Key::Escape | Key::Tab,
                                    ..
                                }
                        );
                    if !name {
                        self.quiet = self.quiet.map(|_| now + QUIET);
                    }
                    name
                }
            }
        });
        if let Some(from) = next_frame(&input.events, at) {
            self.held = input.events.split_off(from);
        }
        for event in &input.events {
            if let Event::PointerButton {
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers,
                ..
            } = event
            {
                self.held_keys = *modifiers;
            }
        }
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
                Message::Stars(stars, written) => self.starred(stars, written),
                Message::Drives(drives) => self.places[2] = drives,
            }
        }
        if self.stale {
            self.refresh();
            self.choose_awaited();
            self.start_at_home(ctx);
        }
        if self.fonts.ready(ctx) {
            // egui has the new font from the next frame on.
            ctx.request_repaint();
        } else {
            self.fonts.need(ctx, &mut self.letters);
        }
        // In the frame in which a question closes, egui gives no field behind it the keyboard.
        if std::mem::take(&mut self.closed) && self.ask.what == What::Save {
            focus(ctx, Field::Name);
        }
        self.keys(ctx);
        if !self.held.is_empty() {
            ctx.request_repaint();
        }
    }

    fn hear(&mut self, ctx: &Context, news: News) {
        match news {
            News::Files {
                load,
                mut files,
                letters,
            } if load == self.load => {
                self.outdated();
                // The person may have changed the order after this was sorted.
                files.sort_by(|a, b| self.order.compare(a, b));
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
        let is_one = |file: &Entry| awaited.contains(&*file.path);
        // Also those that are there but not shown, such as a hidden folder. A link to a drive that
        // does not answer can keep the list loading for ever.
        if self.loading && self.files.iter().filter(|f| is_one(f)).count() < awaited.len() {
            return;
        }
        let found = (0..self.len()).filter(|at| self.file(*at).is_some_and(is_one));
        let found: Vec<usize> = found.collect();
        let paths = found.iter().filter_map(|at| self.file(*at));
        let paths: Vec<PathBuf> = paths.map(|file| file.path.clone()).collect();
        // One that is hidden since is not to be seen, so it is not chosen either.
        let seen: HashSet<&PathBuf> = paths.iter().collect();
        for path in std::mem::take(&mut self.awaited) {
            if !seen.contains(&path) {
                self.chosen.remove(&path);
            }
        }
        let Some(first) = found.first() else { return };
        self.cursor.get_or_insert(*first);
        let first = *first;
        self.anchor = self.file(first).map(|file| file.path.clone());
        self.reveal = true;
        let folder = self.file(first).is_some_and(Entry::is_folder);
        // In Save, the folder that somebody came up from is only shown. Enter saves here.
        if self.ask.what.several() || self.ask.what == What::View {
            self.chosen.extend(paths);
        } else if self.ask.what != What::Save || !folder || self.chosen.contains(&paths[0]) {
            self.chosen = paths.into_iter().take(1).collect();
        }
        self.keep_files(first);
    }

    // ---- the keyboard

    fn keys(&mut self, ctx: &Context) {
        if egui::Popup::is_any_open(ctx) {
            return;
        }
        let (field, button) = field_or_button(ctx.memory(|memory| memory.focused()));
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
                self.close_question(ctx);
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
                self.drop_check();
                self.path = None;
                leave_fields(ctx);
            }
            Key::Escape if !self.query.is_empty() => {
                self.search("");
                leave_fields(ctx);
            }
            Key::Escape => self.result = Some(None),
            Key::Enter => self.accept(ctx, Way::Enter(field, keys.command)),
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

/// What has the keyboard: a field, or a button that Tab went to. Enter and Space are for that.
fn field_or_button(at: Option<egui::Id>) -> (Option<Field>, bool) {
    let fields = [Field::Search, Field::Path, Field::Name, Field::NewFolder];
    let field = fields.into_iter().find(|field| at == Some(field.id()));
    (field, at.is_some() && field.is_none())
}

/// Where the input for the next frame starts. In each frame, the window takes its keys before the
/// fields take text and the files take clicks. If Enter came after a letter in the same frame, it
/// would accept what was there without that letter. The same goes for two clicks at once.
fn next_frame(events: &[egui::Event], at: Option<egui::Id>) -> Option<usize> {
    use egui::Event;
    let (field, button) = field_or_button(at);
    let mut before = None;
    let mut clicks = 0;
    events.iter().position(|event| {
        let window = match event {
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => ours(*key, *modifiers, field, button),
            Event::Text(_) | Event::Paste(_) | Event::Cut | Event::Ime(_) => false,
            Event::PointerButton { pressed: true, .. } => {
                clicks += 1;
                false
            }
            _ => return false,
        };
        clicks > 1
            || before
                .replace(window)
                .is_some_and(|before| before != window)
    })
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

/// The path that was typed while `folder` is shown.
fn full_in(folder: &Path, typed: &str) -> PathBuf {
    // A name can start with a space. In front of a whole path it was copied along.
    let typed = typed.trim_end();
    let whole = typed.trim_start();
    if whole.starts_with("file:") {
        return folders::path_of(whole).unwrap_or_default();
    }
    folders::tidy(&match whole.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => {
            folders::home().join(rest.trim_start_matches('/'))
        }
        _ if whole.starts_with('/') => PathBuf::from(whole),
        _ => folder.join(typed),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum There {
    Nothing,
    File,
    DeadLink,
}

/// Only "not found" means that nothing is there. Any other error means that nobody knows.
fn metadata(found: std::io::Result<Metadata>) -> Result<Option<Metadata>, String> {
    match found {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("This name can't be checked: {e}")),
    }
}

/// What saving to `path` would replace, or why nothing can be saved there.
fn look_at(path: &Path) -> Result<There, String> {
    let there = match metadata(path.symlink_metadata())? {
        None => There::Nothing,
        Some(_) => match metadata(path.metadata())? {
            None => There::DeadLink,
            Some(meta) if meta.is_dir() => return Err("There is a folder with this name.".into()),
            Some(_) => There::File,
        },
    };
    let written = match there {
        There::File => path,
        _ => path.parent().unwrap_or(path),
    };
    may_write(written).map_or(Ok(there), Err)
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
        /// Held in the next frame.
        keys: Modifiers,
        /// What the last frame says, each text for itself.
        texts: Vec<String>,
    }

    impl Desk {
        /// A window for `call` in a folder with these files, unless `call` has another one. A name
        /// that ends with "/" is a folder.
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
            if call.get("folder").is_none() {
                call["folder"] = json!(crate::folders::address_of(&folder));
            }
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
                keys: Modifiers::NONE,
                texts: Vec::new(),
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
                modifiers: std::mem::take(&mut self.keys),
                ..Default::default()
            };
            self.picker.filter_input(&self.ctx, &mut input);
            let picker = &mut self.picker;
            let out = self.ctx.run_ui(input, |ui| {
                let ctx = ui.ctx().clone();
                picker.update(&ctx);
                picker.draw(ui);
                picker.shown();
            });
            let texts = out.shapes.iter().filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            });
            self.texts = texts.collect();
        }

        fn says(&self, text: &str) -> bool {
            self.texts.iter().any(|shown| shown == text)
        }

        #[track_caller]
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
        #[track_caller]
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
    fn a_name_can_be_typed_at_once() {
        let mut desk = Desk::new("at-once", &[], json!({"what": "save", "name": "old.txt"}));
        desk.type_in("ne");
        desk.type_in("w");
        assert_eq!(desk.picker.name, "new.txt");
        // Enter may still be meant for another window.
        desk.press(Key::Enter);
        desk.press(Key::Escape);
        assert!(!desk.asked());
        std::thread::sleep(QUIET);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["new.txt"]);
        // Without the field for the name, the same keys do nothing.
        let mut desk = Desk::new("not-at-once", &["a"], json!({"what": "open"}));
        desk.type_in("a");
        assert!(desk.picker.query.is_empty());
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
        // The folder that is shown gives way to a whole path, and one key keeps it.
        desk.key(Key::L, Modifiers::COMMAND);
        desk.type_in(&path.to_string_lossy());
        assert_eq!(desk.picker.path.as_deref(), path.to_str());
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["sub/x.txt"]);
        desk.key(Key::L, Modifiers::COMMAND);
        desk.press(Key::End);
        desk.type_in("sub/x.txt");
        assert_eq!(desk.picker.path.as_deref(), path.to_str());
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
        let question = |path| Question::Replace {
            path,
            dead_link: false,
        };
        assert_eq!(desk.picker.question, Some(question(path)));
        // Neither a second Enter at once nor one a moment later says yes.
        desk.press(Key::Enter);
        std::thread::sleep(QUIET);
        desk.press(Key::Enter);
        assert!(desk.picker.question.is_some() && !desk.asked());
        desk.press(Key::Escape);
        assert!(desk.picker.question.is_none() && !desk.asked());
        // What is typed then is for the name.
        desk.type_in("z");
        assert!(desk.picker.query.is_empty() && desk.picker.name.contains('z'));
        desk.picker.name = "old.txt".into();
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
        let question = Question::Replace {
            path,
            dead_link: false,
        };
        assert_eq!(desk.picker.question, Some(question));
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
        for (name, wrong) in [("", false), ("..", true), ("a/b", true), ("made", false)] {
            desk.picker.question = Some(Question::NewFolder(name.into()));
            assert_eq!(desk.picker.folder_name_is_wrong(), wrong, "{name}");
        }
        desk.picker.question = Some(Question::NewFolder("..".into()));
        desk.press(Key::Enter);
        assert!(desk.picker.question.is_some() && !desk.asked());
        desk.picker.question = Some(Question::NewFolder("made".into()));
        desk.press(Key::Enter);
        let made = desk.folder.join("made");
        desk.until(|picker| picker.folder() == Some(&made) && !picker.loading);
        assert!(made.is_dir());
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["made/x"]);
        desk.picker.source = Source::Starred;
        desk.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(desk.picker.question.is_none());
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

    /// A check on a drive that takes its time, which would then answer.
    fn slow_check(desk: &mut Desk) {
        let ctx = desk.ctx.clone();
        desk.picker.run(&ctx, || {
            std::thread::sleep(Duration::from_millis(150));
            Box::new(|picker, _| picker.finish(vec!["/late".into()]))
        });
    }

    #[test]
    fn a_late_check_does_not_answer_for_something_else() {
        type Act = fn(&mut Picker, &Context);
        let acts: [(&str, Act); 5] = [
            ("the folder", |picker, ctx| picker.up(ctx)),
            ("the filter", |picker, _| picker.set_filter(1)),
            ("the name", |picker, _| picker.renamed()),
            ("another file", |picker, _| {
                picker.choose(0, Modifiers::NONE)
            }),
            ("a new folder", |picker, ctx| picker.ask_new_folder(ctx)),
        ];
        let filter = json!({"label": "All", "rules": []});
        let call = json!({"what": "save", "name": "x", "filters": [filter, filter]});
        let mut desk = Desk::ready("late", &["a"], call);
        for (what, act) in acts {
            slow_check(&mut desk);
            let ctx = desk.ctx.clone();
            act(&mut desk.picker, &ctx);
            assert!(desk.picker.busy.is_none(), "{what}: nobody waits any more");
            std::thread::sleep(Duration::from_millis(200));
            desk.frame(vec![]);
            assert!(!desk.asked(), "{what}");
            // The next step can need a file of the folder above.
            desk.until(|picker| !picker.loading);
        }
        // Typing in the field does it too.
        desk.picker.question = None;
        desk.frame(vec![]);
        focus(&desk.ctx, Field::Name);
        desk.frame(vec![]);
        slow_check(&mut desk);
        desk.type_in("y");
        assert!(desk.picker.busy.is_none() && desk.picker.name.contains('y'));
        // Other things leave it alone.
        slow_check(&mut desk);
        desk.picker.sort(By::Size);
        assert_eq!(desk.answer().unwrap(), ["/late"]);
    }

    #[test]
    fn stars_are_written_in_order_and_do_not_stop_a_check() {
        let mut desk = Desk::ready("stars", &["a", "b"], json!({"what": "open"}));
        let file = desk.folder.join("data/stars");
        desk.picker.stars = Stars::at(file.clone());
        let ctx = desk.ctx.clone();
        let (a, b) = (desk.folder.join("a"), desk.folder.join("b"));
        slow_check(&mut desk);
        for _ in 0..5 {
            desk.picker.star(&ctx, &a);
            desk.picker.star(&ctx, &b);
        }
        desk.picker.star(&ctx, &b);
        assert!(desk.picker.stars.has(&a) && !desk.picker.stars.has(&b));
        desk.until(|picker| picker.stars_on_the_way == 0);
        assert_eq!(desk.picker.stars.own, [a.as_path()]);
        assert_eq!(Stars::at(file.clone()).own, [a.as_path()]);
        assert_eq!(desk.answer().unwrap(), ["/late"]);

        // One that can't be written does not stay lit.
        std::fs::remove_dir_all(desk.folder.join("data")).unwrap();
        std::fs::write(desk.folder.join("data"), "").unwrap();
        desk.picker.star(&ctx, &b);
        assert!(desk.picker.stars.has(&b));
        desk.until(|picker| picker.stars_on_the_way == 0);
        assert!(!desk.picker.stars.has(&b) && desk.picker.stars.has(&a));
        assert!(desk.picker.note.is_some());
    }

    #[test]
    fn nothing_is_accepted_before_all_chosen_files_are_back() {
        let call = json!({"what": "open", "several": true});
        let mut desk = Desk::ready("back", &["a", "b", "c"], call);
        desk.picker.choose(0, Modifiers::NONE);
        desk.picker.choose(2, Modifiers::COMMAND);
        let ctx = desk.ctx.clone();
        // Twice, as if somebody went back and forth.
        desk.picker.again(&ctx);
        desk.picker.again(&ctx);
        assert!(!desk.picker.ready());
        desk.picker.accept(&ctx, Way::Button);
        assert!(!desk.asked());
        desk.until(|picker| !picker.loading);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["a", "c"]);

        // Without a chosen file, the answer would be the folder that is shown.
        let call = json!({"what": "open", "folders": true});
        let mut desk = Desk::ready("back-folder", &["sub/"], call);
        desk.picker.choose(0, Modifiers::NONE);
        let ctx = desk.ctx.clone();
        desk.picker.again(&ctx);
        desk.picker.accept(&ctx, Way::Button);
        assert!(!desk.asked());
        desk.until(|picker| !picker.loading);
        desk.picker.accept(&ctx, Way::Button);
        assert_eq!(desk.answer().unwrap(), ["sub"]);
        // One that is gone since is not waited for.
        std::fs::remove_dir(desk.folder.join("sub")).unwrap();
        desk.picker.again(&ctx);
        desk.until(|picker| !picker.loading);
        assert!(desk.picker.chosen.is_empty() && desk.picker.ready());
    }

    #[test]
    fn only_a_name_that_is_not_found_is_free() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let call = json!({"what": "save", "name": "dead"});
        let mut desk = Desk::ready("free", &["shut/"], call);
        symlink("nowhere", desk.folder.join("dead")).unwrap();
        symlink("loop", desk.folder.join("loop")).unwrap();
        desk.press(Key::Enter);
        desk.until(|picker| picker.question.is_some());
        let question = Question::Replace {
            path: desk.folder.join("dead"),
            dead_link: true,
        };
        assert_eq!(desk.picker.question, Some(question));
        // The window takes no keys for a moment after a question.
        std::thread::sleep(QUIET);
        desk.press(Key::Escape);
        desk.picker.name = "loop".into();
        desk.press(Key::Enter);
        desk.until(|picker| picker.note.is_some());
        assert!(!desk.asked() && desk.picker.question.is_none());

        // In a folder that may be listed but not entered, nobody knows what a name is.
        let shut = desk.folder.join("shut");
        let set = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&shut, mode).unwrap();
        };
        set(0o600);
        let known = look_at(&shut.join("x"));
        let names = ["x".into()];
        let there = |path: &Path| metadata(path.symlink_metadata()).map(|m| m.is_some());
        let several = ask::free_names(&shut, &names, there);
        set(0o700);
        // For root, no folder is shut.
        if unsafe { libc::geteuid() } != 0 {
            assert!(known.is_err() && several.is_err());
        }
        assert_eq!(look_at(&shut.join("x")), Ok(There::Nothing));
    }

    #[test]
    fn enter_saves_after_the_name_was_typed() {
        let call = json!({"what": "save", "name": "new"});
        let mut desk = Desk::ready("rename", &["sub/"], call);
        desk.picker.choose(0, Modifiers::NONE);
        desk.type_in("er");
        assert!(desk.picker.chosen.is_empty());
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["er"]);
        // The folder that somebody comes up from is shown, but Enter does not go back into it.
        let sub = desk.folder.join("sub");
        let ctx = desk.ctx.clone();
        desk.picker.go(&ctx, Source::Folder(sub));
        desk.until(|picker| !picker.loading);
        desk.key(Key::ArrowUp, Modifiers::ALT);
        desk.until(|picker| !picker.loading);
        assert_eq!(desk.picker.cursor, Some(0));
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["er"]);
    }

    #[test]
    fn the_name_of_the_open_file_goes_back_as_it_was() {
        use std::os::unix::ffi::OsStringExt;
        let call = json!({"what": "save", "raw_name": "caf%E9"});
        let mut desk = Desk::ready("bytes", &[], call);
        desk.press(Key::Enter);
        desk.until(|picker| picker.result.is_some());
        let line = desk.picker.result.take().unwrap().unwrap();
        let name = std::ffi::OsString::from_vec(b"caf\xe9".to_vec());
        assert_eq!(
            line,
            desk.picker.ask.answer(&[desk.folder.join(name)]),
            "not the sign that stands for it"
        );
    }

    #[test]
    fn another_order_while_the_files_still_come() {
        let mut desk = Desk::ready("order", &["a", "b", "c"], json!({"what": "open"}));
        let ctx = desk.ctx.clone();
        desk.picker.again(&ctx);
        desk.picker.sort(By::Name);
        desk.until(|picker| !picker.loading);
        assert_eq!(desk.names(), ["c", "b", "a"]);
    }

    /// The button that accepts, in the corner of the window.
    const ACCEPT: egui::Pos2 = egui::pos2(860.0, 575.0);

    fn button(pos: egui::Pos2, pressed: bool) -> Event {
        button_with(pos, pressed, Modifiers::NONE)
    }

    fn button_with(pos: egui::Pos2, pressed: bool, modifiers: Modifiers) -> Event {
        Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers,
        }
    }

    fn stroke(key: Key) -> [Event; 2] {
        [true, false].map(|pressed| Event::Key {
            key,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Modifiers::NONE,
        })
    }

    impl Desk {
        fn click(&mut self, pos: egui::Pos2) {
            self.frame(vec![Event::PointerMoved(pos), button(pos, true)]);
            self.frame(vec![button(pos, false)]);
        }

        /// The middle of this file, as it was last shown.
        fn place(&self, name: &str) -> egui::Pos2 {
            let id = egui::Id::new(("file", &self.folder.join(name)));
            let row = self.ctx.read_response(id).expect("the file is shown");
            row.rect.center()
        }

        /// As if the loader found one more file.
        fn find(&mut self, name: &str) {
            let mut files = self.picker.files.clone();
            files.truncate(1);
            files[0].path = self.folder.join(name);
            files[0].name = name.into();
            let load = self.picker.load;
            let letters = BTreeSet::new();
            let news = News::Files {
                load,
                files,
                letters,
            };
            self.picker.tx.send(Message::News(news)).unwrap();
        }
    }

    #[test]
    fn a_click_on_the_button_goes_to_the_typed_path_first() {
        let call = json!({"what": "open", "folders": true});
        let mut desk = Desk::ready("typed", &["sub/"], call);
        let sub = desk.folder.join("sub");
        desk.key(Key::L, Modifiers::COMMAND);
        desk.type_in("sub");
        desk.click(ACCEPT);
        assert!(desk.picker.result.is_none(), "not the folder from before");
        desk.until(|picker| picker.folder() == Some(&sub) && !picker.loading);
        assert!(desk.picker.path.is_none());
        desk.click(ACCEPT);
        assert_eq!(desk.answer().unwrap(), ["sub"]);
        // A path that leads nowhere stays, to be corrected.
        desk.key(Key::L, Modifiers::COMMAND);
        desk.type_in("nowhere");
        desk.click(ACCEPT);
        desk.until(|picker| picker.note.is_some());
        assert!(desk.picker.result.is_none() && desk.picker.path.is_some());
        // A click on something else still brings the folders back.
        desk.click(egui::pos2(600.0, 400.0));
        assert!(desk.picker.path.is_none());
        // One that is as it was says nothing new.
        desk.key(Key::L, Modifiers::COMMAND);
        desk.click(ACCEPT);
        assert_eq!(desk.answer().unwrap(), ["sub"]);

        let call = json!({"what": "save", "name": "x"});
        let mut desk = Desk::ready("typed-save", &["sub/"], call);
        let sub = desk.folder.join("sub");
        desk.key(Key::L, Modifiers::COMMAND);
        desk.type_in("sub/new");
        desk.click(ACCEPT);
        assert!(desk.picker.result.is_none());
        desk.until(|picker| picker.folder() == Some(&sub) && !picker.loading);
        assert_eq!(desk.picker.name, "new");
        desk.click(ACCEPT);
        assert_eq!(desk.answer().unwrap(), ["sub/new"]);
    }

    #[test]
    fn both_clicks_have_to_be_on_the_same_file() {
        for icons in [false, true] {
            let mut desk = Desk::ready("twice", &["m"], json!({"what": "open"}));
            desk.picker.memory.icons = icons;
            desk.frame(vec![]);
            desk.frame(vec![]);
            let pos = desk.place("m");
            desk.click(pos);
            assert_eq!(desk.picker.chosen, [desk.folder.join("m")].into());
            // Now another one is under the pointer.
            desk.find("a");
            desk.frame(vec![]);
            assert_eq!(desk.names(), ["a", "m"]);
            desk.click(pos);
            assert!(!desk.asked(), "nobody clicked twice on this file");
            assert_eq!(desk.picker.chosen, [desk.folder.join("a")].into());
            desk.click(pos);
            assert_eq!(desk.answer().unwrap(), ["a"]);

            // The file moves away between the button going down and up.
            let pos = desk.place("m");
            desk.frame(vec![Event::PointerMoved(pos), button(pos, true)]);
            desk.find("b");
            desk.frame(vec![]);
            desk.frame(vec![button(pos, false)]);
            assert_eq!(desk.picker.chosen, [desk.folder.join("m")].into());
        }
    }

    #[test]
    fn two_clicks_in_one_frame_open() {
        let mut desk = Desk::ready("burst", &["a"], json!({"what": "open"}));
        let pos = desk.place("a");
        let mut clicks = vec![Event::PointerMoved(pos)];
        for pressed in [true, false, true, false] {
            clicks.push(button(pos, pressed));
        }
        desk.frame(clicks);
        assert_eq!(desk.answer().unwrap(), ["a"]);
    }

    #[test]
    fn shift_chooses_from_the_same_file_after_more_came() {
        let call = json!({"what": "open", "several": true});
        let mut desk = Desk::ready("range", &["m", "n", "o"], call);
        desk.picker.choose(1, Modifiers::NONE);
        desk.find("a");
        desk.frame(vec![]);
        desk.picker.choose(3, Modifiers::SHIFT);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["n", "o"]);
    }

    #[test]
    fn enter_counts_after_the_letters_before_it() {
        let fast = |text: &str| {
            let mut events = vec![Event::Text(text.into())];
            events.extend(stroke(Key::Enter));
            events
        };
        // Search, first with the keyboard nowhere, then in the field.
        let mut desk = Desk::ready("fast", &["aa", "ab"], json!({"what": "open"}));
        desk.picker.choose(0, Modifiers::NONE);
        desk.frame(fast("ab"));
        assert_eq!(desk.answer().unwrap(), ["ab"]);
        desk.press(Key::Escape);
        desk.type_in("a");
        assert_eq!(desk.picker.chosen, [desk.folder.join("aa")].into());
        desk.frame(fast("b"));
        assert_eq!(desk.answer().unwrap(), ["ab"]);

        // A name.
        let mut desk = Desk::ready("fast-name", &[], json!({"what": "save"}));
        desk.type_in("a");
        desk.frame(fast("b"));
        assert_eq!(desk.answer().unwrap(), ["ab"]);

        // A path.
        let mut desk = Desk::ready("fast-path", &["s/", "sub/"], json!({"what": "open"}));
        desk.key(Key::L, Modifiers::COMMAND);
        desk.type_in("s");
        desk.frame(fast("ub"));
        let sub = desk.folder.join("sub");
        desk.until(|picker| {
            picker
                .folder()
                .is_some_and(|at| at.ends_with("s") || at == sub)
        });
        assert_eq!(desk.picker.folder(), Some(&*sub));

        // A new folder.
        let mut desk = Desk::ready("fast-new", &[], json!({"what": "save"}));
        desk.key(Key::N, Modifiers::COMMAND | Modifiers::SHIFT);
        desk.type_in("n");
        desk.frame(fast("ew"));
        desk.until(|picker| picker.question.is_none());
        assert!(desk.folder.join("new").is_dir());
    }

    #[test]
    fn typing_a_name_does_not_hold_back_enter() {
        let mut desk = Desk::new("quick", &[], json!({"what": "save"}));
        let start = Instant::now();
        while start.elapsed() < QUIET {
            desk.type_in("a");
            std::thread::sleep(QUIET / 8);
        }
        desk.press(Key::Enter);
        assert!(desk.answer().unwrap()[0].starts_with("aa"));
    }

    #[test]
    fn a_new_folder_that_was_given_up_does_not_open() {
        let mut desk = Desk::ready("given-up", &[], json!({"what": "save"}));
        let ctx = desk.ctx.clone();
        desk.picker.ask_new_folder(&ctx);
        desk.frame(vec![]);
        slow_check(&mut desk);
        desk.press(Key::Escape);
        assert!(desk.picker.question.is_none());
        std::thread::sleep(Duration::from_millis(200));
        desk.frame(vec![]);
        assert!(!desk.asked());
    }

    #[test]
    fn a_star_gets_to_its_file_before_the_end() {
        let mut desk = Desk::ready("last-star", &["a"], json!({"what": "open"}));
        let file = desk.folder.join("stars");
        desk.picker.stars = Stars::at(file.clone());
        let (ctx, a) = (desk.ctx.clone(), desk.folder.join("a"));
        // Another program holds the file.
        let lock = std::fs::File::create(file.with_extension("lock")).unwrap();
        lock.lock().unwrap();
        desk.picker.star(&ctx, &a);
        let start = Instant::now();
        desk.picker.wait_for_stars(Duration::from_millis(50));
        assert!(start.elapsed() < Duration::from_secs(2), "not for ever");
        assert!(Stars::at(file.clone()).own.is_empty());
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(lock);
        });
        desk.picker.wait_for_stars(Duration::from_secs(5));
        assert_eq!(Stars::at(file).own, [a]);
    }

    #[test]
    fn up_from_a_hidden_folder_does_not_wait_for_a_slow_drive() {
        let call = json!({"what": "open", "folders": true});
        let mut desk = Desk::ready("up", &[".sub/"], call);
        let sub = desk.folder.join(".sub");
        let ctx = desk.ctx.clone();
        desk.picker.go(&ctx, Source::Folder(sub));
        desk.until(|picker| !picker.loading);
        desk.picker.up(&ctx);
        // A link to a drive that does not answer: the list has no end.
        let load = desk.picker.load;
        desk.until(|picker| !picker.files.is_empty());
        desk.picker.awaited = vec![desk.folder.join(".sub")];
        desk.picker.loading = true;
        assert_eq!(load, desk.picker.load);
        desk.find("link");
        desk.frame(vec![]);
        assert!(desk.picker.loading && desk.picker.ready());
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), [""]);
    }

    const KINDS: [&str; 7] = ["file", "files", "folder", "folders", "save", "into", "view"];

    /// What the app gets in each kind of call. `-` is nothing, `x` closes the window, `>in` goes
    /// into that folder, `.` is the folder that is shown, and `a?` asks whether to replace `a`.
    /// `b` is a file and `in` a folder. `new` is the name to save under, and `s` the file to save
    /// into a folder.
    #[rustfmt::skip]
    const TABLE: &[(&str, &str, [&str; 7])] = &[
        // state            way       file   files  folder folders save       into    view
        ("nothing",         "enter",  ["-",   "-",   ".",   ".",   "new",     "s",    "x"]),
        ("nothing",         "ctrl",   ["-",   "-",   ".",   ".",   "new",     "s",    "x"]),
        ("nothing",         "search", ["-",   "-",   "-",   "-",   "-",       "-",    "x"]),
        ("nothing",         "name",   ["",    "",    "",    "",    "new",     "",     ""]),
        ("nothing",         "button", ["-",   "-",   ".",   ".",   "new",     "s",    "x"]),
        ("file",            "enter",  ["b",   "b",   "",    "",    "b?",      "",     "x"]),
        ("file",            "name",   ["",    "",    "",    "",    "b?",      "",     ""]),
        ("file",            "button", ["b",   "b",   "",    "",    "b?",      "",     "x"]),
        ("file",            "double", ["b",   "b",   "",    "",    "b?",      "",     "x"]),
        ("folder",          "enter",  [">in", ">in", ">in", ">in", ">in",     ">in",  ">in"]),
        ("folder",          "ctrl",   [">in", ">in", "in",  "in",  ">in",     "in/s", "x"]),
        ("folder",          "name",   ["",    "",    "",    "",    ">in",     "",     ""]),
        ("folder",          "button", [">in", ">in", "in",  "in",  ">in",     "in/s", "x"]),
        ("folder",          "double", [">in", ">in", ">in", ">in", ">in",     ">in",  ">in"]),
        ("folder and file", "enter",  ["",    "b",   "",    "",    "",        "",     ""]),
        ("folder and file", "button", ["",    "b",   "",    "",    "",        "",     ""]),
        ("two folders",     "enter",  ["",    ">up", "",    "in up", "",      "",     ""]),
        ("two folders",     "button", ["",    ">up", "",    "in up", "",      "",     ""]),
        ("found file",      "search", ["b",   "b",   "",    "",    "b?",      "",     "x"]),
        ("found file",      "button", ["b",   "b",   "",    "",    "b?",      "",     "x"]),
        ("found folder",    "search", [">in", ">in", ">in", ">in", ">in",     ">in",  ">in"]),
        ("found folder",    "button", [">in", ">in", "in",  "in",  ">in",     "in/s", "x"]),
        ("found nothing",   "enter",  ["-",   "-",   "-",   "-",   "new",     "-",    "x"]),
        ("found nothing",   "search", ["-",   "-",   "-",   "-",   "-",       "-",    "x"]),
        ("found nothing",   "name",   ["",    "",    "",    "",    "new",     "",     ""]),
        ("found nothing",   "button", ["-",   "-",   "-",   "-",   "new",     "-",    "x"]),
        ("search loads",    "search", ["-",   "-",   "-",   "-",   "-",       "-",    "x"]),
        ("search loads",    "button", ["-",   "-",   "-",   "-",   "new",     "-",    "x"]),
        ("folder loads",    "enter",  ["-",   "-",   ".",   ".",   "new",     "s",    "x"]),
        ("folder loads",    "button", ["-",   "-",   ".",   ".",   "new",     "s",    "x"]),
        ("chosen loads",    "enter",  ["-",   "-",   "-",   "-",   "-",       "-",    "x"]),
        ("chosen loads",    "button", ["-",   "-",   "-",   "-",   "-",       "-",    "x"]),
        ("starred",         "enter",  ["-",   "-",   "-",   "-",   "-",       "-",    "x"]),
        ("starred",         "button", ["-",   "-",   "-",   "-",   "-",       "-",    "x"]),
        ("starred file",    "enter",  ["b",   "b",   "",    "",    "b?",      "",     "x"]),
        ("starred file",    "button", ["b",   "b",   "",    "",    "b?",      "",     "x"]),
        ("starred file",    "double", ["b",   "b",   "",    "",    "b?",      "",     "x"]),
        ("starred renamed", "name",   ["",    "",    "",    "",    "other",   "",     ""]),
        ("starred renamed", "button", ["",    "",    "",    "",    "other",   "",     ""]),
        ("starred folder",  "enter",  [">in", ">in", ">in", ">in", ">in",     ">in",  ">in"]),
        ("starred folder",  "button", [">in", ">in", "in",  "in",  ">in",     "in/s", "x"]),
        ("recent",          "enter",  ["-",   "-",   "-",   "-",   "-",       "-",    "x"]),
        ("recent",          "button", ["-",   "-",   "-",   "-",   "-",       "-",    "x"]),
        ("recent file",     "button", ["b",   "b",   "",    "",    "b?",      "",     "x"]),
        ("typed folder",    "path",   [">in", ">in", ">in", ">in", ">in",     ">in",  ">in"]),
        ("typed folder",    "button", [">in", ">in", ">in", ">in", ">in",     ">in",  "x"]),
        ("typed nothing",   "path",   ["-",   "-",   "-",   "-",   "-",       "-",    "-"]),
        ("typed nothing",   "button", ["-",   "-",   "-",   "-",   "-",       "-",    "x"]),
        ("question",        "enter",  ["-",   "-",   "-",   "-",   "-",       "-",    "-"]),
        ("question",        "button", ["-",   "-",   "-",   "-",   "-",       "-",    "-"]),
    ];

    fn call(kind: &str) -> Value {
        match kind {
            "file" => json!({"what": "open"}),
            "files" => json!({"what": "open", "several": true}),
            "folder" => json!({"what": "open", "folders": true}),
            "folders" => json!({"what": "open", "folders": true, "several": true}),
            "save" => json!({"what": "save", "name": "new"}),
            "into" => json!({"what": "save-into", "files": ["s"]}),
            _ => json!({"what": "view"}),
        }
    }

    impl Desk {
        fn pick(&mut self, name: &str, keys: Modifiers) {
            let at = self.names().iter().position(|other| other == name);
            self.picker.choose(at.expect(name), keys);
        }

        /// Bring the window into this state.
        fn set(&mut self, state: &str) {
            let ctx = self.ctx.clone();
            let picker = &mut self.picker;
            // The files stay as they are, because only the place of the list counts here.
            if state.starts_with("starred") {
                picker.source = Source::Starred;
            } else if state.starts_with("recent") {
                picker.source = Source::Recent;
            }
            match state.rsplit(' ').next().unwrap() {
                "nothing" if state == "found nothing" => picker.search("zz"),
                "nothing" if state == "typed nothing" => {
                    picker.type_path(&ctx, Some(" "));
                }
                "nothing" | "starred" | "recent" => {}
                "file" if state == "found file" => picker.search("b"),
                "folder" if state == "found folder" => picker.search("in"),
                "folder" if state == "typed folder" => picker.type_path(&ctx, Some("in")),
                "file" if state == "folder and file" => {
                    self.pick("in", Modifiers::NONE);
                    self.pick("b", Modifiers::COMMAND);
                }
                "file" => self.pick("b", Modifiers::NONE),
                "folder" => self.pick("in", Modifiers::NONE),
                "folders" => {
                    self.pick("in", Modifiers::NONE);
                    self.pick("up", Modifiers::COMMAND);
                }
                "renamed" => {
                    self.pick("b", Modifiers::NONE);
                    self.picker.name = "other".into();
                    self.picker.renamed();
                }
                "loads" => {
                    if state == "chosen loads" {
                        self.pick("in", Modifiers::NONE);
                    }
                    self.picker.again(&ctx);
                    // Nothing more comes from this load.
                    self.picker.load += 1;
                    if state == "search loads" {
                        self.picker.search("in");
                    }
                }
                "question" => {
                    self.picker.question = Some(Question::Replace {
                        path: "/not/this".into(),
                        dead_link: false,
                    });
                }
                other => panic!("no state {other}"),
            }
        }

        /// Accept in this way. The result is as in the table.
        fn accept(&mut self, way: &str, state: &str) -> String {
            let field = match way {
                "search" => Some(Field::Search),
                "name" => Some(Field::Name),
                "path" => Some(Field::Path),
                _ => None,
            };
            if way != "path" && way != "button" {
                leave_fields(&self.ctx);
            }
            if let Some(field) = field {
                focus(&self.ctx, field);
            }
            self.frame(vec![]);
            match way {
                "button" => {
                    self.click(ACCEPT);
                }
                "double" => {
                    let name = state.rsplit(' ').next().unwrap();
                    let name = if name == "file" { "b" } else { "in" };
                    self.picker.chosen.clear();
                    let pos = self.place(name);
                    self.click(pos);
                    self.click(pos);
                }
                "ctrl" => self.key(Key::Enter, Modifiers::COMMAND),
                _ => self.press(Key::Enter),
            }
            self.until(|picker| picker.busy.is_none());
            if let Some(line) = self.picker.result.clone() {
                if line.is_none() {
                    return "x".into();
                }
                let names = self.answer().unwrap();
                let names = names.iter().map(|name| match name.as_str() {
                    "" => ".",
                    name => name,
                });
                return names.collect::<Vec<_>>().join(" ");
            }
            if let (Some(Question::Replace { path, .. }), true) =
                (&self.picker.question, state != "question")
            {
                let name = path.strip_prefix(&self.folder).unwrap();
                return format!("{}?", name.display());
            }
            match self.picker.folder().map(|at| at.strip_prefix(&self.folder)) {
                Some(Ok(at)) if at != Path::new("") => format!(">{}", at.display()),
                _ => "-".into(),
            }
        }
    }

    /// Every kind of call, state and way to accept that can go together.
    #[test]
    fn the_app_gets_what_the_window_shows_as_chosen() {
        let walk = |n: usize| {
            let mut wrong = Vec::new();
            for (state, way, wants) in TABLE.iter().filter(|row| !row.2[n].is_empty()) {
                let kind = KINDS[n];
                let test = format!("table-{kind}");
                let mut desk = Desk::new(&test, &["in/", "up/", "b"], call(kind));
                desk.picker.quiet = Some(Instant::now());
                desk.frame(vec![]);
                desk.set(state);
                desk.frame(vec![]);
                desk.frame(vec![]);
                let on = desk.picker.ready();
                let got = desk.accept(way, state);
                if got != wants[n] || *way == "button" && on != (got != "-") {
                    let want = wants[n];
                    wrong.push(format!(
                        "{kind}, {state}, {way}: {got}, not {want}, button {on}"
                    ));
                }
                if kind == "save" && got == ">in" && desk.picker.name != "new" {
                    wrong.push(format!("{state}, {way}: the name is gone"));
                }
            }
            wrong
        };
        let wrong: Vec<String> = std::thread::scope(|all| {
            let threads: Vec<_> = (0..KINDS.len())
                .map(|n| all.spawn(move || walk(n)))
                .collect();
            let found = threads.into_iter().flat_map(|one| one.join().unwrap());
            found.collect()
        });
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn two_clicks_with_ctrl_choose_and_take_back() {
        let call = json!({"what": "open", "several": true});
        let mut desk = Desk::ready("ctrl-twice", &["a", "b"], call);
        let pos = desk.place("b");
        for chosen in [1, 0] {
            for pressed in [true, false] {
                desk.keys = Modifiers::COMMAND;
                let click = button_with(pos, pressed, Modifiers::COMMAND);
                desk.frame(vec![Event::PointerMoved(pos), click]);
            }
            assert_eq!((desk.picker.chosen.len(), desk.asked()), (chosen, false));
        }
    }

    #[test]
    fn ctrl_and_shift_count_when_the_button_goes_down() {
        let call = json!({"what": "open", "several": true});
        let mut desk = Desk::ready("let-go", &["a", "b", "c", "d"], call);
        // The keys are held for the first half of the click or for the second one.
        let click = |desk: &mut Desk, name: &str, keys: [Modifiers; 2]| {
            let pos = desk.place(name);
            for (pressed, keys) in [true, false].into_iter().zip(keys) {
                desk.keys = keys;
                desk.frame(vec![
                    Event::PointerMoved(pos),
                    button_with(pos, pressed, keys),
                ]);
            }
            let mut chosen: Vec<_> = desk.picker.chosen.iter().collect();
            chosen.sort();
            let names = chosen.iter().map(|path| path.file_name().unwrap());
            names.map(|name| name.to_string_lossy()).collect::<String>()
        };
        let (none, ctrl, shift) = (Modifiers::NONE, Modifiers::COMMAND, Modifiers::SHIFT);
        assert_eq!(click(&mut desk, "a", [none, none]), "a");
        assert_eq!(click(&mut desk, "c", [ctrl, none]), "ac");
        // The second one takes the file back and is no double click.
        assert_eq!(click(&mut desk, "c", [ctrl, none]), "a");
        assert!(!desk.asked());
        assert_eq!(click(&mut desk, "b", [none, none]), "b");
        assert_eq!(click(&mut desk, "d", [shift, none]), "bcd");
        // A key that comes only after the button went down changes nothing.
        assert_eq!(click(&mut desk, "a", [none, ctrl]), "a");
        // Both halves in one frame.
        let pos = desk.place("d");
        let halves = [(true, ctrl), (false, none)];
        let mut events = vec![Event::PointerMoved(pos)];
        events.extend(halves.map(|(pressed, keys)| button_with(pos, pressed, keys)));
        desk.frame(events);
        assert_eq!(desk.picker.chosen.len(), 2);
    }

    impl Desk {
        /// As if the window had just opened in Recent. Only what the test sends comes.
        fn start_in_recent(&mut self) {
            let ctx = self.ctx.clone();
            self.picker.enter(&ctx, Source::Recent);
            self.picker.unsure = true;
            self.picker.load += 1;
        }

        fn list(&mut self, files: Vec<Entry>) {
            let (load, letters) = (self.picker.load, BTreeSet::new());
            let news = News::Files {
                load,
                files,
                letters,
            };
            self.picker.tx.send(Message::News(news)).unwrap();
        }

        /// The list has no more files. This draws one frame.
        fn list_ends(&mut self) {
            let (load, wrong) = (self.picker.load, None);
            let end = News::End { load, wrong };
            self.picker.tx.send(Message::News(end)).unwrap();
            self.frame(vec![]);
        }
    }

    #[test]
    fn without_recent_files_the_window_starts_at_home() {
        let home = Source::Folder(folders::home());
        // The real list of this computer, whatever it has.
        let call = json!({"what": "open", "folder": null});
        let desk = Desk::new("start", &[], call);
        assert!(desk.picker.source == home || desk.picker.len() > 0);

        let text = json!({"label": "Text", "rules": [[0, "*.txt"]]});
        let call = json!({"what": "open", "filters": [text]});
        let mut desk = Desk::ready("start-home", &["a.txt", "b.txt"], call.clone());
        let fitting = desk.picker.files.clone();
        let mut other = fitting.clone();
        for file in &mut other {
            let path = file.path.with_extension("png");
            *file = Entry::new(path, None);
        }
        let empty =
            |desk: &Desk| desk.says("No recent files") || desk.says("This folder is empty.");

        for files in [vec![], other.clone()] {
            desk.start_in_recent();
            desk.frame(vec![]);
            assert!(!empty(&desk));
            // Another program had the keyboard for a moment.
            let ctx = desk.ctx.clone();
            desk.picker.again(&ctx);
            desk.picker.load += 1;
            desk.list(files);
            desk.list_ends();
            assert_eq!(desk.picker.source, home);
            assert!(!empty(&desk), "not even for one frame");
            assert!(desk.says("Recent") && !desk.picker.can_go_back());
            assert_eq!(desk.picker.order.by, By::Name);
        }

        // Files that fit stay, also when nothing fits later on.
        desk.start_in_recent();
        desk.list(fitting.clone());
        desk.frame(vec![]);
        desk.picker.ask.filters = vec![];
        desk.picker.search("nothing");
        desk.list_ends();
        assert_eq!(desk.picker.source, Source::Recent);
        assert!(desk.says("No recent file has this name."));

        // Somebody who goes to Recent stays there, also before the first list is complete.
        desk.start_in_recent();
        let ctx = desk.ctx.clone();
        desk.picker.go(&ctx, Source::Recent);
        desk.picker.load += 1;
        desk.list_ends();
        assert_eq!(desk.picker.source, Source::Recent);
        assert!(desk.says("No recent files"));
    }

    #[test]
    fn starting_at_home_keeps_what_was_typed() {
        let mut desk = Desk::ready("start-typed", &["a", "b"], json!({"what": "open"}));
        let home = Source::Folder(folders::home());
        desk.start_in_recent();
        desk.type_in("so");
        desk.list_ends();
        desk.type_in("me");
        assert_eq!(desk.picker.source, home);
        assert_eq!(desk.picker.query, "some");

        desk.start_in_recent();
        desk.key(Key::L, Modifiers::COMMAND);
        desk.type_in("/so");
        desk.list_ends();
        desk.type_in("me");
        assert_eq!(desk.picker.source, home);
        assert_eq!(desk.picker.path.as_deref(), Some("/some"));

        // The path is already on its way to be opened.
        desk.start_in_recent();
        slow_check(&mut desk);
        desk.list_ends();
        assert_eq!(desk.answer().unwrap(), ["/late"]);
    }

    #[test]
    fn a_file_chosen_while_recent_loads_stays_chosen() {
        let mut desk = Desk::ready("start-chosen", &["a", "b"], json!({"what": "open"}));
        let files = desk.picker.files.clone();
        desk.start_in_recent();
        desk.list(files);
        desk.frame(vec![]);
        desk.pick("b", Modifiers::NONE);
        desk.list_ends();
        assert_eq!(desk.picker.source, Source::Recent);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["b"]);
    }

    #[test]
    fn recent_and_starred_are_not_called_folders() {
        let mut desk = Desk::ready("words", &["a"], json!({"what": "open"}));
        let ctx = desk.ctx.clone();
        for (source, empty, not_found) in [
            (
                Source::Recent,
                "No recent files",
                "No recent file has this name.",
            ),
            (
                Source::Starred,
                "Nothing is starred yet",
                "Nothing with a star has this name.",
            ),
        ] {
            desk.picker.go(&ctx, source);
            desk.picker.load += 1;
            desk.list_ends();
            assert!(desk.says(empty), "{:?}", desk.texts);
            assert!(!desk.says("Search in Home"));
            desk.type_in("zz");
            assert!(desk.says(not_found), "{:?}", desk.texts);
            assert!(desk.says("Search in Home") && !desk.says(empty));
            let button = desk.ctx.read_response(Id::new("search-home")).unwrap();
            desk.click(button.rect.center());
            assert_eq!(desk.picker.source, Source::Folder(folders::home()));
            assert_eq!(desk.picker.query, "zz");
            // More letters go into the same search.
            desk.type_in("z");
            assert_eq!(desk.picker.query, "zzz");
        }
        // A folder has no such button.
        let folder = desk.folder.clone();
        desk.picker.go(&ctx, Source::Folder(folder));
        desk.until(|picker| !picker.loading);
        desk.type_in("zz");
        assert!(desk.says("Nothing here has this name.") && !desk.says("Search in Home"));
    }

    #[test]
    fn shift_does_not_start_from_an_old_search() {
        let call = json!({"what": "open", "several": true});
        let mut desk = Desk::ready("old-search", &["a", "b", "c", "d"], call);
        desk.picker.search("c");
        desk.picker.search("");
        desk.picker.choose(1, Modifiers::SHIFT);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["a", "b"]);
    }

    #[test]
    fn an_unchanged_path_is_the_folder_that_is_shown() {
        use std::os::unix::ffi::OsStrExt;
        let call = json!({"what": "open", "folders": true});
        let mut desk = Desk::ready("no-text", &[], call);
        let odd = desk.folder.join(OsStr::from_bytes(b"caf\xe9"));
        std::fs::create_dir_all(odd.join("in")).unwrap();
        let ctx = desk.ctx.clone();
        desk.picker.go(&ctx, Source::Folder(odd.clone()));
        desk.until(|picker| !picker.loading);
        desk.key(Key::L, Modifiers::COMMAND);
        assert_eq!(desk.picker.next(Way::Button), Next::Shown(odd.clone()));
        desk.type_in("in");
        desk.press(Key::Enter);
        desk.until(|picker| picker.folder() == Some(&odd.join("in")));
    }

    #[test]
    fn a_typed_name_can_start_with_a_space() {
        let mut desk = Desk::ready("space", &["b", " b"], json!({"what": "open"}));
        desk.key(Key::L, Modifiers::COMMAND);
        desk.type_in(" b");
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), [" b"]);
        // Behind the folder that is shown, and as a whole path with a space in front.
        desk.key(Key::L, Modifiers::COMMAND);
        desk.press(Key::End);
        desk.type_in(" b");
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), [" b"]);
        let whole = format!(" {}", desk.folder.join("b").to_string_lossy());
        desk.key(Key::L, Modifiers::COMMAND);
        desk.type_in(&whole);
        desk.press(Key::Enter);
        assert_eq!(desk.answer().unwrap(), ["b"]);
    }

    #[test]
    fn a_folder_that_comes_late_is_no_answer_for_files() {
        let call = json!({"what": "open", "several": true});
        let mut desk = Desk::ready("late-folder", &["in/", "b"], call);
        let ctx = desk.ctx.clone();
        let (folders, files): (Vec<_>, Vec<_>) = desk
            .picker
            .files
            .iter()
            .cloned()
            .partition(Entry::is_folder);
        desk.picker.go(&ctx, Source::Folder(desk.folder.join("in")));
        desk.until(|picker| !picker.loading);
        desk.picker.up(&ctx);
        // Only what this test sends comes.
        desk.picker.load += 1;
        let send = |desk: &mut Desk, files| {
            let (load, letters) = (desk.picker.load, BTreeSet::new());
            let news = News::Files {
                load,
                files,
                letters,
            };
            desk.picker.tx.send(Message::News(news)).unwrap();
            desk.frame(vec![]);
        };
        send(&mut desk, files);
        desk.pick("b", Modifiers::COMMAND);
        desk.pick("b", Modifiers::COMMAND);
        send(&mut desk, folders);
        desk.frame(vec![]);
        // The folder that somebody came up from is chosen, and the cursor is still on the file.
        let sub = desk.folder.join("in");
        assert_eq!(desk.picker.chosen, HashSet::from([sub.clone()]));
        assert_eq!(desk.picker.next(Way::Button), Next::Open(sub));
        desk.picker.accept(&ctx, Way::Button);
        assert!(!desk.asked());
    }

    #[test]
    fn leaving_the_path_ends_its_check() {
        let mut desk = Desk::ready("left", &["a"], json!({"what": "open"}));
        desk.key(Key::L, Modifiers::COMMAND);
        slow_check(&mut desk);
        desk.picker.path_job = desk.picker.job;
        desk.click(egui::pos2(600.0, 400.0));
        assert!(desk.picker.path.is_none() && !desk.asked());
        // Both ways to ask for one in the field.
        for key in [Key::Enter, Key::Tab] {
            desk.key(Key::L, Modifiers::COMMAND);
            let ctx = desk.ctx.clone();
            desk.picker
                .press(&ctx, key, Modifiers::NONE, false, Some(Field::Path));
            assert!(desk.picker.busy.is_some());
            desk.picker.path_left();
            assert!(desk.picker.busy.is_none(), "{key:?}");
        }
        // The check for saving is not the one of the path.
        let mut desk = Desk::ready("left-save", &[], json!({"what": "save", "name": "x"}));
        desk.key(Key::L, Modifiers::COMMAND);
        desk.click(ACCEPT);
        assert_eq!(desk.answer().unwrap(), ["x"]);
    }

    #[test]
    fn tab_completes_the_path() {
        let mut desk = Desk::ready("tab", &["sub/"], json!({"what": "open"}));
        desk.key(Key::L, Modifiers::COMMAND);
        desk.type_in("su");
        desk.press(Key::Tab);
        desk.until(|picker| picker.busy.is_none());
        assert_eq!(desk.picker.path.as_deref(), Some("sub/"));
        // The keyboard is still there.
        desk.type_in("x");
        assert_eq!(desk.picker.path.as_deref(), Some("sub/x"));
        // Escape gives the folders back.
        desk.press(Key::Escape);
        assert!(desk.picker.path.is_none() && !desk.asked());
    }

    #[test]
    fn leaving_the_path_does_not_end_another_check() {
        let mut desk = Desk::ready("left-other", &[], json!({"what": "save", "name": "x"}));
        // An earlier one of the field, which is over.
        desk.key(Key::L, Modifiers::COMMAND);
        desk.press(Key::Tab);
        desk.until(|picker| picker.busy.is_none());
        desk.picker.path_left();
        slow_check(&mut desk);
        desk.key(Key::L, Modifiers::COMMAND);
        desk.click(egui::pos2(600.0, 400.0));
        assert!(desk.picker.path.is_none(), "the field is gone");
        assert_eq!(desk.answer().unwrap(), ["/late"]);
    }

    #[test]
    fn what_gets_hidden_while_the_folder_loads_is_not_chosen() {
        let call = json!({"what": "open", "folders": true});
        let mut desk = Desk::ready("hide", &[".in/"], call);
        desk.key(Key::H, Modifiers::COMMAND);
        desk.pick(".in", Modifiers::NONE);
        let (ctx, files) = (desk.ctx.clone(), desk.picker.files.clone());
        desk.picker.again(&ctx);
        // Only this comes, and never the end of the list.
        desk.picker.load += 1;
        desk.key(Key::H, Modifiers::COMMAND);
        let (load, letters) = (desk.picker.load, BTreeSet::new());
        let news = News::Files {
            load,
            files,
            letters,
        };
        desk.picker.tx.send(Message::News(news)).unwrap();
        desk.frame(vec![]);
        assert!(desk.picker.loading && desk.names().is_empty());
        assert_eq!(
            desk.picker.next(Way::Button),
            Next::Shown(desk.folder.clone())
        );
    }
}
