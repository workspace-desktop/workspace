//! The words that stop or refuse work, and what they are aimed at. `meaning`
//! decides what the whole sentence asks for. What it does not know is
//! `Unclear`, so no list here has to be complete.
use crate::meaning::{meaning, Meaning};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// "Stop", "cancel everything".
    All,
    /// "Stop that", "no, don't do that", "never mind, thanks".
    Latest,
    /// A stop with more around it: "cancel the hotel search".
    Named {
        /// It names something of the user's own, like "cancel my booking".
        /// That is new work if nothing runs.
        thing: bool,
    },
    /// The words do not say what to do: "no", "hold on", "I'll do it myself".
    Unclear,
}

impl Refusal {
    /// False if the words only refuse something while a task is under way.
    pub fn always(self) -> bool {
        self != Self::Named { thing: true }
    }
}

/// What the sentence wants to end, or nothing if it positively asks for
/// something. Words that nobody can place pause the work too.
pub fn refusal(text: &str) -> Option<Refusal> {
    match meaning(text) {
        Meaning::Stop(refusal) => Some(refusal),
        Meaning::Unclear => Some(Refusal::Unclear),
        _ => None,
    }
}

/// Words that add nothing to the sentence behind them.
pub fn filler(w: &str) -> bool {
    matches!(
        w,
        "please"
            | "now"
            | "right"
            | "no"
            | "wait"
            | "okay"
            | "ok"
            | "hey"
            | "oh"
            | "well"
            | "yes"
            | "so"
            | "and"
            | "just"
            | "immediately"
            | "bitte"
            | "jetzt"
            | "sofort"
            | "nein"
            | "warte"
            | "ja"
            | "ach"
            | "und"
            | "mal"
            | "doch"
            | "gut"
            | "schnell"
    )
}

/// Words that turn down what Voice did, before any new words.
pub(crate) fn answers(w: &str) -> bool {
    matches!(
        w,
        "no" | "nope"
            | "nah"
            | "actually"
            | "instead"
            | "nein"
            | "ne"
            | "nee"
            | "nö"
            | "eigentlich"
    )
}

pub(crate) fn opens(w: &str) -> bool {
    filler(w)
        || answers(w)
        || thanks(w)
        || matches!(
            w,
            "sorry"
                | "yeah"
                | "alright"
                | "hmm"
                | "hm"
                | "uh"
                | "um"
                | "uhm"
                | "er"
                | "erm"
                | "ah"
                | "äh"
                | "ähm"
                | "öh"
                | "but"
                | "aber"
                | "sondern"
                | "then"
                | "good"
                | "great"
                | "perfect"
                | "also"
                | "dann"
                | "workspace"
                | "computer"
                | "voice"
        )
}

fn thanks(w: &str) -> bool {
    matches!(w, "thanks" | "thank" | "you" | "danke")
}

/// "You should", "I want you to". They only open a sentence that stops.
fn wishes(w: &str) -> bool {
    matches!(
        w,
        "i" | "you"
            | "we"
            | "it"
            | "can"
            | "could"
            | "would"
            | "will"
            | "should"
            | "must"
            | "need"
            | "want"
            | "said"
            | "say"
            | "think"
            | "to"
            | "let"
            | "s"
            | "d"
            | "like"
            | "make"
            | "voice"
            | "du"
            | "ich"
            | "kannst"
            | "könntest"
            | "sollst"
            | "möchte"
            | "sagte"
    )
}

pub(crate) fn stop_word(w: &str) -> bool {
    matches!(
        w,
        "stop"
            | "stopp"
            | "stoppe"
            | "stoppen"
            | "halt"
            | "anhalten"
            | "aufhören"
            | "abbrechen"
            | "cancel"
            | "abort"
            | "quit"
    )
}

/// What a stop can name without naming anything: "that", "the search".
pub(crate) fn thing(w: &str) -> bool {
    opens(w)
        || stop_word(w)
        || matches!(
            w,
            "everything"
                | "all"
                | "it"
                | "them"
                | "this"
                | "that"
                | "there"
                | "here"
                | "the"
                | "task"
                | "tasks"
                | "search"
                | "work"
                | "doing"
                | "working"
                | "clicking"
                | "typing"
                | "scrolling"
                | "searching"
                | "reading"
                | "about"
                | "alone"
                | "for"
                | "again"
                | "any"
                | "anymore"
                | "more"
                | "enough"
                | "alles"
                | "es"
                | "das"
                | "dies"
                | "damit"
                | "davon"
                | "hier"
                | "die"
                | "den"
                | "zu"
                | "mehr"
                | "sein"
                | "aufgabe"
                | "aufgaben"
                | "suche"
                | "klicken"
                | "tippen"
                | "schreiben"
                | "suchen"
        )
}

/// "Stop at the first result" and "stop when you find one" say how far to go.
pub(crate) fn until(rest: &[&str]) -> bool {
    match rest {
        ["at" | "beim" | "bei" | "an", .., last] => matches!(
            *last,
            "result" | "results" | "one" | "page" | "treffer" | "seite" | "ergebnis"
        ),
        ["when" | "after" | "once" | "if" | "wenn" | "sobald", "you" | "du", rest @ ..] => {
            rest.iter().any(|w| {
                matches!(
                    *w,
                    "find" | "found" | "have" | "got" | "see" | "findest" | "hast" | "gefunden"
                )
            })
        }
        _ => false,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Start {
    Stop,
    /// Turns something down. More words can make it a correction.
    Refuse,
    /// "That's fine" only refuses after a "no".
    Settle,
    /// "Hold on" pauses.
    Hold,
}

/// The stop or refusal at the start of these words, and what is behind it.
pub(crate) fn start<'a>(words: &'a [&'a str]) -> Option<(Start, &'a [&'a str])> {
    use Start::*;
    Some(match words {
        ["don", "t", rest @ ..] | ["do", "not", rest @ ..] | ["dont" | "not", rest @ ..] => {
            (Refuse, rest)
        }
        ["nicht", rest @ ..] => (Refuse, rest),
        ["never", "mind", rest @ ..]
        | ["nevermind", rest @ ..]
        | ["forget", "about", "it" | "that" | "this", rest @ ..]
        | ["forget", "it" | "that" | "this", rest @ ..]
        | ["vergiss", "es" | "das", rest @ ..]
        | ["hör" | "höre", "auf", rest @ ..]
        | ["hör" | "höre", "bitte" | "jetzt" | "sofort" | "mal" | "doch" | "endlich", "auf", rest @ ..]
        | ["hören", "sie", "auf", rest @ ..]
        | ["brich", "ab", rest @ ..] => (Stop, rest),
        // Keep the "das" for "brich das ab": it names the latest task.
        ["brich", "das" | "es" | "bitte", "ab", rest @ ..] => (Stop, rest),
        ["leave" | "drop", "it" | "that" | "this" | "them", rest @ ..]
        | ["let", "it", "be" | "go", rest @ ..]
        | ["lass" | "lasse", "das" | "es" | "mal" | "gut", rest @ ..]
        | ["lassen", "sie", "das" | "es", rest @ ..]
        | ["tu" | "mach", "das" | "es", "nicht", rest @ ..]
        | ["i", "changed", "my", "mind", rest @ ..]
        | ["schluss" | "kidding" | "spaß", rest @ ..] => (Refuse, rest),
        ["enough", rest @ ..]
        | ["that", "s" | "is", "enough", rest @ ..]
        | ["das", "reicht", rest @ ..] => (Refuse, rest),
        ["that" | "it", "s" | "is", "all" | "fine" | "okay" | "ok" | "it" | "alright", rest @ ..]
        | ["i", "m" | "am", "good" | "fine" | "done" | "okay", rest @ ..]
        | ["forget" | "egal", rest @ ..]
        | ["schon", "gut", rest @ ..] => (Settle, rest),
        ["hold" | "hang", "on", rest @ ..]
        | ["pause", rest @ ..]
        | ["moment", rest @ ..]
        | ["a" | "one" | "just", "moment" | "second" | "minute", rest @ ..]
        | ["einen" | "ein", "moment", rest @ ..] => (Hold, rest),
        [w, rest @ ..] if stop_word(w) => (Stop, rest),
        _ => return None,
    })
}

/// "Don't stop" and "nicht abbrechen" want the work to go on.
pub(crate) fn goes_on(words: &[&str]) -> bool {
    let rest = match words {
        ["don", "t", rest @ ..] | ["do", "not", rest @ ..] => rest,
        ["dont" | "not" | "nicht" | "never", rest @ ..] => rest,
        ["hör" | "höre", "nicht", "auf", ..] => return true,
        _ => return false,
    };
    let rest = rest
        .iter()
        .position(|w| !filler(w))
        .map_or(&rest[rest.len()..], |i| &rest[i..]);
    rest.first()
        .is_some_and(|w| stop_word(w) || *w == "give" && rest.get(1) == Some(&"up"))
        // "Not stopping" and the German word order "nicht damit aufhören".
        || words[0] == "nicht" && rest.last().is_some_and(|w| stop_word(w))
}

/// "I changed my mind" takes a request back, whatever comes behind it. "Leave
/// it" and "don't do that" need words that name nothing else.
pub(crate) fn withdraws(words: &[&str]) -> bool {
    matches!(
        words,
        ["i", "changed", "my", "mind", ..]
            | ["schluss" | "kidding" | "spaß" | "enough", ..]
            | ["that", "s" | "is", "enough", ..]
            | ["das", "reicht", ..]
    )
}

/// Words that carry nothing of a request.
pub(crate) fn polite(w: &str) -> bool {
    opens(w) || wishes(w)
}

/// What a second thought does to the request in front of it.
pub(crate) enum Thought {
    /// "Stop", "leave it", "scratch that".
    Ends,
    /// "No", "wait", "hold on". New words can follow.
    Waits,
}

/// "I changed my mind", whatever is around it.
pub(crate) fn regrets(words: &[&str]) -> bool {
    let phrases: [&[&str]; 12] = [
        &["changed", "my", "mind"],
        &["on", "second", "thought"],
        &["on", "second", "thoughts"],
        &["i", "take", "it", "back"],
        &["i", "take", "that", "back"],
        &["scratch", "that"],
        &["strike", "that"],
        &["ignore", "that"],
        &["disregard", "that"],
        &["my", "mistake"],
        &["anders", "überlegt"],
        &["quatsch"],
    ];
    phrases.iter().any(|p| words.starts_with(p))
}

/// The second thought that these words are up to the end of their part.
/// `before` is the word in front of them.
pub(crate) fn thought(words: &[&str], before: Option<&str>) -> Option<Thought> {
    let first = *words.first()?;
    let waits = matches!(first, "wait" | "warte");
    if waits || answers(first) && !matches!(first, "actually" | "instead" | "eigentlich") {
        let said = before_reason(words).iter().all(|w| opens(w));
        return said.then_some(Thought::Waits);
    }
    let (what, tail) = start(words)?;
    // "Open Moment" names an app. A comma or a "but" in front makes it a pause.
    let named = words.len() - tail.len() == 1
        && (tail.is_empty() || !before_reason(tail).is_empty())
        && matches!(first, "moment" | "pause" | "enough" | "forget")
        && !matches!(before, None | Some("but" | "aber"));
    let whole = what == Start::Refuse && (withdraws(words) || only(tail))
        || before_reason(tail).iter().all(|w| thing(w));
    (whole && !named).then_some(if what == Start::Hold {
        Thought::Waits
    } else {
        Thought::Ends
    })
}

/// What follows "because" is the reason. So is "I'll do it myself", which is often
/// written without a comma in front. "For a second" only says how long.
pub(crate) fn before_reason<'a>(words: &'a [&'a str]) -> &'a [&'a str] {
    let ends = |at: &usize| {
        matches!(
            words[*at..],
            [
                "i" | "ich" | "because" | "cause" | "cuz" | "since" | "as",
                ..
            ] | ["weil" | "denn" | "da", ..]
                | ["for", "a" | "an" | "one" | "just" | "now", ..]
                | ["für", "ein" | "eine" | "einen", ..]
        )
    };
    &words[..(0..words.len()).find(ends).unwrap_or(words.len())]
}

/// Nothing is left that could say what to do instead.
pub(crate) fn only(rest: &[&str]) -> bool {
    before_reason(rest).iter().all(|w| {
        thing(w)
            || matches!(
                *w,
                "do" | "click"
                    | "press"
                    | "touch"
                    | "type"
                    | "open"
                    | "bother"
                    | "continue"
                    | "go"
                    | "on"
                    | "one"
                    | "yet"
                    | "want"
                    | "anything"
                    | "be"
                    | "later"
                    | "für"
                    | "today"
                    | "tonight"
                    | "tomorrow"
                    | "später"
                    | "heute"
                    | "morgen"
                    | "erstmal"
            )
    })
}

pub(crate) fn skip<'a>(words: &'a [&'a str], what: fn(&str) -> bool) -> &'a [&'a str] {
    let at = words.iter().position(|w| !what(w)).unwrap_or(words.len());
    &words[at..]
}

/// The words are a stop or a refusal and nothing else.
pub(crate) fn pure(words: &[&str]) -> Option<Refusal> {
    let mut rest = skip(words, opens);
    let answer = words[..words.len() - rest.len()].iter().any(|w| answers(w));
    if start(rest).is_none() {
        rest = skip(rest, wishes);
    }
    // "Alles stoppen" has its verb at the end.
    let last = || (orders(rest) && rest.iter().all(|w| thing(w))).then_some((Start::Stop, rest));
    let Some((what, tail)) = start(rest).or_else(last) else {
        // "No, thanks."
        return (rest.is_empty()
            && words
                .iter()
                .any(|w| matches!(*w, "no" | "nope" | "nah" | "nein"))
            && words
                .iter()
                .any(|w| matches!(*w, "thanks" | "thank" | "danke")))
        .then_some(Refusal::Latest);
    };
    if what == Start::Hold
        || what == Start::Settle && !answer
        || !tail.iter().all(|w| thing(w)) && (what != Start::Refuse || !only(tail))
    {
        return None;
    }
    let says = |list: &[&str]| rest.iter().any(|w| list.contains(w));
    let all = says(&["everything", "all", "alles"]) && what == Start::Stop;
    let one = says(&[
        "that",
        "this",
        "there",
        "das",
        "dies",
        "damit",
        "davon",
        "mind",
        "nevermind",
        "forget",
        "vergiss",
    ]);
    Some(if all || what == Start::Stop && !one {
        Refusal::All
    } else {
        Refusal::Latest
    })
}

/// Words that turn the next one into a name: "the stop", "bus stop".
pub(crate) fn noun(w: &str) -> bool {
    matches!(
        w,
        "a" | "an"
            | "the"
            | "one"
            | "bus"
            | "train"
            | "tram"
            | "next"
            | "last"
            | "first"
            | "non"
            | "each"
            | "every"
            | "single"
            | "any"
            | "without"
            | "pit"
    )
}

/// "A bus stop" is a thing, not an order.
pub(crate) fn orders(words: &[&str]) -> bool {
    words.iter().enumerate().any(|(i, w)| {
        stop_word(w)
            && !(matches!(*w, "stop" | "halt") && i.checked_sub(1).is_some_and(|p| noun(words[p])))
    }) || words
        .windows(2)
        .any(|w| matches!(w, ["never", "mind"] | ["forget", "it"] | ["hör", "auf"]))
}

/// Something of the user's own that a stop can end: "my booking", "the music".
pub(crate) fn owns(words: &[&str], caps: &[bool]) -> bool {
    words.iter().any(|w| {
        matches!(
            *w,
            "booking"
                | "reservation"
                | "subscription"
                | "appointment"
                | "meeting"
                | "membership"
                | "alarm"
                | "timer"
                | "music"
                | "video"
                | "song"
                | "playback"
                | "download"
                | "flight"
                | "app"
                | "buchung"
                | "reservierung"
                | "abo"
                | "termin"
                | "musik"
        )
    }) || words.windows(2).any(|w| w == ["order", "for"])
        || matches!((words, caps), (["quit", _], [_, true]))
}

#[cfg(test)]
mod tests {
    use super::{refusal, Refusal::*};

    fn check(words: &str, want: Option<super::Refusal>) {
        assert_eq!(refusal(words), want, "{words}");
    }

    #[test]
    fn a_stop_or_a_refusal_wins_over_what_stands_around_it() {
        for words in "Stop|Stop!|Stop, stop, stop!|No, stop|No stop it|No, no, stop now|Hey stop|Okay stop|Wait, stop|Oh no stop|Stop it now|Stop right now|Stop everything now|Stop the task|Stop the search|Please stop|Cancel|Cancel it|Abort|Actually stop|Actually, stop it.|Stop, thank you.|Stop, thanks.|Actually I think we should stop here|Oh, stop please|Can you stop?|You can stop now.|I want you to stop.|I said stop!|Stopp|Nein, stopp|Halt stopp|Alles stoppen|Hör auf|Hör bitte auf zu klicken|Hören Sie auf|Aufhören|Sofort aufhören|Stopp die Suche|Brich ab|Warte, stopp|Jetzt stopp bitte|Nein, hör auf|Stopp, danke".split('|') {
            check(words, Some(All));
        }
        for words in "Stop that|Stop there|No, stop that|Actually, stop that.|Cancel that|Okay, cancel that, thanks.|Never mind|Never mind, thanks.|Actually, never mind.|Actually nevermind|Wait, never mind that|Forget it.|Forget about it.|Oh, forget about that.|No, forget it.|No, don't.|No, don\u{2019}t do that.|Don't do that|Please don't do that.|Don't.|Do not do that!|Don't click that.|No, don't do it, please|No thanks.|No, thank you.|Nope, thanks|Thanks, but no.|No, leave it.|Leave it.|Actually, leave that.|Leave that alone, please|Let it go|I changed my mind.|No, not that.|No, not now|No, that's fine.|No, that's all, thanks.|Enough.|Hör auf damit|Stopp das|Brich das ab|Lass das|Lass das bitte.|Nein, lass das.|Nein, lass es|Nein danke|Nein, vergiss es.|Nein, nicht das|Bitte nicht|Das reicht|Tu das nicht!".split('|') {
            check(words, Some(Latest));
        }
        let named = |thing| Some(Named { thing });
        check("Give me a summary of this page", None);
        for (words, want) in [
            ("Stop it, I'll do it myself.", named(false)),
            ("Cancel the hotel search", named(false)),
            ("No, cancel the hotel search", named(false)),
            ("No, stop the search for hotels please", named(false)),
            ("Nein, stopp die Hotelsuche", named(false)),
            ("Never mind, find me a train.", named(false)),
            ("Cancel my booking", named(true)),
            ("No, cancel my booking", named(false)),
            ("Quit the app", named(true)),
            ("Find me a hotel, never mind.", named(false)),
            ("That's wrong, stop.", named(false)),
            ("This is taking too long, cancel that please.", named(false)),
        ] {
            check(words, want);
        }
        // "Cancel my booking" can be new work. "No" never is.
        assert!(!refusal("Cancel my booking").unwrap().always());
        assert!(refusal("No.").unwrap().always());
    }

    #[test]
    fn corrections_and_new_requests_are_no_refusals() {
        for words in "No, the cheaper one.|No, Edinburgh instead.|No, not that, the cheaper one.|No, not that one, the cheaper one|No, not London, Edinburgh.|Actually, make it two people.|Actually, find me a train|Instead, look at Bristol|Nein, das andere|Nein, nicht Paris, London|No, that's wrong, take the cheaper one.|Don't stop|Don't stop there|Do not stop|Never stop|Please don't stop now|No, don't stop.|Stop at the first result|Stop when you find one|Find a bus stop|Where is the next stop|No, one without a stop|What is this, a bus stop?|Nicht anhalten|Nicht stoppen|Hör nicht auf|Bitte nicht aufhören|Stopp beim ersten Treffer|Halt an der ersten Seite|Wo ist die nächste Haltestelle|Type here stop|Type here, never mind|Find hotels that don't allow dogs|Actually, find hotels that don't allow dogs|Find me a hotel in London|Put that away, keep working.|What is this?|The cheaper one, please.".split('|') {
            check(words, None);
        }
    }
}
