//! What Voice remembers between requests, logins and updates. One small file
//! that only the user can read. Core and Settings change it with this code and
//! under one lock, so a request that ends while the user deletes something
//! cannot bring it back.
//!
//! The memory holds words. It has no place for a consent, a confirmation or a
//! running task, so none of them can come back from it.
use crate::{recall, valid_text_char as valid, MAX_EARLIER, MAX_EARLIER_BYTES};
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

pub const VERSION: u32 = 1;
pub const MAX_FACTS: usize = 100;
const MAX_REQUESTS: usize = 400;
pub const MAX_FACT_BYTES: usize = 300;
const MAX_FILE: usize = 512 * 1024;
/// How many facts can go along with a request.
pub const MAX_KNOWN: usize = 5;
/// A longer pause starts a new conversation. Seconds, like every time in this
/// file except `cleared` and what [`clock`] returns.
pub const PAUSE: u64 = 10 * 60;
const DAY: u64 = 24 * 60 * 60;

/// JavaScript reads the file too, and has no larger whole numbers.
const MAX_NUMBER: u64 = 1 << 53;

/// Milliseconds since 1970, only for [`Memory::clear`], [`Memory::cleared_since`],
/// [`Memory::taken`] and [`Memory::give_back`]. A `now` is in seconds.
pub fn clock() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// The kind of model that answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    Chatgpt,
    Claude,
    Local,
}

impl By {
    /// What the user said to one service never goes to another one, and what
    /// they said to a model on this computer never goes to a service.
    pub fn may_go_to(self, reader: By) -> bool {
        self == reader || reader == By::Local
    }
}

/// How the file names who answered. A Workspace from before Claude calls a
/// file with another name damaged and starts again. So Claude is "local" with
/// a mark that it skips, and "local" never goes to ChatGPT there either. When
/// that version writes the file the mark is gone, and then Claude does not get
/// the entry any more.
mod label {
    use super::By;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    enum Name {
        Chatgpt,
        Local,
    }

    #[derive(Serialize, Deserialize)]
    struct Label {
        by: Option<Name>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        claude: bool,
    }

    pub fn serialize<S: Serializer>(by: &Option<By>, s: S) -> Result<S::Ok, S::Error> {
        Label {
            by: by.map(|by| match by {
                By::Chatgpt => Name::Chatgpt,
                By::Claude | By::Local => Name::Local,
            }),
            claude: *by == Some(By::Claude),
        }
        .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<By>, D::Error> {
        let Label { by, claude } = Label::deserialize(d)?;
        Ok(by.map(|by| match by {
            Name::Chatgpt => By::Chatgpt,
            Name::Local if claude => By::Claude,
            Name::Local => By::Local,
        }))
    }

    /// A fact always has one.
    pub mod known {
        use super::{By, Deserializer, Serializer};

        pub fn serialize<S: Serializer>(by: &By, s: S) -> Result<S::Ok, S::Error> {
            super::serialize(&Some(*by), s)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<By, D::Error> {
            super::deserialize(d)?.ok_or_else(|| serde::de::Error::missing_field("by"))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fact {
    pub id: u64,
    pub when: u64,
    pub text: String,
    /// The model that was chosen when the user said it.
    #[serde(flatten, with = "label::known")]
    pub by: By,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub when: u64,
    pub request: String,
    pub answer: String,
    /// None if Workspace answered it itself. No model ever gets those.
    #[serde(flatten, with = "label")]
    pub by: Option<By>,
}

/// The place of a request that was not saved.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Skipped {
    id: u64,
    when: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    version: u32,
    last_id: u64,
    /// When the user deleted everything, in milliseconds.
    #[serde(default)]
    cleared: u64,
    #[serde(default)]
    skipped: Option<Skipped>,
    pub facts: Vec<Fact>,
    pub requests: Vec<Request>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kept {
    New,
    /// The same fact was there before.
    Known,
    /// It says something else about the same thing.
    Instead(String),
    /// There is no room for another one.
    Full,
}

/// What "that" and "again" mean.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Last {
    Nothing,
    /// The last request is not here, so nothing older may take its place.
    NotSaved,
    /// Too long ago to be meant without a name.
    Old(String),
    Recent(String),
}

/// What the user just deleted, so that they can take it back. It never gets
/// into the file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Taken {
    facts: Vec<Fact>,
    requests: Vec<Request>,
    /// In milliseconds.
    when: u64,
    /// The place of the last request, after and before "forget that".
    skipped: Option<(Option<Skipped>, Option<Skipped>)>,
}

/// What goes to a model with a request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Context {
    pub facts: Vec<String>,
    pub earlier: Vec<(String, String)>,
}

fn cut(text: &str) -> String {
    let mut end = text.len().min(MAX_EARLIER_BYTES);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].chars().filter(|c| valid(*c)).collect()
}

impl Memory {
    fn id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    pub fn add(&mut self, now: u64, request: &str, answer: &str, by: Option<By>) {
        let id = self.id();
        self.requests.push(Request {
            id,
            when: now,
            request: cut(request),
            answer: cut(answer),
            by: by.filter(|_| !answer.trim().is_empty()),
        });
        let extra = self.requests.len().saturating_sub(MAX_REQUESTS);
        self.requests.drain(..extra);
    }

    /// The user said something that is not saved here, such as a password.
    pub fn skip(&mut self, now: u64) {
        let id = self.id();
        self.skipped = Some(Skipped { id, when: now });
    }

    /// Whether the user deleted everything after this time. What they said
    /// before must not come back, however late its answer is.
    pub fn cleared_since(&self, then: u64, clock: u64) -> bool {
        // A time in the future is from a wrong clock.
        then < self.cleared && self.cleared <= clock
    }

    pub fn remember(&mut self, now: u64, text: &str, by: By) -> Kept {
        let same = |f: &Fact| recall::words(&f.text) == recall::words(text);
        if let Some(at) = self.facts.iter().position(same) {
            // "Forget that" is about what the user said last.
            let id = self.id();
            let fact = &mut self.facts[at];
            (fact.id, fact.when) = (id, now);
            // Said to this service now, so it may know. The fact has room for
            // one of them, and that is the last one.
            if by != By::Local {
                fact.by = by;
            }
            return Kept::Known;
        }
        let old = self.facts.iter().position(|f| replaces(&f.text, text));
        let old = old.map(|at| self.facts.remove(at).text);
        if self.facts.len() >= MAX_FACTS {
            return Kept::Full;
        }
        let id = self.id();
        self.facts.push(Fact {
            id,
            when: now,
            text: text.into(),
            by,
        });
        old.map_or(Kept::New, Kept::Instead)
    }

    /// Remove what came last. Without `any_age` it must be from the last few
    /// minutes. `Recent` has the words that are gone now.
    pub fn forget_last(&mut self, now: u64, any_age: bool) -> Last {
        let fact = self.facts.iter().max_by_key(|f| f.id);
        let request = self.requests.last();
        let (id, when, text) = match (fact, request) {
            (Some(f), r) if Some(f.id) > r.map(|r| r.id) => (f.id, f.when, &f.text),
            (_, Some(r)) => (r.id, r.when, &r.request),
            _ => (0, 0, &String::new()),
        };
        let text = text.clone();
        if self.skipped.is_some_and(|s| s.id > id) {
            Last::NotSaved
        } else if id == 0 {
            Last::Nothing
        } else if !any_age && now.saturating_sub(when) > PAUSE {
            Last::Old(text)
        } else {
            self.remove(id);
            Last::Recent(text)
        }
    }

    /// Remove everything about these words, and return what it was.
    /// `answers` also looks at what came back for a request.
    pub fn forget(&mut self, about: &str, answers: bool) -> Vec<String> {
        let wanted = topics(about);
        let mut gone = vec![];
        if wanted.is_empty() {
            return gone;
        }
        let mut hit = |text: &str, answer: &str| {
            let hit = hits(&wanted, &[text, answer]) == wanted.len();
            if hit {
                gone.push(text.to_owned());
            }
            hit
        };
        self.facts.retain(|f| !hit(&f.text, ""));
        self.requests
            .retain(|r| !hit(&r.request, if answers { &r.answer } else { "" }));
        gone
    }

    /// What is here and not in `after`. `last` is for "forget that".
    pub fn taken(&self, after: &Self, last: bool, clock: u64) -> Option<Taken> {
        let facts = self.facts.iter();
        let facts = facts.filter(|f| !after.facts.iter().any(|a| a.id == f.id));
        let requests = self.requests.iter();
        let requests = requests.filter(|r| !after.requests.iter().any(|a| a.id == r.id));
        let taken = Taken {
            facts: facts.cloned().collect(),
            requests: requests.cloned().collect(),
            when: clock,
            skipped: last.then_some((after.skipped, self.skipped)),
        };
        (!taken.facts.is_empty() || !taken.requests.is_empty()).then_some(taken)
    }

    /// Undo. False if the user has deleted everything since then, or if there
    /// is no room any more.
    pub fn give_back(&mut self, taken: &Taken, clock: u64) -> bool {
        // A new file after a damaged one counts from the start, so a number
        // can belong to something else by now.
        let facts = self.facts.iter().map(|f| f.id);
        let mut ids = facts.chain(self.requests.iter().map(|r| r.id));
        let used = ids.any(|id| {
            taken.facts.iter().any(|f| f.id == id) || taken.requests.iter().any(|r| r.id == id)
        });
        if used
            || self.cleared_since(taken.when, clock)
            || self.facts.len() + taken.facts.len() > MAX_FACTS
            || self.requests.len() + taken.requests.len() > MAX_REQUESTS
        {
            return false;
        }
        self.facts.extend_from_slice(&taken.facts);
        self.requests.extend_from_slice(&taken.requests);
        self.facts.sort_by_key(|f| f.id);
        self.requests.sort_by_key(|r| r.id);
        let ids = self.facts.iter().map(|f| f.id);
        let ids = ids.chain(self.requests.iter().map(|r| r.id));
        self.last_id = ids.max().unwrap_or(0).max(self.last_id);
        // Nothing came after "forget that", so it is as if nobody had said it.
        if let Some((_, before)) = taken.skipped.filter(|s| s.0 == self.skipped) {
            self.skipped = before;
        }
        true
    }

    /// True if there was an entry with this number.
    pub fn remove(&mut self, id: u64) -> bool {
        let before = self.facts.len() + self.requests.len();
        self.facts.retain(|f| f.id != id);
        self.requests.retain(|r| r.id != id);
        before != self.facts.len() + self.requests.len()
    }

    /// Numbers are not used again, so a late click cannot delete a new entry.
    pub fn clear(&mut self, clock: u64) {
        self.facts.clear();
        self.requests.clear();
        self.skipped = None;
        self.cleared = clock;
    }

    /// Drop requests that are older than the user wants.
    pub fn prune(&mut self, now: u64, days: u16) -> bool {
        let before = self.requests.len();
        let oldest = now.saturating_sub(u64::from(days) * DAY);
        self.requests.retain(|r| r.when >= oldest);
        before != self.requests.len()
    }

    pub fn last_request(&self, now: u64) -> Last {
        match (self.requests.last(), self.skipped) {
            (None, None) => Last::Nothing,
            (None, _) => Last::NotSaved,
            (Some(r), Some(s)) if s.id > r.id => Last::NotSaved,
            (Some(r), _) if now.saturating_sub(r.when) > PAUSE => Last::Old(r.request.clone()),
            (Some(r), _) => Last::Recent(r.request.clone()),
        }
    }

    /// Requests in this time about these words, oldest first.
    pub fn asked(&self, from: u64, until: u64, about: Option<&str>) -> Vec<&Request> {
        let wanted = about.map(topics);
        // Words that name nothing fit no request.
        if wanted.as_ref().is_some_and(Vec::is_empty) {
            return vec![];
        }
        let wanted = wanted.unwrap_or_default();
        self.requests
            .iter()
            .filter(|r| (from..until).contains(&r.when))
            .filter(|r| hits(&wanted, &[&r.request, &r.answer]) == wanted.len())
            .collect()
    }

    /// The requests of the conversation that still goes on at this time.
    fn running(&self, now: u64) -> &[Request] {
        let mut next = now;
        let recent = |r: &&Request| {
            let near = next.saturating_sub(r.when) <= PAUSE;
            next = r.when;
            near
        };
        let count = self.requests.iter().rev().take_while(recent).count();
        &self.requests[self.requests.len() - count..]
    }

    /// The last answer of the conversation that still goes on.
    pub fn last_answer(&self, now: u64) -> Option<&str> {
        self.running(now).last().map(|r| r.answer.as_str())
    }

    /// Whether a short reply can be about an answer of this model.
    pub fn goes_on(&self, now: u64, reader: By) -> bool {
        self.running(now)
            .iter()
            .any(|r| r.by.is_some_and(|by| by.may_go_to(reader)))
    }

    /// Only what fits this request, and only what this model may see.
    pub fn context(&self, request: &str, now: u64, reader: By) -> Context {
        let wanted = topics(request);
        let allowed = |r: &&Request| r.by.is_some_and(|by| by.may_go_to(reader));
        let running = self.running(now);
        let old = &self.requests[..self.requests.len() - running.len()];
        let mut found: Vec<_> = old
            .iter()
            .filter(allowed)
            .map(|r| (hits(&wanted, &[&r.request, &r.answer]), r))
            .filter(|(n, _)| *n > 0 && 2 * n >= wanted.len())
            .collect();
        found.sort_by_key(|(n, r)| std::cmp::Reverse((*n, r.when)));
        found.truncate(2);
        let mut earlier: Vec<_> = found.into_iter().map(|(_, r)| r).collect();
        // "Close this window" needs nothing from before, and small models
        // then answer the old question again instead of acting.
        let leans = crate::commands::question(request) || leans(request);
        let running: Vec<_> = running
            .iter()
            .filter(allowed)
            .filter(|r| leans || hits(&wanted, &[&r.request, &r.answer]) > 0)
            .collect();
        if earlier.is_empty() && running.is_empty() && refers(request) {
            earlier.extend(old.iter().rev().filter(allowed).take(2));
        }
        let room = MAX_EARLIER - earlier.len();
        earlier.extend(&running[running.len().saturating_sub(room)..]);
        earlier.sort_by_key(|r| r.id);

        let personal = recall::words(request).iter().any(|w| {
            let w = w.split('\'').next().unwrap_or_default();
            matches!(
                w,
                "i" | "my" | "mine" | "we" | "our" | "ich" | "mir" | "mich" | "wir"
            ) || w.starts_with("mein")
                || w.starts_with("unser")
        });
        let mut facts: Vec<_> = self
            .facts
            .iter()
            .filter(|f| f.by.may_go_to(reader))
            .map(|f| (hits(&wanted, &[&f.text]), f))
            .filter(|(n, _)| personal || *n > 0)
            .collect();
        facts.sort_by_key(|(n, f)| std::cmp::Reverse((*n, f.id)));
        facts.truncate(MAX_KNOWN);
        Context {
            facts: facts.into_iter().map(|(_, f)| f.text.clone()).collect(),
            earlier: earlier
                .into_iter()
                .map(|r| (r.request.clone(), r.answer.clone()))
                .collect(),
        }
    }

    /// Check a file that another version or a broken disk may have written.
    fn is_sound(&self) -> bool {
        let text = |t: &str, limit| t.len() <= limit && t.chars().all(valid);
        let times = self.facts.iter().map(|f| f.when);
        let times = times.chain(self.requests.iter().map(|r| r.when));
        let mut numbers = times.chain([self.last_id, self.cleared]);
        self.facts.len() <= MAX_FACTS
            && self.requests.len() <= MAX_REQUESTS
            && numbers.all(|n| n <= MAX_NUMBER)
            && self.skipped.is_none_or(|s| s.id <= self.last_id)
            && self.facts.iter().all(|f| {
                f.id <= self.last_id && !f.text.trim().is_empty() && text(&f.text, MAX_FACT_BYTES)
            })
            && self.requests.iter().all(|r| {
                r.id <= self.last_id
                    && !r.request.trim().is_empty()
                    && text(&r.request, MAX_EARLIER_BYTES)
                    && text(&r.answer, MAX_EARLIER_BYTES)
            })
    }
}

/// "My work calendar" of "my work calendar is the blue one".
fn subject(text: &str) -> Option<Vec<String>> {
    let words = recall::words(text);
    let at = words
        .iter()
        .position(|w| matches!(w.as_str(), "is" | "are" | "ist" | "sind"))?;
    // "There is ..." and "it is ..." say nothing about what it is.
    let known = words[..at].iter().any(|w| !common(w));
    known.then(|| words[..at].to_vec())
}

/// Whether the new fact can only be true instead of the old one. A sister can
/// have a name and an allergy, so the same subject alone is not enough.
fn replaces(old: &str, new: &str) -> bool {
    let (Some(about), Some(before)) = (subject(new), subject(old)) else {
        return false;
    };
    if about != before {
        return false;
    }
    // "My sister's name" and "my favourite colour" have one value.
    let one = about.last().is_some_and(|w| {
        matches!(
            w.as_str(),
            "name"
                | "birthday"
                | "address"
                | "email"
                | "size"
                | "age"
                | "colour"
                | "color"
                | "geburtstag"
                | "adresse"
                | "größe"
                | "alter"
                | "farbe"
        )
    }) || about
        .iter()
        .any(|w| matches!(w.as_str(), "favourite" | "favorite") || w.starts_with("liebling"));
    // "... is the blue one" and "... is called Anna"
    let shape = |text: &str| {
        let value = recall::words(text).split_off(about.len() + 1);
        match (
            value.first().map(String::as_str),
            value.last().map(String::as_str),
        ) {
            (Some("the"), Some("one")) if value.len() <= 4 => 1,
            (Some("called" | "named"), _) => 2,
            _ => 0,
        }
    };
    one || shape(old) != 0 && shape(old) == shape(new)
}

/// The words that say what a sentence is about, without their endings.
fn topics(text: &str) -> Vec<String> {
    let mut topics: Vec<_> = text
        .split_whitespace()
        .flat_map(|own| {
            let words = recall::words(own);
            words.into_iter().filter_map(|w| topic(&w, acronym(own)))
        })
        .collect();
    topics.sort();
    topics.dedup();
    topics
}

/// How many of these topics the texts have. The main thread calls this for
/// every saved request, so it looks closely at very few words.
fn hits(wanted: &[String], texts: &[&str]) -> usize {
    let mut found = vec![false; wanted.len()];
    for word in texts.iter().flat_map(|t| t.split_whitespace()) {
        let word = word.trim_matches(|c: char| !c.is_alphanumeric());
        let first = word.chars().next().and_then(|c| c.to_lowercase().next());
        let mut left = wanted.iter().zip(&found);
        if !left.any(|(w, found)| !found && w.chars().next() == first) {
            continue;
        }
        let acronym = acronym(word);
        for word in recall::words(word) {
            let word = start(&word);
            let stem = stem(word);
            if let Ok(at) = wanted.binary_search_by(|w| w.as_str().cmp(&stem)) {
                found[at] = found[at] || acronym || !common(word);
            }
        }
    }
    found.iter().filter(|f| **f).count()
}

fn topic(word: &str, acronym: bool) -> Option<String> {
    let word = start(word);
    (acronym || !common(word)).then(|| stem(word).into())
}

/// "US" and "IT", which are common words in small letters.
fn acronym(own: &str) -> bool {
    let own = own.trim_matches(|c: char| !c.is_alphanumeric());
    own.len() > 1 && own.chars().all(|c| c.is_ascii_uppercase())
}

/// "Ada" of "ada's".
fn start(word: &str) -> &str {
    word.split('\'').next().unwrap_or_default()
}

/// The same for "cities" and "city", and for "hotels" and "hotel".
fn stem(word: &str) -> Cow<'_, str> {
    match (word.strip_suffix("ies"), word.strip_suffix('s')) {
        (Some(w), _) if w.len() > 2 => format!("{w}y").into(),
        (_, Some(w)) if w.len() > 2 && !w.ends_with('s') => w.into(),
        _ => word.into(),
    }
}

pub(crate) fn common(word: &str) -> bool {
    const COMMON: &str = " the a an and or but for with from about into over than then there here \
        this that these those what when where which who whom whose why how was were are is be been \
        will would can could should shall may might must did does do done has have had not you your \
        yours his her him she they them their its our ours some any all more most much many very \
        just also only even still again earlier before last first next other another one ones two \
        continue tell give show find make get let want need know think please say said ask asked \
        today yesterday tomorrow now thing things something way like good best better kind people \
        und oder aber für mit von über der die das ein eine einen dem den des ist sind war was wer \
        wie wann warum welche welcher nicht auch noch nur mehr sehr bitte \
        ah am as at be by do eh go he hi hm if in is it me mm mr ms my no of oh ok on or so to uh um \
        up us vs we ab an da du er es im ja na ob wo zu ";
    let number = word.len() < 3 && word.bytes().all(|b| b.is_ascii_digit());
    word.len() < 2 || number || COMMON.contains(&format!(" {word} "))
}

/// "Make it shorter" is about the answer before it.
fn leans(text: &str) -> bool {
    refers(text)
        || recall::words(text).iter().any(|w| {
            matches!(
                start(w),
                "it" | "its"
                    | "that"
                    | "these"
                    | "those"
                    | "them"
                    | "they"
                    | "their"
                    | "one"
                    | "ones"
                    | "he"
                    | "him"
                    | "his"
                    | "she"
                    | "her"
                    | "there"
                    | "same"
                    | "both"
                    | "again"
                    | "more"
                    | "less"
                    | "else"
                    | "es"
                    | "das"
                    | "davon"
                    | "dazu"
                    | "dort"
            )
        })
}

/// "The other one" and "what about trains?" mean nothing without the answer
/// before them, however long ago that was.
fn refers(text: &str) -> bool {
    let line = format!(" {} ", recall::words(text).join(" "));
    line.split_whitespace().count() <= 12
        && [
            " other one ",
            " another one ",
            " next one ",
            " first one ",
            " second one ",
            " third one ",
            " last one ",
            " cheaper one ",
            " cheapest one ",
            " cheaper ",
            " cheapest ",
            " tell me more ",
            " continue ",
            " go on ",
            " earlier ",
            " last time ",
            " yesterday ",
            " this morning ",
            " you said ",
            " you told me ",
            " i asked ",
            " we talked ",
            " shorter ",
            " longer ",
            " instead ",
            " what about ",
            " how about ",
            " das andere ",
            " die andere ",
            " weiter ",
            " vorhin ",
            " gestern ",
        ]
        .iter()
        .any(|w| line.contains(w))
        || line.starts_with(" and ")
        || line.starts_with(" und ")
}

/// Where the memory is.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    /// Also when there is no file yet.
    Fine,
    /// The old file was damaged. A copy of it is next to the new one.
    Damaged,
}

impl Store {
    /// None without a home folder.
    pub fn home() -> Option<Self> {
        let folder = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
        };
        let state =
            folder("XDG_STATE_HOME").or_else(|| Some(folder("HOME")?.join(".local/state")))?;
        Some(Self::at(state.join("workspace/voice-memory")))
    }

    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join("memory.json")
    }

    fn damaged(&self) -> PathBuf {
        self.dir.join("damaged.json")
    }

    fn open(options: &mut OpenOptions, path: &std::path::Path) -> io::Result<File> {
        // O_NOFOLLOW and O_NONBLOCK. A link or a pipe here is not ours.
        const ARM: bool = cfg!(any(target_arch = "aarch64", target_arch = "arm"));
        const NOFOLLOW: i32 = if ARM { 0o100_000 } else { 0o400_000 };
        let file = options
            .custom_flags(NOFOLLOW | 0o4_000)
            .mode(0o600)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(file)
    }

    fn lock(&self) -> io::Result<File> {
        if let Some(parent) = self.dir.parent() {
            fs::create_dir_all(parent)?;
        }
        match DirBuilder::new().mode(0o700).create(&self.dir) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let dir = fs::symlink_metadata(&self.dir)?;
        if !dir.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        if dir.mode() & 0o077 != 0 {
            fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))?;
        }
        let lock = Self::open(
            OpenOptions::new().write(true).create(true).truncate(false),
            &self.dir.join("lock"),
        )?;
        lock.lock()?;
        Ok(lock)
    }

    /// What the file says. None means that it is damaged.
    fn read(&self) -> io::Result<Option<Memory>> {
        let mut file = match Self::open(OpenOptions::new().read(true), &self.path()) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                return Ok(Some(Memory::default()));
            }
            file => file?,
        };
        let mut text = vec![];
        (&mut file)
            .take(2 * MAX_FILE as u64 + 1)
            .read_to_end(&mut text)?;
        #[derive(Deserialize)]
        struct Version {
            version: u32,
        }
        match serde_json::from_slice::<Version>(&text) {
            // A newer Workspace wrote this. Leave it for that one.
            Ok(v) if v.version > VERSION => Err(io::ErrorKind::Unsupported.into()),
            Ok(_) => Ok(serde_json::from_slice(&text)
                .ok()
                .filter(Memory::is_sound)
                .filter(|_| text.len() <= 2 * MAX_FILE)),
            Err(_) => Ok(None),
        }
    }

    /// Read without the lock. The file is always complete, because a new one
    /// replaces it in one step.
    pub fn load(&self) -> io::Result<Memory> {
        Ok(self.read()?.unwrap_or_default())
    }

    /// Change the memory and write it. Nothing is written if it stays the same.
    /// An error means that the file is as it was.
    pub fn change<T>(
        &self,
        change: impl FnOnce(&mut Memory) -> T,
    ) -> io::Result<(Memory, T, State)> {
        let _lock = self.lock()?;
        let read = self.read()?;
        let state = if read.is_some() {
            State::Fine
        } else {
            State::Damaged
        };
        let old = read.unwrap_or_default();
        let mut new = old.clone();
        let result = change(&mut new);
        // `read` would take a file like this for damaged.
        if new != old && !new.is_sound() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if state == State::Damaged {
            fs::rename(self.path(), self.damaged())?;
            fs::set_permissions(self.damaged(), fs::Permissions::from_mode(0o600))?;
        }
        if new != old {
            if let Err(e) = self.write(&mut new) {
                if state == State::Damaged {
                    fs::rename(self.damaged(), self.path())?;
                }
                return Err(e);
            }
        }
        Ok((new, result, state))
    }

    /// How many facts and requests there are. None if there is something that
    /// nobody can count, such as a damaged file.
    pub fn count(&self) -> io::Result<Option<(usize, usize)>> {
        if self.has_damaged_copy() {
            return Ok(None);
        }
        match self.read() {
            Ok(memory) => Ok(memory.map(|m| (m.facts.len(), m.requests.len()))),
            Err(e) if e.kind() == io::ErrorKind::Unsupported => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn has_damaged_copy(&self) -> bool {
        fs::symlink_metadata(self.damaged()).is_ok()
    }

    /// Remove everything, also the copy of a damaged file.
    pub fn clear(&self) -> io::Result<Memory> {
        // A file of a newer version must go too, if the user says so.
        let _lock = self.lock()?;
        for path in [self.damaged(), self.dir.join("new.json")] {
            match fs::remove_file(path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        let mut memory = self.read().ok().flatten().unwrap_or_default();
        memory.clear(clock());
        if self.write(&mut memory).is_err() {
            // A full disk has no room for an empty file, but this still works.
            fs::remove_file(self.path())?;
            let _ = fs::remove_file(self.dir.join("new.json"));
        }
        Ok(memory)
    }

    /// Remove requests and a damaged copy that are too old. `now` is in seconds.
    pub fn prune(&self, now: u64, days: u16) -> io::Result<()> {
        let damaged = self.damaged();
        if self.has_damaged_copy() {
            // `change` can put a new copy there.
            let _lock = self.lock()?;
            if let Ok(copy) = fs::symlink_metadata(&damaged) {
                if now.saturating_sub(copy.ctime().max(0) as u64) > u64::from(days) * DAY {
                    fs::remove_file(damaged)?;
                }
            }
        }
        if self.load()?.prune(now, days) {
            self.change(|m| m.prune(now, days))?;
        }
        Ok(())
    }

    fn write(&self, memory: &mut Memory) -> io::Result<()> {
        memory.version = VERSION;
        let mut text = serde_json::to_vec(memory)?;
        while text.len() > MAX_FILE && !memory.requests.is_empty() {
            let quarter = memory.requests.len().div_ceil(4);
            memory.requests.drain(..quarter);
            text = serde_json::to_vec(memory)?;
        }
        let new = self.dir.join("new.json");
        match fs::remove_file(&new) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = Self::open(OpenOptions::new().write(true).create_new(true), &new)?;
        file.write_all(&text)?;
        file.sync_all()?;
        fs::rename(&new, self.path())?;
        File::open(&self.dir)?.sync_all()
    }
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
