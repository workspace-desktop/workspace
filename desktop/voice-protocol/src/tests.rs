use super::*;
use serde_json::{json, Value};

fn configured() -> VoiceConfig {
    VoiceConfig {
        enabled: true,
        model: "granite4.1:3b".into(),
        format: Format::Tools,
        ..VoiceConfig::default()
    }
}

fn message(body: Body) -> Message {
    Message { turn: 42, body }
}

fn frame(bytes: &[u8]) -> Vec<u8> {
    let mut frame = (bytes.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(bytes);
    frame
}

fn decode(input: &[u8]) -> Result<Option<Message>, ProtocolError> {
    Decoder::default().decode(&mut &input[..])
}

fn peer(json: &str) -> Result<Option<Message>, ProtocolError> {
    decode(&frame(json.as_bytes()))
}

fn begin() -> Body {
    Body::Begin {
        config: configured(),
        stay: None,
    }
}
fn conversation(attention: Attention) -> Body {
    Body::Begin {
        config: configured(),
        stay: Some(attention),
    }
}
fn transcript() -> Body {
    Body::Transcript {
        text: "workspace three".into(),
        asked_ns: None,
        anyone: false,
    }
}
fn submit() -> Body {
    Body::Submit {
        transcript: "workspace three".into(),
        schema: Schema::Phase1,
        workspace_count: 3,
    }
}
fn preview() -> Body {
    Body::Text { text: "ok".into() }
}
fn result() -> Body {
    Body::Result(Tool::MoveFocused { number: 3 })
}
fn reply() -> Body {
    Body::Result(Tool::Reply {
        text: "yes".into(),
        mark: None,
    })
}
fn error() -> Body {
    Body::Error {
        code: ErrorCode::Timeout,
    }
}

#[test]
fn messages_round_trip() {
    for body in [
        begin(),
        conversation(Attention::Named {}),
        conversation(Attention::Open { seconds: 8 }),
        conversation(Attention::Follow {
            seconds: MAX_ATTENTION,
            choices: 3,
            context: true,
            talk: true,
        }),
        Body::Attend { seconds: 8 },
        Body::Keep { seconds: 8 },
        Body::Attending {
            state: Attending::NeedsName,
        },
        Body::Superseded {},
        Body::Screen { alone: true },
        Body::Earlier {
            request: "How high is it?".into(),
            answer: "2 m\u{2029}Or so.".into(),
        },
        Body::Mute {},
        Body::Muted {},
        Body::MicrophoneError {
            device: "RØDECaster Duo".into(),
            reason: MicrophoneProblem::NoData,
        },
        Body::Listen { start_ns: 7 },
        Body::Stop {
            release_ns: u64::MAX,
        },
        submit(),
        Body::Cancel {},
        Body::Quit {},
        Body::Ready {},
        Body::Live {},
        Body::Closed {},
        Body::Silent {},
        transcript(),
        preview(),
        result(),
        Body::LocalResult(Tool::WorkspaceInfo {}),
        reply(),
        Body::Cancelled {},
        error(),
    ] {
        let msg = Message {
            turn: u64::MAX,
            body,
        };
        let bytes = encode(&msg).unwrap();
        assert_eq!(decode(&bytes), Ok(Some(msg)));
    }
}

#[test]
fn wire_matches_design_example() {
    let msg = message(result());
    let json = r#"{"version":4,"turn":42,"kind":"Result","body":{"tool":"move_focused","arguments":{"number":3}}}"#;
    assert_eq!(encode(&msg).unwrap(), frame(json.as_bytes()));
    assert_eq!(peer(json), Ok(Some(msg)));
}

#[test]
fn every_split_and_truncated_eof() {
    let msg = message(Body::Text {
        text: "€ 🎤".into(),
    });
    let bytes = encode(&msg).unwrap();
    for split in 0..bytes.len() {
        let (mut first, mut rest) = bytes.split_at(split);
        let mut d = Decoder::default();
        assert_eq!(d.decode(&mut first), Ok(None));
        assert!(first.is_empty());
        assert_eq!(d.decode(&mut &[][..]), Ok(None));
        assert_eq!(d.decode(&mut rest), Ok(Some(msg.clone())));
        assert!(rest.is_empty());
        assert_eq!(d.finish(), Ok(()));
        if split > 0 {
            let mut d = Decoder::default();
            d.decode(&mut &bytes[..split]).unwrap();
            assert_eq!(d.finish(), Err(ProtocolError::Truncated));
        }
    }
}

#[test]
fn one_byte_reads_and_coalesced_messages() {
    let a = message(begin());
    let b = message(Body::Ready {});
    let bytes = [encode(&a).unwrap(), encode(&b).unwrap()].concat();
    for width in [1, 3, 5, 16, bytes.len()] {
        let mut d = Decoder::default();
        let mut seen = Vec::new();
        for mut part in bytes.chunks(width) {
            while let Some(msg) = d.decode(&mut part).unwrap() {
                seen.push(msg);
            }
            assert!(part.is_empty());
        }
        assert_eq!(seen, [a.clone(), b.clone()]);
        assert_eq!(d.finish(), Ok(()));
    }
}

#[test]
fn limits_apply_before_payload_reads() {
    for n in [MAX_FRAME_BYTES as u32 + 1, u32::MAX] {
        assert_eq!(decode(&n.to_be_bytes()), Err(ProtocolError::Oversize));
    }
    assert_eq!(decode(&[0; 4]), Err(ProtocolError::EmptyFrame));
    assert_eq!(decode(&frame(&[0xff])), Err(ProtocolError::InvalidUtf8));
    let msg = message(error());
    let mut bytes = serde_json::to_vec(&msg).unwrap();
    bytes.resize(MAX_FRAME_BYTES, b' ');
    assert_eq!(decode(&frame(&bytes)), Ok(Some(msg)));
}

#[test]
fn reject_malformed_envelopes_and_bodies() {
    let ready = r#"{"version":4,"turn":42,"kind":"Ready","body":{}}"#;
    for bad in [
        "[]",
        "true",
        "{}",
        "{",
        r#"{"version":4,"kind":"Ready","body":{}}"#,
        r#"{"version":4,"turn":42,"kind":"Ready"}"#,
        r#"{"version":4,"turn":42,"kind":"Ready","body":[]}"#,
        r#"{"version":4,"turn":42,"kind":"Ready","body":{"extra":0}}"#,
        r#"{"version":4,"turn":42,"kind":"Ready","body":{},"extra":0}"#,
        r#"{"version":4,"turn":42,"turn":42,"kind":"Ready","body":{}}"#,
        r#"{"version":4,"turn":42,"kind":"Ready","kind":"Ready","body":{}}"#,
        r#"{"version":4,"turn":42,"kind":6,"body":{}}"#,
        r#"{"version":4,"turn":42,"kind":"XXX","body":{}}"#,
        r#"{"version":4,"turn":-1,"kind":"Ready","body":{}}"#,
        r#"{"version":4,"turn":42,"kind":"Error","body":{"code":"server message"}}"#,
        r#"{"version":4,"turn":42,"kind":"Error","body":{"code":"timeout","detail":"x"}}"#,
        r#"{"version":4,"turn":42,"kind":"Result","body":{"tool":"move_focused","arguments":{"number":1,"number":2}}}"#,
        r#"{"version":4,"turn":42,"kind":"Result","body":{"tool":"reply","arguments":{"text":"ok","mark":null}}}"#,
        r#"{"version":4,"turn":42,"kind":"Result","body":{"tool":"workspace_info","arguments":{},"extra":1}}"#,
        r#"{"version":4,"turn":42,"kind":"Error","body":{"code":0}}"#,
        r#"{"version":4,"turn":42,"kind":"Result","body":{"tool":0,"arguments":{}}}"#,
        r#"{"version":4,"turn":42,"kind":"Result","body":{"tool":"set_layout","arguments":{"mode":1}}}"#,
        r#"{"version":4,"turn":42,"kind":"Result","body":{"tool":"reply","arguments":{"text":"ok","mark":0}}}"#,
        &format!("{ready}{ready}"),
    ] {
        assert!(peer(bad).is_err(), "{bad}");
    }
    assert_eq!(
        peer(&ready.replace("version\":4", "version\":1")),
        Err(ProtocolError::WrongVersion)
    );
}

#[test]
fn text_limits_apply_in_both_directions() {
    for (limit, body) in [
        (
            2048,
            (|text| Body::Transcript {
                text,
                asked_ns: None,
                anyone: false,
            }) as fn(String) -> Body,
        ),
        (2048, |transcript| Body::Submit {
            transcript,
            schema: Schema::Phase1,
            workspace_count: 2,
        }),
        (MAX_TEXT_BYTES, |text| Body::Text { text }),
        (MAX_TEXT_BYTES, |text| {
            Body::Result(Tool::Reply { text, mark: None })
        }),
    ] {
        let text = "ø".repeat(limit / 2);
        let msg = message(body(text.clone()));
        assert_eq!(decode(&encode(&msg).unwrap()), Ok(Some(msg)));
        let bad = message(body(text + "a"));
        assert_eq!(encode(&bad), Err(ProtocolError::InvalidText));
        assert_eq!(
            peer(&serde_json::to_string(&bad).unwrap()),
            Err(ProtocolError::InvalidText)
        );
    }
}

#[test]
fn all_tools_and_schemas_agree() {
    let calls = [
        Tool::WorkspaceInfo {},
        Tool::SwitchWorkspace { number: 1 },
        Tool::MoveFocused { number: 9 },
        Tool::SetLayout {
            mode: Layout::Tiled,
        },
        Tool::OpenApp {
            name: "Firefox".into(),
        },
        Tool::FocusWindow {
            name: "Notes".into(),
        },
        Tool::FocusedWindow {
            action: WindowAction::LeftHalf,
        },
        Tool::StepWorkspace {
            direction: Direction::Previous,
        },
        Tool::DarkMode { enabled: true },
        Tool::Volume {
            action: Volume::Down,
        },
        Tool::Screenshot {},
        Tool::Unavailable {},
        Tool::Reply {
            text: "ok".into(),
            mark: Some(Mark::Focused),
        },
    ];
    let name = || "sound".to_string();
    let calls = calls.into_iter().chain([
        Tool::NewWindow { name: name() },
        Tool::OpenSettingsPage { name: name() },
        Tool::OpenWebsite {
            address: "github.com".into(),
        },
        Tool::WebSearch { query: name() },
        Tool::MoveToScreen {
            target: Screen::Other,
        },
        Tool::NightLight { enabled: true },
        Tool::DoNotDisturb { enabled: true },
        Tool::VolumeLevel { percent: 40 },
        Tool::Brightness { percent: 40 },
        Tool::StepBrightness { up: true },
        Tool::Media {
            action: Media::Pause,
        },
        Tool::LockScreen {},
    ]);
    let calls: std::collections::HashMap<_, _> = calls
        .map(|t| {
            (
                serde_json::to_value(&t).unwrap()["tool"]
                    .as_str()
                    .unwrap()
                    .to_owned(),
                t,
            )
        })
        .collect();
    assert_eq!(calls.len(), tool_schemas(9).len());
    for schema in tool_schemas(9) {
        let tool = calls[schema["function"]["name"].as_str().unwrap()].clone();
        let wire = serde_json::to_value(&tool).unwrap();
        let name = schema["function"]["name"].as_str().unwrap();
        assert_eq!(wire["tool"], name);
        assert_eq!(
            parse_tool(name, &wire["arguments"].to_string(), 9),
            Ok(tool.clone())
        );
        let msg = message(Body::Result(tool));
        assert_eq!(decode(&encode(&msg).unwrap()), Ok(Some(msg)));
        let params = &schema["function"]["parameters"];
        assert_eq!(params["additionalProperties"], false);
        assert_eq!(params["type"], "object");
        if let Some(number) = params["properties"].get("number") {
            assert_eq!(number, &json!({"type":"integer","minimum":1,"maximum":9}));
        }
        for required in params["required"].as_array().unwrap() {
            assert!(wire["arguments"].get(required.as_str().unwrap()).is_some());
        }
    }
}

#[test]
fn tool_parser_rejects_bad_shapes_and_types() {
    for (name, args) in [
        ("open", "{}"),
        ("open_app", r#"{"name":"/bin/sh"}"#),
        ("open_app", r#"{"name":"Firefox","args":"anything"}"#),
        ("focus_window", r#"{"name":" "}"#),
        ("focused_window", r#"{"action":"kill"}"#),
        ("focused_window", r#"{"action":"close","id":9}"#),
        ("dark_mode", r#"{"enabled":"false"}"#),
        ("volume", r#"{"action":"up","amount":100}"#),
        ("screenshot", r#"{"path":"file"}"#),
        ("unavailable", r#"{"text":"Done"}"#),
        ("workspace_info", "[]"),
        ("workspace_info", "null"),
        ("workspace_info", "{} {}"),
        ("workspace_info", r#"{"arg":1}"#),
        ("reply", r#"{"text":"x","mark":null}"#),
        ("reply", r#"{"text":"x","mark":"other"}"#),
        ("reply", r#"{"text":"x","text":"y"}"#),
        ("reply", r#"{"text":true}"#),
        ("reply", r#"{"text":"x","url":"y"}"#),
        ("reply", r#"{"mark":"focused"}"#),
        ("reply", r#"{"text":"x","mark":0}"#),
        ("set_layout", r#"{"mode":"tile"}"#),
        ("set_layout", r#"{"mode":1}"#),
        ("set_layout", r#"{"mode":{"tiled":{}}}"#),
    ] {
        assert!(parse_tool(name, args, 4).is_err(), "{name} {args}");
    }
    for name in ["move_focused", "switch_workspace"] {
        for args in [
            "{}",
            "[1]",
            r#"{"number":0}"#,
            r#"{"number":-1}"#,
            r#"{"number":4}"#,
            r#"{"number":"1"}"#,
            r#"{"number":true}"#,
            r#"{"number":1.0}"#,
            r#"{"number":1e0}"#,
            r#"{"number":1"#,
            r#"{"number":1,"id":1}"#,
            r#"{"number":1,"numb\u0065r":2}"#,
            r#"{"number":4294967296}"#,
        ] {
            assert!(parse_tool(name, args, 3).is_err(), "{name} {args}");
        }
        assert!(parse_tool(name, r#"{"number":1}"#, 0).is_err());
    }
}

#[test]
fn reply_rejects_control_and_direction_characters() {
    for c in [
        '\0', '\n', '\u{7f}', '\u{85}', '\u{061c}', '\u{202e}', '\u{202d}', '\u{2069}',
    ] {
        let args = json!({"text": format!("left{c}right")});
        assert_eq!(
            parse_tool("reply", &args.to_string(), 1),
            Err(ProtocolError::InvalidText)
        );
    }
    assert!(parse_tool(
        "reply",
        &json!({"text": "ø".repeat(MAX_TEXT_BYTES / 2 + 1)}).to_string(),
        1
    )
    .is_err());
}

#[test]
fn config_fixtures() {
    for (expected, cases) in [
        (true, include_str!("../fixtures/valid.json")),
        (false, include_str!("../fixtures/invalid.json")),
    ] {
        let docs: Vec<Value> = serde_json::from_str(cases).unwrap();
        for doc in docs {
            let update = VoiceConfig::read(Some(&doc), None);
            assert_eq!(update.valid, expected, "{doc}");
            if expected {
                assert!(update.config.is_valid());
                let mut section = serde_json::to_value(&update.config).unwrap();
                let saved = &doc["voice"];
                if saved["source"] == "claude" {
                    // Only one service at a time is in the checked settings.
                    assert_eq!(update.config.reader(), memory::By::Claude);
                    assert!(section["profileId"].is_null() && section["chatgptModel"].is_null());
                    for key in ["source", "profileId", "chatgptModel"] {
                        section[key] = saved[key].clone();
                    }
                }
                for (key, value) in doc
                    .get("voice")
                    .and_then(Value::as_object)
                    .into_iter()
                    .flatten()
                {
                    if key == "warmSeconds" {
                        assert_eq!(section[key].as_f64(), value.as_f64(), "{doc}");
                    } else {
                        assert_eq!(section[key], *value, "{doc}");
                    }
                }
            }
        }
    }
}

#[test]
fn bad_edit_preserves_each_field_and_blocks_turns() {
    let old = VoiceConfig {
        key: Key::F6,
        speech: Speech::MoonshineTiny,
        base_url: "http://[::1]:80/v1".into(),
        warm_seconds: 24,
        ..configured()
    };
    let bad = json!({"voice": {
        "enabled":null, "key":"F1", "speech":"unknown", "language":"de", "source":"chatgpt",
        "baseUrl":"https://other.invalid", "model":"*", "format":false, "warmSeconds":60
    }});
    let update = VoiceConfig::read(Some(&bad), Some(&old));
    assert!(!update.valid);
    assert_eq!(
        update.config,
        VoiceConfig {
            warm_seconds: 60,
            ..old.clone()
        }
    );
    for doc in [None, Some(json!(false)), Some(json!({"voice": null}))] {
        let update = VoiceConfig::read(doc.as_ref(), Some(&old));
        assert!(!update.valid);
        assert_eq!(update.config, old);
    }
    for doc in [json!({}), json!({"voice":{}})] {
        let update = VoiceConfig::read(Some(&doc), Some(&old));
        assert!(update.valid);
        assert_eq!(update.config, VoiceConfig::default());
    }
}

#[test]
fn claude_never_answers_by_accident() {
    use memory::By;
    let profile = "a".repeat(32);
    let claude = json!({"voice":{"source":"claude","profileId":profile,
        "chatgptModel":"gpt-6-luna","model":"granite4.1:3b","enabled":true},
        "agent":{"claude":{"answersModel":"claude-haiku-5-5"}}});
    let update = VoiceConfig::read(Some(&claude), None);
    let on = update.config;
    assert!(update.valid && on.is_valid());
    assert_eq!(on.destination(), "Claude at api.anthropic.com");
    // Code for the other service has no account to send the words with.
    assert_eq!((on.profile_id.as_ref(), &*on.chatgpt_model), (None, ""));
    // Core hands these settings to the voice program.
    let wire = serde_json::to_string(&on).unwrap();
    assert_eq!(serde_json::from_str::<VoiceConfig>(&wire).unwrap(), on);

    // A bad edit stops Voice and does not change who answers.
    for (section, value) in [
        ("voice", json!({"source":"gemini"})),
        ("voice", json!({"source":null})),
        ("agent", json!({"claude":{"answersModel":"not a model"}})),
        ("agent", json!({"claude":{"answersModel":""}})),
        ("agent", json!(null)),
    ] {
        let mut bad = claude.clone();
        bad[section] = value;
        let update = VoiceConfig::read(Some(&bad), Some(&on));
        assert!(!update.valid, "{bad}");
        assert_eq!(update.config.reader(), By::Claude, "{bad}");
        let first = VoiceConfig::read(Some(&bad), None);
        assert!(!first.valid && first.config.reader() == By::Local, "{bad}");
    }
    for (source, reader) in [("chatgpt", By::Chatgpt), ("local", By::Local)] {
        let mut other = claude.clone();
        other["voice"]["source"] = json!(source);
        let update = VoiceConfig::read(Some(&other), Some(&on));
        assert!(update.valid && update.config.reader() == reader);
        assert_eq!(update.config.claude_model, None);
    }
    for broken in [
        VoiceConfig {
            profile_id: Some(profile),
            ..on.clone()
        },
        VoiceConfig {
            source: Source::Local,
            ..on.clone()
        },
        VoiceConfig {
            claude_screen: Some("not a model".into()),
            ..on.clone()
        },
        VoiceConfig {
            claude_model: Some(String::new()),
            ..on
        },
    ] {
        assert!(!broken.is_valid(), "{broken:?}");
    }
}

#[test]
fn claude_sees_the_screen_only_after_its_own_switch() {
    use memory::By::{self, *};
    let read = |source: &str, claude: Value, local_only: bool| {
        let doc = json!({"voice":{"source":source,"profileId":"a".repeat(32),
            "chatgptModel":"gpt-6-luna","model":"granite4.1:3b","enabled":true},
            "agent":{"localOnly":local_only,"claude":claude}});
        VoiceConfig::read(Some(&doc), None)
    };
    let models = |on: bool| json!({"answersModel":"claude-haiku-5-5","screenModel":"claude-opus-5-5","screenTasks":on});
    let screen = |c: VoiceConfig| -> Option<By> { c.screen_reader() };
    for (source, on, words, pictures) in [
        ("local", false, Local, Some(Local)),
        ("chatgpt", false, Chatgpt, Some(Chatgpt)),
        ("claude", false, Claude, None),
        ("local", true, Local, Some(Claude)),
        ("chatgpt", true, Chatgpt, Some(Claude)),
        ("claude", true, Claude, Some(Claude)),
    ] {
        let update = read(source, models(on), false);
        assert!(update.valid && update.config.is_valid(), "{source} {on}");
        assert_eq!(update.config.reader(), words);
        let wire = serde_json::to_string(&update.config).unwrap();
        assert_eq!(
            serde_json::from_str::<VoiceConfig>(&wire).unwrap(),
            update.config
        );
        let work = update.config.clone().for_screen();
        assert_eq!(screen(update.config), pictures, "{source} {on}");
        if pictures == Some(Claude) {
            assert_eq!(work.claude_model.as_deref(), Some("claude-opus-5-5"));
        }
        if pictures == Some(Claude) || pictures.is_none() {
            // Neither the other service nor the local server can be reached.
            assert_eq!((work.source, work.profile_id), (Source::Chatgpt, None));
        } else {
            assert_eq!(work.reader(), words);
        }
    }
    // "Answers only" holds for the screen too, whoever looks at it.
    for (format, kept) in [
        (Format::Text, Format::Text),
        (Format::Tools, Format::Tools),
        (Format::BufferedTools, Format::Tools),
    ] {
        let mut config = read("local", models(true), false).config;
        config.format = format;
        assert!(config.asks_first());
        assert_eq!(config.for_screen().format, kept);
    }
    // Anything but a clear yes is a no.
    for value in [json!("true"), json!(1), json!(null), json!([true])] {
        let mut odd = models(true);
        odd["screenTasks"] = value;
        assert_eq!(screen(read("local", odd, false).config), Some(Local));
    }
    let update = read("local", models(true), true);
    assert!(update.valid && screen(update.config) == Some(Local));
    let update = read("local", json!({"screenTasks":true}), false);
    assert!(!update.valid);
}

/// "On this computer" never sends words to Ollama's own servers.
#[test]
fn a_cloud_model_is_not_a_local_one() {
    let read = |model: &str, enabled: bool, old: Option<&VoiceConfig>| {
        let voice = json!({"source":"local","model":model,"enabled":enabled});
        VoiceConfig::read(Some(&json!({"voice":voice})), old)
    };
    let good = read("cloudy:7b", true, None);
    assert!(good.valid && good.config.is_valid());
    for model in ["test:cloud", "test:120b-cloud", "Test:Cloud"] {
        let first = read(model, true, None);
        assert!(!first.valid && !first.config.enabled);
        // The settings from before stay on show, and nothing starts.
        let edited = read(model, true, Some(&good.config));
        assert!(!edited.valid && edited.config == good.config);
        // Voice was off with this name, and someone turns it on.
        let off = read(model, false, None);
        assert!(off.valid);
        assert!(!read(model, true, Some(&off.config)).config.enabled);

        let mut sent = good.config.clone();
        sent.model = model.into();
        assert!(!sent.is_valid());
    }
}

#[test]
fn destination_change_keeps_the_saved_format() {
    let old = configured();
    for new in [
        VoiceConfig {
            model: "another".into(),
            ..old.clone()
        },
        VoiceConfig {
            base_url: "http://[::1]:123/v1".into(),
            ..old.clone()
        },
    ] {
        let doc = json!({"voice": new});
        // Settings saves the model and its format in one write.
        assert_eq!(VoiceConfig::read(Some(&doc), None).config, new);
        assert_eq!(VoiceConfig::read(Some(&doc), Some(&old)).config, new);
    }
}

#[test]
fn helper_rechecks_configuration() {
    for config in [
        VoiceConfig::default(),
        VoiceConfig {
            base_url: "http://host:123/v1".into(),
            ..configured()
        },
        VoiceConfig {
            warm_seconds: 61,
            ..configured()
        },
        VoiceConfig {
            model: "invalid ?".into(),
            ..configured()
        },
    ] {
        let msg = message(Body::Begin { config, stay: None });
        assert_eq!(encode(&msg), Err(ProtocolError::InvalidConfig));
        assert_eq!(
            peer(&serde_json::to_string(&msg).unwrap()),
            Err(ProtocolError::InvalidConfig)
        );
    }
    let mut bad = json!(message(begin()));
    bad["body"]["config"]["extra"] = json!(1);
    assert!(peer(&bad.to_string()).is_err());
}

fn path() -> [(bool, Body); 9] {
    [
        (true, begin()),
        (false, Body::Ready {}),
        (true, Body::Listen { start_ns: 7 }),
        (false, Body::Live {}),
        (true, Body::Stop { release_ns: 8 }),
        (false, Body::Closed {}),
        (false, transcript()),
        (true, submit()),
        (false, result()),
    ]
}

fn advance(n: usize) -> Turn {
    let mut turn = Turn::new(42);
    for (core, body) in path().into_iter().take(n) {
        if core {
            turn.on_core(&message(body)).unwrap();
        } else {
            turn.on_helper(&message(body)).unwrap();
        }
    }
    turn
}

#[test]
fn transition_matrix_checks_both_directions() {
    let mut events = path().to_vec();
    events.extend([
        (true, Body::Cancel {}),
        (true, Body::Quit {}),
        (false, Body::Silent {}),
        (false, preview()),
        (false, Body::LocalResult(Tool::WorkspaceInfo {})),
        (false, Body::Cancelled {}),
        (false, error()),
    ]);
    for reason in [
        MicrophoneProblem::Missing,
        MicrophoneProblem::NoData,
        MicrophoneProblem::Lost,
        MicrophoneProblem::Silence,
    ] {
        events.push((
            false,
            Body::MicrophoneError {
                reason,
                device: "Mixer".into(),
            },
        ));
    }
    for step in 0..=path().len() {
        for (index, (core, body)) in events.iter().enumerate() {
            let mut turn = advance(step);
            let msg = message(body.clone());
            let (wrong, actual) = if *core {
                (turn.on_helper(&msg), turn.on_core(&msg))
            } else {
                (turn.on_core(&msg), turn.on_helper(&msg))
            };
            assert!(wrong.is_err());
            let allowed = match body {
                Body::Cancel {} | Body::Error { .. } => (1..=8).contains(&step),
                Body::Quit {} => true,
                Body::MicrophoneError { reason, .. } => match reason {
                    MicrophoneProblem::Silence => step == 6,
                    MicrophoneProblem::Missing | MicrophoneProblem::NoData => step == 3,
                    MicrophoneProblem::Lost => (3..=5).contains(&step),
                },
                Body::Silent {} => step == 6,
                Body::Text { .. } | Body::LocalResult(_) => step == 8,
                Body::Stop { .. } => step == 3 || step == 4,
                Body::Cancelled {} => false,
                // It may cross Stop.
                Body::Live {} => step == index || step == 5,
                _ => step == index,
            };
            assert_eq!(actual.is_ok(), allowed, "step {step}, {body:?}");
        }
    }
}

#[test]
fn a_conversation_takes_one_request_per_turn_without_stop() {
    let live = || {
        let mut turn = Turn::new(42);
        turn.on_core(&message(conversation(Attention::Named {})))
            .unwrap();
        turn.on_helper(&message(Body::Ready {})).unwrap();
        turn.on_core(&message(Body::Listen { start_ns: 3 }))
            .unwrap();
        turn.on_helper(&message(Body::Live {})).unwrap();
        turn
    };
    let attending = || {
        message(Body::Attending {
            state: Attending::Request,
        })
    };
    let mut turn = live();
    // No key ends the recording, so no release time can either.
    assert_eq!(turn.stop_at(8, 10), None);
    assert!(turn
        .on_core(&message(Body::Stop { release_ns: 8 }))
        .is_err());
    turn.on_core(&message(Body::Attend { seconds: 8 })).unwrap();
    turn.on_helper(&attending()).unwrap();
    turn.on_helper(&message(Body::Partial {
        revision: 1,
        text: "workspace".into(),
    }))
    .unwrap();
    assert!(turn.on_helper(&message(Body::Closed {})).is_err());
    turn.on_helper(&message(transcript())).unwrap();
    assert!(turn.on_helper(&message(Body::Superseded {})).is_err());
    turn.on_core(&message(submit())).unwrap();
    turn.on_core(&message(Body::Attend { seconds: 8 })).unwrap();
    assert!(turn.on_helper(&attending()).is_err());
    turn.on_helper(&message(Body::Superseded {})).unwrap();
    assert!(turn.is_finished());
    assert!(turn.on_helper(&message(result())).is_err());

    let mut turn = live();
    turn.on_core(&message(Body::Cancel {})).unwrap();
    assert!(turn.on_helper(&message(transcript())).is_err());
    turn.on_helper(&message(Body::Cancelled {})).unwrap();

    // A hold knows none of this.
    for step in 0..=8 {
        let mut turn = advance(step);
        assert!(turn.on_core(&message(Body::Attend { seconds: 8 })).is_err());
        assert!(turn.on_helper(&attending()).is_err());
        assert!(turn.on_helper(&message(Body::Superseded {})).is_err());
    }
    let mut turn = advance(4);
    assert!(turn.on_helper(&message(transcript())).is_err());
}

/// `voice` stays as an older Workspace knows it, or that one turns Voice off.
#[test]
fn every_sentence_counts_only_if_the_config_says_so() {
    let voice = json!({"enabled": true, "model": "test"});
    let read = |doc: &Value| VoiceConfig::read(Some(doc), None);
    let old = read(&json!({"voice": voice}));
    assert!(old.valid && !old.config.everything);
    for answers in [
        json!(null),
        json!(true),
        json!("named"),
        json!("Everything"),
        json!(["everything"]),
    ] {
        let doc = json!({"voice": voice, "voiceAnswers": answers});
        assert_eq!(read(&doc), old, "{answers}");
    }
    let new = read(&json!({"voice": voice, "voiceAnswers": "everything"}));
    assert!(new.valid && new.config.everything);
    let same = VoiceConfig {
        everything: false,
        ..new.config.clone()
    };
    assert_eq!(same, old.config);
    let inside = read(&json!({"voice": {"enabled": true, "model": "test", "everything": true}}));
    assert!(!inside.valid && !inside.config.everything);
    // The voice process gets it with the rest, and nothing new without it.
    let sent = |c: &VoiceConfig| serde_json::to_value(c).unwrap();
    assert_eq!(sent(&new.config)["everything"], true);
    assert!(sent(&old.config).get("everything").is_none());
}

#[test]
fn a_setting_from_an_older_version_is_ignored() {
    let read = |old: &str| {
        let doc = format!(r#"{{"voice":{{{old}"enabled":true,"model":"a"}}}}"#);
        VoiceConfig::read(Some(&serde_json::from_str(&doc).unwrap()), None)
    };
    let new = read("");
    assert!(new.valid);
    for old in [r#""keepListening":true,"#, r#""keepListening":1,"#] {
        let read = read(old);
        assert!(read.valid && read.config == new.config, "{old}");
    }
}

#[test]
fn a_tapped_key_turns_its_turn_into_a_conversation() {
    let keep = message(Body::Keep { seconds: 8 });
    // Until the key is up for good, at every step of the start.
    for step in 0..=8 {
        let mut turn = advance(step);
        let kept = turn.on_core(&keep).is_ok();
        assert_eq!(kept, (1..=4).contains(&step), "{step}");
        if kept {
            assert_eq!(turn.stop_at(8, 10), None);
            assert!(turn.on_core(&keep).is_err(), "once is enough");
            let stop = message(Body::Stop { release_ns: 8 });
            assert!(turn.on_core(&stop).is_err());
            turn.on_core(&message(Body::Attend { seconds: 8 })).unwrap();
        }
    }
    let mut turn = advance(4);
    turn.on_core(&keep).unwrap();
    turn.on_helper(&message(Body::Attending {
        state: Attending::Request,
    }))
    .unwrap();
    turn.on_helper(&message(transcript())).unwrap();
    let long = message(Body::Keep {
        seconds: MAX_ATTENTION + 1,
    });
    assert!(encode(&long).is_err());
}

#[test]
fn the_screen_model_can_only_take_a_request_that_core_has_sent() {
    for step in 0..=8 {
        let mut turn = advance(step);
        let taken = turn.on_helper(&message(Body::Screen { alone: true }));
        assert_eq!(taken.is_ok(), step == 8, "{step}");
        if step == 8 {
            turn.on_helper(&message(result())).unwrap();
            assert!(turn.is_finished());
            assert!(turn
                .on_helper(&message(Body::Screen { alone: true }))
                .is_err());
        }
    }
    let mut turn = advance(8);
    assert!(turn
        .on_core(&message(Body::Screen { alone: true }))
        .is_err());
}

#[test]
fn muting_closes_the_microphone_and_keeps_the_answer() {
    let submitted = || {
        let mut turn = Turn::new(42);
        turn.on_core(&message(conversation(Attention::Named {})))
            .unwrap();
        turn.on_helper(&message(Body::Ready {})).unwrap();
        turn.on_core(&message(Body::Listen { start_ns: 7 }))
            .unwrap();
        turn.on_helper(&message(Body::Live {})).unwrap();
        turn.on_helper(&message(transcript())).unwrap();
        turn.on_core(&message(submit())).unwrap();
        turn
    };
    let muted = message(Body::Muted {});
    assert!(submitted().on_helper(&muted).is_err());
    for answered in [false, true] {
        let mut turn = submitted();
        turn.on_core(&message(Body::Mute {})).unwrap();
        assert!(turn.is_muting() && turn.on_core(&message(Body::Mute {})).is_err());
        if answered {
            turn.on_helper(&message(result())).unwrap();
        }
        turn.on_helper(&muted).unwrap();
        assert!(!turn.is_muting() && turn.on_helper(&muted).is_err());
        if !answered {
            turn.on_helper(&message(result())).unwrap();
        }
        assert!(turn.is_finished());
    }
    // A cancelled turn has let go of the microphone.
    let mut turn = submitted();
    turn.on_core(&message(Body::Mute {})).unwrap();
    turn.on_core(&message(Body::Cancel {})).unwrap();
    turn.on_helper(&message(Body::Cancelled {})).unwrap();
    assert!(!turn.is_muting() && turn.is_finished());
    for step in 0..=8 {
        assert!(advance(step).on_core(&message(Body::Mute {})).is_err());
    }
    // Core still works on it, with the microphone open.
    let done = || {
        let mut turn = submitted();
        turn.on_helper(&message(result())).unwrap();
        turn
    };
    let mut turn = done();
    turn.on_core(&message(Body::Mute {})).unwrap();
    assert!(turn.is_muting() && turn.is_finished());
    turn.on_helper(&muted).unwrap();
    assert!(!turn.is_muting() && turn.is_finished());
    let mut turn = done();
    turn.on_core(&message(Body::Cancel {})).unwrap();
    assert!(turn.is_cancelling());
    turn.on_helper(&message(Body::Cancelled {})).unwrap();
    assert!(turn.is_finished());
    // Without a conversation nothing is open.
    let mut turn = advance(8);
    turn.on_helper(&message(result())).unwrap();
    assert!(turn.on_core(&message(Body::Cancel {})).is_err());
    assert!(turn.on_core(&message(Body::Mute {})).is_err());
}

#[test]
fn facts_come_before_the_request_and_have_a_limit() {
    let fact = |len| {
        message(Body::Fact {
            text: "x".repeat(len),
        })
    };
    for step in 0..=8 {
        assert_eq!(advance(step).on_core(&fact(3)).is_ok(), step == 7, "{step}");
    }
    let mut turn = advance(7);
    for _ in 0..memory::MAX_KNOWN {
        turn.on_core(&fact(memory::MAX_FACT_BYTES)).unwrap();
    }
    assert!(turn.on_core(&fact(3)).is_err());
    turn.on_core(&message(submit())).unwrap();
    assert!(encode(&fact(0)).is_err() && encode(&fact(memory::MAX_FACT_BYTES + 1)).is_err());
}

#[test]
fn earlier_questions_come_before_the_request_and_have_a_limit() {
    let earlier = |len| {
        message(Body::Earlier {
            request: "How high is it?".into(),
            answer: "x".repeat(len),
        })
    };
    for step in 0..=8 {
        // Between the final words and the request.
        let allowed = step == 7;
        assert_eq!(
            advance(step).on_core(&earlier(3)).is_ok(),
            allowed,
            "{step}"
        );
    }
    let mut turn = advance(7);
    for _ in 0..MAX_EARLIER {
        turn.on_core(&earlier(MAX_EARLIER_BYTES)).unwrap();
    }
    assert!(turn.on_core(&earlier(3)).is_err());
    turn.on_core(&message(submit())).unwrap();
    assert!(encode(&earlier(0)).is_err() && encode(&earlier(MAX_EARLIER_BYTES + 1)).is_err());
}

#[test]
fn speech_without_the_name_has_a_time_limit() {
    for body in [
        conversation(Attention::Open {
            seconds: MAX_ATTENTION + 1,
        }),
        conversation(Attention::Follow {
            seconds: 255,
            choices: 0,
            context: false,
            talk: true,
        }),
        Body::Attend { seconds: 31 },
    ] {
        assert_eq!(encode(&message(body)), Err(ProtocolError::InvalidConfig));
    }
}

#[test]
fn cancellation_retires_the_turn_before_ack() {
    for step in 1..=8 {
        let mut turn = advance(step);
        turn.on_core(&message(Body::Cancel {})).unwrap();
        assert!(turn.is_cancelling());
        for (_, body) in path() {
            assert!(turn.on_helper(&message(body)).is_err());
        }
        assert!(turn.on_helper(&message(error())).is_err());
        assert!(!turn.is_finished());
        turn.on_helper(&message(Body::Cancelled {})).unwrap();
        assert!(turn.is_finished());
        assert!(turn.on_helper(&message(Body::Cancelled {})).is_err());
    }
}

#[test]
fn delayed_stop_keeps_event_time_and_rejects_impossible_times() {
    let turn = advance(4);
    assert_eq!(
        turn.stop_at(8, 500_000_000),
        Some(Body::Stop { release_ns: 8 })
    );
    for ns in [0, 6, 11] {
        assert_eq!(turn.stop_at(ns, 10), None);
    }
    assert_eq!(advance(2).stop_at(8, 10), None);
}

#[test]
fn wrong_turn_timestamp_transcript_and_workspace_are_rejected() {
    let mut turn = advance(4);
    let stale = Message {
        turn: 43,
        body: Body::Stop { release_ns: 8 },
    };
    assert_eq!(turn.on_core(&stale), Err(ProtocolError::WrongTurn));
    assert!(turn
        .on_core(&message(Body::Stop { release_ns: 6 }))
        .is_err());
    let mut turn = advance(7);
    let mut altered = submit();
    if let Body::Submit { transcript, .. } = &mut altered {
        transcript.push('!');
    }
    assert!(turn.on_core(&message(altered)).is_err());
    turn.on_core(&message(submit())).unwrap();
    let stale = Message {
        turn: 43,
        body: result(),
    };
    assert_eq!(turn.on_helper(&stale), Err(ProtocolError::WrongTurn));
    let out_of_range = message(Body::Result(Tool::SwitchWorkspace { number: 4 }));
    assert_eq!(
        turn.on_helper(&out_of_range),
        Err(ProtocolError::InvalidTool)
    );
    turn.on_helper(&message(result())).unwrap();
    assert!(turn.is_finished());
    assert!(turn.on_helper(&message(result())).is_err());
}

#[test]
fn previews_and_reply_only_schema_preclude_actions() {
    for restricted in [true, false] {
        let mut turn = advance(7);
        let mut request = submit();
        if let Body::Submit { schema, .. } = &mut request {
            if restricted {
                *schema = Schema::ReplyOnly;
            }
        }
        turn.on_core(&message(request)).unwrap();
        if !restricted {
            turn.on_helper(&message(preview())).unwrap();
            turn.on_helper(&message(preview())).unwrap();
        }
        assert_eq!(
            turn.on_helper(&message(result())),
            Err(ProtocolError::InvalidTool)
        );
        turn.on_helper(&message(reply())).unwrap();
        assert!(turn.is_finished());
    }
}

struct Xorshift(u32);

impl Xorshift {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}

#[test]
fn random_headers_payloads_and_fragmentation_do_not_panic() {
    let mut rng = Xorshift(0xa34b5e91);
    for _ in 0..4096 {
        let n = rng.next() as usize % 512;
        let bytes: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
        let _ = decode(&bytes);
        let _ = parse_tool("reply", &String::from_utf8_lossy(&bytes), 5);
        let mut d = Decoder::default();
        for mut chunk in frame(&bytes).chunks(1 + rng.next() as usize % 32) {
            if d.decode(&mut chunk).is_err() {
                break;
            }
        }
        let _ = d.finish();
    }
}

#[test]
fn mutated_frames_and_arguments_do_not_panic() {
    let mut rng = Xorshift(0x3da1bdf4);
    let valid = encode(&message(result())).unwrap();
    let args = br#"{"number":3}"#;
    for _ in 0..4096 {
        let mut bytes = valid.clone();
        let mut input = *args;
        for _ in 0..1 + rng.next() % 3 {
            bytes[rng.next() as usize % valid.len()] = rng.next() as u8;
            input[rng.next() as usize % args.len()] = rng.next() as u8;
        }
        if let Ok(Some(msg)) = decode(&bytes) {
            assert_eq!(decode(&encode(&msg).unwrap()), Ok(Some(msg)));
        }
        if let Ok(tool) = parse_tool("move_focused", &String::from_utf8_lossy(&input), 3) {
            assert!(matches!(tool, Tool::MoveFocused { number: 1..=3 }));
        }
    }
}

#[test]
fn empty_model_edit_does_not_replace_an_enabled_destination() {
    let old = configured();
    let doc = json!({"voice": {"enabled": true, "model": "", "format": "tools", "warmSeconds": 1}});
    let update = VoiceConfig::read(Some(&doc), Some(&old));
    assert!(!update.valid);
    assert_eq!(
        update.config,
        VoiceConfig {
            warm_seconds: 1,
            ..old
        }
    );
}

#[test]
fn quit_is_terminal_even_during_cancellation() {
    let mut turn = advance(3);
    turn.on_core(&message(Body::Cancel {})).unwrap();
    turn.on_core(&message(Body::Quit {})).unwrap();
    assert!(turn.is_finished());
    for (_, body) in path() {
        let msg = message(body);
        assert!(turn.on_core(&msg).is_err());
        assert!(turn.on_helper(&msg).is_err());
    }
    assert!(turn.on_helper(&message(Body::Cancelled {})).is_err());
    assert!(turn.on_core(&message(Body::Quit {})).is_err());
}

#[test]
fn microphone_config_and_errors_are_bounded_on_the_wire() {
    let mut config = configured();
    config.microphone = Some(Microphone {
        name: "usb.1".into(),
        description: "RØDE".into(),
    });
    let msg = message(Body::Begin { config, stay: None });
    assert_eq!(decode(&encode(&msg).unwrap()), Ok(Some(msg)));
    for device in [
        "".into(),
        "x".repeat(129),
        "a\u{202e}b".into(),
        "a\nb".into(),
    ] {
        assert_eq!(
            message(Body::MicrophoneError {
                reason: MicrophoneProblem::Lost,
                device
            })
            .validate(),
            Err(ProtocolError::InvalidText)
        );
    }
}

#[test]
fn transcript_only_holds_reject_submission_and_late_revisions() {
    let mut turn = Turn::new(42);
    let partial = |revision| {
        message(Body::Partial {
            revision,
            text: "show me".into(),
        })
    };
    turn.on_core(&message(Body::BeginLocal {
        config: configured(),
    }))
    .unwrap();
    turn.on_helper(&message(Body::Ready {})).unwrap();
    turn.on_core(&message(Body::Listen { start_ns: 10 }))
        .unwrap();
    assert!(turn.on_helper(&partial(1)).is_err());
    turn.on_helper(&message(Body::Live {})).unwrap();
    turn.on_helper(&partial(1)).unwrap();
    assert!(turn.on_helper(&partial(1)).is_err());
    assert!(turn.on_core(&message(submit())).is_err());
    turn.on_core(&message(Body::Stop { release_ns: 20 }))
        .unwrap();
    turn.on_helper(&partial(2)).unwrap();
    turn.on_helper(&message(Body::Closed {})).unwrap();
    assert!(turn.on_helper(&partial(3)).is_err());
    turn.on_helper(&message(transcript())).unwrap();
    assert!(turn.is_finished());
    assert!(turn.on_core(&message(submit())).is_err());
    assert!(turn.on_helper(&message(result())).is_err());
}

#[test]
fn action_cards_never_echo_provider_prose_or_accept_invented_targets() {
    for format in [Format::Tools, Format::BufferedTools, Format::Text] {
        for text in ["Closed.", "Jetzt ist alles gespeichert.", "Done", "OK"] {
            let reply = Tool::Reply {
                text: text.into(),
                mark: Some(Mark::Focused),
            };
            assert_eq!(
                reply.for_desktop(format, "Buy a ticket"),
                Tool::Unavailable {}
            );
        }
        let close = Tool::FocusedWindow {
            action: WindowAction::Close,
        };
        for request in [
            "Close all windows",
            "Don't close this window",
            "Close the terminal",
        ] {
            assert_eq!(
                close.clone().for_desktop(format, request),
                Tool::Unavailable {}
            );
        }
        let open = Tool::OpenApp {
            name: "firefox".into(),
        };
        for request in [
            "Open Calculator",
            "Open Firefox and close this window",
            "Find a hotel",
        ] {
            assert_eq!(
                open.clone().for_desktop(format, request),
                Tool::Unavailable {}
            );
        }
        assert_eq!(open.clone().for_desktop(format, "Open Firefox."), open);
        assert_eq!(
            close.clone().for_desktop(format, "Close this window."),
            close
        );
    }
}

#[test]
fn only_a_local_recording_comes_in_pieces() {
    let piece = message(Body::Piece {
        text: "One.".into(),
    });
    for (start, local) in [
        (
            Body::BeginLocal {
                config: configured(),
            },
            true,
        ),
        (begin(), false),
    ] {
        let mut turn = Turn::new(42);
        turn.on_core(&message(start)).unwrap();
        turn.on_helper(&message(Body::Ready {})).unwrap();
        assert!(turn.on_helper(&piece).is_err());
        turn.on_core(&message(Body::Listen { start_ns: 7 }))
            .unwrap();
        turn.on_helper(&message(Body::Live {})).unwrap();
        assert_eq!(turn.on_helper(&piece).is_ok(), local);
        turn.on_core(&message(Body::Stop { release_ns: 10 }))
            .unwrap();
        assert_eq!(turn.on_helper(&piece).is_ok(), local);
        turn.on_helper(&message(Body::Closed {})).unwrap();
        assert_eq!(turn.on_helper(&piece).is_ok(), local);
    }
    assert!(message(Body::Piece { text: " ".into() })
        .validate()
        .is_err());
}

#[test]
fn levels_and_revisions_only_cross_stop_until_closed() {
    let mut turn = Turn::new(42);
    turn.on_core(&message(begin())).unwrap();
    turn.on_helper(&message(Body::Ready {})).unwrap();
    turn.on_core(&message(Body::Listen { start_ns: 7 }))
        .unwrap();
    let level = message(Body::Level { value: 160 });
    assert!(turn.on_helper(&level).is_err());
    turn.on_helper(&message(Body::Live {})).unwrap();
    turn.on_helper(&level).unwrap();
    turn.on_helper(&message(Body::Partial {
        text: "two".into(),
        revision: 1,
    }))
    .unwrap();
    turn.on_core(&message(Body::Stop { release_ns: 10 }))
        .unwrap();
    turn.on_helper(&level).unwrap();
    turn.on_helper(&message(Body::Closed {})).unwrap();
    assert!(turn.on_helper(&level).is_err());
}

#[test]
fn actions_must_match_the_direction_and_target_of_the_request() {
    let check = |phrase: &str, speech: &str| {
        commands::command(phrase)
            .unwrap()
            .for_desktop(Format::Tools, speech)
    };
    for (phrase, speech) in [
        ("open firefox", "Fire up Firefox."),
        ("open firefox", "I need Firefox"),
        ("close this window", "Get rid of this window."),
        ("close this window", "Please dismiss the current window"),
        ("previous workspace", "Switch one desktop to the left."),
        ("volume down", "Could you make the speakers quieter?"),
        ("unmute", "Unmute my sound"),
        ("exit full screen", "Please get me out of full screen"),
        ("restore", "Restore the original window size."),
        ("maximize", "Make this window the biggest"),
        ("tile left", "Put it on the left side"),
        (
            "move this window to workspace 2",
            "Send this app over to desktop 2",
        ),
        (
            "move this window to workspace 11",
            "Send this app over to desktop eleven",
        ),
    ] {
        assert_eq!(
            check(phrase, speech),
            commands::command(phrase).unwrap(),
            "{speech}"
        );
    }
    for (phrase, speech) in [
        ("open firefox", "I need FirefoxNightly"),
        ("open firefox", "Don't fire up Firefox"),
        ("open firefox", "Close Firefox"),
        ("focus firefox", "Hide Firefox"),
        ("workspace info", "Is Firefox already open?"),
        ("workspace info", "Show me the Calculator window."),
        ("open firefox", "Switch to Firefox"),
        ("close this window", "Get rid of the other window"),
        ("close this window", "Close the window on the left"),
        ("close this window", "Don't close this window"),
        ("maximize", "Restore my window size"),
        ("restore", "Maximise this window"),
        ("full screen", "Exit full screen"),
        ("exit full screen", "Switch to full screen"),
        ("mute", "Unmute"),
        ("unmute", "Mute the sound"),
        ("volume up", "Make my speakers quieter"),
        ("volume down", "Make it much louder"),
        ("tile left", "Use the right half of my screen"),
        ("tile right", "I want this window on the left"),
        ("next workspace", "Go back one desktop"),
        ("previous workspace", "Go one workspace forward"),
        ("next workspace", "Which desktop is this?"),
        ("next workspace", "Go to a different desktop"),
        ("switch to workspace 2", "Move this window to desktop two"),
        ("switch to workspace 2", "Switch to desktop three"),
        ("dark mode on", "Use the light theme"),
        ("dark mode off", "I'd like a dark theme"),
        ("dark mode on", "Turn on night light"),
        ("tile this workspace", "Use floating layout"),
        ("screenshot", "Hide the screenshot picker"),
        ("screenshot", "Take a screenshot but I changed my mind"),
        (
            "screenshot",
            "Take a screenshot but I changed my mind because this is private",
        ),
        (
            "move this window to workspace 2",
            "Move this window to workspace 2 but I changed my mind",
        ),
        (
            "move this window to workspace 2",
            "Move the icon to workspace 2",
        ),
        (
            "move this window to workspace 2",
            "Move this icon to workspace 2",
        ),
        (
            "move this window to workspace 2",
            "Send this file to desktop 2",
        ),
        ("restore", "Restore my files"),
        ("restore", "Restore this file"),
        ("maximize", "Maximise the profit of this app"),
        ("tile left", "Put this icon on the left side"),
        ("tile left", "Move the left icon"),
        ("maximize", "Make the font the biggest"),
        (
            "move this window to workspace 2",
            "Move this file2 to workspace 2",
        ),
        (
            "move this window to workspace 2",
            "Move this 2file to workspace 2",
        ),
    ] {
        assert_eq!(check(phrase, speech), Tool::Unavailable {}, "{speech}");
    }
}

const SECOND_THOUGHTS: &str =
    "stop|stop it|stop, I'll do it myself|stop please|uh, stop|wait|no wait|\
    nope|never mind|nevermind|cancel that|forget it|leave it|let it go|hold on|one moment|\
    I changed my mind|I've changed my mind because this is private|actually leave it|\
    scratch that|I take it back|on second thought|that's enough|don't do that|kidding|\
    stopp|warte|nein|lass das|vergiss es|hör auf|brich ab|\
    ich hab es mir anders überlegt|\
    wait I'll do it myself|nope I'll do it myself|wait because this is private|\
    leave it I'll do it myself|leave it for later|don't do that today|wait for me|\
    nope the other one|lass das ich mache das selbst|lass das für später";
const BETWEEN: [&str; 4] = [", ", " ", ". ", " but "];

/// All of them, and each kind of stop with how long it lasts.
fn second_thoughts() -> Vec<String> {
    let stops = "stop|stop it|hold on|leave it|wait|stopp|warte|lass das";
    let long =
        "for a second|for just a minute|for an hour|for now|für einen Moment|für eine Minute";
    let mut all: Vec<_> = SECOND_THOUGHTS.split('|').map(String::from).collect();
    for stop in stops.split('|') {
        all.extend(long.split('|').map(|long| format!("{stop} {long}")));
    }
    all
}

/// The other check: nothing that the user stopped goes on.
#[test]
fn a_second_thought_takes_every_order_back() {
    for order in [
        "Send the email",
        "Book the hotel",
        "Buy it",
        "Pay the bill",
        "Submit the form",
        "Workspace 2",
        "Search the web for cats",
        "Schick die Mail ab",
        "Buch das Hotel",
    ] {
        for thought in &second_thoughts() {
            for between in BETWEEN {
                let text = format!("{order}{between}{thought}");
                // This one says what to do instead.
                if thought != "nope the other one" {
                    assert!(
                        !meaning::meaning(&text).positive(),
                        "{text} {:?}",
                        meaning::meaning(&text)
                    );
                }
            }
        }
    }
}

/// The sentences that the reviews of this crate found.
#[test]
fn second_thoughts_from_the_reviews() {
    for text in include_str!("said/second-thoughts.txt").lines() {
        for phrase in [
            "workspace 2",
            "next workspace",
            "do not disturb on",
            "focus firefox",
            "screenshot",
            "open github.com",
            "open sound settings",
            "search the web for cats",
        ] {
            let tool = commands::command(phrase).unwrap();
            let allowed = tool.for_desktop(Format::Tools, text);
            assert_eq!(allowed, Tool::Unavailable {}, "{text}");
        }
        assert_eq!(commands::command(text), None, "{text}");
        // On a page, "press stop" is an order.
        let page = ["press stop", "click stop", "called wait", "named nope"];
        if !page.iter().any(|w| text.ends_with(w)) {
            assert!(
                !meaning::meaning(text).positive(),
                "{text} {:?}",
                meaning::meaning(text)
            );
        }
    }
}

/// "Workspace 2, stop" must not switch, however the two parts are joined.
#[test]
fn a_second_thought_stops_every_action() {
    let requests = [
        ("tile this workspace", "Tile this workspace"),
        ("workspace 2", "Workspace 2"),
        ("next workspace", "Next workspace"),
        ("focus firefox", "Focus Firefox"),
        ("open firefox", "Fire up Firefox"),
        ("open firefox", "Mach mal Firefox auf"),
        ("screenshot", "Screenshot"),
        ("full screen", "Full screen"),
        ("dark mode off", "Dark mode"),
        (
            "move this window to workspace 2",
            "Send this app over to desktop 2",
        ),
        ("volume up", "Make the speakers louder"),
        ("tile left", "Put it on the left side"),
        ("maximize", "Make this window the biggest"),
        ("next song", "Next song"),
        ("open github.com", "Open github.com"),
        ("search the web for cats", "Search the web for cats"),
        // Words that make a name of "stop" elsewhere.
        ("workspace 1", "Switch to workspace one"),
        ("dark mode on", "Turn dark mode on"),
        ("dark mode off", "Dark mode on"),
        ("night light on", "Turn night light on"),
        ("do not disturb on", "Turn DND on"),
        ("screenshot", "Take a screenshot of that"),
        ("play", "Play the song"),
        ("next song", "Skip that song"),
    ];
    for (phrase, request) in requests {
        let tool = commands::command(phrase).unwrap();
        for thought in &second_thoughts() {
            for between in BETWEEN {
                let text = format!("{request}{between}{thought}.");
                assert_eq!(
                    tool.clone().for_desktop(Format::Tools, &text),
                    Tool::Unavailable {},
                    "{text}"
                );
                assert_eq!(commands::command(&text), None, "{text}");
            }
        }
    }
    let long = format!("Open Firefox {}", "please ".repeat(200));
    assert_eq!(commands::command(&long), None);
    // These still ask for something.
    for (phrase, text) in [
        ("workspace 2", "Switch to workspace 3, no, wait, 2"),
        ("workspace 2", "Wait, workspace 2"),
        ("open firefox", "Okay, that's fine, open Firefox"),
        ("screenshot", "I changed my mind, take a screenshot"),
        ("stop the music", "Stop the music"),
        ("dark mode off", "Please stop dark mode"),
        ("exit full screen", "Can you stop full screen"),
        ("open firefox", "Fire up Firefox please, thank you"),
        ("volume up", "Make it louder, it's too quiet"),
        ("workspace 2", "Workspace 3 no wait 2"),
        ("do not disturb on", "Turn on DND for a moment"),
    ] {
        let tool = commands::command(phrase).unwrap();
        let allowed = tool.clone().for_desktop(Format::Tools, text);
        assert_eq!(allowed, tool, "{text}");
    }
}

#[test]
fn information_questions_cannot_change_anything() {
    for phrase in [
        "open firefox",
        "focus firefox",
        "close this window",
        "maximize",
        "restore",
        "full screen",
        "exit full screen",
        "tile left",
        "tile right",
        "volume up",
        "volume down",
        "mute",
        "unmute",
        "next workspace",
        "previous workspace",
        "switch to desktop 2",
        "move this window to workspace 2",
        "tile this workspace",
        "dark mode on",
        "screenshot",
    ] {
        let proposed = commands::command(phrase).unwrap();
        for start in [
            "Which",
            "What",
            "Is",
            "Did you",
            "How do I",
            "Where can I",
            "Can I",
            "Should I",
        ] {
            let question = format!("{start} {phrase}?");
            assert_eq!(commands::command(&question), None);
            assert_eq!(
                proposed.clone().for_desktop(Format::Tools, &question),
                Tool::Unavailable {},
                "{question}"
            );
        }
    }
}

#[test]
fn desktop_claims_use_whole_words_and_fillers_do_not_grant_authority() {
    for s in [
        "Yes, the screenshot has been taken.",
        "Yes, night light is now on.",
        "I closed it.",
        "Did you do that?",
        "Muted.",
    ] {
        assert!(commands::desktop(s), "{s}");
    }
    assert!(!commands::desktop("What is OpenAI?"));
    assert_eq!(
        commands::command("Okay, so, hey please mute."),
        commands::command("mute")
    );
    for s in [
        "Okay, so did you close this window?",
        "Well, how do I open Firefox?",
        "Please explain how to mute the sound.",
    ] {
        assert!(commands::question(s), "{s}");
        assert_eq!(
            Tool::Volume {
                action: Volume::Mute
            }
            .for_desktop(Format::Tools, s),
            Tool::Unavailable {}
        );
    }
}

#[test]
fn everyday_wording_reaches_the_action_and_text_requests_stay_answers() {
    let focus = |name: &str| Tool::FocusWindow { name: name.into() };
    let open = || Tool::OpenApp {
        name: "firefox".into(),
    };
    let window = |action| Tool::FocusedWindow { action };
    let dark = || Tool::DarkMode { enabled: true };
    let go = |number| Tool::SwitchWorkspace { number };
    let volume = |action| Tool::Volume { action };
    for (text, tool) in [
        ("Show Discord", focus("discord")),
        ("Show me Discord", focus("discord")),
        ("Bring up Spotify", focus("spotify")),
        ("Bring Spotify up", focus("spotify")),
        ("Bring back Discord", focus("discord")),
        ("Return to Discord", focus("discord")),
        ("Put Discord in front", focus("discord")),
        ("I want to see Discord", focus("discord")),
        ("Let me see Discord", focus("discord")),
        ("Make it dark", dark()),
        ("Toggle dark mode", dark()),
        ("Go dark", dark()),
        ("Make everything darker", dark()),
        ("Move this left", window(WindowAction::LeftHalf)),
        ("Move it to the right", window(WindowAction::RightHalf)),
        ("Put this on the left", window(WindowAction::LeftHalf)),
        ("Snap it left", window(WindowAction::LeftHalf)),
        ("Left half", window(WindowAction::LeftHalf)),
        ("Workspace 3", go(3)),
        ("Back to workspace one", go(1)),
        ("Let\u{2019}s go to workspace 3", go(3)),
        (
            "Float this",
            Tool::SetLayout {
                mode: Layout::Floating,
            },
        ),
        (
            "Tiled layout",
            Tool::SetLayout {
                mode: Layout::Tiled,
            },
        ),
        ("Grab a screenshot", Tool::Screenshot {}),
        ("Screenshot this", Tool::Screenshot {}),
        ("Just open Firefox", open()),
        ("Now open Firefox", open()),
        ("Yeah, open Firefox", open()),
        ("Let's open Firefox", open()),
        ("Can we open Firefox", open()),
        ("I would like to open Firefox", open()),
        ("Go ahead and open Firefox", open()),
        ("Silence", volume(Volume::Mute)),
        ("Volume down a bit", volume(Volume::Down)),
        ("Turn it up a bit", volume(Volume::Up)),
        ("Remove this window", window(WindowAction::Close)),
    ] {
        assert!(!commands::question(text), "{text}");
        assert_eq!(
            tool.clone().for_desktop(Format::Tools, text),
            tool,
            "{text}"
        );
    }
    for text in ["Show Discord", "Bring Spotify up for me", "Go to Discord"] {
        assert!(
            matches!(commands::command(text), Some(Tool::FocusWindow { .. })),
            "{text}"
        );
    }
    assert_eq!(commands::command("Go to 3"), None);
    assert_eq!(commands::command("Show discord and close Firefox"), None);
    for text in [
        "Show me examples",
        "Show me a recipe for pancakes",
        "Make a list of rivers on the right bank",
        "Make up a story about a dark forest",
        "Make me a meal plan",
        "Turn this into a poem",
        "Put this into French: good night",
        "Get me three ideas for dinner",
        "Go over the basics of Rust",
        "Use the word light in a sentence",
        "Name the right bank tributaries of the Rhine",
        "Let's talk about dogs",
        "I'd like to know why the sky is blue",
        "Yeah, what is a worktree?",
        "Write a poem about the dark",
        "Light travels how fast?",
        "Just explain how to mute the sound",
        "Right, what is the capital of France?",
        "Let's not close this window",
    ] {
        assert!(commands::question(text), "{text}");
    }
}

#[test]
fn a_model_may_keep_the_capitals_of_an_address() {
    let call = Tool::OpenWebsite {
        address: "example.com/Docs".into(),
    };
    // Not one of the exact sentences, so the words decide.
    let asked = "Browse up to example.com/Docs for me";
    assert_eq!(crate::commands::command(asked), None);
    assert_eq!(call.clone().for_desktop(Format::Tools, asked), call);
    let other = "Browse up to example.com/API for me";
    assert_ne!(call.clone().for_desktop(Format::Tools, other), call);
    // A server may have another page at "/docs".
    for address in ["example.com/docs", "example.com/DOCS"] {
        let changed = Tool::OpenWebsite {
            address: address.into(),
        };
        assert_eq!(
            changed.for_desktop(Format::Tools, asked),
            Tool::Unavailable {},
            "{address}"
        );
    }
}

#[test]
fn spoken_actions_in_english_and_german() {
    let open = |name: &str| Tool::OpenApp { name: name.into() };
    let site = |address: &str| Tool::OpenWebsite {
        address: address.into(),
    };
    let page = |name: &str| Tool::OpenSettingsPage { name: name.into() };
    let search = |query: &str| Tool::WebSearch {
        query: query.into(),
    };
    let media = |action| Tool::Media { action };
    let to = |target| Tool::MoveToScreen { target };
    for (text, tool) in [
        ("Yo open T3 code real quick", open("t3 code")),
        (
            "Hey could you please launch my T3 code app real quick",
            open("t3 code"),
        ),
        ("I want you to open the calculator now", open("calculator")),
        ("Open GitHub Desktop", open("github desktop")),
        ("Kannst du bitte T3 Code öffnen?", open("t3 code")),
        ("Mach mal Firefox auf", open("firefox")),
        ("Ich möchte gerne Firefox öffnen", open("firefox")),
        (
            "Open a new Firefox window",
            Tool::NewWindow {
                name: "firefox".into(),
            },
        ),
        (
            "Open Firefox in a new window",
            Tool::NewWindow {
                name: "firefox".into(),
            },
        ),
        (
            "Öffne ein neues Firefox Fenster",
            Tool::NewWindow {
                name: "firefox".into(),
            },
        ),
        ("Go to GitHub dot com", site("github.com")),
        ("Opengithub dot com.", site("github.com")),
        ("Open https://Example.com/Docs/", site("example.com/Docs/")),
        ("Öffne example.com/API", site("example.com/API")),
        ("Open the Wikipedia website", site("wikipedia.org")),
        ("Visit my bank", search("bank")),
        ("Search the web for cats and dogs", search("cats and dogs")),
        ("Suche im Internet nach Kaffee", search("kaffee")),
        ("Open sound settings", page("sound")),
        ("Open displays in settings", page("displays")),
        ("Open Settings", open("settings")),
        ("Open up Settings for me", open("settings")),
        ("Bitte starte Settings", open("settings")),
        ("Öffne die Einstellungen", open("einstellungen")),
        (
            "Go to T three code",
            Tool::FocusWindow {
                name: "t three code".into(),
            },
        ),
        (
            "Take me to t3 code",
            Tool::FocusWindow {
                name: "t3 code".into(),
            },
        ),
        ("Open system settings", open("system settings")),
        (
            "Schalte das Nachtlicht aus",
            Tool::NightLight { enabled: false },
        ),
        (
            "Turn the night light on",
            Tool::NightLight { enabled: true },
        ),
        ("Do not disturb", Tool::DoNotDisturb { enabled: true }),
        ("Bitte nicht stören", Tool::DoNotDisturb { enabled: true }),
        (
            "Turn off do not disturb",
            Tool::DoNotDisturb { enabled: false },
        ),
        (
            "Set the volume to forty five percent",
            Tool::VolumeLevel { percent: 45 },
        ),
        (
            "Turn the volume down to 10%",
            Tool::VolumeLevel { percent: 10 },
        ),
        ("Brightness at half", Tool::Brightness { percent: 50 }),
        ("Make it brighter", Tool::StepBrightness { up: true }),
        ("Dim the screen", Tool::StepBrightness { up: false }),
        ("Play music", media(Media::Play)),
        ("Stop the music", media(Media::Pause)),
        ("Skip this song", media(Media::Next)),
        ("Vorheriges Lied", media(Media::Previous)),
        ("Lock my computer", Tool::LockScreen {}),
        (
            "Reboot",
            Tool::EndSession {
                action: Session::Restart,
            },
        ),
        (
            "Turn off the computer",
            Tool::EndSession {
                action: Session::ShutDown,
            },
        ),
        (
            "Log me out",
            Tool::EndSession {
                action: Session::LogOut,
            },
        ),
        (
            "Hide this window",
            Tool::FocusedWindow {
                action: WindowAction::Minimize,
            },
        ),
        ("Move this window to the other screen", to(Screen::Other)),
        ("Put this on the left monitor", to(Screen::Left)),
        ("Was kannst du?", Tool::Help {}),
    ] {
        assert_eq!(commands::command(text), Some(tool.clone()), "{text}");
        assert_eq!(
            tool.clone().for_desktop(Format::Tools, text),
            tool,
            "{text}"
        );
        assert!(tool.validate(9).is_ok(), "{text}");
    }
    // Only a known site splits off a glued "open". Any other word is a name.
    for text in ["Openai dot com", "Opensuse dot org", "Opengithub"] {
        assert_ne!(
            commands::command(text),
            Some(site(&text.to_lowercase()[4..].replace(" dot ", "."))),
            "{text}"
        );
    }
    for text in [
        "Set volume to 130 percent",
        "Set brightness to minus ten",
        "Do not lock my computer",
        "Restart Firefox",
        "Lock this account",
        "Play chess",
        "Pause the download",
        "Move all windows to the other screen",
        "Move this window to screen two",
        "Open file:///tmp/a",
        "Open javascript:alert(1)",
        "Search for",
        "Search for my tax file",
        "Öffne Firefox nicht",
        "Soll ich Firefox öffnen?",
        "Open T3 Code if available",
        "Open T3 Code, actually no",
        "Starte Firefox und Rechner",
        "Schließe alle Fenster",
        "Is night light on?",
    ] {
        assert_eq!(commands::command(text), None, "{text}");
    }
}

#[test]
fn a_model_cannot_act_on_a_sentence_about_an_action() {
    let open = Tool::OpenApp {
        name: "firefox".into(),
    };
    for text in [
        "Translate open Firefox into German",
        "I said open Firefox yesterday",
        "Firefox will not open",
        "My Firefox opens slowly",
        "Write open Firefox on the list",
        "Open the Firefox article about cats",
        "I wonder if I should open Firefox",
    ] {
        assert_eq!(
            open.clone().for_desktop(Format::Tools, text),
            Tool::Unavailable {},
            "{text}"
        );
    }
    for tool in [
        Tool::LockScreen {},
        Tool::EndSession {
            action: Session::ShutDown,
        },
        Tool::Media {
            action: Media::Pause,
        },
        Tool::VolumeLevel { percent: 100 },
        Tool::WebSearch {
            query: "my password".into(),
        },
        Tool::OpenWebsite {
            address: "evil.com".into(),
        },
        Tool::MoveToScreen {
            target: Screen::Other,
        },
        Tool::DoNotDisturb { enabled: true },
    ] {
        for text in [
            "Find a hotel",
            "Open github.com",
            "Search the web for coffee",
            "Set the volume to 40 percent",
            "Is the music paused?",
            "Put this on the left screen",
            "Write about the lock screen",
        ] {
            assert_eq!(
                tool.clone().for_desktop(Format::Tools, text),
                Tool::Unavailable {},
                "{tool:?} {text}"
            );
        }
    }
    // Free wording still reaches the action when the words agree.
    for (tool, text) in [
        (
            Tool::Media {
                action: Media::Pause,
            },
            "Can you stop the music for a moment",
        ),
        (
            Tool::MoveToScreen {
                target: Screen::Other,
            },
            "Throw it over onto the other monitor please",
        ),
        (
            Tool::VolumeLevel { percent: 30 },
            "Get the volume down to around 30",
        ),
        (
            Tool::StepBrightness { up: true },
            "Make my screen a bit brighter",
        ),
        (
            Tool::WebSearch {
                query: "pancake recipe".into(),
            },
            "Find me a pancake recipe online",
        ),
    ] {
        assert_eq!(
            tool.clone().for_desktop(Format::Tools, text),
            tool,
            "{text}"
        );
    }
}

#[test]
fn help_shows_only_requests_that_work_and_covers_every_tool() {
    let mut shown = std::collections::HashSet::new();
    let examples = commands::HELP.iter().flat_map(|(_, list)| *list).copied();
    for text in [
        "",
        "wifi",
        "screen",
        "window",
        "music",
        "volume",
        "web",
        "dark",
        "bluetooth",
        "reboot",
        "desktop",
        "brightness",
    ] {
        for example in commands::suggest(text) {
            assert!(commands::command(example).is_some(), "{example}");
        }
    }
    for example in examples {
        let tool = commands::command(example).unwrap_or_else(|| panic!("{example}"));
        shown.insert(
            serde_json::to_value(tool).unwrap()["tool"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    for schema in tool_schemas(9) {
        let name = schema["function"]["name"].as_str().unwrap();
        assert!(
            matches!(name, "unavailable" | "reply") || shown.contains(name),
            "{name}"
        );
    }
}

#[test]
fn a_short_answer_picks_from_the_shown_list() {
    for (text, count, want) in [
        ("The first one", 3, Some(Some(0))),
        ("Number one.", 2, Some(Some(0))),
        ("Die erste", 2, Some(Some(0))),
        ("Open the second one please", 2, Some(Some(1))),
        ("the last one", 3, Some(Some(2))),
        ("third", 2, None),
        ("yes", 1, Some(Some(0))),
        ("yes", 2, None),
        ("none of them", 2, Some(None)),
        ("Cancel", 1, Some(None)),
        ("Open Firefox", 2, None),
        ("one more time", 2, None),
        ("What was the first one?", 2, None),
    ] {
        assert_eq!(commands::choice(text, count), want, "{text}");
    }
}

#[test]
fn a_request_after_a_comma_needs_a_harmless_first_part() {
    let open = || Tool::OpenApp {
        name: "firefox".into(),
    };
    let close = || Tool::FocusedWindow {
        action: WindowAction::Close,
    };
    for (text, tool, passes) in [
        ("Time to work, open Firefox", open(), true),
        (
            "My eyes hurt, turn on night light",
            Tool::NightLight { enabled: true },
            true,
        ),
        ("When the download is done, open Firefox", open(), false),
        ("She said, open Firefox", open(), false),
        ("Close this window, open Firefox", open(), false),
        ("Don't do it, open Firefox", open(), false),
        ("Time to go, close this window", close(), false),
        ("Time to go, lock the screen", Tool::LockScreen {}, false),
    ] {
        let passed = tool.clone().for_desktop(Format::Tools, text);
        assert_eq!(passed == tool, passes, "{text}");
    }
    assert_eq!(
        commands::how_to("How do I close this window?").as_deref(),
        Some("close this window")
    );
    assert_eq!(commands::how_to("How do I make tea?"), None);
}
