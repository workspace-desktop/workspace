//! Which words only a look at the screen can answer, and which replies of the
//! model that answers mean that it can't do the request itself. Core and Voice
//! use the same rules, so a request never falls between them.
use crate::commands::{desktop, ACTION};

/// Words before a request that say nothing about it.
const OPENERS: [&str; 12] = [
    "uh",
    "um",
    "hey",
    "hi",
    "ok",
    "okay",
    "so",
    "well",
    "please",
    "and",
    "workspace",
    "now",
];

fn words(text: &str) -> Vec<String> {
    let lower = text.to_lowercase().replace('\u{2019}', "'");
    let mut words: Vec<String> = lower
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    while words.first().is_some_and(|w| OPENERS.contains(&w.as_str())) {
        words.remove(0);
    }
    words
}

/// "Can you see T3 Code?", "Did you see that?", "What is on my screen?". The
/// words ask what is on the screen, and only a look at it answers them.
pub fn sees(text: &str) -> bool {
    let words = words(text);
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let screen = |rest: &[&str]| {
        rest.iter().any(|w| {
            matches!(
                *w,
                "screen" | "screens" | "display" | "monitor" | "window" | "bildschirm"
            )
        })
    };
    match &words[..] {
        ["can" | "could" | "do" | "did" | "will" | "would", "you", "see" | "notice", ..]
        | ["what", "do" | "can" | "did", "you", "see" | "notice", ..]
        | ["take" | "have", "a", "look", ..] => true,
        // A recognizer hears "he" for "you" now and then. Then only a screen
        // in the sentence makes it a question for Voice.
        ["can" | "could" | "do" | "did" | "does", "he" | "she" | "it", "see" | "look", rest @ ..]
        | ["what's" | "whats", "on", rest @ ..]
        | ["what", "is", "on", rest @ ..] => screen(rest),
        ["can" | "could" | "will" | "would", "you", "look", "at", rest @ ..]
        | ["look", "at", rest @ ..] => {
            screen(rest) || matches!(rest, ["this" | "that" | "it"] | ["my" | "the", _])
        }
        ["siehst" | "kannst", "du", ..] => words.contains(&"sehen") || words[0] == "siehst",
        _ => false,
    }
}

/// The reply only names the word for a hand-over, maybe with a reason after
/// it. "ACTION is the sign to start." answers a question instead.
fn action_first(reply: &str) -> bool {
    let reply = reply.trim_start_matches(|c: char| !c.is_alphabetic());
    let Some(rest) = reply.strip_prefix(ACTION) else {
        return reply.trim_end_matches('.').trim() == "Aktion";
    };
    let mut rest = rest.chars().skip_while(|c| *c == ' ' || *c == '\t');
    // A line break, Voice's mark for a new paragraph, or a dash or colon.
    rest.next().is_none_or(|c| {
        matches!(
            c,
            '\n' | '\r' | '\u{2028}' | '\u{2029}' | '\u{2013}' | '\u{2014}'
        ) || (c.is_ascii_punctuation() && c != '\'')
    })
}

/// The reply says that the model can't reach this computer.
fn denies_reach(reply: &str, request: &str) -> bool {
    let lower = reply
        .chars()
        .take(400)
        .collect::<String>()
        .to_lowercase()
        .replace('\u{2019}', "'");
    let has = |list: &[&str]| list.iter().any(|s| lower.contains(s));
    // "I cannot open", "I can't directly" and so on.
    let cannot = [
        "i cannot ",
        "i can't ",
        "i am unable to ",
        "i'm unable to ",
        "i am not able to ",
        "i'm not able to ",
        "i don't have the ability to ",
        "i do not have the ability to ",
    ]
    .iter()
    .flat_map(|s| lower.split(s).skip(1))
    .any(|rest| {
        let verb = rest.split(|c: char| !c.is_alphabetic()).next();
        matches!(
            verb,
            Some(
                "access"
                    | "directly"
                    | "open"
                    | "control"
                    | "see"
                    | "interact"
                    | "perform"
                    | "print"
                    | "copy"
                    | "execute"
                    | "launch"
                    | "run"
                    | "close"
                    | "delete"
                    | "send"
                    | "move"
                    | "change"
                    | "adjust"
                    | "play"
                    | "take"
                    | "check"
                    | "view"
            )
        )
    });
    let denies = cannot
        || has(&[
            "i don't have access",
            "i do not have access",
            "i don't have direct access",
            "i don't have visibility",
            "i don't have a tool",
            "keinen zugriff auf",
            "ich kann nicht auf",
            "ich kann keine",
        ]);
    denies
        && (desktop(request)
            || has(&[
                "computer",
                "device",
                "desktop",
                "your system",
                "your screen",
                " app",
                "program",
                "window",
                "your files",
                "settings",
                "your pc",
                "your email",
                "your mail",
                "your calendar",
                "website",
                "gerät",
                "bildschirm",
                "rechner",
                "programm",
                "fenster",
            ]))
}

/// Whether a reply asks for an action, or says that it can't reach this
/// computer. Voice has the actions, so such a sentence is never shown.
pub fn no_answer(reply: &str, request: &str) -> bool {
    // Models also explain the word instead of only sending it.
    reply
        .split(|c: char| !c.is_alphabetic())
        .any(|w| w == ACTION)
        || action_first(reply)
        || denies_reach(reply, request)
}

/// Whether the model that answers passed the request on. Then the model for
/// the screen gets it, instead of a sentence that Voice can't do it.
pub fn passes_on(reply: &str, request: &str) -> bool {
    action_first(reply) || denies_reach(reply, request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_about_the_screen() {
        for (text, want) in [
            ("Can you see t3 code", true),
            ("Can you see T3 Code?", true),
            ("Workspace, can you see my screen?", true),
            ("Did you see that?", true),
            ("Did he see my screen?", true),
            ("Do you see the price?", true),
            ("What do you see?", true),
            ("What is on my screen?", true),
            ("What's on the left monitor?", true),
            ("Look at my screen.", true),
            ("Could you look at this?", true),
            ("Take a look at the error.", true),
            ("Siehst du das?", true),
            ("Kannst du meinen Bildschirm sehen?", true),
            ("Did he see the game last night?", false),
            ("What is on the menu tonight?", false),
            ("Can you look up the weather?", false),
            ("Open T3 Code", false),
            ("See you later", false),
            ("Look at the time, I have to go.", false),
            ("Read me a story.", false),
        ] {
            assert_eq!(sees(text), want, "{text}");
        }
    }

    #[test]
    fn a_reply_that_only_hands_over() {
        let request = "can you make a new thread in T3 code?";
        for reply in [
            "ACTION",
            "ACTION.",
            "**ACTION**",
            "ACTION\n\nThis needs T3 Code, an app on your computer.",
            "ACTION\u{2029}This needs T3 Code, an app on your computer.",
            "ACTION: this needs T3 Code.",
            "ACTION - T3 Code is an app.",
            "Aktion.",
            "I can't access T3 Code on your computer.",
            "I don't have access to your desktop apps.",
        ] {
            assert!(passes_on(reply, request), "{reply}");
            assert!(no_answer(reply, request), "{reply}");
        }
        for reply in [
            "ACTION is the sign to start.",
            "Paris is the capital of France.",
            "Click New thread at the top of the sidebar.",
            "I can't tell without more detail.",
            "Actions speak louder than words.",
        ] {
            assert!(!passes_on(reply, request), "{reply}");
        }
        // Core still drops an answer with the word in it.
        assert!(no_answer(
            "ACTION is the sign to start.",
            "Why does a director shout?"
        ));
    }
}
