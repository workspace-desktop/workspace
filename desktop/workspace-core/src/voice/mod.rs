//! A shortcut, the private Magic Cursor sheet and the shell's quick settings
//! can start Voice. All of them require a presented status frame on every
//! display before capture, and consent once per login. No bus method returns
//! words or sounds.
mod apps;
mod assistant;
mod card;
mod child;
mod conversation;
mod indicator;
mod ink;
mod label;
mod plan;
mod sheet;
mod stay;
mod thread;
pub(crate) mod tools;
pub(crate) mod wave;

use crate::{cfgwatch, WorkspaceCore};
use calloop::{
    channel::Event,
    timer::{TimeoutAction, Timer},
    RegistrationToken,
};
use card::Card;
use smithay::{
    backend::session::Session,
    input::keyboard::{keysyms, ModifiersState},
    output::Output,
    utils::{Logical, Point},
};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use voice_protocol::{
    address, memory::By, Body, ConfigUpdate, ErrorCode, Key, Message, Schema, Turn, VoiceConfig,
};

type Physical = (String, u32);
const LOADING_AFTER: Duration = Duration::from_secs(3);
const HOLD: Duration = Duration::from_secs(30);
const CLOSE: Duration = Duration::from_millis(100);
const RESULT_TIME: Duration = Duration::from_secs(4);
const CHOICE_TIME: Duration = Duration::from_secs(20);
const SECRET: &str = "That sounds like a password, a code or a card number. I did not save it, and I did not send it to a model.";
const FAILED: &str = "Voice stopped. Press the key to try again.";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    Idle,
    Setup,
    Prompt,
    Starting,
    Ready,
    Opening,
    Listening,
    Stopping,
    Decoding,
    Submitted,
    Loading,
    Cancelling,
    Reaping,
    /// A conversation waits for the next request with the microphone on.
    Staying,
    /// The user muted the microphone. The conversation goes on later.
    Muted,
    Done,
}

fn plain(mods: &ModifiersState) -> bool {
    !(mods.alt
        || mods.logo
        || mods.ctrl
        || mods.shift
        || mods.iso_level3_shift
        || mods.iso_level5_shift)
}

fn microphone_error(reason: voice_protocol::MicrophoneProblem, device: &str) -> String {
    use voice_protocol::MicrophoneProblem::*;
    let mut name: String = device.chars().take(48).collect();
    if name.len() < device.len() {
        name.push_str("...");
    }
    let name = name.replace('"', "'");
    let problem = match reason {
        Missing => format!("Can't find \"{name}\"."),
        Lost => format!("Lost connection to \"{name}\"."),
        NoData => format!("No sound from \"{name}\"."),
        Silence => return format!("I heard nothing. Check whether \"{name}\" is muted."),
    };
    format!("{problem} Choose another microphone in Settings > Voice and doodle.")
}

impl Phase {
    fn timeout_message(self) -> &'static str {
        match self {
            Self::Starting | Self::Ready => "Voice took too long to start. Press the key to try again.",
            Self::Opening => "The microphone took too long to start. Choose another in Settings > Voice and doodle.",
            Self::Decoding => "Speech recognition took too long. Try a shorter recording.",
            Self::Submitted | Self::Loading => "The language model took too long to reply. Check the model server.",
            _ => FAILED,
        }
    }

    fn held(self) -> bool {
        matches!(
            self,
            Self::Setup | Self::Starting | Self::Ready | Self::Opening | Self::Listening
        )
    }
    fn audio(self) -> bool {
        matches!(
            self,
            Self::Opening | Self::Listening | Self::Stopping | Self::Cancelling | Self::Reaping
        )
    }
    fn active(self) -> bool {
        self.held()
            || matches!(
                self,
                Self::Stopping | Self::Decoding | Self::Submitted | Self::Loading
            )
    }
    fn release(self, elapsed: Duration) -> KeyAction {
        match self {
            _ if elapsed < stay::TAP => KeyAction::Tap,
            Self::Setup if elapsed < HOLD => KeyAction::Consent,
            Self::Listening => KeyAction::Stop,
            _ if self.held() => KeyAction::Cancel,
            _ => KeyAction::None,
        }
    }
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub(crate) enum KeyAction {
    #[default]
    None,
    Start,
    Cancel,
    Consent,
    Stop,
    /// The key came up again at once, so Voice stays on.
    Tap,
    /// The key went down while Voice was on, and up again.
    Attend,
    Settle,
    EndStay,
    /// The same where a held key cannot listen, as in the overview.
    TapLate,
    /// The second of two quick taps.
    StopAll,
}

/// What one place gets from the microphone question.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Gets {
    /// What is said to Workspace.
    Requests,
    /// What anybody in the room says while Voice is on.
    Everything,
    /// Words and pictures for the steps of a screen task.
    Screen,
}

struct Decision {
    /// What the question on the screen is about.
    about: Vec<(String, Gets)>,
    owner: async_channel::WeakSender<String>,
    result: async_channel::Receiver<String>,
    answer: Option<bool>,
}

#[derive(Default)]
struct Input {
    key: Option<Physical>,
    escape: HashSet<Physical>,
    down: HashSet<Physical>,
    buttons: HashSet<Physical>,
    drawing_buttons: HashSet<Physical>,
    swallowed: HashSet<Physical>,
    taps: stay::Taps,
    /// The key that is down started nothing yet. A tap still turns Voice on.
    late: bool,
    /// The key pressed during a conversation.
    attending: Option<(Physical, Instant)>,
    /// That key may take the mouse to draw.
    draws: bool,
    /// The button on the card or the label that is held down.
    pressed: Option<(Physical, label::Button)>,
    /// When the key event that is being handled really happened.
    at: Option<Instant>,
}

impl Input {
    fn owns(&self, code: u32) -> bool {
        self.key.as_ref().is_some_and(|p| p.1 == code)
            || self.attending.as_ref().is_some_and(|(p, _)| p.1 == code)
            || self.escape.iter().any(|p| p.1 == code)
    }

    fn drawing(&self) -> bool {
        !self.drawing_buttons.is_empty()
    }

    fn owned(
        &mut self,
        physical: &Physical,
        pressed: bool,
        phase: Phase,
        elapsed: Duration,
    ) -> Option<KeyAction> {
        if self.key.as_ref() == Some(physical) {
            if !pressed {
                self.key = None;
                let late = std::mem::take(&mut self.late);
                return Some(match phase.release(elapsed) {
                    KeyAction::Tap if late => KeyAction::TapLate,
                    _ if late => KeyAction::None,
                    action => action,
                });
            }
            return Some(KeyAction::None);
        }
        if self.escape.contains(physical) {
            if !pressed {
                self.escape.remove(physical);
            }
            return Some(KeyAction::None);
        }
        None
    }
    fn remove(&mut self, device: &str) {
        self.taps.remove(device);
        if self.key.as_ref().is_some_and(|p| p.0 == device) {
            self.key = None;
        }
        if self.attending.as_ref().is_some_and(|(p, _)| p.0 == device) {
            self.attending = None;
        }
        self.pressed.take_if(|p| p.0 .0 == device);
        for set in [
            &mut self.down,
            &mut self.buttons,
            &mut self.drawing_buttons,
            &mut self.swallowed,
            &mut self.escape,
        ] {
            set.retain(|p| p.0 != device);
        }
    }
}

pub(crate) struct Voice {
    config: VoiceConfig,
    cache: Option<cfgwatch::Cached<Read>>,
    valid: bool,
    /// What the user said yes to in this login, for both ways to talk.
    agreed: HashSet<(String, Gets)>,
    /// Voice should be on, and the question about the microphone comes first.
    stay_asked: bool,
    /// Turn Voice on after a yes.
    stay_asking: bool,
    stay: Option<stay::Stay>,
    /// What was said so far, also before this login.
    conversation: conversation::Conversation,
    /// The voice process keeps the microphone open between turns.
    microphone: bool,
    /// What the quick settings know about it.
    published: &'static str,
    /// What to say once the microphone is closed.
    farewell: Option<String>,
    sheet_approved: bool,
    dictation_valid: bool,
    sheet: Option<sheet::SheetTurn>,
    inactive: bool,
    allow_nested: bool,
    input: Input,
    phase: Phase,
    number: u64,
    connection: u64,
    peer: Option<child::Peer>,
    protocol: Option<Turn>,
    snapshot: Option<tools::Snapshot>,
    decision: Option<Decision>,
    card: Option<Card>,
    /// The apps on the last choice card. "The first one" picks from them.
    choices: Option<plan::Choices>,
    leaving: Option<assistant::Leaving>,
    pub(crate) pill_result: Option<String>,
    pressed: Instant,
    deadline: Option<Instant>,
    warm: Option<Instant>,
    timer: Option<(Instant, RegistrationToken)>,
    error: Option<String>,
    /// The card that asked T3 Code for a thread. Its program ends with this.
    thread: Option<(u64, std::sync::Arc<()>)>,
}

impl Voice {
    /// The kind of model that gets the next question.
    fn reader(&self) -> By {
        self.config.reader()
    }

    #[cfg(test)]
    fn presented(&mut self, output: &Output) {
        self.submitted(output, true, Instant::now());
    }

    pub(crate) fn submitted(&mut self, output: &Output, indicator: bool, frame: Instant) {
        if !matches!(self.phase, Phase::Starting | Phase::Ready) || frame < self.pressed {
            return;
        }
        if let Some(card) = self.card.as_mut() {
            if !indicator {
                card.shown.retain(|(o, _)| o != output);
            } else if !card.shown.iter().any(|(o, _)| o == output) {
                card.shown.push((output.clone(), frame));
            }
        }
    }

    pub fn new() -> Self {
        let mut cache = None;
        let (update, dictation_valid, memory) = read(&mut cache, None);
        Self {
            config: update.config,
            cache,
            valid: update.valid,
            agreed: HashSet::new(),
            stay_asked: false,
            stay_asking: false,
            stay: None,
            conversation: conversation::Conversation::new(memory),
            microphone: false,
            published: "unavailable",
            farewell: None,
            sheet_approved: false,
            dictation_valid,
            sheet: None,
            inactive: false,
            allow_nested: std::env::var("WORKSPACE_VOICE_ALLOW_NESTED").as_deref() == Ok("1"),
            input: Input::default(),
            phase: Phase::Idle,
            number: 0,
            connection: 0,
            peer: None,
            protocol: None,
            snapshot: None,
            decision: None,
            card: None,
            choices: None,
            leaving: None,
            pill_result: None,
            pressed: Instant::now(),
            deadline: None,
            warm: None,
            timer: None,
            thread: None,
            error: None,
        }
    }

    pub(crate) fn owns_code(&self, code: u32) -> bool {
        self.input.owns(code)
    }

    pub(crate) fn blocks_magic(&self) -> bool {
        !matches!(self.phase, Phase::Idle | Phase::Staying | Phase::Muted) || self.inactive
    }

    /// The user is speaking, or Voice has not taken the words yet. A dialog
    /// would cancel that turn and, with it, all work.
    pub(crate) fn recording(&self) -> bool {
        self.phase.active() || self.hearing()
    }

    #[cfg(test)]
    pub(crate) fn turn_on_for_test(&mut self) {
        self.valid = true;
        self.allow_nested = true;
        self.config.enabled = true;
        self.config.model = "talk".into();
    }

    #[cfg(test)]
    pub(crate) fn says(&self) -> Option<&str> {
        self.card.as_ref().map(|c| c.words.as_str())
    }

    #[cfg(test)]
    pub(crate) fn record(&mut self, on: bool) {
        // The last moment of a turn, when the words are already in.
        self.phase = if on { Phase::Submitted } else { Phase::Idle };
    }

    pub(crate) fn grabs_pointer(&self) -> bool {
        self.held()
    }

    /// The key is down, so the mouse draws. In a conversation a short press
    /// must not touch the mouse: it may be the tap that turns Voice off.
    pub fn held(&self) -> bool {
        self.sheet.is_none()
            && if self.staying() {
                self.microphone
                    && self.input.draws
                    && self
                        .input
                        .attending
                        .as_ref()
                        .is_some_and(|(_, at)| at.elapsed() >= stay::TAP)
            } else {
                self.phase.held()
            }
    }
    /// The pointer rests on a button of the card or the label.
    pub(crate) fn over_button(&self) -> bool {
        self.card.as_ref().is_some_and(|c| c.over.is_some())
    }

    pub(crate) fn enabled(&self) -> bool {
        self.valid && self.config.enabled && !self.inactive
    }
    /// Whether `voice_key_first` has to see this event. Ordinary typing must
    /// not pay for it.
    pub(crate) fn first_look(&mut self, code: u32, sym: u32, pressed: bool) -> bool {
        if !pressed {
            return self.input.taps.down_code(code);
        }
        let ours = self.enabled() && self.binding() == sym;
        if !ours {
            self.input.taps.other();
        }
        ours
    }

    pub(crate) fn wants_key(&self, code: u32, sym: u32) -> bool {
        self.owns_code(code)
            || self.phase.active()
            || (sym == keysyms::KEY_Escape && self.card.is_some())
            || (self.enabled() && self.binding() == sym)
            || self.input.down.iter().any(|key| key.1 == code)
    }

    pub(crate) fn live_key(&self, code: u32) -> bool {
        self.input.key.as_ref().is_some_and(|pair| pair.1 == code)
    }
    pub(crate) fn live_binding(&self, code: u32) -> bool {
        self.live_key(code) || self.enabled() && code == 67 + self.binding() - keysyms::KEY_F1
    }

    pub(crate) fn binding(&self) -> u32 {
        match self.config.key {
            Key::F6 => keysyms::KEY_F6,
            Key::F7 => keysyms::KEY_F7,
            Key::F8 => keysyms::KEY_F8,
            Key::F9 => keysyms::KEY_F9,
            Key::F10 => keysyms::KEY_F10,
        }
    }
    /// The evdev code of the key that starts Voice, while Voice is on.
    pub(crate) fn evdev_key(&self) -> Option<u32> {
        self.enabled()
            .then(|| 59 + self.binding() - keysyms::KEY_F1)
    }
    fn send(&mut self, body: Body) -> Result<(), ()> {
        let message = Message {
            turn: self.number,
            body,
        };
        self.protocol
            .as_mut()
            .ok_or(())?
            .on_core(&message)
            .map_err(|_| ())?;
        self.peer.as_mut().ok_or(())?.send(&message)
    }
    pub(crate) fn close(&mut self) {
        self.warm = None;
        self.microphone = false;
        if self.peer.is_some() {
            let _ = self.send(Body::Quit {});
            self.peer = None;
            if self.phase == Phase::Cancelling {
                // Once the channel is gone only the worker can confirm exit.
                self.phase = Phase::Reaping;
                self.deadline = None;
            }
        }
        self.protocol = None;
    }
    fn next_deadline(&self) -> Option<Instant> {
        [
            self.deadline,
            self.warm,
            self.stay_deadline(),
            self.card.as_ref().and_then(Card::deadline),
        ]
        .into_iter()
        .flatten()
        .min()
    }
}

/// Where words go when Claude answers.
const CLAUDE: &str = "Claude at api.anthropic.com. Anthropic bills your API key for each use";

type Read = (ConfigUpdate, bool, conversation::Settings);
type Config = (ConfigUpdate, bool, Option<conversation::Settings>);

fn read(cache: &mut Option<cfgwatch::Cached<Read>>, previous: Option<&VoiceConfig>) -> Config {
    let (mut update, local, memory) = cfgwatch::cached(cache, |doc| {
        let empty = serde_json::json!({});
        let doc = doc.unwrap_or(&empty);
        let update = VoiceConfig::read(Some(doc), previous);
        // A local-only policy pauses ChatGPT, but does not disable dictation.
        let local = update.valid
            || (doc["agent"]["localOnly"] == true
                && VoiceConfig::read(Some(&serde_json::json!({"voice": doc["voice"]})), previous)
                    .valid);
        (update, local, conversation::Settings::read(doc))
    });
    let readable = !cfgwatch::read_failed();
    update.valid &= readable;
    (update, local && readable, readable.then_some(memory))
}

pub(crate) fn monotonic_ns() -> Result<u64, ()> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes one timespec to a valid pointer.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
        return Err(());
    }
    Ok((ts.tv_sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(ts.tv_nsec as u64))
}

impl WorkspaceCore {
    /// While the key is held, the card shows that Voice listens, as without
    /// screen tasks. The pill shows the work that follows.
    fn voice_card_hidden(&self) -> bool {
        self.live.connected()
            && !self.sheet_talking()
            && (self.voice.phase.active() && !self.voice.phase.held()
                || self.voice.pill_result.is_some()
                || self.voice.staying()
                    && self
                        .voice
                        .card
                        .as_ref()
                        .is_none_or(|c| c.folded || c.answer.is_none()))
    }

    /// The label of a conversation stays next to the pill, because it has the
    /// microphone's own controls. After the end it stays until the microphone
    /// is closed.
    fn voice_label_stays(&self) -> bool {
        self.voice.staying()
            || self.voice.microphone() && self.voice.card.as_ref().is_some_and(|c| c.stay)
    }

    /// Whether Voice's own label or card is on a screen now. Then only it says
    /// that Voice listens.
    pub(crate) fn voice_label_shown(&self) -> bool {
        let card = self.voice.card.as_ref();
        card.is_some_and(|c| self.space.outputs().any(|o| c.must_show(o)))
            && (self.voice_label_stays() || !self.voice_card_hidden())
    }

    /// No key, no label and no answer. Only a task can still be there.
    pub(crate) fn voice_silent(&self) -> bool {
        self.voice.phase == Phase::Idle && !self.voice.staying()
    }

    pub(crate) fn live_helper_pid(&self) -> Option<std::sync::Arc<std::sync::atomic::AtomicU32>> {
        Some(self.voice.peer.as_ref()?.pid())
    }

    pub(crate) fn live_peer(&self) -> bool {
        self.voice.peer.is_some() && self.voice.enabled() && !self.sheet_talking()
    }

    /// Who gets pictures of the screen. None only if they stay on this computer.
    pub(crate) fn live_company(&self) -> Option<&'static str> {
        match self.voice.config.screen_reader() {
            Some(By::Local) => None,
            Some(By::Chatgpt) => Some("OpenAI"),
            Some(By::Claude) => Some("Anthropic"),
            None => Some("an unknown service"),
        }
    }
    /// The short answer on the pill, and who got the request.
    pub(crate) fn pill_answer(&self) -> Option<(&str, &'static str)> {
        let text = self.voice.pill_result.as_deref()?;
        let card = self.voice.card.as_ref()?;
        (!text.is_empty()).then(|| (text, card.receiver(&self.voice.config)))
    }
    pub(crate) fn live_authorized_tool(&self, tool: &voice_protocol::Tool) -> bool {
        self.voice.card.as_ref().is_some_and(|c| {
            !c.interrupted
                && !c.stale
                && !matches!(
                    tool.clone()
                        .for_desktop(self.voice.config.format, &c.transcript),
                    voice_protocol::Tool::Unavailable { .. }
                )
        })
    }

    pub(crate) fn live_recipient(&self) -> String {
        match self.voice.config.screen_reader() {
            Some(By::Local) => format!("the local model server at {}", self.voice.config.base_url),
            Some(By::Chatgpt) => "ChatGPT at api.openai.com".into(),
            Some(By::Claude) => {
                "Anthropic at api.anthropic.com for Claude, and each step uses your API key".into()
            }
            None => "an unknown service".into(),
        }
    }

    pub(crate) fn close_live_peer(&mut self) {
        // With the microphone off and nothing to do, a conversation needs no
        // process. Only its label stays, to turn the microphone on again.
        if !self.voice.muted() || self.voice.phase != Phase::Muted {
            self.cancel_voice();
        }
        self.voice.close();
    }

    pub(crate) fn reload_voice(&mut self) {
        let (update, local, memory) = read(&mut self.voice.cache, Some(&self.voice.config));
        self.voice.conversation.configure(memory);
        let valid = if self.sheet_talking() {
            local
        } else {
            update.valid
        };
        let mut less = self.voice.config.clone();
        less.everything = false;
        if valid && self.voice.config.everything && update.config == less {
            // Fewer sentences count from now on, also in a conversation.
            self.voice.config = less;
            self.stay_again();
        }
        if update.config != self.voice.config || !valid {
            self.cancel_voice();
            self.voice.close();
        }
        self.voice.dictation_valid = local;
        self.voice.config = update.config;
        self.voice.valid = update.valid;
        self.publish_stay();
    }

    /// Screen tasks are on now. A recording or a conversation began without
    /// them and ends. The next one asks if the user never agreed to them.
    pub(crate) fn voice_gets_eyes(&mut self) {
        if self.voice.config.screen_reader().is_some() {
            self.cancel_voice();
            self.voice.close();
        }
    }

    /// What the user has to agree to with the settings of now. Another model
    /// at the same place, another microphone or another account is the choice
    /// of the user and needs no question.
    fn voice_needs(&self) -> Vec<(String, Gets)> {
        let config = &self.voice.config;
        let place = |by| match by {
            By::Local => config.base_url.clone(),
            By::Chatgpt => "api.openai.com".into(),
            By::Claude => "api.anthropic.com".into(),
        };
        let mut needs = vec![(place(config.reader()), Gets::Requests)];
        if config.everything {
            needs.push((place(config.reader()), Gets::Everything));
        }
        let eyes = config.screen_reader().filter(|_| self.live.enabled());
        needs.extend(eyes.map(|by| (place(by), Gets::Screen)));
        needs
    }

    /// The screen switches that would let a model work on the screen.
    fn screen_off(&self) -> plan::Off {
        let model = self.voice.config.screen_reader().is_some();
        let (see, apps) = self.live.real_screen();
        plan::Off {
            see: model && !see,
            apps: model && !apps,
        }
    }

    fn voice_approved(&self) -> bool {
        let needs = self.voice_needs();
        needs.iter().all(|n| self.voice.agreed.contains(n))
    }

    #[cfg(test)]
    fn say_yes(&mut self) {
        let needs = self.voice_needs();
        self.voice.agreed.extend(needs);
    }

    pub(crate) fn voice_session(&mut self, active: bool) {
        self.voice.inactive = !active;
        if !active {
            self.stop_live();
            self.close_magic();
            self.cancel_voice();
            self.voice.close();
            // The release may still arrive on resume. A fresh press instead
            // retires that debt if the device released on another VT.
            self.voice.input.down.clear();
            self.voice.input.buttons.clear();
            self.voice.input.taps = Default::default();
        }
    }

    pub(crate) fn voice_lock(&mut self) {
        self.voice.choices = None;
        self.stop_live();
        self.cancel_voice();
        self.voice.close();
        // Lock routing owns held keys and buttons until they are released.
        self.voice.input = Input::default();
    }

    pub(crate) fn voice_device_removed(&mut self, device: &str) {
        let input = &self.voice.input;
        let attending = input.attending.is_some();
        // Its key or button will never come up.
        let mut held = input.key.iter().chain(&input.buttons);
        let held = held.any(|p| p.0 == device);
        self.voice.input.remove(device);
        if !self.voice.staying() {
            if held {
                self.cancel_voice();
            }
        } else if attending && self.voice.input.attending.is_none() {
            self.settle_stay();
        }
    }

    fn voice_eligible(&self) -> bool {
        // Holding the sheet's microphone button grabs the pointer.
        (self.voice.sheet.is_some() || self.seat.get_pointer().is_some_and(|p| !p.is_grabbed()))
            && self
                .seat
                .get_keyboard()
                .is_some_and(|k| !k.is_grabbed() || self.freeze_grab && self.live_viewer())
            && self.voice_waiting()
    }

    /// The host can synthesize both a nested shortcut and consent.
    fn voice_session_trusted(&self) -> bool {
        self.udev
            .as_ref()
            .map_or(self.voice.allow_nested, |u| u.session.is_active())
    }

    /// A turn that no longer listens survives a click, drag or menu in an
    /// app. `interrupted` keeps its action from running afterwards.
    fn voice_waiting(&self) -> bool {
        let eligible = if let Some(turn) = self.voice.sheet {
            self.voice.dictation_valid
                && self.voice.config.enabled
                && !self.voice.inactive
                && self.owns_sheet(turn.pid)
        } else {
            self.voice.enabled() && self.focused_layer.is_none() && !self.magic.sheet_open()
        };
        eligible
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
            && !self.overview_render_active()
            && self.ws_slide.is_none()
            && self.on_demand_layer.is_none()
            && !self.rio_interaction_active()
            && self.space.outputs().next().is_some()
    }

    /// Remember the time of the next key event for `voice_key`.
    pub(crate) fn voice_key_time(&mut self, event_usec: u64) {
        self.voice.input.at = monotonic_ns().ok().and_then(|now| {
            let late = (now / 1000).checked_sub(event_usec)?;
            Instant::now().checked_sub(Duration::from_micros(late.min(2_000_000)))
        });
    }

    /// Look at every key event before a dialog, the overview, an app or a
    /// screen task gets it. Two quick taps must work everywhere, and one tap
    /// must end a conversation everywhere. `taken` means that an app asked for
    /// all shortcuts. True keeps the key away from everybody else.
    pub(crate) fn voice_key_first(
        &mut self,
        physical: &Physical,
        sym: u32,
        mods: &ModifiersState,
        pressed: bool,
        taken: bool,
    ) -> Option<KeyAction> {
        let now = self.voice.input.at.unwrap_or_else(Instant::now);
        if !pressed {
            self.voice.input.taps.release(physical, now);
            return None;
        }
        // Ctrl+F8 and the like belong to others.
        if !self.voice.enabled() || self.voice.binding() != sym || !plain(mods) {
            self.voice.input.taps.other();
            return None;
        }
        let busy = self.voice_busy();
        let input = &mut self.voice.input;
        if input.taps.down(physical) && input.owns(physical.1) {
            // A nested session repeats a key that is down.
            return Some(KeyAction::None);
        }
        let second = input.taps.press(physical, now);
        if second && (!taken || busy || self.voice.phase != Phase::Idle || self.live.connected()) {
            let input = &mut self.voice.input;
            input.down.insert(physical.clone());
            input.key = None;
            input.attending = None;
            input.escape.insert(physical.clone());
            self.pending_super_overview = false;
            return Some(KeyAction::StopAll);
        }
        input.taps.busy = busy;
        if self.voice.staying() && !self.sheet_talking() {
            let draws = self.voice.input.buttons.is_empty()
                && self.swallowed_buttons.is_empty()
                && self.voice_eligible();
            let input = &mut self.voice.input;
            input.draws = draws;
            input.down.insert(physical.clone());
            input.escape.remove(physical);
            input.key = None;
            input.attending = Some((physical.clone(), now));
            self.pending_super_overview = false;
            return Some(KeyAction::Attend);
        }
        None
    }

    pub(crate) fn voice_key(
        &mut self,
        physical: &Physical,
        sym: u32,
        mods: &ModifiersState,
        pressed: bool,
        modifier: bool,
    ) -> (bool, KeyAction) {
        let input = &mut self.voice.input;
        let repeat = if pressed {
            !input.down.insert(physical.clone())
        } else {
            input.down.remove(physical);
            false
        };
        if pressed && !repeat {
            // It came up while another session had the keyboard.
            input.key.take_if(|k| k == physical);
            input.attending.take_if(|(k, _)| k == physical);
            input.escape.remove(physical);
        }
        let input = &mut self.voice.input;
        if let Some((_, since)) = input.attending.take_if(|(p, _)| p == physical) {
            if pressed {
                input.attending = Some((physical.clone(), since));
                return (true, KeyAction::None);
            }
            return (
                true,
                if input.taps.short {
                    KeyAction::EndStay
                } else {
                    KeyAction::Settle
                },
            );
        }
        // A slow frame between press and release must not turn a tap into a hold.
        let elapsed = if input.taps.short {
            Duration::ZERO
        } else {
            self.voice.pressed.elapsed().max(stay::TAP)
        };
        if let Some(action) = input.owned(physical, pressed, self.voice.phase, elapsed) {
            return (true, action);
        }
        if !pressed
            || repeat
            || self.prompt_child.is_some()
            || self.pending_modal.is_some()
            || self.modal.is_some()
        {
            return (false, KeyAction::None);
        }
        // While only the label shows, Escape belongs to the app.
        if sym == keysyms::KEY_Escape && self.voice.card.is_some() && !self.voice.folded() {
            self.voice.input.escape.insert(physical.clone());
            self.pending_super_overview = false;
            return (
                true,
                if self.voice.staying() {
                    KeyAction::EndStay
                } else {
                    KeyAction::Cancel
                },
            );
        }
        if self.voice.binding() == sym
            && (self.voice.phase.audio() || self.voice.phase.held())
            && !self.sheet_talking()
        {
            self.voice.input.escape.insert(physical.clone());
            return (true, KeyAction::None);
        }
        if self.magic.sheet_open() {
            return (false, KeyAction::None);
        }
        if self.voice.enabled()
            && self.voice.binding() == sym
            && plain(mods)
            && self.voice.input.key.is_none()
            && !self.voice.phase.audio()
        {
            let input = &self.voice.input;
            let hands = input.buttons.is_empty() && self.swallowed_buttons.is_empty();
            let start = hands && self.voice_eligible();
            if start || self.stay_allowed() {
                self.pending_super_overview = false;
                self.voice.input.key = Some(physical.clone());
                self.voice.input.late = !start;
                let action = if start {
                    KeyAction::Start
                } else {
                    KeyAction::None
                };
                return (true, action);
            }
        }
        let interaction = !modifier || mods.logo;
        if interaction {
            self.invalidate_voice_action();
        }
        let cancel = self.voice.phase.held() && !self.voice.staying() && interaction;
        (
            false,
            if cancel {
                KeyAction::Cancel
            } else {
                KeyAction::None
            },
        )
    }

    // Typing and clicks in another app leave answers alone. A late
    // command must not change the desktop after the user resumes work.
    fn invalidate_voice_action(&mut self) {
        if matches!(
            self.voice.phase,
            Phase::Stopping | Phase::Decoding | Phase::Submitted | Phase::Loading
        ) {
            if let Some(card) = self.voice.card.as_mut() {
                card.interrupted = true;
            }
        }
    }

    pub(crate) fn voice_key_action(&mut self, action: KeyAction, event_usec: u64) {
        self.voice.input.at = None;
        match action {
            KeyAction::None => return,
            KeyAction::Start => {
                self.start_voice();
            }
            // A shortcut with the same key, or a VT switch that ends the
            // conversation by itself.
            KeyAction::Cancel if self.voice.staying() => {}
            KeyAction::Cancel => {
                self.voice.choices = None;
                self.cancel_voice();
            }
            KeyAction::Tap => self.keep_voice(),
            KeyAction::TapLate => self.start_stay(),
            KeyAction::StopAll => self.stop_everything(),
            KeyAction::Attend if self.voice.muted() => {
                // A dialog keeps the microphone closed, whatever the key says.
                if self.stay_allowed() {
                    self.mute_stay(false, voice_protocol::MAX_ATTENTION);
                }
            }
            KeyAction::Attend => self.stay_attend(voice_protocol::MAX_ATTENTION),
            // The last words can start just after the key is up.
            KeyAction::Settle => self.settle_stay(),
            KeyAction::EndStay => self.end_stay(stay::QUIETLY),
            KeyAction::Consent => {
                self.clear_voice();
                if self.voice_eligible() {
                    self.ask_voice_consent(false);
                }
            }
            KeyAction::Stop => {
                // libinput and the helper both use CLOCK_MONOTONIC. Dispatch
                // can lag the physical release by several audio buffers.
                let stop = self.voice.protocol.as_ref().and_then(|turn| {
                    turn.stop_at(event_usec.checked_mul(1000)?, monotonic_ns().ok()?)
                });
                let Some(stop) = stop.filter(|_| self.voice_eligible()) else {
                    self.cancel_voice();
                    return;
                };
                let stopped = self.voice.send(stop);
                self.end_stroke();
                self.set_voice_phase(Phase::Stopping, Some(CLOSE));
                self.refresh_pointer_focus();
                if stopped.is_err() {
                    self.voice_failed(FAILED);
                }
            }
        }
        self.check_voice();
    }

    /// What the user agrees to, with the place where the words go.
    fn voice_consent(&self) -> String {
        let config = &self.voice.config;
        let eyes = self
            .live_company()
            .filter(|_| self.live.enabled() && config.screen_reader().is_some());
        let stays = if eyes.is_some() {
            "Audio stays here."
        } else {
            "Audio and drawings stay here."
        };
        // One model for everything starts on the first words.
        let early = if eyes.is_some() && !config.asks_first() {
            "While you speak, it may already go there. "
        } else {
            ""
        };
        let body = if self.sheet_talking() {
            "Magic Cursor transcribes speech on this computer. Recording stops when you release the button or key, click again, or press Escape, and after a while without words. Check the message before you send it. Press the microphone again after confirming.".to_string()
        } else {
            let place = match config.reader() {
                By::Chatgpt => "ChatGPT at api.openai.com using your ChatGPT plan".into(),
                By::Claude => CLAUDE.into(),
                By::Local => format!(
                    "the model server at {}. That server may forward it",
                    config.base_url
                ),
            };
            let counts = if config.everything {
                "While Voice is on, every sentence that anybody in the room says can go there."
            } else {
                "While Voice is on, only a sentence that starts with \"Workspace\", or what anybody says \
                 right after the key or a click and in the 30 seconds after an answer can go there. \
                 Everything else is dropped here."
            };
            format!(
                "Tap {:?} to turn Voice on or off. Tap twice to stop everything. Hold to ask once. \
                 Voice also turns off after {} quiet minutes and when the screen locks.\n\n\
                 Speech is recognized on this computer. What you say while you hold the key can go to \
                 {place}. {early}{counts} {stays} Voice can open apps, close or arrange windows \
                 and change settings.",
                config.key, config.quiet_minutes
            )
        };
        if self.sheet_talking() {
            body
        } else {
            let also = eyes.map_or_else(String::new, |eyes| {
                let who = if config.asks_first() {
                    format!("Claude only works on a request that needs the screen or a web search. Then {eyes} gets your words with each step,")
                } else {
                    format!("For each step {eyes} gets your words")
                };
                format!("\n\nScreen tasks are on. {who} and a picture of the screen that Voice works on, with your drawings.")
            });
            body + &also + &self.voice.conversation.notice()
        }
    }

    /// One question for both ways to talk. `stay` turns Voice on after a yes.
    fn ask_voice_consent(&mut self, stay: bool) {
        let (tx, rx) = async_channel::bounded(1);
        let owner = tx.downgrade();
        let body = self.voice_consent();
        self.spawn_prompt(
            "Allow microphone access for this login?",
            &body,
            tx,
            crate::bus::PromptMode::Confirm,
            true,
        );
        self.voice.decision = Some(Decision {
            about: self.voice_needs(),
            owner,
            result: rx,
            answer: None,
        });
        self.voice.stay_asking = stay && !self.sheet_talking();
        self.set_voice_phase(Phase::Prompt, Some(Duration::from_secs(120)));
    }

    fn start_voice(&mut self) {
        if !self.voice_eligible() {
            return;
        }
        self.reset_magic();
        if self.voice.phase.active() {
            let _ = self.voice.send(Body::Cancel {});
            self.voice.close();
        }
        if !self.sheet_talking() {
            self.clear_voice();
            self.voice.conversation.close();
            self.voice.conversation.open();
        }
        let Some(card) = Card::new(self) else {
            self.clear_voice();
            return;
        };
        crate::usage::count("voice");
        self.voice.card = Some(card);
        self.voice.number = self.voice.number.wrapping_add(1);
        self.voice.pressed = Instant::now();
        self.voice.warm = None;
        if !self.sheet_talking() && !self.voice_approved() {
            self.set_voice_phase(Phase::Setup, Some(HOLD));
        } else {
            if !self.sheet_talking() {
                crate::appsearch::prewarm();
                self.voice.snapshot = Some(tools::Snapshot::capture(self));
            }
            self.set_voice_phase(Phase::Starting, Some(Duration::from_secs(2)));
            if !self.connect_voice() {
                return;
            }
            if !self.sheet_talking() {
                self.live_voice_started();
            }
            self.voice.protocol = Some(Turn::new(self.voice.number));
            let config = self.voice.config.clone();
            let begin = if self.sheet_talking() {
                Body::BeginLocal { config }
            } else {
                Body::Begin { config, stay: None }
            };
            if self.voice.send(begin).is_err() {
                self.voice_failed(FAILED);
                return;
            }
        }
        self.resize_hint = None;
        self.refresh_pointer_focus();
    }

    /// Start the voice process unless it still runs. False after a failure
    /// that is already on the card.
    fn connect_voice(&mut self) -> bool {
        if self.voice.peer.is_some() {
            return true;
        }
        let Some(path) = child::path() else {
            self.voice_failed("The Voice program is missing. Install Workspace again.");
            return false;
        };
        let config = &self.voice.config;
        // The log has the numbers that a service gives to its errors.
        let service = !self.sheet_talking()
            && (config.reader() != By::Local || config.screen_reader() != Some(By::Local));
        let live = self.live.enabled() && !self.sheet_talking() && config.screen_reader().is_some();
        let Ok((peer, rx, socket)) = child::Peer::spawn(path, service, live) else {
            self.voice_failed(FAILED);
            return false;
        };
        let id = self.voice.number;
        self.voice.connection = id;
        if self
            .loop_handle
            .insert_source(rx, move |event, _, data| {
                let state = &mut data.state;
                if state.voice.connection != id {
                    return;
                }
                match event {
                    Event::Msg(delivery) => {
                        if let Some(message) = delivery.take() {
                            state.voice_message(message)
                        }
                    }
                    Event::Closed => state.voice_closed(),
                }
            })
            .is_err()
        {
            self.voice_failed(FAILED);
            return false;
        }
        self.voice.peer = Some(peer);
        if let Some(socket) = socket {
            self.connect_live(socket);
        }
        true
    }

    /// Whether this request goes to the model for the screen. If another model
    /// answers, that one only takes some.
    fn screen_takes(&self) -> bool {
        let card = self.voice.card.as_ref();
        self.live.connected()
            && !card.is_some_and(|c| c.anyone)
            && (!self.voice.config.asks_first() || card.is_some_and(|c| c.screened.is_some()))
    }

    fn set_voice_phase(&mut self, phase: Phase, after: Option<Duration>) {
        if !phase.held() && !self.voice.held() {
            self.voice.input.drawing_buttons.clear();
        }
        self.voice.phase = phase;
        self.voice.deadline = after.map(|d| Instant::now() + d);
        let live = self.screen_takes();
        if let Some(card) = self.voice.card.as_mut() {
            card.live = live;
            card.update(&mut self.text_renderer, phase, &self.voice.config);
            self.queue_redraw();
        }
    }

    fn clear_voice(&mut self) {
        let restore = self.voice.held();
        self.end_sheet_turn("cancelled", "");
        self.voice.input.drawing_buttons.clear();
        self.voice.pill_result = None;
        self.voice.phase = Phase::Idle;
        self.voice.snapshot = None;
        self.voice.deadline = None;
        self.voice.error = None;
        if let Some(mut card) = self.voice.card.take() {
            self.voice.leaving = card.leave(Instant::now()).or(self.voice.leaving.take());
            self.queue_redraw();
        }
        if restore {
            self.refresh_pointer_focus();
        }
    }

    pub(crate) fn cancel_voice(&mut self) {
        self.voice.choices.take_if(|c| c.wipe);
        self.voice.stay = None;
        self.voice.conversation.close();
        self.voice.stay_asked = false;
        self.voice.farewell = None;
        self.stop_turn();
        self.publish_stay();
    }

    /// Something covers the desktop or the label did not reach a display. This
    /// ends a held key. A conversation closes the microphone and goes on once
    /// the label is back.
    pub(crate) fn interrupt_voice(&mut self) {
        if self.voice.staying() {
            self.stop_turn();
        } else {
            self.cancel_voice();
        }
    }

    /// Close the microphone and drop this turn. A conversation goes on as
    /// soon as nothing is in its way.
    fn stop_turn(&mut self) {
        if let Some(decision) = self.voice.decision.take() {
            self.cancel_prompt(&decision.owner);
        }
        if matches!(self.voice.phase, Phase::Cancelling | Phase::Reaping) {
            return;
        }
        if self.voice.microphone() {
            let restore = self.voice.held();
            self.voice.snapshot = None;
            let muted = self.voice.muted();
            if let Some(card) = self.voice.card.as_mut() {
                card.recalling = false;
                card.ink = ink::Ink::default();
                // Muting leaves an answer on the screen.
                if !muted || card.answer.is_none() {
                    card.clear_preview();
                }
            }
            // Both limits are the same promise: the voice process drops all
            // sound from now on. A busy machine closes the stream later, and
            // that must not end a conversation or its tasks.
            let limit = if self.voice.staying() || self.voice.farewell.is_some() {
                stay::CLOSE
            } else {
                CLOSE
            };
            self.set_voice_phase(Phase::Cancelling, Some(limit));
            if restore {
                self.refresh_pointer_focus();
            }
            if self.voice.peer.is_none() && self.voice.microphone {
                // It hung, and its process is about to end.
                self.set_voice_phase(Phase::Reaping, None);
            } else if self.voice.send(Body::Cancel {}).is_err() {
                self.voice_failed(FAILED);
            }
        } else {
            if self.voice.phase.active() {
                let _ = self.voice.send(Body::Cancel {});
                self.voice.close();
            }
            self.clear_voice();
        }
    }

    /// The model or the account failed. In a conversation the microphone is
    /// fine, so the next request can still work.
    fn voice_error(&mut self, error: impl Into<String>) {
        if !self.voice.staying() || !self.awaits_model() {
            self.voice_failed(error);
            return;
        }
        self.drop_question();
        if let Some(card) = self.voice.card.as_mut() {
            card.clear_preview();
            card.answer = Some(card::Answer::Failure);
        }
        self.voice_done(Some(error.into()), None);
    }

    /// An error takes the place of a question on the card. A click on the
    /// error must not hit an answer that nobody can see anymore.
    fn drop_question(&mut self) {
        self.voice.choices = None;
        if let Some(card) = self.voice.card.as_mut() {
            // An answer that still comes would take the place of the error.
            card.recalling = false;
            card.rows.clear();
            card.title = None;
        }
    }

    fn voice_failed(&mut self, error: impl Into<String>) {
        self.drop_question();
        self.voice.stay = None;
        self.voice.farewell = None;
        // A process that hangs has no connection anymore, but it still runs.
        let wait = self.voice.microphone || self.voice.microphone() && self.voice.peer.is_some();
        let restore = self.voice.held();
        let about_request = self.awaits_model();
        self.voice.close();
        if let Some(card) = self.voice.card.as_mut() {
            card.clear_preview();
            card.forget_room();
            card.answer = Some(card::Answer::Failure);
            // The answer before says nothing about this error.
            card.model_replied &= about_request;
        }
        if wait {
            self.voice.error = Some(error.into());
            self.voice.snapshot = None;
            if let Some(card) = self.voice.card.as_mut() {
                card.ink = ink::Ink::default();
            }
            self.set_voice_phase(Phase::Reaping, None);
            if restore {
                self.refresh_pointer_focus();
            }
        } else {
            self.voice_done(Some(error.into()), None);
        }
    }

    /// The words are on their way to a model. At any other time the card can
    /// still show the answer before.
    fn awaits_model(&self) -> bool {
        matches!(self.voice.phase, Phase::Submitted | Phase::Loading)
    }

    /// The voice process is done with this request. The answer comes from the
    /// memory or from T3 Code.
    fn core_answers(&self) -> bool {
        self.awaits_model() && self.voice.card.as_ref().is_some_and(|c| c.recalling)
    }

    fn voice_closed(&mut self) {
        // Its limit is not for the next process.
        if let Some(stay) = self.voice.stay.as_mut() {
            stay.closing = None;
        }
        // It ended while it closed the microphone, or because it took too long
        // for that. The conversation goes on with a new process.
        let muting =
            self.voice.staying() && self.voice.protocol.as_ref().is_some_and(Turn::is_muting);
        self.voice.peer = None;
        self.voice.warm = None;
        self.voice.protocol = None;
        self.voice.microphone = false;
        match self.voice.phase {
            Phase::Cancelling => self.voice_farewell_card(),
            Phase::Staying if muting => self.stay_muted(),
            Phase::Staying => self.voice_failed(FAILED),
            Phase::Muted if self.voice.staying() => self.stay_muted(),
            Phase::Reaping => match self.voice.error.take() {
                None if self.voice.staying() || self.voice.farewell.is_some() => {
                    self.voice_farewell_card()
                }
                error => self.voice_done(error, None),
            },
            _ if self.core_answers() => {}
            Phase::Submitted | Phase::Loading if muting => self.voice_error(FAILED),
            phase if phase.active() && phase != Phase::Setup => self.voice_failed(FAILED),
            _ => {}
        }
    }

    /// The microphone is closed. Say why, if the user should know.
    fn voice_farewell_card(&mut self) {
        if !self.voice.staying() {
            // Closing the label closes everything, unless a task still runs.
            self.rest_live();
        }
        match self.voice.farewell.take() {
            _ if self.voice.muted() => self.stay_rest(),
            Some(text) if text == stay::STOPPED_ALL => self.say_stopped(),
            Some(text) if !self.voice.staying() && text != stay::QUIETLY => {
                if let Some(card) = self.voice.card.as_mut() {
                    card.note(text.clone());
                }
                self.voice_done(Some(text), None);
            }
            _ => self.clear_voice(),
        }
    }

    fn voice_done(&mut self, text: Option<String>, mark: Option<u32>) {
        self.voice.snapshot = None;
        if self.voice.peer.is_some() {
            if self.live.connected() {
                self.live.turn_finished();
                self.voice.warm = None;
            } else if self.voice.staying() {
                self.voice.warm = None;
            } else if self.voice.config.warm_seconds == 0 {
                self.voice.close();
            } else {
                self.voice.warm = Some(
                    Instant::now() + Duration::from_secs(self.voice.config.warm_seconds.into()),
                );
            }
        }
        if self.sheet_talking() {
            self.end_sheet_turn(
                "error",
                text.as_deref().unwrap_or("I heard nothing. Try again."),
            );
            self.clear_voice();
            return;
        }
        let Some(text) = text else {
            self.clear_voice();
            return;
        };
        let said = self.voice.card.as_mut().and_then(|c| c.said.take());
        if let (Some(card), Some(said)) = (self.voice.card.as_ref(), said) {
            // An answer about the screen can be the text of a page.
            let live = self.screen_takes();
            let by = (card.reading() && card.model_replied && !live).then(|| self.voice.reader());
            // A model that says "I forgot it" must not be quoted later.
            let claim = text.ends_with(conversation::NOTHING);
            // Nobody knows yet how the setting went.
            let waits = text == tools::WAITING;
            let answer = if live || claim || waits { "" } else { &text };
            if !stay::steers(&card.transcript) {
                self.voice
                    .conversation
                    .add(&card.transcript, answer, by, said);
            }
        }
        // Keep marked windows and longer, selectable answers in the card.
        let choosing = self.voice.card.as_ref().is_some_and(|c| !c.rows.is_empty());
        let fits = self.live.connected()
            && mark.is_none()
            && !choosing
            && !text.contains(char::is_control)
            && self.voice.card.as_ref().is_some_and(|c| {
                c.screens.iter().all(|s| {
                    let width = self.work_area_for(&s.output.name()).rect.size.w;
                    text.chars().count() * 16 + 112 <= width.min(520) as usize
                })
            });
        self.voice.pill_result = fits.then(|| text.clone());
        let restore = self.voice.held();
        let over = !self.voice.staying();
        if let Some(card) = self.voice.card.as_mut().filter(|c| !c.noted()) {
            if over && card.stay {
                // The conversation is over. Its label would hide the reason.
                (card.stay, card.folded) = (false, false);
            }
            if !card.reading() {
                card.clear_preview();
            }
            card.mark = mark;
            card.answer.get_or_insert(card::Answer::Failure);
            card.text_now(text);
        }
        if self.voice.staying() {
            self.stay_answered();
            return;
        }
        let card = self.voice.card.as_ref();
        let reading = card.is_some_and(Card::reading);
        let waits = card.is_some_and(|c| c.words == tools::WAITING);
        self.set_voice_phase(
            Phase::Done,
            if choosing {
                Some(CHOICE_TIME)
            } else if waits {
                Some(tools::WAITING_TIME)
            } else {
                (!reading || fits).then_some(RESULT_TIME)
            },
        );
        if restore {
            self.refresh_pointer_focus();
        }
    }

    /// A setting changed, or did not. By now the card can be gone or show
    /// something newer.
    fn setting_changed(&mut self, id: Option<u64>, result: Result<String, &'static str>) {
        let card = self.voice.card.as_mut();
        let Some(card) = card.filter(|c| Some(c.id) == id && c.words == tools::WAITING) else {
            return;
        };
        if result.is_err() {
            card.answer = Some(card::Answer::Failure);
        }
        card.text_now(result.unwrap_or_else(Into::into));
        match self.voice.phase {
            Phase::Done => self.set_voice_phase(Phase::Done, Some(RESULT_TIME)),
            phase @ (Phase::Staying | Phase::Muted) => {
                let time = self.stay_reading_time();
                self.set_voice_phase(phase, Some(time));
            }
            // The microphone is opening again, with a time limit of its own.
            _ => self.queue_redraw(),
        }
    }

    pub(crate) fn voice_check_window_ids(&mut self, windows: &[crate::bus::WinRecord]) {
        let Some(card) = self.voice.card.as_mut() else {
            return;
        };
        if self.voice.snapshot.is_some() {
            card.windows_changed |= !self.shared.same_window_ids(windows);
        }
        let Some((app, before)) = card.launch.take() else {
            return;
        };
        let opened = windows
            .iter()
            .any(|w| !before.contains(&w.id) && tools::owns_window(self, &app, w));
        if let Some(card) = self.voice.card.as_mut() {
            if opened {
                card.text_now(format!("Opened {}.", tools::label(&app.name)));
            } else {
                card.launch = Some((app, before));
            }
        }
    }

    pub(crate) fn voice_focus_changed(&mut self) {
        let Some(card) = self.voice.card.as_mut() else {
            return;
        };
        card.stale = true;
        if card.mark.take().is_some() {
            self.queue_redraw();
        }
    }

    fn local_partial(&mut self, text: String) {
        let pointing = self.voice.card.as_ref().is_some_and(|card| {
            !card.stale && voice_protocol::commands::stable_pointing(&card.words, &text)
        });
        let target = self
            .voice
            .snapshot
            .as_ref()
            .filter(|s| pointing && **s == tools::Snapshot::capture(self))
            .and_then(|s| s.focus)
            .filter(|id| self.can_mark(*id));
        let Some(card) = self.voice.card.as_mut() else {
            return;
        };
        let redraw = card.mark != target || text.is_empty();
        card.mark = target;
        card.partial(text);
        if redraw {
            self.queue_redraw();
        }
        if self.voice.staying() {
            self.live_hears();
        }
    }

    fn can_mark(&self, id: u32) -> bool {
        self.window_by_id(id)
            .and_then(|(w, _)| self.space.element_geometry(&w))
            .is_some()
    }

    fn voice_result(&mut self, tool: voice_protocol::Tool, local: bool) {
        use voice_protocol::{commands, Tool};
        let off = self.screen_off();
        let Some(saved) = self.voice.snapshot.take() else {
            self.cancel_voice();
            return;
        };
        let Some(card) = self.voice.card.as_mut() else {
            return;
        };
        // The model for the screen answers on its own socket.
        card.model_replied = !local || card.screened.is_some();
        if let Some(settled) = card.settled.take() {
            self.voice_settled(&saved, settled);
            return;
        }
        let pointing = commands::pointing(&card.transcript);
        let close = matches!(
            tool,
            Tool::FocusedWindow {
                action: voice_protocol::WindowAction::Close
            }
        );
        // The helper acknowledges a handoff on the voice socket. Its task
        // status and actual answer arrive separately on the live socket.
        if local && self.live.connected() {
            if let Tool::Reply { mut text, .. } = tool {
                if text == "Working on it." {
                    text.clear();
                }
                // Tasks have a memory of their own, and can say "done" too.
                if voice_protocol::claim::request(&card.transcript, true) {
                    text += conversation::NOTHING;
                    text = text.trim_start().into();
                    card.answer = Some(card::Answer::Question);
                }
                self.voice_done(Some(text), None);
                return;
            }
        }
        if matches!(tool, Tool::Reply { .. }) && !card.answerable() {
            let hint = card.name_error.take();
            let text = hint.unwrap_or_else(|| plan::cannot(&card.transcript, off));
            self.voice_done(Some(text), None);
            return;
        }
        let tool = if matches!(tool, Tool::Reply { .. }) {
            tool
        } else {
            tool.for_desktop(self.voice.config.format, &card.transcript)
        };
        // The end of the session is the end of all work in it.
        if card.anyone && matches!(tool, Tool::EndSession { .. }) {
            self.voice_done(Some(address::NAME_FIRST.into()), None);
            return;
        }
        if matches!(tool, Tool::Unavailable {}) {
            let hint = card
                .name_error
                .take()
                .or_else(|| close.then(|| r#"Say "close this window"."#.into()))
                .unwrap_or_else(|| plan::cannot(&card.transcript, off));
            self.voice_done(Some(hint), None);
            return;
        }
        if let Tool::Reply { text, .. } = tool {
            let text = match card.answer_text(text, self.overview.dark) {
                Some(text) => {
                    card.answer = Some(card::Answer::Question);
                    text
                }
                // The model wanted an action or denied having any.
                None => {
                    card.answer = None;
                    plan::cannot(&card.transcript, off)
                }
            };
            self.voice_done(Some(text), None);
            return;
        }
        if card.interrupted {
            self.voice_done(Some("Nothing changed.".into()), None);
            return;
        }
        if self.stay_covered() {
            self.voice_done(Some(stay::COVERED.into()), None);
            return;
        }
        let Some(card) = self.voice.card.as_mut() else {
            return;
        };
        card.answer = Some(if local {
            card::Answer::Local
        } else {
            card::Answer::Model
        });
        let result = if pointing && local && matches!(tool, Tool::WorkspaceInfo {}) {
            if card.stale || saved != tools::Snapshot::capture(self) {
                Err("The window changed, so please try again.")
            } else if let Some(id) = saved.focus.filter(|id| self.can_mark(*id)) {
                Ok((
                    format!("This window is on workspace {}.", saved.active + 1),
                    Some(id),
                ))
            } else {
                Err("Select a window and try again.")
            }
        } else {
            tools::dispatch(self, &saved, tool)
        };
        let (text, mark) = result.unwrap_or_else(|e| {
            if let Some(card) = self.voice.card.as_mut() {
                card.answer = Some(card::Answer::Failure);
            }
            (e.into(), None)
        });
        self.voice_done(Some(text), mark);
    }

    /// Finish a request that Core understood without the helper.
    fn voice_settled(&mut self, saved: &tools::Snapshot, settled: plan::Settled) {
        use plan::Settled;
        let staying = self.voice.staying();
        let Some(card) = self.voice.card.as_mut() else {
            return;
        };
        card.answer = Some(card::Answer::Local);
        let acts = !matches!(
            settled,
            Settled::Say(_) | Settled::Choose(_) | Settled::Help | Settled::Memory
        );
        if card.interrupted && acts {
            self.voice_done(Some("Nothing changed.".into()), None);
            return;
        }
        if acts && self.stay_covered() {
            self.voice_done(Some(stay::COVERED.into()), None);
            return;
        }
        let Some(card) = self.voice.card.as_mut() else {
            return;
        };
        let result = match settled {
            Settled::Say(text) => Ok(text),
            Settled::Help => {
                card.answer = Some(card::Answer::Question);
                card.title = Some("What you can say");
                Ok(plan::help())
            }
            Settled::Memory => {
                card.answer = Some(card::Answer::Question);
                // No model saw this, so the label must not name one.
                card.title = (!staying).then_some("On this computer");
                card.recalling = true;
                match card.recalled.take() {
                    Some(reply) => Ok(self.show_reply(reply)),
                    // The disk is slower than the voice process.
                    None => return,
                }
            }
            Settled::Choose(choices) => {
                card.rows = choices
                    .apps
                    .iter()
                    .map(|(label, _)| label.clone())
                    .collect();
                card.title = Some(if card.rows.len() == 1 {
                    "Click it or say \"yes\""
                } else {
                    "Click one or say \"the first one\""
                });
                let text = card.choice_text();
                self.voice.choices = Some(choices);
                Ok(text)
            }
            Settled::Thread(thread) => {
                card.recalling = true;
                let id = card.id;
                if self.open_thread(id, thread) {
                    return;
                }
                if let Some(card) = self.voice.card.as_mut() {
                    card.recalling = false;
                }
                Err(thread::FAILED)
            }
            Settled::Start(app, new) => self.start_spoken(&app, new),
            Settled::Do(tool) => tools::dispatch(self, saved, tool).map(|(text, _)| text),
        };
        self.voice_spoken(result);
    }

    /// Ask the memory for something. The answer comes back once the file has
    /// changed, so "I forgot this" is always true.
    fn ask_memory(
        &mut self,
        ask: impl FnOnce(&mut conversation::Conversation, By, conversation::Answer),
    ) {
        let (tx, rx) = calloop::channel::channel();
        let card = self.voice.card.as_ref().map(|c| c.id);
        let source = self.loop_handle.insert_source(rx, move |event, _, data| {
            if let Event::Msg(reply) = event {
                data.state.recalled(card, reply);
            }
        });
        if source.is_err() {
            return;
        }
        let answer = Box::new(move |reply| {
            let _ = tx.send(reply);
        });
        let reader = self.voice.reader();
        ask(&mut self.voice.conversation, reader, answer);
    }

    fn recalled(&mut self, id: Option<u64>, reply: conversation::Reply) {
        let Some(card) = self.voice.card.as_mut().filter(|c| Some(c.id) == id) else {
            return;
        };
        if std::mem::take(&mut card.recalling) {
            let text = self.show_reply(reply);
            self.voice_spoken(Ok(text));
        } else {
            card.recalled = Some(reply);
        }
    }

    /// The words of the card, with what the user can do about them.
    fn show_reply(&mut self, reply: conversation::Reply) -> String {
        use conversation::Next;
        let tasks = self.live_remembers();
        let staying = self.voice.staying();
        let Some(card) = self.voice.card.as_mut() else {
            return String::new();
        };
        card.recalling = false;
        let what = match reply.next {
            Next::Nothing => return reply.text,
            Next::Wipe(Some((0, 0))) if !tasks => return conversation::EMPTY.into(),
            Next::Wipe(what) => what,
            Next::Forgot(undo) => {
                card.undo = undo;
                let mut text = reply.text;
                if tasks {
                    text += "\u{2029}Tasks from this login can still know it. Say \"forget everything\" to clear them and the whole memory.";
                }
                return text;
            }
        };
        card.answer = Some(card::Answer::Local);
        card.rows = conversation::answers(tasks).map(Into::into).into();
        // With an open microphone anybody in the room can say "yes".
        card.title = Some(if staying {
            "Click one or say \"Workspace, yes\""
        } else {
            "Click one or say \"yes\""
        });
        self.voice.choices = Some(plan::Choices::wipe());
        card.question_text(&conversation::question(what))
    }

    /// The user said yes to the question on the card, or clicked it.
    fn wipe_memory(&mut self) {
        self.live_forget();
        self.ask_memory(|memory, _, answer| memory.wipe(answer));
    }

    /// A click on the card of the memory. No voice turn waits for it.
    fn memory_clicked(&mut self) {
        if let Some(card) = self.voice.card.as_mut() {
            card.answer = Some(card::Answer::Question);
            card.title = self.voice.stay.is_none().then_some("On this computer");
            card.recalling = true;
        }
    }

    /// The index may have changed since the list was shown. Start only an
    /// entry that is still in it.
    fn start_spoken(
        &mut self,
        app: &crate::appsearch::AppEntry,
        new: bool,
    ) -> Result<String, &'static str> {
        let entries = crate::appsearch::all_entries();
        let (_, app) = entries
            .iter()
            .find(|(_, a)| a.path == app.path)
            .ok_or("That app is no longer installed.")?;
        tools::start(self, app, new)
    }

    fn voice_spoken(&mut self, result: Result<String, &'static str>) {
        let text = result.unwrap_or_else(|e| {
            if let Some(card) = self.voice.card.as_mut() {
                card.answer = Some(card::Answer::Failure);
            }
            e.into()
        });
        self.voice_done(Some(text), None);
    }

    fn voice_message(&mut self, message: Message) {
        self.check_voice();
        let Some(turn) = self.voice.protocol.as_mut() else {
            return;
        };
        if turn.is_finished() && !turn.is_muting() {
            // A duplicate result cannot run twice or replace the observed outcome.
            self.voice.close();
            return;
        }
        if turn.is_cancelling() && !matches!(message.body, Body::Cancelled {}) {
            return;
        }
        if turn.on_helper(&message).is_err() {
            self.voice_failed(FAILED);
            return;
        }
        let local = matches!(message.body, Body::LocalResult(_));
        match message.body {
            // The microphone is open and its label is shown.
            Body::Ready {} if self.voice.phase == Phase::Staying && self.voice.microphone => {
                if monotonic_ns()
                    .and_then(|start_ns| self.voice.send(Body::Listen { start_ns }))
                    .is_err()
                {
                    self.voice_failed(FAILED);
                }
            }
            Body::Ready {} => {
                self.voice.phase = Phase::Ready;
                self.queue_redraw();
            }
            Body::Live {} if self.voice.staying() => self.stay_live(),
            Body::Attending { state } if self.voice.staying() => self.stay_attending(state),
            Body::Overheard { text } => self.stay_overheard(text),
            Body::Superseded {} if self.voice.staying() => self.stay_superseded(),
            Body::Muted {} if self.voice.staying() => self.stay_muted(),
            Body::Live {} => {
                self.set_voice_phase(Phase::Listening, None);
                self.voice.deadline = Some(self.voice.pressed + HOLD);
                if self.sheet_talking() {
                    self.sheet_listens_on();
                    self.sheet_update("listening", "");
                } else {
                    self.read_voice_text_scale();
                }
            }
            Body::Level { value } => {
                if matches!(self.voice.phase, Phase::Listening | Phase::Staying) {
                    if self.sheet_talking() {
                        self.sheet_update("level", value);
                    } else if let Some(card) = self.voice.card.as_mut() {
                        card.level(value);
                    }
                }
            }
            Body::Partial { text, .. } => {
                if matches!(self.voice.phase, Phase::Listening | Phase::Staying) {
                    if self.sheet_talking() {
                        self.sheet_listens_on();
                        self.sheet_update("partial", text);
                    } else {
                        self.local_partial(text);
                    }
                }
            }
            Body::Piece { text } => {
                if self.voice.phase == Phase::Listening {
                    self.sheet_listens_on();
                }
                if let Some(turn) = self.voice.sheet.as_mut() {
                    turn.spoke = true;
                }
                self.sheet_update("piece", text);
            }
            Body::Closed {} => {
                let wait = if self.sheet_talking() { 16 } else { 5 };
                self.set_voice_phase(Phase::Decoding, Some(Duration::from_secs(wait)))
            }
            Body::Cancelled {} => {
                let stayed = std::mem::take(&mut self.voice.microphone);
                if self.voice.staying() || self.voice.stay_asked || stayed && !self.live.rests()
                {
                    // Keep the speech model for the rest of the conversation,
                    // and the background tasks after it.
                } else {
                    self.rest_live();
                    self.voice.close();
                }
                self.voice_farewell_card();
            }
            Body::Silent {} if self.voice.sheet.is_some_and(|t| t.spoke) => {
                self.end_sheet_turn("final", "");
                self.voice_done(None, None);
            }
            Body::Silent {} => self.voice_done(Some("I didn't hear anything.".into()), None),

            Body::Transcript { text, .. } if self.sheet_talking() => {
                self.end_sheet_turn("final", &text);
                self.voice_done(None, None);
            }
            Body::Transcript { text, asked_ns, anyone } => {
                let staying = self.voice.staying();
                if staying && !self.stay_request(&text) {
                    return;
                }
                // Screen tasks don't hear about words that anybody can have
                // said. Only what stops them comes without the name.
                let open = !staying || anyone || self.live_sentence(&text, asked_ns);
                let live = self.live.connected();
                if let Some(card) = self.voice.card.as_mut() {
                    card.anyone = anyone;
                }
                let command = voice_protocol::commands::command(&text).is_some();
                use voice_protocol::recall::{Recall, Secret};
                let recall = voice_protocol::recall::recall(&text).filter(|r| {
                    // A task can delete a line, and "forget it" can stop one.
                    let other = live || command || staying && stay::steers(&text);
                    !(other && matches!(r, Recall::Unclear { screen: true, .. }))
                });
                // An answer to "forget everything?" comes first, because "yes,
                // forget everything" is one. Any other sentence takes the
                // question away, and then nothing is deleted.
                let agrees = self.voice.choices.as_ref().and_then(|c| c.agrees(&text));
                let recall = recall.filter(|_| agrees.is_none());
                // Nobody else in the room can change what Voice knows.
                let room = recall.is_some() && staying && asked_ns.is_none();
                let recall = recall.filter(|_| !room);
                let room_yes = agrees == Some(true) && staying && asked_ns.is_none();
                if !room_yes {
                    self.voice.choices.take_if(|c| c.wipe);
                }
                let secret = voice_protocol::recall::secret(&text) == Some(Secret::Given);
                let steered = if agrees == Some(false) {
                    Some(plan::Settled::Say("I deleted nothing.".into()))
                } else if recall.is_some() || agrees.is_some() && !room_yes {
                    Some(plan::Settled::Memory)
                } else if room || room_yes {
                    Some(plan::Settled::Say(address::NAME_FIRST.into()))
                } else if secret {
                    Some(plan::Settled::Say(SECRET.into()))
                } else if anyone && address::goes_on(&text) && !self.live.unfinished(true).is_empty() {
                    Some(plan::Settled::Say(address::NAME_FIRST.into()))
                } else if staying {
                    self.stay_steer(&text, open && !anyone)
                } else if live {
                    let steered = self.live_steer(&text);
                    steered.map(|say| plan::Settled::Say(say.into()))
                } else {
                    self.repeat(&text)
                };
                let Some(saved) = self.voice.snapshot.as_ref() else {
                    self.cancel_voice();
                    return;
                };
                let count = saved.ids.len() as u32;
                if !staying {
                    self.live_transcript(&text);
                }
                if let Some(recall) = recall {
                    self.ask_memory(|memory, reader, answer| memory.recall(recall, reader, answer));
                } else if agrees == Some(true) && !room_yes {
                    self.wipe_memory();
                }
                let mut free = false;
                let mut settled = None;
                let plan = match steered.map_or_else(|| plan::plan(self, &text), plan::Plan::Settled) {
                    plan::Plan::Ask(_) | plan::Plan::Answer
                        if !open && !command =>
                    {
                        let why = if asked_ns.is_some() { stay::HANDS_FIRST } else { address::NAME_FIRST };
                        plan::Plan::Settled(plan::Settled::Say(why.into()))
                    }
                    plan => plan,
                };
                let schema = match plan {
                    plan::Plan::Ask(schema) => schema,
                    plan::Plan::Answer => {
                        free = true;
                        Schema::ReplyOnly
                    }
                    plan::Plan::Settled(s) => {
                        settled = Some(s);
                        Schema::Settled
                    }
                };
                let settled_here = settled.is_some();
                if settled_here {
                    self.live_settled();
                }
                if let Some(card) = self.voice.card.as_mut() {
                    card.mark = None;
                    card.name_error = (schema == Schema::ResolveName).then(|| tools::NO_WINDOW.into());
                    card.free = free;
                    card.settled = settled;
                    card.screened = None;
                    card.transcript = text.clone();
                    // "Yes" and "no" are no requests.
                    card.said = agrees.is_none().then(voice_protocol::memory::clock);
                    card.text(text.clone());
                }
                self.set_voice_phase(Phase::Submitted, Some(LOADING_AFTER));
                // The model for the screen has its own list of tasks. A command
                // needs no context, so it does not travel.
                let context = if settled_here || self.screen_takes() || command {
                    vec![]
                } else {
                    self.voice.conversation.context(&text, self.voice.reader())
                };
                if context.into_iter().any(|e| self.voice.send(e).is_err()) {
                    self.voice_failed(FAILED);
                    return;
                }
                if self
                    .voice
                    .send(Body::Submit {
                        transcript: text,
                        schema,
                        workspace_count: count,
                    })
                    .is_err()
                {
                    self.voice_failed(FAILED);
                }
            }
            Body::Text { text } => {
                if let Some(card) = self.voice.card.as_mut() {
                    if card.answerable() && !card::shows_early(&text) {
                        card.held = text;
                    } else if card.answerable() {
                        let old = (card.desktop_answer, card.copied);
                        let Some(text) = card.answer_text(text, self.overview.dark) else {
                            return;
                        };
                        let first = !card.reading();
                        if first {
                            card.clear_preview();
                            card.answer = Some(card::Answer::Question);
                        }
                        card.text(text);
                        if first || old != (card.desktop_answer, card.copied) {
                            card.update(&mut self.text_renderer, self.voice.phase, &self.voice.config);
                        }
                    }
                }
            }
            Body::Screen { alone } => {
                if let Some(card) = self.voice.card.as_mut() {
                    card.screened = Some(alone);
                }
                // The time to answer starts again with the other model.
                self.set_voice_phase(Phase::Submitted, Some(LOADING_AFTER));
            }
            Body::Result(tool) | Body::LocalResult(tool) => {
                if !self.screen_takes() {
                    // No screen work follows, so none has permission to start.
                    self.live_settled();
                }
                self.voice_result(tool, local)
            }
            Body::MicrophoneError { reason, device } => {
                let text = microphone_error(reason, &device);
                // The voice process has closed it. In a conversation it would
                // only open it again to hear nothing.
                if reason == voice_protocol::MicrophoneProblem::Silence && !self.voice.staying() {
                    self.voice_done(Some(text), None);
                } else {
                    self.voice_failed(text);
                }
            }
            Body::Error { code } if self.voice.reader() == By::Claude && code.claude().is_some() => {
                self.voice_error(code.claude().unwrap_or(FAILED));
            }
            Body::Error { code: code @ (ErrorCode::ModelUnavailable | ErrorCode::ModelFailed | ErrorCode::NoRoom | ErrorCode::NoLocalModel) } => {
                let message = self.voice.card.as_mut().and_then(|card| card.name_error.take());
                self.voice_error(message.unwrap_or_else(|| match code {
                    ErrorCode::ModelUnavailable => "The model server does not answer. Check that it is running, then try again.",
                    ErrorCode::NoRoom => "Not enough graphics memory is free for a model. Close a game or another large app, or choose a smaller model in Settings > Voice and doodle.",
                    ErrorCode::NoLocalModel => "I found no installed model that I can use on this computer. Choose one in Settings > Voice and doodle.",
                    _ => "The model could not answer. Try again, or choose another one in Settings > Voice and doodle.",
                }.into()));
            }
            Body::Error { code: ErrorCode::TruncatedOutput | ErrorCode::Timeout | ErrorCode::MalformedOutput } if self.awaits_model() && self.voice.card.as_ref().is_some_and(|c| c.reading() || !c.held.is_empty()) => {
                let dark = self.overview.dark;
                let off = self.screen_off();
                let text = self.voice.card.as_mut().map(|c| {
                    let held = std::mem::take(&mut c.held);
                    let words = if c.reading() { Some(c.words.clone()) } else { c.answer_text(held, dark) };
                    match words {
                        Some(words) => {
                            c.answer = Some(card::Answer::Question);
                            let own = words.strip_suffix(conversation::NOTHING);
                            let end = if own.is_some() { conversation::NOTHING } else { "" };
                            let words = own.unwrap_or(&words);
                            format!("{words}…\u{2029}Answer cut short.{end}")
                        }
                        None => plan::cannot(&c.transcript, off),
                    }
                });
                self.voice_done(text, None);
            }
            Body::Error { code: ErrorCode::MalformedOutput | ErrorCode::EmptyOutput | ErrorCode::TruncatedOutput }
                if self.awaits_model() && self.voice.card.as_ref().is_some_and(|c| !c.transcript.is_empty() && !c.answerable()) =>
            {
                let off = self.screen_off();
                let text = self.voice.card.as_mut().map(|card| card.name_error.take().unwrap_or_else(|| plan::cannot(&card.transcript, off)));
                self.voice_done(text, None);
            }
            Body::Error { code } => self.voice_error(match code {
                ErrorCode::SpeechPackUnavailable => "Install the speech pack in Settings.",
                ErrorCode::MicrophoneUnavailable => "Voice can't use the system input. Connect a microphone or choose one in Settings > Voice and doodle.",
                ErrorCode::MicrophoneRenamed => "Your microphone may have a new name. Choose it again in Settings > Voice and doodle.",
                ErrorCode::DeviceLost | ErrorCode::NoAudioData => "Microphone stopped. Check the connection or choose another in Settings > Voice and doodle.",
                ErrorCode::AudioOverflow | ErrorCode::TranscriptionFailed => {
                    "Could not transcribe the recording."
                }
                ErrorCode::Timeout if self.voice.config.source == voice_protocol::Source::Chatgpt && matches!(self.voice.phase, Phase::Submitted | Phase::Loading) => "ChatGPT took too long to reply. Try again.",
                ErrorCode::Timeout => self.voice.phase.timeout_message(),
                ErrorCode::ToolsUnsupported => "This model can't run actions. Choose another model in Settings.",
                ErrorCode::Authentication if self.voice.config.source == voice_protocol::Source::Local => "This server needs a login. Choose a local server in Voice settings.",
                ErrorCode::Quota if self.voice.config.source == voice_protocol::Source::Local => "The server reached its limit. Try again later.",
                ErrorCode::Authentication => "Sign in with ChatGPT in Settings > Voice and doodle.",
                ErrorCode::SignInExpired => "Your ChatGPT sign-in expired. Sign in again in Voice and doodle.",
                ErrorCode::PlanUnavailable => "This account, workspace or region can't use a ChatGPT plan here.",
                ErrorCode::PermissionDenied => "Allow ChatGPT plan use in Settings > Voice and doodle.",
                ErrorCode::Keyring => "Unlock the login keyring or start a Secret Service keyring.",
                ErrorCode::AccountBusy => "Voice is updating your ChatGPT account. Try again shortly.",
                ErrorCode::Offline => "Can't reach OpenAI. Check your internet connection.",
                ErrorCode::Quota => "ChatGPT usage limit reached. Open Manage usage in Voice and doodle.",
                ErrorCode::ChatgptUnavailable => "OpenAI is unavailable. Try again later or check your model in Settings.",
                ErrorCode::MalformedOutput => "I couldn't understand the reply. Try another model.",
                ErrorCode::TruncatedOutput => "The reply was cut short. Try a shorter request.",
                ErrorCode::EmptyOutput => "The model gave no answer. Try asking again.",
                _ => FAILED,
            }),
            _ => self.voice_failed(FAILED),
        }
    }

    pub(crate) fn check_voice(&mut self) {
        self.check_turn();
        self.check_thread();
        self.publish_stay();
    }

    fn check_turn(&mut self) {
        if self.voice.phase == Phase::Idle
            && self.voice.stay.is_none()
            && !self.voice.stay_asked
            && self.voice.warm.is_none()
            && self.voice.timer.is_none()
        {
            return;
        }
        let now = Instant::now();
        if let Some(deadline) = self.voice.deadline.filter(|d| now >= *d) {
            match self.voice.phase {
                Phase::Stopping
                    if self
                        .voice
                        .peer
                        .as_ref()
                        .is_some_and(|p| p.closed_by(self.voice.number, deadline)) =>
                {
                    // The ordered channel still validates Closed and the turn.
                    // A failed enqueue closes the peer and fails this turn.
                    self.voice.deadline = None;
                }
                Phase::Ready => {
                    if let Some(card) = &self.voice.card {
                        for screen in card.screens.iter().filter(|s| card.must_show(&s.output)) {
                            if !card.shown.iter().any(|(out, _)| *out == screen.output) {
                                tracing::warn!(output = %screen.output.name(), "Voice indicator was not submitted");
                            }
                        }
                    }
                    if let Some(udev) = &self.udev {
                        for s in udev.backends.values().flat_map(|b| b.surfaces.values()) {
                            let card = self.voice.card.as_ref();
                            if card.is_some_and(|c| c.must_show(&s.output))
                                && s.shown_since.is_none_or(|t| t < self.voice.pressed)
                            {
                                tracing::warn!(output = %s.output.name(), "Voice indicator did not reach the display");
                            }
                        }
                    }
                    self.voice_failed(Phase::Ready.timeout_message());
                }
                Phase::Submitted => {
                    let remaining =
                        voice_protocol::MODEL_TIMEOUT + Duration::from_secs(2) - LOADING_AFTER;
                    self.set_voice_phase(Phase::Loading, Some(remaining));
                }
                Phase::Listening => {
                    if self.sheet_asks() {
                        return;
                    }
                    self.voice.deadline = None;
                    self.voice_key_action(
                        KeyAction::Stop,
                        monotonic_ns().unwrap_or_default() / 1000,
                    );
                    return;
                }
                Phase::Staying | Phase::Muted => self.fold_stay(),
                // Without its process nothing can listen, so go on from there.
                Phase::Cancelling if self.voice.staying() || self.voice.farewell.is_some() => {
                    self.voice.close()
                }
                Phase::Done | Phase::Prompt | Phase::Setup => self.cancel_voice(),
                _ => self.voice_failed(self.voice.phase.timeout_message()),
            }
        }
        if self.voice.warm.is_some_and(|d| now >= d) {
            self.voice.close();
        }
        if let Some(decision) = self.voice.decision.as_mut() {
            if decision.answer.is_none() {
                decision.answer = match decision.result.try_recv() {
                    Ok(choice) => Some(choice == "confirm" && self.modal_claimed),
                    Err(async_channel::TryRecvError::Closed) => Some(false),
                    _ => None,
                };
            }
            if let Some(approved) = decision.answer {
                self.reap_launchers();
                if self.prompt_child.is_none()
                    && self.modal.is_none()
                    && self.pending_modal.is_none()
                {
                    let about = self.voice.decision.take().map(|d| d.about);
                    if self.sheet_talking() {
                        self.voice.sheet_approved = approved && self.voice_eligible();
                        self.end_sheet_turn(
                            if self.voice.sheet_approved {
                                "ready"
                            } else {
                                "cancelled"
                            },
                            "",
                        );
                    } else if std::mem::take(&mut self.voice.stay_asking) {
                        let approved = approved && !self.locked() && self.voice_session_trusted();
                        if approved {
                            self.voice.agreed.extend(about.unwrap_or_default());
                            self.voice.stay = Some(stay::Stay::start());
                        } else {
                            self.voice.conversation.close();
                        }
                    } else if let Some(about) = about.filter(|_| approved && self.voice_eligible())
                    {
                        self.voice.agreed.extend(about);
                    }
                    self.clear_voice();
                    // Focus can return without a client commit. Publish the
                    // restored toplevel before another hold can target it.
                    self.refresh_windows_snapshot();
                }
            }
        }
        self.check_stay(now);
        let allowed = if matches!(
            self.voice.phase,
            Phase::Stopping | Phase::Decoding | Phase::Submitted | Phase::Loading
        ) {
            self.voice_waiting()
        } else {
            self.voice_eligible()
        };
        if self.voice.phase.active()
            && !self.voice.staying()
            && (!allowed
                || self
                    .voice
                    .card
                    .as_ref()
                    .is_none_or(|c| !c.same_screens(self)))
        {
            self.cancel_voice();
        }
        if self.voice.phase == Phase::Ready
            // On DRM a successful queue alone does not mean a flip completed.
            && self.voice.card.as_ref().is_some_and(|card| {
                let submitted = |o:&Output| card.shown.iter().find(|(out,_)|out==o).map(|(_,at)|*at);
                card.screens.iter().filter(|s| card.must_show(&s.output)).all(|s|submitted(&s.output).is_some())
                    && self.udev.as_ref().is_none_or(|udev| udev.backends.values()
                        .flat_map(|b| b.surfaces.values())
                        .filter(|s| card.must_show(&s.output))
                        .all(|s| submitted(&s.output).zip(s.shown_since).is_some_and(|(frame,shown)|shown>=frame)))
            })
        {
            // Give the helper time to close the stream and report a named error.
            self.set_voice_phase(
                Phase::Opening,
                Some(voice_protocol::MICROPHONE_STARTUP + Duration::from_secs(1)),
            );
            if monotonic_ns()
                .and_then(|start_ns| self.voice.send(Body::Listen { start_ns }))
                .is_err()
            {
                self.voice_failed(FAILED);
            }
        }
        if self.voice.phase == Phase::Done
            && self
                .voice
                .card
                .as_ref()
                .is_some_and(|c| !c.same_screens(self))
        {
            self.clear_voice();
        }
        let faded = |c: &Card| c.room.ended() && c.room.next(now, c.reduced).is_none();
        if self.voice.card.as_ref().is_some_and(faded) {
            self.stay_room_over();
        }
        if let Some(card) = self.voice.card.as_mut() {
            let moved = card.glide(now);
            if card.advance(now, self.voice.phase, self.voice.deadline) || moved {
                let output = card.output();
                self.queue_redraw_output(&output);
            }
        }
        self.shape_voice_text(now);
        let mut next = self.voice.next_deadline();
        // A pidfd may be unavailable. Recheck only during modal teardown.
        if self
            .voice
            .decision
            .as_ref()
            .is_some_and(|d| d.answer.is_some())
        {
            let retry = now + Duration::from_millis(25);
            let retry = self.voice.timer.as_ref().map_or(retry, |t| t.0.min(retry));
            next = next.map(|limit| limit.min(retry));
        }
        if self.voice.timer.as_ref().map(|t| t.0) == next {
            return;
        }
        if let Some((_, token)) = self.voice.timer.take() {
            self.loop_handle.remove(token);
        }
        if let Some(at) = next {
            match self
                .loop_handle
                .insert_source(Timer::from_deadline(at), |_, _, data| {
                    data.state.voice.timer = None;
                    data.state.check_voice();
                    TimeoutAction::Drop
                }) {
                Ok(token) => self.voice.timer = Some((at, token)),
                Err(_) => {
                    self.cancel_voice();
                    self.voice.close();
                }
            }
        }
    }

    pub(crate) fn voice_button(&mut self, device: String, button: u32, pressed: bool) -> bool {
        let pair = (device, button);
        if pressed {
            if self.voice.input.buttons.insert(pair.clone()) {
                self.voice.input.swallowed.remove(&pair);
            }
        } else {
            self.voice.input.buttons.remove(&pair);
            let pressed = &mut self.voice.input.pressed;
            if pressed.take_if(|(p, _)| *p == pair).is_some() {
                self.queue_redraw();
            }
            if self.voice.input.swallowed.remove(&pair) {
                if self.voice.input.drawing_buttons.remove(&pair) && !self.voice.input.drawing() {
                    self.end_stroke();
                }
                return true;
            }
        }
        if self.sheet_talking() {
            return false;
        }
        let hidden = self.voice_card_hidden();
        let held = self.voice.held();
        if self.voice.card.is_some()
            && (!hidden || self.voice.staying())
            && !self.locked()
            && self.modal.is_none()
        {
            let pos = self
                .seat
                .get_pointer()
                .map(|p| p.current_location().to_i32_floor());
            if let (Some(pos), Some(card)) = (pos, self.voice.card.as_mut()) {
                let staying = self.voice.stay.is_some();
                let hit = card.button_at(pos).filter(|_| pressed);
                // The label of a held key only takes a press on its button.
                let label = card.labels.iter().any(|r| r.contains(pos))
                    && (staying || hit.is_some_and(|(at, _)| at.is_some()));
                if let Some(hit) = hit.filter(|_| button == 0x110 && (label || !hidden)) {
                    card.over = Some(hit);
                    self.voice.input.pressed = Some((pair.clone(), hit.1));
                    self.voice.input.swallowed.insert(pair);
                    self.press_voice(hit.1);
                    return true;
                }
                if label && pressed {
                    self.voice.input.swallowed.insert(pair);
                    if button == 0x110 {
                        self.stay_click();
                    }
                    return true;
                }
                let folded = card.folded;
                // A press the card took is released above. Any other release
                // belongs to the app or drag that got the press.
                if pressed && !folded && !hidden && !card.compact && card.bounds.contains(pos) {
                    self.voice.input.swallowed.insert(pair);
                    if button != 0x110 {
                        return true;
                    }
                    let answered = matches!(
                        self.voice.phase,
                        Phase::Done | Phase::Staying | Phase::Muted
                    );
                    if let Some(row) = card.row_at(pos).filter(|_| answered) {
                        if self.voice.choices.as_ref().is_some_and(|c| !c.seen()) {
                            return true;
                        }
                        card.rows.clear();
                        card.title = None;
                        card.answer = Some(card::Answer::Local);
                        let mut choices = self.voice.choices.take();
                        if choices.take_if(|c| c.wipe).is_some() {
                            if row == 0 {
                                self.memory_clicked();
                                self.wipe_memory();
                            } else {
                                self.voice_spoken(Ok("I deleted nothing.".into()));
                            }
                            self.check_voice();
                            return true;
                        }
                        let choice = choices.and_then(|mut c| {
                            (row < c.apps.len()).then(|| (c.apps.swap_remove(row).1, c.new))
                        });
                        if let Some((app, new)) = choice {
                            let result = self.start_spoken(&app, new);
                            self.voice_spoken(result);
                            self.check_voice();
                        } else {
                            self.cancel_voice();
                        }
                        return true;
                    }
                    if card.poke(pos) {
                        self.queue_redraw();
                        return true;
                    }
                    let x = card.bounds.loc.x + card.bounds.size.w - pos.x;
                    let header = pos.y < card.bounds.loc.y + 46;
                    let button = card.reading() && header && card.copy_at(x);
                    // The microphone is about to open. An answer now would
                    // end that.
                    if button && card.undo.is_some() && !answered {
                        return true;
                    }
                    if let Some(undo) = card.undo.take_if(|_| button) {
                        self.memory_clicked();
                        self.ask_memory(|memory, _, answer| memory.undo(undo, answer));
                    } else if button {
                        let text = card.words.replace(['\u{2028}', '\u{2029}'], "\n");
                        card.copied = true;
                        card.update(
                            &mut self.text_renderer,
                            self.voice.phase,
                            &self.voice.config,
                        );
                        self.copy_to_clipboard(text);
                        self.queue_redraw();
                    } else if staying {
                        if matches!(self.voice.phase, Phase::Staying | Phase::Muted) {
                            self.fold_stay();
                        }
                    } else if self.voice.phase == Phase::Done {
                        self.cancel_voice();
                    }
                    return true;
                }
                if pressed && button == 0x110 && staying && !held {
                    // A click in an app puts an answer away. Words that are
                    // being spoken stay.
                    if matches!(self.voice.phase, Phase::Staying | Phase::Muted)
                        && !folded
                        && !card.hearing
                    {
                        self.fold_stay();
                    }
                } else if pressed && button == 0x110 && self.voice.phase == Phase::Done {
                    self.voice.choices = None;
                    self.cancel_voice();
                }
            }
        }
        if !self.voice.held() {
            if pressed {
                self.invalidate_voice_action();
            }
            return false;
        }
        if pressed {
            let start = button == 0x110 && !self.voice.input.drawing();
            if button == 0x110 {
                self.voice.input.drawing_buttons.insert(pair.clone());
            }
            self.voice.input.swallowed.insert(pair);
            if start {
                if let Some(pointer) = self.seat.get_pointer() {
                    self.sample_voice(pointer.current_location(), false);
                }
            }
        }
        true
    }

    /// A button of the card or the label. It works on the press, because the
    /// card can open or go while the finger is still down.
    fn press_voice(&mut self, button: label::Button) {
        self.queue_redraw();
        match button {
            label::Button::Close if self.voice.staying() => self.end_stay(stay::QUIETLY),
            label::Button::Close => self.cancel_voice(),
            label::Button::Mute if self.voice.staying() => {
                self.mute_stay(!self.voice.muted(), stay::OPEN)
            }
            label::Button::Mute => {}
        }
    }

    /// The pointer is here now. Nothing happens unless it enters or leaves a
    /// button.
    pub(crate) fn voice_hover(&mut self, pos: Point<f64, Logical>) {
        self.stay_label_follows(pos);
        let Some(card) = self.voice.card.as_ref() else {
            return;
        };
        let mut over = card.button_at(pos.to_i32_floor());
        if over == card.over {
            return;
        }
        // A drag or a drawing that crosses a button does not mean it.
        let busy = self.seat.get_pointer().is_some_and(|p| p.is_grabbed());
        if busy || self.voice.input.drawing() {
            over = None;
        }
        if let Some(card) = self.voice.card.as_mut().filter(|c| c.over != over) {
            card.over = over;
            card.refit(&mut self.text_renderer);
            self.queue_redraw();
            self.check_voice();
        }
    }

    fn end_stroke(&mut self) {
        if let Some(pointer) = self.seat.get_pointer() {
            self.sample_voice(pointer.current_location(), true);
        }
        if let Some(card) = self.voice.card.as_mut() {
            card.ink.end();
        }
    }

    pub(crate) fn sample_voice(&mut self, position: Point<f64, Logical>, last: bool) {
        if let Some(card) = self.voice.card.as_mut() {
            let was_full = card.ink.full;
            let added = if self.voice.input.drawing() || (last && card.ink.drawing()) {
                card.ink.motion(
                    &card.screens,
                    position,
                    self.voice.pressed.elapsed().as_millis() as u32,
                    last,
                )
            } else {
                false
            };
            // Reaching the ink limit adds nothing but changes the card's label.
            if added || card.ink.full != was_full || self.udev.is_some() {
                self.queue_redraw();
            }
        }
    }
}

#[cfg(test)]
mod stay_tests;
#[cfg(test)]
mod tests;
