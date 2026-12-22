//! Requests about threads in T3 Code, such as "go to the Workspace thread".
//! Core finds the thread on this computer, so no model has to see the app.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Thread {
    /// Bring a thread to the front. Without a name it is the newest one.
    Open { name: String },
    /// Type a message into a thread. The user sends it.
    Tell { name: String, message: String },
    /// Start a draft. `project` can be empty.
    New { project: String, message: String },
}

/// Longer messages are cut by T3 Code.
const LONGEST: usize = 4000;

const LEAD: [&str; 21] = [
    "uh", "um", "uhm", "hey", "ok", "okay", "so", "well", "please", "just", "now", "yes", "yeah",
    "then", "and", "alright", "can", "could", "you", "also", "let's",
];
const WANTS: [&[&str]; 8] = [
    &["i", "want", "you", "to"],
    &["i", "need", "you", "to"],
    &["i", "want", "to"],
    &["i", "need", "to"],
    &["i'd", "like", "you", "to"],
    &["i'd", "like", "to"],
    &["go", "ahead", "and"],
    &["would", "you"],
];
/// Words that lead to a thread.
const GO: [&[&str]; 31] = [
    &["navigate", "over", "to"],
    &["navigate", "back", "to"],
    &["navigate", "to"],
    &["go", "back", "to"],
    &["go", "over", "to"],
    &["go", "into"],
    &["go", "to"],
    &["switch", "back", "to"],
    &["switch", "over", "to"],
    &["switch", "to"],
    &["change", "to"],
    &["jump", "to"],
    &["move", "to"],
    &["head", "to"],
    &["get", "to"],
    &["take", "me", "to"],
    &["take", "me", "back", "to"],
    &["bring", "me", "to"],
    &["get", "me", "to"],
    &["bring", "up"],
    &["pull", "up"],
    &["show", "me"],
    &["show"],
    &["open", "up"],
    &["open"],
    &["find"],
    &["select"],
    &["click", "on"],
    &["click"],
    &["focus"],
    &["continue"],
];

fn bare(word: &str) -> String {
    word.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
        .replace('\u{2019}', "'")
}

/// The small speech model hears "threat" and "tread" as well.
fn thread_word(word: &str) -> bool {
    matches!(word, "thread" | "threads" | "threat" | "tread")
}

struct Words<'a> {
    said: Vec<&'a str>,
    bare: Vec<String>,
}

impl Words<'_> {
    fn starts(&self, at: usize, words: &[&str]) -> bool {
        self.bare.len() >= at + words.len()
            && self.bare[at..].iter().zip(words).all(|(a, b)| a == b)
    }

    fn after<'b>(&self, at: usize, any: &[&'b [&'b str]]) -> Option<usize> {
        let found = any.iter().filter(|w| self.starts(at, w));
        found.map(|w| at + w.len()).max()
    }

    fn one(&self, at: usize, any: &[&str]) -> bool {
        self.bare.get(at).is_some_and(|w| any.contains(&w.as_str()))
    }

    /// The name between two places, without words that name nothing.
    fn name(&self, from: usize, to: usize) -> String {
        let mut words: Vec<&str> = self.bare[from..to].iter().map(String::as_str).collect();
        while words.first().is_some_and(|w| {
            matches!(
                *w,
                "the" | "my" | "that" | "a" | "our" | "this" | "called" | "named" | "about"
            )
        }) {
            words.remove(0);
        }
        // "The last thread" is the newest one.
        if matches!(
            words[..],
            ["last" | "latest" | "newest" | "recent" | "previous"] | ["most", "recent"]
        ) {
            words.clear();
        }
        words.join(" ")
    }

    /// The words as they were said, as a message.
    fn message(&self, from: usize) -> String {
        let text = self.said.get(from..).unwrap_or_default().join(" ");
        let text = text.trim_start_matches(|c: char| !c.is_alphanumeric() && c != '"' && c != '/');
        let mut letters = text.chars();
        let first = letters.next().map(|c| c.to_uppercase().to_string());
        let text = first.unwrap_or_default() + letters.as_str();
        text.chars().take(LONGEST).collect()
    }

    /// "in T3 Code" at `at`, and where the words go on.
    fn app(&self, at: usize) -> usize {
        let from = at + usize::from(self.one(at, &["in", "on", "inside", "from", "of"]));
        let from = from + usize::from(self.one(from, &["the", "my"]));
        let end = match self.bare.get(from).map(String::as_str) {
            Some("t3") if self.one(from + 1, &["code", "codes", "coat", "chat"]) => from + 2,
            Some("t3" | "t3code") => from + 1,
            _ => return at,
        };
        end + usize::from(self.one(end, &["app", "window"]))
    }
}

/// What the words want from a thread. None if they are about something else.
pub fn thread(text: &str) -> Option<Thread> {
    let (said, bare): (Vec<_>, Vec<_>) = text
        .split_whitespace()
        .map(|w| (w, bare(w)))
        .filter(|(_, b)| !b.is_empty())
        .unzip();
    let words = Words { said, bare };
    let mut at = 0;
    loop {
        // "Open T3 Code and go to the Workspace thread."
        let app = words
            .after(at, &GO)
            .map(|to| (to, words.app(to)))
            .filter(|(to, end)| end > to)
            .filter(|(_, end)| {
                words.one(*end, &["and", "then"]) || words.said[end - 1].ends_with(',')
            })
            .map(|(_, end)| end);
        let inside = Some(words.app(at)).filter(|end| *end > at);
        at = if let Some(next) = app.or(inside).or_else(|| words.after(at, &WANTS)) {
            next
        } else if words.one(at, &LEAD)
            || words
                .said
                .get(at)
                .is_some_and(|w| w.eq_ignore_ascii_case("workspace,"))
        {
            at + 1
        } else {
            break;
        };
    }
    let end = words.bare.len();
    // "A thread" in the first words. Later ones belong to the message.
    let near = |from: usize| (from..end.min(from + 9)).find(|i| thread_word(&words.bare[*i]));
    new(&words, at)
        .or_else(|| tell(&words, at, near))
        .or_else(|| open(&words, at, near))
}

fn new(words: &Words, at: usize) -> Option<Thread> {
    let verbs = ["start", "make", "create", "open", "begin", "add", "give"];
    let mut at = at + usize::from(words.one(at, &verbs));
    at += usize::from(words.one(at, &["me", "up"]));
    at += usize::from(words.one(at, &["a", "another", "the"]));
    at += usize::from(words.one(at, &["brand"]));
    if !words.one(at, &["new", "fresh"]) {
        return None;
    }
    let end = words.bare.len();
    // "A new Workspace thread" also names the project.
    let noun = (at + 1..end.min(at + 4)).find(|i| thread_word(&words.bare[*i]))?;
    let mut project = words.name(at + 1, noun);
    let mut at = words.app(noun + 1);
    if words.one(at, &["in", "for", "on", "under", "inside"]) {
        let from = at + 1;
        let stop = |i: usize| {
            words.said[i - 1].ends_with([',', '.', ':', ';'])
                || words.one(
                    i,
                    &["and", "to", "that", "saying", "about", "asking", "with"],
                )
        };
        let to = (from + 1..end.min(from + 6)).find(|i| stop(*i));
        let to = to.unwrap_or(end);
        if to - from > 5 {
            return None;
        }
        let to = to - usize::from(to > from + 1 && words.one(to - 1, &["project", "repo"]));
        project = words.name(from, to);
        at = to + usize::from(words.one(to, &["project", "repo"]));
        at = words.app(at);
    }
    at += usize::from(words.one(at, &["and", "then"]));
    let says: [&[&str]; 14] = [
        &["tell", "it", "to"],
        &["tell", "it", "that"],
        &["tell", "it"],
        &["ask", "it", "to"],
        &["ask", "it"],
        &["that", "says"],
        &["have", "it"],
        &["saying"],
        &["about"],
        &["asking"],
        &["say"],
        &["type"],
        &["write"],
        &["to"],
    ];
    at = words.after(at, &says).unwrap_or(at);
    let message = words.message(at);
    Some(Thread::New { project, message })
}

fn tell(words: &Words, at: usize, near: impl Fn(usize) -> Option<usize>) -> Option<Thread> {
    let end = words.bare.len();
    let told = |name: String, message: String| {
        (!message.is_empty()).then_some(Thread::Tell { name, message })
    };
    if words.one(at, &["tell", "ask", "message", "prompt"]) {
        let noun = near(at + 1)?;
        let name = words.name(at + 1, noun);
        let next = words.app(noun + 1);
        let says: [&[&str]; 5] = [
            &["to"],
            &["that"],
            &["saying"],
            &["and", "say"],
            &["and", "ask"],
        ];
        return told(
            name,
            words.message(words.after(next, &says).unwrap_or(next)),
        );
    }
    if words.one(at, &["in", "into"]) {
        // "In the Workspace thread, say that the tests pass."
        let noun = near(at + 1)?;
        let next = words.app(noun + 1);
        let next = next + usize::from(words.one(next, &["please"]));
        let says: [&[&str]; 6] = [
            &["say", "that"],
            &["say"],
            &["type"],
            &["write"],
            &["ask"],
            &["send"],
        ];
        let from = words.after(next, &says)?;
        return told(words.name(at + 1, noun), words.message(from));
    }
    if words.one(at, &["type", "write", "send", "say"]) {
        // "Type run the tests into the Workspace thread."
        let noun = (at + 1..end).rev().find(|i| thread_word(&words.bare[*i]))?;
        if words.app(noun + 1) != end {
            return None;
        }
        let into = (at + 2..noun)
            .rev()
            .find(|i| words.one(*i, &["in", "into", "to"]))?;
        let short = Words {
            said: words.said[..into].to_vec(),
            bare: words.bare[..into].to_vec(),
        };
        return told(words.name(into + 1, noun), short.message(at + 1));
    }
    None
}

fn open(words: &Words, at: usize, near: impl Fn(usize) -> Option<usize>) -> Option<Thread> {
    let from = words.after(at, &GO)?;
    let noun = near(from)?;
    let end = words.bare.len();
    let mut name = words.name(from, noun);
    // "A thread" of a forum or a needle has more around it.
    let newest = words.bare[from..noun].iter().any(|w| {
        matches!(
            w.as_str(),
            "last" | "latest" | "newest" | "recent" | "previous"
        )
    });
    let mut to = words.app(noun + 1);
    let app = to > noun + 1;
    if name.is_empty() && !newest {
        // "Open the thread about the trailer."
        let links = [
            "about", "called", "named", "for", "on", "in", "with", "where",
        ];
        if words.one(to, &links) && words.app(to) == to {
            let last = (to + 1..end).find(|i| words.app(*i) > *i).unwrap_or(end);
            name = words.name(to + 1, last);
            to = words.app(last);
        } else if !app {
            return None;
        }
    }
    while words.one(to, &["please", "now", "for", "me", "again", "thanks"]) {
        to += 1;
    }
    (to == end).then_some(Thread::Open { name })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(name: &str) -> Option<Thread> {
        Some(Thread::Open { name: name.into() })
    }

    #[test]
    fn a_thread_is_found_by_its_name() {
        for (said, name) in [
            ("Navigate to the workspace thread.", "workspace"),
            ("Can you navigate to the Workspace thread?", "workspace"),
            ("navigate to the workspace thread in T3 Code", "workspace"),
            ("Go to the workspace threat.", "workspace"),
            ("Open T3 Code and go to the Workspace thread.", "workspace"),
            (
                "Okay, open T3 Code, then open the trailer thread.",
                "trailer",
            ),
            (
                "In T3 Code, open the launch trailer thread",
                "launch trailer",
            ),
            (
                "Show me the thread about the launch trailer.",
                "launch trailer",
            ),
            (
                "Open the thread called Full Repository Security Audit.",
                "full repository security audit",
            ),
            ("Open my last thread.", ""),
            ("Go back to the most recent thread please", ""),
            ("I want you to switch to the GTK thread for me", "gtk"),
        ] {
            assert_eq!(thread(said), open(name), "{said}");
        }
    }

    #[test]
    fn a_message_keeps_its_own_words() {
        for (said, name, message) in [
            (
                "Tell the Workspace thread to fix the bar, and run the tests.",
                "workspace",
                "Fix the bar, and run the tests.",
            ),
            (
                "Ask the trailer thread whether it is done or not.",
                "trailer",
                "Whether it is done or not.",
            ),
            (
                "Open T3 Code and tell the workspace thread that the menu wobbles.",
                "workspace",
                "The menu wobbles.",
            ),
            (
                "In the Workspace thread, say I like the new menu.",
                "workspace",
                "I like the new menu.",
            ),
            (
                "Type run the tests into the Workspace thread.",
                "workspace",
                "Run the tests",
            ),
            ("Tell my last thread to go on.", "", "Go on."),
        ] {
            let want = Thread::Tell {
                name: name.into(),
                message: message.into(),
            };
            assert_eq!(thread(said), Some(want), "{said}");
        }
    }

    #[test]
    fn a_new_thread_can_name_its_project_and_its_task() {
        for (said, project, message) in [
            ("Start a new thread.", "", ""),
            ("New thread in Workspace.", "workspace", ""),
            ("Open a new thread in T3 Code.", "", ""),
            (
                "Create a new thread in Workspace and tell it to fix the clock.",
                "workspace",
                "Fix the clock.",
            ),
            (
                "Start a new Workspace thread about the dock.",
                "workspace",
                "The dock.",
            ),
            (
                "Make a new thread for Horizon, check the login page.",
                "horizon",
                "Check the login page.",
            ),
            (
                "Make a new thread in the Workspace project to clean up.",
                "workspace",
                "Clean up.",
            ),
        ] {
            let want = Thread::New {
                project: project.into(),
                message: message.into(),
            };
            assert_eq!(thread(said), Some(want), "{said}");
        }
    }

    #[test]
    fn other_requests_stay_what_they_are() {
        for said in [
            "Open T3 Code.",
            "Go to workspace 2.",
            "Open the thread.",
            "Don't open the Workspace thread.",
            "What is a thread?",
            "How many threads does my processor have?",
            "Show me how to thread a needle.",
            "Open a new window.",
            "Tell me about threads.",
            "Search the web for a red thread.",
            "Open the Reddit thread about cats and read it to me.",
            "Start a new game.",
            "Type hello.",
            "",
        ] {
            assert_eq!(thread(said), None, "{said}");
        }
    }
}
