//! What the user says about Voice's own memory, and what must never get into
//! it. Only the user's speech comes through here, never an answer or a page.
use crate::forget;
pub use crate::forget::agrees;
pub use crate::secret::{secret, Secret};

/// A spoken request about the memory. Core answers these without a model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recall {
    /// Keep these words. They are empty after "remember that" alone.
    Remember(String),
    /// "Remember to call Anna" wants a reminder, and Voice has none.
    Remind,
    Facts,
    Asked(When, Option<String>),
    /// "Forget that" is about something from the last minutes. "Forget my last
    /// request" is clear at any time.
    ForgetLast {
        any_age: bool,
    },
    /// "What I said about hotels" also means requests with an answer about
    /// them. "Forget that my car is red" only means the user's own words.
    Forget {
        about: String,
        answers: bool,
    },
    /// This only asks whether to do it.
    ForgetAll,
    /// It asks to forget or delete something, but not clearly. Nothing is
    /// deleted.
    Unclear {
        /// What it could be about.
        about: Option<String>,
        /// With screen use on, this can be a task, such as "delete this line".
        screen: bool,
    },
    /// "Did you forget that?"
    Left,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    Last,
    Morning,
    Today,
    Yesterday,
    Any,
}

pub(crate) fn words(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|w| {
            w.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
                .replace('\u{2019}', "'")
        })
        .filter(|w| !w.is_empty())
        .collect()
}

/// One word as the rules see it, and as the user said it.
#[derive(Clone, Debug)]
pub(crate) struct Word {
    pub low: String,
    own: String,
}

impl Word {
    pub fn pause(&self) -> bool {
        self.own.ends_with([',', '.', ';', '!', '?'])
    }
}

fn split(text: &str) -> Vec<Word> {
    let mut all: Vec<Word> = vec![];
    for own in text.split_whitespace() {
        let Some(low) = words(own).pop() else {
            continue;
        };
        // The speech model writes some words in two parts.
        let whole = match (all.last().map(|w| &*w.low), &*low) {
            (Some("every"), "thing") => "everything",
            (Some("for"), "get") => "forget",
            (Some("for"), "got") => "forgot",
            _ => "",
        };
        if let Some(last) = all.last_mut().filter(|_| !whole.is_empty()) {
            last.low = whole.into();
            last.own += " ";
            last.own += own;
            continue;
        }
        all.push(Word {
            low,
            own: own.into(),
        });
    }
    all
}

/// The original words, without the punctuation around them.
pub(crate) fn own(words: &[Word]) -> String {
    let words: Vec<_> = words.iter().map(|w| w.own.as_str()).collect();
    words
        .join(" ")
        .trim_end_matches(['.', ',', '!', '?', ';', ':'])
        .trim_start_matches([',', ':'])
        .into()
}

pub fn recall(text: &str) -> Option<Recall> {
    let mut all = split(text);
    while matches!(all.last(), Some(w) if matches!(&*w.low, "please" | "bitte")) {
        all.pop();
    }
    let low: Vec<&str> = all.iter().map(|w| w.low.as_str()).collect();
    let mut skip = 0;
    loop {
        skip += match &low[skip..] {
            ["please" | "ok" | "okay" | "hey" | "and" | "also" | "so" | "bitte" | "workspace", _, ..] => {
                1
            }
            ["can" | "could" | "would" | "will", "you", "remember" | "please", ..] => 2,
            ["do", "you", "remember", "what", ..] => 3,
            ["tell", "me", "what", ..] => 2,
            _ => break,
        };
    }
    let said = &low[skip..];
    let rest = |at: usize| own(&all[skip + at..]);
    remember(said, &rest)
        .or_else(|| forget::forget(&all))
        .or_else(|| asked(said, &rest))
}

fn remember(said: &[&str], rest: &dyn Fn(usize) -> String) -> Option<Recall> {
    if matches!(
        said,
        ["merk" | "merke", "dir", "das" | "dies" | "es", .., "nicht"]
    ) || matches!(
        said,
        [
            "merk" | "merke",
            "dir",
            "bitte" | "mal",
            "das" | "dies" | "es",
            ..,
            "nicht"
        ]
    ) {
        return None;
    }
    Some(match said {
        ["remember" | "remind", "to", ..] => Recall::Remind,
        ["remember"] | ["remember", "this" | "that" | "it"] => Recall::Remember(String::new()),
        ["remember", "that" | "this", ..] => Recall::Remember(rest(2)),
        ["remember", next, _, ..]
            if !matches!(
                *next,
                "what"
                    | "when"
                    | "where"
                    | "who"
                    | "how"
                    | "why"
                    | "which"
                    | "if"
                    | "whether"
                    | "me"
                    | "it"
            ) && (*next != "the" || said.contains(&"is") || said.contains(&"are")) =>
        {
            Recall::Remember(rest(1))
        }
        ["keep", "in", "mind", "that", _, _, ..] => Recall::Remember(rest(4)),
        ["don't" | "never", "forget", "that", _, _, ..] => Recall::Remember(rest(3)),
        ["do", "not", "forget", "that", _, _, ..] => Recall::Remember(rest(4)),
        ["merk" | "merke", "dir", "dass" | "bitte", _, _, ..] => Recall::Remember(rest(3)),
        ["merk" | "merke", "dir", _, _, ..] => Recall::Remember(rest(2)),
        ["vergiss", "nicht", "dass", _, _, ..] => Recall::Remember(rest(3)),
        _ => return None,
    })
}

fn asked(said: &[&str], rest: &dyn Fn(usize) -> String) -> Option<Recall> {
    if matches!(
        said.join(" ").as_str(),
        "what do you know about me"
            | "what do you remember"
            | "what do you remember about me"
            | "what have you saved about me"
            | "what have you stored about me"
            | "what have you remembered"
            | "what did i tell you to remember"
            | "what did i ask you to remember"
            | "was weißt du über mich"
            | "was hast du dir gemerkt"
    ) {
        return Some(Recall::Facts);
    }
    let at = match said {
        ["what", "did", "i", "ask" | "say", ..] | ["what", "have", "i", "asked", ..] => 4,
        ["what", "did", "i", "last" | "just", "ask", ..] => 3,
        ["what", "was", "my", "last", "question" | "request"] => {
            return Some(Recall::Asked(When::Last, None))
        }
        ["was", "habe" | "hab", "ich", "dich", ..] => 4,
        ["was", "habe" | "hab", "ich", ..] => 3,
        _ => return None,
    };
    let german = said[0] == "was";
    let mut when = When::Any;
    let mut at = at;
    while let Some(word) = said.get(at) {
        match (*word, said.get(at + 1).copied()) {
            ("you" | "ask" | "time" | "earlier" | "before" | "gefragt" | "vorhin", _) => {}
            ("last" | "just" | "zuletzt" | "gerade", _) => when = When::Last,
            ("this" | "heute", Some("morning" | "morgen" | "früh")) => {
                when = When::Morning;
                at += 1;
            }
            ("today" | "heute", _) => when = When::Today,
            ("yesterday" | "gestern", _) => when = When::Yesterday,
            ("about" | "über", Some(_)) if !german => {
                let mut about = rest(at + 1);
                for (end, time) in [
                    (" yesterday", When::Yesterday),
                    (" today", When::Today),
                    (" this morning", When::Morning),
                ] {
                    let at = about.len().saturating_sub(end.len());
                    if about.get(at..).is_some_and(|w| w.eq_ignore_ascii_case(end)) {
                        about.truncate(at);
                        when = time;
                    }
                }
                return Some(Recall::Asked(when, Some(about)));
            }
            _ => return None,
        }
        at += 1;
    }
    // "Was habe ich" alone could go on in any direction.
    (!german || said.contains(&"gefragt")).then_some(Recall::Asked(when, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(text: &str) -> Option<String> {
        match recall(text) {
            Some(Recall::Remember(fact)) => Some(fact),
            _ => None,
        }
    }

    #[test]
    fn a_fact_is_what_the_user_said_after_remember() {
        for (text, want) in [
            (
                "Remember that my work calendar is the blue one.",
                "my work calendar is the blue one",
            ),
            (
                "Please remember my sister's name is Anna.",
                "my sister's name is Anna",
            ),
            (
                "Can you remember that I don't eat meat?",
                "I don't eat meat",
            ),
            (
                "Don't forget that the car is at Müller's.",
                "the car is at Müller's",
            ),
            (
                "Merk dir, dass mein Arbeitskalender blau ist.",
                "mein Arbeitskalender blau ist",
            ),
            ("Merk dir, dass Anna nicht raucht.", "Anna nicht raucht"),
            ("Merk dir Anna raucht nicht.", "Anna raucht nicht"),
            ("Remember that.", ""),
        ] {
            assert_eq!(fact(text).as_deref(), Some(want), "{text}");
        }
        for text in [
            "Do you remember the moon landing?",
            "Remember when we went to Rome?",
            "Remember the moon landing?",
            "Remember me",
            "What does remember mean?",
            "Don't forget it",
            "The page says remember that you must pay",
        ] {
            assert_eq!(fact(text), None, "{text}");
        }
        assert_eq!(recall("Remember to call Anna"), Some(Recall::Remind));
    }

    const LAST: Recall = Recall::ForgetLast { any_age: false };

    fn unclear(text: &str) -> (Option<String>, bool) {
        match recall(text) {
            Some(Recall::Unclear { about, screen }) => (about, screen),
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn forgetting_works_in_every_polite_form() {
        for text in [
            "Forget everything.",
            "Forget everything, please.",
            "Please forget everything now",
            "Forget every thing please",
            "Could you please forget everything you know about me?",
            "I want you to forget everything I told you.",
            "No, wait. Forget everything.",
            "Why don't you forget everything I said?",
            "Please clear your memory",
            "Delete everything you know about me.",
            "Erase your memory, thanks.",
            "Thank you. Now forget everything.",
            "Yes, forget everything I've ever told you about me",
            "Get rid of everything you know about me",
            "Vergiss alles bitte",
            "Vergiss bitte alles, was du über mich weißt.",
            "Kannst du bitte alles vergessen?",
            "Lösche bitte dein Gedächtnis",
            "Alles vergessen",
        ] {
            assert_eq!(recall(text), Some(Recall::ForgetAll), "{text}");
        }
        for text in [
            "Forget that.",
            "Forget that, please.",
            "Please forget that again.",
            "Workspace, forget that.",
            "For get that",
            "Can you forget that now, please?",
            "You should forget what I just said.",
            "Forget that I asked",
            "Let's forget that, thank you",
            "Don't remember that, please.",
            "Do not remember this",
            "Vergiss das",
            "Vergiss das bitte wieder",
            "Kannst du das bitte vergessen?",
            "Das kannst du wieder vergessen",
            "Merk dir das nicht",
            "Merk dir das bitte nicht",
            "Bitte merk dir das nicht",
            "Merk dir bitte das nicht",
            "I want you to forget that",
        ] {
            assert_eq!(recall(text), Some(LAST), "{text}");
        }
        for text in [
            "Forget my last question, please",
            "Delete my last request",
            "Vergiss bitte meine letzte Frage",
        ] {
            let any_age = Some(Recall::ForgetLast { any_age: true });
            assert_eq!(recall(text), any_age, "{text}");
        }
        for (text, about, answers) in [
            ("Forget what I said about hotels, please.", "hotels", true),
            ("Forget everything about Rome", "Rome", true),
            ("Forget that I asked you about Rome", "Rome", true),
            ("Delete what I told you about my ex", "my ex", true),
            ("Vergiss alles über Rom bitte", "Rom", true),
            ("Vergiss, was ich über Hotels gesagt habe.", "Hotels", true),
            (
                "Forget that my work calendar is the blue one, please",
                "my work calendar is the blue one",
                false,
            ),
            (
                "Vergiss bitte, dass mein Auto rot ist",
                "mein Auto rot ist",
                false,
            ),
        ] {
            let want = Recall::Forget {
                about: about.into(),
                answers,
            };
            assert_eq!(recall(text), Some(want), "{text}");
        }
    }

    #[test]
    fn an_unclear_wish_deletes_nothing_and_is_no_question() {
        for (text, about) in [
            ("Forget about hotels", Some("hotels")),
            ("Forget my name, please", Some("my name")),
            ("Forget the password", Some("password")),
            ("Forget that car", Some("car")),
            ("Vergiss meinen Namen", Some("meinen Namen")),
            ("Forget what I said about hotels yesterday", Some("hotels")),
            ("Forget all that", None),
            ("Forget", None),
            ("Please forget", None),
            ("Forget every", Some("every")),
            ("Forget what I said about", None),
            ("Forget everything except my name", None),
            ("Forget everything I said today", None),
            ("Forgot everything", None),
            ("Vergis das", None),
            ("You forget everything", None),
            (
                "I told you my name, so please forget it was ever said",
                None,
            ),
            (
                "Delete the conversation we had, I mean this conversation",
                None,
            ),
            ("Don't remember my name", None),
            ("Please for got that", None),
            // These are about the user, and not about Voice.
            ("I want to forget everything", None),
            ("I just want to forget everything", None),
            ("I will forget everything", None),
            ("We must forget everything", None),
            ("I'll forget that", None),
            ("I might forget that", None),
            ("Ich will alles vergessen", None),
            ("Ich möchte das vergessen", None),
            ("Merk dir das mit den Hotels nicht", None),
        ] {
            assert_eq!(unclear(text), (about.map(Into::into), false), "{text}");
        }
        // With screen use on these can be about the task or a file.
        for text in [
            "Forget it.",
            "Forget about it",
            "Forget that, find me a train.",
            "Forget the hotel, find me a train.",
            "Delete that",
            "Delete everything",
            "Delete the file report.pdf",
            "Could you please erase this line?",
            "Open the list and delete the last line",
            "Remove that, please",
            "Lösche die Datei",
            "Kannst du das löschen?",
            "Don't save that",
        ] {
            assert!(unclear(text).1, "{text}");
        }
        for text in [
            "Did you forget that?",
            "Did you really delete everything I said?",
            "Have you forgotten what I said?",
            "Is it deleted now?",
            "Are you sure you deleted that?",
            "You forgot everything",
            "Hast du das vergessen?",
            "Ist alles gelöscht?",
            "Is everything gone?",
        ] {
            assert_eq!(recall(text), Some(Recall::Left), "{text}");
        }
        for text in [
            "Never mind",
            "How do I forget a Wi-Fi network?",
            "How do I delete a file?",
            "Why do people forget names?",
            "I forget names all the time",
            "I forgot my umbrella",
            "Did the doctor forget my file?",
            "Is the old file deleted in Git after a merge?",
            "Remove the background noise from my idea",
            "Clear skies tomorrow?",
            "Write a story about a man who can't forget",
            "Ich habe meinen Schlüssel vergessen",
            "Don't forget it",
            // A model answers these, and `claim` adds what really happened.
            "I want that forgotten",
            "Play Don't You Forget About Me",
            "Translate \"forget everything\" into German",
            "What does it mean to clear the memory of a computer?",
        ] {
            assert_eq!(recall(text), None, "{text}");
        }
    }

    #[test]
    fn only_a_clear_yes_is_one() {
        for text in [
            "Yes.",
            "Yes, please.",
            "Workspace, yes",
            "Yeah",
            "Yes, forget everything.",
            "Yes, I'm sure",
            "Ja, bitte",
            "Ja, alles löschen",
        ] {
            assert!(agrees(text), "{text}");
        }
        for text in [
            "",
            "No",
            "Forget everything",
            "Okay",
            "Sure",
            "Please",
            "Yes, but keep my name",
            "Yes or no?",
            "Yesterday",
            "Yes, the hotels",
            "The first one",
            "Oh yes",
            "Ja, aber nicht alles",
        ] {
            assert!(!agrees(text), "{text}");
        }
    }

    #[test]
    fn questions_about_the_memory_need_no_model() {
        use When::*;
        for (text, when, about) in [
            ("What did I ask you this morning?", Morning, None),
            (
                "What did I ask you about hotels yesterday?",
                Yesterday,
                Some("hotels"),
            ),
            ("What did I ask yesterday?", Yesterday, None),
            ("Do you remember what I asked?", Any, Some("-")),
            ("What was my last question?", Last, None),
            ("What did I just ask?", Last, None),
            ("What have I asked you today?", Today, None),
            ("Was habe ich dich heute Morgen gefragt?", Morning, None),
        ] {
            let want = match about {
                Some("-") => None,
                about => Some(Recall::Asked(when, about.map(Into::into))),
            };
            assert_eq!(recall(text), want, "{text}");
        }
        assert_eq!(recall("What do you know about me?"), Some(Recall::Facts));
        for text in [
            "What do you know about Rust?",
            "What did I ask for?",
            "What did you say?",
            "Was habe ich",
        ] {
            assert_eq!(recall(text), None, "{text}");
        }
    }
}
