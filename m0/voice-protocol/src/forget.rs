//! Sentences that ask to forget or delete something. One named thing goes at
//! once, because the card names it and can bring it back. Before everything
//! goes, Voice asks. This list can be short: a sentence that it does not know
//! goes to a model, and `claim` takes care of what the model says.
use crate::recall::{own, Recall, Word};

/// Words before "forget" that only make it polite.
const LEAD: &str =
    " please ok okay hey also so no wait actually well sorry now just kindly then thanks oh uh um \
    can could would will should must may might you i i'd i'll want need like to we workspace go \
    ahead and make sure yes yeah yep ja alright let's us get thank think told said asked bitte du kannst könntest würdest sollst ich will \
    möchte dass mal jetzt doch ";
/// One of these turns "you forget everything" into a request.
const WISH: &str = " please can could would will should must may want need like bitte kannst \
    könntest würdest sollst möchte ";
const POLITE: &str = " please bitte thanks danke now jetzt again wieder mal doch okay ok \
    workspace immediately sofort completely right away forever ";
/// "Everything I ever told you" before "about hotels".
const HEAD: &str = " everything all of what that i i've you you've have ever just said asked told \
    talked to know remember remembered saved stored learned we we've my our the question questions \
    thing things stuff anything \
    request requests fact facts last alles was ich dir dich du habe hab hast meine die frage \
    fragen wir ";
const QUESTION: &str = " what what's which who when where why how is are was were did does do has \
    have wie wer wo wann warum welche welcher ist sind hast hat ";

fn has(list: &str, word: &str) -> bool {
    list.contains(&format!(" {word} "))
}

#[derive(Clone, Copy, PartialEq)]
enum Verb {
    /// It is always about the memory.
    Forget,
    /// It can also be about a file or the selected words.
    Delete,
    /// It usually has nothing to do with the memory.
    Remove,
    /// The speech model often writes these for "forget".
    Misheard,
}

fn verb(word: &str) -> Option<Verb> {
    Some(match word {
        "forget" | "vergiss" | "vergessen" | "vergisst" => Verb::Forget,
        "delete" | "erase" | "wipe" | "lösch" | "lösche" | "löschen" | "löschst" => {
            Verb::Delete
        }
        "clear" | "rid" | "remove" | "discard" | "drop" | "entferne" | "entfernen" => Verb::Remove,
        "forgot" | "forgive" | "forgets" | "forgetting" | "forge" | "vergis" | "vergesse" => {
            Verb::Misheard
        }
        _ => return None,
    })
}

/// "That", without a name for it.
const BARE: &str = "||that|this|it|them|these|those|everything|all|it all|all that|all of it|\
    all of that|all of this|about it|about that|das|dies|es|alles|das alles|alle|\
    the history|my history|history|";
/// Without "have" and "ever", as `plain` leaves them out.
const EVERYTHING: &str = "|everything|all of it|it all|everything you know|\
    everything you remember|everything about me|everything you know about me|\
    everything you remember about me|everything you saved|everything you saved about me|\
    everything you stored about me|all you know|all you know about me|\
    what you know about me|what you remember about me|everything i said|\
    everything i told you|everything i told you about me|everything i asked|\
    everything i asked you|your memory|the memory|your whole memory|your entire memory|\
    the voice memory|voice memory|alles|alles über mich|alles was du weißt|\
    alles was du über mich weißt|alles was ich gesagt habe|alles was ich dir gesagt habe|\
    dein gedächtnis|dein ganzes gedächtnis|das gedächtnis|";
/// The last thing, however the user names it.
const LAST: &str = "|that|this|that one|this one|the last one|that last one|the last thing|\
    that last thing|the last thing i said|the last thing i asked|that question|\
    this question|that request|this request|that last question|that last request|\
    what i said|what i asked|what i told you|what i asked you|what i just said|\
    what i just asked|what i just asked you|what i just told you|that i said that|\
    that i asked that|that i asked|i said that|i asked that|\
    das|dies|das letzte|diese frage|was ich gesagt habe|was ich gerade gesagt habe|\
    was ich gefragt habe|was ich gerade gefragt habe|";
/// These cannot mean anything else, so the age does not matter.
const NEWEST: &str = "|my last request|my last question|the last request|the last question|\
    the last question i asked|meine letzte frage|die letzte frage|meine letzte anfrage|\
    die letzte anfrage|";
/// These are about what Voice knows, and not about a file.
const OWN: &str = "you know|you remember|you saved|you stored|\
    i said|i told|i asked|i just|about me|we talked|\
    we said|your memory|whole memory|entire memory|voice memory|your history|last question|last request|\
    my questions|my requests|our conversation|this conversation|gedächtnis|über mich|\
    gesagt|gefragt|erzählt|du weißt|du dir gemerkt|letzte frage|meine fragen|\
    unsere unterhaltung";

fn is(list: &str, object: &str) -> bool {
    list.contains(&format!("|{object}|"))
}

fn bare(object: &str) -> bool {
    is(BARE, object)
}

/// "Everything I said" of "everything I've ever said".
fn plain(words: &[Word]) -> String {
    let words = words.iter().map(|w| match w.low.as_str() {
        "i've" => "i",
        "you've" => "you",
        word => word,
    });
    let words: Vec<_> = words.filter(|w| !matches!(*w, "ever" | "have")).collect();
    words.join(" ")
}

fn own_memory(object: &str) -> bool {
    let line = format!(" {object} ");
    object == "the memory" || OWN.split('|').any(|w| line.contains(&format!(" {w} ")))
}

/// "Kannst du das bitte vergessen?" has the verb at the end.
fn verb_at_end(all: &[Word]) -> Option<(Verb, bool, Vec<Word>)> {
    let low = |at: usize| all[at].low.as_str();
    let end = all.len() - 1;
    let kind = verb(low(end)).filter(|k| matches!(k, Verb::Forget | Verb::Delete))?;
    let start = all.iter().take_while(|w| has(LEAD, &w.low)).count();
    let report = |w: &Word| {
        matches!(
            &*w.low,
            "hab" | "habe" | "hat" | "haben" | "hatte" | "wurde" | "worden" | "nicht" | "nie"
        )
    };
    let german = start > 0
        || matches!(
            low(0),
            "alles" | "das" | "dies" | "alle" | "meine" | "mein" | "dein" | "lass"
        );
    let wanted = matches!(low(end), "vergessen" | "vergisst" | "löschen" | "löschst");
    if has(QUESTION, low(0)) || !german || !wanted || all[start..].iter().any(report) {
        return None;
    }
    let mut object = all[start..end].to_vec();
    // "Das kannst du vergessen"
    object.retain(|w| {
        !matches!(
            &*w.low,
            "kannst" | "du" | "bitte" | "mal" | "jetzt" | "wieder"
        )
    });
    // "Ich will alles vergessen" is about the user.
    let own = all.iter().any(|w| w.low == "ich") && !all.iter().any(|w| w.low == "du");
    Some((kind, !own, object))
}

/// The verb and what comes after it, if this sentence asks for that.
fn wish(all: &[Word]) -> Option<(Verb, bool, Vec<Word>)> {
    let low = |at: usize| all[at].low.as_str();
    let first = low(0);
    let asks = has(QUESTION, first);
    for at in 0..all.len() {
        let Some(kind) = verb(low(at)) else { continue };
        // "Why don't you forget that", and not "don't forget that".
        let suggests = matches!(
            all[..at].iter().map(|w| w.low.as_str()).collect::<Vec<_>>()[..],
            ["why", "don't", "you"] | ["how", "about", "you"]
        );
        let lead = all[..at].iter().all(|w| has(LEAD, &w.low));
        // "I forget names" and "you forget everything" complain.
        let speaks = at > 0 && matches!(low(at - 1), "i" | "we" | "ich");
        let you = all[..at]
            .iter()
            .enumerate()
            .any(|(i, w)| matches!(&*w.low, "you" | "du") && (i == 0 || low(i - 1) != "thank"));
        // "I want to forget everything" is about the user.
        let own = all[..at]
            .iter()
            .any(|w| matches!(&*w.low, "i" | "i'd" | "i'll" | "we" | "ich"));
        let sure = if you {
            all[..at].iter().any(|w| has(WISH, &w.low))
        } else {
            !own
        };
        if kind == Verb::Misheard && !sure {
            continue;
        }
        // "It was wrong, so please forget it"
        let clause = at > 0
            && (all[at - 1].pause()
                || !asks && matches!(low(at - 1), "please" | "bitte" | "and" | "und" | "then"));
        if suggests || lead && !speaks || clause {
            let clear = suggests || lead && sure;
            return Some((kind, clear, all[at + 1..].to_vec()));
        }
    }
    None
}

/// None if this sentence does not ask for it.
pub(crate) fn forget(all: &[Word]) -> Option<Recall> {
    if all.is_empty() {
        return None;
    }
    let unclear = |about: Option<String>, screen| Some(Recall::Unclear { about, screen });
    if let Some(recall) = keeps_out(all) {
        return Some(recall);
    }
    let Some((verb, clear, mut object)) = verb_at_end(all).or_else(|| wish(all)) else {
        return checks(all);
    };
    let thanks = |w: &Word| matches!(&*w.low, "thank" | "thanks" | "danke");
    if let Some(at) = object.iter().position(thanks) {
        object.truncate(at);
    }
    while object.last().is_some_and(|w| has(POLITE, &w.low)) {
        object.pop();
    }
    let polite = |w: &Word| matches!(&*w.low, "please" | "bitte" | "just" | "mal" | "doch" | "of");
    while object.first().is_some_and(polite) {
        object.remove(0);
    }
    let low: Vec<&str> = object.iter().map(|w| w.low.as_str()).collect();
    let line = plain(&object);
    let mine = own_memory(&line);
    match verb {
        Verb::Remove if !mine && !bare(&line) => return None,
        // "Forgot my umbrella" tells something.
        Verb::Misheard if line.is_empty() || !mine && !bare(&line) => return None,
        Verb::Misheard => return unclear(None, false),
        _ => {}
    }
    let sure = clear && (verb == Verb::Forget || mine);
    if sure && is(EVERYTHING, &line) {
        return Some(Recall::ForgetAll);
    }
    let any_age = is(NEWEST, &line);
    if sure && (any_age || is(LAST, &line)) {
        return Some(Recall::ForgetLast { any_age });
    }
    // "Forget that, find me a train" is a new request as well.
    let inner = object.len().saturating_sub(1);
    let more = object[..inner].iter().position(Word::pause);
    let more = more.is_some_and(|at| bare(&low[..=at].join(" ")) || !mine);
    let sure = sure && !more;
    let after = |at: usize| own(&object[at..]);
    let about = low.iter().position(|w| matches!(*w, "about" | "über"));
    if let Some(at) = about.filter(|at| low[..*at].iter().all(|w| has(HEAD, w))) {
        let mut rest = object[at + 1..].to_vec();
        // "Alles, was ich über Hotels gesagt habe"
        let ends = |w: &Word| {
            matches!(
                &*w.low,
                "gesagt" | "gefragt" | "erzählt" | "habe" | "hab" | "weißt" | "wissen"
            )
        };
        while low[at] == "über" && rest.last().is_some_and(ends) {
            rest.pop();
        }
        let time = |w: &Word| matches!(&*w.low, "today" | "yesterday" | "heute" | "gestern");
        let timed = rest.last().is_some_and(time);
        if timed {
            rest.pop();
        }
        let known: Vec<&str> = rest.iter().map(|w| w.low.as_str()).collect();
        let named = !known.is_empty() && !bare(&known.join(" ")) && known != ["me"];
        if named && known != ["mich"] {
            let about = own(&rest);
            // "Forget about the hotel" can also give up on it.
            if sure && at > 0 && !timed {
                return Some(Recall::Forget {
                    about,
                    answers: true,
                });
            }
            let short = known.len() <= 6 && !more;
            return unclear(Some(about).filter(|_| short), verb != Verb::Forget);
        }
        return unclear(None, !mine && at == 0);
    }
    let clause = match low[..] {
        ["the", "fact", "that", _, ..] => Some(3),
        ["that" | "dass", _, _, ..] => Some(1),
        _ => None,
    };
    if let Some(at) = clause.filter(|_| sure && verb == Verb::Forget) {
        return Some(Recall::Forget {
            about: after(at),
            answers: false,
        });
    }
    let skip = low
        .iter()
        .take_while(|w| matches!(**w, "the" | "that" | "this" | "der" | "die" | "das" | "den"))
        .count();
    let short = (1..=4).contains(&(low.len() - skip));
    let named = verb == Verb::Forget
        && short
        && !more
        && !mine
        && !bare(&line)
        && !matches!(low[0], "it" | "me" | "mich");
    let about = (named && !has(HEAD, low[skip])).then(|| after(skip));
    let about = about.or_else(|| (named && low[skip] == "my").then(|| after(skip)));
    let gives_up = more || matches!(&*line, "it" | "about it" | "es") || low.contains(&"session");
    unclear(about, !mine && (verb != Verb::Forget || gives_up))
}

/// "Don't remember that."
fn keeps_out(all: &[Word]) -> Option<Recall> {
    let skip = all
        .iter()
        .take_while(|w| matches!(&*w.low, "please" | "bitte" | "no" | "ok" | "okay" | "hey"))
        .count();
    let mut low: Vec<&str> = all[skip..].iter().map(|w| w.low.as_str()).collect();
    while low.last().is_some_and(|w| has(POLITE, w)) {
        low.pop();
    }
    if low.starts_with(&["do", "not"]) {
        low.splice(..2, ["don't"]);
    }
    if let ["merk" | "merke", "dir", rest @ .., "nicht"] = &low[..] {
        // "Merk dir das bitte nicht"
        let rest: Vec<_> = rest.iter().filter(|w| !has(POLITE, w)).copied().collect();
        return match rest[..] {
            ["das" | "dies" | "es"] => Some(Recall::ForgetLast { any_age: false }),
            ["das" | "dies" | "es", ..] => Some(Recall::Unclear {
                about: None,
                screen: false,
            }),
            _ => None,
        };
    }
    match low[..] {
        ["don't" | "never", "remember", ref rest @ ..] => Some(match rest {
            ["that" | "this" | "it"] => Recall::ForgetLast { any_age: false },
            _ => Recall::Unclear {
                about: None,
                screen: false,
            },
        }),
        ["don't", "save" | "store" | "keep", "that" | "this" | "it"]
        | ["don't", "write", "that" | "this" | "it", "down"]
        | ["stop", "remembering", ..]
        | ["scratch" | "strike", "that"] => Some(Recall::Unclear {
            about: None,
            screen: true,
        }),
        _ => None,
    }
}

const GONE: &str = " forget forgot forgotten delete deleted erase erased vergessen gelöscht \
    löschen ";

/// "Did you forget that?" needs the file and not the word of a model.
fn checks(all: &[Word]) -> Option<Recall> {
    let mut low: Vec<&str> = all.iter().map(|w| w.low.as_str()).collect();
    while low.last().is_some_and(|w| has(POLITE, w)) {
        low.pop();
    }
    if low.starts_with(&["are", "you", "sure"]) {
        let that = low.get(3) == Some(&"that");
        low.drain(..3 + usize::from(that));
    }
    let memory = own_memory(&plain(all));
    if let ["is" | "are" | "ist", rest @ .., "gone" | "weg"] = &low[..] {
        let all = matches!(
            rest,
            ["everything"] | ["it", "all"] | ["all", ..] | ["alles"]
        );
        return (all || memory).then_some(Recall::Left);
    }
    let at = low.iter().position(|w| has(GONE, w))?;
    let after = low[at + 1..].join(" ");
    let asks = match low[..at] {
        ["did" | "have", "you", ..] | ["you", ..] => bare(&after) || memory,
        ["hast", "du", ref rest @ ..] => bare(&rest.join(" ")) || memory,
        ["has" | "have", ref rest @ .., "been"]
        | ["is" | "are" | "ist" | "sind" | "was", ref rest @ ..] => {
            after.is_empty() && (bare(&rest.join(" ")) || memory)
        }
        _ => false,
    };
    asks.then_some(Recall::Left)
}

/// A clear yes to a question that Workspace asked. Every word has to fit, so
/// "yes, but keep my name" is none.
pub fn agrees(text: &str) -> bool {
    const MORE: &str = " yes ja please bitte do it that forget delete everything all of now sure \
        go ahead i i'm am thanks workspace alles das vergessen löschen vergiss lösche mach sicher ";
    let words = crate::recall::words(text);
    let words = words
        .strip_prefix(&["workspace".to_owned()])
        .unwrap_or(&words);
    matches!(words, [first, ..] if matches!(&**first, "yes" | "yeah" | "yep" | "ja"))
        && words.len() <= 8
        && words[1..].iter().all(|w| has(MORE, w))
}
