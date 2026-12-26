//! Core owns all grants. A watch requests one, and neither a task status nor
//! a picture number can grant access. Physical input never waits for the peer.
mod companion;
pub(crate) mod controls;
mod draw;
pub(crate) mod eyes;
mod fresh;
mod hands;
pub(crate) mod keys;
mod launch;
mod look;
mod paste;
mod pill;
pub(crate) mod purpose;
pub(crate) mod sites;
mod steps;
mod ui;
mod wire;

use crate::{shellcfg::ConfigDoc, WorkspaceCore};
use calloop::{
    generic::Generic,
    timer::{TimeoutAction, Timer},
    Interest, Mode, PostAction, RegistrationToken,
};
use smithay::output::Output;
use std::{
    collections::{HashMap, VecDeque},
    os::unix::net::UnixStream,
    rc::Rc,
    time::{Duration, Instant},
};
use voice_protocol::live::*;

const LEASE: Duration = Duration::from_secs(1800);
const LIMIT: usize = 16;
/// How long an app needs to show what a step did.
const DRAWS: Duration = Duration::from_millis(40);
/// Apps fade their colors when a dialog of Core takes the focus and gives it
/// back. GTK needs 200 ms.
const FADES: Duration = Duration::from_millis(300);

/// How long the user's hand must rest before Voice clicks or types again.
const HAND_REST: Duration = Duration::from_secs(1);
/// How often Core looks again whether a waiting picture may go on.
const RETRY: Duration = Duration::from_millis(20);

pub(in crate::live) fn state_file(name: &str) -> Option<std::path::PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(std::path::Path::new(&std::env::var_os("HOME")?).join(".local/state")))
        .filter(|p| p.is_absolute())?;
    Some(state.join("workspace").join(name))
}

/// What Voice may do on the real screens.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Real {
    #[default]
    Nothing,
    /// Look, answer and draw. No step reaches an app.
    See,
    Use,
}

#[derive(Default, PartialEq)]
struct Settings {
    enabled: bool,
    real: Real,
    strict: bool,
}

impl Settings {
    fn read(doc: &ConfigDoc) -> Self {
        let ConfigDoc::Parsed(doc) = doc else {
            return Self::default();
        };
        let live = &doc["agent"]["live"];
        Self {
            enabled: live["enabled"] == true,
            real: match &live["realScreen"] {
                serde_json::Value::String(s) if s == "see" => Real::See,
                serde_json::Value::String(s) if s == "use" => Real::Use,
                // One switch gave eyes and hands before. Only the owner can
                // give the hands again.
                serde_json::Value::Null if live["realApps"] == true => Real::See,
                _ => Real::Nothing,
            },
            strict: live["askEachStep"] == true,
        }
    }
}

type Render = Rc<dyn Fn(&mut WorkspaceCore) -> bool>;

// A connector can come back with another monitor attached. Only carry
// consent across a disconnect if a unique serial identifies the panel.
#[derive(PartialEq)]
enum Screen {
    Monitor(crate::edid::MonitorIdentity),
    Connected(Output),
}

impl Screen {
    fn for_output(core: &WorkspaceCore, output: &Output) -> Self {
        use crate::displays::OutputMeta;
        if let Some(meta) = output.user_data().get::<OutputMeta>() {
            if !meta.identity.serial.trim_matches(['0', ' ']).is_empty()
                && !core.space.outputs().any(|o| {
                    o != output
                        && o.user_data()
                            .get::<OutputMeta>()
                            .is_some_and(|other| other.identity == meta.identity)
                })
            {
                return Self::Monitor(meta.identity.clone());
            }
        }
        Self::Connected(output.clone())
    }
}

pub(crate) struct Live {
    pub(crate) sites: sites::Sites,
    pub(crate) fields: purpose::Fields,
    settings: Settings,
    approved: Vec<(Screen, String)>,
    escape: Option<Instant>,
    swallowed: Option<String>,
    kept: Option<(u32, std::os::fd::OwnedFd)>,
    session: Option<Box<Session>>,
    pub nested: Option<Render>,
}

struct Starting {
    task: TaskId,
    watch: ToCore,
    result: async_channel::Receiver<crate::agent::live::OwnedRun>,
}
struct Session {
    reads: controls::Reads,
    owned: HashMap<TaskId, crate::agent::live::OwnedRun>,
    starting: Option<Starting>,
    memory: Option<(calloop::ping::Ping, RegistrationToken)>,
    memory_until: Option<Instant>,
    /// Pictures wait for the preview of another tab to go.
    preview: bool,
    ui: draw::Ui,
    pills: HashMap<Output, pill::Pill>,
    /// The W in each pill, and the one on the desktop.
    faces: HashMap<Output, crate::assistant::Face>,
    companion: Option<Box<companion::Companion>>,
    status: Option<Status>,
    pin: Option<(TaskId, eyes::Picture)>,
    workspace: usize,
    drawing: bool,
    socket: UnixStream,
    source: RegistrationToken,
    timer: Option<(Instant, RegistrationToken)>,
    /// Voice is silent and has no task since then.
    rested: Option<Instant>,
    grants: HashMap<TaskId, Grant>,
    prompt: Option<Prompt>,
    reading: Option<paste::Reading>,
    queue: VecDeque<ToCore>,
    /// Requests that need a dialog, while the user speaks.
    later: VecDeque<ToCore>,
    title_deadline: Option<Instant>,
    awaiting_transcript: bool,
    taken_over: bool,
    /// When the user took over, on CLOCK_MONOTONIC.
    taken_at: u64,
    /// The hand came before Voice had used the screen. There was no work to
    /// protect, so the next sentence needs no name.
    only_words: bool,
    /// The last sentence was a stop or a refusal. Only work that still runs
    /// may go on, until the user asks for something.
    refused: bool,
    /// The words are in and Voice has not used the screen for them yet. Holds
    /// how far the pointer has moved since.
    expecting: Option<f64>,
    /// When the user last used the mouse or the keyboard. Looking and
    /// answering go on. Voice's own clicks and keys wait until the hand has
    /// rested for `HAND_REST`.
    hand: Option<Instant>,
    can_show: bool,
    motion_grace: Option<(Instant, f64)>,
    idle: Instant,
    next_frame: u64,
    /// A picture of the screen from before this shows a step half done, or an
    /// app that still fades. On CLOCK_MONOTONIC in nanoseconds.
    acted: u64,
    pictures: wire::Pictures,
    held: Option<hands::Held>,
    typing: Option<hands::Typing>,
    readback: Option<eyes::Readback>,
    copy: Option<eyes::Copy>,
    worker: Option<eyes::Worker>,
    references: fresh::Cache,
    /// What the user said yes to, for the step that repeats now.
    yes: Option<look::Yes>,
    /// The step that may paste, and the number of the clipboard it was for.
    paste: Option<(u64, u64)>,
    look: Option<look::Look>,
    watches: HashMap<u32, look::Watch>,
    /// What Core read for the step that repeats now.
    found: Option<controls::bus::page::Page>,
    /// The window and the field of the last click.
    field: Option<(String, String)>,
    /// The field that Voice typed plain words into just now.
    searched: Option<look::Searched>,
    waiting: VecDeque<eyes::Waiting>,
    /// The first of these can't go on yet, and nothing may tell when it can.
    blocked: bool,
    /// Core ended the grants of these tasks, but they can ask for one again.
    /// What it learned about the windows stays for them.
    moving: std::collections::HashSet<TaskId>,
    checking: Option<eyes::Check>,
    hidden_input: Option<eyes::PendingInput>,
}

struct Grant {
    next_read: Option<Instant>,
    done: bool,
    takeover: bool,
    spoken: bool,
    /// Voice paused it, not the user. To the user it still runs, and Voice may
    /// go on once the words are in and refuse nothing.
    early: bool,
    place: Place,
    output: Option<Output>,
    until: Instant,
    edge: u32,
    rate: u8,
    paused: bool,
    paused_at: Instant,
    interval: Duration,
    next: Instant,
    dirty: bool,
    refresh: bool,
    pictures: VecDeque<eyes::Picture>,
    /// The picture the helper decides on. It stays until the next one.
    in_use: Option<u64>,
}

struct Prompt {
    #[cfg(test)]
    body: String,
    /// What a yes is for, unless it is only about the site.
    yes: Option<look::Yes>,
    approved: bool,
    /// The site or the app that a yes lets Voice into.
    site: Option<String>,
    paste: Option<paste::Preview>,
    request: ToCore,
    screen: Option<Output>,
    owner: async_channel::WeakSender<String>,
    result: async_channel::Receiver<String>,
    answer: Option<bool>,
    settle: Option<Instant>,
    until: Instant,
}

impl Live {
    pub fn new() -> Self {
        Self {
            fields: Default::default(),
            sites: crate::cfgwatch::with_document(sites::Sites::new),
            settings: crate::cfgwatch::with_document(Settings::read),
            session: None,
            kept: None,
            approved: vec![],
            escape: None,
            swallowed: None,
            nested: None,
        }
    }

    pub fn enabled(&self) -> bool {
        self.settings.enabled
    }

    /// What the screen tasks do now, in one word for the label of a
    /// conversation.
    pub(crate) fn task_word(&self) -> Option<&'static str> {
        let s = self.session.as_ref()?;
        if s.prompt.is_some() {
            return Some("Waiting for you");
        }
        let open: Vec<_> = s.grants.values().filter(|g| !g.done).collect();
        if let Some(g) = open.iter().find(|g| !g.paused) {
            return Some(if g.output.is_some() {
                "Looking"
            } else {
                "Working"
            });
        }
        (!open.is_empty()).then_some("Paused")
    }

    /// Whether Voice may see the real screens, and whether it may use them.
    pub(crate) fn real_screen(&self) -> (bool, bool) {
        let see = self.settings.enabled && self.settings.real != Real::Nothing;
        (see, see && self.settings.real == Real::Use)
    }

    /// Whether Core keeps Voice out of this app, so a look leaves it out.
    pub(crate) fn closed_app(&self, app: &str) -> bool {
        self.sites.own.bans_app(app)
    }
    #[cfg(test)]
    pub fn now_idle(&mut self) {
        self.settings.enabled = true;
        if let Some(s) = &mut self.session {
            s.idle = Instant::now();
        }
    }
    #[cfg(test)]
    pub fn heard(&self) -> Option<&str> {
        let status = self.session.as_ref()?.status.as_ref()?;
        Some(&status.heard)
    }
    #[cfg(test)]
    pub fn deciding(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.prompt.is_some())
    }
    pub fn turn_finished(&mut self) {
        // A regular voice reply can arrive just before the first Watch on fd 4.
        if let Some(s) = &mut self.session {
            if s.grants.is_empty() && !s.busy() && s.queue.is_empty() && s.later.is_empty() {
                s.idle = Instant::now() + Duration::from_secs(60);
            }
        }
    }

    /// How the tasks are going, while there are any.
    pub(crate) fn mood(&self) -> Option<crate::assistant::Mood> {
        let session = self.session.as_ref().filter(|_| !self.rests())?;
        Some(session.mood().0)
    }

    /// No task runs, waits, asks or is about to start.
    pub(crate) fn rests(&self) -> bool {
        use voice_protocol::live::TaskState;
        self.session.as_ref().is_none_or(|s| {
            let over = |state| {
                matches!(
                    state,
                    TaskState::Done | TaskState::Stopped | TaskState::Failed
                )
            };
            s.grants.values().all(|g| g.done)
                && !s.busy()
                && s.queue.is_empty()
                && s.later.is_empty()
                && s.memory_until.is_none()
                && s.status
                    .as_ref()
                    .is_none_or(|s| s.tasks.iter().all(|t| over(t.state)))
        })
    }

    pub(crate) fn button_pending(&self) -> bool {
        self.swallowed.is_some()
    }
    pub(crate) fn has_permission(&self) -> bool {
        !self.approved.is_empty() || self.sites.has_answers()
    }

    /// The user drags the W, so the pointer is ours.
    pub(crate) fn dragging(&self) -> bool {
        self.session.as_ref().is_some_and(|s| s.dragging_face())
    }

    pub fn connected(&self) -> bool {
        self.session.is_some()
    }

    /// The tasks on a screen that are paused, or that run. One that Voice only
    /// holds until the words are in still runs.
    pub fn unfinished(&self, paused: bool) -> Vec<TaskId> {
        let grants = self.session.iter().flat_map(|s| &s.grants);
        grants
            .filter(|(_, g)| !g.done && (g.paused && !g.early) == paused)
            .map(|(task, _)| *task)
            .collect()
    }

    /// What "go on" means: the tasks of the last pause. An older task of the
    /// same window or screen stays paused, because a newer one took its place.
    fn paused_last(&self) -> Vec<TaskId> {
        let Some(s) = &self.session else {
            return vec![];
        };
        let paused = |g: &&Grant| !g.done && g.paused && !g.early;
        let Some(last) = s.grants.values().filter(paused).map(|g| g.paused_at).max() else {
            return vec![];
        };
        let together = |g: &&Grant| paused(g) && last - g.paused_at < Duration::from_secs(1);
        s.grants
            .iter()
            .filter(|(id, g)| {
                let newer = |(other, o): (&TaskId, &Grant)| {
                    together(&o) && o.place == g.place && other.0 > id.0
                };
                together(g) && !s.grants.iter().any(newer)
            })
            .map(|(id, _)| *id)
            .collect()
    }

    // A title or app id can change without a buffer commit.
    pub(crate) fn metadata_changed(&mut self) {
        if let Some(s) = &mut self.session {
            for g in s.grants.values_mut() {
                if !g.paused && g.output.is_some() {
                    g.dirty = true;
                }
            }
        }
    }

    pub fn damaged(&mut self, output: &Output) {
        if let Some(s) = &mut self.session {
            for g in s.grants.values_mut() {
                if !g.paused && g.output.as_ref() == Some(output) {
                    g.dirty = true;
                }
            }
        }
    }
}

fn screen_consent(
    title: &str,
    screen: &str,
    recipient: &str,
    (site, others): (Option<&sites::Ask>, &[String]),
    hands: bool,
) -> String {
    let mut site = site.map_or_else(String::new, |s| {
        format!(" This includes {}. {}", s.name, s.note)
    });
    if !others.is_empty() {
        let names = others.join(", ");
        site += &format!(
            " Workspace asks you again before Voice sees {names}, or any other window that needs a question."
        );
    }
    let site = site.trim_end();
    if !hands {
        return format!("{title:?}\n\nVoice can look at apps on {screen}.{site} It can answer, circle things and write notes. It can't click or type there. Pictures go to {recipient}.\n\nThis covers later spoken tasks until you lock the screen, log out, press Stop or Escape twice, or turn off access. Voice asks again for each new site.");
    }
    format!("{title:?}\n\nVoice can see, click and type in apps on {screen}.{site} It can open apps and links. Pictures go to {recipient}.\n\nThis covers later spoken tasks until you lock the screen, log out, press Stop or Escape twice, or turn off access. Voice asks again for each new site. While you use the mouse or keyboard, Voice does not click or type.")
}

// The user has answered a question about this step. Say that it changed, so
// that the helper does not put the same question again.
fn changed(approved: bool) -> Outcome {
    if approved {
        Outcome::Changed
    } else {
        Outcome::Stale
    }
}

/// Core's question comes first. What Voice wrote stands below it, with its name.
fn step_prompt(title: &str, question: &str, words: Option<&str>) -> (&'static str, String) {
    let words = words.map_or_else(String::new, |w| format!("\n\n{}", steps::said(w)));
    let body = format!("{question}{words}\n\nVoice calls this task {title:?}.");
    ("Allow this step?", body)
}

impl Session {
    fn busy(&self) -> bool {
        self.starting.is_some()
            || self.checking.is_some()
            || self.prompt.is_some()
            || self.reading.is_some()
            || self.typing.is_some()
            || self.hidden_input.is_some()
    }

    /// False if the queue is full. While a click waits for its result, Voice
    /// reports its status and asks for the controls of each new picture. Only
    /// its newest request counts, and the newest report, unless a task began,
    /// ended or changed in between.
    fn enqueue(&mut self, msg: ToCore) -> bool {
        let states = |s: &Status| {
            s.tasks
                .iter()
                .map(|t| (t.task, t.state))
                .collect::<Vec<_>>()
        };
        for i in (0..self.queue.len()).rev() {
            let outdated = match (&self.queue[i], &msg) {
                (ToCore::Status(old), ToCore::Status(new)) if states(old) == states(new) => true,
                (ToCore::ReadControls { task: old, .. }, ToCore::ReadControls { task, .. }) => {
                    old == task
                }
                (ToCore::Status(_), ToCore::ReadControls { .. })
                | (ToCore::ReadControls { .. }, ToCore::Status(_)) => false,
                _ => break,
            };
            if outdated {
                self.queue.remove(i);
                break;
            }
        }
        if self.queue.len() >= LIMIT {
            return false;
        }
        self.queue.push_back(msg);
        true
    }

    fn send(&self, msg: ToHelper) -> Result<(), ()> {
        wire::send(&self.socket, msg, None)
            .map(|_| ())
            .map_err(|_| ())
    }

    fn reply(&self, id: u64, result: Outcome) -> Result<(), ()> {
        self.send(ToHelper::Outcome { id, result })
    }

    fn answer(&self, msg: ToCore, result: Outcome) -> Result<(), ()> {
        match msg {
            ToCore::Act { id, .. } | ToCore::Draw { id, .. } | ToCore::Ask { id, .. } => {
                self.reply(id, result)
            }
            ToCore::Watch {
                task,
                place,
                per_second,
                ..
            } if per_second > 0 => self.send(ToHelper::Watching {
                task,
                place,
                result,
            }),
            _ => Ok(()),
        }
    }

    fn picture(&self, task: TaskId, frame: u64) -> Result<&eyes::Picture, Outcome> {
        let grant = self
            .grants
            .get(&task)
            .filter(|g| g.until > Instant::now())
            .ok_or(Outcome::NotAllowed)?;
        if grant.paused {
            return Err(Outcome::Paused);
        }
        grant
            .pictures
            .iter()
            .find(|p| p.frame == frame)
            .ok_or(Outcome::Stale)
    }
}

impl WorkspaceCore {
    /// Publish `Core1.VoiceLooking` when it changes.
    pub(crate) fn live_publish_looking(&mut self) {
        let on = self.live.session.as_ref().is_some_and(|s| {
            s.grants
                .values()
                .any(|g| !g.paused && !g.done && g.output.is_some())
        });
        if self.shared.set_voice_looking(on) {
            if let Some(tx) = self.bus_signal_tx.as_ref() {
                let _ = tx.send(crate::bus::BusSignal::VoiceLookingChanged);
            }
        }
    }

    pub(crate) fn reload_live(&mut self, doc: &ConfigDoc) {
        let settings = Settings::read(doc);
        let own = self.live.sites.owned(doc);
        if self.live.settings != settings || self.live.sites.own != own {
            self.stop_live();
            self.live.sites.own = own;
            if !settings.enabled {
                self.live.kept = None;
            }
            if settings.enabled && !self.live.settings.enabled {
                self.voice_gets_eyes();
            }
            self.live.settings = settings;
        }
    }

    /// The owner changed the list of places that stay closed.
    pub(crate) fn live_taken_off(&mut self, list: Vec<String>) {
        self.stop_live();
        self.live.sites.own.set_allowed(list);
    }

    pub(crate) fn connect_live(&mut self, socket: UnixStream) {
        if self.live.connected() {
            // The old process is gone already. Ending Voice here would end the
            // conversation that just started this one.
            self.live.approved.clear();
            self.live.escape = None;
            self.drop_live();
        }
        let (bytes, fd) = self
            .live
            .kept
            .as_ref()
            .map_or((0, None), |(n, fd)| (*n, Some(fd)));
        if !matches!(wire::send(&socket, ToHelper::Kept { bytes }, fd), Ok(true)) {
            return;
        }
        let Ok(reader) = socket.try_clone() else {
            return;
        };
        let mut decoder = wire::Reader::default();
        let source = Generic::new(reader, Interest::READ, Mode::Level);
        let Ok(source) = self
            .loop_handle
            .insert_source(source, move |_, socket, data| {
                let state = &mut data.state;
                match decoder.next(socket) {
                    Ok(Some(ToCore::Keep { bytes })) if state.live.connected() => {
                        state.live.kept = decoder.take_kept().map(|fd| (bytes, fd));
                        return Ok(PostAction::Continue);
                    }
                    Ok(Some(ToCore::Use { task, frame })) if state.live.session.is_some() => {
                        // This waits for nothing and must not fill the queue.
                        if let Some(s) = &mut state.live.session {
                            s.keep_picture(task, frame);
                        }
                        return Ok(PostAction::Continue);
                    }
                    Ok(Some(ToCore::Watch {
                        task,
                        per_second: 0,
                        ..
                    })) if state.live.connected() => {
                        // A stop must not wait for the step that it ends.
                        if state.live_halt(task) {
                            return Ok(PostAction::Continue);
                        }
                    }
                    Ok(Some(msg)) => {
                        if let Some(s) = &mut state.live.session {
                            if s.enqueue(msg) {
                                return Ok(PostAction::Continue);
                            }
                        }
                    }
                    Ok(None) => return Ok(PostAction::Continue),
                    Err(_) => {}
                }
                state.stop_live();
                Ok(PostAction::Remove)
            })
        else {
            return;
        };
        crate::appsearch::prewarm();
        // The names of open apps, for the questions of `sites`.
        let _ = crate::appsearch::known_window_app("");
        self.live.fields.track(true);
        self.live.session = Some(Box::new(Session {
            reads: Default::default(),
            owned: HashMap::new(),
            starting: None,
            memory: None,
            memory_until: None,
            preview: false,
            ui: Default::default(),
            pills: Default::default(),
            faces: Default::default(),
            companion: None,
            status: None,
            pin: None,
            drawing: false,
            workspace: self.active_workspace,
            socket,
            source,
            timer: None,
            rested: None,
            grants: HashMap::new(),
            prompt: None,
            reading: None,
            queue: VecDeque::new(),
            later: VecDeque::new(),
            title_deadline: None,
            awaiting_transcript: false,
            taken_over: false,
            taken_at: 0,
            only_words: false,
            refused: false,
            expecting: None,
            hand: None,
            can_show: false,
            paste: None,
            motion_grace: None,
            idle: Instant::now() + LEASE,
            next_frame: 0,
            acted: 0,
            pictures: wire::Pictures::default(),
            held: None,
            typing: None,
            readback: None,
            copy: None,
            worker: None,
            references: Default::default(),
            yes: None,
            look: None,
            watches: HashMap::new(),
            found: None,
            field: None,
            searched: None,
            waiting: VecDeque::new(),
            blocked: false,
            moving: Default::default(),
            checking: None,
            hidden_input: None,
        }));
    }

    pub(crate) fn stop_live(&mut self) {
        self.live.approved.clear();
        self.live.sites.forget_answers();
        self.live.escape = None;
        self.end_live();
    }

    fn end_live(&mut self) {
        if self.drop_live() {
            self.close_live_peer();
        }
    }

    /// Whether the W and the pill can go. They stay for a moment after the last
    /// answer, and longer if a task failed.
    pub(super) fn live_leaves(&mut self) -> bool {
        use voice_protocol::live::TaskState;
        let rests = self.voice_silent() && self.live.rests();
        let Some(s) = &mut self.live.session else {
            return false;
        };
        if !rests {
            s.rested = None;
            return false;
        }
        let failed = s
            .status
            .as_ref()
            .is_some_and(|s| s.tasks.iter().any(|t| t.state == TaskState::Failed));
        let time = Duration::from_secs(if failed { 60 } else { 8 });
        if s.rested.is_none() {
            let timer = Timer::from_duration(time + Duration::from_millis(20));
            let _ = self.loop_handle.insert_source(timer, |_, _, data| {
                data.state.queue_redraw();
                TimeoutAction::Drop
            });
        }
        s.rested.get_or_insert_with(Instant::now).elapsed() >= time
    }

    /// Voice is off. Without a task nothing of it stays on the screen.
    pub(crate) fn rest_live(&mut self) {
        if self.live.rests() {
            if let Some(s) = &mut self.live.session {
                s.fold_faces();
            }
            if self.drop_live() {
                self.voice.close();
            }
        }
    }

    /// End the session and leave Voice alone. False if there was none.
    fn drop_live(&mut self) -> bool {
        self.live.fields.track(false);
        if let Some(mut s) = self.live.session.take() {
            s.reads.close(self);
            s.release(self);
            if let Some(face) = s.leave_desktop() {
                self.assistant_leaves(face);
            }
            if let Some(p) = s.prompt.take() {
                self.cancel_prompt(&p.owner);
            }
            for (_, g) in s.grants.drain() {
                self.end_feed(&g);
            }
            self.live.sites.tasks_over();
            let _ = s.send(ToHelper::Stop {});
            self.loop_handle.remove(s.source);
            if let Some((_, token)) = s.memory.take() {
                self.loop_handle.remove(token);
            }
            if let Some((_, token)) = s.timer {
                self.loop_handle.remove(token);
            }
            self.queue_redraw();
            self.live_publish_looking();
            return true;
        }
        false
    }

    fn live_halt(&mut self, task: TaskId) -> bool {
        let Some(mut s) = self.live.session.take() else {
            return false;
        };
        let ok = s.halt(self, task).is_ok();
        self.live.session = Some(s);
        ok
    }

    /// Resuming keeps the original deadline and requires a new picture.
    pub(crate) fn live_control(&mut self, task: TaskId, action: Control) {
        let Some(mut s) = self.live.session.take() else {
            return;
        };
        if action == Control::Stop {
            self.live.approved.clear();
            self.live.sites.forget_answers();
            // Voice would still answer the words from just before.
            s.refused |= s.expecting.take().is_some();
        }
        let mut held = false;
        if action == Control::Pause {
            // Voice may have paused it a moment ago. The button counts more:
            // words alone do not undo it.
            if let Some(g) = s.grants.get_mut(&task).filter(|g| g.paused) {
                held = g.early;
                g.takeover = false;
                g.spoken = false;
                g.early = false;
            }
        }
        if action == Control::Stop {
            let queue = std::mem::take(&mut s.queue);
            match s.without(task, queue) {
                Ok(rest) => s.queue = rest,
                Err(()) => {
                    self.live.session = Some(s);
                    return self.stop_live();
                }
            }
        }
        let ok = match s.control(self, task, action) {
            Ok(true) => {
                if action == Control::Resume && s.grants[&task].output.is_some() {
                    s.motion_grace = Some((Instant::now(), 0.));
                }
                s.send(ToHelper::Control { task, action }).is_ok()
            }
            // Voice would go on with it by itself.
            Ok(false) if held || action == Control::Stop => {
                s.send(ToHelper::Control { task, action }).is_ok()
            }
            Ok(false) => true,
            Err(()) => false,
        };
        self.live.session = Some(s);
        self.queue_redraw();
        if !ok {
            self.stop_live();
        }
    }

    /// Pause or resume every task at once. Core does this itself, so no model
    /// can delay it. False if that changed nothing.
    pub(crate) fn live_control_all(&mut self, action: Control) -> bool {
        let pause = action == Control::Pause;
        let tasks = if pause {
            self.live.unfinished(false)
        } else {
            self.live.paused_last()
        };
        for task in &tasks {
            self.live_control(*task, action);
        }
        let left = self.live.unfinished(!pause);
        tasks.iter().any(|t| !left.contains(t))
    }

    pub(crate) fn live_pointer_distance(&mut self, distance: f64) {
        if let Some(s) = &mut self.live.session {
            if let Some((start, total)) = &mut s.motion_grace {
                *total += distance;
                if start.elapsed() < Duration::from_millis(220) && *total <= 12. {
                    return;
                }
                s.motion_grace = None;
            }
        }
        self.live_hand();
    }

    pub(crate) fn live_key_event(&mut self, pressed: bool, escape: bool) {
        if pressed {
            if let Some(c) = self
                .live
                .session
                .as_mut()
                .and_then(|s| s.companion.as_mut())
            {
                c.typed = Some(Instant::now());
            }
            self.live_physical(escape);
        }
    }

    pub(crate) fn live_physical(&mut self, escape: bool) {
        if escape
            && self
                .live
                .escape
                .replace(Instant::now())
                .is_some_and(|t| t.elapsed() < Duration::from_millis(650))
        {
            self.stop_live();
            return;
        }
        // Two hands in one field would mix their letters. The mouse alone
        // changes no text. Voice looks again and decides anew.
        let ok = match &mut self.live.session {
            Some(s) => {
                // The words there may be the user's own now.
                s.searched = None;
                match s.typing.take() {
                    Some(t) => s.reply(t.id, Outcome::Stale).is_ok(),
                    None => true,
                }
            }
            None => return,
        };
        self.live_hand();
        if !ok {
            self.stop_live();
        }
    }

    /// The user's hand moved something.
    fn live_hand(&mut self) {
        let Some(mut s) = self.live.session.take() else {
            return;
        };
        // The user must be able to answer Core's own dialog. No actions run
        // while it owns input, and all holds end before the dialog opens.
        if s.prompt.is_none() {
            // The user's hand on the mouse or keys pauses nothing. Voice still looks
            // and answers. Its own clicks and keys wait until the hand rests,
            // and a key or button it holds lets go now. Only "pause", "stop"
            // and Escape twice stop work.
            s.hand = Some(Instant::now());
            s.motion_grace = None;
            if s.held.is_some() {
                s.release(self);
            }
        }
        self.live.session = Some(s);
        self.queue_redraw();
    }

    pub(crate) fn live_voice_started(&mut self) {
        if !self.live.connected() {
            return;
        }
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let output = self.output_name_at(pointer.current_location());
        let window = self.focused_window().and_then(|w| {
            let id = crate::layout::window_state(&w)?.id;
            let (_, screen) = self.live_source(&Place::Window { window: id })?;
            (screen?.name() == output).then_some(id)
        });
        let staying = self.voice.staying();
        if let Some(s) = &mut self.live.session {
            let turn = ToHelper::Turn {
                output,
                window,
                hands: self.live.settings.real == Real::Use,
            };
            if s.send(turn).is_err() {
                self.stop_live();
                return;
            }
            // A second press can arrive during the previous reply's
            // one-minute grace period. Keep the socket through this turn.
            s.idle = s.idle.max(Instant::now() + Duration::from_secs(60));
            if staying {
                // Often these are not words for Workspace after all.
                self.live_hears();
                return;
            }
            s.can_show = true;
            s.awaiting_transcript = true;
            s.expecting = None;
        }
    }

    // Only Voice's validated final transcript counts. A press, a partial
    // result or text supplied in a task status cannot resume desktop work.
    pub(crate) fn live_transcript(&mut self, text: &str) {
        if let Some(s) = &mut self.live.session {
            let awaited = std::mem::take(&mut s.awaiting_transcript);
            if text.trim().is_empty() {
                return;
            }
            s.refused = s.refuses(text);
            s.words(text, awaited);
        }
    }

    /// The same for a sentence in a conversation, where no key shows who it
    /// is for. `asked` is when it began, if the user clearly talked to
    /// Workspace. Other words can come from anybody in the room. They can
    /// stop work, but never end a takeover or a refusal. False if the screen
    /// stays closed for this request.
    pub(crate) fn live_sentence(&mut self, text: &str, asked: Option<u64>) -> bool {
        let Some(s) = &mut self.live.session else {
            return true;
        };
        s.awaiting_transcript = false;
        if voice_protocol::address::pauses(text) {
            return true;
        }
        let refuses = s.refuses(text);
        s.refused = refuses || s.refused && asked.is_none();
        s.can_show = !s.refused;
        let lift = match asked {
            // A hand on the mouse during the sentence counts more.
            Some(began) => began >= s.taken_at,
            None => !s.taken_over || s.only_words,
        };
        s.words(text, lift);
        refuses || !s.taken_over && !s.refused
    }

    /// Core did what the words asked for, without the screen.
    pub(crate) fn live_settled(&mut self) {
        if let Some(s) = &mut self.live.session {
            s.expecting = None;
        }
    }

    /// "Pause" and "go on" for the tasks under way. No model sees the words,
    /// and the music player gets them only if no task is there.
    pub(crate) fn live_steer(&mut self, text: &str) -> Option<&'static str> {
        use voice_protocol::address;
        if address::pauses(text) && self.live_control_all(Control::Pause) {
            return Some("Paused. Say \"go on\" to continue.");
        }
        (address::goes_on(text) && self.live_control_all(Control::Resume)).then_some("Going on.")
    }

    pub(crate) fn check_live(&mut self) {
        let Some(mut s) = self.live.session.take() else {
            return;
        };
        if self.voice.staying() && !self.voice.muted() && Instant::now() >= s.idle {
            // The next request can refer to what is on the screen.
            s.idle = Instant::now() + Duration::from_secs(60);
        }
        if Instant::now() >= s.idle {
            self.live.session = Some(s);
            self.end_live();
            return;
        }
        let ok = self.live_peer()
            && self.live.enabled()
            && !self.locked()
            && !self.idle_lock_due()
            && !self.shutdown_requested
            && !self.idle.blanked()
            && s.advance(self).is_ok();
        self.live.session = Some(s);
        if !ok {
            self.stop_live();
            return;
        }
        self.pump_live_eyes();
    }

    pub(crate) fn live_ink(&mut self, frame: u64, strokes: Vec<Vec<Point>>) {
        if let Some(s) = &self.live.session {
            if (s.pin.as_ref().is_some_and(|(task, p)| {
                p.frame == frame
                    && s.grants
                        .get(task)
                        .is_some_and(|g| !g.paused && g.until > Instant::now())
                    && p.current(self)
            }) || s.grants.values().any(|g| {
                g.output.is_some()
                    && g.pictures
                        .iter()
                        .any(|p| p.frame == frame && p.current(self))
            })) && s.send(ToHelper::Ink { frame, strokes }).is_err()
            {
                self.stop_live();
            }
        }
    }
}

impl Session {
    // Voice decides what a stop means for each task. Whatever it decides,
    // words that ask for nothing start nothing and resume nothing. Core works
    // that out from the words itself.
    fn refuses(&self, text: &str) -> bool {
        voice_protocol::refusal::refusal(text)
            .is_some_and(|r| r.always() || self.grants.values().any(|g| !g.done))
    }

    fn words(&mut self, text: &str, lift: bool) {
        use voice_protocol::{
            meaning::{meaning, Meaning},
            refusal::Refusal,
        };
        let meaning = meaning(text);
        // "Cancel the train search" leaves the other search alone.
        let one = matches!(meaning, Meaning::Stop(Refusal::Named { .. }))
            && self.grants.values().filter(|g| !g.done).count() > 1;
        if self.refused && !one {
            for g in self.grants.values_mut() {
                g.early = false;
            }
        }
        if self.refused || !lift {
            return;
        }
        self.taken_over = false;
        self.only_words = false;
        self.expecting = Some(0.);
        // A question may look at the screen. Work that the user stopped needs
        // words that say what to do.
        for g in self.grants.values_mut().filter(|g| g.takeover || g.done) {
            g.spoken = meaning.positive();
        }
    }

    // A watcher that joins or resumes between frames starts on the
    // existing capture clock, even after a physical takeover.
    fn next_capture(&self, place: &Place) -> Instant {
        self.grants
            .values()
            .filter(|g| !g.paused && g.place == *place)
            .map(|g| g.next)
            .min()
            .unwrap_or_else(Instant::now)
    }

    // Ends everything this task has running, open or waiting. No input of the
    // task follows, because nothing of it is left to run.
    fn halt(&mut self, core: &mut WorkspaceCore, task: TaskId) -> Result<(), ()> {
        let later = std::mem::take(&mut self.later);
        let queue = std::mem::take(&mut self.queue);
        self.queue = self.without(task, later)?;
        let queue = self.without(task, queue)?;
        self.queue.extend(queue);
        self.drop_open(core, task);
        // Voice ends its own note when the next sentence begins. Like after a
        // takeover, only a new final transcript lets this task go on. A task
        // the user has paused stays paused.
        if self.control(core, task, Control::Pause)? {
            if let Some(g) = self.grants.get_mut(&task) {
                g.takeover = true;
                g.spoken = false;
                g.early = self.awaiting_transcript || !self.refused;
            }
        }
        Ok(())
    }

    /// These requests without the ones of this task.
    fn without(&mut self, task: TaskId, all: VecDeque<ToCore>) -> Result<VecDeque<ToCore>, ()> {
        let mut rest = VecDeque::new();
        for msg in all {
            match &msg {
                ToCore::Act { task: t, .. }
                | ToCore::Draw { task: t, .. }
                | ToCore::Ask { task: t, .. }
                    if *t == task =>
                {
                    self.answer(msg, Outcome::Paused)?;
                }
                ToCore::Watch { task: t, .. }
                | ToCore::ReadControls { task: t, .. }
                | ToCore::Show { task: t }
                | ToCore::Hide { task: t }
                    if *t == task => {}
                _ => rest.push_back(msg),
            }
        }
        Ok(rest)
    }

    /// End what is on its way to a grant for this task.
    fn drop_open(&mut self, core: &mut WorkspaceCore, task: TaskId) {
        self.starting.take_if(|s| s.task == task);
        self.look.take_if(
            |l| matches!(&l.why, look::Why::Watch(m) if matches!(**m, ToCore::Watch { task: t, .. } if t == task)),
        );
        if let Some(p) = self
            .prompt
            .take_if(|p| matches!(&p.request, ToCore::Watch { task: t, .. } if *t == task))
        {
            core.cancel_prompt(&p.owner);
        }
    }

    fn control(
        &mut self,
        core: &mut WorkspaceCore,
        task: TaskId,
        action: Control,
    ) -> Result<bool, ()> {
        let done = self.change(core, task, action)?;
        if action == Control::Stop {
            // It may have no grant yet, or be on its way to another place.
            let later = std::mem::take(&mut self.later);
            self.later = self.without(task, later)?;
            self.drop_open(core, task);
            let moved = self.moving.remove(&task);
            if done || moved {
                self.forget_windows(core, None);
            }
        }
        Ok(done)
    }

    /// What Core learned about the windows covers the tasks at the time. One
    /// that is paused or on its way to another place comes back, and so must
    /// what it may not see. `asks` is a task whose request is being handled.
    fn forget_windows(&mut self, core: &mut WorkspaceCore, asks: Option<TaskId>) {
        let mut moving = std::mem::take(&mut self.moving);
        moving.retain(|t| Some(*t) == asks || self.waits(*t));
        self.moving = moving;
        if self.grants.is_empty() && self.moving.is_empty() {
            // Voice itself says when a task is over. It must not get a closed
            // window back by that, so the next task asks for the screen again.
            if core.live.sites.tasks_over() {
                core.live.approved.clear();
            }
            self.watches.clear();
        }
    }

    /// This task has asked for a place, or Voice still lists it. Its state
    /// there says nothing here: `leave` writes "stopped" for the display. When
    /// Voice itself ends the task, `control` takes it out of `moving`.
    fn waits(&self, task: TaskId) -> bool {
        let asks =
            |m: &ToCore| matches!(m, ToCore::Watch { task: t, per_second: 1.., .. } if *t == task);
        self.later.iter().chain(&self.queue).any(asks)
            || self.starting.as_ref().is_some_and(|s| s.task == task)
            || self.prompt.as_ref().is_some_and(|p| asks(&p.request))
            || self
                .look
                .as_ref()
                .is_some_and(|l| matches!(&l.why, look::Why::Watch(m) if asks(m)))
            || self
                .status
                .as_ref()
                .is_some_and(|s| s.tasks.iter().any(|l| l.task == task))
    }

    /// End the grant of this task, but not the task. It may ask for this or
    /// another place.
    fn leave(&mut self, core: &mut WorkspaceCore, task: TaskId) -> Result<(), ()> {
        if self.change(core, task, Control::Stop)? {
            self.moving.insert(task);
        }
        Ok(())
    }

    fn change(
        &mut self,
        core: &mut WorkspaceCore,
        task: TaskId,
        action: Control,
    ) -> Result<bool, ()> {
        let Some(grant) = self.grants.get(&task) else {
            return Ok(false);
        };
        if action == Control::Resume {
            if grant.done {
                return Ok(false);
            }
            if !grant.paused
                || grant.until <= Instant::now()
                || core.locked()
                || !core.live.enabled()
            {
                return Ok(false);
            }
            if let Place::Hidden { run } = &grant.place {
                if !core
                    .shared
                    .agents
                    .live_watch(run, Some((grant.edge, grant.rate)))
                {
                    return Ok(false);
                }
            } else if core.live.settings.real == Real::Nothing
                || core.live_source(&grant.place).and_then(|(_, o)| o) != grant.output
            {
                return Ok(false);
            }
            if grant.output.is_some() {
                self.taken_over = false;
            }
            let next = self.next_capture(&grant.place);
            let g = self.grants.get_mut(&task).ok_or(())?;
            g.paused = false;
            g.takeover = false;
            g.spoken = false;
            g.early = false;
            g.dirty = true;
            g.next = next;
            self.indicate(core, task, TaskState::Working);
            return Ok(true);
        }
        if grant.paused && action == Control::Pause {
            return Ok(false);
        }
        self.withdraw(task)?;
        self.cancel_check(task)?;
        self.cancel_look(task)?;
        let mut grant = self.grants.remove(&task).ok_or(())?;
        self.references.prune(&self.grants);
        if self.grants.is_empty() {
            self.preview = false;
        }
        if action == Control::Stop {
            self.owned.remove(&task);
        }
        if !grant.paused {
            core.end_feed(&grant);
        }
        if self.held.as_ref().is_some_and(|h| h.task == task) {
            self.release(core);
        }
        if self.typing.as_ref().is_some_and(|t| t.task == task) {
            let t = self.typing.take().ok_or(())?;
            self.reply(t.id, Outcome::Paused)?;
        }
        if self.hidden_input.as_ref().is_some_and(|p| p.task == task) {
            let id = self.hidden_input.take().ok_or(())?.id;
            self.reply(id, Outcome::Paused)?;
        }
        if let Some(r) = &mut self.readback {
            r.tasks.retain(|id| *id != task);
            if r.tasks.is_empty() {
                self.readback = None;
            }
        }
        if let Some(c) = &mut self.copy {
            c.tasks.retain(|id| *id != task);
            if c.tasks.is_empty() {
                self.copy = None;
            }
        }
        if self.reading.as_ref().is_some_and(|p| p.task == task) {
            let p = self.reading.take().ok_or(())?;
            self.answer(p.request, Outcome::Paused)?;
        }
        if self.prompt.as_ref().is_some_and(|p| {
            matches!(&p.request,
            ToCore::Act{task:t,..} | ToCore::Ask{task:t,..} | ToCore::Use{task:t,..} if *t==task)
        }) {
            let p = self.prompt.take().ok_or(())?;
            core.cancel_prompt(&p.owner);
            self.answer(p.request, Outcome::Paused)?;
        }
        self.abandon(core, task);
        if action == Control::Pause {
            grant.pictures.clear();
            grant.paused = true;
            grant.paused_at = Instant::now();
            grant.dirty = false;
            self.grants.insert(task, grant);
        }
        self.indicate(
            core,
            task,
            if action == Control::Pause {
                TaskState::Paused
            } else {
                TaskState::Stopped
            },
        );
        Ok(true)
    }

    fn indicate(&mut self, core: &mut WorkspaceCore, task: TaskId, state: TaskState) {
        if let Some(mut status) = self.status.take() {
            if let Some(line) = status.tasks.iter_mut().find(|line| line.task == task) {
                line.state = state;
            }
            self.status(core, status);
        }
    }

    fn ask(
        &mut self,
        core: &mut WorkspaceCore,
        request: ToCore,
        title: &str,
        body: &str,
    ) -> Result<(), ()> {
        if core.prompt_child.is_some() || core.modal.is_some() || core.pending_modal.is_some() {
            return self.answer(request, Outcome::Paused);
        }
        if core.voice.recording() {
            // Work in the background may not cut off a sentence.
            if self.later.len() >= LIMIT {
                return self.answer(request, Outcome::Paused);
            }
            self.later.push_back(request);
            return Ok(());
        }
        self.release(core);
        let (tx, result) = async_channel::bounded(1);
        let owner = tx.downgrade();
        let until = Instant::now() + Duration::from_secs(60);
        core.spawn_prompt(title, body, tx, crate::bus::PromptMode::Confirm, true);
        self.idle = self.idle.max(until);
        let screen = match &request {
            ToCore::Watch { place, .. } => core.live_source(place).and_then(|(_, o)| o),
            _ => None,
        };
        self.prompt = Some(Prompt {
            #[cfg(test)]
            body: body.into(),
            yes: None,
            approved: true,
            site: None,
            paste: None,
            request,
            screen,
            owner,
            result,
            answer: None,
            settle: None,
            until,
        });
        Ok(())
    }

    // The helper sends a new task's Status just after its Watch. Look ahead
    // for the title without applying any later control or action out of order.
    fn task_title(&self, task: TaskId) -> Option<&str> {
        self.status
            .iter()
            .chain(self.queue.iter().filter_map(|m| match m {
                ToCore::Status(status) if m.valid() => Some(status),
                _ => None,
            }))
            .find_map(|s| {
                s.tasks
                    .iter()
                    .find(|t| t.task == task)
                    .map(|t| t.title.as_str())
            })
    }

    fn title(&self, task: TaskId) -> &str {
        self.task_title(task).unwrap_or("Your spoken request")
    }

    /// False for a step on a real screen that Voice may only look at. A
    /// question counts too, because it would ask for such a step.
    fn reaches(&self, core: &WorkspaceCore, msg: &ToCore) -> bool {
        let (ToCore::Act { task, .. } | ToCore::Ask { task, .. } | ToCore::Show { task }) = msg
        else {
            return true;
        };
        core.live.settings.real == Real::Use
            || self
                .grants
                .get(task)
                .is_some_and(|g| matches!(g.place, Place::Hidden { .. }))
    }

    fn handle(&mut self, core: &mut WorkspaceCore, msg: ToCore, approved: bool) -> Result<(), ()> {
        if !msg.valid() {
            if let ToCore::Watch {
                task,
                per_second: 1..,
                ..
            } = &msg
            {
                self.leave(core, *task)?;
            }
            return self.answer(msg, Outcome::NotAllowed);
        }
        if approved {
            let real = match &msg {
                ToCore::Watch { place, .. } => !matches!(place, Place::Hidden { .. }),
                ToCore::Ask { task, .. } | ToCore::Act { task, .. } => {
                    self.grants.get(task).is_some_and(|g| g.output.is_some())
                }
                _ => false,
            };
            if real {
                self.motion_grace = Some((Instant::now(), 0.));
            }
        }
        if !self.reaches(core, &msg) {
            return self.answer(msg, Outcome::NotAllowed);
        }
        match msg {
            ToCore::Watch {
                task,
                ref place,
                per_second,
                longest_edge,
            } => {
                self.check_outputs(core)?;
                if per_second == 0 {
                    return self.halt(core, task);
                }
                if self.taken_over && !matches!(place, Place::Hidden { .. }) {
                    return self.answer(msg, Outcome::Paused);
                }
                if !self.moving.is_empty() {
                    // One of them may have ended without a new place.
                    self.forget_windows(core, Some(task));
                }
                self.expecting = None;
                if self.refused && !approved && self.grants.get(&task).is_none_or(|g| g.paused) {
                    return self.answer(msg, Outcome::Paused);
                }
                if let Place::Hidden { run } = place {
                    if run.is_empty() {
                        if let Some(owner) = self.owned.get(&task) {
                            let place = Place::Hidden {
                                run: owner.id.clone(),
                            };
                            return self.handle(
                                core,
                                ToCore::Watch {
                                    task,
                                    place,
                                    per_second,
                                    longest_edge,
                                },
                                false,
                            );
                        }
                        self.leave(core, task)?;
                        if self.owned.len() >= 4 || self.grants.len() >= LIMIT {
                            return self.answer(msg, Outcome::NotAllowed);
                        }
                        if let Ok(result) = core.shared.agents.create_live() {
                            self.starting = Some(Starting {
                                task,
                                watch: msg,
                                result,
                            });
                            return Ok(());
                        }
                        return self.answer(msg, Outcome::NotAllowed);
                    }
                }
                let longest_edge = if per_second > 2 && !matches!(place, Place::Hidden { .. }) {
                    longest_edge.min(eyes::FAST_EDGE)
                } else {
                    longest_edge
                };
                let interval = Duration::from_nanos(1_000_000_000u64.div_ceil(per_second.into()));
                if let Some(g) = self.grants.get(&task).filter(|g| g.paused) {
                    let held = g.early && !self.awaiting_transcript;
                    let spoken = g.spoken && (g.takeover || g.done);
                    // "The cheaper one" goes on with a finished search.
                    let done = g.done && !spoken;
                    if let Some(g) = self.grants.get_mut(&task) {
                        g.done = done;
                    }
                    if !held && !spoken || !self.control(core, task, Control::Resume)? {
                        return self.answer(msg, Outcome::Paused);
                    }
                }
                // The user moved the window to another screen. The yes for the
                // old one does not cover that.
                let elsewhere = self.grants.get(&task).is_some_and(|g| {
                    g.output.is_some()
                        && core
                            .live_source(place)
                            .is_some_and(|(_, output)| output != g.output)
                });
                if let Some(g) = self.grants.get_mut(&task) {
                    if g.place == *place && !elsewhere {
                        g.dirty = true;
                        g.refresh = true;
                        if g.output.is_none() || (g.rate, g.edge) != (per_second, longest_edge) {
                            if let Place::Hidden { run } = place {
                                if !core
                                    .shared
                                    .agents
                                    .live_watch(run, Some((longest_edge, per_second)))
                                {
                                    self.leave(core, task)?;
                                    return self.answer(msg, Outcome::NotAllowed);
                                }
                            }
                            g.rate = per_second;
                            g.interval = interval;
                            if g.edge != longest_edge {
                                g.pictures.clear();
                            }
                            g.edge = longest_edge;
                        }
                        return self.answer(msg, Outcome::Done);
                    }
                }
                self.leave(core, task)?;
                if self.grants.len() >= LIMIT {
                    return self.answer(msg, Outcome::NotAllowed);
                }
                let hidden = matches!(place, Place::Hidden { .. });
                if !hidden && core.live.settings.real == Real::Nothing {
                    return self.answer(msg, Outcome::NotAllowed);
                }
                if hidden && self.grants.values().any(|g| g.place == *place) {
                    return self.answer(msg, Outcome::NotAllowed);
                }
                let Some((label, output)) = core.live_source(place) else {
                    return self.answer(msg, Outcome::NotAllowed);
                };
                let owned = matches!(place,Place::Hidden{run} if self.owned.get(&task).is_some_and(|r|r.id==*run));
                let recipient = core.live_recipient();
                let screen = output.as_ref().map(|o| Screen::for_output(core, o));
                let remembered = screen.as_ref().is_some_and(|o| {
                    core.live
                        .approved
                        .iter()
                        .any(|(screen, to)| o == screen && *to == recipient)
                });
                if !approved && !owned && !remembered {
                    if self.look_first(core, &msg) {
                        return Ok(());
                    }
                    let (site, others) = Self::first_site(core, place);
                    let title = self.title(task);
                    let body = if let Some(screen) = &output {
                        let hands = core.live.settings.real == Real::Use;
                        let site = (site.as_ref(), &others[..]);
                        screen_consent(title, &screen.name(), &recipient, site, hands)
                    } else {
                        format!("{title:?}\n\nVoice can see and use {label}. Pictures go to {recipient}. Press Escape twice to stop.")
                    };
                    let heading = if output.is_some() && core.live.settings.real != Real::Use {
                        "Let Voice see this screen?"
                    } else {
                        "Let Voice use these apps?"
                    };
                    self.ask(core, msg, heading, &body)?;
                    if let Some(p) = &mut self.prompt {
                        p.site = site.map(|s| s.key);
                    }
                    return Ok(());
                }
                if approved && !remembered {
                    if let Some(screen) = screen {
                        core.live.approved.retain(|(old, _)| *old != screen);
                        if core.live.approved.len() >= LIMIT {
                            core.live.approved.remove(0);
                        }
                        core.live.approved.push((screen, recipient));
                    }
                }
                if let Place::Hidden { run } = place {
                    if !core
                        .shared
                        .agents
                        .live_watch(run, Some((longest_edge, per_second)))
                    {
                        return self.answer(msg, Outcome::NotAllowed);
                    }
                }
                let next = self.next_capture(place);
                self.grants.insert(
                    task,
                    Grant {
                        next_read: None,
                        done: false,
                        takeover: false,
                        spoken: false,
                        early: false,
                        place: place.clone(),
                        output,
                        until: Instant::now() + LEASE,
                        edge: longest_edge,
                        rate: per_second,
                        paused: false,
                        paused_at: Instant::now(),
                        interval,
                        next,
                        dirty: true,
                        refresh: false,
                        pictures: VecDeque::new(),
                        in_use: None,
                    },
                );
                self.idle = Instant::now() + LEASE;
                if self.status.as_ref().is_some_and(|s| {
                    s.tasks
                        .iter()
                        .any(|t| t.task == task && t.state == TaskState::Stopped)
                }) {
                    self.indicate(core, task, TaskState::Working);
                }
                self.answer(msg, Outcome::Done)
            }
            ToCore::ReadControls {
                task,
                frame,
                window,
            } => self.read_controls(core, task, frame, window),
            ToCore::Use { task, frame } => {
                self.keep_picture(task, frame);
                Ok(())
            }
            ToCore::Hide { task } => {
                if self.can_show
                    && !self.taken_over
                    && core.live_unobstructed()
                    && self.grants.get(&task).is_some_and(
                        |g| matches!(&g.place,Place::Hidden{run} if core.viewed_run()==Some(run)),
                    )
                {
                    self.can_show = false;
                    core.hide_agent_view();
                }
                Ok(())
            }
            ToCore::Show { task } => {
                if self.can_show && !self.taken_over && core.live_visible() {
                    self.show(core, task);
                }
                Ok(())
            }
            ToCore::Keep { .. } => Err(()), // handled with its descriptor at the socket
            ToCore::Ask { id, task, ref text } => {
                if self.grants.get(&task).is_some_and(|g| g.paused) {
                    return self.reply(id, Outcome::Paused);
                }
                if !self.grants.contains_key(&task) {
                    return self.reply(id, Outcome::NotAllowed);
                }
                // The answer goes to Voice. It opens nothing here.
                if approved {
                    return self.reply(id, Outcome::Approved);
                }
                let body = steps::said(text);
                self.ask(core, msg, "Voice has a question", &body)
            }
            ToCore::Draw {
                id,
                task,
                frame,
                shapes,
            } => {
                let result = self
                    .draw(core, task, frame, &shapes)
                    .map_or_else(|e| e, |()| Outcome::Done);
                self.reply(id, result)
            }
            ToCore::Act {
                id,
                task,
                frame,
                ref step,
                read,
                ..
            } => {
                let yes = self.yes.take();
                let menu = yes.as_ref().is_some_and(|y| y.menu);
                let stale = changed(approved);
                match self.picture(task, frame) {
                    Err(Outcome::Stale) => {
                        self.retry(&[task]);
                        return self.reply(id, stale);
                    }
                    Err(e) => return self.reply(id, e),
                    Ok(p)
                        if fresh::exact(p, step)
                            && (self.grants[&task]
                                .pictures
                                .back()
                                .is_none_or(|last| last.frame != frame)
                                || p.windows
                                    .first()
                                    .and_then(|w| p.controls(core, w.window, true))
                                    .is_none()) =>
                    {
                        self.retry(&[task]);
                        return self.reply(id, stale);
                    }
                    Ok(p)
                        if !self.follows(core, task, p)
                            || p.snapshot.is_some() && !p.current(core) =>
                    {
                        self.retry(&[task]);
                        return self.reply(id, stale);
                    }
                    Ok(_) => {}
                };
                if let Some(done) = self.viewed(core, &msg, approved, yes) {
                    return done;
                }
                let picture = match self.picture(task, frame) {
                    Ok(p) => p,
                    Err(e) => return self.reply(id, e),
                };
                // The hidden screen itself refuses any change for these.
                let exact = fresh::exact(picture, step) && picture.output.is_none();
                let located = match step {
                    Step::Click { .. } | Step::Drag { .. } | Step::Type { .. } => true,
                    Step::Press { .. } => picture.caret.is_some() || approved,
                    _ => false,
                };
                if located && !exact {
                    let around = fresh::Around {
                        approved,
                        menu,
                        read,
                        field: false,
                    };
                    if self
                        .start_check(core, id, task, frame, step, around)
                        .is_none()
                    {
                        self.retry(&[task]);
                        return self.reply(id, stale);
                    }
                    return Ok(());
                }
                self.deliver(core, id, task, frame, step, (approved, menu))
            }
            ToCore::Status(status) => {
                for task in &status.tasks {
                    match task.state {
                        TaskState::Done if self.owned.contains_key(&task.task) => {
                            self.control(core, task.task, Control::Pause)?;
                            if let Some(g) = self.grants.get_mut(&task.task) {
                                g.done = true;
                            }
                        }
                        TaskState::Stopped | TaskState::Done | TaskState::Failed => {
                            self.control(core, task.task, Control::Stop)?;
                        }
                        TaskState::Paused => {
                            self.control(core, task.task, Control::Pause)?;
                        }
                        _ => {}
                    }
                }
                if self.grants.is_empty()
                    && !core.voice.held()
                    && status.tasks.iter().all(|t| {
                        matches!(
                            t.state,
                            TaskState::Done | TaskState::Stopped | TaskState::Failed
                        )
                    })
                {
                    self.idle = Instant::now() + Duration::from_secs(60);
                }
                self.status(core, status);
                Ok(())
            }
        }
    }

    fn deliver(
        &mut self,
        core: &mut WorkspaceCore,
        id: u64,
        task: TaskId,
        frame: u64,
        step: &Step,
        (approved, menu): (bool, bool),
    ) -> Result<(), ()> {
        // The user can take the mouse while Core looks at the page. After a
        // yes the hand is still on it.
        // A menu can open in that time too.
        let hand = !approved && self.hand_rests(task).is_some();
        // So can the clipboard that the user agreed to paste.
        let paste = self.paste.take_if(|(step, _)| *step == id);
        let other = paste.is_some_and(|(_, clip)| clip != core.clipboard_id);
        let result = if hand || other || self.covered(core, task, frame, step, menu) {
            Err(Outcome::Stale)
        } else {
            self.act(core, id, task, frame, step)
        };
        if result.is_ok() {
            self.touch(task);
        } else if result == Err(Outcome::Stale) {
            self.retry(&[task]);
        }
        match result {
            Ok(()) if self.busy() => Ok(()),
            Ok(()) => self.acted(id),
            Err(Outcome::Stale) => self.reply(id, changed(approved)),
            Err(e) => self.reply(id, e),
        }
    }

    fn keep_picture(&mut self, task: TaskId, frame: u64) {
        if let Some(g) = self.grants.get_mut(&task) {
            g.in_use = Some(frame);
            self.references.prune(&self.grants);
        }
    }

    /// The step is done. The app still has to draw what it did.
    fn acted(&mut self, id: u64) -> Result<(), ()> {
        self.typed(id);
        self.draws(DRAWS);
        self.reply(id, Outcome::Done)
    }

    /// Send no picture from before this time is over.
    fn draws(&mut self, time: Duration) {
        let now = crate::voice::monotonic_ns().unwrap_or_default();
        self.acted = self.acted.max(now + time.as_nanos() as u64);
    }

    fn touch(&mut self, task: TaskId) {
        if let Some(g) = self.grants.get_mut(&task) {
            self.idle = Instant::now() + LEASE;
            g.until = self.idle;
        }
    }

    fn advance(&mut self, core: &mut WorkspaceCore) -> Result<(), ()> {
        let now = Instant::now();
        self.check_reads(core)?;
        self.check_watches(core);
        self.check_look(core)?;
        if self.memory_until.is_some_and(|until| now >= until) {
            self.memory_until = None;
            core.queue_redraw();
        }
        if now >= self.idle {
            return Err(());
        }
        if !self
            .grants
            .values()
            .any(|g| !g.paused && g.output.is_some())
        {
            if self.checking.is_none() {
                self.worker = None;
            }
            self.readback = None;
            self.copy = None;
        }
        while let Some(task) = self
            .grants
            .iter()
            .find_map(|(&task, g)| (now >= g.until).then_some(task))
        {
            self.leave(core, task)?;
        }
        if let Some(start) = self.starting.take() {
            match start.result.try_recv() {
                Ok(owner) => {
                    core.live.sites.make_private(&owner.id);
                    self.owned.insert(start.task, owner);
                    self.handle(core, start.watch, false)?;
                    if !self.grants.contains_key(&start.task) {
                        self.owned.remove(&start.task);
                    }
                }
                Err(async_channel::TryRecvError::Empty) => self.starting = Some(start),
                Err(_) => self.answer(start.watch, Outcome::NotAllowed)?,
            }
        }
        if self.workspace != core.active_workspace {
            self.drawing = false;
            self.workspace = core.active_workspace;
            self.ui = Default::default();
            self.pin = None;
            self.release(core);
            core.queue_redraw();
        }
        if (self.drawing || self.pin.is_some()) && !core.voice.held() {
            self.pin = None;
            self.ui.ink = Default::default();
            self.drawing = false;
        }
        if !self.drawing {
            self.tick_hands(core)?;
            self.read_paste(core)?;
        }
        if let Some(p) = &mut self.prompt {
            if now >= p.until && p.answer.is_none() {
                core.cancel_prompt(&p.owner);
                p.answer = Some(false);
            }
            if p.answer.is_none() {
                p.answer = match p.result.try_recv() {
                    Ok(answer) => Some(answer == "confirm" && core.modal_claimed),
                    Err(async_channel::TryRecvError::Closed) => Some(false),
                    _ => None,
                };
            }
            if let Some(ok) = p.answer {
                core.reap_launchers();
                // Input needs the desktop as it was before the question. Wait
                // for the dialog to leave it, or the approval would be lost.
                let settled = self.prompt.as_mut().is_some_and(|p| {
                    let end = *p.settle.get_or_insert(now + Duration::from_millis(600));
                    !ok || now >= end
                        || !matches!(&p.request, ToCore::Act { task, .. } | ToCore::Ask { task, .. }
                            if self.grants.get(task).is_some_and(|g| g.output.is_some()))
                        || core.live_clear()
                });
                if settled
                    && core.prompt_child.is_none()
                    && core.modal.is_none()
                    && core.pending_modal.is_none()
                {
                    let mut p = self.prompt.take().unwrap();
                    self.draws(FADES);
                    if let Some(site) = p.site.take() {
                        // No answer at all is no answer for the next time.
                        if now < p.until {
                            core.live.sites.answered(site, ok);
                        } else {
                            self.refuse_waiting(core)?;
                        }
                    }
                    if ok && now < p.until {
                        self.yes = p.yes;
                        self.motion_grace = Some((Instant::now(), 0.));
                        if let ToCore::Watch { place, .. } = &p.request {
                            if core.live_source(place).and_then(|(_, o)| o) != p.screen {
                                return self.answer(p.request, Outcome::NotAllowed);
                            }
                        }
                        if let Some(clip) = p.paste {
                            let ToCore::Act {
                                id, task, frame, ..
                            } = &p.request
                            else {
                                return Err(());
                            };
                            if clip.serial != core.clipboard_id
                                || !self.picture(*task, *frame).is_ok_and(|p| p.current(core))
                            {
                                self.retry(&[*task]);
                                return self.answer(p.request, Outcome::Changed);
                            }
                            // The source can offer different bytes on the next
                            // request. Serve only the text the user approved.
                            if core.clipboard.is_none() {
                                core.copy_to_clipboard(clip.text);
                            }
                            self.paste = Some((*id, core.clipboard_id));
                        }
                        self.handle(core, p.request, p.approved)?;
                        self.yes = None;
                    } else {
                        self.answer(p.request, Outcome::Declined)?;
                    }
                }
            }
        }
        self.check_waiting(core)?;
        if !core.voice.recording() {
            while let Some(msg) = self.later.pop_back() {
                self.queue.push_front(msg);
            }
        }
        if self.ready() {
            if let Some(ToCore::Watch {
                task,
                place,
                per_second: 1..,
                ..
            }) = self.queue.front()
            {
                if !matches!(place,Place::Hidden{run} if run.is_empty())
                    && !self.grants.contains_key(task)
                    && self.task_title(*task).is_none()
                {
                    let until = self
                        .title_deadline
                        .get_or_insert(now + Duration::from_millis(60));
                    if now < *until {
                        return Ok(());
                    }
                }
            }
            self.title_deadline = None;
            if let Some(msg) = self.queue.pop_front() {
                self.handle(core, msg, false)?;
            }
        }
        Ok(())
    }

    /// Voice's next step would click or type while the user's hand is busy.
    fn hand_busy(&self) -> Option<Instant> {
        match self.queue.front() {
            Some(ToCore::Act { task, .. }) => self.hand_rests(*task),
            _ => None,
        }
    }

    /// When this task may click and type again. A hidden screen never waits.
    fn hand_rests(&self, task: TaskId) -> Option<Instant> {
        let rest = self.hand? + HAND_REST;
        let real = self.grants.get(&task).is_none_or(|g| g.output.is_some());
        (real && Instant::now() < rest).then_some(rest)
    }

    fn ready(&self) -> bool {
        if self.busy() || self.look.is_some() || self.drawing || self.hand_busy().is_some() {
            return false;
        }
        // Another task cannot displace an active hold. Its picture is
        // checked again once the seat is available.
        if let (Some(ToCore::Act { task, .. }), Some(h)) = (self.queue.front(), &self.held) {
            if *task != h.task
                && self
                    .grants
                    .get(task)
                    .is_some_and(|g| g.output.is_some() && !g.paused)
            {
                return false;
            }
        }
        true
    }

    fn schedule(&mut self, core: &mut WorkspaceCore, mut at: Instant) -> Result<(), ()> {
        let now = Instant::now();
        at = at.min(self.idle);
        if let Some(deadline) = self.reads.deadline() {
            at = at.min(deadline);
        }
        if let Some(look) = &self.look {
            at = at.min(look.until);
        } else if !self.waiting.is_empty() && self.prompt.is_none() {
            at = if self.blocked {
                at.min(now + RETRY)
            } else {
                now
            };
        }
        if let Some(until) = self.memory_until {
            at = at.min(until);
        }
        for g in self.grants.values() {
            at = at.min(g.until);
        }
        if self.ready() && !self.queue.is_empty() {
            at = at.min(self.title_deadline.unwrap_or(now));
        }
        if let Some(p) = &self.prompt {
            at = at.min(if p.answer.is_some() {
                now + Duration::from_millis(20)
            } else {
                p.until
            });
        }
        if let Some(rest) = self.hand_busy() {
            at = at.min(rest);
        }
        if let Some(held) = &self.held {
            at = at.min(held.next);
        }
        if let Some(t) = self.typing.as_ref().filter(|_| !self.drawing) {
            at = at.min(t.next);
        }
        if self.starting.is_some()
            || (self.reading.is_some() || self.hidden_input.is_some()) && !self.drawing
        {
            at = at.min(now + Duration::from_millis(2));
        }
        if self.timer.as_ref().is_some_and(|t| t.0 <= at) {
            return Ok(());
        }
        if let Some((_, token)) = self.timer.take() {
            core.loop_handle.remove(token);
        }
        let token = core
            .loop_handle
            .insert_source(Timer::from_deadline(at), |_, _, data| {
                if let Some(s) = &mut data.state.live.session {
                    s.timer = None;
                }
                TimeoutAction::Drop
            })
            .map_err(|_| ())?;
        self.timer = Some((at, token));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_fail_closed() {
        for doc in [
            ConfigDoc::Missing,
            ConfigDoc::Failed,
            ConfigDoc::Parsed(
                serde_json::json!({"agent":{"live":{"realApps":"true","enabled":1}}}),
            ),
        ] {
            let settings = Settings::read(&doc);
            assert!(settings.real == Real::Nothing && !settings.enabled);
        }
        let doc = ConfigDoc::Parsed(serde_json::json!({"agent":{"live":{"enabled":true}}}));
        let s = Settings::read(&doc);
        assert!(s.enabled && s.real == Real::Nothing && !s.strict);
        let real = |live| {
            Settings::read(&ConfigDoc::Parsed(
                serde_json::json!({"agent":{"live":live}}),
            ))
            .real
        };
        for (live, level) in [
            (serde_json::json!({"realApps": true}), Real::See),
            (serde_json::json!({"realApps": false}), Real::Nothing),
            (serde_json::json!({"realScreen": "see"}), Real::See),
            (serde_json::json!({"realScreen": "use"}), Real::Use),
            (
                serde_json::json!({"realScreen": "use", "realApps": false}),
                Real::Use,
            ),
            (
                serde_json::json!({"realScreen": "off", "realApps": true}),
                Real::Nothing,
            ),
            (
                serde_json::json!({"realScreen": true, "realApps": true}),
                Real::Nothing,
            ),
            (serde_json::json!({"realScreen": ["use"]}), Real::Nothing),
        ] {
            assert_eq!(real(live.clone()), level, "{live}");
        }
        let doc = ConfigDoc::Parsed(serde_json::json!({"agent":{"live":{"askEachStep":true}}}));
        assert!(Settings::read(&doc).strict);
    }
    #[test]
    fn protected_apps_and_prompts_are_omitted() {
        for (title, app) in [
            ("Passwort eingeben", "example"),
            ("", "org.workspace.Settings"),
            ("", "pinentry-gtk"),
            ("Password required", "browser"),
        ] {
            assert!(!eyes::allowed(title, app));
        }
    }
    #[test]
    fn a_paused_task_needs_local_input_before_resuming() {
        use crate::screenfit::desk::{plug, DP1_ID};
        use smithay::reexports::wayland_server::Display;
        use std::io::Read;
        let mut events = calloop::EventLoop::try_new().unwrap();
        let mut core = WorkspaceCore::new(&mut events, Display::new().unwrap());
        plug(
            &mut core,
            "DP-1",
            DP1_ID,
            (1280, 720),
            smithay::utils::Transform::Normal,
            smithay::output::Scale::Integer(1),
            (0, 0),
        );
        core.live.settings = Settings {
            enabled: true,
            real: Real::Use,
            strict: false,
        };
        let (socket, mut peer) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        peer.set_nonblocking(true).unwrap();
        let mut next = || {
            let mut size = [0; 4];
            peer.read_exact(&mut size).unwrap();
            let mut body = vec![0; u32::from_be_bytes(size) as usize];
            peer.read_exact(&mut body).unwrap();
            serde_json::from_slice::<ToHelper>(&body).unwrap()
        };
        core.connect_live(socket);
        assert_eq!(next(), ToHelper::Kept { bytes: 0 });
        let task = TaskId(11);
        let watch = ToCore::Watch {
            task,
            place: Place::Screen {
                output: "DP-1".into(),
            },
            per_second: 10,
            longest_edge: 640,
        };
        let mut s = core.live.session.take().unwrap();
        s.handle(&mut core, watch.clone(), true).unwrap();
        assert!(matches!(
            next(),
            ToHelper::Watching {
                result: Outcome::Done,
                ..
            }
        ));
        assert_eq!(core.live.approved.len(), 1);
        let other = TaskId(12);
        let shared = ToCore::Watch {
            task: other,
            place: s.grants[&task].place.clone(),
            per_second: 10,
            longest_edge: 640,
        };
        s.handle(&mut core, shared, false).unwrap();
        assert!(matches!(
            next(),
            ToHelper::Watching {
                result: Outcome::Done,
                ..
            }
        ));
        assert_eq!(s.grants[&task].next, s.grants[&other].next);
        assert!(s.prompt.is_none());
        s.control(&mut core, other, Control::Stop).unwrap();
        s.grants.get_mut(&task).unwrap().until = Instant::now() + Duration::from_secs(30);
        s.touch(task);
        let deadline = s.grants[&task].until;
        assert!(deadline > Instant::now() + Duration::from_secs(1799));
        core.live.session = Some(s);
        // The user's hand pauses nothing now. The pause button does.
        core.live_physical(false);
        core.live_control(task, Control::Pause);
        assert_eq!(
            next(),
            ToHelper::Control {
                task,
                action: Control::Pause
            }
        );
        let mut s = core.live.session.take().unwrap();
        let off = ToCore::Watch {
            task,
            place: Place::Screen {
                output: "DP-1".into(),
            },
            per_second: 0,
            longest_edge: 640,
        };
        s.handle(&mut core, off, false).unwrap();
        s.handle(&mut core, watch.clone(), false).unwrap();
        assert!(s.prompt.is_none());
        assert!(matches!(
            next(),
            ToHelper::Watching {
                result: Outcome::Paused,
                ..
            }
        ));
        assert_eq!(s.picture(task, 1).err(), Some(Outcome::Paused));
        core.live.session = Some(s);
        for action in [
            Control::Resume,
            Control::Pause,
            Control::Resume,
            Control::Stop,
        ] {
            core.live_control(task, action);
            assert_eq!(next(), ToHelper::Control { task, action });
            if action == Control::Resume {
                let mut s = core.live.session.take().unwrap();
                s.handle(&mut core, watch.clone(), false).unwrap();
                assert!(s.prompt.is_none());
                assert!(matches!(
                    next(),
                    ToHelper::Watching {
                        result: Outcome::Done,
                        ..
                    }
                ));
                core.live.session = Some(s);
            }
            let session = core.live.session.as_ref().unwrap();
            let state = session.picture(task, 1).err();
            match action {
                Control::Resume => {
                    assert_eq!(session.grants[&task].until, deadline);
                    assert!(session.grants[&task].dirty);
                    assert_eq!(state, Some(Outcome::Stale));
                }
                Control::Pause => assert_eq!(state, Some(Outcome::Paused)),
                Control::Stop => assert_eq!(state, Some(Outcome::NotAllowed)),
            }
        }
        core.stop_live();
        assert!(core.live.approved.is_empty());
        assert_eq!(next(), ToHelper::Stop {});
    }
}

#[cfg(test)]
mod regression;
#[cfg(test)]
pub(crate) use hands::finds;
