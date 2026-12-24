//! A conversation from the first tap to the last, with the fake voice process.
use super::tests::output;
use super::*;
use calloop::EventLoop;
use smithay::reexports::wayland_server::Display;
use voice_protocol::{memory::Last, Attending, Tool};

struct Desk {
    events: EventLoop<'static, crate::CalloopData>,
    data: crate::CalloopData,
    outputs: [Output; 2],
}

const KEY: u32 = 74;

impl Desk {
    fn new() -> Self {
        let mut events = EventLoop::try_new().unwrap();
        let display = Display::new().unwrap();
        let mut data = crate::CalloopData {
            display_handle: display.handle(),
            state: WorkspaceCore::new(&mut events, display),
        };
        let outputs = [output("one"), output("two")];
        let c = &mut data.state;
        c.space.map_output(&outputs[0], (0, 0));
        c.space.map_output(&outputs[1], (1024, 0));
        c.voice.valid = true;
        c.voice.allow_nested = true;
        c.voice.config = VoiceConfig {
            enabled: true,
            model: "talk".into(),
            ..VoiceConfig::default()
        };
        c.set_workspace_policy(crate::workspace::WorkspacePolicy::Fixed { count: 3 });
        Self {
            events,
            data,
            outputs,
        }
    }

    fn core(&mut self) -> &mut WorkspaceCore {
        &mut self.data.state
    }

    fn turn(&mut self) {
        self.events
            .dispatch(Some(Duration::from_millis(10)), &mut self.data)
            .unwrap();
        self.data.state.check_voice();
        // Without a connection nothing answers a Cancel. Its limit would be
        // over at every check.
        let voice = &self.data.state.voice;
        assert!(voice.phase != Phase::Cancelling || voice.peer.is_some());
    }

    #[track_caller]
    fn until(&mut self, what: &str, done: impl Fn(&Voice) -> bool) {
        let limit = Instant::now() + Duration::from_secs(5);
        while !done(&self.data.state.voice) {
            let voice = &self.data.state.voice;
            assert!(
                Instant::now() < limit,
                "{what}, saw {:?} with {:?}, staying {}",
                voice.phase,
                voice.card.as_ref().map(|c| &c.words),
                voice.staying()
            );
            self.turn();
        }
    }

    /// The microphone opens only after the label is on its display.
    #[track_caller]
    fn listening(&mut self) {
        self.until("ready", |v| v.phase == Phase::Ready);
        let label = self.core().voice.card.as_ref().unwrap().output();
        for output in self.outputs.clone() {
            let voice = &mut self.core().voice;
            voice.submitted(&output, output != label, Instant::now());
        }
        assert!(!self.core().voice.microphone());
        self.turn();
        assert_eq!(self.core().voice.phase, Phase::Ready);
        self.core().voice.presented(&label);
        self.until("listening", |v| v.phase == Phase::Staying && v.microphone);
    }

    fn key(&mut self, pressed: bool) -> KeyAction {
        let key = ("kbd".to_string(), KEY);
        let mods = ModifiersState::default();
        let c = self.core();
        let action = match c.voice_key_first(&key, keysyms::KEY_F8, &mods, pressed, false) {
            Some(action) => action,
            None => {
                let (owned, action) = c.voice_key(&key, keysyms::KEY_F8, &mods, pressed, false);
                assert!(owned);
                action
            }
        };
        c.voice_key_action(action.clone(), monotonic_ns().unwrap() / 1000);
        action
    }

    fn tap(&mut self) -> KeyAction {
        self.key(true);
        self.key(false)
    }

    /// The first tap, which a dialog may get instead of Voice.
    fn tap_or_forward(&mut self) {
        let key = ("kbd".to_string(), KEY);
        let mods = ModifiersState::default();
        for pressed in [true, false] {
            let c = self.core();
            let action = c
                .voice_key_first(&key, keysyms::KEY_F8, &mods, pressed, false)
                .unwrap_or_else(|| c.voice_key(&key, keysyms::KEY_F8, &mods, pressed, false).1);
            c.voice_key_action(action, monotonic_ns().unwrap() / 1000);
        }
    }

    /// The label of a held key is on both displays.
    #[track_caller]
    fn ready(&mut self) {
        self.until("ready", |v| v.phase == Phase::Ready);
        for output in self.outputs.clone() {
            self.core().voice.presented(&output);
        }
    }

    fn escape(&mut self) -> bool {
        let key = ("kbd".to_string(), 9);
        let mods = ModifiersState::default();
        let c = self.core();
        let (owned, action) = c.voice_key(&key, keysyms::KEY_Escape, &mods, true, false);
        c.voice_key_action(action, 0);
        c.voice_key(&key, keysyms::KEY_Escape, &mods, false, false);
        owned
    }

    fn consent(&mut self, choice: &str) {
        self.answer(choice, true);
    }

    /// There is no prompt program here, so the question counts as declined.
    /// Ask it again and answer in its place. `stay` turns Voice on.
    fn answer(&mut self, choice: &str, stay: bool) {
        self.until("question", |v| v.phase == Phase::Idle && !v.stay_asked);
        for _ in 0..5 {
            self.turn();
        }
        let c = self.core();
        assert!(!c.voice.staying() && !c.voice.microphone() && !c.voice_approved());
        c.ask_voice_consent(stay);
        let (tx, rx) = async_channel::bounded(1);
        c.voice.decision = Some(Decision {
            about: c.voice_needs(),
            owner: tx.downgrade(),
            result: rx,
            answer: None,
        });
        c.pending_confirm = Some((tx, "owner".into()));
        c.modal_claimed = true;
        c.deliver_modal_result(choice.into(), "owner".into());
        self.turn();
    }

    /// Something the voice process says in the current turn.
    fn say(&mut self, body: Body) {
        let turn = self.core().voice.number;
        self.core().voice_message(Message { turn, body });
    }

    /// A sentence that began just now, with the name or after a key.
    fn hear(&mut self, text: &str) {
        self.say(Body::Transcript {
            text: text.into(),
            asked_ns: Some(monotonic_ns().unwrap()),
            anyone: false,
        });
    }

    /// A sentence that counts only because every one does.
    fn anybody(&mut self, text: &str) {
        self.say(Body::Transcript {
            text: text.into(),
            asked_ns: None,
            anyone: true,
        });
    }

    /// The voice process has the question.
    #[track_caller]
    fn asked(&mut self) {
        self.until("asked", |v| {
            v.card.as_ref().is_some_and(|c| c.held.ends_with("earlier"))
        });
    }

    /// The voice process is done with this request, and Core is not.
    fn settled(&mut self) {
        let turn = self.core().voice.number;
        let body = match self.core().voice.staying() {
            true => Body::Superseded {},
            false => Body::LocalResult(Tool::Unavailable {}),
        };
        let protocol = self.core().voice.protocol.as_mut().unwrap();
        protocol.on_helper(&Message { turn, body }).unwrap();
    }

    /// Click the card this far from its right edge and below its top.
    #[track_caller]
    fn click(&mut self, right: i32, top: i32) {
        let card = self.core().voice.card.as_mut().unwrap();
        let size = card.bounds.size.w.max(488);
        card.bounds =
            smithay::utils::Rectangle::new((right - size, -top).into(), (size, 400).into());
        assert!(self.core().voice_button("one".into(), 0x110, true));
        assert!(self.core().voice_button("one".into(), 0x110, false));
    }

    fn title(&mut self) -> &'static str {
        let card = self.core().voice.card.as_ref();
        card.and_then(|c| c.title).unwrap_or_default()
    }

    fn words(&mut self) -> String {
        let card = self.core().voice.card.as_ref();
        card.map(|c| c.words.clone()).unwrap_or_default()
    }

    #[track_caller]
    fn next(&mut self) {
        self.until("next turn", |v| {
            v.phase == Phase::Staying
                && v.microphone
                && v.stay.as_ref().is_some_and(|s| s.resume.is_none())
                && v.protocol.as_ref().is_some_and(|p| !p.is_finished())
        });
        // Ready, Listen and Live go over the socket.
        for _ in 0..4 {
            self.turn();
        }
    }

    /// The memory is on the disk. Other programs can keep that busy.
    #[track_caller]
    fn written(&mut self) {
        let limit = Instant::now() + Duration::from_secs(60);
        while self.core().voice.conversation.busy() {
            assert!(Instant::now() < limit, "the disk work does not end");
            // The voice process has two seconds for its answers.
            self.turn();
        }
        // The answer comes back over the event loop.
        self.turn();
    }

    fn ended(&mut self) {
        self.until("ended", |v| !v.staying() && !v.microphone());
        let c = self.core();
        c.clear_voice();
        assert_eq!(c.shared.voice(), "off");
    }
}

fn isolated(test: &str) -> bool {
    if std::env::var_os("VOICE_CORE_TEST_CHILD").is_some() {
        return true;
    }
    let dir = std::env::temp_dir().join(format!("{}-{}", test, std::process::id()));
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("voice::stay_tests::{test}"),
            "--nocapture",
        ])
        .env_clear()
        .env("VOICE_CORE_TEST_CHILD", "1")
        .env("HOME", &dir)
        .env("XDG_RUNTIME_DIR", &dir)
        .env("XDG_CONFIG_HOME", &dir)
        .env("XDG_DATA_HOME", &dir)
        .env(
            "WORKSPACE_VOICE_BIN",
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/voice-peer.py"),
        )
        .env("WORKSPACE_PROMPT", "/nonexistent")
        // The tests that draw do it on the processor.
        .env("LIBGL_ALWAYS_SOFTWARE", "1")
        .env("GALLIUM_DRIVER", "llvmpipe")
        .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
        .status()
        .unwrap();
    // The voice process can still write there for a moment.
    let _ = std::fs::remove_dir_all(dir);
    assert!(status.success());
    false
}

/// Wait until another press is no second tap.
fn pause() {
    std::thread::sleep(stay::BETWEEN + Duration::from_millis(20));
}

#[test]
fn one_tap_turns_voice_on_and_the_next_one_off() {
    if !isolated("one_tap_turns_voice_on_and_the_next_one_off") {
        return;
    }
    let mut d = Desk::new();
    // The first tap of a login asks, and a no opens nothing.
    assert_eq!(d.tap(), KeyAction::Tap);
    d.consent("cancel");
    assert!(!d.core().voice.staying() && !d.core().voice.microphone());
    pause();
    assert_eq!(d.tap(), KeyAction::Tap);
    d.consent("confirm");
    d.listening();
    d.turn();
    assert_eq!(d.core().shared.voice(), "on");
    pause();
    assert_eq!(d.tap(), KeyAction::EndStay);
    d.ended();
    pause();
    // Later ones in this login start at once. The microphone opens as for a
    // hold, and Voice is on before it is open.
    let number = d.core().voice.number;
    assert_eq!(d.tap(), KeyAction::Tap);
    assert!(d.core().voice.staying() && d.core().voice.hearing());
    d.listening();
    assert_eq!(d.core().voice.number, number + 1, "one turn, not two");
    d.hear("What is a worktree?");
    d.asked();
    // A tap during an answer.
    pause();
    assert_eq!(d.tap(), KeyAction::EndStay);
    d.ended();
    pause();
    d.tap();
    d.listening();
    // Holding the key lets any sentence through and ends nothing.
    pause();
    assert_eq!(d.key(true), KeyAction::Attend);
    assert!(!d.core().voice.held(), "a tap must not touch the mouse");
    std::thread::sleep(stay::TAP);
    assert!(d.core().voice.held(), "now it draws");
    assert_eq!(d.key(false), KeyAction::Settle);
    assert!(d.core().voice.staying() && !d.core().voice.held());
    // Escape belongs to the app while only the label shows.
    d.core().fold_stay();
    assert!(!d.escape() && d.core().voice.staying());
    d.say(Body::Attending {
        state: Attending::Request,
    });
    assert!(d.escape());
    d.ended();
    // A lock closes the process itself.
    d.core().start_stay();
    d.listening();
    d.core().voice_lock();
    let voice = &d.core().voice;
    assert!(!voice.staying() && voice.peer.is_none());
    assert_eq!(voice.conversation.last_request(), Last::Nothing);
}

#[test]
fn a_tap_works_at_every_moment_of_the_start() {
    if !isolated("a_tap_works_at_every_moment_of_the_start") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    for phase in [
        Phase::Starting,
        Phase::Ready,
        Phase::Opening,
        Phase::Listening,
    ] {
        d.key(true);
        if phase != Phase::Starting {
            d.until("ready", |v| v.phase == Phase::Ready);
        }
        if phase == Phase::Opening || phase == Phase::Listening {
            d.ready();
            d.core().check_voice();
        }
        if phase == Phase::Listening {
            d.until("listening", |v| v.phase == Phase::Listening);
        }
        assert_eq!(d.core().voice.phase, phase);
        // A fast computer can be that far within the time of a tap.
        d.core().voice.input.taps = Default::default();
        d.core()
            .voice
            .input
            .taps
            .press(&("kbd".into(), KEY), Instant::now());
        assert_eq!(d.key(false), KeyAction::Tap, "{phase:?}");
        assert!(d.core().voice.staying());
        if matches!(phase, Phase::Starting | Phase::Ready) {
            d.listening();
        }
        d.until("on", |v| v.phase == Phase::Staying && v.microphone);
        assert_eq!(d.core().voice.conversation.last_request(), Last::Nothing);
        d.core().toggle_stay();
        d.ended();
        pause();
    }
    // The process ends at once. The card says so, and nothing is on.
    d.core().voice.close();
    d.core().voice.config.model = "crash".into();
    d.tap();
    d.until("failed", |v| v.phase == Phase::Done);
    assert!(!d.core().voice.staying() && !d.core().voice.microphone());
    assert_eq!(d.words(), FAILED);
}

#[test]
fn a_hold_is_one_request_and_a_muted_voice_wakes_up() {
    if !isolated("a_hold_is_one_request_and_a_muted_voice_wakes_up") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.key(true);
    d.ready();
    d.until("hold", |v| v.phase == Phase::Listening);
    std::thread::sleep(stay::TAP);
    assert_eq!(d.key(false), KeyAction::Stop);
    d.until("words", |v| v.phase == Phase::Submitted);
    d.say(Body::Result(Tool::MoveFocused { number: 2 }));
    d.turn();
    assert!(!d.core().voice.staying() && !d.core().voice.microphone());
    // Muted. One tap turns Voice off.
    d.core().start_stay();
    d.listening();
    d.core().mute_stay(true, 0);
    d.until("muted", |v| v.phase == Phase::Muted && !v.microphone());
    pause();
    assert_eq!(d.tap(), KeyAction::EndStay);
    d.ended();
    // A held key opens the microphone for what comes now.
    d.core().start_stay();
    d.listening();
    d.core().mute_stay(true, 0);
    d.until("muted", |v| v.phase == Phase::Muted && !v.microphone());
    pause();
    assert_eq!(d.key(true), KeyAction::Attend);
    d.listening();
    assert!(d.core().voice.hearing());
    std::thread::sleep(stay::TAP);
    assert_eq!(d.key(false), KeyAction::Settle);
    assert!(d.core().voice.staying() && !d.core().voice.muted());
}

#[test]
fn a_tap_with_a_dialog_open() {
    if !isolated("a_tap_with_a_dialog_open") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    let dialog = |d: &mut Desk| {
        let (asks, answers) = async_channel::bounded(1);
        d.core().pending_confirm = Some((asks, "dialog".into()));
        answers
    };
    // Voice is off. The key belongs to the dialog and turns nothing on.
    let open = dialog(&mut d);
    let key = ("kbd".to_string(), KEY);
    let mods = ModifiersState::default();
    let c = d.core();
    for pressed in [true, false] {
        assert_eq!(
            c.voice_key_first(&key, keysyms::KEY_F8, &mods, pressed, false),
            None
        );
        let seen = c.voice_key(&key, keysyms::KEY_F8, &mods, pressed, false);
        assert_eq!(seen, (false, KeyAction::None));
    }
    assert!(!c.voice.staying() && c.voice.phase == Phase::Idle);
    c.pending_confirm = None;
    drop(open);
    pause();
    // Voice is on and waits behind the dialog. One tap turns it off, and a
    // hold does not open the microphone there.
    d.tap();
    d.listening();
    let open = dialog(&mut d);
    d.until("closed", |v| v.phase == Phase::Idle && !v.microphone());
    pause();
    assert_eq!(d.key(true), KeyAction::Attend);
    d.turn();
    assert!(d.core().voice.staying() && !d.core().voice.microphone());
    assert_eq!(d.key(false), KeyAction::EndStay);
    d.ended();
    d.core().pending_confirm = None;
    drop(open);
    d.turn();
    assert!(!d.core().voice.staying());
}

#[test]
fn a_tap_where_a_hold_cannot_listen_still_turns_voice_on() {
    if !isolated("a_tap_where_a_hold_cannot_listen_still_turns_voice_on") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    // A drag, a menu and the overview stop a hold. The tile works there too.
    d.core().voice.input.buttons.insert(("mouse".into(), 0x110));
    assert_eq!(d.key(true), KeyAction::None);
    assert_eq!(d.core().voice.phase, Phase::Idle);
    assert_eq!(d.key(false), KeyAction::TapLate);
    d.core().voice.input.buttons.clear();
    d.listening();
    d.core().end_stay("Stopped listening.");
    d.ended();
    pause();
    d.core().voice.input.buttons.insert(("mouse".into(), 0x110));
    d.key(true);
    std::thread::sleep(stay::TAP);
    assert_eq!(d.key(false), KeyAction::None);
    assert!(!d.core().voice.staying());
}

#[test]
fn a_slow_frame_does_not_turn_a_tap_into_a_hold() {
    if !isolated("a_slow_frame_does_not_turn_a_tap_into_a_hold") {
        return;
    }
    let mut d = Desk::new();
    let start = monotonic_ns().unwrap() / 1000;
    let mut actions = vec![];
    for (ms, pressed) in [(0, true), (60, false), (180, true), (240, false)] {
        d.core().voice_key_time(start + ms * 1000);
        actions.push(d.key(pressed));
        // The first card compiles its shaders while the key is already up.
        std::thread::sleep(Duration::from_millis(350));
    }
    assert_eq!(
        actions,
        [
            KeyAction::Start,
            KeyAction::Tap,
            KeyAction::StopAll,
            KeyAction::None
        ]
    );
}

#[test]
fn two_quick_taps_stop_everything_in_every_state() {
    if !isolated("two_quick_taps_stop_everything_in_every_state") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    for state in [
        "off",
        "on",
        "muted",
        "answering",
        "held answer",
        "question",
        "dialog",
        "first tap of a login",
        "hanging",
    ] {
        d.core().voice.config.model = match state {
            "hanging" => "late-cancel",
            "held answer" => "delayed",
            _ => "talk",
        }
        .into();
        if state != "first tap of a login" {
            d.core().say_yes();
        }
        let mut said = false;
        match state {
            "off" | "first tap of a login" => {}
            "held answer" => {
                d.key(true);
                d.ready();
                d.until("hold", |v| v.phase == Phase::Listening);
                std::thread::sleep(stay::TAP);
                d.key(false);
                d.until("words", |v| v.phase == Phase::Submitted);
                said = true;
            }
            _ => {
                d.core().start_stay();
                d.listening();
            }
        }
        match state {
            "muted" => {
                d.core().mute_stay(true, 0);
                d.until("muted", |v| v.phase == Phase::Muted);
            }
            "answering" => {
                d.hear("What is a worktree?");
                d.asked();
                said = true;
            }
            "question" => {
                d.core().voice.choices = Some(plan::Choices::wipe());
                said = true;
            }
            "dialog" => {
                let (asks, _) = async_channel::bounded(1);
                d.core().pending_confirm = Some((asks, "dialog".into()));
                d.until("closed", |v| v.phase == Phase::Idle);
            }
            _ => {}
        }
        // Nervous fingers: more than two taps stop as well.
        for taps in [2, 3] {
            let mut last = KeyAction::None;
            if taps == 2 {
                d.tap_or_forward();
                let before = Instant::now();
                last = d.key(true);
                // Core waits for nobody here. A busy computer takes a while too.
                assert!(before.elapsed() < Duration::from_millis(200), "{state}");
                let v = &d.core().voice;
                assert!(v.peer.is_none() && !v.staying(), "{state}");
                assert!(v.decision.is_none() && v.choices.is_none(), "{state}");
                d.key(false);
            } else if state != "dialog" {
                last = d.key(true);
                d.key(false);
            }
            if last != KeyAction::None {
                assert_eq!(last, KeyAction::StopAll, "{state}");
            }
        }
        d.until("closed", |v| !v.microphone());
        d.core().pending_confirm = None;
        for _ in 0..10 {
            d.turn();
        }
        let v = &d.core().voice;
        assert!(!v.staying() && v.peer.is_none(), "{state}");
        let text = if said { stay::STOPPED_ALL } else { "" };
        assert_eq!(d.words(), text, "{state}");
        pause();
        d.core().clear_voice();
        assert_eq!(d.core().shared.voice(), "off");
    }
}

#[test]
fn a_remote_desktop_keeps_its_key_unless_voice_has_something_to_do() {
    if !isolated("a_remote_desktop_keeps_its_key_unless_voice_has_something_to_do") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    let key = ("kbd".to_string(), KEY);
    let mods = ModifiersState::default();
    let tap = |d: &mut Desk| {
        [true, false].map(|on| {
            let c = d.core();
            let first = c.voice_key_first(&key, keysyms::KEY_F8, &mods, on, true);
            c.voice_key_action(first.clone().unwrap_or_default(), 0);
            first
        })
    };
    assert_eq!(tap(&mut d), [None, None]);
    assert_eq!(tap(&mut d), [None, None]);
    pause();
    d.core().start_stay();
    d.listening();
    assert_eq!(tap(&mut d)[0], Some(KeyAction::Attend));
    d.core().end_stay("Stopped listening.");
    assert_eq!(tap(&mut d)[0], Some(KeyAction::StopAll));
    // Another key in between, or a chord, is no second tap.
    pause();
    d.tap();
    d.core().voice.first_look(38, keysyms::KEY_a, true);
    assert_ne!(d.key(true), KeyAction::StopAll);
}

#[test]
fn requests_follow_each_other_and_know_the_last_one() {
    if !isolated("requests_follow_each_other_and_know_the_last_one") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    for (earlier, question, answer) in [
        ("0 earlier", "How high is the Eiffel Tower?", "330 metres."),
        ("1 earlier", "And how old is it?", "Finished in 1889."),
    ] {
        d.hear(question);
        assert_eq!(d.core().voice.phase, Phase::Submitted);
        d.until("context", |v| {
            v.card.as_ref().is_some_and(|c| c.held == earlier)
        });
        d.say(Body::Result(Tool::Reply {
            text: answer.into(),
            mark: None,
        }));
        d.next();
        // The answer stays while the microphone listens again.
        assert_eq!(d.words(), answer);
        assert!(!d.core().voice.folded());
    }
    // A local action and then the same one again, without a model.
    d.hear("Go to workspace 2.");
    d.say(Body::LocalResult(Tool::SwitchWorkspace { number: 2 }));
    d.next();
    assert_eq!(d.core().active_workspace, 1);
    d.core().activate_workspace(0);
    // Nothing draws here, so the slide never ends by itself.
    d.core().ws_slide = None;
    d.hear("Do that again.");
    d.next();
    assert_eq!(d.core().active_workspace, 1);
    let voice = &d.core().voice;
    assert_eq!(
        voice.conversation.last_request(),
        Last::Recent("Go to workspace 2.".into())
    );
    // "Stop" with nothing running says nothing and goes on listening.
    d.hear("Stop.");
    d.next();
    assert!(d.core().voice.folded() && d.core().voice.staying());
    // Another request replaces one that takes long.
    d.hear("What is a worktree?");
    d.asked();
    d.say(Body::Superseded {});
    d.next();
    d.hear("That's all, thank you.");
    d.ended();
    let last = d.core().voice.conversation.last_request();
    assert_eq!(last, Last::Nothing);
}

/// The request that was just heard is for a setting that a program changes.
#[track_caller]
fn change(d: &mut Desk, program: &str) {
    d.settled();
    let command = std::process::Command::new(program);
    let text = tools::setting(d.core(), command, "It is on.").unwrap();
    let card = d.core().voice.card.as_mut().unwrap();
    card.answer = Some(card::Answer::Local);
    d.core().voice_done(Some(text), None);
    assert_eq!(d.words(), tools::WAITING);
    // The memory gets the request, but not this as its answer.
    let conversation = &d.core().voice.conversation;
    assert!(matches!(conversation.last_request(), Last::Recent(_)));
    assert!(!conversation.holds(tools::WAITING));
    // A monitor can take 15 seconds.
    let left = d.core().voice.deadline.unwrap() - Instant::now();
    assert!(left > Duration::from_secs(15), "{left:?}");
}

#[test]
fn a_setting_tells_how_it_went() {
    if !isolated("a_setting_tells_how_it_went") {
        return;
    }
    let shows = |words: &'static str| {
        move |v: &Voice| v.card.as_ref().is_some_and(|c| c.words.starts_with(words))
    };
    let mut d = Desk::new();
    d.core().say_yes();
    // While a key is held, and then in a conversation.
    d.key(true);
    d.ready();
    d.until("hold", |v| v.phase == Phase::Listening);
    std::thread::sleep(stay::TAP);
    d.key(false);
    d.until("words", |v| v.phase == Phase::Submitted);
    change(&mut d, "/usr/bin/true");
    d.until("the result", shows("It is on."));
    assert_eq!(d.core().voice.phase, Phase::Done);
    let left = d.core().voice.deadline.unwrap() - Instant::now();
    assert!(left <= RESULT_TIME, "{left:?}");
    pause();
    d.core().start_stay();
    d.listening();
    for (program, words) in [("true", "It is on."), ("false", "Could not change")] {
        d.hear("What is a worktree?");
        d.asked();
        change(&mut d, &format!("/usr/bin/{program}"));
        d.until("the result", shows(words));
        d.next();
        assert!(!d.core().voice.folded());
        let left = d.core().voice.deadline.unwrap() - Instant::now();
        assert!(left <= RESULT_TIME, "{left:?}");
        let card = d.core().voice.card.as_ref().unwrap();
        let failed = card.answer == Some(card::Answer::Failure);
        assert_eq!(failed, program == "false");
    }
    // A later request has the card now.
    d.hear("What is a worktree?");
    d.asked();
    change(&mut d, "/usr/bin/true");
    let old = d.core().voice.card.as_ref().map(|c| c.id);
    d.next();
    d.hear("Go to workspace 2.");
    d.core().setting_changed(old, Ok("It is on.".into()));
    assert_ne!(d.words(), "It is on.");
}

/// With nothing to keep it warm, the voice process ends right after a request
/// that Core answers itself, and T3 Code can take nine seconds.
#[test]
fn an_answer_of_core_outlives_the_voice_process() {
    if !isolated("an_answer_of_core_outlives_the_voice_process") {
        return;
    }
    let works = |d: &mut Desk| {
        d.settled();
        let card = d.core().voice.card.as_mut().unwrap();
        card.recalling = true;
        card.id
    };
    let mut d = Desk::new();
    d.core().say_yes();
    d.key(true);
    d.ready();
    d.until("hold", |v| v.phase == Phase::Listening);
    std::thread::sleep(stay::TAP);
    d.key(false);
    d.until("words", |v| v.phase == Phase::Submitted);
    let id = works(&mut d);
    d.core().voice_closed();
    assert_eq!(d.core().voice.phase, Phase::Submitted);
    assert!(d.core().awaits(id));
    d.core().voice_spoken(Ok("Here it is.".into()));
    assert_eq!(d.core().voice.phase, Phase::Done);
    assert_eq!(d.words(), "Here it is.");
    pause();
    // A conversation goes on after the answer, with a new process.
    d.core().start_stay();
    d.listening();
    d.hear("What is a worktree?");
    d.asked();
    let id = works(&mut d);
    d.core().voice_closed();
    assert!(d.core().voice.staying() && d.core().awaits(id));
    d.core().voice_spoken(Ok("Here it is.".into()));
    d.listening();
    assert_eq!(d.words(), "Here it is.");
    // One that hangs is stopped, and the answer still comes.
    d.core().voice.config.model = "deaf".into();
    d.core().voice.close();
    d.core().stay_next();
    d.listening();
    d.hear("What is a worktree?");
    d.asked();
    let id = works(&mut d);
    d.core().mute_stay(true, 0);
    d.core().mute_stay(false, 8);
    d.until("closed", |v| !v.microphone());
    assert_ne!(d.words(), FAILED);
    assert!(d.core().voice.staying() && d.core().awaits(id));
    d.core().voice_spoken(Ok("Here it is.".into()));
    d.listening();
    // Without an answer to wait for it is an error, and none comes later.
    d.hear("What is a worktree?");
    d.asked();
    let id = d.core().voice.card.as_ref().unwrap().id;
    d.core().voice_closed();
    assert_eq!(d.words(), FAILED);
    d.core().voice.card.as_mut().unwrap().recalling = true;
    d.core().drop_question();
    assert!(!d.core().awaits(id));
}

#[test]
fn a_stopped_request_waits_for_no_answer() {
    if !isolated("a_stopped_request_waits_for_no_answer") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    let asks = |d: &mut Desk| {
        d.hear("What is a worktree?");
        d.asked();
        let card = d.core().voice.card.as_mut().unwrap();
        card.recalling = true;
        card.id
    };
    let id = asks(&mut d);
    assert!(!d.core().awaits(id + 1000));
    assert!(d.core().awaits(id) && !d.core().awaits(id));
    d.settled();
    d.core().voice_done(Some("Here it is.".into()), None);
    d.next();
    // Another request comes before the answer.
    let id = asks(&mut d);
    d.say(Body::Superseded {});
    assert!(!d.core().awaits(id));
    d.next();
    let id = asks(&mut d);
    d.core().cancel_voice();
    assert!(!d.core().awaits(id));
    d.ended();
}

#[test]
fn muting_keeps_the_conversation_and_the_answer() {
    if !isolated("muting_keeps_the_conversation_and_the_answer") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    // While it waits. No process keeps the microphone.
    d.core().mute_stay(true, 0);
    d.until("muted", |v| v.phase == Phase::Muted && !v.microphone());
    d.turn();
    assert_eq!(d.core().shared.voice(), "muted");
    assert!(d
        .core()
        .voice
        .card
        .as_ref()
        .is_some_and(|c| c.muted && c.folded));
    // Silence does not end it, because nothing listens.
    assert!(d.core().voice.stay_deadline().is_none());
    d.core().mute_stay(false, 8);
    d.listening();
    // While an answer is on its way. The answer still comes.
    d.hear("What is a worktree?");
    d.core().mute_stay(true, 0);
    d.asked();
    d.until("closed", |v| !v.microphone());
    assert!(matches!(
        d.core().voice.phase,
        Phase::Submitted | Phase::Loading
    ));
    d.say(Body::Result(Tool::Reply {
        text: "A second folder.".into(),
        mark: None,
    }));
    assert_eq!(d.core().voice.phase, Phase::Muted);
    assert_eq!(d.words(), "A second folder.");
    for _ in 0..5 {
        d.turn();
    }
    assert!(!d.core().voice.microphone());
    // The key turns it on again, for this sentence and the ones after it.
    assert_eq!(d.key(true), KeyAction::Attend);
    d.listening();
    d.hear("Mute yourself.");
    d.until("muted", |v| v.phase == Phase::Muted && !v.microphone());
    d.core().end_stay("Stopped listening.");
    d.ended();
}

#[test]
fn a_voice_process_that_hangs_does_not_keep_the_microphone() {
    if !isolated("a_voice_process_that_hangs_does_not_keep_the_microphone") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().voice.config.model = "deaf".into();
    d.core().start_stay();
    d.listening();
    d.hear("What is a worktree?");
    d.core().mute_stay(true, 0);
    assert!(d.core().voice.microphone());
    let since = Instant::now();
    d.until("closed", |v| !v.microphone());
    assert!(since.elapsed() < stay::CLOSE + Duration::from_millis(500));
    // The conversation goes on without the answer, with a new process.
    let v = &d.core().voice;
    assert!(v.peer.is_none() && v.staying());
    assert_eq!(v.phase, Phase::Muted);
    assert_eq!(d.words(), FAILED);
    d.core().mute_stay(false, 8);
    d.listening();
    // Unmuted before the limit. A new process listens, and the card still
    // says what went wrong, or the answer that came in the meantime.
    for answer in [None, Some("A second folder.")] {
        d.hear("What is a worktree?");
        d.asked();
        d.core().mute_stay(true, 0);
        d.core().mute_stay(false, 8);
        if let Some(text) = answer {
            let text = text.into();
            d.say(Body::Result(Tool::Reply { text, mark: None }));
            assert_eq!(d.core().voice.phase, Phase::Staying);
        }
        d.until("closed", |v| !v.microphone());
        d.listening();
        assert!(d.core().voice.staying());
        assert_eq!(d.words(), answer.unwrap_or(FAILED));
    }
    // Its connection is gone, but it can still listen until its process has
    // ended. So the label stays, and no second process starts.
    for end in ["key", "dialog", "error", "wait"] {
        d.hear("What is a worktree?");
        d.asked();
        d.core().mute_stay(true, 0);
        d.core().mute_stay(false, 8);
        d.until("dropped", |v| v.peer.is_none());
        let number = d.core().voice.number;
        match end {
            "key" => d.core().end_stay(stay::QUIETLY),
            "dialog" => d.core().interrupt_voice(),
            "error" => d.core().voice_failed("Broken."),
            _ => {}
        }
        let c = d.core();
        assert!(c.voice.microphone() && c.voice_label_shown(), "{end}");
        assert!(c.voice.peer.is_none() && c.voice.number == number, "{end}");
        d.until("closed", |v| !v.microphone());
        if end == "error" {
            assert!(d.core().voice.phase == Phase::Done && d.words() == "Broken.");
            assert!(d.escape());
        }
        if matches!(end, "key" | "error") {
            assert!(d.core().voice.card.is_none() && !d.core().voice.staying());
            d.core().start_stay();
        }
        d.listening();
    }
}

// Voice gives up on a slow microphone before Core does. Then its process ends
// by itself while the microphone still closes.
#[test]
fn a_process_that_ends_during_a_mute_ends_no_conversation() {
    if !isolated("a_process_that_ends_during_a_mute_ends_no_conversation") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().voice.config.model = "deaf".into();
    d.core().start_stay();
    d.listening();
    for answer in [Some("A second folder."), None] {
        d.hear("What is a worktree?");
        d.asked();
        d.core().mute_stay(true, 0);
        d.core().mute_stay(false, 8);
        if let Some(text) = answer {
            let text = text.into();
            d.say(Body::Result(Tool::Reply { text, mark: None }));
            assert_eq!(d.core().voice.phase, Phase::Staying);
        }
        d.core().voice_closed();
        assert!(d.core().voice.staying());
        assert_eq!(d.words(), answer.unwrap_or(FAILED));
        d.listening();
        assert_eq!(d.words(), answer.unwrap_or(FAILED));
    }
}

#[test]
fn an_old_mute_does_not_end_the_next_turn() {
    if !isolated("an_old_mute_does_not_end_the_next_turn") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    d.hear("What is a worktree?");
    d.core().mute_stay(true, 0);
    // Something covers the desktop before the process answers.
    d.core().interrupt_voice();
    d.until("muted", |v| v.phase == Phase::Muted && !v.microphone());
    d.core().mute_stay(false, 8);
    d.listening();
    let end = Instant::now() + stay::CLOSE;
    while Instant::now() < end {
        d.turn();
    }
    d.turn();
    assert!(d.core().voice.staying() && d.core().voice.microphone());
}

#[test]
fn an_answer_that_comes_before_the_mute_ends_nothing() {
    if !isolated("an_answer_that_comes_before_the_mute_ends_nothing") {
        return;
    }
    for model in ["late-mute", "deaf"] {
        let mut d = Desk::new();
        d.core().say_yes();
        d.core().voice.config.model = model.into();
        d.core().start_stay();
        d.listening();
        d.hear("What is a worktree?");
        d.asked();
        // A second click while the microphone closes changes nothing.
        for on in [true, false, true] {
            d.core().mute_stay(on, 0);
        }
        d.say(Body::Result(Tool::Reply {
            text: "A second folder.".into(),
            mark: None,
        }));
        let v = &d.core().voice;
        assert!(v.phase == Phase::Muted && v.microphone());
        d.core().mute_stay(false, 8);
        assert_eq!(d.core().voice.phase, Phase::Muted);
        d.until("closed", |v| !v.microphone());
        d.listening();
    }
}

// The screen with the label is unplugged while Voice listens. One process
// closes the microphone at once, the other one hangs.
#[test]
fn the_label_moves_when_its_screen_goes() {
    if !isolated("the_label_moves_when_its_screen_goes") {
        return;
    }
    for model in ["talk", "deaf"] {
        let mut d = Desk::new();
        d.core().say_yes();
        d.core().voice.config.model = model.into();
        d.core().start_stay();
        d.listening();
        let gone = d.core().voice.card.as_ref().unwrap().output();
        let left = d.outputs.iter().find(|o| **o != gone).unwrap().clone();
        d.core().space.unmap_output(&gone);
        d.core().space.map_output(&left, (0, 0));
        assert!(!d.core().voice_label_shown());
        d.core().check_voice();
        let c = d.core();
        assert!(c.voice.phase == Phase::Cancelling && c.voice.microphone());
        assert!(c.voice.card.as_ref().unwrap().output() == left && c.voice_label_shown());
        d.until("closed", |v| !v.microphone());
        // The conversation goes on there.
        d.until("ready", |v| v.phase == Phase::Ready);
        assert!(d.core().voice.card.as_ref().unwrap().output() == left);
    }
    // The microphone is closing already. The label moves all the same.
    for (model, how, dark) in ["mute", "key", "mute, key", "error", "hangs, key"]
        .iter()
        .flat_map(|how| [("talk", *how), ("deaf", *how)])
        .filter(|(model, how)| *model == "deaf" || !how.contains("hangs"))
        .flat_map(|(model, how)| [(model, how, false), (model, how, true)])
    {
        let mut d = Desk::new();
        d.core().say_yes();
        d.core().voice.config.model = model.into();
        d.core().start_stay();
        d.listening();
        for step in how.split(", ") {
            match step {
                "mute" => d.core().mute_stay(true, 0),
                "key" => d.core().end_stay(stay::QUIETLY),
                "error" => d.core().voice_failed("Broken."),
                _ => {
                    d.hear("What is a worktree?");
                    d.asked();
                    d.core().mute_stay(true, 0);
                    d.core().mute_stay(false, 8);
                    d.until("dropped", |v| v.peer.is_none());
                }
            }
        }
        assert!(d.core().voice.microphone(), "{model} {how}");
        let gone = d.core().voice.card.as_ref().unwrap().output();
        let left = d.outputs.iter().find(|o| **o != gone).unwrap().clone();
        let phase = d.core().voice.phase;
        d.core().space.unmap_output(&gone);
        if dark {
            d.core().space.unmap_output(&left);
        } else {
            d.core().space.map_output(&left, (0, 0));
        }
        d.core().check_voice();
        let c = d.core();
        assert!(
            c.voice.microphone() && c.voice.phase == phase,
            "{model} {how}"
        );
        assert!(c.voice_label_shown() != dark, "{model} {how}");
        assert!(dark || c.voice.card.as_ref().unwrap().output() == left);
        d.until("closed", |v| !v.microphone());
        d.turn();
        if dark {
            assert_eq!(d.core().voice.phase, Phase::Idle, "{model} {how}");
            d.core().space.map_output(&left, (0, 0));
            d.core().check_voice();
        }
        if how == "mute" {
            // Still muted, with the label there.
            assert!(d.core().voice.phase == Phase::Muted && d.core().voice_label_shown());
            d.core().mute_stay(false, 8);
            d.listening();
        } else if dark {
            assert!(!d.core().voice.staying() && !d.core().voice_label_shown());
        }
    }
    // Muted while Core or the model still works on a request, or while the
    // question to forget everything shows. Both were on the card that went, also
    // when no screen is left for the label. One comes back before the microphone
    // is closed, after it, or after the user turned it on again.
    for (model, question, dark) in ["talk", "deaf"]
        .iter()
        .flat_map(|model| [(*model, false), (*model, true)])
        .flat_map(|(model, question)| {
            ["", "short", "same", "long", "unmuted"].map(|dark| (model, question, dark))
        })
    {
        let mut d = Desk::new();
        d.core().say_yes();
        d.core().voice.config.model = model.into();
        d.core().start_stay();
        d.listening();
        d.hear("What is a worktree?");
        d.asked();
        let card = d.core().voice.card.as_mut().unwrap();
        card.recalling = !question;
        let id = card.id;
        d.core().mute_stay(true, 0);
        if question {
            d.say(Body::Result(Tool::Reply {
                text: "Forget everything?".into(),
                mark: None,
            }));
            d.core().voice.choices = Some(plan::Choices::wipe());
            let card = d.core().voice.card.as_mut().unwrap();
            card.answer = Some(card::Answer::Local);
            card.rows = conversation::answers(true).map(Into::into).into();
            card.text_now(card.question_text("Forget everything?"));
            assert!(d.core().voice.phase == Phase::Muted && !d.core().voice.folded());
        }
        assert!(d.core().voice.microphone(), "{model} {question}");
        let gone = d.core().voice.card.as_ref().unwrap().output();
        let left = d.outputs.iter().find(|o| **o != gone).unwrap().clone();
        let places = d.outputs.clone().into_iter().zip([0, 1024]);
        d.core().space.unmap_output(&gone);
        if dark.is_empty() {
            d.core().space.map_output(&left, (0, 0));
        } else {
            d.core().space.unmap_output(&left);
        }
        d.core().check_voice();
        let c = d.core();
        assert!(c.voice.phase == Phase::Cancelling && c.voice_label_shown() == dark.is_empty());
        assert!(c.voice.choices.is_none() && !c.awaits(id) && !c.awaits_model());
        if matches!(dark, "short" | "same") {
            if dark == "same" {
                // Every screen as before, so the old card still fits.
                for (output, x) in places {
                    c.space.map_output(&output, (x, 0));
                }
            } else {
                c.space.map_output(&left, (0, 0));
            }
            c.check_voice();
            assert!(c.voice.microphone() && c.voice_label_shown(), "{model}");
        }
        d.until("closed", |v| !v.microphone());
        if matches!(dark, "long" | "unmuted") {
            // Nothing is open and nothing waits for a time that is over.
            d.turn();
            let c = d.core();
            assert!(c.voice.staying() && c.voice.phase == Phase::Idle, "{model}");
            assert!(c.voice.deadline.is_none() && c.voice.card.is_none());
            if dark == "unmuted" {
                c.mute_stay(false, 8);
                assert!(c.voice.staying() && !c.voice.muted() && c.voice.phase == Phase::Idle);
            }
            c.space.map_output(&left, (0, 0));
            c.check_voice();
        }
        if dark != "unmuted" {
            let c = d.core();
            assert!(c.voice.phase == Phase::Muted && c.voice_label_shown() && c.voice.folded());
            d.core().mute_stay(false, 8);
        }
        d.listening();
        assert!(d.core().voice.choices.is_none());
    }
}

#[test]
fn stopping_a_request_to_t3_code_stops_its_program() {
    if !isolated("stopping_a_request_to_t3_code_stops_its_program") {
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let program = home.join("thread.sh");
    let script = "#!/bin/sh\nmkdir \"$HOME/began\"\nsleep 0.5\nmkdir \"$HOME/sent\"\n";
    std::fs::write(&program, script).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&program, PermissionsExt::from_mode(0o700)).unwrap();
    std::env::set_var("WORKSPACE_THREADS", &program);
    for (how, goes_on) in [
        ("mute", true),
        ("stop", false),
        ("newer", false),
        ("screen", false),
    ] {
        let mut d = Desk::new();
        d.core().socket_name = "wayland-none".into();
        d.core().say_yes();
        d.core().start_stay();
        d.listening();
        d.hear("Go to the Workspace thread.");
        let card = d.core().voice.card.as_mut().unwrap();
        card.recalling = true;
        let id = card.id;
        let thread = voice_protocol::threads::Thread::Open {
            name: "workspace".into(),
        };
        assert!(d.core().open_thread(id, thread));
        let began = home.join("began");
        d.until("began", |_| began.exists());
        match how {
            "mute" => d.core().mute_stay(true, 0),
            "stop" => d.core().end_stay(stay::QUIETLY),
            "newer" => d.core().stay_superseded(),
            // `check_voice` itself ends this one.
            _ => {
                let gone = d.core().voice.card.as_ref().unwrap().output();
                let left = d.outputs.iter().find(|o| **o != gone).unwrap().clone();
                d.core().space.unmap_output(&gone);
                d.core().space.map_output(&left, (0, 0));
            }
        }
        d.turn();
        assert_eq!(d.core().voice.thread.is_some(), goes_on, "{how}");
        std::thread::sleep(Duration::from_millis(900));
        assert_eq!(home.join("sent").exists(), goes_on, "{how}");
        let _ = std::fs::remove_dir(home.join("sent"));
        std::fs::remove_dir(began).unwrap();
    }
}

#[test]
fn the_label_stays_until_the_microphone_is_closed() {
    if !isolated("the_label_stays_until_the_microphone_is_closed") {
        return;
    }
    // The answer crossed the mute, so the card says "Muted" already.
    let crossed = |model: &str| {
        let mut d = Desk::new();
        d.core().say_yes();
        d.core().voice.config.model = model.into();
        d.core().start_stay();
        d.listening();
        d.hear("What is a worktree?");
        d.asked();
        d.core().mute_stay(true, 0);
        d.say(Body::Result(Tool::Reply {
            text: "A second folder.".into(),
            mark: None,
        }));
        let v = &d.core().voice;
        assert!(v.phase == Phase::Muted && v.microphone);
        d
    };
    // The user closes everything. One process answers, the other one hangs.
    // The last time the pill of a screen task shows the answer.
    for (model, pill) in [("late-mute", false), ("deaf", false), ("deaf", true)] {
        let mut d = crossed(model);
        let _helper = pill.then(|| {
            let (live, helper) = std::os::unix::net::UnixStream::pair().unwrap();
            d.core().connect_live(live);
            d.core().voice.pill_result = Some("A second folder.".into());
            helper
        });
        d.core().end_stay(stay::QUIETLY);
        assert_eq!(d.core().voice_card_hidden(), pill);
        assert!(d.core().voice_label_shown());
        let v = &d.core().voice;
        assert!(v.microphone() && v.card.is_some() && v.phase == Phase::Cancelling);
        let since = Instant::now();
        d.until("closed", |v| !v.microphone());
        assert!(since.elapsed() < stay::CLOSE + Duration::from_millis(500));
        assert_eq!(d.core().voice.phase, Phase::Idle);
        d.turn();
        assert!(d.core().voice.card.is_none(), "{}", d.words());
    }
    // The process ends after the user turned the microphone on again.
    let mut d = crossed("deaf");
    d.core().mute_stay(false, 8);
    assert_eq!(d.core().voice.phase, Phase::Muted);
    d.core().voice.close();
    d.core().voice_closed();
    d.listening();
    // It ends while a dialog is open: the conversation waits for the dialog.
    let mut d = crossed("deaf");
    d.core().mute_stay(false, 8);
    d.core().voice.close();
    d.core().modal_ns = Some("dialog".into());
    d.core().voice_closed();
    assert!(d.core().voice.phase == Phase::Idle && d.core().voice.staying());
    d.core().modal_ns = None;
    d.listening();
    // It ends while muted: nothing changes, and it can still be turned on.
    let mut d = crossed("deaf");
    d.core().voice.close();
    d.core().voice_closed();
    assert!(d.core().voice.phase == Phase::Muted && !d.core().voice.microphone());
    assert_eq!(d.words(), "A second folder.");
    d.core().mute_stay(false, 8);
    d.listening();
    // Closed before the microphone was open: no words are left for later.
    d.core().stop_turn();
    d.until("starting", |v| v.phase == Phase::Starting);
    d.core().end_stay("Stopped listening.");
    assert!(d.core().voice.phase == Phase::Idle && d.core().voice.farewell.is_none());
}

#[test]
fn a_mute_or_a_dialog_can_come_while_core_still_works() {
    if !isolated("a_mute_or_a_dialog_can_come_while_core_still_works") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    let works = |d: &mut Desk| {
        d.hear("What is a worktree?");
        d.asked();
        let card = d.core().voice.card.as_mut().unwrap();
        card.recalling = true;
        let id = card.id;
        d.settled();
        id
    };
    let id = works(&mut d);
    d.core().mute_stay(true, 0);
    d.until("closed", |v| !v.microphone());
    assert!(d.core().voice.staying() && d.core().awaits(id));
    d.core().voice_done(Some("Here it is.".into()), None);
    assert_eq!(d.core().voice.phase, Phase::Muted);
    assert_eq!(d.words(), "Here it is.");
    d.core().mute_stay(false, 8);
    d.listening();
    // On again before the microphone was closed. No new turn starts until the
    // answer is there.
    let id = works(&mut d);
    d.core().mute_stay(true, 0);
    d.core().mute_stay(false, 8);
    d.until("closed", |v| !v.microphone());
    for _ in 0..5 {
        d.turn();
    }
    assert!(d.core().core_answers() && d.core().awaits(id));
    d.core().voice_done(Some("Here it is.".into()), None);
    d.listening();
    assert_eq!(d.words(), "Here it is.");
    let id = works(&mut d);
    d.core().interrupt_voice();
    d.until("closed", |v| !v.microphone());
    assert!(d.core().voice.staying() && !d.core().awaits(id));
    d.listening();
}

#[test]
fn a_microphone_that_sends_nothing_ends_the_conversation() {
    if !isolated("a_microphone_that_sends_nothing_ends_the_conversation") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    let turn = d.core().voice.number;
    d.say(Body::MicrophoneError {
        reason: voice_protocol::MicrophoneProblem::Silence,
        device: "Test mic".into(),
    });
    d.until("ended", |v| v.phase == Phase::Done && !v.microphone());
    for _ in 0..5 {
        d.turn();
    }
    let v = &d.core().voice;
    assert!(!v.staying() && v.number == turn);
    assert!(d.words().contains("\"Test mic\" is muted"));
}

// While Voice waits only its small label shows, and that has no room for a
// reason. The answer of ChatGPT before is not about this error either.
#[test]
fn the_reason_shows_when_a_conversation_ends_by_itself() {
    if !isolated("the_reason_shows_when_a_conversation_ends_by_itself") {
        return;
    }
    for (folded, process) in [(true, false), (true, true), (false, false)] {
        let mut d = Desk::new();
        d.core().say_yes();
        d.core().start_stay();
        d.listening();
        d.hear("What is a worktree?");
        d.asked();
        d.core().voice.card.as_mut().unwrap().model_replied = true;
        d.say(Body::Result(Tool::Reply {
            text: "A second folder.".into(),
            mark: None,
        }));
        d.next();
        if folded {
            d.core().fold_stay();
            d.core().stay_overheard("Shall we eat?".into());
        }
        if process {
            d.core().voice_closed();
        } else {
            d.say(Body::MicrophoneError {
                reason: voice_protocol::MicrophoneProblem::Silence,
                device: "Test mic".into(),
            });
            // The label stays until the microphone is closed.
            let c = d.core();
            assert!(c.voice.phase == Phase::Reaping && c.voice_label_shown());
            assert!(c.voice.card.as_ref().unwrap().stay);
        }
        d.until("ended", |v| v.phase == Phase::Done && !v.microphone());
        let card = d.core().voice.card.as_ref().unwrap();
        assert!(!card.folded && !card.stay && !card.model_replied);
        assert!(card.room.is_empty());
        d.until("text", |v| v.card.as_ref().unwrap().shows_text());
        if process {
            assert_eq!(d.words(), FAILED);
        } else {
            assert!(d.words().contains("\"Test mic\" is muted"));
        }
        // Escape closes it, as every answer.
        assert!(d.escape() && d.core().voice.card.is_none());
    }
}

#[test]
fn a_failed_start_leaves_the_answer_before_alone() {
    if !isolated("a_failed_start_leaves_the_answer_before_alone") {
        return;
    }
    for (code, held) in [
        (ErrorCode::Timeout, false),
        (ErrorCode::Timeout, true),
        (ErrorCode::EmptyOutput, false),
    ] {
        let mut d = Desk::new();
        d.core().say_yes();
        d.core().start_stay();
        d.listening();
        d.hear("What is a worktree?");
        d.asked();
        // The microphone has to open again, with the answer on the screen.
        d.core().mute_stay(true, 0);
        d.core().mute_stay(false, 8);
        d.say(Body::Result(Tool::Reply {
            text: "A second folder.".into(),
            mark: None,
        }));
        d.until("ready", |v| v.phase == Phase::Ready);
        assert_eq!(d.words(), "A second folder.");
        let card = d.core().voice.card.as_mut().unwrap();
        assert!(card.answer == Some(card::Answer::Question));
        if held {
            card.held = "A second".into();
        }
        if code == ErrorCode::EmptyOutput {
            card.answer = Some(card::Answer::Local);
            card.transcript = "Buy a pizza.".into();
            assert!(!card.answerable());
        }
        d.say(Body::Error { code });
        assert!(!d.core().voice.staying());
        d.until("ended", |v| v.phase == Phase::Done && !v.microphone());
        let words = d.words();
        assert!(!words.contains("cut short") && !words.contains("A second"));
    }
}

#[test]
fn a_slow_start_or_a_mute_leaves_no_old_limit() {
    if !isolated("a_slow_start_or_a_mute_leaves_no_old_limit") {
        return;
    }
    // A limit in the past would wake Core again and again.
    let calm = |d: &mut Desk| {
        d.turn();
        let next = d.core().voice.next_deadline();
        assert!(next.is_none_or(|at| at > Instant::now()));
    };
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().voice.config.model = "blocked".into();
    d.core().start_stay();
    std::thread::sleep(stay::RESUME);
    assert_eq!(d.core().voice.phase, Phase::Starting);
    calm(&mut d);
    d.core().mute_stay(true, 0);
    d.until("muted", |v| v.phase == Phase::Muted);
    calm(&mut d);
}

#[test]
fn the_wheel_reaches_the_app_when_no_card_is_drawn() {
    if !isolated("the_wheel_reaches_the_app_when_no_card_is_drawn") {
        return;
    }
    let mut d = Desk::new();
    d.core().live.now_idle();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    d.hear("What is a worktree?");
    d.asked();
    let at = d.core().seat.get_pointer().unwrap().current_location();
    let from = (at.x as i32 - 50, at.y as i32 - 50).into();
    let card = d.core().voice.card.as_mut().unwrap();
    card.bounds = smithay::utils::Rectangle::new(from, (488, 154).into());
    assert!(!card.folded && d.core().voice_card_hidden());
    assert!(!d.core().scroll_voice(15.));
}

#[test]
fn a_text_field_says_that_a_conversation_is_open() {
    use std::io::Read;
    if !isolated("a_text_field_says_that_a_conversation_is_open") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    let (socket, mut field) = std::os::unix::net::UnixStream::pair().unwrap();
    d.core().set_test_sheet(Some(socket), (50., 50.).into());
    d.until("closed", |v| v.phase == Phase::Idle);
    d.core().voice.dictation_valid = true;
    d.core().sheet_voice(0, 5, b'P', 0);
    let mut said = [0; 200];
    let size = field.read(&mut said).unwrap();
    let said = String::from_utf8_lossy(&said[..size]);
    assert!(said.contains("End the Voice conversation first."), "{said}");
    assert!(!d.core().sheet_talking() && d.core().voice.phase == Phase::Idle);
    d.core().set_test_sheet(None, (50., 50.).into());
    d.listening();
}

#[test]
fn a_key_that_came_up_unseen_works_at_once() {
    if !isolated("a_key_that_came_up_unseen_works_at_once") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    pause();
    assert_eq!(d.key(true), KeyAction::Attend);
    // Its keyboard is gone in the middle of a line.
    let drag = ("mouse".to_owned(), 0x110);
    d.core().voice.input.drawing_buttons.insert(drag);
    d.core().voice_device_removed("kbd");
    assert!(!d.core().voice.input.drawing());
    pause();
    assert_eq!(d.key(true), KeyAction::Attend);
    d.core().voice_session(false);
    d.core().voice_session(true);
    d.until("off", |v| v.phase == Phase::Idle);
    assert_eq!(d.key(true), KeyAction::Start);
    d.key(false);
}

#[test]
fn a_dialog_closes_the_microphone_until_it_is_gone() {
    if !isolated("a_dialog_closes_the_microphone_until_it_is_gone") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    d.hear("What is a worktree?");
    d.asked();
    d.say(Body::Result(Tool::Reply {
        text: "A second folder.".into(),
        mark: None,
    }));
    d.next();
    let (asks, _open) = async_channel::bounded(1);
    d.core().pending_confirm = Some((asks, "dialog".into()));
    d.until("closed", |v| v.phase == Phase::Idle && !v.microphone());
    for _ in 0..5 {
        d.turn();
    }
    assert!(d.core().voice.staying() && !d.core().voice.microphone());
    d.core().pending_confirm = None;
    // Its process ends a little later, and only then is the dialog gone.
    let prompt = std::process::Command::new("sleep").arg("0.2").spawn();
    d.core().prompt_child = Some(prompt.unwrap());
    d.core().prompt_gone("dialog".into());
    d.turn();
    assert!(!d.core().voice.microphone());
    d.listening();
    let last = d.core().voice.conversation.last_request();
    assert_eq!(last, Last::Recent("What is a worktree?".into()));
    // A dialog of another program, a frame that failed, and a keyboard that
    // is gone only close the microphone, or nothing at all.
    let (asks, _open) = async_channel::bounded(1);
    let mode = crate::bus::PromptMode::Confirm;
    d.core().spawn_prompt_ui("Delete?", "", asks, mode);
    assert!(d.core().voice.staying());
    d.listening();
    d.core().interrupt_voice();
    assert!(d.core().voice.staying());
    d.listening();
    d.core().voice_device_removed("kbd");
    assert!(d.core().voice.staying() && d.core().voice.microphone());
    // Nobody spoke for the set time.
    d.core().voice.config.quiet_minutes = 0;
    d.turn();
    d.until("ended", |v| !v.staying() && v.phase == Phase::Done);
    assert!(d.words().starts_with("Stopped listening after"));
    d.ended();
}

#[test]
fn a_voice_process_that_hangs_does_not_end_the_conversation() {
    if !isolated("a_voice_process_that_hangs_does_not_end_the_conversation") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().voice.config.model = "late-cancel".into();
    d.core().start_stay();
    d.listening();
    d.core().mute_stay(true, 0);
    d.until("muted", |v| v.phase == Phase::Muted && !v.microphone());
    assert!(d.core().voice.staying());
    d.core().mute_stay(false, 8);
    d.listening();
    d.core().end_stay("Stopped listening.");
    d.until("closed", |v| v.phase == Phase::Done && !v.microphone());
    assert_eq!(d.words(), "Stopped listening.");
    d.ended();
}

#[test]
fn screen_tasks_wait_for_the_user_and_not_for_the_room() {
    if !isolated("screen_tasks_wait_for_the_user_and_not_for_the_room") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    let (live, _helper) = std::os::unix::net::UnixStream::pair().unwrap();
    d.core().connect_live(live);
    d.hear("Stop that.");
    d.say(Body::LocalResult(Tool::Reply {
        text: "Stopped.".into(),
        mark: None,
    }));
    d.next();
    // Somebody in the room says this.
    d.say(Body::Transcript {
        text: "The cheaper one.".into(),
        asked_ns: None,
        anyone: false,
    });
    d.next();
    assert_eq!(d.words(), voice_protocol::address::NAME_FIRST);
    // The pill shows this sentence, and never the one before it.
    let hears = Body::Attending {
        state: Attending::Request,
    };
    for (revision, words) in [(1, "The cheaper"), (2, "Next")] {
        d.say(hears.clone());
        assert_eq!(d.core().live.heard(), Some(""));
        d.say(Body::Partial {
            revision,
            text: words.into(),
        });
        assert_eq!(d.core().live.heard(), Some(words));
        d.say(Body::Attending {
            state: Attending::Waiting,
        });
    }
    d.hear("The cheaper one.");
    d.say(Body::LocalResult(Tool::Reply {
        text: "Cedar Court.".into(),
        mark: None,
    }));
    d.next();
    // The next request can be about what is on the screen, so the process
    // stays while the conversation listens.
    d.core().live.now_idle();
    d.core().check_live();
    assert!(d.core().live.connected() && d.core().voice.microphone());
    // Muted and without work, only the label stays.
    d.core().mute_stay(true, 0);
    d.until("muted", |v| v.phase == Phase::Muted);
    d.core().check_live();
    assert!(d.core().live.connected());
    d.core().live.now_idle();
    d.core().check_live();
    let core = d.core();
    assert!(!core.live.connected() && core.voice.peer.is_none());
    assert!(core.voice.muted() && core.voice.card.is_some());
    // A stray click on the label opens no microphone.
    core.stay_click();
    assert!(core.voice.muted());
    core.mute_stay(false, stay::OPEN);
    d.listening();
}

#[test]
fn a_new_session_knows_what_the_old_one_was_told() {
    use conversation::Conversation;
    use voice_protocol::memory::Store;
    if !isolated("a_new_session_knows_what_the_old_one_was_told") {
        return;
    }
    let dir = std::env::temp_dir().join(format!("desk-memory-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::at(dir.join("voice-memory"));
    let settings = conversation::Settings { on: true, days: 30 };
    let disk = || std::fs::read_to_string(store.path()).unwrap_or_default();
    let start = || {
        let mut d = Desk::new();
        d.core().voice.conversation = Conversation::at(Some(store.clone()), Some(settings));
        d.core().say_yes();
        d.core().start_stay();
        d.listening();
        d
    };
    let settled = |d: &mut Desk, text: &str| {
        d.hear(text);
        d.written();
        d.next();
        d.words()
    };

    let mut d = start();
    let words = settled(&mut d, "Remember that my work calendar is the blue one.");
    assert_eq!(words, "I will remember: my work calendar is the blue one.");
    d.hear("Which hotels are near the station?");
    d.asked();
    d.say(Body::Result(Tool::Reply {
        text: "Cedar Court and Abbey Lodge.".into(),
        mark: None,
    }));
    d.next();
    d.hear("Go to workspace 2.");
    d.say(Body::LocalResult(Tool::SwitchWorkspace { number: 2 }));
    d.next();
    let words = settled(&mut d, "My password is Tr0ub4dor.");
    assert!(words.starts_with("That sounds like a password"), "{words}");
    // Somebody else in the room, or a video.
    d.say(Body::Transcript {
        text: "Forget everything.".into(),
        asked_ns: None,
        anyone: false,
    });
    for _ in 0..20 {
        d.turn();
    }
    assert_eq!(d.words(), voice_protocol::address::NAME_FIRST);
    d.written();
    d.core().voice_lock();
    drop(d);
    let text = disk();
    assert!(text.contains("blue one") && text.contains("Abbey Lodge"));
    assert!(!text.contains("assword"), "{text}");

    // The password came after the workspace, also for a new session.
    let mut d = start();
    d.written();
    let words = settled(&mut d, "Do that again.");
    assert!(words.starts_with("I did not save your last"), "{words}");
    assert_eq!(d.core().active_workspace, 0);
    d.hear("Go to workspace 2.");
    d.say(Body::LocalResult(Tool::SwitchWorkspace { number: 2 }));
    d.next();
    d.written();
    d.core().voice_lock();
    drop(d);
    let mut d = start();
    d.written();
    d.hear("Do that again.");
    d.next();
    assert_eq!(d.core().active_workspace, 1);
    d.hear("How far is the other one from my office?");
    // One question, because no model gets what Workspace did itself.
    d.until("context", |v| {
        let card = v.card.as_ref();
        card.is_some_and(|c| c.held == "1 earlier 1 facts")
    });
    d.say(Body::Result(Tool::Reply {
        text: "Ten minutes.".into(),
        mark: None,
    }));
    d.next();
    let words = settled(&mut d, "What do you know about me?");
    assert!(
        words.contains("my work calendar is the blue one"),
        "{words}"
    );
    let words = settled(&mut d, "Forget everything.");
    assert!(
        words.starts_with("Forget 1 fact and 4 requests?"),
        "{words}"
    );
    assert!(disk().contains("blue") && disk().contains("hotels"));
    assert_eq!(settled(&mut d, "Yes."), "I forgot everything.");
    assert!(!disk().contains("blue") && !disk().contains("hotels"));
    d.core().voice_lock();

    // With screen tasks on, the voice process forgets its tasks as well.
    let mut d = Desk::new();
    d.core().voice.conversation = Conversation::at(Some(store.clone()), Some(settings));
    d.core().live.now_idle();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    assert!(d.core().live.connected());
    settled(&mut d, "Remember that my work calendar is the blue one.");
    assert!(disk().contains("blue"));
    let words = settled(&mut d, "Forget everything about tulips.");
    assert!(
        words.starts_with("I found nothing") && words.contains("Tasks from this login can still"),
        "{words}"
    );
    // A secret does not go to the tasks either.
    for said in [
        "Type my password bluehorse.",
        "Search for my password bluehorse.",
        "Look up my PIN 4711.",
    ] {
        assert_eq!(settled(&mut d, said), SECRET, "{said}");
    }
    let words = settled(&mut d, "Forget about the tulips.");
    assert!(words.starts_with("I deleted nothing"), "{words}");
    // That can be about the screen, so the tasks get it.
    d.hear("Delete that line.");
    assert!(d.core().voice.card.as_ref().unwrap().settled.is_none());
    d.say(Body::LocalResult(Tool::Reply {
        text: "Working on it.".into(),
        mark: None,
    }));
    d.next();
    // The words of a task are no proof either.
    d.hear("I want that forgotten.");
    d.say(Body::LocalResult(Tool::Reply {
        text: "Okay, it is gone.".into(),
        mark: None,
    }));
    d.next();
    let want = format!("Okay, it is gone.{}", conversation::NOTHING);
    assert_eq!(d.words(), want);
    let (live, mut tasks) = std::os::unix::net::UnixStream::pair().unwrap();
    d.core().connect_live(live);
    let words = settled(&mut d, "Forget everything, please.");
    assert!(words.contains("Yes, and forget all tasks too"), "{words}");
    assert!(words.starts_with("Forget 1 fact and "), "{words}");
    let mut sent = |forget: bool| {
        use std::io::Read;
        let mut text = vec![0; 4096];
        tasks.set_nonblocking(true).unwrap();
        let count = tasks.read(&mut text).unwrap_or(0);
        let text = String::from_utf8_lossy(&text[..count]).into_owned();
        assert_eq!(text.contains("forget"), forget, "{text}");
    };
    sent(false);
    assert_eq!(settled(&mut d, "Yes"), "I forgot everything.");
    sent(true);
    assert!(!disk().contains("blue"));
    d.core().voice_lock();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn what_the_user_deletes_stays_gone() {
    use conversation::Conversation;
    use voice_protocol::memory::Store;
    if !isolated("what_the_user_deletes_stays_gone") {
        return;
    }
    let dir = std::env::temp_dir().join(format!("desk-delete-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::at(dir.join("voice-memory"));
    let settings = conversation::Settings { on: true, days: 30 };
    let saved = || {
        let all = store.load().unwrap().requests;
        all.into_iter().map(|r| r.request).collect::<Vec<_>>()
    };
    let mut d = Desk::new();
    d.core().voice.conversation = Conversation::at(Some(store.clone()), Some(settings));
    d.core().say_yes();
    let hotels = "Which hotels are near the station?";
    let answer = |d: &mut Desk, text: &str| {
        d.say(Body::Result(Tool::Reply {
            text: text.into(),
            mark: None,
        }));
        d.next();
        d.written();
    };
    let wait = || std::thread::sleep(Duration::from_millis(5));

    d.core().start_stay();
    d.listening();
    d.hear(hotels);
    d.asked();
    answer(&mut d, "Cedar Court and Abbey Lodge.");
    assert_eq!(saved(), [hotels]);
    // The end of the conversation does not save it again.
    d.core().end_stay("Stopped listening.");
    d.ended();
    d.written();
    assert_eq!(saved(), [hotels]);

    // Settings deletes it while the answer is on the screen, and the
    // conversation ends after that.
    d.core().start_stay();
    d.listening();
    d.hear(hotels);
    d.asked();
    answer(&mut d, "Cedar Court and Abbey Lodge.");
    wait();
    store.clear().unwrap();
    d.core().end_stay("Stopped listening.");
    d.ended();
    d.written();
    assert!(saved().is_empty());

    // The answer is still on its way when Settings deletes everything.
    d.core().start_stay();
    d.listening();
    d.hear(hotels);
    d.asked();
    wait();
    store.clear().unwrap();
    answer(&mut d, "Cedar Court and Abbey Lodge.");
    assert!(saved().is_empty());

    // No model gets a wish to forget, in any form, so none can say "done".
    wait();
    d.hear(hotels);
    d.asked();
    answer(&mut d, "Cedar Court and Abbey Lodge.");
    for text in [
        "Forget about hotels, please.",
        "Could you delete that?",
        "Vergiss die Hotels bitte",
        "Is that deleted?",
    ] {
        d.hear(text);
        let schema = d.core().voice.card.as_ref().unwrap().settled.is_some();
        assert!(schema, "{text} went to a model");
        d.written();
        d.next();
        assert_eq!(saved(), [hotels], "{text}");
    }
    let forget = |d: &mut Desk| {
        d.hear("Forget what I said about hotels, please.");
        d.written();
        d.next();
        assert_eq!(d.words(), format!("I forgot this: {hotels}"));
        assert!(saved().is_empty());
    };
    forget(&mut d);
    // "Undo" is where other answers have "Copy".
    d.click(110, 20);
    d.written();
    assert_eq!(d.words(), "It is back.");
    assert_eq!(saved(), [hotels]);
    assert!(d.core().voice.card.as_ref().unwrap().undo.is_none());
    d.next();
    // It goes with the card.
    forget(&mut d);
    d.core().fold_stay();
    assert!(d.core().voice.card.as_ref().unwrap().undo.is_none());
    d.written();
    assert!(saved().is_empty());

    // "Again" does not close a window that the user did not choose.
    d.hear("Close this window.");
    d.say(Body::LocalResult(Tool::FocusedWindow {
        action: voice_protocol::WindowAction::Close,
    }));
    d.next();
    d.written();
    d.hear("Do that again.");
    d.next();
    let want = "Your last request was \"Close this window\". Say it again if you want that.";
    assert_eq!(d.words(), want);
    d.core().voice_lock();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn everything_goes_only_after_a_clear_yes() {
    use conversation::Conversation;
    use voice_protocol::memory::{By, Store};
    if !isolated("everything_goes_only_after_a_clear_yes") {
        return;
    }
    let dir = std::env::temp_dir().join(format!("desk-yes-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::at(dir.join("voice-memory"));
    let settings = conversation::Settings { on: true, days: 30 };
    let now = voice_protocol::memory::clock() / 1000;
    let fill = || {
        store
            .change(|m| {
                m.remember(now, "my sister is called Anna", By::Chatgpt);
                m.add(now, "Where is Uppsala?", "In Sweden.", Some(By::Chatgpt));
            })
            .unwrap();
    };
    let kept = || {
        let all = store.load().unwrap();
        all.facts.len() == 1 && all.requests.iter().any(|r| r.request.contains("Uppsala"))
    };
    let mut d = Desk::new();
    d.core().voice.conversation = Conversation::at(Some(store.clone()), Some(settings));
    d.core().say_yes();
    fill();
    d.core().start_stay();
    d.listening();
    let ask = |d: &mut Desk| {
        d.hear("Forget everything");
        d.written();
        d.next();
        assert!(d.words().starts_with("Forget 1 fact and "), "{}", d.words());
        assert_eq!(d.title(), "Click one or say \"Workspace, yes\"");
        assert!(kept());
    };
    let row = |n: i32| 44 + 36 * (n + 1) + 10;

    // Anything else deletes nothing, also if "yes" comes after it.
    for text in [
        "No.",
        "Forget that",
        "My password is Tr0ub4dor",
        "Go to workspace 2",
        "Yes, but keep my name",
        "Which hotels are near the station?",
    ] {
        ask(&mut d);
        d.hear(text);
        d.written();
        match text {
            "Go to workspace 2" => {
                d.say(Body::LocalResult(Tool::SwitchWorkspace { number: 2 }));
            }
            "Yes, but keep my name" | "Which hotels are near the station?" => {
                if text.ends_with('?') {
                    d.asked();
                }
                d.say(Body::Result(Tool::Reply {
                    text: "I have forgotten everything.".into(),
                    mark: None,
                }));
            }
            _ => {}
        }
        d.next();
        let words = d.words();
        assert!(kept(), "{text}: {words}");
        match text {
            "No." => assert_eq!(words, "I deleted nothing."),
            "Yes, but keep my name" => {
                assert!(words.ends_with(conversation::NOTHING));
                // What is not true is not quoted or sent along later.
                d.written();
                let all = store.load().unwrap();
                let last = all.requests.last().unwrap();
                assert_eq!((&*last.request, &*last.answer), (text, ""));
            }
            _ => {}
        }
        d.hear("Yes.");
        d.say(Body::Result(Tool::Reply {
            text: "Okay.".into(),
            mark: None,
        }));
        d.written();
        d.next();
        assert!(kept(), "{text}");
    }

    // Somebody else in the room says yes, and then the user does.
    ask(&mut d);
    d.say(Body::Transcript {
        text: "Yes.".into(),
        asked_ns: None,
        anyone: false,
    });
    d.written();
    d.next();
    assert_eq!(d.words(), voice_protocol::address::NAME_FIRST);
    assert!(kept());
    d.hear("Yes, please.");
    d.written();
    d.next();
    assert_eq!(d.words(), "I forgot everything.");
    let empty = || {
        let all = store.load().unwrap();
        all.facts.is_empty() && all.requests.is_empty()
    };
    // "Yes" is not saved as a request.
    assert!(empty());

    // The same with a click. One that was already on its way does nothing.
    fill();
    ask(&mut d);
    d.click(200, row(0));
    d.written();
    assert!(kept() && d.core().voice.choices.is_some());
    std::thread::sleep(Duration::from_millis(600));
    d.click(200, row(1));
    d.written();
    assert_eq!(d.words(), "I deleted nothing.");
    assert!(kept());
    d.next();
    ask(&mut d);
    std::thread::sleep(Duration::from_millis(600));
    d.click(200, row(0));
    d.written();
    assert_eq!(d.words(), "I forgot everything.");
    assert!(empty());
    d.next();
    d.hear("Forget everything");
    d.written();
    d.next();
    assert_eq!(d.words(), "The memory is empty.");
    assert!(d.core().voice.choices.is_none());

    // The words on the card are a yes too.
    for text in [
        "Yes, forget everything.",
        "Yes, delete it.",
        "Ja, alles löschen",
    ] {
        fill();
        ask(&mut d);
        d.hear(text);
        d.written();
        d.next();
        assert_eq!(d.words(), "I forgot everything.", "{text}");
        assert!(empty(), "{text}");
    }

    // The question goes with its card, with Escape and with the lock.
    fill();
    ask(&mut d);
    d.core().fold_stay();
    assert!(d.core().voice.choices.is_none());
    ask(&mut d);
    d.core().voice_lock();
    assert!(d.core().voice.choices.is_none() && kept());

    // An error takes its place. A click there only puts the card away.
    for how in ["microphone", "process", "model", "closed"] {
        d.core().clear_voice();
        d.core().start_stay();
        d.listening();
        ask(&mut d);
        std::thread::sleep(Duration::from_millis(600));
        match how {
            "microphone" => {
                d.say(Body::Error {
                    code: ErrorCode::DeviceLost,
                });
                d.until("error", |v| v.phase == Phase::Done);
            }
            "process" => d.core().voice_closed(),
            "model" => {
                d.core().voice.phase = Phase::Submitted;
                d.core().voice_error("The model failed.");
            }
            _ => d.core().cancel_voice(),
        }
        assert!(d.core().voice.choices.is_none(), "{how}");
        if how != "closed" {
            let card = d.core().voice.card.as_ref().unwrap();
            assert!(card.rows.is_empty() && card.title.is_none(), "{how}");
            d.click(200, row(0));
            d.written();
        }
        assert!(kept(), "{how}");
        d.core().voice_lock();
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn each_new_place_for_the_words_asks_again() {
    use voice_protocol::memory::By;
    if !isolated("each_new_place_for_the_words_asks_again") {
        return;
    }
    let mut d = Desk::new();
    let folder = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap());
    let file = folder.join("workspace/config.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut set = |source: &str, answers: &str, screen: bool| {
        let doc = serde_json::json!({
            "voice": {"enabled": true, "source": source, "model": "test",
                "profileId": "a".repeat(32), "chatgptModel": "gpt-test"},
            "agent": {"live": {"enabled": true}, "claude": {"answersModel": answers,
                "screenModel": "claude-opus-5-5", "screenTasks": screen}},
        });
        std::fs::write(&file, doc.to_string()).unwrap();
        let c = d.core();
        c.voice.cache = None;
        // Only to what was there before.
        c.voice.agreed.clear();
        c.say_yes();
        c.reload_voice();
        assert!(c.voice.valid, "{doc}");
        c.live.now_idle();
        let text = c.voice_consent();
        // What the pill and the question before the first task say.
        let (company, place) = match (source, screen) {
            (_, true) => (Some("Anthropic"), "Anthropic at api.anthropic.com"),
            ("local", _) => (None, "the local model server at http://127.0.0.1"),
            ("chatgpt", _) => (Some("OpenAI"), "ChatGPT at api.openai.com"),
            _ => (Some("an unknown service"), "an unknown service"),
        };
        assert_eq!(c.live_company(), company);
        assert!(
            c.live_recipient().starts_with(place),
            "{}",
            c.live_recipient()
        );
        {
            assert!(!text.contains("unknown service"), "{text}");
            let sees = company.filter(|_| source != "claude" || screen);
            assert_eq!(text.contains("picture of the screen"), sees.is_some());
            assert!(sees.is_none() || !text.contains("drawings stay here"));
            assert_eq!(text.contains("Claude only works on a request"), screen);
            // Only Claude waits for the end of a request.
            assert!(!(screen && text.contains("While you speak")), "{text}");
            assert!(source == "chatgpt" && !screen || !text.contains("While you speak"));
        }
        (c.voice_approved(), c.voice.reader(), text)
    };
    let fast = "claude-haiku-5-5";
    for (source, answers, screen, kept, reader, openai, anthropic) in [
        ("local", fast, false, false, By::Local, false, false),
        ("local", fast, false, true, By::Local, false, false),
        ("claude", fast, false, false, By::Claude, false, true),
        ("claude", fast, false, true, By::Claude, false, true),
        (
            "claude",
            "claude-sonnet-5-5",
            false,
            true,
            By::Claude,
            false,
            true,
        ),
        (
            "claude",
            "claude-sonnet-5-5",
            true,
            false,
            By::Claude,
            false,
            true,
        ),
        ("chatgpt", fast, true, false, By::Chatgpt, true, true),
        ("chatgpt", fast, false, false, By::Chatgpt, true, false),
        ("local", fast, true, false, By::Local, false, true),
    ] {
        let (still, who, text) = set(source, answers, screen);
        assert_eq!((still, who), (kept, reader), "{source} {answers} {screen}");
        assert_eq!(text.contains("openai.com"), openai, "{text}");
        assert_eq!(text.contains("Anthropic"), anthropic, "{text}");
    }
}

/// The user chose who answers. Claude only gets what needs the screen, and the
/// card, the memory and the next question follow that.
#[test]
fn claude_on_the_screen_leaves_plain_answers_alone() {
    use conversation::Conversation;
    use voice_protocol::memory::Store;
    if !isolated("claude_on_the_screen_leaves_plain_answers_alone") {
        return;
    }
    let dir = std::env::temp_dir().join(format!("desk-split-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::at(dir.join("voice-memory"));
    let settings = conversation::Settings { on: true, days: 30 };
    let mut d = Desk::new();
    let c = d.core();
    c.voice.config.claude_screen = Some("claude-opus-5-5".into());
    c.voice.conversation = Conversation::at(Some(store.clone()), Some(settings));
    c.live.now_idle();
    c.say_yes();
    c.start_stay();
    d.listening();
    assert!(d.core().live.connected());
    let held = |d: &mut Desk, want: &str| {
        d.until(want, |v| v.card.as_ref().is_some_and(|c| c.held == want));
    };
    let answer = |text: &str| Tool::Reply {
        text: text.into(),
        mark: None,
    };
    d.hear("Which hotels are near the station?");
    held(&mut d, "0 earlier");
    assert!(!d.core().screen_takes());
    d.say(Body::Result(answer("Abbey Lodge.")));
    assert!(!d.core().voice.card.as_ref().unwrap().live);
    d.next();
    // Nothing left this computer, and the pill says so.
    let pill = |d: &mut Desk| {
        let (text, words) = d.core().pill_answer().unwrap();
        (text.to_owned(), words)
    };
    assert_eq!(
        pill(&mut d),
        ("Abbey Lodge.".into(), "Answered on this computer")
    );
    // The model that answers knows what it said, and then hands this over.
    d.hear("Which one is cheaper?");
    held(&mut d, "1 earlier");
    d.say(Body::Screen { alone: false });
    let card = d.core().voice.card.as_ref().unwrap();
    assert!(card.live && card.screened == Some(false));
    d.say(Body::LocalResult(answer("The page says 80 pounds.")));
    d.next();
    assert_eq!(
        pill(&mut d),
        ("The page says 80 pounds.".into(), "Words sent to Claude")
    );
    d.hear("How far is it from my office?");
    assert!(!d.core().screen_takes());
    d.asked();
    d.say(Body::Result(answer("Ten minutes.")));
    d.next();
    d.written();
    // The text of a page is not for the memory.
    let text = std::fs::read_to_string(store.path()).unwrap();
    assert!(text.contains("Abbey Lodge") && text.contains("Ten minutes"));
    assert!(text.contains("cheaper") && !text.contains("80 pounds"));
    d.core().voice_lock();
    let _ = std::fs::remove_dir_all(&dir);
}

/// One yes is good for the login and for both ways to talk. Only a new place
/// for the words asks once more.
#[test]
fn one_login_asks_once_for_each_place() {
    if !isolated("one_login_asks_once_for_each_place") {
        return;
    }
    let mut d = Desk::new();
    let folder = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap());
    let file = folder.join("workspace/config.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let set = |d: &mut Desk, source: &str, models: [&str; 2], microphone: Option<&str>| {
        let microphone =
            microphone.map(|name| serde_json::json!({"name": name, "description": name}));
        let doc = serde_json::json!({"voice": {
            "enabled": true, "source": source, "model": models[0], "microphone": microphone,
            "profileId": "a".repeat(32), "chatgptModel": models[1],
        }});
        std::fs::write(&file, doc.to_string()).unwrap();
        d.core().voice.cache = None;
        d.core().reload_voice();
        assert!(d.core().voice.valid, "{doc}");
        d.until("idle", |v| v.phase == Phase::Idle);
    };
    // Every question gets a yes.
    let asks = |d: &mut Desk, stay: bool| {
        let voice = &d.core().voice;
        let asks = voice.stay_asked || matches!(voice.phase, Phase::Setup | Phase::Prompt);
        if asks {
            if !stay {
                d.key(false);
            }
            d.answer("confirm", stay);
            assert!(d.core().voice_approved());
        }
        asks
    };
    let hold = |d: &mut Desk| {
        pause();
        d.key(true);
        if asks(d, false) {
            return 1;
        }
        std::thread::sleep(stay::TAP);
        let on = d.core().voice.staying();
        if !on {
            d.until("started", |v| v.phase != Phase::Starting);
        }
        d.key(false);
        if !on {
            d.core().cancel_voice();
            d.until("cancelled", |v| v.phase == Phase::Idle);
        }
        0
    };
    set(&mut d, "local", ["talk", "one"], None);
    assert_eq!(hold(&mut d), 1, "the first time");
    let mut again = hold(&mut d);
    // The tile.
    d.core().toggle_stay();
    again += u32::from(asks(&mut d, true));
    d.listening();
    d.core().toggle_stay();
    d.ended();
    // A tap, and the key held while Voice is on.
    pause();
    d.tap();
    again += u32::from(asks(&mut d, true));
    d.listening();
    again += hold(&mut d);
    assert!(d.core().voice.staying());
    d.core().cover_session();
    d.until("locked", |v| v.phase == Phase::Idle);
    d.core().logind_unlock();
    assert!(!d.core().locked() && !d.core().voice.staying());
    again += hold(&mut d);
    // Another login on this computer was on the screen.
    d.core().voice_session(false);
    d.core().voice_session(true);
    again += hold(&mut d);
    set(&mut d, "local", ["late-cancel", "one"], None);
    again += hold(&mut d);
    set(&mut d, "local", ["talk", "one"], Some("desk-microphone"));
    again += hold(&mut d);
    assert_eq!(again, 0);

    set(&mut d, "chatgpt", ["talk", "one"], None);
    assert_eq!(hold(&mut d), 1, "OpenAI is new");
    set(&mut d, "chatgpt", ["talk", "two"], None);
    again += hold(&mut d);
    set(&mut d, "local", ["talk", "two"], None);
    again += hold(&mut d);
    set(&mut d, "chatgpt", ["talk", "two"], None);
    d.core().toggle_stay();
    again += u32::from(asks(&mut d, true));
    d.listening();
    d.core().toggle_stay();
    d.ended();
    assert_eq!(again, 0);
    // The question names no model, so it stays true for the next one.
    for source in ["chatgpt", "local"] {
        set(&mut d, source, ["talk", "gpt-two"], None);
        let text = d.core().voice_consent();
        assert!(
            !text.contains("gpt-two") && !text.contains("talk at"),
            "{text}"
        );
    }
    // Another server on this computer is another place.
    d.core().voice.config.base_url = "http://127.0.0.1:9/v1".into();
    assert!(!d.core().voice_approved());
}

#[test]
fn turning_screen_tasks_on_asks_again() {
    if !isolated("turning_screen_tasks_on_asks_again") {
        return;
    }
    let mut d = Desk::new();
    let doc = |on: bool| {
        crate::shellcfg::ConfigDoc::Parsed(serde_json::json!({"agent": {"live": {"enabled": on}}}))
    };
    d.core().reload_live(&doc(false));
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    assert!(!d.core().live.connected());
    // Nothing new for the user.
    d.core().reload_live(&doc(false));
    assert!(d.core().voice.staying() && d.core().voice_approved());
    d.core().reload_live(&doc(true));
    assert!(!d.core().voice_approved());
    d.ended();
    // Less than what the user agreed to needs no question, and the same again
    // needs none either.
    d.core().say_yes();
    for on in [false, true] {
        d.core().reload_live(&doc(on));
        assert!(d.core().voice_approved());
    }
}

#[path = "label_tests.rs"]
mod label;

/// What a user does after one request: ask for the next thing, and later close the
/// label. Nobody should have to learn a word for the first or close two things.
#[test]
fn the_next_request_needs_no_name_and_the_label_closes_everything() {
    if !isolated("the_next_request_needs_no_name_and_the_label_closes_everything") {
        return;
    }
    let mut d = Desk::new();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    let (live, _helper) = std::os::unix::net::UnixStream::pair().unwrap();
    d.core().connect_live(live);
    d.hear("Go to workspace 2.");
    d.say(Body::LocalResult(Tool::SwitchWorkspace { number: 2 }));
    d.next();
    let half_a_minute = |v: &Voice| {
        let left = v.stay.as_ref().unwrap().go_on.unwrap();
        left > Instant::now() + Duration::from_secs(25)
    };
    assert!(half_a_minute(&d.core().voice));
    // The voice process says this is for Workspace, so the screen may be used.
    d.hear("Navigate to the second tab over there.");
    assert!(d.core().screen_takes());
    d.say(Body::LocalResult(Tool::Reply {
        text: "Done.".into(),
        mark: None,
    }));
    d.next();
    assert!(half_a_minute(&d.core().voice));

    assert!(d.core().live.connected());
    d.core().end_stay(stay::QUIETLY);
    d.ended();
    let core = d.core();
    assert!(!core.live.connected() && core.voice.peer.is_none());
    assert!(core.voice.card.is_none());
}

/// "Everything I say" in Settings. Nobody knows who spoke, so what needs the
/// user still needs the name.
#[test]
fn every_sentence_counts_and_the_important_ones_need_the_name() {
    use conversation::Conversation;
    use voice_protocol::{address::NAME_FIRST, memory::Store, Session};
    if !isolated("every_sentence_counts_and_the_important_ones_need_the_name") {
        return;
    }
    let dir = std::env::temp_dir().join(format!("desk-every-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::at(dir.join("voice-memory"));
    let settings = conversation::Settings { on: true, days: 30 };
    let facts = || store.load().unwrap().facts.len();
    let mut d = Desk::new();
    d.core().voice.config.everything = true;
    d.core().voice.conversation = Conversation::at(Some(store.clone()), Some(settings));
    d.core().say_yes();
    d.core().start_stay();
    d.listening();

    // Commands first, then the model.
    d.anybody("Go to workspace 2.");
    d.say(Body::LocalResult(Tool::SwitchWorkspace { number: 2 }));
    d.next();
    assert_eq!(d.core().active_workspace, 1);
    d.anybody("Which hotels are near the station?");
    d.asked();
    d.say(Body::Result(Tool::Reply {
        text: "Cedar Court.".into(),
        mark: None,
    }));
    d.next();
    assert_eq!(d.words(), "Cedar Court.");
    d.written();
    let kept = store.load().unwrap().requests;
    assert!(kept.iter().any(|r| r.request.contains("hotels")));

    // Only the user changes the memory, and only the user says yes to that.
    d.anybody("Remember that my sister is called Anna.");
    d.written();
    d.next();
    assert_eq!((d.words().as_str(), facts()), (NAME_FIRST, 0));
    d.hear("Remember that my sister is called Anna.");
    d.written();
    d.next();
    assert_eq!(facts(), 1);
    d.hear("Forget everything.");
    d.written();
    d.next();
    for text in ["Yes, forget everything.", "Forget everything."] {
        d.anybody(text);
        d.written();
        d.next();
        assert_eq!((d.words().as_str(), facts()), (NAME_FIRST, 1), "{text}");
    }

    // The end of the session is the end of all work in it.
    d.anybody("Restart the computer.");
    d.say(Body::LocalResult(Tool::EndSession {
        action: Session::Restart,
    }));
    d.next();
    assert_eq!(d.words(), NAME_FIRST);
    assert!(d.core().pending_confirm.is_none());

    // Screen tasks do not hear of it. Words about the screen say why.
    let (live, _helper) = std::os::unix::net::UnixStream::pair().unwrap();
    d.core().connect_live(live);
    d.anybody("Book me a table for two.");
    assert!(!d.core().screen_takes());
    d.say(Body::LocalResult(Tool::Reply {
        text: NAME_FIRST.into(),
        mark: None,
    }));
    d.next();
    assert_eq!(d.words(), NAME_FIRST);
    d.anybody("What is the capital of Sweden?");
    d.asked();
    assert!(!d.core().screen_takes());
    d.say(Body::Result(Tool::Reply {
        text: "Stockholm.".into(),
        mark: None,
    }));
    d.next();
    assert_eq!(d.words(), "Stockholm.");
    d.hear("Scroll down.");
    assert!(d.core().screen_takes());
    d.say(Body::LocalResult(Tool::Reply {
        text: "Done.".into(),
        mark: None,
    }));
    d.next();

    // A cough asks nobody for the name here.
    for (everything, hint) in [(true, false), (false, true)] {
        d.core().voice.config.everything = everything;
        d.say(Body::Attending {
            state: Attending::NeedsName,
        });
        assert_eq!(d.core().voice.card.as_ref().unwrap().hint, hint);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_choice_of_sentences_changes_while_voice_is_on() {
    if !isolated("the_choice_of_sentences_changes_while_voice_is_on") {
        return;
    }
    let mut d = Desk::new();
    let folder = std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap());
    let file = folder.join("workspace/config.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let set = |d: &mut Desk, answers: &str| {
        let doc = serde_json::json!({
            "voice": {"enabled": true, "source": "local", "model": "talk",
                "profileId": "a".repeat(32)},
            "voiceAnswers": answers,
        });
        std::fs::write(&file, doc.to_string()).unwrap();
        d.core().voice.cache = None;
        d.core().reload_voice();
        assert!(d.core().voice.valid, "{doc}");
    };
    let one = "only a sentence that starts with \"Workspace\"";
    let all = "every sentence that anybody in the room says";
    set(&mut d, "named");
    let text = d.core().voice_consent();
    assert!(text.contains(one) && !text.contains(all), "{text}");
    d.core().say_yes();
    d.core().start_stay();
    d.listening();

    // More goes to the model from now on, so Voice ends and asks again.
    set(&mut d, "everything");
    d.ended();
    assert!(!d.core().voice_approved());
    let voice = &d.core().voice;
    assert!(voice.config.everything && !voice.microphone());
    let text = d.core().voice_consent();
    assert!(text.contains(all) && !text.contains(one), "{text}");
    // Only a tap or the tile opens the microphone.
    for _ in 0..20 {
        d.turn();
    }
    assert!(!d.core().voice.staying() && !d.core().voice.microphone());
    d.core().say_yes();
    d.core().start_stay();
    d.listening();

    // Fewer sentences count now. The conversation goes on with a new turn.
    let turn = d.core().voice.number;
    set(&mut d, "named");
    // This sentence was already on its way and counts no more.
    d.anybody("Go to workspace 2.");
    assert!(d.core().voice_approved());
    let voice = &d.core().voice;
    assert!(voice.staying() && !voice.config.everything);
    assert!(voice.card.as_ref().unwrap().transcript.is_empty());
    d.listening();
    assert!(d.core().voice.number > turn);

    // Also while an answer is on its way, which then still comes.
    set(&mut d, "everything");
    d.ended();
    d.core().say_yes();
    d.core().start_stay();
    d.listening();
    d.anybody("What is a worktree?");
    d.asked();
    set(&mut d, "named");
    assert!(d.core().voice.staying());
    d.say(Body::Result(Tool::Reply {
        text: "A second folder.".into(),
        mark: None,
    }));
    d.next();
    assert_eq!(d.words(), "A second folder.");
    assert!(!d.core().voice.config.everything);
}

/// Minutes of dictation into a text field. Words keep the microphone open, a
/// minute without any closes it, and the field hears why.
#[test]
fn a_text_field_keeps_every_finished_piece() {
    use std::io::Read;
    let mut d = Desk::new();
    let (socket, mut field) = std::os::unix::net::UnixStream::pair().unwrap();
    d.core().set_test_sheet(Some(socket), (50., 50.).into());
    let mut read = || {
        let mut head = [0; 3];
        field.read_exact(&mut head).unwrap();
        let mut bytes = vec![0; u16::from_be_bytes([head[1], head[2]]) as usize];
        field.read_exact(&mut bytes).unwrap();
        let (_, state, value): (u32, String, serde_json::Value) =
            serde_json::from_slice(&bytes).unwrap();
        let value = value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned);
        (state, value)
    };
    let begin = |d: &mut Desk, number| {
        let c = d.core();
        c.voice.sheet = Some(sheet::SheetTurn::new(0, 5));
        c.voice.dictation_valid = true;
        c.voice.card = card::Card::new(c);
        c.voice.number = number;
        c.voice.pressed = Instant::now() - Duration::from_secs(45);
        let mut turn = Turn::new(number);
        for body in [
            Body::BeginLocal {
                config: c.voice.config.clone(),
            },
            Body::Listen { start_ns: 1 },
        ] {
            if matches!(body, Body::Listen { .. }) {
                turn.on_helper(&Message {
                    turn: number,
                    body: Body::Ready {},
                })
                .unwrap();
            }
            turn.on_core(&Message { turn: number, body }).unwrap();
        }
        c.voice.protocol = Some(turn);
        c.set_voice_phase(Phase::Opening, None);
        d.say(Body::Live {});
    };
    let left = |d: &mut Desk| d.core().voice.deadline.unwrap() - Instant::now();
    begin(&mut d, 7);
    assert_eq!(read().0, "listening");
    assert!(left(&mut d) > Duration::from_secs(55), "45 s are no end");
    d.core().voice.deadline = Some(Instant::now() + Duration::from_secs(5));
    d.say(Body::Piece {
        text: "One.".into(),
    });
    assert_eq!(read(), ("piece".into(), "One.".into()));
    assert!(left(&mut d) > Duration::from_secs(55), "words keep it open");

    // Nothing after the last piece is a normal end, not an error.
    let stop = Body::Stop { release_ns: 2 };
    let c = d.core();
    let message = Message {
        turn: 7,
        body: stop,
    };
    c.voice
        .protocol
        .as_mut()
        .unwrap()
        .on_core(&message)
        .unwrap();
    c.set_voice_phase(Phase::Stopping, None);
    d.say(Body::Closed {});
    d.say(Body::Silent {});
    assert_eq!(read(), ("final".into(), String::new()));

    // A minute without words brings a question, and words answer it.
    let pass = |d: &mut Desk, seconds| {
        let c = d.core();
        let by = Duration::from_secs(seconds);
        let turn = c.voice.sheet.as_mut().unwrap();
        turn.heard -= by;
        turn.until -= by;
        c.voice.pressed -= by;
        c.voice.deadline = c.voice.deadline.map(|t| t - by);
        c.check_voice();
    };
    begin(&mut d, 8);
    assert_eq!(read().0, "listening");
    pass(&mut d, 61);
    assert_eq!(read(), ("ask".into(), "29".into()));
    let piece = |d: &mut Desk| {
        d.say(Body::Piece {
            text: "Two.".into(),
        })
    };
    piece(&mut d);
    assert_eq!(read(), ("ask".into(), "0".into()));
    assert_eq!(read().0, "piece");

    // Words alone are not enough after ten minutes. 61 seconds are gone.
    for _ in 0..8 {
        pass(&mut d, 55);
        piece(&mut d);
        assert_eq!(read().0, "piece");
    }
    assert!(left(&mut d) < Duration::from_secs(40));
    pass(&mut d, 40);
    assert_eq!(read(), ("ask".into(), "59".into()));
    piece(&mut d);
    assert_eq!(read().0, "piece");
    assert!(left(&mut d) > Duration::from_secs(55));
    d.core().sheet_voice(0, 5, b'Y', 0);
    assert_eq!(read(), ("ask".into(), "0".into()));
    for _ in 0..9 {
        pass(&mut d, 55);
        piece(&mut d);
        assert_eq!(read().0, "piece");
    }
    assert_eq!(d.core().voice.phase, Phase::Listening);

    // A question about silence turns into the one about time.
    d.core().voice.sheet.as_mut().unwrap().until = Instant::now() + Duration::from_secs(125);
    pass(&mut d, 61);
    assert_eq!(read(), ("ask".into(), "29".into()));
    let c = d.core();
    c.voice.sheet.as_mut().unwrap().until -= Duration::from_secs(10);
    piece(&mut d);
    assert_eq!(read(), ("ask".into(), "54".into()));
    assert_eq!(read().0, "piece");
    pass(&mut d, 55);
    assert_eq!(read(), ("stopped".into(), "long".into()));
    // This test has no Voice process to stop.
    assert_eq!(read().0, "error");

    // Nobody answers.
    begin(&mut d, 9);
    assert_eq!(read().0, "listening");
    pass(&mut d, 61);
    assert_eq!(read().0, "ask");
    pass(&mut d, 30);
    assert_eq!(read(), ("stopped".into(), "quiet".into()));
}
