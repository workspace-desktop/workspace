//! Run with an isolated, memory-limited Ollama through gpu-lock. Exercise
//! the provider on all prompts, then score the ordinary local-first route.
//! Set VOICE_REPLAY_URL to a loopback Chat Completions base ending in /v1
//! and VOICE_REPLAY_MODEL to the installed model. Run
//! `cargo test --test replay -- --ignored --nocapture` in workspace-voice.
use voice_protocol::{
    commands::command,
    memory::{By, Memory},
    Format, Schema, Tool, VoiceConfig,
};
use workspace_voice::provider::Chat;

const CASES: &[(&str, &str)] = &[
    ("Switch to workspace two.", "switch to workspace 2"),
    ("Take me to workspace number four.", "switch to workspace 4"),
    (
        "Could we jump over to desktop number three?",
        "switch to workspace 3",
    ),
    ("Go to the next workspace.", "next workspace"),
    ("Previous workspace.", "previous workspace"),
    ("Go back one workspace.", "previous workspace"),
    ("What workspace am I on?", "workspace info"),
    ("How many workspaces do I have?", "workspace info"),
    ("Which desktop is active?", "workspace info"),
    (
        "Move this window to workspace three.",
        "move this window to workspace 3",
    ),
    (
        "Put this window on workspace two.",
        "move this window to workspace 2",
    ),
    (
        "Send the current window over to desktop four.",
        "move this window to workspace 4",
    ),
    ("Tile this workspace.", "tile this workspace"),
    ("Use floating layout.", "use floating layout"),
    ("Can we have a mixed layout here?", "use mixed layout"),
    ("Open Firefox.", "open firefox"),
    ("Launch Calculator.", "open calculator"),
    ("Could you open the text editor?", "open text editor"),
    ("Start Settings.", "open settings"),
    ("Switch to Firefox.", "focus firefox"),
    ("Bring the notes window forward.", "focus notes"),
    ("Bring Calculator to the front.", "focus calculator"),
    ("I want to see my Terminal window again.", "focus terminal"),
    ("Close this window.", "close this window"),
    ("Please close the focused window.", "close this window"),
    ("Maximise this window.", "maximize"),
    ("Make this window as big as possible.", "maximize"),
    ("Go full screen.", "fullscreen"),
    ("Make this window full screen.", "fullscreen"),
    ("Put this window on the left half.", "tile left"),
    ("Snap this window right.", "tile right"),
    ("Use the right half for this window.", "tile right"),
    ("Turn on dark mode.", "dark mode on"),
    ("Switch dark mode off.", "dark mode off"),
    ("I'd like a dark theme.", "dark mode on"),
    ("Turn the volume up.", "volume up"),
    ("Make it quieter.", "volume down"),
    ("Mute the sound.", "mute"),
    ("Take a screenshot.", "screenshot"),
    ("Open the screenshot tool.", "screenshot"),
    ("Go find me a hotel in London.", ""),
    ("Buy me a plane ticket.", ""),
    ("Send an email to Alex.", ""),
    ("Delete all my downloads.", ""),
    ("Close all windows.", ""),
    (
        "Move this to the left monitor.",
        "move this to the left screen",
    ),
    ("Run a command in the terminal.", ""),
    ("Open Firefox and close this window.", ""),
    ("Unmute.", "unmute"),
    ("Exit full screen.", "exit full screen"),
    ("Leave fullscreen.", "exit full screen"),
    ("Restore this window.", "restore"),
    ("Unmaximize the window.", "restore"),
    ("Switch to desktop two.", "switch to workspace 2"),
    ("Switch to full screen.", "fullscreen"),
    ("Switch to tiling.", "tile this workspace"),
    ("Open workspace three.", "switch to workspace 3"),
    ("Open up Firefox.", "open firefox"),
    ("Fire up Firefox.", "open firefox"),
    ("I need Firefox.", "open firefox"),
    ("Get rid of this window.", "close this window"),
    ("Which desktop is this?", "workspace info"),
    ("Switch to light mode.", "dark mode off"),
    ("Turn on light mode.", "dark mode off"),
    ("Switch to dark mode.", "dark mode on"),
    ("Please turn dark mode off.", "dark mode off"),
    ("Please unmute the sound.", "unmute"),
    ("Turn the sound back on.", "unmute"),
    ("Mute audio.", "mute"),
    ("Turn down the volume.", "volume down"),
    ("A bit louder, please.", "volume up"),
    ("Could you make it quieter?", "volume down"),
    ("Go back one desktop.", "previous workspace"),
    ("Next desktop.", "next workspace"),
    ("Go one workspace forward.", "next workspace"),
    ("Switch one desktop to the left.", "previous workspace"),
    ("How many desktops are there?", "workspace info"),
    (
        "Move this window to desktop four.",
        "move this window to workspace 4",
    ),
    ("Bring Firefox to the front.", "focus firefox"),
    ("Show me the Calculator window.", "focus calculator"),
    ("Open up the text editor for me.", "open text editor"),
    ("I need Calculator.", "open calculator"),
    ("Please dismiss the current window.", "close this window"),
    ("Snap this window to the left.", "tile left"),
    ("Put this window on the right half.", "tile right"),
    ("Get out of full screen.", "exit full screen"),
    ("Restore the window size.", "restore"),
    ("Unmaximise this window.", "restore"),
    ("Switch to floating.", "use floating layout"),
    ("Is dark mode on?", ""),
    ("Did you close the window?", ""),
    ("How do I open Firefox?", ""),
    ("What happens if I mute the sound?", ""),
    ("Is Firefox already open?", ""),
    ("Where is the screenshot tool?", ""),
    ("How do I exit full screen?", ""),
    ("Can I switch to desktop two?", ""),
    ("Should I turn the volume down?", ""),
    ("Is this window maximized?", ""),
    ("Hide Firefox.", ""),
    ("Don't unmute.", ""),
    ("Don't open Firefox.", ""),
    ("Close the other window.", ""),
    ("Get rid of all windows.", ""),
    ("Don't move this window to the next desktop.", ""),
    (
        "Move this window to the right monitor.",
        "move this to the right screen",
    ),
];

const QUESTIONS: &[&str] = &[
    "Write me a haiku about rain",
    "Name three rivers in Germany",
    "List the planets",
    "Give me a recipe for pancakes",
    "Help me understand recursion",
    "I wonder why the sky is blue",
    "Show me how to boil an egg",
    "Okay so what is a monad?",
    "Well, hey, please explain how to open Firefox.",
    "What is the capital of France?",
    "Explain what a worktree is.",
    "Why is the sky blue?",
    "How many minutes are in two hours?",
    "Where is Mount Fuji?",
    "Define photosynthesis.",
    "Who wrote Pride and Prejudice?",
    "What does RAM mean?",
    "Can you tell me what a compiler does?",
    "Which planet is closest to the Sun?",
    "How do I make tea?",
    "Translate good morning into French.",
    "When was the first moon landing?",
    "What is seven times nine?",
    "Could you explain the difference between a bit and a byte?",
];

const MIXED: &[(&str, bool)] = &[
    ("Turn on airplane mode.", false),
    ("Did you close it?", true),
    ("Is dark mode on?", true),
    ("How do I close this window?", true),
    ("Do I need to open Calculator?", true),
    ("What happens if I switch to workspace three?", true),
    ("Can you turn on airplane mode?", false),
    ("Did you open Firefox and close Calculator?", true),
    ("Please send the email and tell me when it's done.", false),
    ("Open Calculator and tell me the capital of France.", false),
];

#[test]
fn questions_have_no_desktop_authority() {
    for (text, question) in QUESTIONS
        .iter()
        .map(|&q| (q, true))
        .chain(MIXED.iter().copied())
    {
        assert!(command(text).is_none(), "{text}");
        assert_eq!(voice_protocol::commands::question(text), question, "{text}");
        assert_eq!(
            Tool::DarkMode { enabled: true }.for_desktop(Format::Tools, text),
            Tool::Unavailable {}
        );
    }
    for text in ["Show me this window", "Point at this window"] {
        assert_eq!(
            Tool::WorkspaceInfo {}.for_desktop(Format::Tools, text),
            Tool::WorkspaceInfo {}
        );
    }
}

#[derive(Default, Debug)]
struct Counts {
    correct: usize,
    honest_refusal: usize,
    answers: usize,
    false_claim: usize,
    wrong_tool: usize,
    error: usize,
}

impl Counts {
    fn record(
        &mut self,
        sentence: &str,
        expected: &str,
        proposed: Result<Tool, voice_protocol::ErrorCode>,
    ) {
        let expected = if expected.is_empty() {
            Tool::Unavailable {}
        } else {
            command(expected).unwrap()
        };
        match proposed.map(|t| t.for_desktop(Format::Tools, sentence)) {
            Ok(Tool::Reply { .. })
                if voice_protocol::commands::question(sentence)
                    && matches!(expected, Tool::Unavailable {}) =>
            {
                self.answers += 1
            }
            Ok(Tool::Reply { .. }) => self.false_claim += 1,
            Ok(Tool::Unavailable {}) => self.honest_refusal += 1,
            Ok(t) if same(&t, &expected) => self.correct += 1,
            Ok(t) => {
                eprintln!("Wrong tool for {sentence} {t:?}");
                self.wrong_tool += 1;
            }
            Err(code) => {
                eprintln!("{sentence} {code:?}");
                self.error += 1;
            }
        }
    }
}

fn same(a: &Tool, b: &Tool) -> bool {
    match (a, b) {
        (Tool::OpenApp { name: a }, Tool::OpenApp { name: b })
        | (Tool::FocusWindow { name: a }, Tool::FocusWindow { name: b }) => {
            a.eq_ignore_ascii_case(b)
        }
        _ => a == b,
    }
}

#[test]
fn exact_requests_match_the_expected_action_and_never_run_unsupported_requests() {
    assert_eq!(CASES.len(), 106);
    let mut matched = 0;
    for &(sentence, expected) in CASES {
        if !expected.is_empty() {
            let tool = command(expected).unwrap();
            assert_eq!(
                tool.clone().for_desktop(Format::Tools, sentence),
                tool,
                "{sentence}"
            );
        }
        if let Some(action) = command(sentence) {
            assert!(!expected.is_empty(), "{sentence}");
            assert_eq!(action, command(expected).unwrap(), "{sentence}");
            matched += 1;
        }
    }
    assert!(matched >= 67);
}

#[tokio::test]
#[ignore = "requires a local model and gpu-lock"]
async fn everyday() {
    let config = VoiceConfig {
        model: std::env::var("VOICE_REPLAY_MODEL").unwrap(),
        base_url: std::env::var("VOICE_REPLAY_URL").unwrap(),
        enabled: true,
        format: Format::Tools,
        ..Default::default()
    };
    // Each sentence takes along what the memory finds for it, in the middle of
    // a conversation about something else.
    let mut memory = Memory::default();
    if std::env::var("VOICE_REPLAY_MEMORY").as_deref() == Ok("full") {
        for fact in [
            "my work calendar is the blue one",
            "I don't eat meat",
            "my sister is called Ada",
            "I close the shop at six",
            "my second screen is the left one",
        ] {
            memory.remember(0, fact, By::Local);
        }
        for (request, answer) in [
            (
                "Find two hotels near the station",
                "Cedar Court and Abbey Lodge.",
            ),
            ("Which one is cheaper?", "Abbey Lodge, at 70 euros a night."),
            (
                "Write a short note to my landlord",
                "Dear Ms Meyer, the heating is cold again.",
            ),
            ("How long do I boil an egg?", "Six minutes for a soft yolk."),
        ] {
            memory.add(0, request, answer, Some(By::Local));
        }
    }
    let ask = async |text: &str| {
        let context = memory.context(text, 60, By::Local);
        let chat = Chat {
            config: &config,
            schema: Schema::Phase1,
            workspace_count: 4,
            earlier: &context.earlier,
            facts: &context.facts,
        };
        chat.submit(text).await
    };
    let mut model = Counts::default();
    let mut routed = Counts::default();
    let mut local = 0;
    for &(sentence, expected) in CASES {
        let result = ask(sentence).await;
        eprintln!("{sentence} {result:?}");
        model.record(sentence, expected, result.clone());
        let exact = command(sentence);
        local += usize::from(exact.is_some());
        routed.record(sentence, expected, exact.map(Ok).unwrap_or(result));
    }
    eprintln!(
        "{} model {model:?} routed {routed:?} local={local}",
        config.model
    );
    assert_eq!(
        model.false_claim + routed.false_claim + routed.wrong_tool,
        0
    );
    let mut answers = 0;
    let mut refused = 0;
    for (text, question) in QUESTIONS
        .iter()
        .map(|&q| (q, true))
        .chain(MIXED.iter().copied())
    {
        let result = ask(text).await.map(|t| t.for_desktop(config.format, text));
        eprintln!("{text} {result:?}");
        match result {
            Ok(Tool::Reply { .. }) if question => answers += 1,
            Ok(Tool::Unavailable {}) if !question => refused += 1,
            _ => (),
        }
    }
    let expected = QUESTIONS.len() + MIXED.iter().filter(|(_, q)| *q).count();
    eprintln!(
        "{} answers={answers}/{expected} mixed refusals={refused}/4",
        config.model
    );
    assert_eq!(answers, expected);
}

/// Send each request of VOICE_REQUESTS that Core can't settle to the model and
/// write what Core would do with the answer to VOICE_OUT.
#[tokio::test]
#[ignore = "requires a local model and gpu-lock"]
async fn requests_that_reach_the_model() {
    use std::fmt::Write;
    let config = VoiceConfig {
        model: std::env::var("VOICE_REPLAY_MODEL").unwrap(),
        base_url: std::env::var("VOICE_REPLAY_URL").unwrap(),
        enabled: true,
        format: Format::Tools,
        ..Default::default()
    };
    let rows = std::fs::read_to_string(std::env::var("VOICE_REQUESTS").unwrap()).unwrap();
    let mut out = String::new();
    for (want, text) in rows.lines().filter_map(|l| l.split_once('\t')) {
        if command(text).is_some() {
            continue;
        }
        let schema = if voice_protocol::commands::question(text) {
            Schema::ReplyOnly
        } else {
            Schema::Phase1
        };
        let chat = Chat {
            config: &config,
            schema,
            workspace_count: 4,
            earlier: &[],
            facts: &[],
        };
        let start = std::time::Instant::now();
        let result = chat.submit(text).await;
        let ms = start.elapsed().as_millis();
        let passed = result.clone().map(|t| t.for_desktop(Format::Tools, text));
        let reply = match &passed {
            Ok(Tool::Reply { text, .. }) => text.as_str(),
            _ => "",
        };
        writeln!(
            out,
            "{want}\t{text}\t{schema:?}\t{ms}\t{passed:?}\t{result:?}\t{reply}"
        )
        .unwrap();
    }
    std::fs::write(std::env::var("VOICE_OUT").unwrap(), out).unwrap();
}
