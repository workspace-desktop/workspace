//! Decide on this computer whether speech in the room is meant for Workspace.
//! The voice process runs these checks before any words leave it. Core and the
//! answering model never see a sentence that fails them.
use crate::{commands, refusal, Tool};

/// What a spoken sentence may do, from its first word onwards.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expect {
    /// Only speech that starts with "Workspace".
    Named,
    /// Voice just answered. A few short replies also work without the name. With
    /// `talk` so does every clear sentence, but only the caller asks [`clear`]:
    /// [`hear`] does not look at `talk`.
    Follow {
        choices: u8,
        context: bool,
        talk: bool,
    },
    /// The user just turned to Workspace: a key, a click or the name alone.
    Open,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The request, without the name.
    Request(String),
    /// Only the name. The request follows after a pause.
    Name,
    /// It sounds like a follow-up question, but nobody said the name.
    NeedsName,
    Ignore,
}

/// What the first words already tell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Early {
    Yes(String),
    No,
    Unclear,
}

const LEAD: [&str; 18] = [
    "hey", "hi", "hello", "ok", "okay", "so", "well", "alright", "now", "and", "uh", "um", "hm",
    "hmm", "oh", "yeah", "please", "right",
];
/// "Workspace is slow today" talks about Workspace, not to it.
const VERBS: [&str; 14] = [
    "is", "are", "was", "were", "will", "would", "does", "did", "do", "can", "could", "should",
    "has", "have",
];
const ABOUT: [&str; 30] = [
    "and", "or", "but", "that", "which", "who", "looks", "looked", "feels", "crashed", "crashes",
    "keeps", "itself", "needs", "isn't", "wasn't", "doesn't", "didn't", "won't", "can't", "just",
    "still", "also", "because", "on", "for", "with", "from", "of", "as",
];

fn bare(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
        .replace('\u{2019}', "'")
}

fn sounds_like_work(word: &str) -> bool {
    word.len() <= 6
        && word
            .trim_end_matches('s')
            .trim_end_matches('\'')
            .ends_with("ork")
}

/// The words after a leading "Workspace", and whether a pause follows the name.
fn after_name(text: &str) -> Option<(&str, bool)> {
    let mut rest = text.trim_start();
    for _ in 0..4 {
        let (word, tail) = rest
            .split_once(char::is_whitespace)
            .map_or((rest, ""), |(w, t)| (w, t.trim_start()));
        let pause = word.ends_with([',', '.', '!', '?', ':', ';', '-', '\u{2014}']);
        match bare(word).as_str() {
            "workspace" | "workspaces" | "work-space" => return Some((tail, pause)),
            // The small speech model writes "works piece" or "pork space" for
            // some voices.
            word if !pause && sounds_like_work(word) => {
                let (next, tail) = tail
                    .split_once(char::is_whitespace)
                    .map_or((tail, ""), |(w, t)| (w, t.trim_start()));
                let next_word = bare(next);
                let name = matches!(next_word.as_str(), "space" | "spaces")
                    || word.ends_with('s')
                        && matches!(next_word.as_str(), "piece" | "peace" | "pace");
                return name.then(|| (tail, next.ends_with([',', '.', '!', '?', ':', ';'])));
            }
            // "Hey" right before the name.
            "pay" | "hay" | "he" if !pause && after_name(tail).is_some() => rest = tail,
            word if LEAD.contains(&word) => rest = tail,
            _ => return None,
        }
    }
    None
}

/// The request after the name, or None if the sentence is about something else.
fn addressed(text: &str) -> Option<String> {
    let (rest, pause) = after_name(text)?;
    let mut words = rest.split_whitespace().map(bare);
    let first = words.next().unwrap_or_default();
    if pause || first.is_empty() {
        return Some(rest.into());
    }
    // "Workspace two" is a request by itself.
    if first.parse::<u32>().is_ok() || commands::command(&format!("workspace {rest}")).is_some() {
        return Some(format!("Workspace {rest}"));
    }
    // "Workspace, and how old is it?" is often written without the comma.
    let goes_on = matches!(first.as_str(), "and" | "but" | "or");
    if goes_on
        && matches!(
            words.clone().next().unwrap_or_default().as_str(),
            "how" | "what" | "who" | "where" | "when" | "why" | "which" | "whose" | "for"
        )
    {
        return Some(rest.into());
    }
    if ABOUT.contains(&first.as_str()) {
        return None;
    }
    if VERBS.contains(&first.as_str()) {
        let subject = words.next().unwrap_or_default();
        let asks = matches!(subject.as_str(), "you" | "i" | "we" | "it" | "there")
            || text.trim_end().ends_with('?');
        return asks.then(|| rest.into());
    }
    Some(rest.into())
}

/// Whether the sentence begins with the name and goes on to ask for something.
pub fn named(text: &str) -> bool {
    addressed(text).is_some()
}

fn plain(text: &str) -> String {
    let words: Vec<_> = text
        .split_whitespace()
        .map(bare)
        .filter(|w| !w.is_empty())
        .collect();
    let start = words
        .iter()
        .take_while(|w| LEAD.contains(&w.as_str()))
        .count();
    let end = words[start..]
        .iter()
        .rev()
        .take_while(|w| matches!(w.as_str(), "please" | "thanks" | "now" | "bitte" | "danke"))
        .count();
    words[start..words.len() - end].join(" ")
}

/// Sounds, and words that people say to themselves. Where every sentence counts,
/// these still do not.
pub fn filler(text: &str) -> bool {
    let words = || text.split_whitespace().map(bare).filter(|w| !w.is_empty());
    // "Uhhh" and "mmmm" are as long as somebody likes.
    let sound = |w: &str| {
        let mut short: Vec<_> = w.chars().collect();
        short.dedup();
        matches!(
            short.into_iter().collect::<String>().as_str(),
            "uh" | "um"
                | "uhm"
                | "hm"
                | "m"
                | "mh"
                | "mhm"
                | "ah"
                | "oh"
                | "eh"
                | "em"
                | "ehm"
                | "er"
                | "huh"
                | "ha"
                | "haha"
                | "\u{e4}"
                | "\u{e4}h"
                | "\u{e4}hm"
                | "\u{f6}h"
                | "h\u{e4}"
        )
    };
    words().count() <= 3
        && words().all(|w| {
            LEAD.contains(&w.as_str())
                || sound(&w)
                || matches!(
                    w.as_str(),
                    "a" | "wow"
                        | "yes"
                        | "yep"
                        | "no"
                        | "nope"
                        | "nah"
                        | "fine"
                        | "good"
                        | "great"
                        | "nice"
                        | "cool"
                        | "sure"
                        | "true"
                        | "thanks"
                        | "thank"
                        | "you"
                        | "bye"
                        | "ja"
                        | "nein"
                        | "nee"
                        | "doch"
                        | "gut"
                        | "genau"
                        | "na"
                        | "naja"
                        | "also"
                        | "so"
                        | "danke"
                        | "stimmt"
                        | "klar"
                        | "aha"
                )
        })
}

/// Enough words to be a request. A shorter reply can still count at its end.
pub fn clear(text: &str) -> bool {
    text.split_whitespace().count() > 2 && !filler(text)
}

/// What Core answers when the user has to be the one who speaks.
pub const NAME_FIRST: &str = "Start with \"Workspace\" to go on.";

/// The words that end a conversation.
pub fn ends(text: &str) -> bool {
    let text = addressed(text).unwrap_or_else(|| text.into());
    let line = plain(&text);
    let line = line
        .strip_suffix(" thank you")
        // "now" is already gone here.
        .or_else(|| line.strip_suffix(" for"))
        .or_else(|| line.strip_suffix(" for today"))
        .unwrap_or(&line);
    matches!(
        line,
        "stop listening"
            | "stop listening to me"
            | "don't listen"
            | "that's all"
            | "that is all"
            | "that was all"
            | "that'll be all"
            | "that's it"
            | "we're done"
            | "i'm done"
            | "end the conversation"
            | "end conversation"
            | "turn off the microphone"
            | "microphone off"
            | "goodbye"
            | "bye"
            | "hör auf zuzuhören"
            | "nicht mehr zuhören"
            | "das war's"
            | "das wars"
            | "das ist alles"
            | "das war alles"
            | "mikrofon aus"
            | "tschüss"
    )
}

/// These end a conversation even from across the room. The others are too
/// common in ordinary talk.
fn ends_anywhere(text: &str) -> bool {
    matches!(
        plain(text).as_str(),
        "stop listening" | "stop listening to me" | "hör auf zuzuhören" | "microphone off"
    )
}

/// Words that cancel the request in progress.
pub fn cancels(text: &str) -> bool {
    let line = plain(text);
    matches!(
        line.strip_prefix("no ").unwrap_or(&line),
        "stop"
            | "stop doing that"
            | "stop doing this"
            | "stop right there"
            | "hör auf"
            | "hör auf damit"
            | "stop it"
            | "stop that"
            | "cancel"
            | "cancel that"
            | "cancel it"
            | "never mind"
            | "nevermind"
            | "forget it"
            | "stopp"
            | "abbrechen"
            | "vergiss es"
    )
}

/// Words that pause a running task, without a model in between.
pub fn pauses(text: &str) -> bool {
    let line = plain(text);
    // The "now" of "right now" is gone already.
    let line = line.strip_suffix(" right").unwrap_or(&line);
    let words: Vec<_> = line.split(' ').collect();
    // "Can you pause that for me?" is not for the music player either.
    matches!(
        commands::request(&words).join(" ").as_str(),
        "pause"
            | "pause this"
            | "pause that"
            | "pause it"
            | "pause for a sec"
            | "pause for a second"
            | "pause for a moment"
            | "pause for a minute"
            | "wait"
            | "wait a sec"
            | "wait a second"
            | "wait a moment"
            | "hold on"
            | "hold on a second"
            | "pause mal"
            | "warte"
            | "warte mal"
            | "warte kurz"
            | "moment mal"
    )
}

/// Words that let a paused task go on, or leave a running one alone.
pub fn goes_on(text: &str) -> bool {
    matches!(
        plain(text).as_str(),
        "go on"
            // As the small speech model writes "Workspace, go on."
            | "gone"
            | "continue"
            | "resume"
            | "carry on"
            | "keep going"
            | "ignore me"
            | "ignore me keep going"
            | "ignore that"
            | "ignore that keep going"
            | "weiter"
            | "mach weiter"
    )
}

/// Words that turn the microphone off and keep the conversation.
pub fn mutes(text: &str) -> bool {
    matches!(
        plain(text).as_str(),
        "mute yourself"
            | "mute me"
            | "mute the microphone"
            | "mute my microphone"
            | "mute the mic"
            | "mute my mic"
            | "mikrofon stumm"
            | "mikrofon stummschalten"
    )
}

/// The last request once more.
pub fn repeats(text: &str) -> bool {
    matches!(
        plain(text).as_str(),
        "again"
            | "do it again"
            | "do that again"
            | "once more"
            | "one more time"
            | "nochmal"
            | "noch mal"
            | "noch einmal"
            | "mach das nochmal"
    )
}

/// Whether words stop a running task. The voice process knows.
pub type Stops = fn(&str) -> bool;

/// While Workspace works, stopping it must not need the name. Only the words
/// that stop pass, because the rest of the sentence can be for somebody else.
pub fn interrupts(text: &str, stops: Stops) -> Option<&str> {
    let clause = interrupting(text, stops);
    // "Actually, stop that." and "No, don't do that."
    clause.or_else(|| stops(text).then(|| text.trim()))
}

fn interrupting(text: &str, stops: Stops) -> Option<&str> {
    let end = text.find([',', '.', '!', ';']).unwrap_or(text.len());
    let clause = text[..end].trim();
    // "No, stop doing that."
    if matches!(plain(clause).as_str(), "no" | "") && end < text.len() {
        let rest = text[end..].trim_start_matches([',', '.', '!', ';', ' ']);
        return interrupting(rest, stops);
    }
    // "Wait, where are my keys?" is for somebody else.
    let alone = text[end..]
        .trim_end_matches(|c: char| !c.is_alphanumeric())
        .is_empty();
    let pause = pauses(clause) && (alone || plain(clause).starts_with("pause"));
    (cancels(clause) || pause || stops(clause)).then_some(clause)
}

/// A closed list. Room talk that passes by chance can only pick from a visible
/// list, or do something small that is easy to undo.
fn follows(text: &str, choices: u8, context: bool) -> bool {
    if text.split_whitespace().count() > 8 {
        return false;
    }
    if cancels(text) || ends(text) {
        return true;
    }
    if choices > 0 && commands::choice(text, choices.into()).is_some() {
        return true;
    }
    if let Some(tool) = commands::command(text) {
        return small(&tool);
    }
    context
        && matches!(
            plain(text).as_str(),
            "the other one"
                | "another one"
                | "show me another one"
                | "the next one"
                | "the previous one"
                | "the first one"
                | "the second one"
                | "the third one"
                | "the last one"
                | "the cheaper one"
                | "a cheaper one"
                | "the cheapest one"
                | "which one is the cheapest"
                | "which is the cheapest"
                | "do you have a cheaper one"
                | "show me"
                | "show me that"
                | "show it to me"
                | "put it away"
                | "put that away"
                | "bring it back"
                | "go on"
                | "continue"
                | "keep going"
                | "go back"
                | "try again"
                | "tell me more"
                | "shorter"
                | "shorter please"
                | "make it shorter"
                | "die andere"
                | "das andere"
                | "die nächste"
                | "das nächste"
                | "die billigere"
                | "zeig mir"
                | "zeig es mir"
                | "weiter"
                | "mach weiter"
        )
}

/// Nothing that ends a program or the session, and nothing that sends the
/// words anywhere.
fn small(tool: &Tool) -> bool {
    use crate::WindowAction;
    !matches!(
        tool,
        Tool::EndSession { .. }
            | Tool::LockScreen {}
            | Tool::WebSearch { .. }
            | Tool::OpenWebsite { .. }
            | Tool::FocusedWindow {
                action: WindowAction::Close
            }
    )
}

/// The final decision about one sentence. `busy` is there while Workspace works
/// on something the user may want to stop.
pub fn hear(text: &str, expect: Expect, busy: Option<Stops>) -> Verdict {
    let ask = |request: String| {
        if plain(&request).is_empty() {
            Verdict::Name
        } else {
            Verdict::Request(request)
        }
    };
    if let Some(request) = addressed(text) {
        return ask(request);
    }
    if ends_anywhere(text) {
        return Verdict::Request(text.into());
    }
    let stop = busy.and_then(|stops| interrupts(text, stops));
    if let Some(words) = stop.filter(|_| expect != Expect::Open) {
        return Verdict::Request(words.into());
    }
    match expect {
        Expect::Named => Verdict::Ignore,
        Expect::Open if plain(text).is_empty() => Verdict::Ignore,
        Expect::Open => Verdict::Request(text.into()),
        Expect::Follow {
            choices, context, ..
        } if follows(text, choices, context) => Verdict::Request(text.into()),
        Expect::Follow { .. }
            if after_name(text).is_none()
                && text.split_whitespace().count() > 2
                && (commands::question(text) || commands::command(text).is_some()) =>
        {
            Verdict::NeedsName
        }
        Expect::Follow { .. } => Verdict::Ignore,
    }
}

/// Judge unfinished speech, to show the words early or to stop listening to a
/// sentence. The final words still have to pass `hear`.
pub fn early(text: &str, busy: bool) -> Early {
    if let Some((rest, _)) = after_name(text) {
        return match addressed(text) {
            Some(request) if !rest.is_empty() => Early::Yes(request),
            Some(_) => Early::Unclear,
            None => Early::No,
        };
    }
    let mut words = text
        .split_whitespace()
        .map(bare)
        .skip_while(|w| LEAD.contains(&w.as_str()));
    match words.next().as_deref() {
        Some(
            "no" | "nope" | "nah" | "actually" | "cancel" | "halt" | "abort" | "never"
            | "nevermind" | "forget" | "don't" | "do" | "leave" | "enough" | "pause" | "wait"
            | "hold" | "warte" | "nein" | "nee" | "ne" | "stopp" | "lass" | "vergiss" | "brich",
        ) if busy => Early::Unclear,
        Some(word) if busy && refusal::stop_word(word) => Early::Unclear,
        None | Some("work" | "works" | "stop" | "hör" | "microphone") => Early::Unclear,
        // A single word may still change into the name.
        Some(word) if words.next().is_none() && word.starts_with("wo") => Early::Unclear,
        _ => Early::No,
    }
}

/// The last word asks for more, so the speaker is only thinking.
pub fn unfinished(text: &str) -> bool {
    if text.trim_end().ends_with(',') {
        return true;
    }
    let last = text.split_whitespace().next_back().map(bare);
    matches!(
        last.as_deref(),
        Some(
            "for"
                | "to"
                | "the"
                | "a"
                | "an"
                | "and"
                | "or"
                | "in"
                | "with"
                | "of"
                | "on"
                | "my"
                | "at"
                | "from"
                | "about"
                | "between"
                | "uh"
                | "um"
                | "für"
                | "und"
                | "oder"
                | "mit"
                | "der"
                | "die"
                | "das"
                | "den"
                | "von"
                | "nach"
                | "ein"
                | "eine"
                | "einen"
        )
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANSWER: Expect = Expect::Follow {
        choices: 0,
        context: false,
        talk: false,
    };

    fn stops(words: &str) -> bool {
        use crate::refusal::{refusal, Refusal};
        matches!(refusal(words), Some(Refusal::All | Refusal::Latest))
    }

    fn request(text: &str, expect: Expect) -> Option<String> {
        match hear(text, expect, None) {
            Verdict::Request(text) => Some(text),
            _ => None,
        }
    }

    #[test]
    fn the_name_at_the_start_lets_a_request_through() {
        for (heard, want) in [
            ("Workspace, open Files.", "open Files."),
            ("Workspace open files", "open files"),
            ("Hey Workspace, what is a worktree?", "what is a worktree?"),
            ("Okay, work space. Turn on dark mode.", "Turn on dark mode."),
            ("Work space, mute.", "mute."),
            ("workspaces, next song", "next song"),
            ("Workspace two.", "Workspace two."),
            ("Workspace and how old is it?", "and how old is it?"),
            ("Workspace and for a duck egg", "and for a duck egg"),
            // As the small speech model writes it for some voices.
            ("Works piece, next song.", "next song."),
            ("Lork's piece, next song.", "next song."),
            (
                "Pork space how long do I boil an egg?",
                "how long do I boil an egg?",
            ),
            ("Pay workspace. Open the notes.", "Open the notes."),
            ("He works peace, how high is it?", "how high is it?"),
            ("Workspace can you open Files?", "can you open Files?"),
            ("Workspace, is it going to rain?", "is it going to rain?"),
            ("Workspace is it late?", "is it late?"),
            ("Workspace, restart the computer.", "restart the computer."),
        ] {
            assert_eq!(
                request(heard, Expect::Named).as_deref(),
                Some(want),
                "{heard}"
            );
        }
        for name in [
            "Workspace.",
            "Hey, Workspace!",
            "Work space",
            "Workspace, please.",
        ] {
            assert_eq!(hear(name, Expect::Named, None), Verdict::Name, "{name}");
        }
    }

    /// Nothing here may ever reach Core or a model.
    const ROOM: [&str; 25] = [
        "It works, space heaters are cheap.",
        "He works in space.",
        "Pay for the workspace.",
        "Did you feed the cat this morning?",
        "Open the window, it's hot in here.",
        "I told them to open the workspace tomorrow.",
        "The workspace is on the third floor.",
        "Workspace is really slow today.",
        "Workspace and the other one crashed.",
        "Workspaces are nice to have.",
        "My workspace needs a new lamp.",
        "Work is fine, thanks.",
        "Work starts at nine.",
        "Yes.",
        "Yes, do it.",
        "Okay.",
        "Confirm.",
        "What time is it?",
        "Shut down the computer.",
        "Can you search for flights to Rome?",
        "And now the weather for tomorrow.",
        "Buy one, get one free.",
        "No, I don't think so.",
        "Delete everything.",
        "Hör mal, machst du das Fenster zu?",
    ];

    #[test]
    fn room_talk_is_ignored_when_nothing_is_on_screen() {
        for text in ROOM {
            assert_eq!(hear(text, Expect::Named, None), Verdict::Ignore, "{text}");
        }
    }

    #[test]
    fn room_talk_after_an_answer_never_becomes_a_request() {
        let list = Expect::Follow {
            choices: 3,
            context: true,
            talk: false,
        };
        for text in ROOM {
            for expect in [ANSWER, list] {
                assert_eq!(request(text, expect), None, "{text}");
            }
        }
    }

    #[test]
    fn short_replies_work_after_an_answer() {
        for text in [
            "Next song.",
            "Go to workspace 3",
            "Cancel.",
            "That's all.",
            "Mute.",
        ] {
            assert!(request(text, ANSWER).is_some(), "{text}");
            assert_eq!(request(text, Expect::Named), None, "{text}");
        }
        let list = |choices| Expect::Follow {
            choices,
            context: false,
            talk: false,
        };
        assert!(request("The second one.", list(3)).is_some());
        assert!(request("The second one.", ANSWER).is_none());
        // "Yes" only answers "Did you mean this?".
        assert!(request("Yes.", list(1)).is_some());
        assert!(request("Yes.", list(2)).is_none());
        let context = Expect::Follow {
            choices: 0,
            context: true,
            talk: false,
        };
        assert!(request("The other one.", context).is_some());
        assert!(request("The other one.", ANSWER).is_none());
        assert!(request("Yes.", context).is_none());
        for text in [
            "Shut down.",
            "Lock the screen.",
            "Close this window.",
            "Search for my keys.",
        ] {
            assert_eq!(request(text, context), None, "{text}");
            assert!(commands::command(text).is_some(), "{text}");
        }
        assert_eq!(
            hear("What is the capital of Peru?", ANSWER, None),
            Verdict::NeedsName
        );
    }

    #[test]
    fn a_key_or_a_click_lets_any_sentence_through() {
        assert!(request("What is a worktree?", Expect::Open).is_some());
        assert_eq!(request("Workspace, mute.", Expect::Open).unwrap(), "mute.");
        assert_eq!(hear("Um.", Expect::Open, None), Verdict::Ignore);
    }

    #[test]
    fn the_first_words_decide_early_whether_to_keep_listening() {
        for (text, want) in [
            ("Workspace", Early::Unclear),
            ("Hey", Early::Unclear),
            ("Work", Early::Unclear),
            ("Stop", Early::Unclear),
            ("Workspace open", Early::Yes("open".into())),
            ("Workspace is slow", Early::No),
            ("Did you feed", Early::No),
            ("The workspace", Early::No),
        ] {
            assert_eq!(early(text, false), want, "{text}");
        }
    }

    #[test]
    fn stopping_works_without_the_name_only_while_something_runs() {
        for (heard, want) in [
            ("Stop.", "Stop"),
            ("Stop doing that.", "Stop doing that"),
            ("No, stop doing that. Go back to stream.", "stop doing that"),
            ("Pause for a sec.", "Pause for a sec"),
            ("Hold on.", "Hold on"),
            // Only the live part knows these.
            ("Halt everything.", "Halt everything"),
            ("Actually, stop that.", "Actually, stop that."),
            ("No, don't do that.", "don't do that"),
            ("Lass das.", "Lass das"),
            ("Nee, lass mal.", "Nee, lass mal."),
            // The rest can be for somebody else in the room.
            ("Stop that, Emma, come here.", "Stop that"),
        ] {
            for expect in [Expect::Named, ANSWER] {
                assert_eq!(
                    hear(heard, expect, Some(stops)),
                    Verdict::Request(want.into()),
                    "{heard}"
                );
            }
            assert_eq!(hear(heard, Expect::Named, None), Verdict::Ignore, "{heard}");
            assert_ne!(early(heard, true), Early::No, "{heard}");
        }
        for heard in ROOM.into_iter().chain([
            "Ignore me, keep going.",
            "I'm just talking to my viewers.",
            "Stop by the shop later.",
            "Don't stop.",
            "He told me to stop.",
            "Wait until they see this.",
            "Wait, where did I put my keys?",
            "Hold on, I'm on the phone.",
        ]) {
            assert_eq!(
                hear(heard, Expect::Named, Some(stops)),
                Verdict::Ignore,
                "{heard}"
            );
        }
        // With the name or the key, the whole sentence counts.
        assert_eq!(
            request(
                "Workspace, stop doing that, go back to stream.",
                Expect::Named
            )
            .as_deref(),
            Some("stop doing that, go back to stream.")
        );
        assert!(pauses("Pause for a sec.") && !pauses("Pause the music."));
        for text in [
            "Pause this.",
            "Can you pause?",
            "Can you please pause that?",
            "Could you pause it for me?",
            "Pause right now.",
            "Could you wait a second, please?",
        ] {
            assert!(pauses(text), "{text}");
            assert!(!crate::meaning::meaning(text).positive(), "{text}");
        }
        assert!(!pauses("Can you pause the music?") && !pauses("Can you pause the video for me?"));
        assert!(goes_on("Ignore me, keep going.") && !goes_on("Keep going until you win."));
        // Only right after the name.
        assert_eq!(request("Workspace, gone.", Expect::Named).unwrap(), "gone.");
        assert!(goes_on("gone.") && request("Gone.", ANSWER).is_none());
        assert!(mutes("Mute yourself.") && !mutes("Mute."));
        assert!(repeats("Do that again, please.") && !repeats("Play that again."));
    }

    #[test]
    fn words_to_oneself_are_no_sentence() {
        for text in [
            "",
            "Uh.",
            "Uhhh...",
            "Mmmm",
            "Hm, okay.",
            "Okay.",
            "Yeah, sure.",
            "Thank you.",
            "Oh, nice!",
            "\u{c4}hm, ja.",
            "Genau.",
            "No, no, no.",
            "Haha",
        ] {
            assert!(filler(text), "{text}");
        }
        for text in [
            "Mute.",
            "Open Firefox.",
            "What?",
            "Okay, next song.",
            "Yes, delete everything.",
            "No, the other one.",
            "Stop.",
            "Lauter.",
            "Thank you for the music, Anna.",
        ] {
            assert!(!filler(text), "{text}");
        }
    }

    #[test]
    fn ending_words_work() {
        for text in [
            "Stop listening.",
            "Workspace, stop listening please.",
            "That's all, thank you.",
            "Okay, that's all for now.",
            "Das war's.",
        ] {
            assert!(ends(text), "{text}");
        }
        for text in [
            "Stop.",
            "Stop listening to the music",
            "That's all I know",
            "Is that all?",
        ] {
            assert!(!ends(text), "{text}");
        }
        assert!(request("Stop listening.", Expect::Named).is_some());
        assert!(request("That's all.", Expect::Named).is_none());
        assert!(cancels("Stop.") && cancels("Never mind.") && !cancels("Stop the music."));
        assert!(
            unfinished("Search for") && unfinished("Open Files,") && !unfinished("Open Files.")
        );
    }
}
