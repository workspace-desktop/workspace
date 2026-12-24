//! Core's own look at a page, before a picture of it goes to Voice and before
//! a click lands on it. It trusts nothing that Voice says about either.
use super::{
    controls::{
        bus::page::{self, look, Page, Wanted},
        Geometry,
    },
    eyes::Picture,
    sites::{self, Ask, Gate},
    *,
};
use std::collections::HashSet;

pub(super) enum Why {
    /// Pictures wait for the address of this window.
    Pictures,
    /// The first question can then name the site.
    Watch(Box<ToCore>),
    /// The click waits for the words under it.
    Act(Box<Act>),
}

pub(super) struct Look {
    pub why: Why,
    window: String,
    app: String,
    title: String,
    /// When the app was asked, on CLOCK_MONOTONIC.
    asked: u64,
    /// It was also asked what the window shows.
    address: bool,
    result: async_channel::Receiver<Page>,
    pub until: Instant,
}

/// Core listens to a browser while a task sees it.
pub(super) struct Watch {
    windows: HashSet<String>,
    hits: async_channel::Receiver<page::Heard>,
    stop: page::Stop,
    /// The browser added more than Core could read. Its windows stay unsure
    /// for the task, and nobody listens any more.
    unsure: bool,
    gone: bool,
}

/// Pictures of a browser wait while its events wait longer than this.
const BEHIND: Duration = Duration::from_millis(250);

pub(super) struct Act {
    msg: ToCore,
    approved: bool,
    yes: Option<Yes>,
}

/// What the owner said yes to: this question, about these controls, in this
/// window. It is good for one step, and only if Core reads the same again.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Yes {
    question: String,
    window: String,
    controls: Vec<String>,
    /// Core could read no name for any of them.
    nameless: bool,
    /// The place was in a menu.
    pub(super) menu: bool,
}

/// What Core thinks of a step that Voice wants to take.
enum View {
    Go,
    Refuse,
    Stale,
    Ask(Yes),
    /// Into a site, an app or a game.
    Enter(Ask),
    /// Read the app first.
    Look(WindowInfo, Vec<Point>, bool),
}

fn now() -> u64 {
    crate::voice::monotonic_ns().unwrap_or_default()
}

pub(super) fn key(place: &Place, window: u64) -> String {
    match place {
        Place::Hidden { run } => format!("{run}/{window}"),
        _ => window.to_string(),
    }
}

/// Whether a click there would land in a menu or another popup.
fn in_menu(core: &WorkspaceCore, p: &Picture, at: Point) -> bool {
    p.output.is_some() && hands::lands(core, p, at).is_some_and(|(_, popup)| popup)
}

fn under(p: &Picture, at: Point) -> Option<&WindowInfo> {
    p.windows.iter().find(|w| {
        let a = w.area;
        (a.x..a.x + a.w).contains(&at.x) && (a.y..a.y + a.h).contains(&at.y)
    })
}

/// The windows that the step changes. A drag has two ends.
fn touched<'a>(p: &'a Picture, step: &Step) -> Vec<Option<&'a WindowInfo>> {
    match step {
        Step::Click { at, .. } => vec![under(p, *at)],
        Step::Drag { from, to } => vec![under(p, *from), under(p, *to)],
        Step::Type { .. } | Step::Press { .. } | Step::Hold { .. } => {
            vec![p.windows.iter().find(|w| w.focused)]
        }
        _ => vec![],
    }
}

impl WorkspaceCore {
    /// What stands between Voice and this window, as far as Core knows.
    pub(super) fn live_gate(&self, place: &Place, w: &WindowInfo) -> Gate {
        self.live_gate_since(place, w, 0)
    }

    /// The same for a picture that was taken at this time.
    pub(super) fn live_gate_since(&self, place: &Place, w: &WindowInfo, taken: u64) -> Gate {
        let window = key(place, w.window);
        self.live.sites.gate(&window, &w.title, &w.app, taken)
    }

    /// Whether this picture can show the page before the one Core knows.
    pub(super) fn live_moved(&self, place: &Place, w: &WindowInfo, taken: u64) -> bool {
        let sites = &self.live.sites;
        sites.web(&w.app) && sites.moved(&key(place, w.window), taken)
    }

    /// The question for the window the user most likely means. The other ones
    /// stay out of the picture until Voice goes there.
    pub(super) fn live_asks(&self, place: &Place, windows: &[WindowInfo]) -> Option<(u64, Ask)> {
        let mut asks = windows
            .iter()
            .filter_map(|w| match self.live_gate(place, w) {
                Gate::Ask(ask) => Some((w.focused, w.window, ask)),
                _ => None,
            });
        let first = asks.next()?;
        let (_, window, ask) = if first.0 {
            first
        } else {
            asks.find(|a| a.0).unwrap_or(first)
        };
        Some((window, ask))
    }
}

/// Plain words that Voice typed over all the text in a field.
pub(super) struct Searched {
    step: u64,
    window: String,
    path: String,
    /// Every key went out. Half a text can be an address.
    typed: bool,
}

impl Session {
    /// This step sent all of its keys.
    pub(super) fn typed(&mut self, id: u64) {
        if let Some(s) = self.searched.as_mut().filter(|s| s.step == id) {
            s.typed = true;
        }
    }

    /// Gives the reason back if Core cannot ask this app anything.
    fn start_look(
        &mut self,
        core: &mut WorkspaceCore,
        p: &Picture,
        w: &WindowInfo,
        at: &[Point],
        focus: bool,
        why: Why,
    ) -> Result<(), Why> {
        let window = key(&p.place, w.window);
        let sites = &core.live.sites;
        let web = sites.web(&w.app);
        let asked = now();
        let address =
            !matches!(why, Why::Act(_)) || core.live_gate_since(&p.place, w, asked) == Gate::Read;
        let wanted = (|| {
            let size = match &p.place {
                Place::Hidden { .. } => p.geometry.clone()?,
                _ => {
                    let (win, _) = core.window_by_id(w.window.try_into().ok()?)?;
                    Geometry::size(&win, &core.display_handle)?
                }
            };
            // The app would answer for the page below the menu.
            let menu = p.output.is_some()
                && (hands::menu_root(core).is_some() || at.iter().any(|at| in_menu(core, p, *at)));
            let middle = |a: Area| Point {
                x: a.x + a.w / 2.,
                y: a.y + a.h / 2.,
            };
            let caret = p.caret.filter(|_| w.focused).map(middle);
            let clicked = self.field.iter().filter(|(id, _)| *id == window);
            let seen = p.seen.iter().flat_map(|s| s.focused());
            Some(Wanted {
                pid: size.pid(),
                title: w.title.clone(),
                at: at
                    .iter()
                    .filter(|_| !menu)
                    .map(|at| size.local(w, *at))
                    .collect(),
                focus: focus && !menu,
                fields: clicked.map(|(_, path)| path.clone()).chain(seen).collect(),
                caret: caret.map(|at| size.local(w, at)),
                size: Some(size),
                address,
                browser: web,
                // A browser needs a moment until it offers its page for the
                // first time. One that answered before is only busy.
                patience: if web && (!sites.known(&window) || sites.reads(&window)) {
                    2500
                } else if web || !sites.looked_before(&window) {
                    400
                } else {
                    0
                },
            })
        })();
        let Some(wanted) = wanted else {
            return Err(why);
        };
        if web && address && !self.watch(core, &p.place, wanted.pid, &window) {
            return Err(why);
        }
        let Some((slot, socket, wake)) = self.reads.source(core, &p.place) else {
            return Err(why);
        };
        let (tx, result) = async_channel::bounded(1);
        let started = std::thread::Builder::new()
            .name("live-look".into())
            .spawn(move || {
                let _slot = slot;
                if let Some(socket) = socket().filter(|_| !tx.is_closed()) {
                    let _ = tx.try_send(look(&socket, &wanted, || tx.is_closed()));
                }
                drop(tx);
                wake.ping();
            });
        if started.is_err() {
            return Err(why);
        }
        self.look = Some(Look {
            why,
            window,
            app: w.app.clone(),
            title: w.title.clone(),
            asked,
            address,
            result,
            until: Instant::now() + Duration::from_secs(5),
        });
        Ok(())
    }

    /// Listen for the frames that this browser adds, so that one that shows
    /// only for a moment still counts. A window that gets no listener is
    /// unsure. False if Core can ask no app now.
    fn watch(&mut self, core: &mut WorkspaceCore, place: &Place, pid: u32, window: &str) -> bool {
        if let Some(w) = self.watches.get_mut(&pid) {
            if w.windows.len() < 64 || w.windows.contains(window) {
                w.windows.insert(window.into());
            } else {
                core.live.sites.unsure(window);
            }
            return true;
        }
        if self.watches.len() >= 4 {
            core.live.sites.unsure(window);
            return true;
        }
        let Some((slot, socket, wake)) = self.reads.source(core, place) else {
            return false;
        };
        // A watch lasts as long as the task. It would keep a place from the
        // looks.
        drop(slot);
        let (tx, hits) = async_channel::bounded(64);
        let found = move |heard| {
            let sent = tx.send_blocking(heard).is_ok();
            wake.ping();
            sent
        };
        if let Some(stop) = page::watch(socket, pid, found) {
            let windows = HashSet::from([window.to_string()]);
            let watch = Watch {
                windows,
                hits,
                stop,
                unsure: false,
                gone: false,
            };
            self.watches.insert(pid, watch);
        } else {
            core.live.sites.unsure(window);
        }
        true
    }

    /// A frame of a closed site that the browser showed closes its windows
    /// for the rest of the task, even if it is gone again.
    pub(super) fn check_watches(&mut self, core: &mut WorkspaceCore) {
        let sites = &mut core.live.sites;
        for w in self.watches.values_mut() {
            while let Ok(heard) = w.hits.try_recv() {
                match heard {
                    page::Heard::Sites(urls) if urls.iter().any(|u| sites.closes(u)) => {
                        tracing::debug!(
                            windows = w.windows.len(),
                            "a closed site showed in a frame"
                        );
                        for window in &w.windows {
                            sites.close(window);
                        }
                    }
                    page::Heard::Unsure => {
                        tracing::debug!(
                            windows = w.windows.len(),
                            "a browser added more than Core reads"
                        );
                        w.unsure = true;
                    }
                    page::Heard::Gone => w.gone = true,
                    _ => {}
                }
            }
            // A window that the task sees later counts as well.
            if w.unsure {
                for window in &w.windows {
                    sites.unsure(window);
                }
            }
        }
        // A browser that closed frees its place. One that Core could not
        // keep up with keeps it, so that nobody listens to it again.
        let runs = |pid: &u32| std::path::Path::new(&format!("/proc/{pid}")).exists();
        self.watches
            .retain(|pid, w| !w.gone || w.unsure && runs(pid));
    }

    #[cfg(test)]
    pub(super) fn late(&self, since: Option<Instant>) {
        self.watches.values().for_each(|w| w.stop.late(since));
    }

    /// The only watch is one of this process, and Core could not keep up.
    #[cfg(test)]
    pub(super) fn lose(&mut self, pid: u32) {
        let (_, mut w) = self.watches.drain().next().unwrap();
        (w.unsure, w.gone) = (true, true);
        self.watches.insert(pid, w);
    }

    /// Core listens to all it can, but not to the window it knew.
    #[cfg(test)]
    pub(super) fn crowd(&mut self, browsers: bool) {
        let (pid, mut w) = self.watches.drain().next().unwrap();
        if !browsers {
            w.windows = (0..64).map(|i| format!("other {i}")).collect();
            self.watches.insert(pid, w);
            return;
        }
        for pid in 1..=4 {
            let other = Watch {
                windows: HashSet::new(),
                hits: async_channel::bounded(1).1,
                stop: page::watch(Box::new(|| None), pid, |_| true).unwrap(),
                unsure: false,
                gone: false,
            };
            self.watches.insert(pid, other);
        }
    }

    /// Events of a browser in this picture wait to be read.
    pub(super) fn behind(&self, place: &Place, windows: &[WindowInfo]) -> bool {
        self.watches.values().any(|w| {
            // The listener tells first and is up to date after that, so ask
            // in the other order.
            (w.stop.behind() > BEHIND || !w.hits.is_empty())
                && windows
                    .iter()
                    .any(|i| w.windows.contains(&key(place, i.window)))
        })
    }

    /// Keep what the app said, or that it said nothing.
    fn learn(core: &mut WorkspaceCore, window: &str, w: (&str, &str), page: &Page, asked: u64) {
        let (title, app) = w;
        let sites = &mut core.live.sites;
        if !sites.web(app) {
            sites.learn_app(window, w, page.web, page.answered, (asked, now()));
            sites.learn_shell(window, page.shell);
        }
        if sites.web(app) {
            let found = sites.shown(page);
            sites.learn(window, title, found, asked);
            // A closed site that shows for a moment closes the window for
            // the rest of the task.
            if sites.gate(window, title, app, 0) == Gate::Never {
                sites.close(window);
            }
        }
    }

    /// Read the address before the first question, so that one question can
    /// cover both. False if there is nothing to read.
    pub(super) fn look_first(&mut self, core: &mut WorkspaceCore, msg: &ToCore) -> bool {
        let ToCore::Watch { place, .. } = msg else {
            return false;
        };
        let Some((p, w)) = core.live_source(place).and_then(|(_, output)| {
            let (p, _) = eyes::scene(core, place, &output?, eyes::FAST_EDGE)?;
            let w = p
                .windows
                .iter()
                .find(|w| core.live_gate(place, w) == Gate::Read)?;
            let w = w.clone();
            Some((p, w))
        }) else {
            return false;
        };
        let started = self.start_look(core, &p, &w, &[], false, Why::Watch(Box::new(msg.clone())));
        if started.is_err() {
            let window = key(place, w.window);
            Self::learn(core, &window, (&w.title, &w.app), &Page::default(), now());
            // Core asks about the screen now, and reads the other windows
            // before the first picture.
            return false;
        }
        true
    }

    /// The site on the screen, for the first question about this screen, and
    /// the names of the other windows that get a question of their own
    /// before Voice sees them.
    pub(super) fn first_site(core: &WorkspaceCore, place: &Place) -> (Option<Ask>, Vec<String>) {
        let found = (|| {
            let output = core.live_source(place)?.1?;
            let (p, _) = eyes::scene(core, place, &output, eyes::FAST_EDGE)?;
            Some((p.bounds, core.live_asks(place, &p.windows)))
        })();
        let Some((bounds, first)) = found else {
            return (None, vec![]);
        };
        let mut others = vec![];
        // Only a site that Core could read shares the first question. Any
        // other window gets a question of its own, so that a yes to the
        // screen is no yes to it.
        let first = match first {
            Some((_, ask)) if !ask.key.starts_with("site ") => {
                others.push(ask.name);
                None
            }
            first => first,
        };
        for w in eyes::candidates(core, place, bounds) {
            if first.as_ref().is_some_and(|(id, _)| *id == w.window) {
                continue;
            }
            if let Gate::Ask(ask) = core.live_gate(place, &w) {
                if !others.contains(&ask.name) && others.len() < 8 {
                    others.push(ask.name);
                }
            }
        }
        (first.map(|(_, ask)| ask), others)
    }

    pub(super) fn check_look(&mut self, core: &mut WorkspaceCore) -> Result<(), ()> {
        let Some(l) = &self.look else {
            return Ok(());
        };
        let renamed = matches!(l.why, Why::Pictures)
            && self.waiting.front().is_some_and(|w| {
                let w = &w.picture;
                w.windows
                    .iter()
                    .any(|i| key(&w.place, i.window) == l.window && self.renamed(core, &w.place, i))
            });
        let page = match l.result.try_recv() {
            Ok(page) => page,
            Err(async_channel::TryRecvError::Empty) if !renamed && Instant::now() < l.until => {
                return Ok(())
            }
            Err(_) => Default::default(),
        };
        let l = self.look.take().ok_or(())?;
        if renamed && page.urls.is_none() {
            // Nobody has to answer for a title that is gone.
            core.live.sites.forget(&l.window);
            return Ok(());
        }
        // A busy app gets another chance. Until then no picture leaves.
        let busy = !page.answered && core.live.sites.told(&l.window, &l.title, l.asked);
        if l.address && !busy {
            Self::learn(core, &l.window, (&l.title, &l.app), &page, l.asked);
        }
        match l.why {
            Why::Pictures => Ok(()),
            Why::Watch(msg) => self.handle(core, *msg, false),
            Why::Act(act) => {
                self.found = Some(page);
                self.yes = act.yes;
                let done = self.handle(core, act.msg, act.approved);
                self.yes = None;
                self.found = None;
                done
            }
        }
    }

    /// This window of a browser has another title by now. The app knows it only
    /// by that one, so no look at this picture could find its page.
    fn renamed(&self, core: &WorkspaceCore, place: &Place, w: &WindowInfo) -> bool {
        if !core.live.sites.web(&w.app) {
            return false;
        }
        let now = if matches!(place, Place::Hidden { .. }) {
            // A newer picture says it.
            let mut newer = self.waiting.iter().rev().map(|n| &n.picture);
            newer.find(|p| p.place == *place).and_then(|p| {
                let same = p.windows.iter().find(|i| i.window == w.window)?;
                Some(same.title.clone())
            })
        } else {
            let id = w.window.try_into().ok();
            id.and_then(|id| core.window_by_id(id))
                .map(|(win, _)| eyes::title_of(&crate::overview::window_metadata(&win).0))
        };
        now.is_some_and(|title| title != w.title)
    }

    /// Pictures that wait until Core knows what they show. Only this sends a
    /// page to Voice for the first time.
    pub(super) fn check_waiting(&mut self, core: &mut WorkspaceCore) -> Result<(), ()> {
        self.blocked = false;
        while self.look.is_none() && self.prompt.is_none() {
            let Some(mut w) = self.waiting.pop_front() else {
                break;
            };
            w.tasks
                .retain(|t| self.grants.get(t).is_some_and(|g| !g.paused));
            if w.tasks.is_empty() {
                continue;
            }
            let place = w.picture.place.clone();
            let gates: Vec<_> = w
                .picture
                .windows
                .iter()
                .map(|i| (i.clone(), core.live_gate_since(&place, i, w.at_ns)))
                .collect();
            let renamed: Vec<_> = gates
                .iter()
                .filter(|(i, _)| self.renamed(core, &place, i))
                .map(|(i, _)| i.window)
                .collect();
            for window in &renamed {
                core.live.sites.forget(&key(&place, *window));
            }
            let old = !renamed.is_empty()
                || gates
                    .iter()
                    .any(|(i, _)| core.live_moved(&place, i, w.at_ns));
            let read = gates
                .iter()
                .find(|(i, g)| *g == Gate::Read && !renamed.contains(&i.window));
            if let Some((shown, _)) = gates.iter().find(|(_, g)| *g == Gate::Never) {
                // A task that worked in this window ends. Every other one
                // gets a picture without it.
                for task in w.tasks {
                    let worked = matches!(place, Place::Hidden { .. } | Place::Window { .. })
                        || self.grants[&task]
                            .pictures
                            .back()
                            .is_some_and(|p| p.windows.iter().any(|o| o.window == shown.window));
                    if worked {
                        self.refuse(core, task)?;
                    } else {
                        self.retry(&[task]);
                    }
                }
            } else if let Some((i, _)) = read {
                let window = key(&place, i.window);
                // Say why Voice gets no picture while a tab preview shows.
                let preview = core.live.sites.holds(&window);
                if preview != self.preview {
                    self.preview = preview;
                    core.queue_redraw();
                }
                let gap = now().saturating_sub(w.at_ns) / 1_000;
                tracing::debug!(gap_us = gap, "Core reads the app for a picture");
                let failed = self
                    .start_look(core, &w.picture, i, &[], false, Why::Pictures)
                    .is_err();
                if failed {
                    Self::learn(core, &window, (&i.title, &i.app), &Page::default(), now());
                }
                // Behind a tab preview the gate still wants a look for some
                // seconds. Core has other work until then.
                self.blocked = failed && core.live_gate_since(&place, i, w.at_ns) == Gate::Read;
                self.waiting.push_front(w);
                if self.blocked {
                    break;
                }
            } else if old {
                // It can show the page before this one. Take another.
                for task in &w.tasks {
                    if let Some(g) = self.grants.get_mut(task) {
                        g.next = Instant::now();
                    }
                }
                self.retry(&w.tasks);
                self.renew(core, &w.tasks);
            } else if self.behind(&place, &w.picture.windows) {
                // A frame that the browser showed may still be unread. The
                // listener wakes Core when it is done, or gives up within a
                // second.
                self.waiting.push_front(w);
                self.blocked = true;
                break;
            } else if let Some((_, ask)) = core.live_asks(&place, &w.picture.windows) {
                let task = w.tasks[0];
                self.waiting.push_front(w);
                // A dialog may not cut off a sentence.
                self.blocked = core.voice.recording();
                if !self.blocked {
                    self.ask_site(core, task, ask)?;
                }
                break;
            } else {
                if self.preview {
                    self.preview = false;
                    core.queue_redraw();
                }
                self.publish(core, &w.tasks, w.picture, w.at_ns, w.fd)?;
            }
        }
        Ok(())
    }

    /// The task ended or was paused. A step that waits for Core's look gets
    /// its answer now.
    pub(super) fn cancel_look(&mut self, task: TaskId) -> Result<(), ()> {
        let own = |l: &mut Look| matches!(&l.why, Why::Act(a) if matches!(a.msg, ToCore::Act { task: t, .. } if t == task));
        match self.look.take_if(own).map(|l| l.why) {
            Some(Why::Act(act)) => self.answer(act.msg, Outcome::Paused),
            _ => Ok(()),
        }
    }

    fn ask_site(&mut self, core: &mut WorkspaceCore, task: TaskId, ask: Ask) -> Result<(), ()> {
        // Nothing has to repeat after the answer, so any message will do.
        let request = ToCore::Use { task, frame: 0 };
        let place = self.grants.get(&task).map(|g| &g.place);
        let hands =
            core.live.settings.real == Real::Use || matches!(place, Some(Place::Hidden { .. }));
        self.ask(core, request, "Let Voice in?", &ask.question(hands))?;
        match &mut self.prompt {
            Some(p) => p.site = Some(ask.key),
            // Another dialog is open.
            None => self.refuse_waiting(core)?,
        }
        Ok(())
    }

    pub(super) fn refuse_waiting(&mut self, core: &mut WorkspaceCore) -> Result<(), ()> {
        for w in std::mem::take(&mut self.waiting) {
            for task in w.tasks {
                self.refuse(core, task)?;
            }
        }
        Ok(())
    }

    fn refuse(&mut self, core: &mut WorkspaceCore, task: TaskId) -> Result<(), ()> {
        let Some(place) = self.grants.get(&task).map(|g| g.place.clone()) else {
            return Ok(());
        };
        self.leave(core, task)?;
        self.send(ToHelper::Watching {
            task,
            place,
            result: Outcome::Declined,
        })
    }

    /// A hidden screen sends a picture only if something asks for it.
    fn renew(&self, core: &WorkspaceCore, tasks: &[TaskId]) {
        for g in tasks.iter().filter_map(|t| self.grants.get(t)) {
            if let Place::Hidden { run } = &g.place {
                core.shared.agents.live_watch(run, Some((g.edge, g.rate)));
            }
        }
    }

    /// Core's own judgement of a step. It asks the app again for each one.
    fn view(&self, core: &WorkspaceCore, p: &Picture, step: &Step, words: bool) -> View {
        let sites = &core.live.sites;
        let ask = words || core.live.settings.strict;
        let points = steps::reads(step).0;
        let menu = points.iter().any(|at| in_menu(core, p, *at));
        let question = |question: String| {
            View::Ask(Yes {
                question,
                window: String::new(),
                controls: vec![],
                nameless: false,
                menu,
            })
        };
        let link = match step {
            Step::OpenLink { url } => Some(url.clone()),
            Step::Desktop {
                tool: voice_protocol::Tool::OpenWebsite { address },
            } if address.contains("://") => Some(address.clone()),
            Step::Desktop {
                tool: voice_protocol::Tool::OpenWebsite { address },
            } => Some(format!("https://{address}")),
            _ => None,
        };
        if let Some(url) = link {
            if sites.own.bans_link(&url) {
                return View::Refuse;
            }
            // In the browser of the owner the address itself can carry words
            // out, so the question comes before it opens.
            if p.output.is_some() {
                match sites.opens(&url) {
                    Gate::Open => {}
                    Gate::Ask(ask) => return View::Enter(ask),
                    _ => return View::Refuse,
                }
            }
        }
        let windows = touched(p, step);
        if windows.is_empty() {
            let other = match step {
                _ if !words => None,
                Step::Focus { .. } => Some("Switch to another window?"),
                Step::Scroll { .. } => Some("Scroll here?"),
                _ => Some("Move the pointer here?"),
            };
            return hands::confirmation(core, p, step, ask)
                .or(other.map(String::from))
                .map_or(View::Go, question);
        }
        // A menu can hang out over another window or none. No picture shows
        // it, so Voice can't mean it.
        let lands = |at: &Point| hands::lands(core, p, *at).map(|(window, _)| window);
        if p.output.is_some()
            && points
                .iter()
                .zip(&windows)
                .any(|(at, w)| lands(at).is_some_and(|id| w.is_none_or(|w| w.window != id)))
        {
            return View::Refuse;
        }
        // The step finds out by itself that it has no target.
        let Some(w) = windows[0] else {
            return View::Go;
        };
        if windows
            .iter()
            .any(|o| o.is_none_or(|o| o.window != w.window))
        {
            return View::Refuse;
        }
        let window = key(&p.place, w.window);
        // Every step in a terminal has a question of its own.
        if let Some(q) = hands::confirmation(core, p, step, false) {
            return question(q);
        }
        #[cfg(test)]
        if sites.trusting {
            return match steps::judge(
                step,
                &steps::Where {
                    ask,
                    ..Default::default()
                },
            ) {
                steps::Verdict::Ask(q) if ask => question(q),
                _ => View::Go,
            };
        }
        let game = sites::game(&w.app);
        if game && !ask {
            match sites.plays(&w.app) {
                Gate::Open => {}
                Gate::Ask(ask) => return View::Enter(ask),
                _ => return View::Refuse,
            }
        }
        let web = sites.web(&w.app);
        let (places, focus) = steps::reads(step);
        let page = self.found.as_ref();
        if !game && page.is_some_and(|p| p.spots.iter().any(Option::is_some)) && menu {
            // It opened over the place that Core has just read.
            return View::Stale;
        }
        if page.is_none() && !game && (web || focus || !places.is_empty()) {
            return View::Look(w.clone(), places, focus);
        }
        match core.live_gate(&p.place, w) {
            Gate::Never => return View::Refuse,
            Gate::Open if !web || !sites.moved(&window, p.taken) => {}
            _ => return View::Stale,
        }
        let spots = || page.iter().flat_map(|p| p.spots.iter().flatten());
        if spots().any(|s| s.link.as_ref().is_some_and(|l| sites.own.bans_link(l))) {
            return View::Refuse;
        }
        if let Step::Type { text, .. } = step {
            let text = text.trim();
            if web && (sites.own.bans_link(text) || sites.own.bans_link(&format!("https://{text}")))
            {
                return View::Refuse;
            }
        }
        let searched = self
            .searched
            .as_ref()
            .filter(|s| s.typed && s.window == window);
        let verdict = steps::judge(
            step,
            &steps::Where {
                page,
                browser: web && sites.reads(&window),
                mail: sites.reads_only(&window, &w.app) || self.writes_mail(p, spots()),
                private: sites.private(&window),
                game,
                searched: searched.map(|s| s.path.as_str()),
                ask,
                away: spots().all(|s| {
                    let link = s.link.as_ref();
                    link.is_some_and(|l| sites.leads_away(&window, l))
                }),
            },
        );
        match verdict {
            steps::Verdict::Pass => View::Go,
            steps::Verdict::Refuse => View::Refuse,
            steps::Verdict::Ask(question) => {
                let focus = page.iter().flat_map(|p| p.focus.iter());
                let mut controls = spots().chain(focus.clone());
                View::Ask(Yes {
                    nameless: controls.all(|s| s.label().is_empty()),
                    question: match sites.name(&window) {
                        Some(site) if web => format!("{question}\n\nOn {site}."),
                        _ => format!("{question}\n\nIn {}.", sites::app_name(&w.app)),
                    },
                    window,
                    controls: spots().chain(focus).map(|s| s.path.clone()).collect(),
                    menu,
                })
            }
        }
    }

    /// A menu is now over the place that this step presses, or another window
    /// has it. After a yes to a place in a menu of the same window, that is
    /// fine.
    pub(super) fn covered(
        &self,
        core: &WorkspaceCore,
        task: TaskId,
        frame: u64,
        step: &Step,
        menu: bool,
    ) -> bool {
        let Ok(p) = self.picture(task, frame) else {
            return false;
        };
        let windows = touched(p, step);
        let points = steps::reads(step).0;
        p.output.is_some()
            && points.iter().zip(windows).any(|(at, w)| {
                hands::lands(core, p, *at).is_some_and(|(id, popup)| {
                    // The menu of a game belongs to it.
                    w.is_none_or(|w| w.window != id || popup && !menu && !sites::game(&w.app))
                })
            })
    }

    /// A page with a button to write or send a message is a mailbox, also if
    /// its address is on no list.
    fn writes_mail<'a>(
        &self,
        p: &Picture,
        spots: impl Iterator<Item = &'a controls::bus::page::Spot>,
    ) -> bool {
        use voice_protocol::harmless::writes_mail;
        let told = p.seen.iter().flat_map(|s| s.buttons());
        spots.into_iter().any(|s| writes_mail(&s.label()))
            || told.into_iter().any(|b| writes_mail(&b))
    }

    /// Act on that judgement. None means that the step may go on.
    pub(super) fn viewed(
        &mut self,
        core: &mut WorkspaceCore,
        msg: &ToCore,
        approved: bool,
        yes: Option<Yes>,
    ) -> Option<Result<(), ()>> {
        let ToCore::Act {
            id,
            task,
            frame,
            step,
            words,
            ..
        } = msg
        else {
            return None;
        };
        let (id, task) = (*id, *task);
        let p = self.picture(task, *frame).ok()?.clone();
        match self.view(core, &p, step, words.is_some()) {
            View::Go => {
                self.note_field(id, &p, step);
                None
            }
            View::Refuse => Some(self.reply(id, Outcome::NotAllowed)),
            View::Stale => {
                self.retry(&[task]);
                Some(self.reply(id, changed(approved)))
            }
            View::Ask(now) => {
                if approved {
                    // The question about a paste has shown the text itself.
                    let same = match &yes {
                        Some(yes) => *yes == now,
                        None => cfg!(test) || paste::requested(core, &p, step),
                    };
                    // The question said that Core can't read this place. Now
                    // it can, because the page was still loading.
                    let named =
                        yes.is_some_and(|y| y.window == now.window && y.nameless && !now.nameless);
                    let harmless = || matches!(self.view(core, &p, step, false), View::Go);
                    if same || named && harmless() {
                        self.note_field(id, &p, step);
                        return None;
                    }
                    if !named {
                        self.retry(&[task]);
                        return Some(self.reply(id, Outcome::Changed));
                    }
                }
                if paste::requested(core, &p, step) {
                    if !matches!(step, Step::Press { .. })
                        || p.snapshot.is_none()
                        || hands::menu_root(core).is_some()
                    {
                        return Some(self.reply(id, Outcome::NotAllowed));
                    }
                    return Some(self.preview_paste(core, task, msg.clone()));
                }
                let (heading, body) =
                    step_prompt(self.title(task), &now.question, words.as_deref());
                let asked = self.ask(core, msg.clone(), heading, &body);
                if let Some(p) = &mut self.prompt {
                    p.yes = Some(now);
                }
                Some(asked)
            }
            View::Enter(ask) => {
                let asked = self.ask(core, msg.clone(), "Let Voice in?", &ask.question(true));
                if let Some(p) = &mut self.prompt {
                    p.site = Some(ask.key);
                    // A yes lets Voice in. It says nothing about this step.
                    p.approved = approved;
                    p.yes = yes;
                }
                Some(asked)
            }
            View::Look(w, at, focus) => {
                let act = Box::new(Act {
                    msg: msg.clone(),
                    approved,
                    yes,
                });
                match self.start_look(core, &p, &w, &at, focus, Why::Act(act)) {
                    Ok(()) => Some(Ok(())),
                    Err(Why::Act(act)) => {
                        let window = key(&p.place, w.window);
                        let page = Page::default();
                        Self::learn(core, &window, (&w.title, &w.app), &page, now());
                        self.found = Some(page);
                        let done = self.viewed(core, msg, approved, act.yes);
                        self.found = None;
                        done
                    }
                    Err(_) => Some(Err(())),
                }
            }
        }
    }

    /// Remember the field of a click, and the one that Voice types into.
    fn note_field(&mut self, id: u64, p: &Picture, step: &Step) {
        // Whatever this step does, the words from before may be gone. If not all
        // of them came, no later step makes them whole, whatever its number.
        let looks = matches!(step, Step::Move { .. } | Step::Scroll { .. });
        self.searched.take_if(|s| !looks || !s.typed);
        let Some(page) = &self.found else { return };
        let windows = touched(p, step);
        let Some(w) = windows.first().copied().flatten() else {
            return;
        };
        let window = key(&p.place, w.window);
        match step {
            Step::Click { .. } => {
                let field = page.spots.iter().flatten().find(|s| s.field());
                self.field = field.map(|s| (window, s.path.clone()));
            }
            Step::Type { .. } => {
                let field = page.focus.as_ref();
                self.searched = field
                    .filter(|_| steps::types_search(step))
                    .map(|f| Searched {
                        step: id,
                        window,
                        path: f.path.clone(),
                        typed: false,
                    });
            }
            _ => {}
        }
    }
}
