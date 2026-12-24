//! The one conversation with Voice. It goes on after the key is up, after a
//! logout and after an update, because it is in a file. A thread does all work
//! on that file and ends after it, so drawing never waits for the disk.
use std::{
    collections::VecDeque,
    io,
    sync::{Arc, Mutex, MutexGuard},
};
use voice_protocol::{
    memory::{clock, By, Kept, Last, Memory, State, Store, Taken, MAX_FACTS, MAX_FACT_BYTES},
    recall::{self, Recall, Secret, When},
    Body,
};

const DAY: i64 = 24 * 60 * 60;
/// How many lines an answer about the memory has.
const LINES: usize = 8;

/// The part of config.json that is about the memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Settings {
    pub on: bool,
    pub days: u16,
}

impl Settings {
    /// A wrong number of days must not delete anything early, so it counts as
    /// the longest time.
    pub fn read(doc: &serde_json::Value) -> Self {
        let before_labs = !doc["labs"].is_object();
        let doc = &doc["voiceMemory"];
        Self {
            // Off for everybody who finds Voice in Labs, on for those who had it
            // before. workspace-settings/lib/labs.js (remembers) has the same rule.
            on: doc["enabled"].as_bool().unwrap_or(before_labs),
            days: match &doc["days"] {
                serde_json::Value::Null => 30,
                days => days
                    .as_u64()
                    .filter(|d| (1..=365).contains(d))
                    .map_or(365, |d| d as u16),
            },
        }
    }
}

#[derive(Clone)]
enum Change {
    Add {
        request: String,
        answer: String,
        by: Option<By>,
        /// When the user said it, in milliseconds.
        said: u64,
    },
    /// A request that must not be saved.
    Skip,
    Spoken {
        recall: Recall,
        reader: By,
        /// Seconds east of UTC. Only the main thread reads the local time.
        offset: i64,
        /// Leave a mark in the file that this was the last request.
        mark: bool,
    },
    /// The user said yes.
    Wipe,
    Undo(Taken),
}

/// What the user can take back as long as the card shows it.
pub(super) struct Undo {
    /// What was only here, because the memory is off.
    here: Option<Taken>,
    disk: Option<Taken>,
}

pub(super) enum Next {
    Nothing,
    /// Ask before deleting all this. None if nobody can count it.
    Wipe(Option<(usize, usize)>),
    /// The user wanted something gone. None if it was not here.
    Forgot(Option<Undo>),
}

/// What the memory answers.
pub(super) struct Reply {
    pub text: String,
    pub next: Next,
}

impl<T: Into<String>> From<T> for Reply {
    fn from(text: T) -> Self {
        Self {
            text: text.into(),
            next: Next::Nothing,
        }
    }
}

/// The number of days is None as long as nobody could read the settings. Then
/// nothing gets deleted because of its age.
type Days = Option<u16>;

enum Job {
    Load(Days),
    Prune(u16),
    Change(Change, u64, Days, Option<Answer>),
    /// How much is there? The number is of requests that are only here.
    Count(usize, Answer),
}

/// Takes the answer to a spoken request back to the main thread.
pub(super) type Answer = Box<dyn FnOnce(Reply) + Send>;

#[derive(Default)]
struct Shared {
    /// What the file said last, with the changes that are still on their way.
    /// Empty while nobody talks to Voice.
    memory: Memory,
    open: bool,
    /// The memory is off, so nothing from the file comes in here.
    off: bool,
    /// The file does not know the last request. It was said while the memory
    /// was off, or the disk did not take it.
    behind: bool,
    jobs: VecDeque<Job>,
    busy: bool,
}

pub(super) struct Conversation {
    shared: Arc<Mutex<Shared>>,
    store: Option<Store>,
    settings: Settings,
    /// False until config.json was read once.
    readable: bool,
    /// The last request if it must not be saved, for a question right after
    /// it, and when the user said it.
    unsaved: Option<(String, String, By, u64)>,
}

fn now() -> u64 {
    clock() / 1000
}

impl Conversation {
    pub fn new(settings: Option<Settings>) -> Self {
        // A test must never find the memory of the person who runs it.
        let store = if cfg!(test) { None } else { Store::home() };
        Self::at(store, settings)
    }

    /// Without settings, because nobody could read them, nothing is deleted.
    pub fn at(store: Option<Store>, settings: Option<Settings>) -> Self {
        let mut new = Self {
            shared: Arc::default(),
            store,
            settings: Settings { on: true, days: 30 },
            readable: false,
            unsaved: None,
        };
        new.configure(settings);
        new
    }

    pub fn configure(&mut self, settings: Option<Settings>) {
        let Some(settings) = settings else {
            return;
        };
        let first = !std::mem::replace(&mut self.readable, true);
        let old = std::mem::replace(&mut self.settings, settings);
        self.shared().off = !settings.on;
        if first || settings.days < old.days {
            self.start(Job::Prune(settings.days));
        }
        if settings != old {
            self.close();
        }
    }

    fn days(&self) -> Days {
        self.readable.then_some(self.settings.days)
    }

    /// Whether the disk still works on something.
    pub fn busy(&self) -> bool {
        self.shared().busy
    }

    /// What the user agrees to together with the microphone.
    pub fn notice(&self) -> String {
        if !self.settings.on {
            return String::new();
        }
        let days = match self.settings.days {
            1 => "1 day".into(),
            days => format!("{days} days"),
        };
        format!(
            "\n\nVoice keeps your requests on this computer for {days}. You can change that in Settings > Voice memory."
        )
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Somebody begins to talk. The file is there long before the words are.
    pub fn open(&mut self) {
        self.shared().open = true;
        if self.settings.on {
            self.start(Job::Load(self.days()));
        }
    }

    /// Nobody talks any more. Keep nothing in memory.
    pub fn close(&mut self) {
        self.unsaved = None;
        let mut shared = self.shared();
        shared.open = false;
        shared.memory = Memory::default();
    }

    /// Change the copy in memory, and the file if it is on.
    fn change(&mut self, change: Change) {
        let now = now();
        let mut shared = self.shared();
        // Nobody talks, so nothing may stay here.
        if shared.open {
            apply(&change, &mut shared.memory, now);
        }
        shared.behind = !self.settings.on;
        if self.settings.on {
            self.queue(shared, Job::Change(change, now, self.days(), None));
        }
    }

    /// A finished request, what came of it, and when the user said it.
    pub fn add(&mut self, request: &str, answer: &str, by: Option<By>, said: u64) {
        // `recall` takes care of these.
        if request.trim().is_empty() || recall::recall(request).is_some() {
            return;
        }
        self.unsaved = None;
        let secret = recall::secret(request);
        let given = Some(Secret::Given);
        if secret.is_some() || recall::secret(answer) == given {
            if secret != given {
                self.unsaved = by.map(|by| (request.into(), answer.into(), by, said));
            }
            return self.change(Change::Skip);
        }
        self.change(Change::Add {
            request: request.into(),
            answer: answer.into(),
            by,
            said,
        });
    }

    /// The user said yes, so everything goes.
    pub fn wipe(&mut self, answer: Answer) {
        self.unsaved = None;
        let mut shared = self.shared();
        shared.memory.clear(clock());
        self.finish(shared, Change::Wipe, answer);
    }

    /// Bring back what the user just deleted.
    pub fn undo(&mut self, undo: Undo, answer: Answer) {
        let mut shared = self.shared();
        let here = undo.here.map(|taken| match shared.open {
            true => apply(&Change::Undo(taken), &mut shared.memory, now()),
            // Nobody talks, so nothing may stay here.
            false => OVER.into(),
        });
        let Some(taken) = undo.disk else {
            drop(shared);
            return answer(here.unwrap_or_default().into());
        };
        let answer = match here {
            Some(here) => Box::new(move |file: Reply| answer(both(here, file.text).into())),
            None => answer,
        };
        let change = Change::Undo(taken);
        // With the memory off, nothing from the file comes in here.
        if shared.open && self.settings.on {
            apply(&change, &mut shared.memory, now());
        }
        self.finish(shared, change, answer);
    }

    /// Change the file, and answer after that.
    fn finish(&self, shared: MutexGuard<'_, Shared>, change: Change, answer: Answer) {
        if self.store.is_none() {
            drop(shared);
            return answer(NO_PLACE.into());
        }
        let job = Job::Change(change, now(), self.days(), Some(answer));
        self.queue(shared, job);
    }

    /// Answer a request about the memory itself, as soon as the disk agrees.
    pub fn recall(&mut self, recall: Recall, reader: By, answer: Answer) {
        use Recall::*;
        self.unsaved = None;
        let last = matches!(recall, ForgetLast { .. });
        let deletes = last || matches!(recall, ForgetAll | Forget { .. });
        let behind = self.settings.on && self.shared().behind;
        let known = match &recall {
            ForgetLast { .. } if behind => Some(NOT_SAVED),
            Unclear { about, .. } => {
                self.change(Change::Skip);
                return answer(unclear(about.as_deref()).into());
            }
            Remind => Some("I can't remind you yet. I can only remember facts."),
            _ if !self.settings.on && !deletes => {
                Some("The memory is off. Turn it on in Settings > Voice memory.")
            }
            Remember(text) if text.is_empty() => {
                Some("Say \"remember that\" and then what I should remember.")
            }
            Remember(text) if recall::secret(text).is_some() => {
                Some("That sounds like a password, a code or a card number, so I saved nothing.")
            }
            Remember(text) if text.len() > MAX_FACT_BYTES => {
                Some("That is too long to remember. Please say it shorter.")
            }
            _ if self.store.is_none() => Some(NO_PLACE),
            _ => None,
        };
        if let Some(known) = known {
            if deletes {
                return answer(forgot(known, None, None));
            }
            self.change(Change::Skip);
            return answer(known.into());
        }
        if recall == ForgetAll {
            // Nothing is deleted before the user says yes.
            let here = self.shared().memory.requests.len();
            let here = if self.settings.on { 0 } else { here };
            self.change(Change::Skip);
            return self.start(Job::Count(here, answer));
        }
        let now = now();
        let change = Change::Spoken {
            recall,
            reader,
            offset: crate::nightlight::local_offset(now as i64),
            mark: self.settings.on,
        };
        let mut answer = answer;
        let mut shared = self.shared();
        if !last {
            shared.memory.skip(now);
            shared.behind = !self.settings.on;
        }
        if deletes {
            // Gone at once from what the next request could use.
            let before = shared.memory.clone();
            let text = apply(&change, &mut shared.memory, now);
            if !self.settings.on {
                let taken = before.taken(&shared.memory, last, clock());
                if last {
                    drop(shared);
                    return answer(forgot(text, taken, None));
                }
                if let Some(taken) = taken {
                    let own = answer;
                    answer = Box::new(move |file| own(with_here(text, taken, file)));
                }
            }
        }
        let job = Job::Change(change, now, self.days(), Some(answer));
        self.queue(shared, job);
    }

    /// What may go to this model with this request.
    pub fn context(&self, request: &str, reader: By) -> Vec<Body> {
        let mut context = self.shared().memory.context(request, now(), reader);
        if let Some((request, answer, by, _)) = self.unsaved() {
            if *by == reader {
                let room = voice_protocol::MAX_EARLIER - 1;
                let old = context.earlier.len().saturating_sub(room);
                context.earlier.drain(..old);
                context.earlier.push((request.clone(), answer.clone()));
            }
        }
        let facts = context.facts.into_iter().map(|text| Body::Fact { text });
        let earlier = context
            .earlier
            .into_iter()
            .map(|(request, answer)| Body::Earlier { request, answer });
        facts.chain(earlier).collect()
    }

    /// Settings can delete everything after it, and that counts here too.
    fn unsaved(&self) -> Option<&(String, String, By, u64)> {
        let unsaved = self.unsaved.as_ref()?;
        let gone = self.shared().memory.cleared_since(unsaved.3, clock());
        (!gone).then_some(unsaved)
    }

    /// Whether "the other one" can mean an answer from a moment ago.
    pub fn goes_on(&self, reader: By) -> bool {
        let unsaved = self.unsaved().is_some_and(|(_, _, by, _)| *by == reader);
        unsaved || self.shared().memory.goes_on(now(), reader)
    }

    /// Whether the last answer was a question, so that a single word answers it.
    pub fn asks(&self) -> bool {
        let question = |answer: &str| answer.trim_end().ends_with('?');
        match self.unsaved() {
            Some((_, answer, ..)) => question(answer),
            None => self
                .shared()
                .memory
                .last_answer(now())
                .is_some_and(question),
        }
    }

    #[cfg(test)]
    pub fn holds(&self, answer: &str) -> bool {
        let shared = self.shared();
        shared.memory.requests.iter().any(|r| r.answer == answer)
    }

    /// What "do that again" means.
    pub fn last_request(&self) -> Last {
        let shared = self.shared();
        if shared.behind && self.settings.on {
            return Last::NotSaved;
        }
        shared.memory.last_request(now())
    }

    fn start(&self, job: Job) {
        self.queue(self.shared(), job);
    }

    /// The same while the caller still holds what it changed. In between, an
    /// older job could bring back what the user just deleted.
    fn queue(&self, mut shared: MutexGuard<'_, Shared>, job: Job) {
        let Some(store) = self.store.clone() else {
            return;
        };
        shared.jobs.push_back(job);
        if shared.busy {
            return;
        }
        let state = self.shared.clone();
        let work = move || work(&store, &state);
        shared.busy = std::thread::Builder::new()
            .name("voice-memory".into())
            .spawn(work)
            .is_ok();
    }
}

/// The session ends. The last request should still get to the disk, but a disk
/// that hangs must not keep the user from logging out.
impl Drop for Conversation {
    fn drop(&mut self) {
        for _ in 0..50 {
            if !self.busy() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
}

/// Do every job in its order, then end.
fn work(store: &Store, shared: &Mutex<Shared>) {
    let lock = || shared.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let job = {
            let mut shared = lock();
            let Some(job) = shared.jobs.pop_front() else {
                shared.busy = false;
                return;
            };
            job
        };
        let last = is_last_request(&job);
        let (memory, answer) = run(store, job);
        if let Err(error) = &memory {
            // The words must not get into the log.
            tracing::warn!(kind = ?error.kind(), "could not use the Voice memory");
        }
        let mut shared = lock();
        // A later request says by itself whether it got to the disk.
        if last && memory.is_err() && !shared.jobs.iter().any(is_last_request) {
            shared.behind = true;
        }
        if let Ok(Some(memory)) = memory {
            // Later jobs know more than this one.
            let changes = |job: &Job| matches!(job, Job::Change(..));
            if shared.open && !shared.off && !shared.jobs.iter().any(changes) {
                shared.memory = memory;
            }
        }
        drop(shared);
        if let Some((answer, text)) = answer {
            answer(text);
        }
    }
}

/// Whether the file knows the last request once this is done.
fn is_last_request(job: &Job) -> bool {
    match job {
        Job::Change(Change::Add { .. } | Change::Skip, ..) => true,
        Job::Change(Change::Spoken { recall, mark, .. }, ..) => {
            *mark && !matches!(recall, Recall::ForgetLast { .. })
        }
        _ => false,
    }
}

type Done = (io::Result<Option<Memory>>, Option<(Answer, Reply)>);

fn forgot(text: impl Into<String>, here: Option<Taken>, disk: Option<Taken>) -> Reply {
    let undo = (here.is_some() || disk.is_some()).then_some(Undo { here, disk });
    Reply {
        text: text.into(),
        next: Next::Forgot(undo),
    }
}

/// Whether what was only here and what was in the file came back.
fn both(here: String, file: String) -> String {
    let part = "Only a part of it is back.";
    // After a damaged file, a sentence about it follows.
    match (here == BACK, file.strip_prefix(BACK)) {
        (true, Some(_)) => file,
        (true, None) => format!("{part}\u{2029}{file}"),
        (false, Some(more)) => format!("{part}\u{2029}{here}{more}"),
        (false, None) if here == file => file,
        (false, None) => format!("{here}\u{2029}{file}"),
    }
}

/// Add what was only here to the answer about the file.
fn with_here(text: String, taken: Taken, file: Reply) -> Reply {
    let disk = match file.next {
        Next::Forgot(Some(undo)) => undo.disk,
        _ => None,
    };
    let text = if file.text == NOTHING_ABOUT {
        text
    } else {
        format!("{text}\u{2029}{}", file.text)
    };
    forgot(text, Some(taken), disk)
}

fn run(store: &Store, job: Job) -> Done {
    match job {
        Job::Load(days) => {
            let pruned = days.map_or(Ok(()), |days| store.prune(now(), days));
            (pruned.and_then(|()| store.load()).map(Some), None)
        }
        Job::Prune(days) => (store.prune(now(), days).map(|()| None), None),
        Job::Count(here, answer) => {
            let count = store.count();
            let reply = match &count {
                Ok(count) => Reply {
                    text: String::new(),
                    next: Next::Wipe(count.map(|(facts, requests)| (facts, requests + here))),
                },
                Err(_) => BROKEN.into(),
            };
            (count.map(|_| None), Some((answer, reply)))
        }
        Job::Change(change, now, days, answer) => {
            let mut taken = None;
            // Whether it wants something gone, and whether that is the last thing.
            let forgets = match &change {
                Change::Spoken { recall, .. } => match recall {
                    Recall::Forget { .. } => Some(false),
                    Recall::ForgetLast { .. } => Some(true),
                    _ => None,
                },
                _ => None,
            };
            let result = if matches!(change, Change::Wipe) {
                store
                    .clear()
                    .map(|memory| (memory, "I forgot everything.".into(), State::Fine))
            } else {
                store.change(|m| {
                    // A login can be longer than the time the user chose.
                    if let Some(days) = days {
                        m.prune(now, days);
                    }
                    let before = forgets.map(|last| (m.clone(), last));
                    let text = apply(&change, m, now);
                    taken = before.and_then(|(before, last)| before.taken(m, last, clock()));
                    text
                })
            };
            let text = match &result {
                Ok((_, text, State::Fine)) => text.clone(),
                Ok((_, text, State::Damaged)) => {
                    format!("{text}\u{2029}The memory file was damaged, so I started a new one.")
                }
                Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                    "A newer version of Workspace wrote the memory, so I did not change it.".into()
                }
                Err(_) => BROKEN.into(),
            };
            let reply = match forgets {
                Some(_) => forgot(text, None, taken.filter(|_| result.is_ok())),
                None => text.into(),
            };
            (
                result.map(|(memory, ..)| Some(memory)),
                answer.map(|answer| (answer, reply)),
            )
        }
    }
}

/// Change the memory and say what happened.
fn apply(change: &Change, memory: &mut Memory, now: u64) -> String {
    let (recall, reader, offset, mark) = match change {
        Change::Add {
            request,
            answer,
            by,
            said,
        } => {
            // The user deleted everything while this was on its way.
            if !memory.cleared_since(*said, clock()) {
                memory.add(now, request, answer, *by);
            }
            return String::new();
        }
        Change::Skip => {
            memory.skip(now);
            return String::new();
        }
        Change::Wipe => {
            memory.clear(clock());
            return String::new();
        }
        Change::Undo(taken) => {
            return if memory.give_back(taken, clock()) {
                BACK
            } else {
                "I could not bring it back. The memory has changed since then, or it is full."
            }
            .into();
        }
        Change::Spoken {
            recall,
            reader,
            offset,
            mark,
        } => (recall, *reader, *offset, *mark),
    };
    // "Do that again" must not find an older request behind this one. What
    // the user wants to keep comes after it, so "forget that" finds it.
    if mark && !matches!(recall, Recall::ForgetLast { .. }) {
        memory.skip(now);
    }
    match recall {
        Recall::Remember(text) => match memory.remember(now, text, reader) {
            Kept::New => format!("I will remember: {text}."),
            Kept::Known => "I know that already.".into(),
            Kept::Instead(old) => {
                format!("I will remember: {text}.\u{2029}I forgot this: {old}.")
            }
            Kept::Full => format!(
                "I can't remember more than {MAX_FACTS} things. Delete some in Settings > Voice memory."
            ),
        },
        Recall::Remind | Recall::Unclear { .. } | Recall::ForgetAll => String::new(),
        Recall::Facts => facts(memory, reader),
        Recall::Asked(when, about) => asked(memory, *when, about.as_deref(), now, offset),
        Recall::Left => left(memory),
        Recall::ForgetLast { any_age } => match memory.forget_last(now, *any_age) {
            Last::Nothing => "There is nothing to forget.".into(),
            Last::NotSaved => NOT_SAVED.into(),
            Last::Old(text) => format!(
                "I deleted nothing. The last thing I saved was \"{}\". Say \"forget my last request\" to delete it.",
                quoted(&text)
            ),
            Last::Recent(text) => {
                memory.skip(now);
                format!("I forgot this: {text}")
            }
        },
        Recall::Forget { about, answers } => {
            let gone = memory.forget(about, *answers);
            match gone.as_slice() {
                [] => NOTHING_ABOUT.into(),
                [one] => format!("I forgot this: {one}"),
                many => {
                    let mut text = format!("I forgot {} things about {about}:", many.len());
                    for one in many.iter().take(LINES) {
                        text += &format!("\u{2029}\u{2022} {}", short(one));
                    }
                    if let Some(more @ 1..) = many.len().checked_sub(LINES) {
                        text += &format!("\u{2029}And {more} more.");
                    }
                    text
                }
            }
        }
    }
}

const NO_PLACE: &str = "I have no place to keep a memory here.";
const NOTHING_ABOUT: &str = "I found nothing about that, so I deleted nothing.";
const BROKEN: &str = "I could not use the memory file, so nothing in it changed.";
const BACK: &str = "It is back.";
const OVER: &str =
    "I could not bring back what was not in the memory file. That conversation is over.";
pub(super) const EMPTY: &str = "The memory is empty.";
/// The end of an answer by a model that could be about the memory.
pub(super) const NOTHING: &str = "\u{2029}Nothing was deleted, and no new fact was saved. You can delete things in Settings > Voice memory.";

const NOT_SAVED: &str = "I did not save your last request, so there is nothing to forget.";

/// The words that would delete something.
pub(super) fn unclear(about: Option<&str>) -> String {
    match about {
        Some(about) => format!(
            "I deleted nothing. Say \"forget what I said about {about}\" if you want that gone."
        ),
        None => "I deleted nothing. Say \"forget that\" for your last request, \"forget everything\", or \"forget what I said about\" and the words.".into(),
    }
}

fn count(n: usize, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// An answer to "did you forget that?" that comes from the file.
fn left(memory: &Memory) -> String {
    match (memory.facts.len(), memory.requests.len()) {
        (0, 0) => EMPTY.into(),
        (facts, requests) => format!(
            "I still have {} and {}. You can see and delete them in Settings > Voice memory.",
            count(facts, "fact"),
            count(requests, "request")
        ),
    }
}

/// The question before everything goes. It has to fit on one line.
pub(super) fn question(what: Option<(usize, usize)>) -> String {
    let fact = |n| count(n, "fact");
    let request = |n| count(n, "request");
    match what {
        None => "Forget everything?".into(),
        Some((0, 0)) => "Forget all tasks?".into(),
        Some((facts, 0)) => format!("Forget {}?", fact(facts)),
        Some((0, requests)) => format!("Forget {}?", request(requests)),
        Some((facts, requests)) => format!("Forget {} and {}?", fact(facts), request(requests)),
    }
}

/// The rows below it. One line has no room for the tasks as well.
pub(super) fn answers(tasks: bool) -> [&'static str; 2] {
    let yes = if tasks {
        "Yes, and forget all tasks too"
    } else {
        "Yes, forget everything"
    };
    [yes, "No, keep everything"]
}

fn facts(memory: &Memory, reader: By) -> String {
    if memory.facts.is_empty() {
        return "You have not asked me to remember anything. Say \"remember that\" and then the fact."
            .into();
    }
    let mut text = String::from("You asked me to remember:");
    for fact in memory.facts.iter().rev().take(LINES) {
        text += &format!("\u{2029}\u{2022} {}", fact.text);
        if !fact.by.may_go_to(reader) {
            let name = if reader == By::Claude {
                "Claude"
            } else {
                "ChatGPT"
            };
            text += &format!(" ({name} does not get this)");
        }
    }
    if let Some(more @ 1..) = memory.facts.len().checked_sub(LINES) {
        text += &format!("\u{2029}And {more} more in Settings > Voice memory.");
    }
    text
}

fn asked(memory: &Memory, when: When, about: Option<&str>, now: u64, offset: i64) -> String {
    let today = (now as i64 + offset).div_euclid(DAY) * DAY - offset;
    // At one in the morning, "today" is still the day before.
    let night = (now as i64 + offset).rem_euclid(DAY) < 5 * 60 * 60;
    let day = today - if night { DAY } else { 0 };
    let (from, until, name) = match when {
        When::Last | When::Any => (0, i64::MAX, ""),
        When::Today => (day, i64::MAX, " today"),
        When::Morning => (day, day + DAY / 2, " this morning"),
        When::Yesterday => (day - DAY, day, " yesterday"),
    };
    let found = memory.asked(from.max(0) as u64, until as u64, about);
    let count = if when == When::Last { 1 } else { LINES };
    let shown = &found[found.len().saturating_sub(count)..];
    let time = |when: u64| {
        let local = when as i64 + offset;
        let (hour, minute) = (local.rem_euclid(DAY) / 3600, local.rem_euclid(3600) / 60);
        let clock = format!("{hour}:{minute:02}");
        match (today - when as i64 + DAY - 1).div_euclid(DAY) {
            ..=0 => clock,
            1 => format!("Yesterday, {clock}"),
            days => format!("{days} days ago, {clock}"),
        }
    };
    match shown {
        [] => format!("I have no saved request like that{name}."),
        [one] => {
            let mut text = format!("{}: {}", time(one.when), one.request);
            if !one.answer.trim().is_empty() {
                text += &format!("\u{2029}The answer was: {}", short(&one.answer));
            }
            text
        }
        many => {
            let mut text = format!("You asked{name}:");
            for r in many {
                text += &format!("\u{2029}{}: {}", time(r.when), short(&r.request));
            }
            if found.len() > many.len() {
                text += "\u{2029}Settings > Voice memory shows all of them.";
            }
            text
        }
    }
}

/// For the middle of a sentence.
pub(super) fn quoted(text: &str) -> String {
    short(text.trim_end_matches('.'))
}

fn short(text: &str) -> String {
    const LIMIT: usize = 240;
    if text.chars().count() <= LIMIT {
        return text.into();
    }
    text.chars().take(LIMIT).chain(['…']).collect()
}

#[cfg(test)]
#[path = "conversation_tests.rs"]
mod tests;
