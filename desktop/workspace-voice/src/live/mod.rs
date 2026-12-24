//! On-demand live planning. The shell owns the login checkpoint and grants.
//! Feed events to Session and dispatch its effects after every call.
mod consent;
mod controls;
mod fast;
pub(crate) mod host;
mod judge;
use judge::{Judge, Review, Verdict};
mod memory;
mod model;
mod navigation;
mod picture;
mod plan;
mod runner;
mod selection;
#[cfg(test)]
pub(crate) use selection::answer_from;
pub(crate) use selection::AUTO;
pub use selection::{best_answer, best_local};
mod task;
mod text;
use text::Words;
mod wire;
pub use consent::{Evidence, Purpose};
pub use model::account_worker;
use model::{Client, Failure, Provider};
use picture::{Numbered, Picture, Pointer};
use plan::*;
use runner::Runner;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use voice_protocol::{live::*, meaning, valid_device_text as valid};

use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};

struct Job {
    id: u64,
    text: String,
    png: Option<Vec<u8>>,
    /// The user still speaks, so the words can change.
    early: bool,
}

/// Only the host chooses a place and budgets. A hidden blank browser must
/// have network and session restore disabled before allowing preparation.
#[derive(Clone)]
struct Grant {
    place: Place,
    max_steps: u16,
    duration: Duration,
    blank_browser: Option<String>,
}

enum Effect {
    Core(ToCore),
    Infer(Job),
    Judge(u64, Box<Review>),
    Cancel(u64),
    Fast {
        task: TaskId,
        frame: u64,
        rules: String,
        remaining: u16,
        until: Instant,
    },
    StopFast(TaskId),
}

#[derive(Default)]
struct Output {
    serial: u64,
    judge: bool,
    local_labels: bool,
    answers_only: bool,
    /// Voice may look at the real screens and draw there, no more.
    look_only: bool,
    /// What the last answer offered to point at.
    offer: Option<String>,
    /// Nothing happens before the user has finished speaking.
    final_only: bool,
    warned: bool,
    display_notes: bool,
    card: Option<TaskId>,
    long_reply: Option<String>,
    queue: Vec<Effect>,
}

impl Output {
    fn id(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }
    fn send(&mut self, m: ToCore) {
        if m.valid()
            && !(self.answers_only
                && matches!(
                    m,
                    ToCore::Act { .. } | ToCore::Show { .. } | ToCore::Hide { .. }
                ))
        {
            self.queue.push(Effect::Core(m))
        }
    }
    fn infer(&mut self, text: Value, png: Option<Vec<u8>>, early: bool) -> u64 {
        let id = self.id();
        self.queue.push(Effect::Infer(Job {
            id,
            text: text.to_string(),
            png,
            early,
        }));
        id
    }
    fn cancel(&mut self, id: u64) {
        self.queue.retain(|e| {
            !matches!(e,Effect::Infer(j) if j.id==id) && !matches!(e,Effect::Judge(i,_) if *i==id)
        });
        self.queue.push(Effect::Cancel(id));
    }
}

#[derive(Serialize, Deserialize, PartialEq)]
enum Origin {
    Helper,
    Picture,
    Fast,
}

#[derive(Serialize, Deserialize)]
struct Observation {
    source: Origin,
    text: String,
}

#[derive(Serialize, Deserialize)]
struct Record {
    task: TaskId,
    title: String,
    state: TaskState,
    words: VecDeque<String>,
    observations: VecDeque<Observation>,
    #[serde(default, skip_serializing_if = "VecDeque::is_empty")]
    verified: VecDeque<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    page: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shown_price: Option<(u64, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shown: Option<(u64, String)>,
}

fn append<T>(q: &mut VecDeque<T>, s: T, limit: usize) {
    if q.len() == limit {
        q.pop_front();
    }
    q.push_back(s)
}

fn short(s: &str, limit: usize) -> String {
    let mut end = s.len().min(limit);
    while !s.is_char_boundary(end) {
        end -= 1
    }
    s[..end].to_owned()
}

/// The length of the beginning two versions of a sentence share.
fn common(a: &str, b: &str) -> usize {
    a.chars()
        .zip(b.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum()
}

fn title(words: &str) -> String {
    let line = words.trim().trim_end_matches(['.', '?', '!']);
    let line = if line.is_empty() { words } else { line };
    if line.len() <= 64 {
        return line.to_owned();
    }
    let prefix = short(line, 61);
    let prefix = prefix
        .rsplit_once(' ')
        .filter(|(s, _)| s.len() >= 24)
        .map_or(prefix.as_str(), |(s, _)| s);
    prefix.to_owned()
}

fn unassigned(place: &Place) -> bool {
    matches!(place, Place::Hidden { run } if run.is_empty())
}

enum Pending {
    Infer(u64),
    Review(u64, Step),
    Ask(u64),
    Sent(u64, String),
    Draw(u64, bool),
    Showing(Instant, TaskState),
    Fast,
}

impl Pending {
    fn id(&self) -> Option<u64> {
        match self {
            Self::Infer(i) | Self::Ask(i) | Self::Sent(i, _) | Self::Draw(i, _) => Some(*i),
            Self::Fast | Self::Review(..) | Self::Showing(..) => None,
        }
    }
}

struct Task {
    record: Record,
    needs_input: bool,
    doubtful: bool,
    read_only: bool,
    place: Place,
    until: Instant,
    paused_for: Option<Duration>,
    last_frame: Option<u64>,
    incoming: Option<u64>,
    last_read: Option<Instant>,
    controls: Option<controls::Controls>,
    fresh_controls: Option<controls::Controls>,
    in_use: Option<u64>,
    /// What the local check read around the next click.
    read: Option<Area>,
    replans: u8,
    remaining: u16,
    picture: Option<Picture>,
    words: Words,
    second_read: Option<Words>,
    restoring: bool,
    reference: Option<String>,
    /// The last answer on the screen. "That one" in a mark can mean it.
    said: Option<String>,
    reworded: bool,
    resubmitted: bool,
    look_at: Option<Instant>,
    /// The planner got this picture without a list of controls.
    blind: bool,
    /// The field, or only its caret, that got the last text.
    typed_in: Option<Area>,
    /// The local check let that text in, without asking the user.
    typed_freely: bool,
    /// The next text goes into a field that passed as a search, a place, a
    /// date or a filter, so it may take the place of the old one.
    known_field: bool,
    /// The last click only went into a field, and nothing was typed before.
    into_field: bool,
    /// The planner gave up before it searched and had to start again.
    sent_back: bool,
    field_frame: Option<u64>,
    clicked_window: Option<u64>,
    field_reads: u8,
    editor: Option<Area>,
    hover_attempts: u8,
    previous: Option<(u64, String)>,
    last_change: Option<Step>,
    /// What `last_change` was before the step that Core may still refuse.
    before_change: Option<Step>,
    checking: bool,
    before_input: Option<Vec<u8>>,
    tried_alternative: bool,
    cookie: Option<Area>,
    managed: bool,
    newer: Option<Picture>,
    ink: Vec<Vec<Point>>,
    pending: Option<Pending>,
    actions: VecDeque<Action>,
    shapes: Vec<Shape>,
    watching: bool,
    preview: Option<Intent>,
    browser: Option<String>,
    answer: Option<String>,
}

struct Speech {
    job: u64,
    complete: bool,
    grant: Grant,
}

#[derive(Default)]
struct Session {
    tasks: VecDeque<Task>,
    out: Output,
    routing: Option<Speech>,
    finals: VecDeque<(Speech, String)>,
    reply_text: Option<String>,
    heard: String,
    read: usize,
    next_task: u32,
    seen_output: Option<String>,
    previous_output: Option<String>,
    recipient: Option<String>,
    focused: Option<u64>,
    /// Tasks that the first word of this sentence has paused.
    held: Vec<TaskId>,
}

impl Task {
    // Core can temporarily route the owner's feed to its dialog. Keep
    // watching the owner so the feed returns when the dialog closes.
    fn accepts_frame(&self, task: TaskId, place: &Place) -> bool {
        self.id() == task
            && self.watching
            && (self.place == *place
                || matches!(
                    (&self.place, place),
                    (Place::Window { .. }, Place::Window { .. })
                ))
    }
}

impl Session {
    /// Standalone drivers without a local judge retain the stricter
    /// confirmation policy. Runner installs this before the first frame.
    pub fn enable_judge(&mut self) {
        self.out.judge = true
    }

    pub fn reviewed(&mut self, id: u64, verdict: Verdict) {
        self.expire();
        let Some(t) = self
            .tasks
            .iter_mut()
            .find(|t| matches!(t.pending,Some(Pending::Review(n,_)) if n==id))
        else {
            return;
        };
        let Some(Pending::Review(_, step)) = t.pending.take() else {
            return;
        };
        // Do not ask about a place that already looks different. For anything
        // else Core compares the place itself right before the input.
        if !matches!(
            verdict,
            Verdict::Allow | Verdict::Around(_) | Verdict::Editor(_)
        ) && t.moved(&step)
        {
            if let Some(p) = t.newer.take() {
                t.actions.clear();
                return t.receive(&mut self.out, p);
            }
        }
        t.reviewed(&mut self.out, step, verdict)
    }

    pub fn drain(&mut self) -> Vec<Effect> {
        let mut effects = std::mem::take(&mut self.out.queue);
        let status = Status {
            heard: self.heard.clone(),
            read: self.read,
            tasks: self
                .tasks
                .iter()
                .map(|t| TaskLine {
                    task: t.id(),
                    state: t.record.state,
                    title: if t.restoring && t.watching {
                        format!("{} · Private, signed out", t.record.title)
                    } else {
                        t.record.title.clone()
                    },
                    place: Some(t.place.clone()),
                })
                .collect(),
        };
        effects.push(Effect::Core(ToCore::Status(status)));
        effects
    }

    /// The caller sets one deadline while work is outstanding. No idle timer.
    pub fn deadline(&self) -> Option<Instant> {
        self.tasks
            .iter()
            .filter(|t| t.watching)
            .map(|t| match t.pending {
                Some(Pending::Showing(end, _)) => end.min(t.until),
                _ => t.look_at.map_or(t.until, |at| at.min(t.until)),
            })
            .min()
    }
    pub fn expire(&mut self) {
        for t in &mut self.tasks {
            if let Some(Pending::Showing(end, state)) = t.pending {
                if Instant::now() >= end {
                    t.stop(&mut self.out, state)
                }
            } else if t.watching && Instant::now() >= t.until {
                t.fail(&mut self.out, "The task reached its time limit.")
            } else if t.watching && t.look_at.is_some_and(|at| Instant::now() >= at) {
                t.look_at = None;
                t.watch(&mut self.out, 2)
            }
        }
    }

    fn dismiss_notes(&mut self) {
        for t in &mut self.tasks {
            if let Some(Pending::Showing(_, state)) = t.pending {
                t.stop(&mut self.out, state);
            }
        }
    }

    fn end_preview(&mut self) {
        if let Some(s) = self.routing.take() {
            self.out.cancel(s.job)
        }
        if let Some(i) = self.tasks.iter().position(|t| t.record.words.is_empty()) {
            if let Some(mut t) = self.tasks.remove(i) {
                t.stop(&mut self.out, TaskState::Done)
            }
        }
    }
    /// The words now read differently. Plan for them while the user still
    /// speaks, so a wrong first guess costs nothing at the end.
    fn reguess(&mut self, place: &Place) {
        let Some(t) = self
            .tasks
            .iter_mut()
            .find(|t| t.watching && t.preview == Some(Intent::Interact) && t.place == *place)
        else {
            return;
        };
        if host::continues(&t.record.title, &self.heard) {
            return;
        }
        t.record.title = title(&self.heard);
        if let Some(Pending::Infer(job)) = t.pending {
            t.pending = None;
            self.out.cancel(job)
        }
        t.actions.clear();
        if let Some(p) = t.newer.take() {
            t.receive(&mut self.out, p)
        } else if t.pending.is_none() && t.picture.is_some() {
            t.consider(&mut self.out, None)
        }
    }

    pub fn hear(&mut self, words: &str, complete: bool, grant: Grant) {
        // A growing partial can finish planning while speech continues.
        // A correction, final transcript or changed grant supersedes it.
        if !complete
            && host::normalized(words).starts_with(&host::normalized(&self.heard))
            && valid(words, voice_protocol::MAX_TRANSCRIPT_BYTES)
            && (self
                .routing
                .as_ref()
                .is_some_and(|s| !s.complete && s.grant.place == grant.place)
                || self.tasks.iter().any(|t| {
                    t.record.words.is_empty()
                        && (t.place == grant.place
                            || (unassigned(&grant.place)
                                && matches!(t.place, Place::Hidden { .. })))
                }))
        {
            self.read = self.read.min(common(&self.heard, words));
            self.heard = words.into();
            return;
        }
        if grant.max_steps == 0
            || grant.duration.is_zero()
            || !valid(words, voice_protocol::MAX_TRANSCRIPT_BYTES)
        {
            self.end_preview();
            return;
        }
        if complete {
            if let Some(s) = self.routing.take() {
                self.out.cancel(s.job)
            }
        } else {
            self.end_preview();
        }
        self.heard = words.into();
        self.read = words.len();
        let history: Vec<_> = self
            .tasks
            .iter()
            .filter(|t| !t.record.words.is_empty())
            .map(|t| json!({"task":t.id(),"spoken":t.record.words,"state":t.record.state}))
            .collect();
        let job = self.out.infer(
            json!({"spoken":words,"partial":!complete,"history":history}),
            None,
            !complete,
        );
        let speech = Speech {
            job,
            complete,
            grant,
        };
        if complete {
            // The inference id identifies this final even when another turn
            // has already replaced the partial text shown in the pill.
            self.finals.push_back((speech, words.to_owned()));
        } else {
            self.routing = Some(speech);
        }
    }

    fn add(&mut self, grant: Grant, label: &str, words: VecDeque<String>) -> Option<&mut Task> {
        if unassigned(&grant.place) {
            if self
                .tasks
                .iter()
                .filter(|t| {
                    matches!(t.place, Place::Hidden { .. })
                        && (t.watching || t.record.state == TaskState::Paused)
                })
                .count()
                >= 4
            {
                return None;
            }
        } else if matches!(grant.place, Place::Hidden { .. })
            && self
                .tasks
                .iter()
                .any(|t| t.watching && t.place == grant.place)
        {
            return None;
        }
        if self.tasks.len() == 12 {
            let i = self.tasks.iter().position(|t| {
                matches!(
                    t.record.state,
                    TaskState::Done | TaskState::Failed | TaskState::Stopped
                )
            })?;
            self.tasks.remove(i);
        }
        self.next_task = self.next_task.checked_add(1)?;
        let record = Record {
            task: TaskId(self.next_task),
            title: title(label),
            state: TaskState::Thinking,
            words,
            observations: VecDeque::new(),
            verified: VecDeque::new(),
            page: None,
            shown_price: None,
            shown: None,
        };
        let mut task = Task::new(record, grant.place.clone());
        task.reference = self.last_price(label);
        task.said = self.last_answer(label);
        task.start(&mut self.out, grant);
        self.tasks.push_back(task);
        self.tasks.back_mut()
    }

    fn last_price(&self, words: &str) -> Option<String> {
        price_mark(words)?;
        self.tasks
            .iter()
            .filter_map(|t| t.record.shown_price.as_ref())
            .max_by_key(|(id, _)| id)
            .map(|(_, price)| price.clone())
    }

    fn last_answer(&self, words: &str) -> Option<String> {
        self.tasks
            .iter()
            .filter(|_| marking(words))
            .filter_map(|t| t.record.shown.as_ref())
            .max_by_key(|(id, _)| id)
            .map(|(_, text)| text.clone())
    }

    fn route(&mut self, s: Speech, r: Route) {
        use Intent::*;
        let mut grant = s.grant;
        if !s.complete {
            if self.out.answers_only {
                return;
            }
            if matches!(r.route, Prepare | Point) {
                let browser = grant.blank_browser.clone().filter(|name| {
                    valid(name, voice_protocol::MAX_NAME_BYTES)
                        && matches!(grant.place, Place::Hidden { .. })
                });
                if r.route == Prepare && browser.is_none() {
                    return;
                }
                let label = self.heard.clone();
                if let Some(t) = self.add(grant, &label, VecDeque::new()) {
                    t.preview = Some(r.route);
                    if let Some(name) = browser.filter(|_| t.preview == Some(Prepare)) {
                        t.actions.push_back(Action::Open { name })
                    }
                }
            }
            return;
        }
        // A stop counts whatever the words are. A wrong one costs a sentence.
        let latest = r.task.or_else(|| host::latest(self));
        match r.route {
            Stop | Pause | Nothing => {
                self.held.clear();
                let action = if r.route == Stop {
                    Control::Stop
                } else {
                    Control::Pause
                };
                let live = latest.filter(|id| self.tasks.iter().any(|t| t.id() == *id && t.live()));
                if let Some(id) = live {
                    self.control(id, action);
                }
                self.reply_text = Some(
                    match (live, &r.route) {
                        (None, Nothing) => "What should I find or open?",
                        (None, _) => "Nothing is running.",
                        (_, Stop) => "I stopped it. What next?",
                        (_, Pause) => host::PAUSED,
                        _ => host::INSTEAD,
                    }
                    .into(),
                );
                return;
            }
            StopAll => return self.stop(),
            _ => self.go_on(),
        }
        // An inference can select a task, but cannot supply the command. The
        // words have to say that work may go on.
        let positive = meaning::meaning(&self.heard).positive();
        let line = host::normalized(&self.heard);
        let line = line.strip_prefix("please ").unwrap_or(&line);
        let says = |list: &[&str]| {
            list.iter().any(|w| {
                line.strip_prefix(w)
                    .is_some_and(|tail| tail.is_empty() || tail.starts_with(' '))
            })
        };
        let fits = match r.route {
            Resume => positive,
            Show => positive && says(&["show", "bring it back"]),
            Hide => positive && (says(&["hide"]) || host::puts_away(line)),
            _ => true,
        };
        if !fits {
            self.reply_text = Some("I couldn't match those words to a task.".into());
            return;
        }
        let r = if marking(&self.heard)
            || (r.route == Answer && host::about_view(line))
            // "Is there a cheaper one?" asks. It changes nothing.
            || (r.route == Continue && !positive)
            || self.out.answers_only
                && matches!(r.route, New | Interact | Hide | Show | Continue | Resume)
        {
            Route {
                route: Read,
                task: None,
                _text: None,
            }
        } else {
            r
        };
        if matches!(r.route,New|Interact) && !matches!(grant.place,Place::Hidden{..})
            && self.tasks.iter().any(|t|t.watching && t.preview.is_none() && !t.read_only && t.answer.is_none() && !matches!(t.place, Place::Hidden{..}) && !matches!((&t.place,&grant.place),(Place::Screen{output:a},Place::Screen{output:b}) if a!=b)) {
            grant.place=Place::Hidden{run:String::new()};
        }
        if matches!(r.route, New | Read | Interact) {
            let reference = self.last_price(&self.heard);
            let said = self.last_answer(&self.heard);
            if let Some(t) = self.tasks.iter_mut().find(|t| {
                t.watching
                    && matches!(t.preview, Some(Prepare | Interact))
                    && (grant.place == t.place
                        || (unassigned(&grant.place) && matches!(t.place, Place::Hidden { .. })))
            }) {
                // Keep the browser Core has already opened, including an
                // in-flight OpenApp. Only the final words reach the planner.
                let planned = t.preview == Some(Interact)
                    && host::continues(&t.record.title, &self.heard)
                    && r.route == Interact
                    && host::search(&self.heard)
                    && host::search(&t.record.title);
                if !planned && t.preview == Some(Interact) {
                    if let Some(Pending::Infer(job)) = t.pending.take() {
                        self.out.cancel(job)
                    }
                }
                t.preview = None;
                t.reference = reference;
                t.said = said;
                append(&mut t.record.words, self.heard.clone(), 4);
                t.record.title = title(&self.heard);
                t.needs_input = r.route == Interact;
                t.read_only = r.route == Read;
                t.remaining = t.remaining.min(grant.max_steps);
                t.until = t
                    .until
                    .min(Instant::now() + grant.duration.min(Duration::from_secs(600)));
                if !planned {
                    t.actions.clear()
                }
                if t.pending.is_none() && t.picture.as_ref().is_some_and(|p| t.opening(p)) {
                    // The browser opened during speech and draws its first
                    // page soon. Plan on that picture.
                    t.newer = None;
                    return;
                }
                if t.pending.is_none() && t.picture.is_some() {
                    if let Some(p) = t.newer.take() {
                        t.actions.clear();
                        t.receive(&mut self.out, p);
                        return;
                    }
                    if !t.actions.is_empty() {
                        t.next(&mut self.out, &Numbered);
                        return;
                    }
                    t.consider(&mut self.out, None);
                }
                return;
            }
        }
        self.end_preview();
        match r.route {
            New | Read | Interact => {
                let words = self.heard.clone();
                if let Some(t) = self.add(grant, &words, VecDeque::from([words.clone()])) {
                    t.needs_input = r.route == Interact;
                    t.read_only = r.route == Read;
                } else {
                    self.reply_text = Some("I can't start another task right now.".into());
                }
            }
            Answer | Progress => {
                let text = if r.route == Progress {
                    let titles = self
                        .tasks
                        .iter()
                        .filter(|t| t.watching || t.record.state == TaskState::Paused)
                        .map(|t| {
                            let state = match t.record.state {
                                TaskState::Paused => "Paused",
                                TaskState::Asking => "Waiting for you",
                                _ => "Working on",
                            };
                            format!(r#"{state} "{}""#, t.record.title)
                        })
                        .collect::<Vec<_>>();
                    Some(if titles.is_empty() {
                        "Nothing is running.".into()
                    } else {
                        titles.join(". ")
                    })
                } else {
                    // The router sees no findings. Quote a saved answer locally.
                    let found = self
                        .tasks
                        .iter()
                        .rev()
                        .filter(|t| r.task.is_none_or(|id| t.id() == id))
                        .find_map(|t| {
                            t.record
                                .observations
                                .iter()
                                .rev()
                                .find(|o| o.source == Origin::Picture)
                                .map(|o| o.text.clone())
                        });
                    Some(found.unwrap_or_else(|| "I don't have a saved result for that.".into()))
                };
                self.reply_text = text.filter(|v| valid(v, voice_protocol::MAX_TEXT_BYTES));
            }
            Resume => {
                let paused = r
                    .task
                    .filter(|id| self.tasks.iter().any(|t| t.id() == *id && t.live()));
                if let Some(task) = paused {
                    self.control(task, Control::Resume)
                } else {
                    self.reply_text = Some("That task isn't running.".into())
                }
            }
            Show | Hide | Continue => {
                let Some(i) = self.tasks.iter().position(|t| Some(t.id()) == r.task) else {
                    self.reply_text = Some("Which task do you mean?".into());
                    return;
                };
                if self.tasks[i].record.state == TaskState::Stopped {
                    self.reply_text = Some("That task has stopped.".into());
                    return;
                }
                if r.route == Continue
                    && matches!(self.tasks[i].place,Place::Window{window} if Some(window)==self.focused)
                {
                    grant.place = self.tasks[i].place.clone();
                }
                let hidden = matches!(self.tasks[i].place, Place::Hidden { .. });
                if r.route == Show && self.out.look_only && !hidden {
                    self.reply_text =
                        Some("I can look at your windows, but I can't switch them.".into());
                    return;
                }
                if r.route == Show {
                    self.out.send(ToCore::Show {
                        task: self.tasks[i].id(),
                    });
                }
                if r.route == Hide {
                    grant.place = Place::Hidden { run: String::new() }
                }
                if r.route == Continue && matches!(self.tasks[i].place, Place::Hidden { .. }) {
                    grant.place = self.tasks[i].place.clone();
                }
                let busy = !unassigned(&grant.place)
                    && self.tasks.iter().any(|other| {
                        other.watching && Some(other.id()) != r.task && other.place == grant.place
                    });
                let t = &mut self.tasks[i];
                match r.route {
                    Hide if matches!(t.place, Place::Hidden { .. }) => {
                        self.out.send(ToCore::Hide { task: t.id() });
                    }
                    Hide if !busy && matches!(grant.place, Place::Hidden { .. }) => {
                        // A hidden run has its own blank desktop. Never carry
                        // authorizations or the real browser profile across.
                        if t.watching {
                            grant.max_steps = grant.max_steps.min(t.remaining);
                            grant.duration = grant
                                .duration
                                .min(t.until.saturating_duration_since(Instant::now()));
                        }
                        t.stop(&mut self.out, TaskState::Paused);
                        t.needs_input = true;
                        t.read_only = false;
                        t.restoring = true;
                        t.observe("Private browser, no sign-in. Repeat the original search here. Previous results belong to the old window.");
                        t.start(&mut self.out, grant)
                    }
                    Continue => {
                        // An edit to an active task keeps its existing place
                        // and cannot extend its grant by switching screens.
                        if !t.watching && (busy || grant.place != t.place) {
                            self.reply_text = Some("I can't use that window right now.".into());
                            return;
                        }
                        append(&mut t.record.words, self.heard.clone(), 4);
                        t.needs_input = false;
                        // A question got here first. These words ask for a change.
                        t.read_only = false;
                        if t.watching {
                            t.revise(&mut self.out)
                        } else if t.record.state == TaskState::Paused {
                            self.control(self.tasks[i].id(), Control::Resume)
                        } else {
                            t.start(&mut self.out, grant);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    /// A late result from a cancelled request cannot cause an action.
    pub fn reply(&mut self, id: u64, result: Result<String, Failure>, pointer: &dyn Pointer) {
        self.expire();
        let result = result.and_then(|s| {
            if s.len() <= 16384 {
                Ok(s)
            } else {
                Err(Failure::Invalid)
            }
        });
        let routed = if let Some(i) = self.finals.iter().position(|(s, _)| s.job == id) {
            self.finals.remove(i)
        } else if self.routing.as_ref().is_some_and(|s| s.job == id) {
            self.routing.take().map(|s| (s, self.heard.clone()))
        } else {
            None
        };
        if let Some((s, words)) = routed {
            let later = s.complete && self.heard != words;
            let previous = std::mem::replace(&mut self.heard, words);
            let read = self.read;
            if s.complete {
                self.read = self.heard.len();
            }
            match result
                .and_then(|s| serde_json::from_str::<Route>(&s).map_err(|_| Failure::Invalid))
            {
                Ok(r) if !s.complete && r.route == Intent::Wait && self.read < self.heard.len() => {
                    let words = self.heard.clone();
                    self.hear(&words, false, s.grant)
                }
                Ok(r) => self.route(s, r),
                Err(e) if s.complete => {
                    self.go_on();
                    self.reply_text = Some(e.message().into())
                }
                _ => {}
            }
            if later {
                self.heard = previous;
                self.read = read;
            }
            return;
        }
        let Some(t) = self
            .tasks
            .iter_mut()
            .find(|t| matches!(t.pending,Some(Pending::Infer(j)) if j==id))
        else {
            return;
        };
        t.pending = None;
        let out = &mut self.out;
        if !t.read_below(out) && !fast::portable(t, &result) && !t.still_fits(&result, pointer) {
            if let Some(fresh) = t.newer.take() {
                t.receive(out, fresh);
                return;
            }
        }
        if t.preview == Some(Intent::Interact) {
            if let Ok(plan) =
                result.and_then(|s| serde_json::from_str::<Plan>(&s).map_err(|_| Failure::Invalid))
            {
                if let Some(action @ Action::Click { .. }) = plan.actions.into_iter().next() {
                    t.actions = VecDeque::from([action]);
                }
            }
            return;
        }
        let plan = match result
            .and_then(|s| serde_json::from_str::<Plan>(&s).map_err(|_| Failure::Invalid))
        {
            Ok(p) if (1..=4).contains(&p.actions.len()) => p,
            Ok(_) => return t.fail(out, Failure::Invalid.message()),
            Err(e) => return t.fail(out, e.message()),
        };
        if let Some(p) = &t.picture {
            let signature = (p.frame, json!(&plan.actions).to_string());
            if t.previous.as_ref() == Some(&signature)
                || (matches!(plan.actions.as_slice(), [Action::Fast { .. }])
                    && t.previous
                        .as_ref()
                        .is_some_and(|(_, old)| old.eq_ignore_ascii_case(&signature.1)))
            {
                return t.fail(out, "I couldn't make progress on this picture.");
            }
            t.previous = Some(signature);
        }
        t.actions = plan.actions.into();
        t.shapes.clear();
        t.next(out, pointer)
    }

    #[cfg(test)]
    pub fn picture(&mut self, p: Picture) {
        self.picture_with_field(p, false)
    }

    /// The host may authorize text only when it has independently identified
    /// the focused field as editable and non-secret on this exact frame.
    #[cfg(test)]
    pub fn picture_with_field(&mut self, p: Picture, can_type: bool) {
        self.expire();
        if !p.valid() {
            return;
        }
        let task = self
            .tasks
            .iter()
            .find(|t| t.watching && t.place == p.place)
            .map(Task::id);
        if let Some(task) = task {
            self.frame_for(task, p, can_type)
        }
    }

    pub fn frame_for(&mut self, task: TaskId, p: Picture, can_type: bool) {
        self.expire();
        if !p.valid() || unassigned(&p.place) {
            return;
        }
        if let Some(t) = self
            .tasks
            .iter_mut()
            .find(|t| t.accepts_frame(task, &p.place))
        {
            if t.last_frame == Some(p.frame) || matches!(t.pending, Some(Pending::Showing(..))) {
                return;
            }
            if let Place::Screen { output } = &p.place {
                self.seen_output = Some(output.clone());
            }
            t.last_frame = Some(p.frame);
            if can_type {
                t.field_frame = Some(p.frame);
            }
            if t.preview == Some(Intent::Prepare) {
                if let Some(Action::Open { name }) = t.actions.pop_front() {
                    t.picture = Some(p);
                    return t.act(&mut self.out, Step::OpenApp { name });
                }
            }
            if !self.out.answers_only
                && t.needs_input
                && matches!(p.place, Place::Hidden { .. })
                && p.windows.is_empty()
                && matches!(
                    t.last_change,
                    Some(Step::OpenApp { .. } | Step::OpenLink { .. })
                )
            {
                // Firefox publishes the blank desktop before its first window.
                return;
            }
            if !self.out.answers_only
                && t.needs_input
                && matches!(p.place, Place::Hidden { .. })
                && p.windows.is_empty()
                && p.boxes.is_empty()
            {
                if t.restoring && t.browser.is_some() {
                    if let Some(url) = t.record.page.clone().filter(|s| task::portable(s)) {
                        t.browser = None;
                        t.picture = Some(p);
                        return t.reopen(&mut self.out, url);
                    }
                }
                if let Some(name) = t.browser.take() {
                    t.picture = Some(p);
                    return t.act(&mut self.out, Step::OpenApp { name });
                }
            }
            t.receive(&mut self.out, p)
        }
    }

    fn control(&mut self, task: TaskId, action: Control) {
        let Some(i) = self.tasks.iter().position(|t| t.id() == task) else {
            return;
        };
        if action == Control::Resume
            && self
                .tasks
                .iter()
                .any(|t| t.watching && t.place == self.tasks[i].place)
        {
            return;
        }
        let t = &mut self.tasks[i];
        match action {
            Control::Pause if t.watching => t.stop(&mut self.out, TaskState::Paused),
            Control::Resume if t.record.state == TaskState::Paused => {
                let Some(budget) = t.paused_for.take() else {
                    return;
                };
                if budget.is_zero() || t.remaining == 0 {
                    return t.stop(&mut self.out, TaskState::Failed);
                }
                t.until = Instant::now() + budget;
                t.record.state = TaskState::Thinking;
                t.watch(&mut self.out, 2)
            }
            Control::Stop if t.watching || t.record.state == TaskState::Paused => {
                t.observe("Stopped by the user.");
                t.stop(&mut self.out, TaskState::Stopped)
            }
            _ => {}
        }
    }

    pub fn event(&mut self, event: ToHelper, pointer: &dyn Pointer) {
        use ToHelper::*;
        match event {
            // The socket host pairs control replies with their original frames.
            Frame { .. } | Kept { .. } | Turn { .. } | Controls { .. } => {}
            Watching {
                task,
                place,
                result,
            } => {
                let Some(t) = self.tasks.iter_mut().find(|t| t.id() == task && t.watching) else {
                    return;
                };
                let assigned =
                    unassigned(&t.place) && matches!(&place,Place::Hidden{run} if valid(run,128));
                if result == voice_protocol::live::Outcome::Done
                    && (assigned || (place == t.place && !unassigned(&place)))
                {
                    t.place = place
                } else if result == voice_protocol::live::Outcome::NotAllowed
                    && t.needs_input
                    && !matches!(t.place, Place::Hidden { .. })
                    && t.last_frame.is_none()
                {
                    t.place = Place::Hidden { run: String::new() };
                    t.watch(&mut self.out, 2);
                } else if result == voice_protocol::live::Outcome::Paused {
                    t.stop(&mut self.out, TaskState::Paused);
                } else {
                    let declined = result == voice_protocol::live::Outcome::Declined;
                    t.fail(
                        &mut self.out,
                        if declined {
                            "I may not look at this app or site."
                        } else {
                            "I couldn't open this screen."
                        },
                    );
                    if declined && !t.watching {
                        t.record.state = TaskState::Stopped;
                    }
                }
            }
            Stop {} => self.stop(),
            Forget {} => self.clear(),
            Control { task, action } => {
                self.end_preview();
                // The user decided about it, so it does not go on by itself.
                self.held.retain(|id| *id != task);
                self.control(task, action)
            }
            Takeover {} => {
                self.end_preview();
                let tasks = &self.tasks;
                self.held.retain(|id| {
                    tasks
                        .iter()
                        .any(|t| t.id() == *id && matches!(t.place, Place::Hidden { .. }))
                });
                for t in &mut self.tasks {
                    if t.watching && !matches!(t.place, Place::Hidden { .. }) {
                        t.stop(&mut self.out, TaskState::Paused)
                    }
                }
            }
            Ink { frame, strokes } => {
                if let Some(t) = self
                    .tasks
                    .iter_mut()
                    .find(|t| t.picture.as_ref().is_some_and(|p| p.frame == frame))
                {
                    if strokes.len() <= MAX_SHAPES
                        && strokes.iter().all(|points| {
                            Shape::Line {
                                points: points.clone(),
                            }
                            .valid()
                        })
                    {
                        t.ink = strokes;
                        if let Some(Pending::Infer(id)) = t.pending {
                            self.out.cancel(id);
                            t.consider(&mut self.out, None)
                        }
                    }
                }
            }
            Outcome { id, result } => {
                if let Some(t) = self.tasks.iter_mut().find(|t| {
                    t.pending.as_ref().and_then(Pending::id) == Some(id)
                        && !matches!(t.pending, Some(Pending::Infer(_)))
                }) {
                    t.outcome(&mut self.out, result, pointer)
                }
            }
        }
    }
    /// Only the rule evaluator can report progress. The rules themselves
    /// confer no authority to inject input. Core checks each proposed step.
    pub fn fast_unavailable(&mut self, task: TaskId, frame: u64) {
        if let Some(t) = self.tasks.iter_mut().find(|t| {
            t.id() == task
                && matches!(t.pending, Some(Pending::Fast))
                && t.picture.as_ref().is_some_and(|p| p.frame == frame)
        }) {
            t.fail(&mut self.out, "I can't follow a fast picture right now.")
        }
    }
    /// Hand control back to the planner for revised rules. Both the original
    /// task and frame must still match the running evaluator.
    pub fn request_sheets(&mut self, task: TaskId, frame: u64, used: u16, reason: &str) {
        let reason = short(reason, 500);
        self.fast_finished(
            task,
            frame,
            used,
            &format!(
                "The fast helper needs new rules for the current goal. What changed: {reason}"
            ),
        )
    }

    pub fn fast_finished(&mut self, task: TaskId, frame: u64, used: u16, report: &str) {
        self.expire();
        let Some(t) = self.tasks.iter_mut().find(|t| {
            t.id() == task
                && matches!(t.pending, Some(Pending::Fast))
                && t.picture.as_ref().is_some_and(|p| p.frame == frame)
        }) else {
            return;
        };
        t.remaining = t.remaining.saturating_sub(used);
        if valid(report, 600) {
            t.record_observation(Origin::Fast, report)
        }
        t.pending = None;
        self.out.queue.push(Effect::StopFast(task));
        if let Some(p) = t.newer.take() {
            t.receive(&mut self.out, p)
        } else {
            // Core sends pictures only on change.
            t.consider(&mut self.out, None)
        }
    }

    /// The words paused these and were about something else.
    fn go_on(&mut self) {
        // Something else was said since the offer to point.
        self.out.offer = None;
        for id in std::mem::take(&mut self.held) {
            self.control(id, Control::Resume)
        }
    }

    fn cancel_routing(&mut self) {
        for (speech, _) in self.finals.drain(..) {
            self.out.cancel(speech.job);
        }
        self.end_preview();
    }

    pub fn stop(&mut self) {
        self.cancel_routing();
        for t in &mut self.tasks {
            if t.watching || t.record.state == TaskState::Paused {
                t.observe("Stopped.");
                t.stop(&mut self.out, TaskState::Stopped)
            }
        }
    }
    pub fn clear(&mut self) {
        self.stop();
        self.out.offer = None;
        self.tasks.clear();
        self.seen_output = None;
        self.previous_output = None;
        self.heard.clear();
        self.read = 0;
    }
}

#[cfg(test)]
mod sorted;
#[cfg(test)]
mod tests;
