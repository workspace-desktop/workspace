//! fd 4 exists only when Core enabled live assistance. The speech loop stays
//! responsive while planning, checking a control or waiting for a new frame.
use super::*;
use std::net::SocketAddr;
use std::{
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::{net::UnixStream, sync::mpsc};
use voice_protocol::{
    address,
    meaning::{self, meaning, Meaning},
    refusal::{refusal, Refusal},
    Source, VoiceConfig,
};

pub(crate) enum Input {
    Begin(VoiceConfig),
    Partial(String),
    /// Another model answers. Say whose words these are and do nothing yet.
    Sort(String, tokio::sync::oneshot::Sender<Whose>),
    Submit(
        String,
        Vec<crate::speech::Alternative>,
        tokio::sync::oneshot::Sender<Option<String>>,
    ),
    End,
    /// Core or the desktop commands did what the words asked for.
    Settled,
    /// Whether the microphone stays open between requests.
    Stay(bool),
}

/// Who has to see a request, as far as the words alone can tell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Whose {
    /// Nobody. The host knows what to do with "stop".
    Host,
    Screen,
    Unsure,
}

pub(crate) type Sender = mpsc::Sender<Input>;

fn recipient(config: &VoiceConfig) -> String {
    if config.claude_model.is_some() {
        return "claude".into();
    }
    match config.source {
        Source::Local => format!("local:{}", config.base_url),
        Source::Chatgpt => format!(
            "chatgpt:{}",
            config.profile_id.as_deref().unwrap_or_default()
        ),
    }
}

/// The whole address counts. A server can listen on `[::1]` only.
fn server(config: &VoiceConfig) -> Option<SocketAddr> {
    let url = config.base_url.strip_prefix("http://")?;
    let server: SocketAddr = url.strip_suffix("/v1")?.parse().ok()?;
    server.ip().is_loopback().then_some(server)
}

fn client(config: &VoiceConfig) -> Option<Client> {
    if let Some(model) = &config.claude_model {
        return Client::new(Provider::Claude, model.clone()).ok();
    }
    let (provider, name) = match config.source {
        Source::Local => (
            Provider::Ollama {
                server: server(config)?,
            },
            config.model.clone(),
        ),
        Source::Chatgpt => (
            Provider::ChatGpt {
                profile: config.profile_id.clone()?,
                vision: true,
            },
            config.chatgpt_model.clone(),
        ),
    };
    Client::new(provider, name).ok()
}

#[derive(Default)]
struct Seat {
    output: String,
    window: Option<u64>,
    /// Voice may use the real apps, not only look at them.
    hands: bool,
}

impl Seat {
    fn grant(&self, words: &str) -> Grant {
        let lower = words.to_lowercase();
        // Moonshine can hear "background" as "back row". Keep the
        // original query, but err on the private side for a web search.
        let uncertain_background = search(words)
            && ["in the back row", "in the back ground", "in the back"]
                .iter()
                .any(|suffix| normalized(words).ends_with(suffix));
        let hidden = uncertain_background
            || !self.hands && search(words)
            || [
                "in the background",
                "in background",
                "put that away",
                "hide ",
                "hidden",
                "privately",
                "separately",
            ]
            .iter()
            .any(|w| lower.contains(w));
        let desktop = [
            "whole screen",
            "entire screen",
            "all windows",
            "desktop",
            "across windows",
        ]
        .iter()
        .any(|w| lower.contains(w));
        let place = if hidden || !valid(&self.output, 128) {
            Place::Hidden { run: String::new() }
        } else if let Some(window) = self.window.filter(|_| !desktop) {
            Place::Window { window }
        } else {
            Place::Screen {
                output: self.output.clone(),
            }
        };
        Grant {
            place,
            max_steps: 48,
            duration: Duration::from_secs(180),
            blank_browser: Some("Firefox".into()),
        }
    }
}

pub(super) fn normalized(words: &str) -> String {
    words
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn continues(partial: &str, final_words: &str) -> bool {
    let start = normalized(partial);
    let end = normalized(final_words);
    end == start || end.strip_prefix(&start).is_some_and(|s| s.starts_with(' '))
}

/// The words without "please" or "can you" in front of them.
fn request(line: &str) -> &str {
    let mut line = line;
    for prefix in ["can you ", "could you ", "would you ", "please "] {
        line = line.strip_prefix(prefix).unwrap_or(line);
    }
    line
}

/// "Get me two tickets" wants to have them, not to read about them.
fn fetches(rest: &str) -> bool {
    rest.split(' ')
        .any(|w| matches!(w, "ticket" | "tickets" | "taxi" | "cab" | "table"))
}

/// Somebody's own things, this page, or a second order behind "and".
fn private(rest: &str) -> bool {
    let words: Vec<_> = rest.split(' ').collect();
    words.windows(2).any(|w| match w {
        [name, "s"] => !matches!(*name, "women" | "men" | "children"),
        ["in" | "on" | "from", "this" | "my" | "our" | "your"] => true,
        ["and" | "then", order] => matches!(
            *order,
            "tell"
                | "send"
                | "book"
                | "buy"
                | "order"
                | "reserve"
                | "pay"
                | "open"
                | "email"
                | "message"
                | "call"
                | "write"
                | "reply"
                | "ask"
                | "share"
                | "post"
                | "delete"
                | "add"
                | "save"
                | "click"
                | "then"
        ),
        _ => false,
    })
}

pub(super) fn search(words: &str) -> bool {
    let words = normalized(words);
    let words = request(&words);
    let background = words.ends_with(" in the background");
    let what = [
        "find me ",
        "find us ",
        "find ",
        "look for ",
        "get me ",
        "search ",
    ]
    .iter()
    .find_map(|p| words.strip_prefix(p));
    // "Find the Save button" is about this page. "Find Anna's message" and
    // "find a hotel and book it" are more than looking something up.
    let new = what.filter(|rest| !private(rest)).is_some_and(|rest| {
        background && (!words.starts_with("get ") || !fetches(rest))
            || !words.starts_with("get ")
                && !matches!(
                    rest.split(' ').next(),
                    Some(
                        "the"
                            | "my"
                            | "your"
                            | "our"
                            | "someone"
                            | "somebody"
                            | "this"
                            | "that"
                            | "these"
                            | "those"
                            | "it"
                            | "out"
                            | "in"
                            | "on"
                            | "more"
                            | "where"
                            | "what"
                            | "all"
                            | "every"
                    )
                )
    });
    (new || ["look up ", "search for "]
        .iter()
        .any(|p| words.starts_with(p)))
        && !words.split_whitespace().any(|w| {
            matches!(
                w,
                "no" | "instead" | "cancel" | "stop" | "except" | "don" | "never"
            )
        })
}

/// The user wants the lowest price, not the shortest time.
pub(super) fn cheapest(line: &str) -> bool {
    let words = format!(" {line} ");
    [
        " cheapest ",
        " cheaper ",
        " lowest price ",
        " günstigste ",
        " günstigsten ",
        " günstigere ",
        " billigste ",
        " billigere ",
    ]
    .iter()
    .any(|w| words.contains(w))
}

/// "Okay, hide that" and "put this away, I'm still working".
pub(super) fn puts_away(line: &str) -> bool {
    meaning::puts_away(&line.split_whitespace().collect::<Vec<_>>())
}

/// The sentence says a word from the title of this task.
fn names(line: &str, title: &str) -> bool {
    let title = normalized(title);
    line.split_whitespace().any(|w| {
        w.len() > 2
            && !matches!(
                w,
                "one"
                    | "the"
                    | "that"
                    | "this"
                    | "show"
                    | "cheaper"
                    | "keep"
                    | "working"
                    | "away"
                    | "put"
                    | "bring"
                    | "back"
                    | "please"
                    | "find"
                    | "for"
                    | "and"
                    | "what"
                    | "search"
                    | "stop"
                    | "cancel"
            )
            && title.split_whitespace().any(|v| v == w)
    })
}

fn targets(s: &Session, line: &str, output: &str, intent: &Intent) -> Vec<TaskId> {
    let show = *intent == Intent::Show;
    let mut best = (0, false);
    let mut candidates = Vec::new();
    // With eyes only, a search runs in a hidden browser, and the user knows
    // its result. It is as near as the window in front.
    let newest = s.tasks.iter().filter(|t| !t.record.words.is_empty());
    let newest = newest
        .map(Task::id)
        .max_by_key(|id| id.0)
        .filter(|_| s.out.look_only);
    for t in s.tasks.iter().filter(|t| {
        (!t.read_only || *intent == Intent::Continue)
            && !t.record.words.is_empty()
            && match t.record.state {
                TaskState::Stopped => false,
                // It failed here, but its page is still on the screen.
                TaskState::Failed => !show && !matches!(t.place, Place::Hidden { .. }),
                _ => true,
            }
            && (!show || !matches!(t.place, Place::Screen { .. }))
    }) {
        let named = names(line, &t.record.title);
        let rank = if named {
            4
        } else {
            match &t.place {
                Place::Window { window } if Some(*window) == s.focused => 3,
                Place::Screen { output: v } if output == v => 2,
                Place::Hidden { .. } if Some(t.id()) == newest => 3,
                _ => 1,
            }
        };
        // "No, Edinburgh instead" means the search, not the question that was
        // answered about its results.
        let work = !t.read_only || t.live();
        // Only the latest of them is still what the user sees here.
        if (rank, work) > best || matches!(rank, 2 | 3) && (rank, work) == best {
            best = (rank, work);
            candidates.clear();
        }
        if (rank, work) == best {
            candidates.push(t.id());
        }
    }
    candidates
}

// A question about this view cannot be answered by quoting a different
// task's picture, even when the router proposes a saved answer.
pub(super) fn about_view(line: &str) -> bool {
    let line = line.strip_prefix("please ").unwrap_or(line);
    ["what ", "which ", "how many ", "how much ", "where "]
        .iter()
        .any(|q| line.starts_with(q))
        && line
            .split_whitespace()
            .any(|s| matches!(s, "this" | "here" | "these"))
        && !line.split_whitespace().any(|s| {
            matches!(
                s,
                "earlier" | "before" | "previously" | "remember" | "found" | "did" | "was" | "were"
            )
        })
}

/// Work that the words could be about waits until their meaning is known.
fn hold(s: &mut Session, line: &str, output: &str) {
    for id in targets(s, line, output, &Intent::Continue) {
        // Not one the user has paused before.
        if s.tasks.iter().any(|t| t.id() == id && t.watching) {
            s.control(id, Control::Pause);
            s.held.push(id);
        }
    }
}

/// "Go on." False if nothing runs or waits.
fn go_on(s: &mut Session, line: &str) -> bool {
    let live = |s: &Session| -> Vec<_> {
        let tasks = s.tasks.iter().filter(|t| t.live());
        tasks
            .map(|t| (t.id(), names(line, &t.record.title)))
            .collect()
    };
    let tasks = live(s);
    let named = tasks.iter().any(|(_, named)| *named);
    for (id, _) in tasks.iter().filter(|(_, v)| *v == named) {
        s.control(*id, Control::Resume)
    }
    !tasks.is_empty()
}

/// The answer to "Should I point at it?"
fn agrees(line: &str) -> bool {
    let line = line.strip_suffix(" please").unwrap_or(line);
    let line = line.strip_prefix("yes ").unwrap_or(line);
    matches!(
        line,
        "yes"
            | "yeah"
            | "yep"
            | "sure"
            | "ok"
            | "okay"
            | "please"
            | "please do"
            | "do it"
            | "do that"
            | "go ahead"
            | "point at it"
            | "point to it"
            | "point it out"
            | "show me"
            | "show me where"
            | "where"
            | "where is it"
            | "circle it"
            | "ja"
            | "ja bitte"
            | "ja gerne"
            | "gerne"
            | "bitte"
            | "mach das"
            | "zeig es mir"
            | "zeig mir wo"
            | "wo"
            | "wo ist das"
    )
}

fn recalls(line: &str) -> bool {
    matches!(
        line,
        "what did you find"
            | "what have you found"
            | "did you finish that thing from earlier"
            | "read the full answer"
    )
}

/// Some words show that they are about the screen or a task. Anything else can
/// be a question that the other model answers without seeing it.
fn whose(s: &Session, words: &str, output: &str) -> Whose {
    let line = normalized(words);
    let line = request(&line);
    if forget(words) || stops(words, s).is_some() || meaning::progress(line) {
        return Whose::Host;
    }
    let working = || {
        let ids = targets(s, line, output, &Intent::Continue);
        s.tasks.iter().any(|t| t.live() && ids.contains(&t.id()))
    };
    let screen = s.out.offer.is_some() && agrees(&normalized(words))
        || about_screen(words)
        || !s.tasks.is_empty()
            && (line.contains("got going")
                || puts_away(line)
                || matches!(line, "bring it back" | "show me"))
        || matches!(meaning(words), Meaning::GoesOn | Meaning::Changes) && working();
    if screen {
        Whose::Screen
    } else {
        Whose::Unsure
    }
}

/// Words that are about the screen, whatever happened before them.
pub(crate) fn about_screen(words: &str) -> bool {
    let line = normalized(words);
    let line = request(&line);
    let starts = |list: &[&str]| list.iter().any(|w| line.starts_with(w));
    let here = [
        "on the screen",
        "on my screen",
        "on this screen",
        "on this page",
        "on this website",
        "in this window",
    ];
    let about = here
        .iter()
        .any(|v| format!(" {line} ").contains(&format!(" {v} ")));
    navigation::parse(line).is_some()
        || voice_protocol::handover::sees(words)
        || navigation::scroll_then_read(line)
        || navigation::maybe_dictation(words).is_some()
        || search(words) && (starts(&["search ", "look up "]) || line.ends_with(" background"))
        || about && !starts(&["how ", "why "])
        || recalls(line)
        || matches!(
            line,
            "what is this"
                | "what s this"
                | "what does this say"
                | "describe this"
                | "explain this"
        )
        || starts(&[
            "type here ",
            "open the ",
            "click ",
            "zoom in",
            "zoom out",
            "reject the ",
            "dismiss the ",
            "sort by ",
            "filter by ",
            "circle the ",
            "highlight the ",
            "point at the ",
            "point to the ",
        ])
}

fn hear(s: &mut Session, words: &str, complete: bool, grant: Grant, output: &str) {
    if !valid(words, voice_protocol::MAX_TRANSCRIPT_BYTES) {
        return;
    }
    let offered = s.out.offer.take_if(|_| complete);
    let point = offered
        .filter(|_| agrees(&normalized(words)))
        .map(|name| format!("Point at {name}"));
    let words = point.as_deref().unwrap_or(words);
    let line = normalized(words);
    let search = !s.out.answers_only && search(words);
    let progress = line.contains("got going") || meaning::progress(&line);
    let recall = recalls(&line);
    let question = !progress
        && (about_view(&line)
            || marking(words)
            || [
                "what is this",
                "what does this",
                "what is the",
                "what s this",
                "how much is",
            ]
            .iter()
            .any(|p| line.starts_with(p)));
    if !complete && meaning::open(words) {
        s.end_preview();
        return hold(s, &line, output);
    }
    if !complete && s.out.final_only {
        return;
    }
    if !complete {
        // The first Watch can open Core's permission dialog, which cancels
        // recording. Only speculate on an output that already supplied frames.
        // A restored task records where it ran, not whether Core still
        // grants access. Only frames on this connection prove that.
        let seen = s.seen_output.as_deref() == Some(output);
        if !seen && !matches!(grant.place, Place::Hidden { .. }) {
            return;
        }
        // Moonshine can repeat a syllable until it hears the next word.
        if words
            .split_whitespace()
            .any(|w| w.matches('-').count() >= 2)
        {
            return;
        }
        if (question || search) && !matches!(grant.place, Place::Hidden { .. }) {
            if s.tasks
                .iter()
                .any(|t| t.preview.is_some() && t.place == grant.place)
            {
                // ASR revisions can shorten a sentence. Never reuse an
                // offset from the old words in the status sent to Core.
                s.read = common(&s.heard, words);
                s.heard = words.into();
                if search {
                    s.reguess(&grant.place);
                }
                return;
            }
            if s.tasks
                .iter()
                .any(|t| t.watching && !t.read_only && !matches!(t.place, Place::Hidden { .. }))
            {
                return;
            }
            s.end_preview();
            s.heard = words.into();
            s.read = words.len();
            if let Some(t) = s.add(grant, words, VecDeque::new()) {
                t.preview = Some(if search {
                    Intent::Interact
                } else {
                    Intent::Prepare
                });
                t.read_only = question;
            }
        } else if search {
            // Only a search needs its own browser. "Put that away" also names
            // a private place, but there is nothing to open for it yet.
            s.hear(words, false, grant)
        }
        return;
    }
    // The first word paused these. They go on if the sentence is about
    // something else.
    let meaning = meaning(words);
    let held = std::mem::take(&mut s.held);
    if meaning != Meaning::Changes {
        for id in &held {
            s.control(*id, Control::Resume)
        }
    }
    if meaning == Meaning::GoesOn {
        s.end_preview();
        let text = if go_on(s, &line) {
            "Going on."
        } else {
            "Nothing is running."
        };
        s.reply_text = Some(text.into());
        return;
    }
    if let Some(reply) = navigation::sum(
        words
            .trim()
            .trim_end_matches(['.', '?', '!'])
            .to_lowercase()
            .as_str(),
    )
    .or_else(|| {
        matches!(
            line.as_str(),
            "open settings" | "open setting" | "open the settings" | "open system settings"
        )
        .then(|| "Workspace doesn't let me open Settings.".into())
    }) {
        s.end_preview();
        s.reply_text = Some(reply);
        return;
    }
    // Use the current app directly for requests with an explicit target.
    // Task references and corrections still go through the session router.
    let command = request(&line);
    let interact = [
        "find ",
        "search ",
        "open the ",
        "reject ",
        "dismiss ",
        "zoom ",
        "click ",
        "sort ",
        "filter ",
        "select ",
        "expand ",
    ]
    .iter()
    .any(|prefix| command.starts_with(prefix))
        && !command.contains("earlier")
        && !command.contains("previous task");
    let read = [
        "read the ",
        "describe this ",
        "explain this ",
        "which ",
        "how many ",
        "what kind ",
    ]
    .iter()
    .any(|prefix| command.starts_with(prefix))
        && !command.contains("earlier")
        && !command.contains("did you");
    let intent = if interact
        || search
        || navigation::parse(&line).is_some()
        || navigation::scroll_then_read(&line)
    {
        Intent::Interact
    } else if read || question || line.starts_with("what is in this") {
        Intent::Read
    } else if line.starts_with("type here ") || navigation::maybe_dictation(words).is_some() {
        Intent::Interact
    } else if puts_away(&line) {
        Intent::Hide
    } else if line == "bring it back"
        || line == "show me"
        || line.starts_with("show me the ") && line.ends_with(" one")
    {
        Intent::Show
    } else if recall {
        Intent::Answer
    } else if progress {
        Intent::Progress
    } else if meaning == Meaning::Changes
        // "Is there a cheaper one?" can also be about a page of the user's own.
        && !(words.trim_end().ends_with('?')
            && targets(s, &line, output, &Intent::Continue).is_empty())
    {
        Intent::Continue
    } else {
        s.hear(words, true, grant);
        return hold(s, &line, output);
    };
    let task = if matches!(intent, Intent::Hide | Intent::Show | Intent::Continue) {
        let mut choices = targets(s, &line, output, &intent);
        // "Hide that" after an answer means the answer, which is gone by now.
        // Never open an older search again for it.
        let words = |t: &&Task| !t.record.words.is_empty();
        if intent == Intent::Hide
            && s.tasks
                .iter()
                .rev()
                .find(words)
                .is_some_and(|t| t.read_only)
        {
            choices.retain(|id| s.tasks.iter().any(|t| t.id() == *id && t.live()))
        }
        let [id] = choices.as_slice() else {
            if intent == Intent::Continue {
                for id in &choices {
                    s.control(*id, Control::Pause)
                }
            }
            s.reply_text = Some(
                match (&intent, choices.len()) {
                    (Intent::Hide, 0) => "There is nothing to put away.",
                    (Intent::Continue, 0) => "Nothing is running. Please say the whole request.",
                    (Intent::Continue, _) => "I paused them. Which task do you mean?",
                    _ => "Which task do you mean?",
                }
                .into(),
            );
            return;
        };
        for other in held.into_iter().filter(|v| v != id) {
            s.control(other, Control::Resume)
        }
        let t = s.tasks.iter().find(|t| t.id() == *id);
        if let Some(t) = t {
            let named = line
                .strip_prefix("show me the ")
                .and_then(|v| v.strip_suffix(" one"));
            if named.is_some_and(|v| !normalized(&t.record.title).contains(v)) {
                s.reply_text = Some("I couldn't find that task.".into());
                return;
            }
        }
        Some(*id)
    } else {
        None
    };
    if let Some(j) = s.routing.take() {
        s.out.cancel(j.job)
    }
    s.heard = words.into();
    s.read = words.len();
    s.route(
        Speech {
            job: 0,
            complete: true,
            grant,
        },
        Route {
            route: intent,
            task,
            _text: None,
        },
    )
}

// This hint only affects when to finish the submitted voice turn. Only
// a fresh picture on this connection permits speculation while speaking.
fn wait_for_answer(s: &Session, output: &str, requested: &str) -> bool {
    !output.is_empty()
        && (s.seen_output.as_deref() == Some(output)
            || s.previous_output.as_deref() == Some(output))
        && !marking(requested)
        && s.tasks.back().is_some_and(|t| {
            (t.read_only || navigation::scroll_then_read(&normalized(requested)))
                && t.watching
                && !matches!(t.place, Place::Hidden { .. })
                && t.record.words.back().is_some_and(|w| w == requested)
        })
}

// Keep the reply channel for a spoken scroll-and-read request. Release
// it for questions and reviews so the permission dialog can open.
fn waiting_for_card(t: &Task) -> bool {
    t.watching
        && (matches!(t.pending, None | Some(Pending::Infer(_)))
            || matches!(t.pending, Some(Pending::Sent(..)))
                && matches!(t.last_change, Some(Step::Scroll { .. })))
}

impl Task {
    /// Under way for the user. A guess during the sentence is not.
    pub(super) fn live(&self) -> bool {
        !self.record.words.is_empty() && (self.watching || self.record.state == TaskState::Paused)
    }
}

/// The task a stop without a name means.
pub(super) fn latest(s: &Session) -> Option<TaskId> {
    s.tasks
        .iter()
        .filter(|t| t.live())
        // This sentence already paused what it seemed to be about. Otherwise
        // stop a running search before a note or mark about it.
        .max_by_key(|t| (s.held.contains(&t.id()), t.watching, !t.read_only))
        .map(Task::id)
}

pub(super) const INSTEAD: &str = "I paused it. Should I go on, or look for something else?";
pub(super) const PAUSED: &str = "I paused it. Say \"go on\" when you are ready.";

fn running(s: &Session) -> bool {
    !s.finals.is_empty() || s.tasks.iter().any(Task::live)
}

fn stops(words: &str, s: &Session) -> Option<Refusal> {
    let line = normalized(words);
    if s.out.offer.is_some() && agrees(&line) {
        return None;
    }
    // Speech recognition can lose the first sound of "stop that".
    let clipped = matches!(line.as_str(), "top that" | "top it");
    let found = if clipped {
        Some(Refusal::Latest)
    } else {
        refusal(words)
    };
    // "No" also answers "Should I point at it?".
    found.filter(|refusal| running(s) || refusal.always() || s.out.offer.is_some())
}

/// A stop, a refusal and words that nobody can place come before everything
/// else. No model is asked about them, and they never start or resume a task.
fn stop(words: &str, s: &mut Session) -> bool {
    let Some(refusal) = stops(words, s) else {
        return false;
    };
    let line = normalized(words);
    let live: Vec<_> = s.tasks.iter().filter(|t| t.live()).map(Task::id).collect();
    let running = running(s);
    if s.out.offer.take().is_some() && !running {
        s.reply_text = Some("Okay.".into());
        return true;
    }
    if !running && !refusal.always() {
        return false;
    }
    let (action, only) = match refusal {
        Refusal::All => {
            s.stop();
            (Control::Stop, vec![])
        }
        Refusal::Latest => (Control::Stop, latest(s).into_iter().collect()),
        Refusal::Named { .. } => {
            let named: Vec<_> = s
                .tasks
                .iter()
                .filter(|t| t.live() && names(&line, &t.record.title))
                .map(Task::id)
                .collect();
            match (&named[..], &live[..]) {
                ([_], _) => (Control::Stop, named),
                (_, [] | [_]) => (Control::Stop, live),
                _ => (Control::Pause, live),
            }
        }
        Refusal::Unclear => (Control::Pause, latest(s).into_iter().collect()),
    };
    s.cancel_routing();
    for id in &only {
        s.control(*id, action)
    }
    s.reply_text = match refusal {
        Refusal::Unclear if !running => Some("What should I find or open?"),
        Refusal::Unclear if only.is_empty() => Some("What should I do instead?"),
        _ if !running => Some("Nothing is running."),
        Refusal::Unclear if address::pauses(words) => Some(PAUSED),
        Refusal::Unclear => Some(INSTEAD),
        Refusal::Named { .. } if action == Control::Pause => {
            Some("I paused them. Which task should I stop?")
        }
        Refusal::Named { .. } => Some("I stopped it. What next?"),
        Refusal::Latest if s.held.len() > 1 => Some("I stopped the last one. The other is paused."),
        _ => None,
    }
    .map(Into::into);
    if matches!(refusal, Refusal::Named { .. }) && action == Control::Stop {
        // "Cancel the train search" means no other one.
        s.go_on()
    }
    s.held.clear();
    true
}

/// Whether the whole sentence is nothing but a stop or a refusal.
pub(crate) fn only_stops(words: &str) -> bool {
    matches!(refusal(words), Some(Refusal::All | Refusal::Latest))
}

pub(crate) fn forget(words: &str) -> bool {
    matches!(
        words
            .trim()
            .trim_end_matches(['.', '!', '?'])
            .to_ascii_lowercase()
            .as_str(),
        "forget that" | "forget everything" | "clear your memory" | "forget this session"
    )
}

async fn keep(socket: &mut UnixStream, s: &Session) -> io::Result<()> {
    let file = (!s.tasks.is_empty()).then(|| s.checkpoint()).transpose()?;
    let bytes = match &file {
        Some(f) => f.metadata()?.len() as u32,
        None => 0,
    };
    wire::write(socket, &ToCore::Keep { bytes }, file.as_ref()).await
}

// Reporting only finished tasks starts Core's idle timer on key release.
// The first Watch and its status follow the routing decision together.
fn idle_during_route(status: &Status, routing: bool) -> bool {
    routing
        && status.tasks.iter().all(|t| {
            matches!(
                t.state,
                TaskState::Stopped | TaskState::Done | TaskState::Failed
            )
        })
}

pub(crate) async fn serve(
    socket: UnixStream,
    mut input: mpsc::Receiver<Input>,
    busy: Arc<AtomicBool>,
) -> io::Result<()> {
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    // Bound the descriptors waiting for the planner. The socket reader only
    // decodes headers. Dropping the set closes the reader on any exit.
    let socket = socket.into_std()?;
    let rx = UnixStream::from_std(socket.try_clone()?)?;
    let mut socket = UnixStream::from_std(socket)?;
    let (tx, mut packets) = mpsc::channel(12);
    let mut reads = tokio::task::JoinSet::new();
    reads.spawn(async move {
        let mut reader = wire::Reader::default();
        while let Ok(packet) = reader.read(&rx).await {
            if tx.send(packet).await.is_err() {
                break;
            }
        }
    });
    let mut next = None;

    let mut initial = Some(Session::default());
    let mut running: Option<Runner> = None;
    let mut holding = false;
    let mut submitted = false;
    // The microphone stays open between requests, so there is a next one.
    let mut staying = false;
    let mut received = false;
    let mut closing = None;
    let mut seat = Seat::default();
    let mut games = fast::Games::default();
    let mut controls = controls::Reads::default();
    let mut deferred = Vec::new();
    let mut reply = None;
    let mut waiting = false;
    let mut requested = String::new();
    let mut last_partial = String::new();
    loop {
        tokio::select! {
            biased;
            packet=async {if next.is_some(){next.take()}else{packets.recv().await}}=>{
                let (mut msg,mut file)=packet.ok_or_else(bad)?;
                // Never coalesce past a control, ink or outcome message.
                if let ToHelper::Frame{task,..}=msg {
                    while let Ok(newer)=packets.try_recv() {
                        if !matches!(newer.0,ToHelper::Frame{task:id,..} if id==task) {
                            next=Some(newer);
                            break;
                        }
                        (msg,file)=newer;
                    }
                }
                if let ToHelper::Turn{output,window,hands}=msg {
                    seat=Seat{output,window,hands};
                    closing=None;
                    continue
                }
                if let ToHelper::Kept{bytes}=msg {
                    if received || bytes>MAX_KEPT_BYTES {return Err(bad())}
                    received=true;
                    if bytes>0 {
                        let fd=file.ok_or_else(bad)?;
                        if fd.metadata()?.len()!=u64::from(bytes) {return Err(bad())}
                        let mut previous=Session::restore(&fd).unwrap_or_default();
                        if let Some(r)=&mut running {
                            if !r.idle() || submitted {return Err(bad())}
                            previous.select_recipient(r.session.recipient.clone().ok_or_else(bad)?);
                            previous.out.answers_only=r.session.out.answers_only;
                            previous.out.final_only=r.session.out.final_only;
                            previous.out.local_labels=r.session.out.local_labels;
                            r.session=previous;
                            r.session.enable_judge();
                            r.session.out.display_notes=true;
                        } else {initial=Some(previous)}
                    }
                    continue
                }
                received=true;
                if matches!(msg,ToHelper::Forget{}) {
                    initial=initial.map(|_|Session::default());
                    // Core gets the empty memory, also if it has the old one.
                    closing=None;
                }
                let Some(r)=&mut running else {
                    if matches!(msg,ToHelper::Forget{}) {continue}
                    return Err(bad())
                };

                if matches!(msg,ToHelper::Stop{}) {
                    if closing.is_some() {return Ok(())}
                    r.session.stop();
                    return keep(&mut socket,&r.session).await;
                }
                if matches!(&msg,ToHelper::Ink{frame,..} if controls.ink(*frame,&msg)){continue}
                if let ToHelper::Controls{task,frame,window,grant}=msg {
                    controls.reply(&mut r.session,task,frame,window,grant);
                } else if let ToHelper::Frame{..}=msg {
                    let file=file.ok_or_else(bad)?;
                    let header=msg.clone();
                    let picture=tokio::task::spawn_blocking(move||Picture::read(msg,file,vec![]))
                        .await.map_err(|_|bad())?.ok_or_else(bad)?;
                    if matches!(picture.place,Place::Window{window} if Some(window)==seat.window) {
                        r.session.seen_output=Some(seat.output.clone());
                    }
                    controls.start(&mut r.session,header,picture,&mut games);
                } else {
                    games.outcome(&mut r.session,&msg);
                    r.session.event(msg,&Numbered);
                }
            },
            result=controls.advance()=>{
                if let (Some((task,frame,tree)),Some(r))=(result,&mut running) {
                    controls.finish(&mut r.session,task,frame,tree)
                }
            },
            event=input.recv()=>match event {
                None=>return Ok(()),
                Some(Input::Begin(config))=>{
                    // Claude can do this while another model answers.
                    let config=config.for_screen();
                    games.configure(&config,running.as_mut());
                    last_partial.clear();
                    holding=true;
                    closing=None;
                    submitted=false;
                    if let Some(r)=&mut running {r.session.dismiss_notes();r.session.held.clear()}
                    let answers_only=config.format==voice_protocol::Format::Text;
                    if let Some(r)=&mut running {
                        if r.session.recipient!=Some(recipient(&config)) {return Err(bad())}
                        r.session.out.answers_only=answers_only;
                    }
                    if let Some(mut s)=initial.take() {
                        s.select_recipient(recipient(&config));
                        s.out.answers_only=answers_only;
                        s.out.local_labels=config.source==Source::Local;
                        // Each request to Claude costs money.
                        s.out.final_only=config.claude_model.is_some();
                        s.out.display_notes=true;
                        running=Some(Runner::new(s,client(&config).ok_or_else(bad)?));
                    }
                }
                Some(Input::Stay(open))=>{
                    staying=open;
                    if open {closing=None}
                }
                Some(Input::Settled)=>{
                    if let Some(r)=&mut running {r.session.go_on()}
                }
                Some(Input::End)=>{
                    holding=false;
                    waiting=false;
                    reply=None;
                    if let Some(r)=&mut running {r.session.out.card=None;}
                    if !submitted {
                        if let Some(r)=&mut running {r.session.end_preview()}
                    }
                }
                Some(Input::Partial(_)) if !holding || submitted => continue,
                Some(Input::Partial(words))=>{
                    last_partial.clone_from(&words);
                    if let Some(r)=&mut running {
                        if meaning::open(&words) || words.split_whitespace().nth(2).is_some() && voice_protocol::commands::command(&words).is_none(){
                            r.session.focused=seat.window;
                            r.session.out.look_only = !seat.hands;
                            if search(&normalized(&words)) {r.warm()}
                            hear(&mut r.session,&words,false,seat.grant(&words),&seat.output)
                        }
                    }
                }
                Some(Input::Sort(words,tx))=>{
                    let r=running.as_mut().ok_or_else(bad)?;
                    let whose=whose(&r.session,&words,&seat.output);
                    // Other words end the offer to point, whoever answers them.
                    if whose==Whose::Unsure {r.session.out.offer=None}
                    let _=tx.send(whose);
                }
                Some(Input::Submit(words,alternatives,tx))=>{
                    let (words,doubt)=navigation::interpret(words,&last_partial,&alternatives);
                    reply=Some(tx);
                    let r=running.as_mut().ok_or_else(bad)?;
                    submitted=true;
                    r.session.reply_text=None;
                    requested=words.clone();
                    r.session.focused=seat.window;
                    r.session.out.look_only = !seat.hands;
                    if !valid(&words,voice_protocol::MAX_TRANSCRIPT_BYTES){r.session.reply_text=Some("I couldn't read the transcript.".into())}
                    else if forget(&words) {
                        r.session.clear();
                    } else if !stop(&words,&mut r.session) {
                        hear(&mut r.session,&words,true,seat.grant(&words),&seat.output);
                        if let Some(t)=r.session.tasks.back_mut().filter(|t|t.record.words.back()==Some(&words)){
                            t.doubtful=doubt;
                        }
                    }
                }
            },
            // Turn and Begin take priority over a simultaneous idle timeout.
            _=async {
                if let Some(deadline)=closing {tokio::time::sleep_until(deadline).await}
                else {std::future::pending::<()>().await}
            }=>return Ok(()),
            _=async {
                if let Some(r)=&mut running {r.advance(&Numbered).await}
                else {std::future::pending::<()>().await}
            }=>{}
        }
        let Some(r) = &mut running else { continue };
        busy.store(
            r.session.tasks.iter().any(|t| t.watching),
            Ordering::Release,
        );
        controls.retain(&r.session);
        // A first Watch can open a modal immediately. Acknowledge the
        // submitted turn on fd 3 before it can cancel that same turn.
        if holding
            && submitted
            && r.session.finals.is_empty()
            && r.session.seen_output.as_deref() != Some(&seat.output)
            && !waiting
            && !wait_for_answer(&r.session, &seat.output, &requested)
            && reply.is_some()
        {
            if let Some(tx) = reply.take() {
                let _ = tx.send(r.session.reply_text.take());
            }
            continue;
        }
        loop {
            let mut again = false;
            if !holding {
                for msg in deferred.drain(..) {
                    if let ToCore::Ask { id, .. } | ToCore::Act { id, .. } = &msg {
                        if r.session
                            .tasks
                            .iter()
                            .any(|t| t.pending.as_ref().and_then(Pending::id) == Some(*id))
                        {
                            wire::write(&mut socket, &msg, None).await?;
                        }
                    }
                }
            }
            for effect in r.dispatch() {
                match effect {
                    Effect::Core(ToCore::Status(ref s)) if holding && s.heard.is_empty() => {}
                    Effect::Core(ToCore::Status(ref s))
                        if idle_during_route(
                            s,
                            !r.session.finals.is_empty() || (holding && !submitted),
                        ) => {}
                    // A modal opened during speech cancels that very turn.
                    Effect::Core(
                        msg @ (ToCore::Ask { .. } | ToCore::Act { words: Some(_), .. }),
                    ) if holding => deferred.push(msg),
                    Effect::Core(msg) => wire::write(&mut socket, &msg, None).await?,
                    Effect::Fast { .. } | Effect::StopFast(_) => {
                        games.effect(&mut r.session, effect);
                        again = true;
                    }
                    _ => {}
                }
            }
            if !again {
                break;
            }
        }
        if reply.is_some() && r.session.finals.is_empty() {
            if !waiting
                && r.session.reply_text.is_none()
                && wait_for_answer(&r.session, &seat.output, &requested)
            {
                if let Some(task) = r.session.tasks.back() {
                    r.session.out.card = Some(task.id());
                    waiting = true;
                }
            }
            if !waiting
                || !r
                    .session
                    .tasks
                    .iter()
                    .any(|t| Some(t.id()) == r.session.out.card && waiting_for_card(t))
            {
                if let Some(tx) = reply.take() {
                    let _ = tx.send(
                        r.session
                            .out
                            .long_reply
                            .take()
                            .or_else(|| r.session.reply_text.take()),
                    );
                }
                waiting = false;
                r.session.out.card = None;
            }
        }
        if !holding && !staying && r.idle() && closing.is_none() {
            keep(&mut socket, &r.session).await?;
            // A clean Core shutdown keeps screen consent. EOF before
            // Core's idle timeout revokes it as a crash.
            closing = Some(tokio::time::Instant::now() + Duration::from_secs(65));
        }
    }
}

#[cfg(test)]
#[path = "host_said.rs"]
mod said;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn screen_tasks_ask_the_server_at_its_own_address() {
        let at = |url: &str| {
            server(&VoiceConfig {
                base_url: url.into(),
                ..Default::default()
            })
        };
        for own in ["127.0.0.1:11434", "127.0.0.2:8080", "[::1]:8080"] {
            let found = at(&format!("http://{own}/v1")).unwrap();
            assert_eq!(found.to_string(), own);
        }
        assert_eq!(at("http://192.0.2.1:8080/v1"), None);
        assert_eq!(at("http://[2001:db8::1]:8080/v1"), None);
    }

    #[test]
    fn early_picture_needs_an_earlier_grant_and_a_correction_cancels_the_click() {
        let seat = Seat {
            output: "DP-1".into(),
            window: Some(1),
            hands: true,
        };
        let mut s = Session::default();
        let g = seat.grant("Find a hotel");
        hear(&mut s, "Find a hotel", false, g.clone(), "DP-1");
        assert!(s.tasks.is_empty());
        let t = s
            .add(g.clone(), "Read", VecDeque::from(["Read".into()]))
            .unwrap();
        t.last_frame = Some(1);
        t.read_only = true;
        s.seen_output = Some("DP-1".into());
        hear(&mut s, "Find a hotel in London", false, g.clone(), "DP-1");
        assert_eq!(s.tasks.len(), 2);
        hear(&mut s, "Find a hôtel", false, g.clone(), "DP-1");
        assert!(s
            .drain()
            .iter()
            .all(|effect| !matches!(effect, Effect::Core(m) if !m.valid())));
        let id = s.tasks[1].id();
        s.frame_for(
            id,
            Picture {
                caret: None,
                frame: 2,
                place: g.place.clone(),
                width: 64,
                height: 64,
                bgra: vec![0; 64 * 64 * 4].into(),
                boxes: vec![Area {
                    x: 10.,
                    y: 10.,
                    w: 40.,
                    h: 20.,
                }],
                windows: vec![],
            },
            false,
        );
        let job = s
            .drain()
            .into_iter()
            .find_map(|e| {
                if let Effect::Infer(job) = e {
                    Some(job)
                } else {
                    None
                }
            })
            .unwrap();
        assert!(job.png.is_some());
        s.reply(
            job.id,
            Ok(r#"{"actions":[{"action":"click","target":"London","number":1}]}"#.into()),
            &Numbered,
        );
        assert!(s
            .drain()
            .iter()
            .all(|e| matches!(e, Effect::Core(ToCore::Status(_)))));
        hear(&mut s, "Find a hotel in Edinburgh", true, g, "DP-1");
        assert!(s.drain().iter().any(|e|matches!(e,Effect::Infer(j) if j.text.contains("Edinburgh") && !j.text.contains("London"))));
        assert!(stop("Stop there.", &mut s));
        assert_eq!(s.tasks[1].record.state, TaskState::Stopped);
        assert!(s.tasks[0].watching);
        assert!(stop("Stop them!", &mut s));
        assert!(!s.tasks[0].watching);
    }

    #[test]
    fn a_completed_task_from_a_previous_connection_is_not_a_screen_grant() {
        let seat = Seat {
            output: "DP-1".into(),
            window: Some(4),
            hands: true,
        };
        let mut s = Session::default();
        let g = seat.grant("Find a hotel");
        s.add(g, "Search", VecDeque::from(["Search".into()]))
            .unwrap();
        s.tasks[0].stop(&mut s.out, TaskState::Done);
        let mut s = Session::restore(&s.checkpoint().unwrap()).unwrap();
        let words = "What is this?";
        hear(&mut s, words, false, seat.grant(words), "DP-1");
        assert_eq!(s.tasks.len(), 1);
        hear(&mut s, words, true, seat.grant(words), "DP-1");
        assert_eq!(s.tasks.len(), 2);
    }

    #[test]
    fn stop_targets_the_latest_running_search_before_its_annotations() {
        let seat = Seat::default();
        let mut s = Session::default();
        for words in ["Find a hotel", "Find a train", "Circle the price"] {
            hear(&mut s, words, true, seat.grant(words), "");
        }
        assert!(stop("Stop that", &mut s));
        assert_eq!(s.tasks[1].record.state, TaskState::Stopped);
        assert!(s.tasks[0].watching && s.tasks[2].watching);
        assert!(stop("Top that", &mut s));
        assert_eq!(s.tasks[0].record.state, TaskState::Stopped);
        let mut idle = Session::default();
        for words in ["Top that", "Stop that.", "Stop everything"] {
            idle.reply_text = None;
            assert!(stop(words, &mut idle));
            assert_eq!(idle.reply_text.as_deref(), Some("Nothing is running."));
        }
    }

    #[test]
    fn put_that_away_means_what_is_still_on_the_screen() {
        let seat = Seat {
            output: "DP-1".into(),
            window: Some(1),
            hands: true,
        };
        let words = "Put that away, keep working.";
        for (last, words) in [
            (TaskState::Done, words),
            (TaskState::Failed, words),
            (TaskState::Done, "Get that out of my way."),
        ] {
            let mut s = Session {
                focused: Some(1),
                ..Session::default()
            };
            for (search, state) in [
                ("Find me a hotel in Leeds", TaskState::Done),
                ("Find me a hotel in London", last),
            ] {
                s.add(seat.grant(search), search, VecDeque::from([search.into()]))
                    .unwrap();
                s.tasks.back_mut().unwrap().stop(&mut s.out, state);
            }
            hear(&mut s, words, true, seat.grant(words), "DP-1");
            assert_eq!(s.reply_text, None);
            assert!(unassigned(&s.tasks[1].place) && s.tasks[1].watching);
            assert!(!s.tasks[0].watching);
        }
        let mut s = Session::default();
        hear(&mut s, words, true, seat.grant(words), "DP-1");
        assert_eq!(
            s.reply_text.as_deref(),
            Some("There is nothing to put away.")
        );
        // A stopped task is over. Its words must not start it again.
        s.add(
            seat.grant("x"),
            "Find a hotel",
            VecDeque::from(["x".into()]),
        )
        .unwrap();
        s.tasks[0].stop(&mut s.out, TaskState::Stopped);
        hear(&mut s, words, true, seat.grant(words), "DP-1");
        assert!(!s.tasks[0].watching);
    }

    #[test]
    fn putting_something_away_opens_no_browser_while_the_user_speaks() {
        let seat = Seat {
            output: "DP-1".into(),
            window: Some(1),
            hands: true,
        };
        let mut s = Session::default();
        for words in ["Put that away.", "Put that away. keep working"] {
            hear(&mut s, words, false, seat.grant(words), "DP-1");
            assert!(!s
                .drain()
                .iter()
                .any(|e| matches!(e, Effect::Infer(_) | Effect::Core(ToCore::Watch { .. }))));
        }
        let words = "Find me a hotel in Paris in the background";
        hear(&mut s, words, false, seat.grant(words), "DP-1");
        assert!(s.drain().iter().any(|e| matches!(e, Effect::Infer(_))));
    }

    #[test]
    fn use_the_output_or_window_from_this_press() {
        let seat = Seat {
            output: "DP-3".into(),
            window: Some(48),
            hands: true,
        };
        for words in [
            "What is this?",
            "Type here",
            "Read this window",
            "Find a hotel as well",
        ] {
            assert_eq!(seat.grant(words).place, Place::Window { window: 48 });
        }
        assert_eq!(
            seat.grant("Read the entire screen").place,
            Place::Screen {
                output: "DP-3".into()
            }
        );
        assert!(unassigned(
            &seat.grant("Find a hotel in the background").place
        ));
        for words in [
            "Find a train in the back row.",
            "Look up London in the back ground",
        ] {
            assert!(unassigned(&seat.grant(words).place));
        }
        assert_eq!(
            seat.grant("Highlight this seat in the back row").place,
            Place::Window { window: 48 }
        );
        assert!(stop("Stop there.", &mut Session::default()));
        assert!(stop("Stop them!", &mut Session::default()));
        assert!(!stop("Don't stop there", &mut Session::default()));
    }
}

#[cfg(test)]
#[test]
fn progress_needs_neither_a_picture_nor_a_route() {
    let seat = Seat {
        output: "one".into(),
        window: None,
        hands: true,
    };
    for words in [
        "What are you doing?",
        "What have you got going on?",
        "What is running?",
    ] {
        let mut s = Session::default();
        hear(&mut s, words, true, seat.grant(words), &seat.output);
        assert!(s.tasks.is_empty() && s.finals.is_empty());
    }
}
#[cfg(test)]
#[test]
fn correction_holds_the_visible_task_and_leaves_the_other_one_running() {
    let seat = Seat {
        output: "one".into(),
        window: None,
        hands: true,
    };
    let mut s = Session::default();
    for words in [
        "Find a hotel in London",
        "Find a hotel in Paris in the background",
    ] {
        hear(&mut s, words, true, seat.grant(words), &seat.output);
    }
    for words in ["No", "No, the cheaper one"] {
        hear(
            &mut s,
            words,
            words != "No",
            seat.grant(words),
            &seat.output,
        );
        assert!(s.tasks[1].watching);
        if words == "No" {
            assert_eq!(s.tasks[0].record.state, TaskState::Paused);
        }
    }
    assert_eq!(
        s.tasks[0].record.words.back().unwrap(),
        "No, the cheaper one"
    );
    s.control(s.tasks[0].id(), Control::Stop);
    s.route(
        Speech {
            job: 0,
            complete: true,
            grant: seat.grant("No"),
        },
        Route {
            route: Intent::Continue,
            task: Some(TaskId(1)),
            _text: None,
        },
    );
    assert_eq!(s.tasks[0].record.state, TaskState::Stopped);
}

#[cfg(test)]
#[test]
fn remembered_display_can_wait_for_a_card_but_never_start_capture_early() {
    let seat = Seat {
        output: "one".into(),
        window: None,
        hands: true,
    };
    let mut previous = Session {
        seen_output: Some("one".into()),
        ..Session::default()
    };
    previous.recipient = Some("local".into());
    let mut s = Session::restore(&previous.checkpoint().unwrap()).unwrap();
    let words = "What is this?";
    hear(&mut s, words, false, seat.grant(words), &seat.output);
    assert!(s.tasks.is_empty() && s.seen_output.is_none());
    hear(&mut s, words, true, seat.grant(words), &seat.output);
    assert!(wait_for_answer(&s, &seat.output, words));
    assert!(!wait_for_answer(&s, "two", words));
    s.select_recipient("elsewhere".into());
    assert!(!wait_for_answer(&s, &seat.output, words));
}

#[cfg(test)]
#[test]
fn asking_for_the_full_answer_does_not_open_a_screen_or_contact_a_model() {
    let seat = Seat {
        output: "one".into(),
        window: None,
        hands: true,
    };
    let mut s = Session::default();
    for words in [
        "What did you find?",
        "Did you finish that thing from earlier?",
    ] {
        hear(&mut s, words, true, seat.grant(words), &seat.output);
        assert!(s.finals.is_empty() && s.tasks.is_empty());
        assert_eq!(
            s.reply_text.take().as_deref(),
            Some("I don't have a saved result for that.")
        );
    }
}

#[test]
fn the_idle_timer_waits_for_a_pending_route() {
    let mut status = Status {
        heard: "Find the museum".into(),
        read: 0,
        tasks: vec![],
    };
    assert!(idle_during_route(&status, true));
    assert!(!idle_during_route(&status, false));
    status.tasks.push(TaskLine {
        task: TaskId(1),
        title: "Earlier search".into(),
        state: TaskState::Done,
        place: None,
    });
    assert!(idle_during_route(&status, true));
    status.tasks[0].state = TaskState::Thinking;
    assert!(!idle_during_route(&status, true));
}

#[test]
fn a_new_search_is_known_in_the_words_people_use() {
    for line in [
        "Find me some roses.",
        "Find a pair of headphones.",
        "Can you look for a charger in the background?",
        "Could you please find us a table",
        "Get me the train times in the background",
        "Search for a hotel",
        "Search campsites in Devon",
    ] {
        assert!(search(line), "{line}");
    }
    for line in [
        "Find the Save button",
        "Find my last message",
        "Find it",
        "Find in this page",
        "Search this page",
        "Look for that word",
        "Get me a coffee",
        "Read this",
    ] {
        assert!(!search(line), "{line}");
    }
}

#[test]
fn put_away_and_choose_again_know_their_whole_sentence() {
    for line in [
        "put that away keep working",
        "put this away i m still working",
        "okay hide that",
        "hide it please",
        "get that out of my way",
    ] {
        assert!(puts_away(line), "{line}");
    }
    for line in ["hide this column", "hide that from my boss", "put it there"] {
        assert!(!puts_away(line), "{line}");
    }
}

#[test]
fn explicit_app_requests_skip_a_cold_router() {
    let seat = Seat {
        output: "one".into(),
        window: Some(7),
        hands: true,
    };
    for words in [
        "Open the second result.",
        "Find the opening hours.",
        "Read the article title.",
        "Zoom in on this map.",
    ] {
        let mut s = Session::default();
        hear(&mut s, words, true, seat.grant(words), &seat.output);
        assert!(s.finals.is_empty() && s.tasks[0].watching);
    }
}

#[test]
fn stop_cancels_late_router_answers_before_more_work_can_start() {
    let seat = Seat {
        output: "one".into(),
        window: Some(1),
        hands: true,
    };
    for words in [
        "Stop",
        "Please stop!",
        "Stop now",
        "stop please",
        "Stop, stop!",
        "stop it",
        "cancel",
        "Stopp",
        "bitte stopp",
        "Abbrechen",
        "Halt",
        "stop everything",
        "stop that",
        "Stop there.",
        "never mind",
        "Forget it.",
    ] {
        let mut s = Session::default();
        for line in [
            "Find a hotel",
            "Find a train in the background",
            "Book me a table for two",
            "Book me a table for three",
        ] {
            hear(&mut s, line, true, seat.grant(line), &seat.output);
        }
        let ids = s.finals.iter().map(|(r, _)| r.job).collect::<Vec<_>>();
        assert_eq!(ids.len(), 2);
        s.drain();
        assert!(stop(words, &mut s), "{words}");
        let effects = s.drain();
        for id in ids {
            assert!(
                effects
                    .iter()
                    .any(|e| matches!(e,Effect::Cancel(n) if *n==id)),
                "{words}"
            );
            s.reply(id, Ok(r#"{"route":"interact"}"#.into()), &Numbered);
        }
        assert_eq!(s.tasks.len(), 2, "{words}");
        assert_eq!(
            s.tasks.iter().filter(|t| t.live()).count(),
            usize::from(matches!(
                words,
                "stop that" | "Stop there." | "never mind" | "Forget it."
            )),
            "{words}"
        );
        assert!(!s.drain().iter().any(|e| matches!(
            e,
            Effect::Infer(_) | Effect::Core(ToCore::Watch { .. } | ToCore::Act { .. })
        )));
    }
    for line in [
        "Don't stop",
        "type here stop",
        "cancel my booking",
        "nicht abbrechen",
    ] {
        assert!(!stop(line, &mut Session::default()));
    }
    for line in ["Don't forget it", "stop the hotel search"] {
        assert!(stop(line, &mut Session::default()));
    }
}

#[test]
fn german_stop_words_skip_the_model() {
    for words in [
        "Stopp!",
        "Halt",
        "Anhalten",
        "AUFHÖREN.",
        "Stopp das",
        "Alles stoppen",
    ] {
        let seat = Seat {
            output: "one".into(),
            window: None,
            hands: true,
        };
        let mut s = Session::default();
        for line in ["Find a hotel", "Find a train in the background"] {
            hear(&mut s, line, true, seat.grant(line), &seat.output)
        }
        assert!(stop(words, &mut s));
        assert_eq!(s.tasks[1].record.state, TaskState::Stopped);
        assert_eq!(s.tasks[0].watching, words == "Stopp das");
    }
    assert!(!stop("Nicht anhalten", &mut Session::default()));
}

#[test]
fn keep_the_answer_card_through_a_scroll_but_release_it_before_a_question() {
    let seat = Seat {
        output: "one".into(),
        window: Some(5),
        hands: true,
    };
    let mut s = Session {
        previous_output: Some("one".into()),
        ..Session::default()
    };
    let words = "Scroll down and tell me about these birds.";
    hear(&mut s, words, true, seat.grant(words), "one");
    assert!(wait_for_answer(&s, "one", words));
    assert!(!wait_for_answer(&s, "other", words));
    let t = s.tasks.back_mut().unwrap();
    t.pending = Some(Pending::Sent(1, "scroll".into()));
    t.last_change = Some(Step::Scroll {
        at: Point { x: 1., y: 1. },
        steps: 5,
    });
    assert!(waiting_for_card(t));
    t.pending = Some(Pending::Ask(2));
    assert!(!waiting_for_card(t));
    t.pending = Some(Pending::Review(
        2,
        Step::Press {
            key: "Enter".into(),
        },
    ));
    assert!(!waiting_for_card(t));
}

#[tokio::test]
async fn deleted_tasks_do_not_come_back_from_either_side() {
    use rustix::net::{sendmsg, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};
    use std::{io::Read, os::fd::AsFd};

    fn packet(msg: &ToHelper) -> Vec<u8> {
        let text = serde_json::to_vec(msg).unwrap();
        [&(text.len() as u32).to_be_bytes()[..], &text].concat()
    }
    // What Core gets to keep at the end.
    async fn kept(forget: &[bool]) -> u32 {
        let seat = Seat {
            output: "one".into(),
            window: None,
            hands: true,
        };
        let config = VoiceConfig {
            base_url: "http://127.0.0.1:9/v1".into(),
            model: "none".into(),
            ..Default::default()
        };
        let mut old = Session::default();
        old.select_recipient(recipient(&config));
        let words = "Find a hotel in London";
        hear(&mut old, words, true, seat.grant(words), &seat.output);
        old.stop();
        assert!(!old.tasks.is_empty());
        let file = old.checkpoint().unwrap();
        let bytes = file.metadata().unwrap().len() as u32;

        let (core, voice) = std::os::unix::net::UnixStream::pair().unwrap();
        voice.set_nonblocking(true).unwrap();
        let (tx, rx) = mpsc::channel(4);
        let voice = UnixStream::from_std(voice).unwrap();
        let task = tokio::spawn(serve(voice, rx, Arc::default()));
        let mut space = [std::mem::MaybeUninit::uninit(); 64];
        let mut control = SendAncillaryBuffer::new(&mut space);
        let fds = [file.as_fd()];
        assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
        let first = packet(&ToHelper::Kept { bytes });
        let sent = [std::io::IoSlice::new(&first)];
        sendmsg(&core, &sent, &mut control, SendFlags::empty()).unwrap();
        // Before the first request, and after one.
        for (at, forget) in forget.iter().enumerate() {
            if *forget {
                let mut core = &core;
                std::io::Write::write_all(&mut core, &packet(&ToHelper::Forget {})).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            if at == 0 {
                tx.send(Input::Begin(config.clone())).await.unwrap();
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
        tx.send(Input::End).await.unwrap();
        let size = tokio::task::spawn_blocking(move || {
            let mut core = core;
            core.set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            loop {
                let mut size = [0; 4];
                core.read_exact(&mut size).unwrap();
                let mut text = vec![0; u32::from_be_bytes(size) as usize];
                core.read_exact(&mut text).unwrap();
                if let Ok(ToCore::Keep { bytes }) = serde_json::from_slice(&text) {
                    return bytes;
                }
            }
        })
        .await
        .unwrap();
        task.abort();
        size
    }
    assert!(kept(&[false, false]).await > 0);
    assert_eq!(kept(&[true, false]).await, 0);
    assert_eq!(kept(&[false, true]).await, 0);
}

#[cfg(test)]
#[test]
fn claude_works_on_the_screen_only_if_it_may_and_with_its_own_history() {
    let local = VoiceConfig {
        base_url: "http://127.0.0.1:9/v1".into(),
        model: "none".into(),
        ..Default::default()
    };
    let chatgpt = VoiceConfig {
        source: Source::Chatgpt,
        profile_id: Some("a".repeat(32)),
        chatgpt_model: "luna".into(),
        ..Default::default()
    };
    let claude = VoiceConfig {
        source: Source::Chatgpt,
        claude_model: Some("claude-haiku-5-5".into()),
        ..Default::default()
    };
    let with_screen = |config: &VoiceConfig| {
        let config = VoiceConfig {
            claude_screen: Some("claude-opus-5-5".into()),
            ..config.clone()
        };
        config.for_screen()
    };
    for config in [&local, &chatgpt, &claude] {
        let work = with_screen(config);
        assert_eq!(recipient(&work), "claude");
        assert!(client(&work).is_some() && work.source != Source::Local);
    }
    // Claude answers, and the switch for the screen is off.
    assert!(client(&claude.clone().for_screen()).is_none());
    assert_ne!(recipient(&claude.for_screen()), "claude");
    for other in [&local, &chatgpt] {
        assert_eq!(recipient(&other.clone().for_screen()), recipient(other));
        let seat = Seat {
            output: "one".into(),
            window: None,
            hands: true,
        };
        for (from, to) in [
            (recipient(other), recipient(&with_screen(other))),
            (recipient(&with_screen(other)), recipient(other)),
        ] {
            let mut s = Session::default();
            s.select_recipient(from);
            let words = "Find a hotel in London";
            hear(&mut s, words, true, seat.grant(words), &seat.output);
            assert!(!s.tasks.is_empty() || !s.finals.is_empty());
            s.select_recipient(to);
            assert!(s.tasks.is_empty() && s.finals.is_empty());
        }
    }
}

#[cfg(test)]
#[test]
fn only_words_about_the_screen_skip_the_model_that_answers() {
    let mut s = Session::default();
    for words in [
        "What does a positive HIV test mean?",
        "What is the capital of France?",
        "Who is on the moon?",
        "What is on page five of the contract?",
        "How do I take notes on my screen?",
        "Find me a synonym for happy.",
        "What about Edinburgh?",
        "Is there a cheaper one?",
        "Go on.",
        "Show me.",
        "Edinburgh instead.",
        "Write a letter to my landlord.",
        "Read me a story.",
        "Where is Scotland?",
        "Zoom is down, what can I use?",
        "Book me a table for two.",
    ] {
        assert_eq!(whose(&s, words, "one"), Whose::Unsure, "{words}");
    }
    let plain = [
        "What is this?",
        "Read the text on the screen.",
        "Scroll down.",
        "Click the second link.",
        "Could you circle the price?",
        "Search for a hotel in Leeds.",
        "Find me a train in the background.",
        "What did you find?",
        "Can you see T3 Code?",
        "Did he see my screen?",
        "What do you see?",
    ];
    for words in plain {
        assert_eq!(whose(&s, words, "one"), Whose::Screen, "{words}");
    }
    for words in ["Stop.", "Forget everything.", "What are you doing?"] {
        assert_eq!(whose(&s, words, "one"), Whose::Host, "{words}");
    }
    // The answer to "Should I point at it?" belongs to who asked.
    s.out.offer = Some("Buy now".into());
    for (words, who) in [
        ("Yes, please.", Whose::Screen),
        ("Please do.", Whose::Screen),
        ("No, thanks.", Whose::Host),
        ("What is the capital of France?", Whose::Unsure),
    ] {
        assert_eq!(whose(&s, words, "one"), who, "{words}");
    }
    s.go_on();
    assert!(s.out.offer.is_none(), "a desktop command ends the offer");
    s.out.offer = Some("Buy now".into());
    s.clear();
    assert!(s.out.offer.is_none());
    assert_ne!(whose(&s, "Yes, please.", "one"), Whose::Screen);
    // These change work that runs, and say nothing new once it has ended.
    let seat = Seat {
        output: "one".into(),
        window: None,
        hands: true,
    };
    let words = "Find a hotel in London";
    hear(&mut s, words, true, seat.grant(words), "one");
    for live in [true, false] {
        for words in ["Edinburgh instead.", "Go on.", "The cheaper one."] {
            let found = whose(&s, words, "one");
            assert_eq!(found == Whose::Screen, live, "{words}");
        }
        assert_eq!(whose(&s, "Show me.", "one"), Whose::Screen);
        let words = "What is the capital of France?";
        assert_eq!(whose(&s, words, "one"), Whose::Unsure);
        s.tasks[0].stop(&mut s.out, TaskState::Done);
    }
}

/// Each changed guess would be one more paid request.
#[cfg(test)]
#[test]
fn unfinished_words_start_nothing_for_claude() {
    let seat = Seat {
        output: "one".into(),
        window: Some(1),
        hands: true,
    };
    for final_only in [false, true] {
        let mut s = Session {
            // An earlier task has shown this screen, so a guess may look at it.
            seen_output: Some("one".into()),
            ..Session::default()
        };
        s.out.final_only = final_only;
        let mut started = 0;
        for words in [
            "Find a hotel in",
            "Find a lawyer in the background",
            "What is this",
            "Book me a table",
            "Read the article title",
        ] {
            hear(&mut s, words, false, seat.grant(words), "one");
            // The status always comes last.
            started += s.drain().len() - 1 + s.tasks.len();
        }
        assert_eq!(started == 0, final_only);
        let words = "Find a hotel in Leeds";
        hear(&mut s, words, true, seat.grant(words), "one");
        assert!(s.tasks.iter().any(|t| t.record.words == [words]));
    }
}
