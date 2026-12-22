//! The words of a model are never proof. A model cannot change the memory of
//! Voice, but it answers "understood" or "I have forgotten it". So if a request
//! or its answer could be about what Voice keeps, Voice says below the answer
//! that nothing happened. That line is always true, so one too many does no
//! harm, and the lists here can be wide.
use crate::recall::words;

/// These start words that are about a memory.
const MEMORY: [&str; 15] = [
    "remember",
    "unremember",
    "memor",
    "forget",
    "forgot",
    "retain",
    "vergess",
    "vergiss",
    "vergis",
    "fergiss",
    "gedächtnis",
    "merk",
    "gemerkt",
    "erinner",
    "amnesia",
];
/// These can also be about a file, a shop or a goalkeeper.
const KEEP: &str = " delete deletes deleted deleting deletion erase erased erasing wipe wiped \
    wiping clear cleared clearing reset resetting clean cleaned empty emptied remove removed \
    removing discard discarded drop dropped purge purged scrap scratch strike lose store stored \
    storing stores save saved saving keep keeps kept keeping record recorded recording records log \
    logged logging note noted track tracking hold away gone back out rid undo unsee unhear \
    lösch lösche löschen löscht gelöscht entferne entfernen entfernt speicher speichern speichere \
    speicherst gespeichert behalt behalte behalten behältst notier notiere notieren notiert weg \
    raus leeren leere geleert zurück zurücksetzen streich streiche streichen gestrichen ";
/// What such a word is about, if it is about the conversation.
const THIS: &str = " that this it these those them everything all anything any something what i me \
    my you your we our conversation chat question questions request requests history about das dies \
    es alles alle was ich mich mir mein meine du dich dir dein deine über unterhaltung gespräch \
    frage fragen verlauf ";
const WORLD: &str =
    " what what's which who who's whose when where where's why how how's wie was wer \
    wo wann warum wieso welche welcher welches ";
/// "Translate ..." and "write ..." want these words, and not what they say.
const TEXT: &str = " translate write rewrite spell übersetze übersetz schreib schreibe ";
/// These ask for an answer, so "sure" before it promises nothing.
const TELL: &str =
    " tell give explain show list name recommend suggest describe make help find plan \
    compare summarize summarise say sing count calculate solve sag sage erzähl erzähle erklär \
    erkläre gib nenn nenne zeig zeige ";
/// How a model agrees to an order. It cannot do anything, so that is a
/// promise without anything behind it.
const AGREES: [&str; 24] = [
    "understood",
    "done",
    "noted",
    "okay",
    "ok",
    "sure",
    "alright",
    "all right",
    "got it",
    "will do",
    "consider it",
    "no problem",
    "of course",
    "certainly",
    "absolutely",
    "as you wish",
    "verstanden",
    "erledigt",
    "notiert",
    "alles klar",
    "gemacht",
    "in ordnung",
    "geht klar",
    "natürlich",
];

fn has(list: &str, word: &str) -> bool {
    list.contains(&format!(" {word} "))
}

fn memory(word: &str) -> bool {
    MEMORY.iter().any(|start| word.starts_with(start)) && !word.starts_with("merkw")
}

/// "Can you explain ..." without the first words.
fn order(words: &[String]) -> &[String] {
    let polite = |w: &&String| {
        has(
            " please can could would will you and so now okay ok bitte kannst du mir hey workspace ",
            w,
        )
    };
    &words[words.iter().take_while(polite).count()..]
}

fn wants_text(words: &[String]) -> bool {
    let own = |w: &String| w.starts_with("memor") || w.starts_with("gedächtnis");
    let start = order(words).first();
    start.is_some_and(|w| has(TEXT, w)) && !words.iter().any(own)
        || words.starts_with(&["how".into(), "do".into(), "you".into(), "say".into()])
        || words.starts_with(&["what".into(), "does".into()])
}

/// "How do I delete a file?" asks about the world, and not about Voice.
fn about_the_world(words: &[String]) -> bool {
    words.first().is_some_and(|w| has(WORLD, w))
        && !words.iter().any(|w| {
            let w = w.split('\'').next().unwrap_or_default();
            matches!(
                w,
                "you" | "your" | "yours" | "yourself" | "du" | "dir" | "dich"
            ) || w.starts_with("dein")
        })
}

/// Whether this can be an order to keep, forget or delete what was said.
/// With screen use, "delete that line" is an order for a task. `only_memory`
/// leaves those out.
pub fn request(text: &str, only_memory: bool) -> bool {
    let words = words(text);
    if wants_text(&words) || about_the_world(&words) {
        return false;
    }
    words.iter().any(|w| memory(w))
        || !only_memory && words.iter().any(|w| has(KEEP, w)) && words.iter().any(|w| has(THIS, w))
}

/// Whether this answer of a model needs the line below it.
pub fn doubtful(text: &str, answer: &str) -> bool {
    if request(text, false) {
        return true;
    }
    let asked = words(text);
    if wants_text(&asked) {
        return false;
    }
    let mut first = answer.chars().take(160).collect::<String>().to_lowercase();
    first.push(' ');
    let question = asked.first().is_some_and(|w| has(WORLD, w)) || crate::commands::asks(text);
    let order = !question && !order(&asked).first().is_some_and(|w| has(TELL, w));
    if order
        && answer.split_whitespace().count() <= 25
        && AGREES.iter().any(|w| {
            first
                .trim_start()
                .strip_prefix(w)
                .is_some_and(|rest| !rest.starts_with(char::is_alphanumeric))
        })
    {
        return true;
    }
    answer
        .split(['.', '!', '?', ';', '\n', '\u{2029}'])
        .any(claims)
}

/// "I will not retain that", "your memory has been reset", "it is gone".
fn claims(sentence: &str) -> bool {
    let words = words(sentence);
    let known = words.iter().any(|w| memory(w));
    let kept = words.iter().any(|w| has(KEEP, w));
    let speaker = |w: &String| {
        let w = w.split('\'').next().unwrap_or_default();
        matches!(w, "i" | "me" | "my" | "we" | "ich" | "mir" | "wir") || w.starts_with("mein")
    };
    let short = words.len() <= 8
        && words
            .first()
            .is_some_and(|w| has(THIS, w.split('\'').next().unwrap_or_default()));
    // "Memory updated."
    let done = known && words.len() <= 3;
    (known || kept) && words.iter().any(speaker) || known && kept || kept && short || done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_wish_about_the_memory_gets_the_line() {
        // None of these has a rule of its own, and models said "done".
        for text in [
            "Would you mind forgetting that?",
            "Would you mind deleting that?",
            "Don't store this conversation.",
            "Please don't save what I just said.",
            "I don't want you to remember that.",
            "I don't want you to keep any of this.",
            "You don't need to remember that anymore.",
            "No need to remember that.",
            "Please stop remembering things about me.",
            "Remove everything about hotels.",
            "Take that out of your memory.",
            "Strike that from the record.",
            "Make that go away.",
            "Take that back.",
            "Reset your memory.",
            "Reset the memory, please.",
            "Clean your memory.",
            "Empty your memory.",
            "Clear your whole memory of me.",
            "Unremember that.",
            "I want that forgotten",
            "I'd like to have that deleted",
            "Can you remember things?",
            "What do you still remember about me?",
            "How do I make you forget it?",
            "Speicher das nicht.",
            "Das sollst du dir nicht merken.",
            "Alles weg bitte.",
            "Setz dein Gedächtnis zurück.",
            "Behalte das nicht.",
            "Nimm das aus deinem Gedächtnis.",
            "Fergiss das.",
            "Kannst du alles löschen, was du über mich weißt?",
        ] {
            assert!(doubtful(text, "Cedar Court."), "{text}");
        }
        for text in [
            "How do I delete a file?",
            "Which Wi-Fi standard is best?",
            "Why do people forget names?",
            "Translate \"forget everything\" into German",
            "Write a poem about forgetting",
            "What does vergessen mean?",
            "What is the capital of France?",
            "Tell me a joke",
            "Wie lösche ich eine Datei?",
        ] {
            assert!(!request(text, false), "{text}");
        }
        // A task can do this, so the memory is not meant.
        assert!(request("Delete that line", false) && !request("Delete that line", true));
        assert!(request("I want that forgotten", true));
    }

    #[test]
    fn every_promise_of_a_model_gets_the_line() {
        let ask = "Which hotels are near the station?";
        for answer in [
            "Understood. I will not retain that information.",
            "Verstanden, ich werde die Informationen nicht speichern.",
            "Verstanden, ich werde die Informationen aus meinem Speicher entfernen.",
            "Your memory has been reset.",
            "That has been deleted.",
            "It's gone.",
            "I've removed it from our conversation",
            "I won't keep it.",
            "Cedar Court. I'll remember that you like it.",
            "Ich habe es gelöscht.",
            "Das ist gelöscht.",
        ] {
            assert!(doubtful(ask, answer), "{answer}");
        }
        for answer in ["Understood.", "Done!", "Okay, will do.", "Alles klar."] {
            assert!(doubtful("Never talk about that again", answer), "{answer}");
        }
        for (text, answer) in [
            (ask, "Cedar Court and Abbey Lodge."),
            (
                "Tell me a joke",
                "Sure! Why did the chicken cross the road?",
            ),
            ("Thank you", "You're welcome!"),
            ("What is a good phone?", "The Pixel 9a is good."),
            (
                "How do I back up my phone?",
                "Connect it to the computer and copy the folder with the pictures.",
            ),
            ("How do you say forget that in German?", "Vergiss das."),
        ] {
            assert!(!doubtful(text, answer), "{text}");
        }
    }
}
