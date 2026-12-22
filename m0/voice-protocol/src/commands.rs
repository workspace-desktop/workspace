//! On-device commands in English and simple German. Only pointing can use
//! unfinished speech.
use crate::{web, Direction, Layout, Media, Screen, Session, Tool, Volume, WindowAction};

fn number(word: &str) -> Option<u32> {
    const NUMBERS: [&str; 20] = [
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
        "twenty",
    ];
    if word.bytes().all(|b| b.is_ascii_digit()) && !word.starts_with('0') {
        return word.parse().ok();
    }
    NUMBERS
        .iter()
        .position(|v| *v == word)
        .map(|i| i as u32 + 1)
}

fn normalize(text: &str) -> String {
    text.trim()
        .trim_end_matches(['.', '?', '!'])
        .to_lowercase()
        .replace("work space", "workspace")
        .replace("work-space", "workspace")
        .replace('\u{2019}', "'")
        .replace(',', " ")
}

const FILLERS: [&str; 29] = [
    "uh", "um", "uhm", "erm", "mm", "hmm", "hey", "yo", "hi", "hello", "ok", "okay", "so", "well",
    "please", "just", "now", "yes", "yeah", "yep", "alright", "let's", "quickly", "kindly", "real",
    "quick", "like", "then", "thanks",
];

/// The words without the polite ones around them.
pub(crate) fn request<'a>(mut words: &'a [&'a str]) -> &'a [&'a str] {
    loop {
        words = match words {
            [first, rest @ ..] if FILLERS[..22].contains(first) => rest,
            ["let", "us", rest @ ..]
            | ["go", "ahead", "and", rest @ ..]
            | ["i'd", "like", "to", rest @ ..]
            | ["i'd", "like", "you", "to", rest @ ..]
            | ["i", "would", "like", "to", rest @ ..]
            | ["i", "would", "like", "you", "to", rest @ ..]
            | ["i", "want" | "need", "you", "to", rest @ ..]
            | ["can" | "could" | "would" | "will", "you", rest @ ..]
            | [rest @ .., "real", "quick"]
            | [rest @ .., "for", "me"]
            | [rest @ .., "right", "now"]
            | [rest @ .., "thank", "you"]
            | [rest @ .., "please" | "now" | "quickly" | "thanks"] => rest,
            ["can" | "could", "we", rest @ ..] | ["i", "want" | "need", "to", rest @ ..]
                if matches!(
                    rest,
                    [
                        "open" | "launch" | "start" | "change" | "adjust" | "search",
                        ..
                    ]
                ) =>
            {
                rest
            }
            ["i", "wanna", rest @ ..] => rest,
            _ => return words,
        };
    }
}

/// A label is cheap. Include past tense claims and match whole words so
/// names such as OpenAI do not trigger it.
pub fn desktop(text: &str) -> bool {
    let lower = normalize(text);
    let mut previous = "";
    for word in lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if matches!(
            (previous, word),
            ("did" | "have", "you")
                | ("night", "light")
                | ("dark" | "light", "mode")
                | ("do", "not")
                | ("turned" | "switched", "on" | "off")
        ) || matches!(
            word,
            "app"
                | "apps"
                | "application"
                | "applications"
                | "window"
                | "windows"
                | "workspace"
                | "workspaces"
                | "desktop"
                | "desktops"
                | "computer"
                | "device"
                | "screen"
                | "screens"
                | "monitor"
                | "display"
                | "screenshot"
                | "screenshots"
                | "fullscreen"
                | "layout"
                | "audio"
                | "sound"
                | "music"
                | "speakers"
                | "volume"
                | "mute"
                | "muted"
                | "unmute"
                | "unmuted"
                | "quieter"
                | "louder"
                | "theme"
                | "brightness"
                | "bluetooth"
                | "wifi"
                | "microphone"
                | "camera"
                | "settings"
                | "notifications"
                | "browser"
                | "firefox"
                | "terminal"
                | "calculator"
                | "files"
                | "downloads"
                | "clipboard"
                | "open"
                | "opened"
                | "opening"
                | "closed"
                | "close"
                | "closing"
                | "launched"
                | "started"
                | "stopped"
                | "paused"
                | "minimized"
                | "maximized"
                | "restored"
                | "focused"
                | "tiled"
                | "locked"
                | "unlocked"
                | "enabled"
                | "disabled"
                | "moved"
                | "deleted"
                | "saved"
                | "copied"
                | "installed"
                | "sent"
                | "changed"
                | "done"
                | "completed"
        ) {
            return true;
        }
        previous = word;
    }
    false
}

/// Words that ask for an answer or forbid something. No action may follow.
fn refused(words: &[&str]) -> bool {
    words.iter().any(|w| {
        w.ends_with("n't")
            || matches!(
                *w,
                "not"
                    | "never"
                    | "cancel"
                    | "instead"
                    | "except"
                    | "without"
                    | "or"
                    | "if"
                    | "whether"
                    | "nicht"
            )
    }) || matches!(
        words,
        [
            "what"
                | "what's"
                | "which"
                | "who"
                | "who's"
                | "whose"
                | "when"
                | "where"
                | "where's"
                | "why"
                | "how"
                | "how's"
                | "is"
                | "am"
                | "are"
                | "was"
                | "were"
                | "did"
                | "do"
                | "does"
                | "has"
                | "have"
                | "should"
                | "can"
                | "would"
                | "may"
                | "will"
                | "could"
                | "tell"
                | "explain"
                | "translate"
                | "write"
                | "rewrite"
                | "say"
                | "spell"
                | "define"
                | "describe"
                | "summarize"
                | "summarise"
                | "give"
                | "imagine"
                | "compare"
                | "wer"
                | "wie"
                | "wann"
                | "warum"
                | "wo"
                | "welche"
                | "welcher"
                | "welches"
                | "soll"
                | "ist"
                | "kann"
                | "darf"
                | "erkläre"
                | "übersetze"
                | "schreibe"
                | "schreib",
            ..
        ] | [
            "i",
            "said" | "wonder" | "think" | "thought" | "know" | "opened" | "closed" | "was" | "am",
            ..
        ] | ["show", "me", "how", ..]
            | ["i", "want" | "need", "to", "know" | "understand", ..]
            | ["make", "a" | "an" | "me" | "up", ..]
    )
}

/// "How do I open Firefox?" The words after the question, if Voice does that.
pub fn how_to(text: &str) -> Option<String> {
    let lower = normalize(text);
    let words: Vec<_> = lower.split_ascii_whitespace().collect();
    let rest = match &words[..] {
        ["how", "do" | "can" | "could" | "would" | "should", "i" | "you" | "we", rest @ ..]
        | ["show" | "tell", "me", "how", "to", rest @ ..]
        | ["explain", "how", "to", rest @ ..]
        | ["how", "to", rest @ ..]
        | ["can" | "may", "i", rest @ ..] => rest.join(" "),
        ["wie", verb, "ich", rest @ ..] => format!("{verb} {}", rest.join(" ")),
        _ => return None,
    };
    command(&rest).map(|_| rest)
}

/// Whether the words ask something. Core then says it can't check that.
pub fn asks(text: &str) -> bool {
    let lower = normalize(text);
    let words: Vec<_> = lower.split_ascii_whitespace().collect();
    matches!(
        words[..],
        [
            "what"
                | "what's"
                | "which"
                | "who"
                | "when"
                | "where"
                | "why"
                | "how"
                | "is"
                | "are"
                | "was"
                | "were"
                | "did"
                | "does"
                | "has"
                | "have"
                | "check"
                | "am"
                | "wie"
                | "ist"
                | "wo"
                | "warum"
                | "wann"
                | "welche"
                | "hast",
            _,
            ..
        ]
    )
}

/// "Don't open Firefox" and "cancel" want nothing to happen.
pub fn forbids(text: &str) -> bool {
    let lower = normalize(text);
    let words: Vec<_> = lower
        .split_ascii_whitespace()
        .map(|w| w.trim_matches(['.', '?', '!']))
        .collect();
    // "Why won't it open" and "I can't open it" report a problem.
    if matches!(words[..], ["why" | "warum", ..])
        || words.iter().any(|w| matches!(*w, "can't" | "cannot"))
    {
        return false;
    }
    words.iter().any(|w| {
        matches!(
            *w,
            "don't" | "not" | "never" | "cancel" | "nevermind" | "nicht" | "no"
        )
    })
}

/// A model answers with this word instead of prose when the request was for
/// an action on this computer. Core then says what Voice can do.
pub const ACTION: &str = "ACTION";

/// Ask for words only. No action can pass [`permits`], so offering tools to a
/// model would only invite a wrong call.
pub fn question(text: &str) -> bool {
    if command(text).is_some() || pointing(text) {
        return false;
    }
    let lower = normalize(text);
    let words: Vec<_> = lower.split_ascii_whitespace().collect();
    let words = asked(request(&words));
    refused(words) || answerable(text) && !desktop(text)
}

/// "Can we have" and "do take" are requests although they start like questions.
fn asked<'a>(words: &'a [&'a str]) -> &'a [&'a str] {
    match words {
        ["can" | "could", "we", "have", rest @ ..] => rest,
        ["can" | "could", "we", "jump" | "switch" | "go", ..] => &words[2..],
        ["do", "take", ..] => &words[1..],
        words => words,
    }
}

/// Whether prose can answer this. A request to change the desktop, buy or send
/// something needs an action or a plain refusal from Core, never a model's word.
pub fn answerable(text: &str) -> bool {
    if command(text).is_some() || pointing(text) {
        return false;
    }
    let lower = normalize(text);
    let words: Vec<_> = lower.split_ascii_whitespace().collect();
    let words = request(&words);
    match words {
        ["show", "me", "how", ..] | ["i", "need", "help" | "a" | "an" | "to", ..] => true,
        ["play" | "pause" | "resume" | "skip" | "reboot" | "shutdown" | "visit", ..] => false,
        ["a", "bit" | "little", "louder" | "quieter"] => false,
        ["can" | "could", "we", "have" | "jump" | "switch" | "go", ..] => false,
        ["do", "take", ..] | ["have", "the" | "my", ..] => false,
        ["open" | "launch" | "start" | "run" | "focus" | "switch" | "close" | "minimize"
        | "maximize" | "restore" | "tile" | "lock" | "unlock" | "mute" | "unmute" | "enable"
        | "disable" | "install" | "delete" | "send" | "buy" | "cancel" | "nevermind", ..]
        | ["turn", "on" | "off", ..]
        | ["fire", "up", ..]
        | ["i", "need", ..]
        | ["set", "a", "timer", ..]
        | ["never", "mind", ..] => false,
        ["bring" | "pull" | "raise" | "snap" | "float" | "toggle" | "grab" | "capture"
        | "screenshot" | "silence" | "hide" | "dismiss" | "move" | "unmaximize" | "unmaximise"
        | "maximise" | "minimise", ..]
        | ["go" | "jump" | "return" | "back", "to" | "back", ..]
        | ["turn", "it" | "this" | "that", "up" | "down", ..] => false,
        // Short requests without a desktop noun, such as "make it dark" or
        // "workspace 3". A text request has an article or a person first.
        ["make" | "put" | "get" | "set" | "turn" | "change" | "take" | "go", next, ..]
            if !matches!(*next, "a" | "an" | "me" | "up") && supported(&words.join(" ")) =>
        {
            false
        }
        ["left" | "right", "half" | "side"] | ["dark" | "light", "mode" | "theme", ..] => false,
        ["workspace" | "volume" | "next" | "previous" | "tiled" | "floating" | "mixed"
        | "remove" | "back" | "darker" | "lighter" | "softer" | "lower" | "this" | "desktop"
        | "full", ..]
            if supported(&words.join(" ")) =>
        {
            false
        }
        ["go" | "take" | "quit" | "stop" | "turn" | "put" | "set" | "make" | "use" | "leave"
        | "exit" | "get" | "lower" | "increase" | "decrease" | "transfer" | "place" | "return"
        | "activate" | "change" | "show" | "jump", ..]
        | ["i", "want", ..]
        | ["i'd", "like", ..]
        | ["don't", ..]
        | ["do", "not", ..] => !desktop(text),
        _ => true,
    }
}

/// "Show Discord" asks for a window, "show me examples" for text. The
/// recognizer writes names with a capital letter.
fn shown_app(text: &str, words: &[&str]) -> Option<Tool> {
    let words = words.strip_suffix(&["for", "me"]).unwrap_or(words);
    let app = match words {
        ["show" | "see", app @ ..]
        | ["let", "me", "see", app @ ..]
        | ["i", "want", "to", "see", app @ ..]
        | ["bring" | "pull", "up" | "back", app @ ..]
        | ["bring", app @ .., "up" | "back"]
        | ["return" | "go" | "jump" | "back", "to", app @ ..]
        | ["go" | "jump", "back" | "over", "to", app @ ..]
        | ["take" | "bring", "me", "to", app @ ..]
        | ["put", app @ .., "in", "front"] => app,
        _ => return None,
    };
    let app = app.strip_prefix(&["me"]).unwrap_or(app);
    let app = app.strip_prefix(&["my"]).unwrap_or(app);
    let capital = |word: &str, digit: bool| {
        text.split(|c: char| c.is_whitespace() || c == ',')
            .map(|w| w.trim_end_matches(['.', '?', '!']))
            .any(|w| {
                w.eq_ignore_ascii_case(word)
                    && w.starts_with(|c: char| c.is_uppercase() || digit && c.is_ascii_digit())
            })
    };
    // "T3 code" has one capital. Core then checks the name against the real
    // windows and apps before anything happens.
    let named = match app {
        [word, rest @ ..] => {
            let digit = |w: &str| {
                w.contains(|c: char| c.is_ascii_digit()) && w.contains(char::is_alphabetic)
            };
            digit(word)
                || capital(word, false)
                    && rest.iter().all(|w| {
                        capital(w, true) || rest.iter().any(|w| digit(w) || number(w).is_some())
                    })
        }
        [] => false,
    };
    ((1..=4).contains(&app.len()) && named)
        .then(|| name(app).map(|name| Tool::FocusWindow { name }))?
}

/// Whether a short request could pass the check for some action that does
/// not need a name.
fn supported(text: &str) -> bool {
    use WindowAction::{ExitFullscreen, Fullscreen, LeftHalf, Maximize, RightHalf, Unmaximize};
    let words: Vec<_> = text.split_ascii_whitespace().collect();
    if words.len() > 8 {
        return false;
    }
    let mut tools = vec![
        Tool::Screenshot {},
        Tool::FocusedWindow {
            action: WindowAction::Close,
        },
        Tool::FocusWindow {
            // "Put Discord in front"
            name: words.get(1).copied().unwrap_or_default().into(),
        },
    ];
    tools.extend(
        [
            LeftHalf,
            RightHalf,
            Fullscreen,
            ExitFullscreen,
            Maximize,
            Unmaximize,
        ]
        .map(|action| Tool::FocusedWindow { action }),
    );
    tools.extend(
        [Direction::Next, Direction::Previous].map(|direction| Tool::StepWorkspace { direction }),
    );
    tools.extend(
        [Layout::Tiled, Layout::Floating, Layout::Mixed].map(|mode| Tool::SetLayout { mode }),
    );
    tools.extend([true, false].map(|enabled| Tool::DarkMode { enabled }));
    tools.extend(
        [Volume::Up, Volume::Down, Volume::Mute, Volume::Unmute]
            .map(|action| Tool::Volume { action }),
    );
    for number in words.iter().filter_map(|word| number(word)) {
        tools.push(Tool::SwitchWorkspace { number });
        tools.push(Tool::MoveFocused { number });
    }
    tools.iter().any(|tool| fits(tool, text))
}

/// The complete object must name the focused window. Allow a continuing
/// question, but retract the mark on a correction or a different object.
pub fn pointing(text: &str) -> bool {
    let lower = normalize(text).replace(['.', '?', '!'], " ");
    let words: Vec<_> = lower.split_ascii_whitespace().collect();
    let tail = match request(&words) {
        ["show", "me", "this", "window", tail @ ..]
        | ["point", "out" | "to" | "at", "this", "window", tail @ ..]
        | ["highlight" | "outline" | "show", "this", "window", tail @ ..] => tail,
        _ => return false,
    };
    matches!(tail, [] | ["and" | "please", ..])
        && !tail.iter().any(|w| {
            matches!(
                w.trim_matches(['.', '!', '?']),
                "no" | "not"
                    | "actually"
                    | "instead"
                    | "wait"
                    | "stop"
                    | "cancel"
                    | "never"
                    | "nevermind"
                    | "other"
                    | "another"
                    | "don't"
                    | "wrong"
                    | "sorry"
            )
        })
}

/// Require the request and "this" to survive a revision. The new
/// hypothesis must also contain the full word "window".
pub fn stable_pointing(previous: &str, current: &str) -> bool {
    if !pointing(current) {
        return false;
    }
    let old = normalize(previous);
    let new = normalize(current);
    let old: Vec<_> = old.split_ascii_whitespace().collect();
    let new: Vec<_> = new.split_ascii_whitespace().collect();
    let request_now = request(&new);
    let Some(end) = request_now.iter().position(|w| *w == "this") else {
        return false;
    };
    let before = request(&old);
    before.starts_with(&request_now[..=end])
        && (before.len() == end + 1
            || pointing(previous)
            || matches!(&before[end + 1..], ["win" | "wind" | "when"]))
}

fn destination(words: &[&str]) -> Option<u32> {
    let words = words
        .strip_suffix(&["on", "this", "screen"])
        .unwrap_or(words);
    let words = words.strip_prefix(&["number"]).unwrap_or(words);
    match words {
        [n] => number(n),
        [first, "no" | "actually", correction @ ..] => {
            // Tiny can spell a discarded "two" as "too". Only the
            // replacement can select a workspace.
            let first = first.trim_end_matches('.');
            if first != "too" {
                number(first)?;
            }
            let rest = correction.strip_prefix(&["wait"]).unwrap_or(correction);
            let rest = rest.strip_prefix(&["make", "that"]).unwrap_or(rest);
            let rest = rest.strip_prefix(&["workspace"]).unwrap_or(rest);
            let [last] = rest else { return None };
            number(last)
        }
        _ => None,
    }
}

fn name(words: &[&str]) -> Option<String> {
    let words = match words {
        ["the" | "my", rest @ ..] if !rest.is_empty() => rest,
        words => words,
    };
    // "The nightly version of T3 Code"
    if let Some(at) = words
        .windows(2)
        .position(|w| matches!(w, ["version" | "build" | "edition", "of"]))
    {
        let (kind, app) = (&words[..at], &words[at + 2..]);
        if !kind.is_empty() && !app.is_empty() && !app.contains(&"of") {
            return name(&[app, kind].concat());
        }
    }
    let words = match words {
        ["default" | "standard", rest @ ..] if !rest.is_empty() => rest,
        words => words,
    };
    let words = match words {
        [rest @ .., "app" | "application" | "program"] if !rest.is_empty() => rest,
        // "Firefox for browsing" names an app and a purpose.
        [rest @ .., "for", purpose] if !rest.is_empty() && purpose.ends_with("ing") => rest,
        words => words,
    };
    // "Open it" does not say what.
    if matches!(
        words,
        [] | ["it"
            | "this"
            | "that"
            | "them"
            | "these"
            | "those"
            | "something"
            | "anything"
            | "one"
            | "everything"]
    ) || words.iter().any(|w| {
        matches!(
            *w,
            "and"
                | "und"
                | "oder"
                | "or"
                | "if"
                | "unless"
                | "not"
                | "nicht"
                | "into"
                | "in"
                | "but"
                | "when"
                | "after"
                | "before"
                | "because"
                | "yesterday"
                | "then"
                | "instead"
                | "actually"
                | "no"
                | "except"
                | "with"
                | "on"
                | "to"
                | "please"
                | "workspace"
                | "workspaces"
                | "layout"
                | "screen"
                | "monitor"
                | "tiling"
                | "tiled"
                | "floating"
                | "mixed"
                | "mode"
                | "fullscreen"
        ) || !w
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '.' | '+' | '\'' | '_'))
    }) {
        return None;
    }
    let name = words.join(" ");
    (name.len() <= crate::MAX_NAME_BYTES).then_some(name)
}

/// Zero to one hundred, as "40", "40%", "forty" or "forty five".
fn percent(words: &[&str]) -> Option<u32> {
    let words = match words {
        [rest @ .., "percent" | "per-cent" | "prozent" | "%"] => rest,
        [rest @ .., "per", "cent"] => rest,
        words => words,
    };
    let words = words.strip_prefix(&["about"]).unwrap_or(words);
    let tens = |w: &str| {
        [
            "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
        ]
        .iter()
        .position(|t| *t == w || *t == "forty" && w == "fourty")
        .map(|i| (i as u32 + 2) * 10)
    };
    let n = match words {
        ["zero"] | ["0" | "0%"] | ["minimum"] => 0,
        ["half"] => 50,
        ["max" | "maximum" | "full" | "hundred"] | ["one" | "a", "hundred"] => 100,
        [w] => match w.split_once('-') {
            Some((a, b)) => tens(a)? + number(b).filter(|n| *n < 10)?,
            None => tens(w).or_else(|| number(w.trim_end_matches('%')))?,
        },
        [a, b] => tens(a)? + number(b).filter(|n| *n < 10)?,
        _ => return None,
    };
    (n <= 100).then_some(n)
}

fn article<'a>(words: &'a [&'a str]) -> &'a [&'a str] {
    match words {
        ["the" | "my" | "this", rest @ ..] if !rest.is_empty() => rest,
        words => words,
    }
}

/// "Turn on X", "turn X on", "enable X" and "X on".
fn toggle<'a>(words: &'a [&'a str]) -> Option<(&'a [&'a str], bool)> {
    let (thing, state) = match words {
        ["turn" | "switch" | "put", state @ ("on" | "off"), thing @ ..]
        | ["turn" | "switch" | "put", thing @ .., state @ ("on" | "off")]
        | [thing @ .., state @ ("on" | "off")] => (thing, *state == "on"),
        ["enable" | "activate", thing @ ..] => (thing, true),
        ["disable" | "deactivate", thing @ ..] => (thing, false),
        _ => return None,
    };
    Some((article(thing), state))
}

/// Actions that need no window and no workspace. The whole request must match.
fn extra(words: &[&str]) -> Option<Tool> {
    use Tool::{Brightness, DoNotDisturb, EndSession, NightLight, StepBrightness, VolumeLevel};
    if let Some((thing, enabled)) = toggle(words) {
        match thing {
            ["night", "light"] | ["nightlight"] | ["blue", "light", "filter"] => {
                return Some(NightLight { enabled });
            }
            ["do", "not", "disturb"] | ["don't", "disturb"] | ["dnd"] => {
                return Some(DoNotDisturb { enabled })
            }
            ["sound" | "audio" | "volume"] => {
                return Some(Tool::Volume {
                    action: if enabled {
                        Volume::Unmute
                    } else {
                        Volume::Mute
                    },
                });
            }
            _ => {}
        }
    }
    let simple = match words {
        ["do", "not", "disturb"]
        | ["don't", "disturb"]
        | ["mute" | "silence", "notifications"]
        | ["mute" | "silence", "my" | "the" | "all", "notifications"] => {
            DoNotDisturb { enabled: true }
        }
        ["unmute", "notifications"] | ["unmute", "my" | "the", "notifications"] => {
            DoNotDisturb { enabled: false }
        }

        ["help"]
        | ["voice", "help"]
        | ["what", "can", "you", "do"]
        | ["what", "can", "you", "do", "for", "me" | "us"]
        | ["what", "else", "can", "you", "do"]
        | ["what", "are", "you", "able", "to", "do"]
        | ["what", "can", "i", "say" | "ask" | "do"]
        | ["what", "can", "i", "say" | "ask", "you" | "here"]
        | ["what", "can", "i", "say" | "do", "to" | "with", "you"]
        | ["what", "can", "voice", "do"]
        | ["what", "can", "i", "do", "with", "voice"]
        | ["what", "do", "you", "do"]
        | ["what", "are", "your", "commands"]
        | ["access" | "control" | "use", "my" | "this" | "the", "computer" | "pc" | "laptop" | "desktop"]
        | ["do", "you", "have", "access", "to", "my" | "this" | "the", "computer" | "pc" | "laptop" | "desktop"]
        | ["what", "commands", "are", "there" | "available"]
        | ["what", "commands", "can", "i", "use" | "say"] => Tool::Help {},

        ["play"]
        | ["play" | "resume" | "continue" | "unpause", "music" | "playback" | "playing"]
        | ["play" | "resume" | "continue" | "unpause", "the" | "my" | "some", "music" | "song" | "video" | "track"]
        | ["resume"]
        | ["start", "the" | "my" | "some", "music"]
        | ["keep", "playing"] => Tool::Media {
            action: Media::Play,
        },
        ["pause"]
        | ["pause", "it" | "this" | "that"]
        | ["pause" | "stop", "music" | "playback" | "playing"]
        | ["pause" | "stop", "the" | "my" | "this" | "that", "music" | "song" | "video" | "track" | "playback"]
        | ["stop", "playing", "music"] => Tool::Media {
            action: Media::Pause,
        },
        ["next" | "skip", "song" | "track"]
        | ["skip", "this", "song" | "track"]
        | ["skip"]
        | ["skip" | "go", "to", "the", "next", "song" | "track"]
        | ["play", "the", "next", "song" | "track"]
        | ["play", "next", "song" | "track"]
        | ["next", "one"]
        | ["play", "the", "next", "one"]
        | ["skip", "this", "one"] => Tool::Media {
            action: Media::Next,
        },
        ["previous" | "last", "song" | "track"]
        | ["play" | "skip", "the", "previous" | "last", "song" | "track"]
        | ["go", "back", "to", "the", "previous" | "last", "song" | "track"]
        | ["go", "back", "a" | "one", "song" | "track"]
        | ["play", "the", "last", "song", "again"] => Tool::Media {
            action: Media::Previous,
        },

        ["brighter"]
        | ["make", "it", "brighter"]
        | ["make", "the", "screen", "brighter"]
        | ["raise" | "increase", "brightness"]
        | ["raise" | "increase", "the", "brightness"]
        | ["brightness", "up"]
        | ["turn", "up", "the", "brightness"]
        | ["turn", "the", "brightness", "up"] => StepBrightness { up: true },
        ["dimmer"]
        | ["make", "it", "dimmer"]
        | ["make", "the", "screen", "dimmer" | "darker"]
        | ["dim", "the", "screen" | "display"]
        | ["lower" | "reduce" | "decrease", "brightness"]
        | ["lower" | "reduce" | "decrease", "the", "brightness"]
        | ["brightness", "down"]
        | ["turn", "down", "the", "brightness"]
        | ["turn", "the", "brightness", "down"] => StepBrightness { up: false },

        ["lock"]
        | ["lock", "it"]
        | ["lock", "screen" | "computer" | "pc" | "laptop" | "session" | "desktop"]
        | ["lock", "the" | "my" | "this", "screen" | "computer" | "pc" | "laptop" | "session" | "desktop"] => {
            Tool::LockScreen {}
        }
        ["shut", "down"]
        | ["shutdown"]
        | ["power", "off"]
        | ["shut", "down", "the" | "my" | "this", "computer" | "pc" | "laptop" | "system"]
        | ["shut", "the" | "my" | "this", "computer" | "pc" | "laptop" | "system", "down"]
        | ["shutdown", "the" | "my" | "this", "computer" | "pc" | "laptop" | "system"]
        | ["power", "off", "the" | "my" | "this", "computer" | "pc" | "laptop" | "system"]
        | ["turn", "off", "the" | "my" | "this", "computer" | "pc" | "laptop"]
        | ["turn", "the" | "my" | "this", "computer" | "pc" | "laptop", "off"] => EndSession {
            action: Session::ShutDown,
        },
        ["restart" | "reboot"]
        | ["restart" | "reboot", "computer" | "pc"]
        | ["restart" | "reboot", "the" | "my" | "this", "computer" | "pc" | "laptop" | "system"] => {
            EndSession {
                action: Session::Restart,
            }
        }
        ["log" | "sign", "out" | "off"] | ["log" | "sign", "me", "out" | "off"] | ["logout"] => {
            EndSession {
                action: Session::LogOut,
            }
        }

        ["minimize" | "minimise"]
        | ["minimize" | "minimise" | "hide", "window"]
        | ["minimize" | "minimise", "this" | "it" | "that"]
        | ["minimize" | "minimise" | "hide", "this" | "the" | "my", "window"]
        | ["minimize" | "minimise" | "hide", "the", "focused" | "active" | "current", "window"] => {
            Tool::FocusedWindow {
                action: WindowAction::Minimize,
            }
        }
        _ => Tool::Unavailable {},
    };
    if simple != (Tool::Unavailable {}) {
        return Some(simple);
    }

    // "Set the volume to 40 percent", "volume 40%", "turn the brightness down to 10".
    let level = match words {
        ["set" | "change" | "put" | "turn" | "make" | "lower" | "raise" | "increase"
        | "decrease" | "reduce" | "bring", rest @ ..] => rest,
        words => words,
    };
    let level = match level {
        ["up" | "down", rest @ ..] => rest,
        level => level,
    };
    let (bright, amount) = match article(level) {
        ["screen", "brightness", rest @ ..] | ["brightness", rest @ ..] => (true, rest),
        ["sound", "volume", rest @ ..] | ["volume", rest @ ..] => (false, rest),
        _ => (false, &[][..]),
    };
    let amount = match amount {
        ["up" | "down", "to", rest @ ..] | ["to" | "at", rest @ ..] => rest,
        rest => rest,
    };
    if let Some(percent) = percent(amount) {
        return Some(if bright {
            Brightness { percent }
        } else {
            VolumeLevel { percent }
        });
    }

    if let Some(target) = screen(words) {
        return Some(Tool::MoveToScreen { target });
    }
    // "Search is over" searches for nothing.
    if let Some(query) = search(words).filter(|_| !crate::meaning::denies(words)) {
        return Some(Tool::WebSearch { query });
    }
    if let Some(name) = settings_page(words) {
        return Some(Tool::OpenSettingsPage { name });
    }
    website(words).or_else(|| new_window(words))
}

/// "Move this window to the other screen". A numbered screen is not clear.
fn screen(words: &[&str]) -> Option<Screen> {
    let rest = match words {
        ["move" | "send" | "put" | "bring" | "throw", rest @ ..] => rest,
        _ => return None,
    };
    let rest = match rest {
        ["this" | "the" | "my", "window", rest @ ..]
        | ["the" | "my", "focused" | "active" | "current", "window", rest @ ..]
        | ["this" | "it" | "that", rest @ ..] => rest,
        _ => return None,
    };
    let rest = rest.strip_prefix(&["over"]).unwrap_or(rest);
    let rest = match rest {
        ["to" | "on" | "onto", rest @ .., "screen" | "monitor" | "display"] => rest,
        ["to" | "on" | "onto", "the", "screen" | "monitor" | "display", "on" | "to", "the", side] => {
            std::slice::from_ref(side)
        }
        _ => return None,
    };
    Some(match article(rest) {
        ["other" | "another" | "next" | "second"] => Screen::Other,
        ["left"] => Screen::Left,
        ["right"] => Screen::Right,
        ["top" | "upper"] => Screen::Up,
        ["bottom" | "lower"] => Screen::Down,
        _ => return None,
    })
}

fn search(words: &[&str]) -> Option<String> {
    // Voice does this search itself, in its own browser.
    if matches!(
        words,
        [.., "in", "the", "background"] | [.., "in", "background"]
    ) {
        return None;
    }
    let query = match words {
        ["search", "the", "web" | "internet", "for", q @ ..]
        | ["search", "on", "the", "web" | "internet", "for", q @ ..]
        | ["search", "online" | "google" | "duckduckgo" | "web", "for", q @ ..]
        | ["do", "a", "web" | "google", "search", "for", q @ ..]
        | ["web" | "google", "search", "for", q @ ..]
        | ["search", "for", q @ .., "online"]
        | ["search", "for", q @ .., "on", "the", "web" | "internet"]
        | ["search", "for", q @ ..]
        | ["look", "up", q @ .., "online"]
        | ["look", "for", q @ .., "online"]
        | ["look" | "search", "for" | "up", q @ .., "on", "the", "web" | "internet"]
        | ["look", "up", q @ ..]
        | ["look", q @ .., "up", "online"]
        | ["google", q @ ..]
        | ["find" | "search", q @ .., "online"]
        | ["find" | "search", q @ .., "on", "the", "web" | "internet"] => q,
        ["search", q @ ..]
            if !matches!(
                q,
                [
                    "my" | "the" | "this" | "in" | "through" | "on" | "here" | "all",
                    ..
                ]
            ) =>
        {
            q
        }
        _ => return None,
    };
    let query = query.strip_prefix(&["me"]).unwrap_or(query);
    let query = match query {
        ["a" | "an" | "some", rest @ ..] => rest,
        query => query,
    };
    // Files, apps and windows are not on the web.
    if query.is_empty()
        || query.iter().any(|w| {
            matches!(
                *w,
                "file" | "files" | "folder" | "folders" | "window" | "app" | "apps"
            )
        })
        || query.iter().all(|w| {
            matches!(
                *w,
                "the" | "a" | "for" | "it" | "this" | "that" | "something"
            )
        })
    {
        return None;
    }
    let query = query.join(" ");
    (query.len() <= crate::MAX_QUERY_BYTES && query.chars().any(char::is_alphanumeric))
        .then_some(query)
}

/// The spoken page of Settings. Core finds the page. "System settings" is the app.
fn settings_page(words: &[&str]) -> Option<String> {
    let words = words.strip_suffix(&["for", "me"]).unwrap_or(words);
    let page = match words {
        ["open", "up", rest @ ..]
        | ["show", "me", rest @ ..]
        | ["open" | "show" | "launch" | "start" | "change" | "adjust", rest @ ..]
        | ["go" | "switch" | "jump", "to", rest @ ..]
        | ["take" | "bring", "me", "to", rest @ ..] => rest,
        // "Sound settings" on its own. German verbs go through german.rs.
        rest if rest.len() <= 3
            && !rest.iter().any(|w| {
                matches!(
                    *w,
                    "öffne" | "starte" | "bitte" | "zeig" | "zeige" | "mach" | "run" | "change"
                )
            }) =>
        {
            rest
        }
        _ => return None,
    };
    let page = match article(page) {
        [page @ .., "in" | "from", "settings"]
        | [page @ .., "in" | "from", "the", "settings"]
        | [page @ .., "settings" | "preferences"]
        | [page @ .., "settings", "page"]
        | ["settings", "for" | "page", page @ ..]
        | ["settings", page @ ..] => article(page),
        _ => return None,
    };
    if matches!(
        page,
        [] | ["system"
            | "workspace"
            | "desktop"
            | "computer"
            | "app"
            | "application"
            | "program"
            | "window"
            | "page"]
    ) {
        return None;
    }
    name(page)
}

/// "Open the workspace settings", also with the German noun.
fn own_settings(words: &[&str]) -> bool {
    let words = words.strip_suffix(&["for", "me"]).unwrap_or(words);
    let rest = match words {
        ["open", "up", rest @ ..]
        | ["show", "me", rest @ ..]
        | ["open" | "show" | "launch" | "start", rest @ ..]
        | ["go" | "switch" | "jump", "to", rest @ ..]
        | ["take" | "bring", "me", "to", rest @ ..] => rest,
        rest => rest,
    };
    let rest = match article(rest) {
        [rest @ .., "app"] => rest,
        rest => rest,
    };
    let settings = |w: &str| matches!(w, "settings" | "setting" | "preferences" | "einstellungen");
    match rest {
        ["workspace", noun] => settings(noun),
        ["workspace-settings" | "workspace-einstellungen"] => true,
        [noun, "of" | "for" | "von", "workspace"] => settings(noun),
        _ => false,
    }
}

fn website(words: &[&str]) -> Option<Tool> {
    // A recogniser sometimes glues "open" to the name: "Opengithub dot com".
    // Split it off only before a well known site, so "openai" stays a name.
    if let [first, rest @ ..] = words {
        if let Some(name) = first
            .strip_prefix("open")
            .filter(|n| web::site(n).is_some())
        {
            let split: Vec<_> = ["open", name]
                .into_iter()
                .chain(rest.iter().copied())
                .collect();
            if let Some(tool) = open_website(&split) {
                return Some(tool);
            }
        }
    }
    open_website(words)
}

fn open_website(words: &[&str]) -> Option<Tool> {
    let (visit, rest) = match words {
        ["browse", "to", rest @ ..] | ["visit" | "browse", rest @ ..] => (true, rest),
        ["open", "up", rest @ ..]
        | ["open" | "launch" | "load", rest @ ..]
        | ["go" | "navigate", "to", rest @ ..]
        | ["take" | "bring", "me", "to", rest @ ..]
        | ["show", "me", rest @ ..] => (false, rest),
        _ => return None,
    };
    let rest = article(rest);
    let (site, rest) = match rest {
        [rest @ .., "website" | "site" | "webpage" | "homepage"] | [rest @ .., "web", "page"] => {
            (true, rest)
        }
        [rest @ .., "page"] if web::site(&rest.join(" ")).is_some() => (true, rest),
        ["website" | "site", rest @ ..] => (true, rest),
        rest => (visit, rest),
    };
    let rest = match rest {
        [rest @ .., "in", "the" | "my", "browser"] => rest,
        rest => rest,
    };
    let text = rest.join(" ");
    if let Some(address) = web::address(&text) {
        return Some(Tool::OpenWebsite { address });
    }
    if !site {
        return None;
    }
    let name = name(rest)?;
    // Never guess an address. Search for a site that is not well known.
    Some(match web::site(&name) {
        Some(address) => Tool::OpenWebsite {
            address: address.into(),
        },
        None => Tool::WebSearch { query: name },
    })
}

fn new_window(words: &[&str]) -> Option<Tool> {
    let app = match words {
        ["open", "up", rest @ ..]
        | ["open" | "launch" | "start" | "create" | "make", rest @ ..] => rest,
        ["new" | "another", ..] => words,
        _ => return None,
    };
    let app = app.strip_suffix(&["for", "me"]).unwrap_or(app);
    let app = match app {
        ["a", "new" | "second", app @ .., "window"]
        | ["another" | "new", app @ .., "window"]
        | ["one", "more", app @ .., "window"]
        | ["a", "new", "window", "of" | "in" | "for", app @ ..]
        | ["another", "window", "of" | "in" | "for", app @ ..]
        | [app @ .., "in", "a" | "another", "window"]
        | [app @ .., "in", "a", "new" | "separate", "window"] => app,
        _ => return None,
    };
    Some(Tool::NewWindow { name: name(app)? })
}

/// The 0-based position when the words only pick from a list of `count`.
/// `Some(None)` refuses the list.
pub fn choice(text: &str, count: usize) -> Option<Option<usize>> {
    let lower = normalize(text);
    let spoken: Vec<_> = lower.split_ascii_whitespace().collect();
    let words = match &spoken[..] {
        ["yes" | "yeah" | "yep" | "ja" | "sure" | "correct"] => {
            return (count == 1).then_some(Some(0))
        }
        ["no" | "nope" | "none" | "nein" | "cancel" | "nevermind"]
        | ["never", "mind"]
        | ["none", "of", "them" | "these" | "those"]
        | ["neither"] => return Some(None),
        words => request(words),
    };
    let words = match words {
        ["open" | "launch" | "start" | "take" | "pick" | "choose" | "use" | "öffne" | "nimm"
        | "starte", rest @ ..] => rest,
        ["i", "want" | "meant" | "mean", rest @ ..] => rest,
        words => words,
    };
    let words = match words {
        ["the" | "number" | "option" | "die" | "der" | "das" | "den" | "nummer", rest @ ..] => rest,
        words => words,
    };
    let words = match words {
        [word, "one" | "option" | "app" | "choice"] => std::slice::from_ref(word),
        words => words,
    };
    let [word] = words else { return None };
    let at = match *word {
        "first" | "one" | "1" | "erste" | "ersten" | "erster" | "eins" | "1st" | "top" => 0,
        "second" | "two" | "2" | "zweite" | "zweiten" | "zweiter" | "zwei" | "2nd" => 1,
        "third" | "three" | "3" | "dritte" | "dritten" | "dritter" | "drei" | "3rd" => 2,
        "last" | "letzte" | "letzten" | "bottom" => count.checked_sub(1)?,
        _ => return None,
    };
    (at < count).then_some(Some(at))
}

/// What the Voice card shows for "what can you do?". A test checks that every
/// example works and that every tool has one.
pub const HELP: [(&str, &[&str]); 7] = [
    (
        "Apps",
        &[
            "Open Files",
            "Open a new Firefox window",
            "Switch to Firefox",
        ],
    ),
    (
        "Windows",
        &[
            "Close this window",
            "Minimize this window",
            "Move this to the other screen",
        ],
    ),
    (
        "Workspaces",
        &[
            "Go to workspace 2",
            "Move this window to workspace 2",
            "Next workspace",
            "Tile this workspace",
            "Which workspace am I on?",
        ],
    ),
    ("Web", &["Open github.com", "Search the web for pancakes"]),
    (
        "Settings",
        &[
            "Open sound settings",
            "Dark mode on",
            "Night light on",
            "Do not disturb",
        ],
    ),
    (
        "Sound and screen",
        &[
            "Volume up",
            "Volume 40 percent",
            "Pause the music",
            "Brightness 50 percent",
            "Brighter",
            "Take a screenshot",
        ],
    ),
    ("Computer", &["Lock the screen", "Restart"]),
];

/// Two requests Voice can do that are close to what was asked.
pub fn suggest(text: &str) -> [&'static str; 2] {
    let lower = normalize(text);
    let words: Vec<_> = lower.split(|c: char| !c.is_alphanumeric()).collect();
    let has = |list: &[&str]| words.iter().any(|w| list.contains(w));
    if has(&["bright", "brightness", "brighter", "dim", "helligkeit"]) {
        ["Brightness 50 percent", "Night light on"]
    } else if has(&[
        "song", "songs", "track", "play", "playlist", "spotify", "lied", "pause",
    ]) {
        ["Pause the music", "Next song"]
    } else if has(&[
        "sound",
        "volume",
        "audio",
        "speakers",
        "loud",
        "microphone",
        "mic",
        "headphones",
        "ton",
        "lautstärke",
    ]) {
        ["Volume 40 percent", "Open sound settings"]
    } else if has(&["wifi", "wi", "network", "internet", "vpn", "wlan"]) {
        ["Open network settings", "Search the web for pancakes"]
    } else if has(&["bluetooth"]) {
        ["Open Bluetooth settings", "Open sound settings"]
    } else if has(&["screen", "monitor", "display", "screens", "bildschirm"]) {
        ["Move this to the other screen", "Open display settings"]
    } else if has(&["window", "windows", "tab", "tabs", "fenster"]) {
        ["Close this window", "Minimize this window"]
    } else if has(&["workspace", "desktop", "workspaces"]) {
        ["Go to workspace 2", "Next workspace"]
    } else if has(&[
        "website", "site", "web", "google", "browser", "search", "buy", "book", "find", "weather",
        "news",
    ]) {
        ["Search the web for pancakes", "Open github.com"]
    } else if has(&[
        "notification",
        "notifications",
        "disturb",
        "theme",
        "dark",
        "light",
        "wallpaper",
        "setting",
        "settings",
    ]) {
        ["Do not disturb", "Open appearance settings"]
    } else if has(&[
        "shutdown", "restart", "reboot", "sleep", "suspend", "lock", "computer",
    ]) {
        ["Lock the screen", "Restart"]
    } else {
        ["Open Files", "Search the web for pancakes"]
    }
}

/// Words that can only mean the focused window, or nothing.
const FOCUSED: [&str; 18] = [
    "this", "that", "it", "the", "my", "window", "focused", "active", "current", "can", "could",
    "you", "would", "please", "just", "for", "me", "now",
];

/// Whether the request has no words besides polite ones and `known`. "Mute
/// Anna" and "dark mode hurts my eyes" are about something else.
fn plain(words: &[&str], known: &[&str]) -> bool {
    words.iter().all(|w| {
        known.contains(w)
            || FOCUSED.contains(w)
            || FILLERS.contains(w)
            // "2", "2nd" and "50%", but not "file2" or "2file"
            || w.starts_with(|c: char| c.is_ascii_digit())
                && matches!(
                    w.trim_start_matches(|c: char| c.is_ascii_digit() || ".,:".contains(c)),
                    "" | "%" | "st" | "nd" | "rd" | "th"
                )
            || matches!(
                *w,
                "a" | "an"
                    | "i"
                    | "i'd"
                    | "i'm"
                    | "we"
                    | "us"
                    | "let"
                    | "want"
                    | "need"
                    | "would"
                    | "will"
                    | "to"
                    | "back"
                    | "bit"
                    | "little"
                    | "again"
                    | "more"
                    | "go"
                    | "ahead"
                    | "and"
                    | "here"
                    | "is"
                    | "use"
                    | "set"
                    | "make"
                    | "turn"
                    | "switch"
                    | "change"
                    | "get"
                    | "have"
                    | "on"
                    | "off"
                    | "up"
                    | "down"
                    | "computer"
                    | "pc"
                    | "laptop"
                    | "system"
                    | "everything"
                    | "all"
                    | "wanna"
                    | "right"
                    | "real"
            )
    })
}

/// Check the tools that need their own words in the request. None leaves the
/// decision to the older checks.
fn extra_permits(tool: &Tool, words: &[&str]) -> Option<bool> {
    let has = |choices: &[&str]| words.iter().any(|w| choices.contains(w));
    // The rest of the request may only be filler. "Open" inside a longer
    // sentence is not a request to open something.
    let only = |spoken: &str, verbs: &[&str]| {
        let spoken = spoken.to_lowercase();
        let parts: Vec<_> = spoken.split_whitespace().collect();
        let Some(at) = words.windows(parts.len().max(1)).position(|w| w == parts) else {
            return false;
        };
        let rest = || words[..at].iter().chain(&words[at + parts.len()..]);
        rest().any(|w| verbs.contains(w))
            && rest().all(|w| {
                verbs.contains(w)
                    || FILLERS.contains(w)
                    || matches!(
                        *w,
                        "the"
                            | "my"
                            | "a"
                            | "an"
                            | "up"
                            | "me"
                            | "i"
                            | "app"
                            | "application"
                            | "program"
                            | "for"
                            | "us"
                            | "to"
                            | "could"
                            | "can"
                            | "you"
                            | "die"
                            | "der"
                            | "das"
                            | "den"
                            | "bitte"
                            | "mal"
                            | "mir"
                    )
            })
    };
    Some(match tool {
        Tool::OpenApp { name } => only(
            name,
            &[
                "open", "launch", "start", "fire", "need", "run", "want", "pull", "bring", "öffne",
                "starte", "öffnen", "starten", "load",
            ],
        ),
        Tool::NewWindow { name } => {
            only(name, &["new", "another"]) && has(&["open", "launch", "start", "window"])
        }
        Tool::OpenWebsite { address } => {
            // The words are in lower case. `fits` checks the capitals.
            let address = address.to_ascii_lowercase();
            let host = address
                .split(['/', '.'])
                .find(|p| *p != "www")
                .unwrap_or("");
            (only(&address, &["open", "visit", "go", "load", "browse"])
                || web::site(host).is_some_and(|a| a == address))
                && has(&["open", "visit", "go", "load", "browse", "website", "site"])
                && has(&[host, address.as_str()])
        }
        Tool::WebSearch { query } => {
            has(&["search", "google", "look", "find"])
                // Private things are not on the web.
                && !has(&[
                    "my", "this", "here", "file", "files", "folder", "folders", "mail", "mails",
                    "email", "emails", "document", "documents", "app", "apps",
                ])
                && query
                    .to_lowercase()
                    .split_whitespace()
                    .all(|w| words.contains(&w))
                && query.to_lowercase().split_whitespace().any(|w| {
                    !matches!(
                        w,
                        "search"
                            | "google"
                            | "look"
                            | "find"
                            | "up"
                            | "for"
                            | "the"
                            | "web"
                            | "internet"
                            | "online"
                            | "on"
                            | "in"
                    )
                })
        }
        Tool::OpenSettingsPage { name } => {
            has(&["settings", "preferences", "einstellungen"])
                && name.split_whitespace().all(|w| words.contains(&w))
                && has(&[
                    "open", "show", "go", "need", "see", "change", "öffne", "zeig",
                ])
        }
        Tool::NightLight { enabled } => {
            (has(&["nightlight"]) || words.windows(2).any(|w| w == ["night", "light"]))
                && has(&["on", "enable", "activate", "start"]) == *enabled
                && has(&["off", "disable", "deactivate", "stop"]) != *enabled
        }
        Tool::DoNotDisturb { enabled } => {
            has(&["dnd"])
                && has(&["on", "enable", "activate"]) == *enabled
                && has(&["off", "disable", "deactivate"]) != *enabled
        }
        Tool::VolumeLevel { percent: n } | Tool::Brightness { percent: n } => {
            let bright = matches!(tool, Tool::Brightness { .. });
            let numbers = words
                .iter()
                .filter(|w| w.contains(|c: char| c.is_ascii_digit()));
            has(&[if bright { "brightness" } else { "volume" }])
                && !has(&[
                    if bright { "volume" } else { "brightness" },
                    "by",
                    "minus",
                    "microphone",
                    "mic",
                ])
                && numbers.map(|w| percent(&[w])).eq([Some(*n)])
                && plain(
                    words,
                    &[
                        "volume",
                        "sound",
                        "audio",
                        "music",
                        "brightness",
                        "screen",
                        "display",
                        "percent",
                        "lower",
                        "raise",
                        "increase",
                        "decrease",
                        "reduce",
                        "bring",
                        "put",
                        "at",
                        "around",
                        "about",
                    ],
                )
        }
        Tool::StepBrightness { up } => {
            let more = has(&["brighter", "up", "raise", "increase", "higher"]);
            let less = has(&[
                "dimmer", "dim", "down", "lower", "reduce", "decrease", "darker",
            ]);
            has(&["brightness", "screen", "display", "monitor"])
                && more != less
                && more == *up
                && !has(&["volume", "sound"])
        }
        Tool::Media { action } => {
            has(&["music", "song", "track", "playback", "playing"])
                && words.len() <= 8
                && match action {
                    Media::Play => {
                        has(&["play", "resume", "continue", "unpause"])
                            && !has(&["pause", "stop", "next", "previous", "last"])
                    }
                    Media::Pause => has(&["pause", "stop"]) && !has(&["play", "resume"]),
                    Media::Next => has(&["next", "skip"]) && !has(&["previous", "last", "back"]),
                    Media::Previous => has(&["previous", "last", "back"]) && !has(&["next"]),
                }
        }
        Tool::MoveToScreen { target } => {
            let named: Vec<_> = [
                (Screen::Other, &["other", "another", "next", "second"][..]),
                (Screen::Left, &["left"]),
                (Screen::Right, &["right"]),
                (Screen::Up, &["top", "upper", "above"]),
                (Screen::Down, &["bottom", "lower", "below"]),
            ]
            .into_iter()
            .filter(|(_, names)| has(names))
            .map(|(s, _)| s)
            .collect();
            has(&["screen", "monitor", "display"])
                && has(&["move", "send", "put", "bring", "throw"])
                && has(&["this", "it", "that", "window"])
                && named == [*target]
                // "The notes window" is not the focused one.
                && words.iter().all(|w| {
                    FOCUSED.contains(w)
                        || matches!(
                            *w,
                            "screen" | "monitor" | "display" | "move" | "send" | "put" | "bring"
                                | "throw" | "to" | "on" | "onto" | "over" | "other" | "another"
                                | "next" | "second" | "left" | "right" | "top" | "upper" | "above"
                                | "bottom" | "lower" | "below"
                        )
                })
        }
        Tool::FocusedWindow {
            action: WindowAction::Minimize,
        } => {
            has(&["minimize", "minimise", "hide"])
                && has(&["this", "window", "it"])
                && words.iter().all(|w| {
                    FOCUSED.contains(w) || matches!(*w, "minimize" | "minimise" | "hide" | "down")
                })
        }
        // These need one of the exact forms above.
        Tool::LockScreen {} | Tool::EndSession { .. } | Tool::Help {} => false,
        _ => return None,
    })
}

/// Match the entire request. A correction can replace a number, never
/// supply an implicit command or append a second action.
pub fn command(text: &str) -> Option<Tool> {
    if crate::meaning::second_thought(text, true) {
        return None;
    }
    let lower = normalize(text);
    let tool = english(text, &lower).or_else(|| {
        let words: Vec<_> = lower.split_ascii_whitespace().collect();
        english(text, &normalize(&crate::german::english(request(&words))?))
    })?;
    Some(match tool {
        Tool::OpenWebsite { address } => Tool::OpenWebsite {
            address: web::as_written(text, address),
        },
        tool => tool,
    })
}

fn english(text: &str, lower: &str) -> Option<Tool> {
    let spoken: Vec<_> = lower
        .split_ascii_whitespace()
        .map(|w| w.trim_matches(['"', ';', ':']))
        .filter(|w| !matches!(*w, "uh" | "um" | "uhm" | "erm" | "hmm" | ""))
        .collect();
    if let Some(tool) = extra(request(&spoken)) {
        return Some(tool);
    }
    let words: Vec<_> = lower
        .split_ascii_whitespace()
        .map(|word| match word {
            "desktop" => "workspace",
            "desktops" => "workspaces",
            _ => word,
        })
        .collect();
    if own_settings(request(&words)) {
        let name = "settings".into();
        return Some(Tool::OpenApp { name });
    }
    match request(&words) {
        ["which" | "what", "workspace", "am", "i", "on" | "in"]
        | ["which" | "what", "workspace", "is", "active" | "this"]
        | ["what", "workspace", "and", "layout", "am", "i", "on"]
        | ["workspace", "info" | "information"]
        | ["how", "many", "workspaces", "do", "i", "have"]
        | ["how", "many", "workspaces", "are", "there"] => Some(Tool::WorkspaceInfo {}),
        ["switch" | "go" | "jump", "to", "workspace", n @ ..]
        | ["switch" | "go", "over" | "back", "to", "workspace", n @ ..]
        | ["take" | "bring", "me", "to", "workspace", n @ ..]
        | ["activate" | "open", "workspace", n @ ..]
        | ["workspace", n @ ..] => Some(Tool::SwitchWorkspace {
            number: destination(n)?,
        }),
        ["switch" | "go" | "jump", "to", "the", n @ ("first" | "second" | "third" | "fourth"), "workspace"]
        | ["take" | "bring", "me", "to", "the", n @ ("first" | "second" | "third" | "fourth"), "workspace"] => {
            Some(Tool::SwitchWorkspace {
                number: match *n {
                    "first" => 1,
                    "second" => 2,
                    "third" => 3,
                    _ => 4,
                },
            })
        }
        ["move" | "send" | "put", "this" | "the" | "my", "window", "to" | "on" | "onto", "workspace", n @ ..]
        | ["move" | "send" | "put", "this" | "it", "to" | "on" | "onto", "workspace", n @ ..]
        | ["move" | "send" | "put", "the" | "my", "focused" | "active" | "current", "window", "to" | "on" | "onto", "workspace", n @ ..]
        | ["move" | "send", "the" | "my", "focused" | "active" | "current", "window", "over", "to", "workspace", n @ ..]
        | ["move" | "send" | "put", "the", "window", "i'm", "using", "to" | "on", "workspace", n @ ..] => {
            Some(Tool::MoveFocused {
                number: destination(n)?,
            })
        }
        ["tile", "this" | "the", "workspace"]
        | ["tile", "the" | "these", "windows", "on", "this", "workspace"] => {
            Some(Tool::SetLayout {
                mode: Layout::Tiled,
            })
        }
        ["set" | "change" | "switch", "this" | "the", "workspace", "to", mode, "layout" | "mode"]
        | ["set" | "change" | "switch", "this" | "the", "workspace", "to", mode]
        | ["make", "this", "workspace", mode]
        | ["set" | "change" | "switch", "the" | "this", "layout", "to", mode]
        | ["switch", "to", mode @ ("tiling" | "tiled" | "floating" | "mixed"), "layout" | "mode"]
        | ["switch", "to", mode @ ("tiling" | "tiled" | "floating" | "mixed")]
        | ["use", "a" | "the", mode, "layout"]
        | ["use", mode, "layout" | "mode"] => Some(Tool::SetLayout {
            mode: match *mode {
                "tiled" | "tiling" => Layout::Tiled,
                "floating" => Layout::Floating,
                "mixed" => Layout::Mixed,
                _ => return None,
            },
        }),
        ["next", "workspace"]
        | ["switch" | "go", "to", "the", "next", "workspace"]
        | ["switch" | "go", "to", "next", "workspace"] => Some(Tool::StepWorkspace {
            direction: Direction::Next,
        }),
        ["previous", "workspace"]
        | ["go", "back", "one", "workspace"]
        | ["switch" | "go", "to", "the", "previous", "workspace"]
        | ["switch" | "go", "to", "previous", "workspace"] => Some(Tool::StepWorkspace {
            direction: Direction::Previous,
        }),
        ["take", "a", "screenshot"]
        | ["grab" | "make" | "capture", "a", "screenshot"]
        | ["i", "need" | "want", "a", "screenshot"]
        | ["take", "a", "screen", "shot"]
        | ["screenshot"]
        | ["open", "screenshot", "tool"]
        | ["open", "the", "screenshot", "tool"] => Some(Tool::Screenshot {}),
        ["turn" | "switch", state @ ("on" | "off"), "dark", "mode"]
        | ["turn" | "switch", "dark", "mode", state @ ("on" | "off")]
        | ["dark", "mode", state @ ("on" | "off")] => Some(Tool::DarkMode {
            enabled: *state == "on",
        }),
        ["enable", "dark", "mode"] => Some(Tool::DarkMode { enabled: true }),
        ["disable", "dark", "mode"] => Some(Tool::DarkMode { enabled: false }),
        ["enable", "light", "mode"]
        | ["turn" | "switch", "on" | "to", "light", "mode"]
        | ["turn" | "switch", "light", "mode", "on"]
        | ["light", "mode", "on"]
        | ["light", "mode"] => Some(Tool::DarkMode { enabled: false }),
        ["dark", "mode"]
        | ["switch", "to", "dark", "mode"]
        | ["make", "it", "dark"]
        | ["make", "it", "dark", "mode"] => Some(Tool::DarkMode { enabled: true }),
        ["quieter"]
        | ["a", "bit" | "little", "quieter"]
        | ["make", "it", "quieter"]
        | ["lower" | "decrease" | "reduce", "the", "volume"] => Some(Tool::Volume {
            action: Volume::Down,
        }),
        ["louder"]
        | ["a", "bit" | "little", "louder"]
        | ["make", "it", "louder"]
        | ["raise" | "increase", "the", "volume"] => Some(Tool::Volume { action: Volume::Up }),
        ["volume", way @ ("up" | "down")]
        | ["volume", way @ ("up" | "down"), "a", "bit" | "little"]
        | ["turn", "it", way @ ("up" | "down")]
        | ["turn", "it", way @ ("up" | "down"), "a", "bit" | "little"]
        | ["turn", way @ ("up" | "down"), "the", "volume" | "sound" | "music"]
        | ["turn", "the", "volume" | "sound" | "music", way @ ("up" | "down")]
        | ["turn", "the", "volume" | "sound" | "music", way @ ("up" | "down"), "a", "bit" | "little"] => {
            Some(Tool::Volume {
                action: if *way == "up" {
                    Volume::Up
                } else {
                    Volume::Down
                },
            })
        }
        ["mute"]
        | ["mute", "audio" | "sound" | "volume" | "it" | "this"]
        | ["mute", "the" | "my", "computer" | "pc" | "laptop" | "speakers"]
        | ["mute", "the" | "my", "audio" | "sound" | "volume"] => Some(Tool::Volume {
            action: Volume::Mute,
        }),
        ["unmute"]
        | ["unmute", "audio" | "sound" | "volume"]
        | ["unmute", "the", "audio" | "sound" | "volume"]
        | ["turn", "the", "sound", "back", "on"] => Some(Tool::Volume {
            action: Volume::Unmute,
        }),
        ["close", "this" | "the" | "my", "window"]
        | ["close", "this" | "the" | "my", "app" | "application" | "program"]
        // What the speech models write for "close this app".
        | ["close", "this", "add" | "ad" | "ab" | "ap" | "abb" | "up"]
        | ["close", "the", "focused" | "current" | "active", "window"] => {
            Some(Tool::FocusedWindow {
                action: WindowAction::Close,
            })
        }
        ["make", "this" | "the", "window", "as", "big", "as", "possible"]
        | ["maximize" | "maximise"]
        | ["maximize" | "maximise", "this" | "the" | "my", "window"]
        | ["maximize" | "maximise", "the", "focused" | "active", "window"] => {
            Some(Tool::FocusedWindow {
                action: WindowAction::Maximize,
            })
        }
        ["unmaximize" | "unmaximise" | "restore"]
        | ["unmaximize" | "unmaximise" | "restore", "this" | "the" | "my", "window"]
        | ["restore", "the", "window", "size"] => Some(Tool::FocusedWindow {
            action: WindowAction::Unmaximize,
        }),
        ["exit" | "leave", "full", "screen"]
        | ["exit" | "leave", "fullscreen"]
        | ["get", "out", "of", "full", "screen"]
        | ["turn", "off", "full", "screen"] => Some(Tool::FocusedWindow {
            action: WindowAction::ExitFullscreen,
        }),
        ["full", "screen"]
        | ["switch", "to", "full", "screen"]
        | ["switch", "to", "fullscreen"]
        | ["fullscreen"]
        | ["go", "full", "screen"]
        | ["fullscreen", "this" | "the", "window"]
        | ["make", "this" | "the", "window", "full", "screen"]
        | ["make", "this" | "the", "window", "fullscreen"] => Some(Tool::FocusedWindow {
            action: WindowAction::Fullscreen,
        }),
        ["put" | "tile" | "snap", "this" | "the", "window", "to", "the", side @ ("left" | "right")]
        | ["put" | "tile" | "snap", "this" | "the", "window", "on", "the", side @ ("left" | "right")]
        | ["tile" | "snap", side @ ("left" | "right")]
        | ["use", "the", side @ ("left" | "right"), "half", "for", "this" | "the", "window"]
        | ["tile" | "snap", "this" | "the", "window", side @ ("left" | "right")]
        | ["put" | "snap" | "tile", "this" | "the", "window", "on" | "to", "the", side @ ("left" | "right"), "half"]
        | ["put", "this" | "the", "window", "on", "the", side @ ("left" | "right"), "half", "of", "the", "screen"] => {
            Some(Tool::FocusedWindow {
                action: if *side == "left" {
                    WindowAction::LeftHalf
                } else {
                    WindowAction::RightHalf
                },
            })
        }
        ["open" | "launch" | "start" | "run", ..] | ["fire", "up", ..] => {
            let app = match request(&words) {
                ["open" | "fire" | "start", "up", app @ ..] => app,
                [_, app @ ..] => app,
                [] => return None,
            };
            let app = app.strip_suffix(&["for", "me"]).unwrap_or(app);
            // "GitHub Desktop" is an app. "Another desktop" is a workspace.
            let app: Vec<_> = match app {
                [first @ .., last, "workspace"]
                    if lower.contains("desktop")
                        && !first.contains(&"workspace")
                        && !matches!(
                            *last,
                            "another"
                                | "new"
                                | "next"
                                | "previous"
                                | "other"
                                | "the"
                                | "my"
                                | "a"
                                | "this"
                                | "workspace"
                        ) =>
                {
                    first.iter().copied().chain([*last, "desktop"]).collect()
                }
                app => app.to_vec(),
            };
            Some(Tool::OpenApp { name: name(&app)? })
        }
        ["focus", "on", app @ ..]
        | ["focus", app @ ..]
        | ["show", "me", "the", app @ .., "window"]
        | ["i", "want", "to", "see", "my" | "the", app @ .., "window", "again"]
        | ["switch", "to", app @ ..]
        | ["bring", app @ .., "to", "the", "front"]
        | ["bring", app @ .., "forward"] => {
            let app = app.strip_suffix(&["window"]).unwrap_or(app);
            Some(Tool::FocusWindow { name: name(app)? })
        }
        words => shown_app(text, words),
    }
}

/// The name in a request that may ask for an app, such as "give me a terminal".
/// "Give me a recipe" has the same form. Core starts something only when the
/// words are exactly the name of an app, and asks a model otherwise.
pub fn maybe_app(text: &str) -> Option<String> {
    let lower = normalize(text);
    let spoken: Vec<_> = lower.split_ascii_whitespace().collect();
    let words = request(&spoken);
    if command(text).is_some()
        || refused(words) && !matches!(words, ["mind", ..] | ["give", "me", ..])
    {
        return None;
    }
    let rest = match words {
        ["mind", "opening" | "starting" | "launching", rest @ ..]
        | ["bring", "me", "to", rest @ ..]
        | ["get" | "give" | "show" | "bring", "me", rest @ ..]
        | ["pull" | "bring", "up", rest @ ..]
        | ["take", "me", "to", rest @ ..]
        | ["go" | "switch", "over", "to", rest @ ..]
        | ["go", "to", rest @ ..]
        | ["pop", "open", rest @ ..]
        | ["load", "up", rest @ ..]
        | ["i", "want" | "need", "to", "use" | "see", rest @ ..]
        | ["get" | "check" | "run" | "see" | "use", rest @ ..]
        | ["i", "need" | "want", rest @ ..] => rest,
        _ => return None,
    };
    let rest = match rest {
        ["a" | "an" | "some", rest @ ..] => rest,
        rest => rest,
    };
    name(rest.strip_suffix(&["window"]).unwrap_or(rest))
}

/// "Discord." and nothing else. Core opens it only if an app has this name and
/// nothing on the screen waits for an answer.
pub fn lone_app(text: &str) -> Option<String> {
    let lower = normalize(text);
    let spoken: Vec<_> = lower.split_ascii_whitespace().collect();
    let words = request(&spoken);
    let lone = (1..=4).contains(&words.len())
        && !matches!(words, ["my" | "the" | "a" | "an" | "your", ..])
        // Words of a conversation that are also kinds of apps.
        && !matches!(words, ["web" | "internet" | "post" | "explorer" | "editor" | "inbox"]);
    if !lone || refused(words) || command(text).is_some() {
        return None;
    }
    name(words)
}

/// The speech model was almost as sure of another word. Take that word if it
/// turns the sentence into a whole command, and only for something that is easy
/// to undo or shows at once. Nothing here ends the session, locks it or sends
/// words away.
pub fn one_sound_away<'a>(
    text: &str,
    hints: impl Iterator<Item = (&'a str, &'a str)>,
) -> Option<String> {
    let clean = |w: &str| {
        w.trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase()
    };
    let words: Vec<&str> = text.split_whitespace().collect();
    let lower = normalize(text);
    let plain: Vec<_> = lower.split_ascii_whitespace().collect();
    if words.len() > 8 || command(text).is_some() || refused(request(&plain)) || forbids(text) {
        return None;
    }
    // What the speech models write for a verb with a pause behind it.
    let verb = match plain.first().filter(|_| words.len() < 5) {
        Some(&"opened") => Some(("opened", "open")),
        Some(&"clothes") => Some(("clothes", "close")),
        _ => None,
    };
    let mut found: Option<String> = None;
    for (heard, other) in hints.chain(verb) {
        let heard = clean(heard);
        let mut at = (0..words.len()).filter(|i| clean(words[*i]) == heard);
        let (Some(i), None) = (at.next(), at.next()) else {
            continue;
        };
        let mut changed: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        changed[i] = words[i]
            .to_lowercase()
            .replace(&heard, &other.to_lowercase());
        let changed = changed.join(" ");
        let allowed = command(&changed).is_some_and(|tool| {
            !matches!(
                tool,
                Tool::EndSession { .. }
                    | Tool::LockScreen {}
                    | Tool::WebSearch { .. }
                    | Tool::OpenWebsite { .. }
            )
        });
        if allowed
            && found
                .replace(changed.clone())
                .is_some_and(|old| old != changed)
        {
            return None;
        }
    }
    found
}

/// Exact commands take precedence. For less predictable wording, check the
/// proposed target and direction against the utterance, never model prose.
pub(crate) fn permits(tool: &Tool, transcript: &str) -> bool {
    let own_words = |words: &[&str]| extra_permits(tool, words).is_some();
    (!answerable(transcript) || with_request(transcript, own_words)) && fits(tool, transcript)
        || after_comma(transcript).is_some_and(|last| harmless(tool) && permits(tool, last))
}

/// "Time to work, open Firefox" asks in its last part. The first part must not
/// set a condition, report what somebody said or ask for something else.
fn after_comma(transcript: &str) -> Option<&str> {
    let (first, last) = transcript.rsplit_once(',')?;
    let lower = normalize(first);
    let words: Vec<_> = lower.split_ascii_whitespace().collect();
    let other = words.iter().any(|w| {
        matches!(
            *w,
            "after"
                | "before"
                | "once"
                | "until"
                | "when"
                | "unless"
                | "while"
                | "later"
                | "tomorrow"
                | "said"
                | "says"
                | "say"
                | "saying"
                | "told"
                | "tells"
                | "asked"
                | "asks"
                | "wrote"
                | "called"
                | "translate"
                | "wenn"
                | "falls"
                | "nachdem"
                | "sobald"
                | "sagte"
                | "sagt"
                | "morgen"
        )
    });
    (!other && !refused(&words) && command(first).is_none()).then_some(last)
}

/// Easy to undo. Closing, locking and ending the session need a whole request.
fn harmless(tool: &Tool) -> bool {
    !matches!(
        tool,
        Tool::LockScreen {}
            | Tool::EndSession { .. }
            | Tool::MoveFocused { .. }
            | Tool::FocusedWindow {
                action: WindowAction::Close
            }
    )
}

fn with_request<T>(transcript: &str, run: impl FnOnce(&[&str]) -> T) -> T {
    let text = normalize(transcript);
    let tokens: Vec<_> = text
        .split_whitespace()
        .map(|w| w.trim_matches(['.', '?', '!', '"', ':', ';']))
        .collect();
    run(asked(request(&tokens)))
}

fn fits(tool: &Tool, transcript: &str) -> bool {
    if let Some(exact) = command(transcript) {
        match (&exact, tool) {
            (Tool::OpenApp { .. }, Tool::OpenApp { .. })
            | (Tool::FocusWindow { .. }, Tool::FocusWindow { .. })
                if exact != *tool => {}
            _ => return exact == *tool,
        }
    }

    // The words are compared in lower case, and a path has the capitals that the
    // request gave it.
    let written = match tool {
        Tool::OpenWebsite { address } => {
            web::as_written(transcript, address.to_ascii_lowercase()) == *address
        }
        _ => true,
    };
    written
        && !crate::meaning::second_thought(transcript, false)
        && with_request(transcript, |words| fits_words(tool, words))
}

fn fits_words(tool: &Tool, words: &[&str]) -> bool {
    let has = |choices: &[&str]| words.iter().any(|w| choices.contains(w));
    if matches!(tool, Tool::WorkspaceInfo {}) {
        return has(&["workspace", "workspaces", "desktop", "desktops", "layout"]);
    }
    // "But" changes the request in a way that this cannot read.
    let but = words.iter().skip(1).any(|w| matches!(*w, "but" | "aber"));
    if refused(words) || but || has(&["no", "and", "then", "und"]) {
        return false;
    }
    if let Some(allowed) = extra_permits(tool, words) {
        return allowed;
    }

    let named = |name: &str| {
        let name = name.to_ascii_lowercase();
        let parts: Vec<_> = name.split_whitespace().collect();
        !parts.is_empty() && words.windows(parts.len()).any(|w| w == parts)
    };
    let workspace = has(&["workspace", "desktop"]);
    let moving = has(&["move", "put", "send", "transfer", "place"]);
    let leaving = has(&["leave", "exit", "off", "out", "disable", "stop", "quit"]);
    let left = has(&["left"]);
    let right = has(&["right"]);
    // "Move the left icon" and "move this icon" are about something else.
    let window = has(&["window", "app", "it", "this", "that", "side", "half"])
        && plain(
            words,
            &[
                "app",
                "application",
                "one",
                "whole",
                "entire",
                "move",
                "put",
                "send",
                "transfer",
                "place",
                "snap",
                "tile",
                "dock",
                "stick",
                "push",
                "throw",
                "bring",
                "take",
                "over",
                "onto",
                "into",
                "in",
                "at",
                "of",
                "from",
                "workspace",
                "desktop",
                "number",
                "one",
                "two",
                "three",
                "four",
                "five",
                "six",
                "seven",
                "eight",
                "nine",
                "ten",
                "eleven",
                "twelve",
                "thirteen",
                "fourteen",
                "fifteen",
                "sixteen",
                "seventeen",
                "eighteen",
                "nineteen",
                "twenty",
                "left",
                "right",
                "side",
                "half",
                "hand",
                "screen",
                "biggest",
                "largest",
                "as",
                "possible",
                "size",
                "original",
                "old",
                "previous",
                "normal",
                "its",
                "restore",
                "maximize",
                "maximise",
                "unmaximize",
                "unmaximise",
                "fill",
            ],
        );
    match tool {
        Tool::FocusWindow { name } => {
            named(name)
                && !has(&["hide", "close", "minimize", "minimise"])
                && has(&["bring", "focus", "switch", "show", "see", "front", "return"])
                // "A picture of a terminal" is not a window.
                && !has(&["of", "how", "about", "picture", "photo"])
        }
        Tool::FocusedWindow {
            action: WindowAction::Close,
        } => {
            let words = words.strip_suffix(&["for", "me"]).unwrap_or(words);
            let target = match words {
                ["get", "rid", "of", target @ ..]
                | ["dismiss" | "close" | "remove", target @ ..] => target,
                _ => return false,
            };
            matches!(
                target,
                ["this" | "the" | "current", "window"]
                    | ["the", "current" | "focused" | "active", "window"]
            )
        }
        Tool::StepWorkspace { direction } => {
            let next = right || has(&["next", "forward"]);
            let previous = left || has(&["previous", "back"]);
            workspace && !moving && next != previous && next == (*direction == Direction::Next)
        }
        Tool::SwitchWorkspace { number: n } | Tool::MoveFocused { number: n } => {
            workspace
                && moving == matches!(tool, Tool::MoveFocused { .. })
                && (!moving || window)
                && words.iter().filter_map(|word| number(word)).eq([*n])
        }
        Tool::SetLayout { mode } => {
            let tiled = has(&["tiled", "tile", "tiling"]);
            let floating = has(&["float", "floating"]);
            let mixed = has(&["mixed"]);
            !leaving
                && match mode {
                    Layout::Tiled => tiled && !floating && !mixed,
                    Layout::Floating => floating && !tiled && !mixed,
                    Layout::Mixed => mixed && !tiled && !floating,
                }
        }
        Tool::FocusedWindow { action } => match action {
            WindowAction::Fullscreen | WindowAction::ExitFullscreen => {
                (has(&["fullscreen"]) || words.windows(2).any(|w| w == ["full", "screen"]))
                    && leaving == (*action == WindowAction::ExitFullscreen)
            }
            WindowAction::Maximize | WindowAction::Unmaximize => {
                let max = has(&["maximize", "maximise", "biggest", "largest"]);
                let restore = has(&["unmaximize", "unmaximise", "restore"]);
                window && !leaving && max != restore && max == (*action == WindowAction::Maximize)
            }
            WindowAction::LeftHalf | WindowAction::RightHalf => {
                window
                    && left != right
                    && left == (*action == WindowAction::LeftHalf)
                    && !has(&["monitor", "display"])
                    && !words
                        .windows(2)
                        .any(|w| matches!(w, ["left" | "right", "screen"]))
                    && !workspace
            }
            WindowAction::Close | WindowAction::Minimize => false,
        },
        Tool::DarkMode { enabled } => {
            let dark = has(&["dark", "darker"]);
            let light = has(&["light", "lighter"]);
            !has(&["night"])
                && dark != light
                && (dark != leaving) == *enabled
                && plain(
                    words,
                    &[
                        "dark",
                        "darker",
                        "light",
                        "lighter",
                        "mode",
                        "theme",
                        "style",
                        "look",
                        "colors",
                        "colours",
                        "color",
                        "colour",
                        "desktop",
                        "workspace",
                        "screen",
                        "apps",
                        "windows",
                        "toggle",
                        "enable",
                        "disable",
                        "activate",
                        "leave",
                        "exit",
                        "stop",
                        "out",
                        "like",
                        "the",
                        "put",
                        "interface",
                        "appearance",
                    ],
                )
        }
        Tool::Volume { action } => {
            let up = has(&["up", "raise", "increase", "louder", "higher"]);
            let down = has(&["down", "lower", "decrease", "quieter", "softer"]);
            let mute = has(&["mute", "silence"]);
            let unmute = has(&["unmute"]);
            !has(&["microphone", "mic"])
                && match action {
                    Volume::Up | Volume::Down => {
                        !mute
                            && !unmute
                            && up != down
                            && up == (*action == Volume::Up)
                            && has(&["volume", "sound", "audio", "louder", "quieter", "softer"])
                    }
                    Volume::Mute => mute && !unmute && !leaving,
                    Volume::Unmute => unmute && !mute || mute && leaving,
                }
                && (up
                    || down
                    || plain(
                        words,
                        &[
                            "mute", "unmute", "silence", "sound", "sounds", "audio", "volume",
                            "music", "speakers", "speaker", "output", "disable", "stop", "leave",
                        ],
                    ))
        }
        Tool::Screenshot {} => {
            !leaving
                && !has(&["hide"])
                && (has(&["screenshot"]) || has(&["screen"]) && has(&["capture", "shot"]))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_clear_pointing_request_can_start_early() {
        for text in [
            "show me this window and tell me which workspace it's on",
            "Could you point out this window?",
            "Please highlight this window.",
        ] {
            assert!(pointing(text), "{text}");
        }
        for text in [
            "don't show me this window",
            "show me this window on workspace two",
            "show me this window and actually no",
            "highlight this window, no, three",
            "show me this",
            "move this window",
            "how do I highlight this window?",
        ] {
            assert!(!pointing(text), "{text}");
        }
    }

    #[test]
    fn stable_prefix_needs_the_complete_object_and_survives_punctuation() {
        let now = "Show me this window. And tell me which workspace it's on.";
        assert!(stable_pointing("Show me this.", now));
        assert!(stable_pointing("Show me this window.", now));
        assert!(!stable_pointing("Show me.", now));
        assert!(!stable_pointing("Show me this picture.", now));
        assert!(!stable_pointing(
            now,
            "Show me this window. No, never mind."
        ));
        assert!(!stable_pointing("Show me this.", "Show me this win"));
    }

    #[test]
    fn natural_commands_and_number_corrections() {
        for text in [
            "Uh, go to work space three, please.",
            "Take me to workspace number 3.",
            "Switch to workspace two, no, three.",
            "Go to workspace, too, no three.",
            "Take me to workspace, too. No three.",
            "Could you please switch to workspace four, no wait, workspace three?",
        ] {
            assert_eq!(
                command(text),
                Some(Tool::SwitchWorkspace { number: 3 }),
                "{text}"
            );
        }
        for text in [
            "Put this window on workspace two.",
            "Send my focused window to workspace four, actually two.",
            "Move the active window to workspace 2",
        ] {
            assert_eq!(command(text), Some(Tool::MoveFocused { number: 2 }));
        }
        assert_eq!(
            command("Could you change the layout to floating?"),
            Some(Tool::SetLayout {
                mode: Layout::Floating
            })
        );
    }

    #[test]
    fn desktop_questions_and_window_placement_are_distinct() {
        for (request, equivalent) in [
            ("Which desktop is active?", "workspace info"),
            ("Go back one workspace", "previous workspace"),
            (
                "Send the current window over to desktop four",
                "move this window to workspace four",
            ),
            ("Use the right half for this window", "tile right"),
            ("I want to see my Terminal window again", "focus terminal"),
        ] {
            assert_eq!(command(request).unwrap(), command(equivalent).unwrap());
        }
    }

    #[test]
    fn desktop_commands_are_not_app_names() {
        for (request, equivalent) in [
            ("Switch to desktop two", "go to workspace 2"),
            ("Open workspace three", "go to workspace 3"),
            ("Go back to workspace 1.", "go to workspace 1"),
            ("Which desktop is this?", "workspace info"),
            (
                "Move this window to desktop one",
                "move my window to workspace one",
            ),
            ("Next desktop", "next workspace"),
            ("Switch to full screen", "fullscreen"),
            ("Switch to tiling", "tile this workspace"),
            ("Open up Firefox", "open firefox"),
            ("Switch to light mode", "turn off dark mode"),
            ("Unmute the sound", "unmute"),
            ("Exit full screen", "leave fullscreen"),
            ("Unmaximise this window", "restore"),
        ] {
            assert_eq!(command(request).unwrap(), command(equivalent).unwrap());
        }
        for word in [
            "workspace",
            "desktop",
            "layout",
            "screen",
            "monitor",
            "tiling",
            "floating",
            "mode",
        ] {
            assert_eq!(command(&format!("open another {word}")), None);
            assert_eq!(command(&format!("switch to another {word}")), None);
        }
    }

    #[test]
    fn a_background_search_is_left_to_voice() {
        assert!(command("Search for a campsite").is_some());
        for text in [
            "Search for a campsite in the background",
            "Search for a campsite in Devon in background.",
        ] {
            assert!(command(text).is_none(), "{text}");
        }
    }
    #[test]
    fn exact_commands_only() {
        assert_eq!(
            command("Please move this window to workspace three."),
            Some(Tool::MoveFocused { number: 3 })
        );
        assert_eq!(
            command("Switch to workspace 12!"),
            Some(Tool::SwitchWorkspace { number: 12 })
        );
        assert_eq!(
            command("Which workspace am I on?"),
            Some(Tool::WorkspaceInfo {})
        );
        assert_eq!(
            command("Tile this workspace."),
            Some(Tool::SetLayout {
                mode: Layout::Tiled
            })
        );
        for text in [
            "open Firefox and close this window",
            "open /bin/sh",
            "open Firefox --private-window https://example.com",
            "close all windows",
            "close the other window",
            "turn down the microphone",
            "switch to workspace 0",
            "go to workspace too",
            "go to workspace two, no too",
            "go to workspace too, no wait",
            "go to workspace +3",
            "switch to workspace 1 or 2",
            "don't tile this workspace",
            "switch to workspace three, no wait",
            "switch to workspace 1, no, 2 or 3",
            "Switch to workspace 2, no, leave it",
            "move this window over there",
            "tile this workspace, actually leave it as it is",
            "I like the tiled look, don't change anything",
            "move my window to workspace 99999999999",
            "switch to workspace 3 and close everything",
        ] {
            assert!(command(text).is_none());
        }
    }

    #[test]
    fn workspace_settings_and_this_app_need_no_model() {
        for text in [
            "Open workspace settings.",
            "Open the Workspace settings",
            "Open settings",
            "Show me the workspace settings, please",
            "Workspace settings",
            "Go to the workspace settings",
            "Open the settings of Workspace",
            "Öffne die Workspace-Einstellungen",
            "Öffne die Einstellungen",
            "Zeig mir die Workspace Einstellungen",
        ] {
            let opens = matches!(command(text), Some(Tool::OpenApp { name }) if name == "settings" || name == "einstellungen");
            assert!(opens, "{text}: {:?}", command(text));
        }
        for text in [
            "Close this app.",
            "Close this, add.",
            "Close this up",
            "Schließe dieses Fenster",
        ] {
            let close = Tool::FocusedWindow {
                action: WindowAction::Close,
            };
            assert_eq!(command(text), Some(close), "{text}");
        }
        // These talk about something else.
        for text in [
            "Close this up the hill",
            "Close this issue",
            "Add this",
            "What are the workspace settings for?",
        ] {
            assert_eq!(command(text), None, "{text}");
        }
    }

    #[test]
    fn the_second_choice_of_the_speech_model_can_complete_a_command() {
        let fix = |text: &str, hints: &[(&str, &str)]| one_sound_away(text, hints.iter().copied());
        assert_eq!(
            fix("Clothes this window.", &[("Clothes", "close")]).as_deref(),
            Some("close this window.")
        );
        assert_eq!(
            fix("Oven Discord.", &[("Oven", "Open"), ("Discord", "Discard")]).as_deref(),
            Some("open Discord.")
        );
        assert_eq!(
            fix("Opened Discord.", &[]).as_deref(),
            Some("open Discord.")
        );
        for (text, hints) in [
            ("I opened Discord.", &[][..]),
            ("Clothes for my trip", &[]),
            // A command as it is.
            ("Open Discord", &[("Discord", "Discard")]),
            // Ends the session, locks it or sends words away.
            ("Shirt down", &[("Shirt", "Shut")]),
            ("Rock the screen", &[("Rock", "Lock")]),
            ("Church for my password", &[("Church", "Search")]),
            // Not a whole command with the other word.
            ("Clothes this window and the door", &[("Clothes", "close")]),
            ("Send this add", &[("add", "app")]),
            ("Delete this add", &[("add", "app")]),
            // A question or a refusal stays one.
            ("Don't clothes this window", &[("clothes", "close")]),
            ("Why clothes this window", &[("clothes", "close")]),
            // Two ways to read it.
            ("Turn the volume hop", &[("hop", "up"), ("hop", "down")]),
        ] {
            assert_eq!(fix(text, hints), None, "{text}");
        }
    }
}
