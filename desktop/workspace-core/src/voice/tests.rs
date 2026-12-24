use super::{conversation::NOTHING, *};
use crate::{inputserial::RecentInputs, CalloopData};
use calloop::EventLoop;
use smithay::{
    backend::input::ButtonState,
    input::pointer::{ButtonEvent, MotionEvent},
    output::{Mode, PhysicalProperties, Scale, Subpixel},
    reexports::wayland_server::Display,
    utils::{Transform, SERIAL_COUNTER},
};
use tools::{Action, Snapshot};
use voice_protocol::{parse_tool, Layout, Mark, Source, Tool};

#[test]
fn fake_clock_and_keyboard_pairs() {
    let press = Instant::now();
    for (phase, ms, action) in [
        (Phase::Setup, 299, KeyAction::Tap),
        (Phase::Setup, 300, KeyAction::Consent),
        (Phase::Starting, 500, KeyAction::Cancel),
        (Phase::Ready, 500, KeyAction::Cancel),
        (Phase::Opening, 500, KeyAction::Cancel),
        (Phase::Listening, 299, KeyAction::Tap),
        (Phase::Listening, 300, KeyAction::Stop),
        (Phase::Listening, 30000, KeyAction::Stop),
        (Phase::Idle, 500, KeyAction::None),
    ] {
        let now = press + Duration::from_millis(ms);
        let physical = ("kbd".into(), 74);
        let mut input = Input {
            key: Some(physical.clone()),
            ..Input::default()
        };
        assert_eq!(
            input.owned(&physical, true, phase, now - press),
            Some(KeyAction::None)
        );
        assert_eq!(
            input.owned(&("other".into(), 74), false, phase, now - press),
            None
        );
        assert_eq!(
            input.owned(&physical, false, phase, now - press),
            Some(action)
        );
        assert_eq!(input.owned(&physical, false, phase, now - press), None);
    }
    let mut serials = RecentInputs::default();
    serials.record(10, 1, press);
    serials.begin_event(true);
    serials.end_event();
    assert!(!serials.permits_grab(10, &1, press));
}

#[test]
fn resolve_all_tools_and_reject_stale_targets() {
    let saved = Snapshot {
        active: 0,
        ids: vec![11, 13, 16],
        focus: Some(42),
    };
    let resolve = |t| saved.resolve(&saved, t).unwrap();
    assert_eq!(resolve(Tool::WorkspaceInfo {}), Action::Info);
    assert_eq!(
        resolve(Tool::SwitchWorkspace { number: 2 }),
        Action::Switch(1, 13)
    );
    assert_eq!(
        resolve(Tool::MoveFocused { number: 3 }),
        Action::Move(42, 2, 16)
    );
    for mode in [Layout::Mixed, Layout::Tiled, Layout::Floating] {
        assert_eq!(resolve(Tool::SetLayout { mode }), Action::Layout(mode));
    }
    for (phrase, expected) in [
        ("open Firefox", Action::Open("firefox".into(), false)),
        (
            "bring Firefox to the front",
            Action::Focus("firefox".into()),
        ),
        (
            "close this window",
            Action::Window(42, voice_protocol::WindowAction::Close),
        ),
        (
            "maximize",
            Action::Window(42, voice_protocol::WindowAction::Maximize),
        ),
        (
            "full screen",
            Action::Window(42, voice_protocol::WindowAction::Fullscreen),
        ),
        (
            "tile left",
            Action::Window(42, voice_protocol::WindowAction::LeftHalf),
        ),
        (
            "tile right",
            Action::Window(42, voice_protocol::WindowAction::RightHalf),
        ),
        ("next workspace", Action::Switch(1, 13)),
        ("turn on dark mode", Action::Dark(true)),
        ("turn off dark mode", Action::Dark(false)),
        ("volume up", Action::Volume(voice_protocol::Volume::Up)),
        ("volume down", Action::Volume(voice_protocol::Volume::Down)),
        ("mute", Action::Volume(voice_protocol::Volume::Mute)),
        ("unmute", Action::Volume(voice_protocol::Volume::Unmute)),
        (
            "restore",
            Action::Window(42, voice_protocol::WindowAction::Unmaximize),
        ),
        (
            "exit full screen",
            Action::Window(42, voice_protocol::WindowAction::ExitFullscreen),
        ),
        ("take a screenshot", Action::Screenshot),
    ] {
        let tool = voice_protocol::commands::command(phrase).unwrap();
        assert_eq!(resolve(tool.clone()), expected);
        let changed = Snapshot {
            active: 0,
            ids: saved.ids.clone(),
            focus: Some(7),
        };
        assert!(saved.resolve(&changed, tool).is_err());
    }
    assert!(saved
        .resolve(
            &saved,
            voice_protocol::commands::command("previous workspace").unwrap()
        )
        .is_err());
    let reply = Tool::Reply {
        text: "answer".into(),
        mark: Some(Mark::Focused),
    };
    assert_eq!(
        resolve(reply.clone()),
        Action::Reply("answer".into(), Some(42))
    );
    for changed in [
        Snapshot {
            active: 1,
            ids: saved.ids.clone(),
            focus: saved.focus,
        },
        Snapshot {
            active: 0,
            ids: vec![11, 16, 19],
            focus: saved.focus,
        },
        Snapshot {
            active: 0,
            ids: saved.ids.clone(),
            focus: None,
        },
        Snapshot {
            active: 0,
            ids: saved.ids.clone(),
            focus: Some(7),
        },
    ] {
        assert!(saved
            .resolve(&changed, Tool::MoveFocused { number: 2 })
            .is_err());
        assert!(saved
            .resolve(
                &changed,
                Tool::SetLayout {
                    mode: Layout::Mixed
                }
            )
            .is_err());
        assert!(saved
            .resolve(&changed, Tool::SwitchWorkspace { number: 1 })
            .is_err());
        assert_eq!(
            saved.resolve(&changed, reply.clone()),
            Ok(Action::Reply("answer".into(), None))
        );
    }
}

#[test]
fn reject_invalid_arguments_before_dispatch() {
    for name in ["move_focused", "switch_workspace"] {
        for args in [
            r#"{}"#,
            r#"{"number":0}"#,
            r#"{"number":4}"#,
            r#"{"number":-1}"#,
            r#"{"number":1.5}"#,
            r#"{"number":"2"}"#,
            r#"{"number":1,"number":2}"#,
            r#"{"number":1,"id":2}"#,
        ] {
            assert!(parse_tool(name, args, 3).is_err());
        }
    }
    for (name, args) in [
        ("unknown", "{}"),
        ("workspace_info", r#"{"number":2}"#),
        ("set_layout", r#"{"mode":"rows"}"#),
        ("reply", r#"{"text":"x","mark":"mouse"}"#),
        ("reply", r#"{"text":"\u202e"}"#),
        ("reply", r#"{"text":"\t"}"#),
        ("reply", r#"{"text":"x","command":"exit"}"#),
        ("reply", "[]"),
    ] {
        assert!(parse_tool(name, args, 3).is_err());
    }
    assert!(parse_tool(
        "reply",
        &format!(
            r#"{{"text":"{}"}}"#,
            "ü".repeat(voice_protocol::MAX_TEXT_BYTES / 2 + 1)
        ),
        3
    )
    .is_err());
}

pub(super) fn output(name: &str) -> Output {
    let output = Output::new(
        name.into(),
        PhysicalProperties {
            size: (0, 0).into(),
            subpixel: Subpixel::Unknown,
            make: "test".into(),
            model: "test".into(),
        },
    );
    output.change_current_state(
        Some(Mode {
            size: (1280, 720).into(),
            refresh: 60000,
        }),
        Some(Transform::Normal),
        Some(Scale::Fractional(1.25)),
        Some((0, 0).into()),
    );
    output
}

fn pump(events: &mut EventLoop<'static, CalloopData>, data: &mut CalloopData, phase: Phase) {
    let limit = Instant::now() + Duration::from_secs(3);
    while data.state.voice.phase != phase {
        assert!(
            Instant::now() < limit,
            "expected {phase:?}, saw {:?}",
            data.state.voice.phase
        );
        events
            .dispatch(Some(Duration::from_millis(15)), data)
            .unwrap();
        data.state.check_voice();
    }
}

fn press(core: &mut WorkspaceCore) {
    // These tests say by themselves how long the key was down.
    core.voice.input.taps = Default::default();
    let (owned, action) = core.voice_key(
        &("kbd".into(), 74),
        keysyms::KEY_F8,
        &ModifiersState::default(),
        true,
        false,
    );
    assert!(owned);
    assert_eq!(action, KeyAction::Start);
    core.voice_key_action(action, monotonic_ns().unwrap() / 1000);
}

fn release(core: &mut WorkspaceCore) {
    let (owned, action) = core.voice_key(
        &("kbd".into(), 74),
        keysyms::KEY_a,
        &ModifiersState::default(),
        false,
        false,
    );
    assert!(owned);
    core.voice_key_action(action, monotonic_ns().unwrap() / 1000);
}

// Start the real input and calloop paths in a separate process with no
// connection to the user's session. The fake peer is the only executable.
#[test]
fn isolated_turns() {
    if std::env::var_os("VOICE_CORE_TEST_CHILD").is_none() {
        let dir = std::env::temp_dir().join(format!("voice-core-{}", std::process::id()));
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "voice::tests::isolated_turns", "--nocapture"])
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
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .status()
            .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert!(status.success());
        return;
    }
    assert_eq!(
        child::path().unwrap(),
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/voice-peer.py")
    );
    let mut events = EventLoop::try_new().unwrap();
    let display = Display::new().unwrap();
    let mut data = CalloopData {
        display_handle: display.handle(),
        state: WorkspaceCore::new(&mut events, display),
    };
    let one = output("one");
    let two = output("two");
    let c = &mut data.state;
    c.space.map_output(&one, (0, 0));
    c.space.map_output(&two, (1024, 0));
    c.voice.valid = true;
    c.voice.config = VoiceConfig {
        enabled: true,
        model: "test".into(),
        ..VoiceConfig::default()
    };
    c.set_workspace_policy(crate::workspace::WorkspacePolicy::Fixed { count: 3 });
    assert!(!c.voice_eligible());
    c.voice_session(true);
    assert!(!c.voice_eligible());
    c.voice.allow_nested = true;
    assert!(c.voice_eligible());
    c.pending_modal = Some("pending".into());
    assert!(!c.voice_eligible());
    c.pending_modal = None;
    c.freeze_grab = true;
    assert!(!c.voice_eligible());
    c.freeze_grab = false;
    for modifier in [
        ModifiersState {
            ctrl: true,
            alt: true,
            ..Default::default()
        },
        ModifiersState {
            logo: true,
            ..Default::default()
        },
        ModifiersState {
            shift: true,
            ..Default::default()
        },
    ] {
        for down in [true, false] {
            let (owned, _) =
                c.voice_key(&("kbd".into(), 74), keysyms::KEY_F8, &modifier, down, false);
            assert!(!owned);
        }
    }
    assert!(!c.voice_button("one".into(), 272, true));
    // A hold during a drag listens to nothing. A tap would turn Voice on.
    for down in [true, false] {
        let mods = ModifiersState::default();
        let held = c.voice_key(&("kbd".into(), 74), keysyms::KEY_F8, &mods, down, false);
        assert_eq!(held, (true, KeyAction::None));
    }
    assert_eq!(c.voice.phase, Phase::Idle);
    c.voice_button("one".into(), 272, false);
    press(c);
    assert!(c.voice.peer.is_none());
    assert!(c.voice_button("one".into(), 272, true));
    assert!(c.voice_button("two".into(), 272, true));
    assert!(c.voice_button("one".into(), 274, true));
    release(c);
    assert!(!c.voice.held());
    assert!(c.voice_button("one".into(), 272, false));
    assert!(c.voice_button("two".into(), 272, false));
    assert!(c.voice_button("one".into(), 274, false));
    assert!(!c.voice_button("other".into(), 272, false));
    press(c);
    // A mouse that goes to sleep has nothing to do with the key.
    let phase = c.voice.phase;
    c.voice_device_removed("one");
    assert!(c.voice.phase == phase && phase != Phase::Idle);
    c.voice_button("one".into(), 272, true);
    c.voice_device_removed("one");
    assert_eq!(c.voice.phase, Phase::Idle);
    release(c);
    press(c);
    c.voice_device_removed("kbd");
    assert_eq!(c.voice.phase, Phase::Idle);
    press(c);
    let esc = ("kbd".to_string(), 9);
    let (owned, action) = c.voice_key(
        &esc,
        keysyms::KEY_Escape,
        &ModifiersState::default(),
        true,
        false,
    );
    assert!(owned);
    c.voice_key_action(action, monotonic_ns().unwrap() / 1000);
    assert!(
        c.voice_key(&esc, 0, &ModifiersState::default(), false, false)
            .0
    );
    release(c);
    assert!(!c.voice.held());

    // A controller's button holds Voice like the key, and taking the
    // controller away in the middle of a sentence cancels it.
    let mut pad = crate::gamepad::tests::FakePad::new("voice");
    pad.plug(&mut events, &mut data, serde_json::json!({}));
    pad.key(0x225, true);
    pad.pump(&mut events, &mut data);
    assert!(data.state.voice.held());
    pad.key(0x225, false);
    pad.pump(&mut events, &mut data);
    assert!(!data.state.voice.held() && !data.state.voice.owns_code(74));
    // That was a tap, which asks for the microphone. This is a new press.
    data.state.cancel_voice();
    data.state.voice.input.taps = Default::default();
    pad.key(0x225, true);
    pad.pump(&mut events, &mut data);
    assert!(data.state.voice.held());
    data.state.gamepad_session(false);
    assert_eq!(data.state.voice.phase, Phase::Idle);
    assert!(!data.state.voice.owns_code(74));
    let c = &mut data.state;

    for (claimed, choice, expired, approved) in [
        (true, "cancel", false, false),
        (false, "confirm", false, false),
        (true, "confirm", true, false),
        (true, "confirm", false, true),
    ] {
        let (tx, rx) = async_channel::bounded(1);
        c.voice.decision = Some(Decision {
            about: c.voice_needs(),
            owner: tx.downgrade(),
            result: rx,
            answer: None,
        });
        c.pending_confirm = Some((tx, "owner".into()));
        c.modal_claimed = claimed;
        c.set_voice_phase(
            Phase::Prompt,
            Some(if expired { Duration::ZERO } else { HOLD }),
        );
        c.deliver_modal_result(choice.into(), "wrong".into());
        assert!(c.pending_confirm.is_some());
        c.check_voice();
        c.deliver_modal_result(choice.into(), "owner".into());
        c.check_voice();
        assert_eq!(c.voice_approved(), approved);
    }
    // The rest of this test changes who answers.
    for place in ["api.openai.com", "api.anthropic.com"] {
        c.voice.agreed.insert((place.into(), Gets::Requests));
    }
    for model in [
        "oversize",
        "truncated",
        "crash",
        "blocked",
        "broken",
        "no-data",
    ] {
        data.state.voice.config.model = model.into();
        press(&mut data.state);
        if model == "blocked" {
            data.state.voice.deadline = Some(Instant::now());
            data.state.check_voice();
        }
        if model == "broken" || model == "no-data" {
            data.state.voice.presented(&one);
            data.state.voice.presented(&two);
        }
        pump(&mut events, &mut data, Phase::Done);
        release(&mut data.state);
        assert!(data.state.voice.peer.is_none());
    }
    data.state.voice.config.model = "late-close".into();
    press(&mut data.state);
    let _ = data.state.take_dirty_outputs();
    pump(&mut events, &mut data, Phase::Ready);
    assert!(
        data.state.take_dirty_outputs().0,
        "Ready must refresh every output"
    );
    data.state.voice.presented(&one);
    data.state.voice.submitted(&two, false, Instant::now());
    data.state
        .voice
        .submitted(&two, true, data.state.voice.pressed - stay::TAP);
    data.state.check_voice();
    assert_eq!(data.state.voice.phase, Phase::Ready);
    data.state.voice.presented(&two);
    data.state.check_voice();
    pump(&mut events, &mut data, Phase::Listening);
    data.state.voice.pressed = Instant::now() - stay::TAP;
    release(&mut data.state);
    std::thread::sleep(CLOSE + Duration::from_millis(100));
    pump(&mut events, &mut data, Phase::Done);
    assert_eq!(data.state.voice.card.as_ref().unwrap().words, FAILED);
    // A timely Closed can be queued behind progress when dispatch stalls.
    data.state.voice.config.model = "queued-close".into();
    press(&mut data.state);
    data.state.voice.presented(&one);
    data.state.voice.presented(&two);
    pump(&mut events, &mut data, Phase::Listening);
    data.state.voice.pressed = Instant::now() - stay::TAP;
    release(&mut data.state);
    std::thread::sleep(CLOSE + Duration::from_millis(50));
    data.state.check_voice();
    pump(&mut events, &mut data, Phase::Done);
    assert_eq!(
        data.state.voice.card.as_ref().unwrap().words,
        "I didn't hear anything."
    );
    // A missing event time must cancel even after a long hold.
    data.state.voice.config.model = "test".into();
    press(&mut data.state);
    data.state.voice.presented(&one);
    data.state.voice.presented(&two);
    pump(&mut events, &mut data, Phase::Listening);
    data.state.voice.pressed = Instant::now() - stay::TAP;
    data.state.voice_key_action(KeyAction::Stop, 0);
    assert_eq!(data.state.voice.phase, Phase::Cancelling);
    release(&mut data.state);
    pump(&mut events, &mut data, Phase::Idle);
    // These turns share one helper. A warm expiry must release the socket
    // without waiting for any further user input.
    data.state.voice.config.warm_seconds = 60;
    let mut warm = None;
    for model in ["silence", "grammar", "test"] {
        let c = &mut data.state;
        c.voice.config.model = model.into();
        press(c);
        c.voice.presented(&one);
        pump(&mut events, &mut data, Phase::Ready);
        data.state.voice.presented(&two);
        data.state.check_voice();
        pump(&mut events, &mut data, Phase::Listening);
        data.state.voice.pressed = Instant::now() - stay::TAP;
        assert!(data.state.voice_button("one".into(), 272, true));
        data.state.sample_voice((50., 50.).into(), false);
        assert!(data.state.voice_button("one".into(), 272, false));
        release(&mut data.state);
        pump(&mut events, &mut data, Phase::Done);
        if model == "silence" {
            assert_eq!(
                data.state.voice.card.as_ref().unwrap().words,
                "I didn't hear anything."
            );
        } else {
            let card = data.state.voice.card.as_ref().unwrap();
            assert!(!card.label.contains("http"));
            assert_eq!(card.answer == Some(card::Answer::Local), model == "grammar");
        }
        assert!(data.state.voice.warm.is_some());
        let connection = data.state.voice.connection;
        assert_eq!(*warm.get_or_insert(connection), connection);
    }
    data.state.voice_message(Message {
        turn: data.state.voice.number,
        body: Body::Result(Tool::SwitchWorkspace { number: 2 }),
    });
    assert_eq!(data.state.active_workspace, 0);
    assert!(data.state.voice.peer.is_none());
    data.state.voice.config.model = "silence".into();
    press(&mut data.state);
    data.state.voice.presented(&one);
    data.state.voice.presented(&two);
    pump(&mut events, &mut data, Phase::Listening);
    data.state.voice.pressed = Instant::now() - stay::TAP;
    release(&mut data.state);
    pump(&mut events, &mut data, Phase::Done);
    data.state.cancel_voice();
    data.state.voice.warm = Some(Instant::now());
    data.state.check_voice();
    assert!(data.state.voice.peer.is_none() && data.state.voice.timer.is_none());
    data.state.voice.config.warm_seconds = 0;
    data.state.voice.config.chatgpt_model = "test-cloud".into();
    data.state.voice.config.profile_id = Some("a".repeat(32));
    for (dismissal, model) in [
        "interrupted",
        "question",
        "question",
        "question",
        "question",
    ]
    .into_iter()
    .enumerate()
    {
        let c = &mut data.state;
        c.voice.config.model = model.into();
        c.voice.config.source = if matches!(dismissal, 2 | 3) {
            Source::Chatgpt
        } else {
            Source::Local
        };
        c.voice.config.claude_model = (dismissal == 3).then(|| "claude-haiku-5-5".into());
        c.voice.config.profile_id = (dismissal != 3).then(|| "a".repeat(32));
        press(c);
        c.voice.presented(&one);
        c.voice.presented(&two);
        pump(&mut events, &mut data, Phase::Listening);
        data.state.voice.pressed = Instant::now() - stay::TAP;
        release(&mut data.state);
        pump(&mut events, &mut data, Phase::Done);
        let c = &mut data.state;
        let card = c.voice.card.as_ref().unwrap();
        if model == "interrupted" {
            assert!(card.reading() && card.words.starts_with("Paris"));
            assert!(card.words.ends_with("Answer cut short."));
            assert!(c.voice.deadline.is_none());
        } else {
            assert!(card.reading());
            assert_eq!(card.words, "Paris is the capital of France.");
            assert_eq!(card.label == "Words sent to ChatGPT", dismissal == 2);
            assert_eq!(card.label == "Words sent to Claude", dismissal == 3);
            assert!(c.voice.deadline.is_none() && c.voice.peer.is_none());
            match dismissal {
                1 => {
                    let (owned, action) = c.voice_key(
                        &esc,
                        keysyms::KEY_Escape,
                        &ModifiersState::default(),
                        true,
                        false,
                    );
                    assert!(owned);
                    c.voice_key_action(action, 0);
                    assert!(
                        c.voice_key(&esc, 0, &ModifiersState::default(), false, false)
                            .0
                    );
                    assert!(c.voice.card.is_none());
                }
                2 => {
                    assert!(!c.voice_button("one".into(), 272, true));
                    assert!(!c.voice_button("one".into(), 272, false));
                    assert!(c.voice.card.is_none());
                }
                _ => {} // Leave the answer up for the next hold.
            }
        }
    }
    // ChatGPT never sees a question about the memory, and the label says so.
    data.state.voice.config.model = "memory".into();
    data.state.voice.config.source = Source::Chatgpt;
    press(&mut data.state);
    data.state.voice.presented(&one);
    data.state.voice.presented(&two);
    pump(&mut events, &mut data, Phase::Listening);
    data.state.voice.pressed = Instant::now() - stay::TAP;
    release(&mut data.state);
    pump(&mut events, &mut data, Phase::Done);
    let card = data.state.voice.card.as_ref().unwrap();
    assert_eq!(card.label, "On this computer");
    assert_eq!(card.words, "I have no place to keep a memory here.");
    data.state.cancel_voice();
    for click in [false, true] {
        data.state.voice.config.source = if click {
            Source::Chatgpt
        } else {
            Source::Local
        };
        data.state.voice.config.model = "delayed".into();
        press(&mut data.state);
        data.state.voice.presented(&one);
        data.state.voice.presented(&two);
        pump(&mut events, &mut data, Phase::Listening);
        data.state.voice.pressed = Instant::now() - stay::TAP;
        release(&mut data.state);
        pump(&mut events, &mut data, Phase::Submitted);
        let c = &mut data.state;
        assert_eq!(c.voice.card.as_ref().unwrap().label, "On this computer");
        c.voice.deadline = Some(Instant::now());
        c.check_voice();
        assert_eq!(c.voice.phase, Phase::Loading);
        assert!(c.voice.phase.active());
        assert!(c.voice.card.as_ref().unwrap().label.starts_with(if click {
            "Waiting for ChatGPT"
        } else {
            "Loading the model"
        }));
        if click {
            let pointer = c.seat.get_pointer().unwrap();
            for (button, state) in [
                (272, ButtonState::Pressed),
                (272, ButtonState::Released),
                (273, ButtonState::Pressed),
            ] {
                assert!(!c.voice_button("one".into(), button, state == ButtonState::Pressed));
                let event = ButtonEvent {
                    button,
                    state,
                    serial: SERIAL_COUNTER.next_serial(),
                    time: 0,
                };
                pointer.button(c, &event);
                c.check_voice();
                assert!(c.voice.phase == Phase::Loading && c.voice.card.is_some());
                assert!(c.voice.card.as_ref().unwrap().interrupted);
            }
            assert!(pointer.is_grabbed() && !c.voice_eligible());
            // The right button went down in the app. Its release over the
            // card has to reach the app too.
            let card = c.voice.card.as_ref().unwrap().bounds;
            let event = MotionEvent {
                location: (card.loc + card.size.downscale(2).to_point()).to_f64(),
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
            };
            pointer.motion(c, None, &event);
            assert!(!c.voice_button("one".into(), 273, false));
            let event = ButtonEvent {
                button: 273,
                state: ButtonState::Released,
                serial: SERIAL_COUNTER.next_serial(),
                time: 0,
            };
            pointer.button(c, &event);
            assert!(!pointer.is_grabbed());
        } else {
            for down in [true, false] {
                let (owned, action) = c.voice_key(
                    &("kbd".into(), 38),
                    keysyms::KEY_a,
                    &ModifiersState::default(),
                    down,
                    false,
                );
                assert!(!owned);
                c.voice_key_action(action, monotonic_ns().unwrap() / 1000);
            }
        }
        assert_eq!(c.voice.phase, Phase::Loading);
        assert!(c.voice.card.as_ref().unwrap().interrupted);
        c.voice_message(Message {
            turn: c.voice.number,
            body: Body::Result(Tool::MoveFocused { number: 2 }),
        });
        assert_eq!(c.active_workspace, 0);
        assert_eq!(c.voice.phase, Phase::Done);
        assert_eq!(c.voice.card.as_ref().unwrap().words, "Nothing changed.");
        c.cancel_voice();
        assert_eq!(c.voice.phase, Phase::Idle);
        assert!(c.voice.card.is_none() && c.voice.peer.is_none());
    }
    let c = &mut data.state;
    c.voice.config.source = Source::Local;
    c.voice.config.model = "delayed".into();
    press(c);
    c.voice.presented(&one);
    c.voice.presented(&two);
    pump(&mut events, &mut data, Phase::Listening);
    let c = &mut data.state;
    c.cover_session();
    assert!(c.locked());
    assert_eq!(c.voice.phase, Phase::Reaping);
    assert!(c.voice.peer.is_none() && c.voice.snapshot.is_none());
    c.voice_session(true);
    c.voice_key_action(KeyAction::Start, monotonic_ns().unwrap() / 1000);
    assert!(c.voice.peer.is_none());
    pump(&mut events, &mut data, Phase::Idle);
    let c = &mut data.state;
    assert!(c.voice.card.is_none() && !c.voice_eligible());
    c.logind_unlock();
    assert!(c.voice_eligible() && c.voice_approved());

    for (question, text, label, retained) in [
        (
            "Has the screenshot been taken?",
            "Yes, the screenshot has been taken.",
            true,
            false,
        ),
        (
            "Is night light on?",
            "Yes, night light is now on.",
            true,
            false,
        ),
        ("What happened?", "I opened Calculator.", true, false),
        (
            "Can I use a terminal?",
            "Use the terminal to run a command.",
            true,
            true,
        ),
        ("What is OpenAI?", "An AI company.", false, true),
        (
            "Translate ich habe das Fenster geöffnet",
            "I opened the window.",
            true,
            true,
        ),
        (
            "Is the Suez Canal open?",
            "Yes, ships pass through it.",
            true,
            true,
        ),
    ] {
        let mut card = Card::new(c).unwrap();
        card.transcript = question.into();
        let reply = card.answer_text(text.into(), false).unwrap_or_default();
        assert_eq!(card.desktop_answer, label, "{question}");
        assert_eq!(reply == text, retained, "{question}");
        card.partial("Keep these words".into());
        card.partial(String::new());
        assert_eq!(card.words, "Keep these words");
    }
    // No model can say that something is gone. Its words stay, and the line
    // below them says what happened.
    for (request, text, fine) in [
        (
            "Away with all that",
            "Okay, I've forgotten everything.",
            false,
        ),
        ("Weg damit", "Ich habe alles gelöscht.", false),
        (
            "Write a short apology",
            "Sorry, I have deleted your file.",
            true,
        ),
        ("What is a bin?", "Deleted files go there.", true),
        (
            "I don't want you to remember that.",
            "Understood. I will not retain that information.",
            false,
        ),
        ("Reset your memory.", "Your memory has been reset.", false),
    ] {
        let mut card = Card::new(c).unwrap();
        card.transcript = request.into();
        let reply = card.answer_text(text.into(), false).unwrap_or_default();
        assert_eq!(reply == text, fine, "{request}");
        assert!(reply.starts_with(text), "{request}");
        assert_eq!(reply.ends_with(NOTHING), !fine, "{request}");
    }

    let snapshot = Snapshot::capture(c);
    assert!(tools::dispatch(c, &snapshot, Tool::WorkspaceInfo {})
        .unwrap()
        .0
        .contains("of 3"));
    assert!(tools::dispatch(
        c,
        &snapshot,
        Tool::SetLayout {
            mode: Layout::Floating
        }
    )
    .unwrap()
    .0
    .contains("floating"));
    assert!(tools::dispatch(c, &snapshot, Tool::MoveFocused { number: 2 }).is_err());
    assert!(
        tools::dispatch(c, &snapshot, Tool::SwitchWorkspace { number: 2 })
            .unwrap()
            .0
            .contains("workspace 2")
    );
    assert_eq!(c.active_workspace, 1);
    c.ws_slide = None;
    press(c);
    two.change_current_state(None, Some(Transform::_90), None, None);
    c.check_voice();
    assert!(!c.voice.held());
    release(c);
    press(c);
    assert!(c.voice_button("one".into(), 272, true));
    assert!(c.voice.input.drawing());
    c.voice_session(false);
    assert!(!c.voice_eligible());
    c.voice_session(true);
    // The login goes on, and so does its yes.
    assert!(c.voice_approved());
    c.voice.agreed.clear();
    release(c);
    press(c);
    c.sample_voice((50., 50.).into(), false);
    assert!(!c.voice.card.as_ref().unwrap().ink.marked());
    assert!(c.voice_button("one".into(), 272, false));
    assert!(c.voice_button("one".into(), 272, true));
    c.sample_voice((60., 60.).into(), false);
    assert!(c.voice.card.as_ref().unwrap().ink.marked());
    assert!(c.voice_button("one".into(), 272, false));
    c.freeze_grab = true;
    c.check_voice();
    release(c);
    assert!(c.voice.card.is_none());

    // A provisional switch cannot move the desktop before the final correction.
    c.freeze_grab = false;
    c.voice.card = Card::new(c);
    c.voice.snapshot = Some(Snapshot::capture(c));
    c.set_voice_phase(Phase::Listening, Some(HOLD));
    assert!(c.voice.grabs_pointer());
    c.local_partial("Go to workspace one.".into());
    assert_eq!(c.active_workspace, 1);
    c.set_voice_phase(Phase::Decoding, None);
    let text = "Go to workspace one, no, three.";
    c.voice.card.as_mut().unwrap().transcript = text.into();
    c.voice_result(voice_protocol::commands::command(text).unwrap(), true);
    assert_eq!(c.active_workspace, 2);
    c.voice.card.as_mut().unwrap().mark = Some(42);
    c.voice_focus_changed();
    assert!(c.voice.card.as_ref().unwrap().mark.is_none());
    c.clear_voice();
}

#[test]
fn microphone_errors_and_model_timeouts_are_distinct() {
    use voice_protocol::MicrophoneProblem::*;
    assert!(Phase::Submitted
        .timeout_message()
        .contains("language model"));
    assert!(Phase::Opening.timeout_message().contains("microphone"));
    assert!(Phase::Decoding
        .timeout_message()
        .contains("Speech recognition"));
    for (reason, phrase) in [
        (NoData, "No sound"),
        (Missing, "Can't find"),
        (Lost, "Lost connection"),
        (Silence, "I heard nothing"),
    ] {
        let message = microphone_error(reason, "RØDE");
        assert!(message.contains(phrase) && message.contains("RØDE"));
    }
    let text = microphone_error(NoData, &"\"".repeat(128));
    assert_eq!(text.matches('"').count(), 2);
    assert!(text.contains("..."));
}

#[test]
fn title_and_geometry_changes_keep_the_same_window_target() {
    let shared = crate::bus::SharedState::new(0, 1);
    let mut record = crate::bus::WinRecord {
        id: 8,
        title: "Building".into(),
        app_id: "Terminal".into(),
        workspace: 0,
        focused: false,
        geometry: (0, 0, 200, 100),
        pid: 0,
        output: String::new(),
        states: vec![],
    };
    shared.update_windows(vec![record.clone()], 0);
    record.title = "Building 20%".into();
    record.geometry.2 += 1;
    assert!(shared.same_window_ids(&[record.clone()]));
    record.app_id = "Editor".into();
    assert!(!shared.same_window_ids(&[record.clone()]));
    record.app_id = "Terminal".into();
    record.id += 1;
    assert!(!shared.same_window_ids(&[record]));
    assert!(!shared.same_window_ids(&[]));
}

#[test]
fn live_turn_shows_one_indicator_while_held_and_the_pill_after_release() {
    let mut events = EventLoop::try_new().unwrap();
    let mut core = WorkspaceCore::new(&mut events, Display::new().unwrap());
    core.space.map_output(&output("DP-1"), (0, 0));
    let (socket, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
    core.connect_live(socket);
    core.voice.card = Some(Card::new(&core).unwrap());
    // While the key is held, the card says that Voice listens and the pill
    // keeps quiet, so the screen shows one "Listening".
    core.voice.phase = Phase::Listening;
    assert!(!core.voice_card_hidden() && core.voice_label_shown());
    for phase in [Phase::Stopping, Phase::Submitted] {
        core.voice.phase = phase;
        assert!(core.voice_card_hidden() && !core.voice_label_shown());
    }
    core.voice_done(Some("Volume up.".into()), None);
    assert!(core.voice_card_hidden());
    core.voice_done(
        Some("A long answer that needs the full voice card. ".repeat(5)),
        None,
    );
    assert!(!core.voice_card_hidden());
}

/// ChatGPT answers, Claude works on the screen, and commands run here.
#[test]
fn an_answer_names_everybody_who_got_the_words() {
    let mut events = EventLoop::try_new().unwrap();
    let mut core = WorkspaceCore::new(&mut events, Display::new().unwrap());
    core.space.map_output(&output("DP-1"), (0, 0));
    let mut config = voice_protocol::VoiceConfig {
        source: Source::Chatgpt,
        claude_screen: Some("claude-opus-5-5".into()),
        ..Default::default()
    };
    let mut card = Card::new(&core).unwrap();
    for (replied, live, screened, want) in [
        (false, false, None, "Answered on this computer"),
        (true, false, None, "Words sent to ChatGPT"),
        (true, true, Some(false), "Sent to ChatGPT and Claude"),
        (true, true, Some(true), "Words sent to Claude"),
    ] {
        (card.model_replied, card.live, card.screened) = (replied, live, screened);
        assert_eq!(card.receiver(&config), want);
    }
    // One model for everything can have the first words already.
    config.claude_screen = None;
    (card.model_replied, card.live, card.screened) = (false, true, None);
    assert_eq!(card.receiver(&config), "Words sent to ChatGPT");
}
