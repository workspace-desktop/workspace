//! A conversation that stays open until the user ends it. Each request is one
//! ordinary turn. Only the microphone stays open between them, and the voice
//! process drops speech that is not meant for Workspace.
use super::{plan, tools, Body, Card, Phase, Physical, Voice, WorkspaceCore, FAILED, RESULT_TIME};
use smithay::{
    output::Output,
    utils::{Logical, Point, Rectangle},
};
use std::time::{Duration, Instant};
use voice_protocol::{address, commands, live::Control, Attending, Attention, Turn, MAX_ATTENTION};

/// A press this short is a tap. It turns Voice on or off. Nothing waits for
/// the release: the microphone opens as for a hold and simply stays open.
pub(super) const TAP: Duration = Duration::from_millis(300);
/// A press this soon after a tap stops everything.
pub(super) const BETWEEN: Duration = Duration::from_millis(400);
/// How long "Stopped everything." shows.
const STOPPED: Duration = Duration::from_secs(2);
/// Speech needs no name this long after a key, a click or the start.
pub(super) const OPEN: u8 = 15;
/// The user ended the conversation with the key or a button and sees that the
/// label is gone.
pub(super) const QUIETLY: &str = "";
const HINT: Duration = Duration::from_secs(5);
/// Nobody holds a key, so a slow first start may take longer.
const START: Duration = Duration::from_secs(6);
/// The voice process ignores all sound at once, and closes the stream within
/// a second. After this its process is stopped.
pub(super) const CLOSE: Duration = Duration::from_millis(1500);
/// The voice process answers at once while the microphone is open.
pub(super) const RESUME: Duration = Duration::from_secs(2);

/// Every press of the key, also one that a dialog or an app gets.
#[derive(Default)]
pub(super) struct Taps {
    down: Option<(Physical, Instant)>,
    last: Option<Instant>,
    /// The last release ended a tap.
    pub short: bool,
    /// Voice had something to do when the first of two taps began.
    pub busy: bool,
}

impl Taps {
    /// Whether this is the second of two quick taps. A key that repeats is not
    /// pressed again.
    pub fn press(&mut self, key: &Physical, now: Instant) -> bool {
        if self.down(key) {
            return false;
        }
        self.down = Some((key.clone(), now));
        self.last
            .take()
            .is_some_and(|t| now.saturating_duration_since(t) < BETWEEN)
    }

    pub fn down_code(&self, code: u32) -> bool {
        self.down.as_ref().is_some_and(|(k, _)| k.1 == code)
    }

    pub fn down(&self, key: &Physical) -> bool {
        self.down.as_ref().is_some_and(|(k, _)| k == key)
    }

    pub fn release(&mut self, key: &Physical, now: Instant) {
        self.short = false;
        if let Some((_, at)) = self.down.take_if(|(k, _)| k == key) {
            self.short = now.saturating_duration_since(at) < TAP;
            self.last = self.short.then_some(now);
        }
    }

    pub fn other(&mut self) {
        self.last = None;
    }

    pub fn remove(&mut self, device: &str) {
        if self.down.as_ref().is_some_and(|(k, _)| k.0 == device) {
            *self = Self::default();
        }
    }
}

pub(super) struct Stay {
    /// When the last request came. Silence ends the conversation.
    last: Instant,
    /// For the next turn.
    attention: Attention,
    /// The card belongs to a request that is being spoken.
    pub hearing: bool,
    hint: Option<Instant>,
    /// The next words need no name for this many seconds after the voice
    /// process is ready, and then until this time.
    window: u8,
    pub(super) go_on: Option<Instant>,
    pub(super) resume: Option<Instant>,
    /// The user turned the microphone off and wants to go on later.
    muted: bool,
    /// The voice process has to close the microphone by then.
    pub(super) closing: Option<Instant>,
}

/// Words about the conversation itself. "Do that again" never means them.
pub(super) fn steers(text: &str) -> bool {
    address::cancels(text)
        || address::pauses(text)
        || address::goes_on(text)
        || address::mutes(text)
        || address::repeats(text)
}

impl Stay {
    /// Right after the user asked for it. The first sentence needs no name.
    pub fn start() -> Self {
        Self {
            last: Instant::now(),
            attention: Attention::Open { seconds: OPEN },
            hearing: false,
            hint: None,
            window: 0,
            go_on: None,
            resume: None,
            muted: false,
            closing: None,
        }
    }
}

impl Voice {
    /// The microphone can be open right now.
    pub(crate) fn microphone(&self) -> bool {
        self.microphone || self.phase.audio()
    }

    pub(crate) fn staying(&self) -> bool {
        self.stay.is_some()
    }

    pub(crate) fn muted(&self) -> bool {
        self.stay.as_ref().is_some_and(|s| s.muted)
    }

    /// Where the small label of a conversation is on this display.
    pub(crate) fn label(&self, output: &Output) -> Option<Rectangle<i32, Logical>> {
        let card = self.card.as_ref().filter(|_| self.staying())?;
        let index = card.screens.iter().position(|s| &s.output == output)?;
        card.labels.get(index).copied().filter(|r| !r.is_empty())
    }

    /// Somebody talks to Workspace right now.
    pub(crate) fn hearing(&self) -> bool {
        self.stay.as_ref().is_some_and(|s| s.hearing)
    }

    /// The words so far, if somebody talks to Workspace right now.
    pub(crate) fn hears(&self) -> Option<&str> {
        let card = self.card.as_ref().filter(|_| self.hearing())?;
        Some(&card.words)
    }

    pub(super) fn quiet(&self) -> Duration {
        Duration::from_secs(u64::from(self.config.quiet_minutes) * 60)
    }

    pub(super) fn stay_deadline(&self) -> Option<Instant> {
        let stay = self.stay.as_ref()?;
        // With the microphone off, nothing needs an end.
        let quiet = (!stay.muted).then(|| stay.last + self.quiet());
        // This one counts only between two requests, see `check_stay`.
        let waits = !stay.muted && self.phase == Phase::Staying;
        let resume = stay.resume.filter(|_| waits);
        [quiet, stay.hint, stay.go_on, resume, stay.closing]
            .into_iter()
            .flatten()
            .min()
    }

    /// Only the small label is on the screen.
    pub(super) fn folded(&self) -> bool {
        self.card.as_ref().is_some_and(|c| c.folded)
    }
}

impl WorkspaceCore {
    /// What a conversation needs to keep the microphone open. Menus, the
    /// overview and other apps do not matter. A dialog does: speech in the
    /// room must never answer one.
    pub(super) fn stay_allowed(&self) -> bool {
        self.voice.enabled()
            && !self.locked()
            && !self.idle_lock_due()
            && !self.shutdown_requested
            && self.shutdown_fade_started.is_none()
            && self.fatal.is_none()
            && (!self.freeze_grab || self.live_viewer())
            && !crate::udev::frozen_now(self)
            && self.voice_session_trusted()
            && self.prompt_child.is_none()
            && self.pending_modal.is_none()
            && self.modal.is_none()
            && self.modal_ns.is_none()
            && self.pending_confirm.is_none()
            && !self.magic.sheet_open()
            && self.voice.sheet.is_none()
            && self.space.outputs().next().is_some()
    }

    /// Start a conversation, or ask first. The shell's own quick settings can
    /// call this too. Nothing opens the microphone before the user can
    /// see the label.
    pub(crate) fn start_stay(&mut self) {
        if self.voice.staying() || !self.stay_allowed() {
            return;
        }
        self.voice.conversation.open();
        self.stop_turn();
        if self.voice_approved() {
            self.voice.stay = Some(Stay::start());
        } else {
            self.voice.stay_asked = true;
        }
        self.check_voice();
    }

    /// The key is up again after a tap. What it started stays open, so the
    /// first words are not lost.
    pub(super) fn keep_voice(&mut self) {
        if self.voice.staying() {
            return;
        }
        match self.voice.phase {
            // The first tap of a login asks before anything opens.
            Phase::Setup => self.start_stay(),
            Phase::Starting | Phase::Ready | Phase::Opening | Phase::Listening
                if self.stay_allowed() =>
            {
                if self.voice.send(Body::Keep { seconds: OPEN }).is_err() {
                    self.voice_failed(FAILED);
                    return;
                }
                let mut stay = Stay::start();
                stay.attention = Attention::Named {};
                stay.hearing = true;
                self.voice.stay = Some(stay);
                self.voice.input.drawing_buttons.clear();
                if let Some(card) = self.voice.card.as_mut() {
                    card.stay = true;
                    card.ink = super::ink::Ink::default();
                }
                match self.voice.phase {
                    Phase::Listening => self.stay_live(),
                    Phase::Starting => {
                        self.voice.deadline = Some(self.voice.pressed + START);
                        self.stay_label();
                    }
                    _ => self.stay_label(),
                }
                self.refresh_pointer_focus();
            }
            phase if phase.held() => self.cancel_voice(),
            // It failed already, and the card says why.
            _ => {}
        }
    }

    /// Two quick taps. Everything that Voice does ends inside this call, so
    /// neither the voice process nor a model or the disk can delay it.
    pub(super) fn stop_everything(&mut self) {
        let busy = std::mem::take(&mut self.voice.input.taps.busy) || self.tasks_open();
        if !busy && self.says_stopped() {
            return;
        }
        self.voice.choices = None;
        // Releases held keys and buttons, ends every task, also those on
        // hidden screens, and takes back questions and permissions.
        self.stop_live();
        self.cancel_voice();
        // Not only told to stop: the process ends, whatever it does.
        self.voice.close();
        if !busy {
            return;
        }
        if self.voice.phase == Phase::Reaping {
            self.voice.farewell = Some(STOPPED_ALL.into());
        } else {
            self.voice.card = Card::new(self);
            self.say_stopped();
        }
    }

    /// The stop before this one still shows.
    fn says_stopped(&self) -> bool {
        self.voice.farewell.as_deref() == Some(STOPPED_ALL)
            || self.voice.phase == Phase::Done
                && self
                    .voice
                    .card
                    .as_ref()
                    .is_some_and(|c| c.words == STOPPED_ALL)
    }

    fn tasks_open(&self) -> bool {
        [true, false]
            .into_iter()
            .any(|paused| !self.live.unfinished(paused).is_empty())
    }

    /// Something that two quick taps end and that is worth a word.
    pub(super) fn voice_busy(&self) -> bool {
        self.tasks_open()
            || self.voice.decision.is_some()
            || self.voice.choices.is_some()
            || matches!(
                self.voice.phase,
                Phase::Stopping | Phase::Decoding | Phase::Submitted | Phase::Loading
            )
    }

    pub(super) fn say_stopped(&mut self) {
        if let Some(card) = self.voice.card.as_mut() {
            card.note(STOPPED_ALL.into());
            self.set_voice_phase(Phase::Done, Some(STOPPED));
        }
    }

    /// Tell the quick settings what the microphone does.
    pub(super) fn publish_stay(&mut self) {
        let state = match &self.voice.stay {
            _ if !self.voice.enabled() => "unavailable",
            None => "off",
            Some(stay) if stay.muted => "muted",
            Some(_) => "on",
        };
        if self.voice.published != state {
            self.voice.published = state;
            self.shared.set_voice(state);
            if let Some(tx) = self.bus_signal_tx.as_ref() {
                let _ = tx.send(crate::bus::BusSignal::VoiceChanged);
            }
        }
    }

    pub(crate) fn toggle_stay(&mut self) {
        if self.voice.staying() {
            self.end_stay(QUIETLY);
        } else {
            self.start_stay();
        }
    }

    pub(crate) fn end_stay(&mut self, why: &str) {
        if self.voice.stay.take().is_none() {
            return;
        }
        self.voice.conversation.close();
        self.voice.choices = None;
        self.voice.farewell = Some(why.into());
        if self.voice.phase == Phase::Muted && !self.voice.microphone {
            self.voice_farewell_card();
        } else {
            // Also when it is muted and the microphone still closes: the label
            // stays until then.
            if self.voice.phase != Phase::Idle {
                self.stop_turn();
            }
            if self.voice.phase == Phase::Idle {
                // Paused for a dialog, or not open yet: nothing says goodbye.
                self.voice.farewell = None;
                self.rest_live();
                self.voice.close();
            }
        }
        self.check_voice();
    }

    /// Open the microphone, through the same steps as a held key.
    fn open_stay(&mut self) {
        let Some(card) = Card::new(self) else {
            self.voice.stay = None;
            return;
        };
        let old = self.voice.card.take();
        self.voice.card = Some(card.after(old));
        self.voice.pressed = Instant::now();
        self.voice.warm = None;
        self.set_voice_phase(Phase::Starting, Some(START));
        // Late events of the previous process carry the old number.
        self.voice.number = self.voice.number.wrapping_add(1);
        if !self.connect_voice() {
            return;
        }
        crate::appsearch::prewarm();
        if let Some(stay) = self.voice.stay.as_mut() {
            stay.hearing = matches!(stay.attention, Attention::Open { .. });
            if stay.hearing {
                self.voice.snapshot = Some(tools::Snapshot::capture(self));
                self.live_voice_started();
            }
        }
        self.begin_stay();
    }

    fn begin_stay(&mut self) {
        let Some(stay) = self.voice.stay.as_mut() else {
            return;
        };
        let attention = std::mem::replace(&mut stay.attention, Attention::Named {});
        stay.resume = Some(Instant::now() + RESUME);
        stay.window = match attention {
            Attention::Follow {
                choices: 0,
                context: false,
                talk: false,
                ..
            }
            | Attention::Named {} => 0,
            Attention::Follow { seconds, .. } | Attention::Open { seconds } => seconds,
        };
        self.voice.number = self.voice.number.wrapping_add(1);
        self.voice.protocol = Some(Turn::new(self.voice.number));
        let config = self.voice.config.clone();
        let begin = Body::Begin {
            config,
            stay: Some(attention),
        };
        if self.voice.send(begin).is_err() {
            self.voice_failed(FAILED);
        }
    }

    /// The microphone needs a moment to close, also after a mute or the end of
    /// the conversation. When the screen with the label goes in that time, the
    /// label shows on one that is there, or on the next one that comes. A request
    /// or a question was on the card that went, so it ends.
    fn label_moves(&mut self) {
        let lost = |c: &&Card| c.stay && !c.same_screens(self);
        if !self.voice.microphone() || self.voice.card.as_ref().filter(lost).is_none() {
            return;
        }
        self.voice.choices = None;
        if let Some(card) = Card::new(self) {
            let mut card = card.after(self.voice.card.take());
            card.folded = true;
            self.voice.card = Some(card);
            self.stay_label();
        } else if let Some(card) = self.voice.card.as_mut() {
            // Its own screen can come back. The request must not.
            card.folded = true;
        }
        self.stop_turn();
    }

    /// Called from `check_voice`.
    pub(super) fn check_stay(&mut self, now: Instant) {
        self.label_moves();
        if self.voice.stay_asked && self.voice.phase == Phase::Idle {
            self.voice.stay_asked = false;
            if self.stay_allowed() {
                self.ask_voice_consent(true);
            }
            return;
        }
        let Some(stay) = self.voice.stay.as_mut() else {
            return;
        };
        if stay.closing.take_if(|t| now >= *t).is_some() && self.voice.microphone {
            // It hangs. Without its connection the process ends, and until then
            // the microphone counts as open. `voice_closed` goes on from there.
            self.voice.warm = None;
            self.voice.peer = None;
            if self.voice.phase == Phase::Cancelling {
                self.set_voice_phase(Phase::Reaping, None);
            }
            return;
        }
        let hint = stay.hint.take_if(|t| now >= *t);
        if stay.go_on.take_if(|t| now >= *t).or(hint).is_some() {
            self.stay_label();
        }
        let Some(stay) = self.voice.stay.as_ref() else {
            return;
        };
        if stay.muted {
            let screens = self
                .voice
                .card
                .as_ref()
                .is_some_and(|c| c.same_screens(self));
            if !screens && matches!(self.voice.phase, Phase::Idle | Phase::Muted) {
                self.stay_rest();
            }
            return;
        }
        if now >= stay.last + self.voice.quiet() {
            let minutes = self.voice.config.quiet_minutes;
            let unit = if minutes == 1 { "minute" } else { "minutes" };
            self.end_stay(&format!(
                "Stopped listening after {minutes} {unit} without a request."
            ));
            return;
        }
        if stay.resume.is_some_and(|t| now >= t) && self.voice.phase == Phase::Staying {
            self.voice_failed(FAILED);
            return;
        }
        let allowed = self.stay_allowed();
        if self.voice.phase == Phase::Idle {
            if allowed && self.voice.decision.is_none() {
                self.open_stay();
            }
            return;
        }
        let busy = matches!(self.voice.phase, Phase::Cancelling | Phase::Reaping);
        let screens = self
            .voice
            .card
            .as_ref()
            .is_some_and(|c| c.same_screens(self));
        if !busy && (!allowed || !screens) {
            // The conversation goes on after the dialog, and only once the
            // label is back.
            self.stop_turn();
        }
    }

    pub(super) fn stay_live(&mut self) {
        let first = !self.voice.microphone;
        self.voice.microphone = true;
        if let Some(stay) = self.voice.stay.as_mut() {
            stay.resume = None;
            if first {
                stay.closing = None;
            }
            let window = std::mem::take(&mut stay.window);
            stay.go_on = (window > 0).then(|| Instant::now() + Duration::from_secs(window.into()));
        }
        if first {
            self.read_voice_text_scale();
        }
        // An answer stays on the screen while the next turn begins.
        if self.voice.phase != Phase::Staying {
            let answered = self
                .voice
                .card
                .as_ref()
                .is_some_and(|c| c.answer.is_some() && !c.words.is_empty());
            let time = self.stay_reading_time();
            let hearing = self.voice.stay.as_ref().is_some_and(|s| s.hearing);
            self.set_voice_phase(Phase::Staying, answered.then_some(time));
            if hearing {
                self.stay_label();
            } else if !answered {
                self.fold_stay();
            }
        } else {
            self.stay_label();
        }
    }

    /// Where the words overheard in the room are among the elements of
    /// `output` in this frame, and the state line that captures show instead.
    pub(crate) fn voice_overheard_on(
        &self,
        output: &Output,
    ) -> Option<(std::ops::Range<usize>, &[crate::overlay::OverlayElement])> {
        let card = self.voice.card.as_ref()?;
        let (at, range, state) = card.overheard.as_ref()?;
        let here = card.screens.get(*at).is_some_and(|s| &s.output == output);
        here.then(|| (range.clone(), state.as_slice()))
    }

    /// The label of a conversation shows on the pointer's screen only, so it
    /// goes along when the pointer moves to another screen.
    pub(super) fn stay_label_follows(&mut self, pos: Point<f64, Logical>) {
        if self.voice.phase != Phase::Staying {
            return;
        }
        let Some(card) = self.voice.card.as_ref().filter(|c| c.folded) else {
            return;
        };
        let here = self.output_name_at(pos);
        if card.output().name() == here {
            return;
        }
        let Some(card) = Card::at(self, pos) else {
            return;
        };
        let old = self.voice.card.take();
        let mut card = card.after(old);
        card.folded = true;
        self.voice.card = Some(card);
        self.stay_label();
    }

    /// Redraw the label of a conversation when the task state it shows has
    /// changed.
    pub(crate) fn stay_label_follows_task(&mut self) {
        let task = self.live.task_word();
        if self.voice.staying() && self.voice.card.as_ref().is_some_and(|c| c.task != task) {
            self.stay_label();
        }
    }

    pub(crate) fn stay_label(&mut self) {
        let hint = self.voice.stay.as_ref().is_some_and(|s| s.hint.is_some());
        let go_on = self.voice.stay.as_ref().is_some_and(|s| s.go_on.is_some());
        let hearing = self.voice.hearing();
        let muted = self.voice.muted();
        let output = self.voice.card.as_ref().map(Card::output);
        let tight = output.is_some_and(|o| crate::barhide::hidden(self, &o) > 0.);
        let task = self.live.task_word();
        if let Some(card) = self.voice.card.as_mut() {
            card.task = task;
            card.muted = muted;
            card.hint = hint;
            card.go_on = go_on;
            card.tight = tight;
            card.hearing = hearing;
            card.update(
                &mut self.text_renderer,
                self.voice.phase,
                &self.voice.config,
            );
            self.queue_redraw();
        }
    }

    /// Put the card away. The microphone stays on, and so does its label.
    pub(super) fn fold_stay(&mut self) {
        self.voice.deadline = None;
        self.voice.choices = None;
        self.voice.pill_result = None;
        if let Some(stay) = self.voice.stay.as_mut() {
            stay.hearing = false;
        }
        let held = self.voice.held();
        if let Some(card) = self.voice.card.as_mut() {
            if !held {
                card.ink = super::ink::Ink::default();
            }
            card.folded = true;
            card.recalling = false;
            card.release_panel();
            card.forget_room();
            card.clear_preview();
            card.answer = None;
            card.rows.clear();
            card.undo = None;
            card.title = None;
        }
        self.stay_label();
    }

    pub(super) fn stay_attending(&mut self, state: Attending) {
        let hearing = self.voice.stay.as_ref().is_some_and(|s| s.hearing);
        match state {
            Attending::Request if !hearing => self.hear_request(),
            Attending::Waiting if hearing => self.fold_stay(),
            Attending::NeedsName => {
                let now = Instant::now();
                // First the words fade, then the label says what to do.
                let mut until = now + HINT;
                if let Some(card) = self.voice.card.as_mut().filter(|c| !c.room.is_empty()) {
                    card.room.end(now);
                    card.target = 0.;
                    card.stir(now);
                    until += super::label::WORDS;
                }
                // Where every sentence counts, these were a sound or too unclear.
                let names = !self.voice.config.everything;
                if let Some(stay) = self.voice.stay.as_mut() {
                    stay.hint = names.then_some(until);
                }
                self.stay_label();
            }
            // The user turned to Workspace while somebody talked.
            Attending::Waiting => self.stay_room_over(),
            _ => {}
        }
    }

    /// Somebody talks, and it is no request so far. Show it where the card
    /// would open. These words go to the screen and to nothing else.
    pub(super) fn stay_overheard(&mut self, words: String) {
        if self.voice.phase != Phase::Staying || self.voice.hearing() || self.voice.muted() {
            return;
        }
        let Some(card) = self.voice.card.as_ref() else {
            return;
        };
        if card.folded && card.room.is_empty() {
            let pointer = self.seat.get_pointer().map(|p| p.current_location());
            let here = pointer.map(|p| self.output_name_at(p));
            if here.is_some_and(|n| n != card.output().name()) {
                if let Some(card) = Card::new(self) {
                    let old = self.voice.card.take();
                    let mut card = card.after(old);
                    card.folded = true;
                    self.voice.card = Some(card);
                }
            }
        }
        if let Some(stay) = self.voice.stay.as_mut() {
            stay.hint = None;
        }
        // The label of this output, and whether an app fills it.
        self.stay_label();
        let Some((output, tight)) = self.voice.card.as_ref().map(|c| (c.output(), c.tight)) else {
            return;
        };
        let room = self.work_area_for(&output.name()).rect.size.w - 70;
        let (widest, lines) = if tight {
            (super::label::TIGHT, 1)
        } else {
            (room.min(super::label::WIDEST), 2)
        };
        if let Some(card) = self.voice.card.as_mut() {
            card.hear_room(words, widest, lines);
        }
        self.stay_label();
        self.check_voice();
    }

    /// The words of the room faded, or they became a request.
    pub(super) fn stay_room_over(&mut self) {
        if let Some(card) = self.voice.card.as_mut().filter(|c| !c.room.is_empty()) {
            card.forget_room();
            self.stay_label();
        }
    }

    /// Somebody talks to Workspace. Show an empty card on the screen with the
    /// pointer, and remember the desktop these words are about.
    pub(super) fn hear_request(&mut self) {
        let Some(card) = Card::new(self) else {
            return;
        };
        let mut old = self.voice.card.take();
        // The drawing belongs to the words that come with it.
        let ink = old.as_mut().filter(|_| self.voice.held());
        let ink = ink.map(|c| std::mem::take(&mut c.ink)).unwrap_or_default();
        let mut card = card.after(old);
        card.ink = ink;
        self.voice.card = Some(card);
        self.voice.pill_result = None;
        self.voice.deadline = None;
        self.voice.snapshot = Some(tools::Snapshot::capture(self));
        self.voice.conversation.open();
        if let Some(stay) = self.voice.stay.as_mut() {
            stay.hearing = true;
            stay.hint = None;
        }
        self.live_voice_started();
        self.stay_label();
    }

    /// A finished sentence that is meant for Workspace. False ends the
    /// conversation, so there is nothing to answer.
    pub(super) fn stay_request(&mut self, text: &str) -> bool {
        if !self.voice.stay.as_ref().is_some_and(|s| s.hearing) {
            self.hear_request();
        }
        if let Some(stay) = self.voice.stay.as_mut() {
            stay.hearing = false;
            stay.go_on = None;
            stay.last = Instant::now();
        }
        if let Some(card) = self.voice.card.as_mut() {
            card.hearing = false;
        }
        if address::ends(text) {
            self.end_stay("Stopped listening.");
            return false;
        }
        if address::mutes(text) {
            self.mute_stay(true, 0);
            return false;
        }
        true
    }

    /// Requests about the work in progress. No model sees them, so they work
    /// at once. `open` is false while the user's hand or "no" keeps the screen
    /// closed.
    pub(super) fn stay_steer(&mut self, text: &str, open: bool) -> Option<plan::Settled> {
        use plan::Settled::Say;
        let live = self.live.connected();
        if address::pauses(text)
            && (self.live_control_all(Control::Pause) || !self.live.unfinished(true).is_empty())
        {
            return Some(Say("Paused. Say \"go on\" to continue.".into()));
        }
        if address::goes_on(text) && live && open {
            if self.live_control_all(Control::Resume) {
                return Some(Say("Going on.".into()));
            }
            // "Ignore me, keep going" changes nothing.
            if !self.live.unfinished(false).is_empty() {
                return Some(Say(String::new()));
            }
        }
        // The answer that this stops is already gone.
        if address::cancels(text) && !live {
            return Some(Say(String::new()));
        }
        self.repeat(text)
    }

    /// "Do that again" also works after the key is up and after a new login.
    /// It goes through the same checks as the words it repeats. It is easy to
    /// hear by mistake, so it never closes anything and never repeats what the
    /// user may no longer have in mind.
    pub(super) fn repeat(&mut self, text: &str) -> Option<plan::Settled> {
        use plan::Settled::{Do, Say};
        use voice_protocol::{memory::Last, Tool, WindowAction};
        if !address::repeats(text) {
            return None;
        }
        let ask = |last: &str| {
            Some(Say(format!(
                "Your last request was \"{}\". Say it again if you want that.",
                super::conversation::quoted(last)
            )))
        };
        let last = match self.voice.conversation.last_request() {
            Last::Nothing => return None,
            Last::NotSaved => {
                return Some(Say(
                    "I did not save your last request. Please say it again.".into(),
                ))
            }
            Last::Old(last) => return ask(&last),
            Last::Recent(last) => last,
        };
        let tool = commands::command(&last);
        let settled = match plan::plan(self, &last) {
            plan::Plan::Settled(settled) => Some(settled),
            _ => tool.map(Do),
        };
        let close = WindowAction::Close;
        match settled {
            Some(Do(Tool::FocusedWindow { action })) if action == close => ask(&last),
            Some(Do(Tool::EndSession { .. })) => ask(&last),
            settled => settled,
        }
    }

    /// Turn the microphone of a conversation off or on. Tasks and the answer
    /// that is on its way go on.
    pub(super) fn mute_stay(&mut self, on: bool, seconds: u8) {
        let Some(stay) = self.voice.stay.as_mut().filter(|s| s.muted != on) else {
            return;
        };
        stay.muted = on;
        stay.hearing = false;
        stay.hint = None;
        stay.go_on = None;
        stay.last = Instant::now();
        if let Some(card) = self.voice.card.as_mut() {
            card.silence();
        }
        if !on {
            stay.attention = Attention::Open { seconds };
            // The old microphone closes first, see `stay_muted`.
            if self.voice.phase == Phase::Muted && !self.voice.microphone {
                self.open_stay();
            }
        } else if matches!(self.voice.phase, Phase::Submitted | Phase::Loading) {
            let closing = self.voice.protocol.as_ref().is_some_and(Turn::is_muting);
            if self.voice.microphone && !closing {
                if self.voice.send(Body::Mute {}).is_err() {
                    self.voice_failed(FAILED);
                } else if let Some(stay) = self.voice.stay.as_mut() {
                    stay.closing = Some(Instant::now() + CLOSE);
                }
            }
        } else if self.voice.phase != Phase::Idle {
            self.stop_turn();
        }
        self.stay_label();
        self.check_voice();
    }

    /// The microphone closes and opens again with the settings of now.
    pub(super) fn stay_again(&mut self) {
        let listens = matches!(
            self.voice.phase,
            Phase::Starting | Phase::Ready | Phase::Opening | Phase::Staying
        );
        // After an answer, the next turn gets them anyway.
        if self.voice.staying() && listens {
            self.stop_turn();
        }
    }

    /// The voice process closed the microphone during an answer.
    pub(super) fn stay_muted(&mut self) {
        self.voice.microphone = false;
        if let Some(stay) = self.voice.stay.as_mut() {
            stay.closing = None;
        }
        if self.voice.phase == Phase::Muted && !self.voice.muted() {
            // The user turned it on again in the meantime.
            if self.stay_allowed() {
                self.open_stay();
            } else {
                self.clear_voice();
            }
            return;
        }
        self.stay_label();
        self.stay_next();
    }

    /// Nothing listens. The label says so and can turn the microphone on.
    pub(super) fn stay_rest(&mut self) {
        let same = self
            .voice
            .card
            .as_ref()
            .is_some_and(|c| c.same_screens(self));
        if !same {
            let Some(card) = Card::new(self) else {
                // No screen is left. The turn is over, and `check_stay` brings
                // the label with the next screen.
                if self.voice.phase != Phase::Idle {
                    self.voice.choices = None;
                    self.clear_voice();
                }
                return;
            };
            let old = self.voice.card.take();
            self.voice.card = Some(card.after(old));
        }
        let answer = same
            && self
                .voice
                .card
                .as_ref()
                .is_some_and(|c| !c.folded && c.answer.is_some() && !c.words.is_empty());
        let time = self.stay_reading_time();
        self.set_voice_phase(Phase::Muted, answer.then_some(time));
        if answer {
            self.stay_label();
        } else {
            self.fold_stay();
        }
    }

    /// Long answers stay until they can be read.
    pub(super) fn stay_reading_time(&self) -> Duration {
        let Some(card) = self.voice.card.as_ref() else {
            return RESULT_TIME;
        };
        if !card.rows.is_empty() {
            super::CHOICE_TIME
        } else if card.words == tools::WAITING {
            tools::WAITING_TIME
        } else if card.reading() {
            let seconds = 5 + card.words.chars().count() as u64 / 14;
            Duration::from_secs(seconds.clamp(8, 60))
        } else {
            RESULT_TIME
        }
    }

    /// The answer is on the screen. Listen for the next request at once.
    pub(super) fn stay_answered(&mut self) {
        let time = self.stay_reading_time();
        if let Some(card) = self.voice.card.as_mut() {
            card.stay = true;
        }
        let empty = self.voice.card.as_ref().is_none_or(|c| c.words.is_empty());
        let rows = self.voice.card.as_ref().map_or(0, |c| c.rows.len());
        // The question whether to delete the memory needs the name.
        let talk = !self.voice.choices.as_ref().is_some_and(|c| c.wipe);
        self.set_voice_phase(
            if self.voice.muted() {
                Phase::Muted
            } else {
                Phase::Staying
            },
            Some(time),
        );
        if empty {
            self.fold_stay();
        }
        let live = self.live.connected();
        let context = live || self.voice.conversation.goes_on(self.voice.reader());
        if let Some(stay) = self.voice.stay.as_mut() {
            stay.attention = Attention::Follow {
                seconds: if talk {
                    MAX_ATTENTION
                } else {
                    (time.as_secs() as u8).clamp(OPEN, MAX_ATTENTION)
                },
                choices: rows.min(9) as u8,
                context,
                talk,
            };
        }
        self.stay_next();
    }

    /// Listen for the next request, once this turn is over and no Mute is
    /// still on its way. Core's own answer can take longer than the turn.
    pub(super) fn stay_next(&mut self) {
        // Without a turn the voice process hung and is gone. A new one can start.
        let turn = self.voice.protocol.as_ref();
        let finished = turn.is_none_or(|t| t.is_finished() && !t.is_muting());
        if !finished || self.voice.phase != Phase::Staying || self.voice.muted() {
            return;
        }
        if !self.voice.microphone {
            // The key is up and the microphone is closed. Open it again
            // through the same check as every time, with the answer on screen.
            if let Some(card) = self.voice.card.as_mut() {
                card.shown.clear();
            }
            self.voice.pressed = Instant::now();
            self.set_voice_phase(Phase::Starting, Some(START));
            if self.voice.peer.is_none() {
                // Late events of the old process carry the old number.
                self.voice.number = self.voice.number.wrapping_add(1);
                if !self.connect_voice() {
                    return;
                }
            }
        }
        self.begin_stay();
    }

    /// Another request came before the answer.
    pub(super) fn stay_superseded(&mut self) {
        self.voice.snapshot = None;
        self.set_voice_phase(
            if self.voice.muted() {
                Phase::Muted
            } else {
                Phase::Staying
            },
            None,
        );
        self.fold_stay();
        self.stay_next();
    }

    /// The key is up again, or its keyboard is gone.
    pub(super) fn settle_stay(&mut self) {
        self.end_stroke();
        self.voice.input.drawing_buttons.clear();
        self.stay_attend(2);
        self.refresh_pointer_focus();
    }

    /// The user turned to Workspace with a key or a click.
    pub(super) fn stay_attend(&mut self, seconds: u8) {
        if self.voice.staying() && self.voice.microphone {
            let _ = self.voice.send(Body::Attend { seconds });
        }
    }

    /// A click beside the buttons of the label. It never opens a muted
    /// microphone: only the button, the key or the tile does.
    pub(super) fn stay_click(&mut self) {
        if !self.voice.muted() {
            self.stay_attend(OPEN);
        }
    }

    /// An action that the spoken request wants while something covers the
    /// desktop it is about.
    pub(super) fn stay_covered(&self) -> bool {
        self.voice.staying() && !self.voice_waiting()
    }
}

pub(super) const STOPPED_ALL: &str = "Stopped everything.";
pub(super) const HANDS_FIRST: &str =
    "You moved the mouse or typed while you spoke, so nothing started. Please ask again.";
pub(super) const COVERED: &str = "Close the open menu or overview first, then ask again.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_quick_taps_are_counted_and_holds_are_not() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let key = ("kbd".to_string(), 74);
        let run = |times: &[u64]| {
            let mut taps = Taps::default();
            times
                .chunks(2)
                .map(|t| {
                    let second = taps.press(&key, at(t[0]));
                    taps.release(&key, at(t[1]));
                    (second, taps.short)
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(run(&[0, 90, 220, 310]), [(false, true), (true, true)]);
        // Nervous fingers never turn Voice on again.
        assert_eq!(
            run(&[0, 90, 220, 310, 420, 500, 600, 2000]),
            [(false, true), (true, true), (true, true), (true, false)]
        );
        assert_eq!(run(&[0, 1200, 1300, 1390]), [(false, false), (false, true)]);
        assert_eq!(run(&[0, 90, 600, 690]), [(false, true), (false, true)]);
        let mut taps = Taps::default();
        taps.press(&key, at(0));
        // A key that repeats, and another key in between.
        assert!(!taps.press(&key, at(50)));
        taps.release(&key, at(90));
        taps.other();
        assert!(!taps.press(&key, at(200)));
        taps.remove("kbd");
        taps.release(&key, at(250));
        assert!(!taps.short);
    }
}
