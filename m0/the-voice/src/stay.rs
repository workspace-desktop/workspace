//! A conversation keeps one microphone stream open across several requests.
//! The speech worker finds the sentences, asks `voice_protocol::address`
//! whether each one is meant for Workspace, and forgets all others. Only
//! requests leave this module.
use crate::{
    audio::{now_ns, Buffer, Gate, FRAME, PERIOD_NS},
    live::host::only_stops,
    speech::{Alternative, Speech},
};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tokio::sync::{mpsc, watch};
use voice_protocol::{
    address::{self, Early, Expect, Verdict},
    Attending, Attention, ErrorCode, MAX_ATTENTION,
};
use zeroize::Zeroizing;

const SECOND: u64 = 1_000_000_000;
const RATE: usize = 16_000;
const FRAME_NS: u64 = FRAME as u64 * PERIOD_NS;
/// Audio before the first voiced frame, for quiet consonants.
const BEFORE: usize = 9;
/// This much silence ends a sentence.
const PAUSE: usize = RATE * 7 / 10;
/// "Search for ..." gets more time.
const THINKING: usize = RATE * 17 / 10;
/// "Open ..." waits this much longer for the name of the app.
const CARRY: u64 = SECOND;
/// After room talk, a shorter pause is enough to look for the name again.
const BREATH: usize = RATE * 4 / 10;
/// Check for the name after this much voice, and again until `GIVE_UP`.
const FIRST_LOOK: usize = RATE * 9 / 10;
const NEXT_LOOK: usize = RATE * 4 / 10;
/// "Stop" has to work at once while Workspace is doing something.
const STOP_LOOK: usize = RATE / 4;
const STOP_PAUSE: usize = RATE / 4;
const GIVE_UP: usize = RATE * 24 / 10;
/// A short reply after an answer is never longer.
const REPLY: usize = RATE * 4;
const LONGEST: u64 = 28 * SECOND;
/// Time to go on after saying only the name.
const AFTER_NAME: u64 = 8 * SECOND;
/// The key press and the first sound can arrive in either order.
const SLACK: u64 = SECOND * 3 / 10;
/// The label shows words after this much voice. Reading them back and deciding
/// about them are two things: this changes no decision.
const FIRST_WORDS: usize = RATE * 4 / 10;
/// Room talk that goes on and on is no request. Stop reading it after this.
const SHOWN: u64 = 12 * SECOND;
/// The loudness of the last sound may still fade this long.
const FADES: usize = RATE / 4;
/// Without the name, words count only if the speech model is this sure of them.
/// Clear speech gets 0.75 to 0.95. Music, a foreign language or three people at
/// once mostly get 0.35 to 0.6.
const SURE: f32 = 0.65;
/// More missing audio than this makes a sentence unreliable.
const GAP: u64 = SECOND / 5;
/// A microphone that only sends zeros is muted.
const MUTED: u64 = 8 * SECOND;

/// When speech without the name may count, on CLOCK_MONOTONIC.
#[derive(Clone, Copy, Default)]
struct Window {
    open: (u64, u64),
    follow: (u64, u64),
    choices: u8,
    context: bool,
    talk: bool,
    /// A held key keeps the window open for more than one sentence.
    held: bool,
    change: u64,
}

impl Window {
    fn expect(&self, start: u64) -> Expect {
        let inside = |(from, until): (u64, u64)| until > 0 && (from..=until).contains(&start);
        if inside((self.open.0.saturating_sub(SLACK), self.open.1)) {
            Expect::Open
        } else if inside(self.follow) {
            Expect::Follow {
                choices: self.choices,
                context: self.context,
                talk: self.talk,
            }
        } else {
            Expect::Named
        }
    }
}

#[derive(Clone, Default, PartialEq)]
pub(crate) struct Heard {
    pub state: Attending,
    /// Words of a request, or with another state words that are none.
    pub text: Zeroizing<String>,
    /// Somebody speaks right now.
    pub voice: bool,
}

pub(crate) struct Sentence {
    pub text: String,
    /// When it began, if it was clearly said to Workspace.
    pub asked_ns: Option<u64>,
    /// It counts only because every sentence does.
    pub anyone: bool,
    pub alternatives: Vec<Alternative>,
}

/// What the control loop and the speech worker share.
#[derive(Default)]
pub(crate) struct Shared {
    window: Mutex<Window>,
    /// A request is on its way to an answer.
    pub answering: AtomicBool,
    /// The user wants every sentence answered, not only those with the name.
    pub everything: AtomicBool,
    /// A screen task runs. The planner keeps this up to date.
    running: Arc<AtomicBool>,
}

impl Shared {
    pub fn new(running: Arc<AtomicBool>) -> Self {
        Self {
            running,
            ..Self::default()
        }
    }

    fn busy(&self) -> bool {
        self.answering.load(Ordering::Acquire) || self.running.load(Ordering::Acquire)
    }

    fn window(&self) -> Window {
        self.window.lock().map(|w| *w).unwrap_or_default()
    }

    fn change(&self, edit: impl FnOnce(&mut Window)) {
        if let Ok(mut window) = self.window.lock() {
            edit(&mut window);
            window.change += 1;
        }
    }

    /// A new turn starts. Core says what is on the screen now.
    pub fn attention(&self, attention: Attention) {
        self.answering.store(false, Ordering::Release);
        let now = now_ns();
        let until = |seconds: u8| (now, now + u64::from(seconds) * SECOND);
        self.change(|w| {
            w.follow = (0, 0);
            match attention {
                // A key pressed between two turns still counts.
                Attention::Named {} => {}
                Attention::Open { seconds } => w.open = until(seconds),
                Attention::Follow {
                    seconds,
                    choices,
                    context,
                    talk,
                } => {
                    w.follow = until(seconds);
                    w.choices = choices;
                    w.context = context;
                    w.talk = talk;
                }
            }
        });
    }

    /// The key went down at this time, and its release was a tap.
    pub fn kept(&self, start: u64, seconds: u8) {
        self.change(|w| w.open = (start, now_ns() + u64::from(seconds) * SECOND));
    }

    pub fn attend(&self, seconds: u8) {
        let now = now_ns();
        self.change(|w| {
            // Letting go of the key must not cut off the sentence it opened.
            if !(w.open.0..=w.open.1).contains(&now) {
                w.open.0 = now;
            }
            w.open.1 = now + u64::from(seconds) * SECOND;
            w.held = seconds == MAX_ATTENTION;
        });
    }
}

enum Mode {
    Quiet {
        voiced: usize,
    },
    Speech {
        start: u64,
        addressed: bool,
        look: usize,
        probe: u64,
    },
    /// Room talk. It can't become a request any more. Until `shown` the label
    /// still shows its words.
    Ignoring {
        silent: usize,
        change: u64,
        shown: u64,
        probe: u64,
    },
}

/// A verb that says nothing without its next word.
fn needs_more(text: &str) -> bool {
    let word = text
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    matches!(
        word.as_str(),
        "open"
            | "opened"
            | "clothes"
            | "show"
            | "start"
            | "launch"
            | "close"
            | "focus"
            | "öffne"
            | "starte"
            | "zeige"
            | "zeig"
            | "schließe"
    )
}

/// The start of a request whose speaker paused after the verb.
struct Carried {
    text: Zeroizing<String>,
    start: u64,
    until: u64,
}

/// Splits the microphone stream into sentences. Runs on the speech worker.
pub(crate) struct Listener<'a> {
    engine: &'a mut dyn Speech,
    gate: &'a Gate,
    shared: &'a Shared,
    heard: &'a watch::Sender<Heard>,
    sentences: &'a mpsc::Sender<Sentence>,
    mode: Mode,
    before: VecDeque<Zeroizing<[i16; FRAME]>>,
    words: Zeroizing<String>,
    carried: Option<Carried>,
}

impl<'a> Listener<'a> {
    pub fn new(
        engine: &'a mut dyn Speech,
        gate: &'a Gate,
        shared: &'a Shared,
        heard: &'a watch::Sender<Heard>,
        sentences: &'a mpsc::Sender<Sentence>,
    ) -> Self {
        Self {
            engine,
            gate,
            shared,
            heard,
            sentences,
            mode: Mode::Quiet { voiced: 0 },
            before: VecDeque::with_capacity(BEFORE + 1),
            words: Zeroizing::default(),
            carried: None,
        }
    }

    /// Run until the conversation ends. `head` is what a held key recorded
    /// before its release turned out to be a tap.
    pub fn run(mut self, head: Vec<Buffer>) -> Result<(), ErrorCode> {
        let mut head = head.into_iter();
        let mut frame = Zeroizing::new([0i16; FRAME]);
        let mut len = 0;
        let mut sound = false;
        let mut silent_since = None;
        let mut next = 0;
        while let Some(block) = head.next().or_else(|| self.gate.take()) {
            let end = block.first + block.len as u64 * PERIOD_NS;
            // Half a sentence can mean something else, so wait for a pause.
            if next > 0 && block.first > next + GAP {
                len = 0;
                self.ignore();
            }
            next = end;
            for (i, sample) in block.pcm[..block.len].iter().enumerate() {
                sound |= *sample != 0;
                frame[len] = *sample;
                len += 1;
                if len == FRAME {
                    len = 0;
                    self.frame(&frame, block.first + i as u64 * PERIOD_NS)?;
                }
            }
            if !sound && end > *silent_since.get_or_insert(end) + MUTED {
                self.gate.silent.store(true, Ordering::Release);
                return Err(ErrorCode::NoAudioData);
            }
            self.gate.give(block);
        }
        Ok(())
    }

    fn show(&self, state: Attending, text: &str) {
        self.heard.send_if_modified(|old| {
            if old.state == state && *old.text == text {
                return false;
            }
            old.state = state;
            old.text = Zeroizing::new(text.to_owned());
            true
        });
    }

    fn voice(&self, on: bool) {
        self.heard
            .send_if_modified(|old| std::mem::replace(&mut old.voice, on) != on);
    }

    /// Words of this sentence are on the label.
    fn shows_words(&self) -> bool {
        let heard = self.heard.borrow();
        heard.state != Attending::Request && !heard.text.is_empty()
    }

    /// The label shows words that do not count.
    fn overheard(&self, words: &str) {
        // The control loop reads nothing while a request is being answered.
        if !self.shared.answering.load(Ordering::Acquire) {
            self.show(Attending::Waiting, words);
        }
    }

    /// Read what was said so far, unless the microphone needs the time.
    fn read(&mut self, at: u64) -> Option<(String, u64)> {
        let now = now_ns();
        if now.saturating_sub(at) >= SECOND / 10 || !self.gate.allow_preview() {
            return None;
        }
        let words = crate::speech::request(self.engine.partial(self.gate.preview_stop())?);
        Some((words, now_ns().saturating_sub(now)))
    }

    fn waits_for_request(&self, now: u64) -> bool {
        let w = self.shared.window();
        w.open.0 <= now && now <= w.open.1
    }

    /// `at` is the time of the last sample.
    pub fn frame(&mut self, pcm: &[i16; FRAME], at: u64) -> Result<(), ErrorCode> {
        match self.mode {
            Mode::Quiet { voiced } => {
                let voice = self.engine.detect(pcm)?;
                self.before.push_back(Zeroizing::new(*pcm));
                if self.before.len() > BEFORE {
                    self.before.pop_front();
                }
                let voiced = if voice { voiced + 1 } else { 0 };
                self.mode = Mode::Quiet { voiced };
                self.voice(voice);
                if voiced < 2 {
                    if let Some(carried) = &self.carried {
                        if at >= carried.until {
                            let expect = self.shared.window().expect(carried.start);
                            self.judge(None, carried.start, expect);
                        }
                        return Ok(());
                    }
                    let waiting = self.waits_for_request(at);
                    let shown = self.heard.borrow().state;
                    match (waiting, shown) {
                        (true, Attending::Waiting | Attending::NeedsName) => {
                            self.show(Attending::Request, "")
                        }
                        (false, Attending::Request) => self.show(Attending::Waiting, ""),
                        _ => {}
                    }
                    return Ok(());
                }
                self.engine.clear();
                for pcm in std::mem::take(&mut self.before) {
                    self.engine.feed(pcm.as_slice())?;
                }
                self.words.clear();
                let carried = self.carried.as_ref().map(|c| c.start);
                self.mode = Mode::Speech {
                    start: carried.unwrap_or_else(|| at.saturating_sub(2 * FRAME_NS)),
                    addressed: carried.is_some(),
                    look: if self.shared.busy() {
                        STOP_LOOK
                    } else {
                        FIRST_LOOK
                    },
                    probe: 0,
                };
                Ok(())
            }
            Mode::Ignoring {
                silent,
                change,
                mut shown,
                mut probe,
            } => {
                let mut reads = at < shown;
                if reads {
                    match self.engine.feed(pcm) {
                        // The model holds 30 seconds. From here on it only
                        // matters whether somebody still talks.
                        Err(ErrorCode::TranscriptionFailed) => {
                            self.engine.clear();
                            self.show(Attending::NeedsName, "");
                            (reads, shown) = (false, 0);
                        }
                        result => result?,
                    }
                }
                let silent = if reads {
                    self.engine.activity().1
                } else if self.engine.detect(pcm)? {
                    0
                } else {
                    silent + FRAME
                };
                self.voice(silent < FADES);
                // A key press asks for attention even while somebody talks.
                let asked = self.shared.window().change != change;
                if silent >= BREATH || asked {
                    self.engine.clear();
                    if self.shows_words() {
                        let state = if asked {
                            Attending::Waiting
                        } else {
                            Attending::NeedsName
                        };
                        self.show(state, "");
                    }
                    self.mode = Mode::Quiet { voiced: 0 };
                    return Ok(());
                }
                if reads && at + FRAME_NS >= shown {
                    self.engine.clear();
                    self.show(Attending::NeedsName, "");
                } else if reads && now_ns() >= probe {
                    if let Some((words, cost)) = self.read(at) {
                        // It is known that nobody waits for these words.
                        probe = now_ns() + (cost * 8).max(SECOND * 6 / 10);
                        self.overheard(&words);
                    }
                }
                self.mode = Mode::Ignoring {
                    silent,
                    change,
                    shown,
                    probe,
                };
                Ok(())
            }
            Mode::Speech { .. } => {
                self.engine.feed(pcm)?;
                self.speech(at)
            }
        }
    }

    fn speech(&mut self, at: u64) -> Result<(), ErrorCode> {
        let Mode::Speech {
            start,
            mut addressed,
            mut look,
            mut probe,
        } = self.mode
        else {
            return Ok(());
        };
        let (voiced, trailing) = self.engine.activity();
        self.voice(trailing < FADES);
        let expect = self.shared.window().expect(start);
        let open = addressed || expect == Expect::Open;
        let long = at.saturating_sub(start) >= LONGEST;
        // Every sentence is read to its end, with or without the name.
        let talk = matches!(expect, Expect::Follow { talk: true, .. });
        let all = talk || self.shared.everything.load(Ordering::Acquire);
        let busy = self.shared.busy();
        let stops = busy.then_some(only_stops as address::Stops);
        let pause = if stops.is_some_and(|s| address::interrupts(&self.words, s).is_some()) {
            STOP_PAUSE
        } else if busy && !addressed && voiced < FIRST_LOOK {
            // A single word can be "stop", whatever the first look made of it.
            BREATH
        } else if address::unfinished(&self.words) {
            THINKING
        } else {
            PAUSE
        };
        if trailing >= pause || long && (open || all) {
            return self.finish(start, expect);
        }
        if open && !addressed {
            addressed = true;
            self.show(Attending::Request, "");
        }
        if !addressed
            && !all
            && (long
                || voiced
                    > if matches!(expect, Expect::Follow { .. }) {
                        REPLY
                    } else {
                        GIVE_UP + NEXT_LOOK
                    })
        {
            self.overhear(at, probe);
            return Ok(());
        }
        // Never queue probes. Skip them while the worker catches up.
        let now = now_ns();
        let looks = !addressed && voiced >= look && look <= GIVE_UP;
        let due = looks || now >= probe && (addressed || voiced >= FIRST_WORDS);
        if due && trailing < BREATH {
            if let Some((words, cost)) = self.read(at) {
                probe = now + (cost * 2).max(SECOND / 5);
                if !addressed {
                    probe = now + (cost * 4).max(SECOND * 3 / 10);
                    // The answer stays until it is clear that somebody asks.
                    addressed = talk && address::clear(&words);
                    if !addressed {
                        self.overheard(&words);
                    }
                }
                if addressed {
                    let words = match address::early(&words, busy) {
                        Early::Yes(request) => request,
                        _ => words,
                    };
                    self.show(Attending::Request, &words);
                    self.words = Zeroizing::new(words);
                } else if looks {
                    look = voiced + NEXT_LOOK;
                    match address::early(&words, busy) {
                        Early::Yes(request) => {
                            addressed = true;
                            self.show(Attending::Request, &request);
                            self.words = Zeroizing::new(request);
                        }
                        // So little sound only proves a stop, not its absence.
                        Early::No if !all && expect == Expect::Named && voiced >= FIRST_LOOK => {
                            self.overhear(at, probe);
                            return Ok(());
                        }
                        // Only decides how long to wait for the next word.
                        _ => self.words = Zeroizing::new(words),
                    }
                } else if all {
                    self.words = Zeroizing::new(words);
                }
            }
        }
        self.mode = Mode::Speech {
            start,
            addressed,
            look,
            probe,
        };
        Ok(())
    }

    /// This sentence is not meant for Workspace. Only the label goes on.
    fn overhear(&mut self, at: u64, probe: u64) {
        self.words.clear();
        self.before.clear();
        self.carried = None;
        self.mode = Mode::Ignoring {
            silent: 0,
            change: self.shared.window().change,
            shown: at + SHOWN,
            probe,
        };
    }

    /// Drop the recording of this sentence.
    fn ignore(&mut self) {
        self.engine.clear();
        self.words.clear();
        self.before.clear();
        self.carried = None;
        self.mode = Mode::Ignoring {
            silent: 0,
            change: self.shared.window().change,
            shown: 0,
            probe: 0,
        };
        self.show(Attending::Waiting, "");
    }

    fn finish(&mut self, start: u64, expect: Expect) -> Result<(), ErrorCode> {
        // Noise that cannot be transcribed must not end a conversation.
        let text = match self.engine.finish(&self.gate.cancelled) {
            Err(ErrorCode::TranscriptionFailed) => None,
            result => result?.map(crate::speech::request),
        };
        self.judge(text, start, expect);
        Ok(())
    }

    /// Without `text`, the words after a carried verb never came.
    fn judge(&mut self, text: Option<String>, start: u64, expect: Expect) {
        let carried = self.carried.take();
        let alone = carried.is_none();
        let text = match (carried, text) {
            (Some(c), Some(next)) => Some(format!(
                "{} {next}",
                c.text.trim_end_matches(['.', ',', '!', '?', '…'])
            )),
            (Some(c), None) => Some(c.text.to_string()),
            (None, text) => text,
        };
        let mut raw = Zeroizing::default();
        let mut asked = expect == Expect::Open;
        let mut anyone = false;
        let verdict = text.map_or(Verdict::Ignore, |text| {
            let text = Zeroizing::new(text);
            let busy = self.shared.busy().then_some(only_stops as address::Stops);
            asked |= address::named(&text);
            let mut verdict = address::hear(&text, expect, busy);
            let talk = matches!(expect, Expect::Follow { talk: true, .. });
            asked |= talk && matches!(verdict, Verdict::Request(_));
            // No model decides whether a sentence was meant for it.
            if matches!(verdict, Verdict::Ignore | Verdict::NeedsName)
                && (talk || self.shared.everything.load(Ordering::Acquire))
                && !address::filler(&text)
                && self.engine.certainty() >= SURE
            {
                asked |= talk;
                anyone = !talk;
                verdict = Verdict::Request(text.to_string());
            }
            raw = text;
            verdict
        });
        if let Verdict::Request(text) = &verdict {
            if alone && needs_more(text) {
                self.show(Attending::Request, text);
                self.carried = Some(Carried {
                    text: raw,
                    start,
                    until: now_ns() + CARRY,
                });
                self.engine.clear();
                self.words.clear();
                self.mode = Mode::Quiet { voiced: 0 };
                return;
            }
        }
        let request = match verdict {
            Verdict::Request(text) => Some(Sentence {
                text,
                asked_ns: asked.then_some(start),
                anyone: anyone && !asked,
                alternatives: self
                    .engine
                    .alternatives()
                    .iter()
                    .take(24)
                    .map(|a| Alternative {
                        heard: a.heard.clone(),
                        other: a.other.clone(),
                    })
                    .collect(),
            }),
            Verdict::Name => {
                let now = now_ns();
                self.shared.change(|w| w.open = (now, now + AFTER_NAME));
                self.show(Attending::Request, "");
                None
            }
            Verdict::Ignore if self.waits_for_request(now_ns()) => {
                self.show(Attending::Request, "");
                None
            }
            Verdict::Ignore if !self.shows_words() => {
                self.show(Attending::Waiting, "");
                None
            }
            Verdict::NeedsName | Verdict::Ignore => {
                self.show(Attending::NeedsName, &raw);
                None
            }
        };
        self.engine.clear();
        self.words.clear();
        self.mode = Mode::Quiet { voiced: 0 };
        if let Some(request) = request {
            self.shared.change(|w| {
                if !w.held {
                    w.open = (0, 0);
                }
                w.follow = (0, 0);
            });
            self.show(Attending::Waiting, "");
            self.shared.answering.store(true, Ordering::Release);
            let _ = self.sentences.try_send(request);
        }
    }
}

#[cfg(test)]
#[path = "stay_room.rs"]
mod room;
