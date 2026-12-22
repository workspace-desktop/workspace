//! What a sentence asks for. Voice and the Core each ask this about the whole
//! sentence, so a mistake in one of them cannot start or continue work.
//!
//! The rule: work starts or goes on only if the words say what to do. They
//! name something to look for, to open or to change, or they clearly say "go
//! on". A stop, an answer, talk to somebody else and half a sentence all miss
//! that. So the lists here hold what is known to ask. What they do not know
//! pauses the work, and that costs the user one more sentence.
use crate::refusal::{self, Refusal, Start, Thought};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Meaning {
    /// A stop or a refusal. "Stop that", "no, don't".
    Stop(Refusal),
    /// It asks for nothing, or nobody can tell.
    Unclear,
    /// "What is this?" Work that runs is left alone.
    Question,
    /// "Go on."
    GoesOn,
    /// "The cheaper one", "Edinburgh instead", "no, open the second one".
    Changes,
    /// "Find me a train."
    Asks,
}

impl Meaning {
    /// The words say what to do.
    pub fn positive(self) -> bool {
        matches!(self, Self::GoesOn | Self::Changes | Self::Asks)
    }
}

/// One part of a sentence, in lower case. `caps` says which words were not.
#[derive(Clone, Copy)]
struct Part<'a> {
    words: &'a [&'a str],
    caps: &'a [bool],
    /// "And" or "but" stands in front of it.
    joined: bool,
}

impl<'a> Part<'a> {
    fn from(self, at: usize) -> Self {
        Self {
            words: &self.words[at..],
            caps: &self.caps[at..],
            ..self
        }
    }
    fn to(self, at: usize) -> Self {
        Self {
            words: &self.words[..at],
            caps: &self.caps[..at],
            ..self
        }
    }
    /// One to three names and nothing else: "Edinburgh", "New York".
    fn name(self) -> bool {
        (1..=3).contains(&self.words.len())
            && self.caps.iter().all(|c| *c)
            && !self.words.iter().any(|w| small(w))
    }
    /// A name, or "the hostel".
    fn thing(self) -> bool {
        self.name()
            || matches!(self.words, [d, rest @ ..] if determiner(d)
                && (1..=3).contains(&rest.len()) && !rest.iter().any(|w| small(w)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Nothing,
    Stop(Start),
    /// "Don't", "not that one", "wait".
    Refuse,
    /// "Not the first one", "don't book it yet".
    Limit,
    GoesOn,
    Order,
    Choice,
    Question,
    /// More about the order in front of it: "with breakfast".
    Detail,
    /// Anything else.
    Talk,
}

/// Whether the word is in this list.
fn is(w: &str, list: &str) -> bool {
    list.split_ascii_whitespace().any(|v| v == w)
}

/// Pronouns and the like. They name nothing.
fn small(w: &str) -> bool {
    is(
        w,
        "it that this them these those one ones me us you i we he she they him her my \
        your our myself yourself himself herself all everything anything something \
        nothing everyone somebody nobody out in on off up down away over here there \
        back again now then later soon today enough a an the of to at for with and \
        or is are was s t m re ll ve d not no yes please thanks thank just so too \
        also still bit moment second sec minute es das dies die der den dem ihn sie \
        ich du wir mich mir dich dir uns selbst selber alles etwas nichts nix ab auf \
        aus zu weg hier da dort hin mal doch bitte danke jetzt schon gut später \
        gleich nicht nein ja und oder ist noch genug vor",
    )
}

fn named(words: &[&str]) -> bool {
    words.iter().any(|w| !small(w))
}

fn number(w: &str) -> bool {
    w.bytes().all(|b| b.is_ascii_digit())
        || is(
            w,
            "one two three four five six seven eight nine ten zwei drei vier fünf \
               sechs sieben acht neun zehn",
        )
}

fn determiner(w: &str) -> bool {
    is(
        w,
        "the a an my our some das die der den dem ein eine einen einem mein meine \
        meinen",
    )
}

/// What tells one result from another.
fn quality(w: &str) -> bool {
    is(
        w,
        "cheap cheaper cheapest quicker quickest faster fastest shorter shortest \
        longer longest bigger biggest larger largest smaller smallest nearer nearest \
        closer closest newer newest older oldest better best earlier earliest later \
        latest other next previous last first second third fourth fifth sixth left \
        right top bottom middle red blue green black white yellow billigere \
        billigeren billigeres billigste billigsten günstigere günstigeren \
        günstigeres günstigste günstigsten schnellere schnellste kürzere kürzeste \
        größere größte kleinere kleinste andere anderen anderes nächste nächsten \
        letzte letzten erste ersten zweite zweiten dritte dritten vierte vierten \
        linke rechte obere untere",
    )
}

/// "Cheaper, please." Without "later": that puts something off.
fn more(w: &str) -> bool {
    is(
        w,
        "cheaper nearer closer quicker shorter bigger smaller newer billiger \
        günstiger näher kürzer größer kleiner",
    )
}

fn unit(w: &str) -> bool {
    is(
        w,
        "people persons adults children kids guests nights night days weeks rooms \
        beds tickets seats pounds euros dollars personen leute erwachsene kinder \
        nächte tage wochen zimmer betten karten",
    )
}

/// "Two people", "for three nights", "for four".
fn amount(words: &[&str]) -> bool {
    match words {
        ["for" | "für" | "to" | "auf", n] => number(n),
        [n] => number(n) && *n != "one",
        ["for" | "für" | "to" | "auf", n, w] | [n, w] => number(n) && unit(w),
        _ => false,
    }
}

/// How more can follow a thing that was named: "in Paris", "with a pool".
fn detail(w: &str) -> bool {
    is(
        w,
        "in near to from for with without under over by on at around between next \
        before after until ohne mit für nach von ab bis unter um am im bei neben \
        zwischen",
    )
}

/// "The cheaper one", "the second one on the left", "two people".
fn choice(words: &[&str]) -> bool {
    let words = match words {
        ["i" | "we", "want" | "need" | "meant" | "mean" | "prefer" | "take", rest @ ..]
        | ["i" | "we", "d" | "would", "like" | "prefer" | "rather", "have", rest @ ..]
        | ["i" | "we", "d" | "would", "like" | "prefer", rest @ ..]
        | ["i" | "we", "ll" | "will", "take" | "have", rest @ ..]
        | ["ich", "will" | "möchte" | "nehme" | "meine" | "meinte", rest @ ..]
        | ["is", "there", rest @ ..]
        | ["do", "you", "have", rest @ ..]
        | ["have", "you", "got", rest @ ..]
        | ["gibt", "es", rest @ ..]
        | ["know" | "or" | "rather" | "lieber" | "oder", rest @ ..] => rest,
        words => words,
    };
    let words = match words {
        [rest @ .., "instead" | "stattdessen" | "bitte" | "please" | "then"] => rest,
        words => words,
    };
    let ends = |rest: &[&str]| rest.is_empty() || detail(rest[0]) && named(rest);
    match words {
        // "Give me a second."
        ["a", "second"] => false,
        ["the" | "a", "one", rest @ ..] | ["one", rest @ ..] => !rest.is_empty() && ends(rest),
        ["something" | "anything" | "etwas" | "was", w, rest @ ..] if more(w) => ends(rest),
        [w] if more(w) => true,
        ["next" | "previous" | "last", "page"] | ["nächste" | "vorige" | "letzte", "seite"] => {
            true
        }
        [w, "first" | "zuerst"] if quality(w) && w.ends_with("est") => true,
        [.., "enough" | "genug" | "reicht" | "langt"] => false,
        ["another", "one", rest @ ..] => ends(rest),
        [w, "one" | "ones", rest @ ..] if quality(w) => ends(rest),
        [d, "next" | "much" | "even" | "slightly", w, "one" | "ones", rest @ ..]
        | [d, w, "one" | "ones", rest @ ..]
            if determiner(d) && quality(w) =>
        {
            ends(rest)
        }
        [d, w, rest @ ..] if determiner(d) && quality(w) => match rest {
            [] => true,
            [noun, rest @ ..] if !small(noun) && !detail(noun) => ends(rest),
            rest => ends(rest),
        },
        words => amount(words),
    }
}

/// "Edinburgh instead", "in Manchester instead", "a hostel instead of a hotel".
fn instead(p: Part) -> bool {
    // "What about the second one?", "how about Leeds?"
    if matches!(p.words, ["what" | "how", "about", _, ..]) {
        return p.from(2).name() || choice(&p.words[2..]);
    }
    let Some(at) = p
        .words
        .iter()
        .position(|w| matches!(*w, "instead" | "stattdessen" | "statt"))
    else {
        return false;
    };
    if at + 1 < p.words.len() && !matches!(p.words[at..], ["instead", "of", ..] | ["statt", ..]) {
        return false;
    }
    let thing = p.to(at);
    let thing = match thing.words {
        [w, ..] if detail(w) => thing.from(1),
        _ => thing,
    };
    thing.thing() || choice(thing.words)
}

/// "Wait until it has loaded", "let it play".
fn lets(words: &[&str]) -> bool {
    let runs = |w: &&str| {
        is(
            w,
            "load loads loaded finish finishes finished play run appears opens ready \
            open laden geladen laufen offen fertig",
        )
    };
    match words {
        ["wait", "for" | "until" | "till", rest @ ..]
        | ["warte", "bis" | "auf", rest @ ..]
        | ["let" | "leave" | "keep" | "lass", rest @ ..] => {
            // "Wait until I'm ready" is about the user.
            rest.len() > 1
                && rest.last().is_some_and(runs)
                && is(
                    rest[0],
                    "it this that the everything es das die den der alles",
                )
        }
        _ => false,
    }
}

fn goes_on(words: &[&str]) -> bool {
    let words: Vec<_> = words
        .iter()
        .copied()
        .filter(|w| !matches!(*w, "bitte" | "ruhig" | "einfach"))
        .collect();
    let words = words.as_slice();
    let words = match words {
        [rest @ .., "then" | "please" | "now" | "bitte" | "thanks"] if !rest.is_empty() => rest,
        words => words,
    };
    matches!(
        words,
        ["go", "on" | "ahead"]
            | ["continue" | "resume" | "weiter"]
            | [
                "continue" | "resume",
                "that" | "it" | "this" | "searching" | "working"
            ]
            | ["carry", "on"]
            | ["carry", "on", "searching" | "working" | "looking"]
            | [
                "keep",
                "going" | "working" | "looking" | "searching" | "trying"
            ]
            | ["keep", "at", "it"]
            | ["try", "again"]
            | ["take", "your", "time"]
            | ["ignore", "me" | "that"]
            | ["mach" | "such" | "suche", "weiter"]
            | ["weiter", "so"]
    ) || lets(words)
}

/// Words in front of an order: "could you", "I want you to".
fn asking<'a>(words: &'a [&'a str]) -> &'a [&'a str] {
    let rest = match words {
        ["can" | "could" | "would" | "will", "you", rest @ ..]
        | ["kannst" | "könntest" | "würdest", "du", rest @ ..]
        | ["i", "want" | "need", "you", "to", rest @ ..]
        | ["i", "d" | "would", "like", "you", "to", rest @ ..]
        | ["go", "ahead", "and", rest @ ..]
        | ["let", "s" | "us", rest @ ..]
        | ["lass" | "lasst", "uns", rest @ ..]
        | ["you", "can" | "should", rest @ ..]
        | ["don", "t", "forget", "to", rest @ ..]
        | ["help", "me", "to", rest @ ..]
        | ["help", "me", rest @ ..] => rest,
        words => return words,
    };
    refusal::skip(rest, refusal::opens)
}

/// "Okay, hide that" and "put this away, I'm still working".
pub fn puts_away(words: &[&str]) -> bool {
    let words = refusal::skip(words, refusal::opens);
    let (["put", "that" | "this" | "it", "away", rest @ ..]
    | ["get" | "move", "that" | "this" | "it", "out", "of", "my" | "the", "way", rest @ ..]
    | ["hide", "that" | "this" | "it", rest @ ..]) = words
    else {
        return false;
    };
    // "Hide this column" is work for the app.
    matches!(
        rest.first(),
        None | Some(
            &("please" | "for" | "and" | "but" | "while" | "keep" | "i" | "now" | "thanks")
        )
    )
}

/// "Klick da nicht drauf", "show me no more", "search is over": an order that
/// takes itself back, whatever its verb is.
pub(crate) fn denies(words: &[&str]) -> bool {
    let no = |w: &str| {
        is(
            w,
            "no not never nothing none nowhere neither nicht nichts nix kein keine \
             keinen keinem keiner keins nirgends nirgendwo nie niemals",
        )
    };
    let presses = words
        .first()
        .is_some_and(|w| is(w, "click press tap klick klicke drück drücke tippe"));
    // "Press no" and "click no thanks" name a button.
    if presses
        && matches!(
            words[1..],
            ["no" | "nein"]
                | ["no" | "nein", "thanks" | "danke" | "button"]
                | ["on" | "auf" | "the", "no" | "nein"]
                | [
                    "on" | "auf" | "the",
                    "no" | "nein",
                    "thanks" | "danke" | "button"
                ]
        )
    {
        return false;
    }
    let over = |w: &str| is(w, "enough genug reicht langt");
    matches!(
        words.get(1),
        Some(&("is" | "s" | "was" | "are" | "ist" | "war"))
    ) || words.last().is_some_and(|w| over(w))
        || (1..words.len()).any(|i| {
            // "A hotel with no smoking", "one that is not far".
            no(words[i])
                // "Search for Never Mind by Nirvana."
                && !matches!(words[i - 1..], ["for" | "play", "never", "mind", ..])
                && !(i > 2
                    && is(words[i - 1], "with is s are called named mit ist if ob")
                    && i + 1 < words.len())
        })
}

/// What an English order says behind its verb.
fn order(words: &[&str], answered: bool) -> bool {
    let words = match words {
        [rest @ .., "please" | "now" | "then" | "thanks" | "instead"] => rest,
        words => words,
    };
    // "I'll find it myself" asks for nothing. "Find your shoes" is for
    // somebody else.
    if words
        .iter()
        .any(|w| matches!(*w, "myself" | "yourself" | "selbst" | "selber" | "your"))
    {
        return false;
    }
    let [verb, rest @ ..] = words else {
        return false;
    };
    let presses = is(verb, "click press tap play klick klicke drück drücke");
    // "Click it" points at something. After a "no" that is not enough.
    let points = !answered
        && rest.iter().any(|w| {
            is(
                w,
                "it that this them these those one all everything es das die den dies \
                alles",
            )
        });
    let things = named(rest) || points || choice(rest);
    match (*verb, rest) {
        _ if presses => {
            things
                || rest
                    .iter()
                    .any(|w| matches!(*w, "no" | "yes" | "nein" | "ja" | "back"))
        }
        ("show", ["me", rest @ ..]) => named(rest) || choice(rest) || !answered && rest.is_empty(),
        ("hide", []) => !answered,
        ("look", ["for" | "up" | "at" | "into", rest @ ..]) => {
            named(rest) && !matches!(rest[0], "me" | "him" | "her" | "what")
        }
        ("search", ["the" | "this" | "my" | "for" | "online", rest @ ..]) => named(rest),
        ("get", ["me" | "us", rest @ ..]) => {
            named(rest)
                && !rest
                    .iter()
                    .any(|w| matches!(*w, "mouse" | "wrong" | "right"))
        }
        ("go", ["back"]) => !answered,
        ("go", ["back" | "up" | "down" | "forward", rest @ ..]) => {
            rest.is_empty() || !answered && (named(rest) || rest.contains(&"to"))
        }
        ("go", ["to", rest @ ..]) => rest.iter().any(|w| {
            number(w)
                || quality(w)
                || is(
                    w,
                    "page site website tab workspace window app settings www com",
                )
        }),
        ("take", ["a", "screenshot" | "picture" | "photo" | "note", ..]) => true,
        ("take", ["five"]) => false,
        ("take" | "nimm" | "pick" | "choose" | "try", rest) if choice(rest) => true,
        ("try" | "pick" | "choose", rest) => named(rest),
        ("put", rest) => {
            rest.iter()
                .skip(1)
                .any(|w| matches!(*w, "in" | "into" | "on" | "onto" | "around" | "under"))
                && named(rest)
        }
        ("drop", rest) => {
            rest.iter()
                .skip(1)
                .any(|w| matches!(*w, "in" | "into" | "on" | "onto"))
                && named(rest)
        }
        ("make", ["it" | "them" | "that", rest @ ..]) => {
            choice(rest) || rest.iter().any(|w| number(w) || more(w))
        }
        ("make", ["a" | "an" | "me" | "the", rest @ ..]) => named(rest),
        ("turn" | "switch", rest) => {
            named(rest)
                && rest
                    .iter()
                    .any(|w| matches!(*w, "on" | "off" | "up" | "down" | "to"))
        }
        ("leave", ["a", what, ..]) => {
            matches!(*what, "comment" | "review" | "note" | "message" | "reply")
        }
        ("skip", [.., what]) => is(
            what,
            "intro ad ads advert song track video step page chapter",
        ),
        ("bring", ["it" | "that" | "this" | "them", "back" | "up"]) => !answered,
        ("bring", ["up" | "back", rest @ ..]) => named(rest),
        // "Tell me before you do that."
        ("tell", ["me" | "us", rest @ ..]) => {
            named(rest) && !matches!(rest[0], "before" | "first" | "when")
        }
        ("give", ["me" | "us", rest @ ..]) => {
            choice(rest)
                || rest.iter().any(|w| {
                    is(
                        w,
                        "list summary overview price prices name names number address \
                    details link directions",
                    )
                })
        }
        ("let", ["me" | "us", "see" | "hear", rest @ ..]) => named(rest) || choice(rest),
        ("do", ["a" | "another", "search", ..] | ["the", "same", ..]) => true,
        ("change" | "set", [to, rest @ ..]) => {
            (determiner(to) || matches!(*to, "it" | "that" | "to" | "from")) && named(rest)
        }
        ("call", ["it" | "off" | "that", ..]) => false,
        ("check", [what, rest @ ..]) => {
            (determiner(what)
                || matches!(*what, "if" | "whether" | "for" | "how" | "which" | "what"))
                && named(rest)
        }
        ("move", rest) => rest.contains(&"to") && rest.len() > 2,
        ("scroll" | "refresh" | "reload", _) | ("zoom", ["in" | "out", ..]) => {
            !answered || named(rest)
        }
        // "Copy that" and "check this out" are also just talk.
        (verb, rest)
            if is(
                verb,
                "copy start run use add end clear count order call message email \
                share download upload install print create fill enter compare \
                calculate translate summarize summarise remind remember repeat \
                launch visit browse rename archive attach crop rotate resize \
                minimize minimise maximize maximise fix replace insert paste undo \
                redo cut uninstall update log sign subscribe unsubscribe confirm \
                submit apply complete schedule plan watch listen view display list \
                suggest recommend",
            ) =>
        {
            named(rest)
        }
        (verb, _)
            if is(
                verb,
                "find open close select type write read show book buy reserve sort \
                filter expand collapse describe explain highlight circle mark draw \
                point hide save send reply delete remove drag dismiss reject accept \
                decline agree",
            ) =>
        {
            things
        }
        _ => false,
    }
}

/// Simple German orders, with the verb in front or at the end.
fn german(words: &[&str], answered: bool, polite: bool) -> bool {
    if words
        .iter()
        .any(|w| matches!(*w, "selbst" | "selber" | "dein" | "deine" | "deinen"))
    {
        return false;
    }
    let things = |rest: &[&str]| {
        named(rest)
            || choice(rest)
            || !answered
                && rest
                    .iter()
                    .any(|w| matches!(*w, "es" | "das" | "die" | "den" | "alles"))
    };
    // "Lass mich das zweite sehen", "kannst du ein Hotel suchen".
    let rest = match words {
        ["lass", "mich" | "uns", rest @ .., "sehen" | "hören"] => {
            return choice(rest) || named(rest)
        }
        [rest @ .., last] if polite => rest_of(rest, last),
        _ => None,
    };
    if let Some(rest) = rest {
        return things(rest);
    }
    let [verb, rest @ ..] = words else {
        return false;
    };
    // "Finde ich gut" and "such ich selbst" are about the user.
    if matches!(
        rest.first(),
        Some(&("ich" | "wir" | "du" | "er" | "ihr" | "man"))
    ) {
        return false;
    }
    match *verb {
        "mach" | "mache" => {
            named(rest)
                && rest.len() > 2
                && matches!(
                    rest.last(),
                    Some(
                        &("auf" | "zu" | "an" | "aus" | "größer" | "kleiner" | "lauter" | "leiser")
                    )
                )
        }
        "geh" | "gehe" => match rest {
            ["zurück"] => !answered,
            ["zu" | "zum" | "zur" | "auf", rest @ ..] => named(rest),
            _ => false,
        },
        "nimm" => choice(rest),
        "gib" => matches!(rest, ["mir", rest @ ..] if choice(rest)),
        // "Schau dir das an" and "guck mal, Mama" are for somebody else.
        "schau" | "guck" => {
            named(rest) && rest.iter().any(|w| detail(w) || *w == "auf" || quality(w))
        }
        verb if is(
            verb,
            "such suche finde zeig zeige öffne klick klicke drück drücke lies \
                scroll scrolle spiel spiele buch buche bestell bestelle kauf kaufe \
                reservier reserviere vergleich vergleiche sortier sortiere filter \
                filtere wähl wähle markier markiere lösch lösche schick schicke \
                sende schließ schließe kopier kopiere übersetz übersetze start \
                starte erklär erkläre",
        ) =>
        {
            things(rest)
        }
        _ => false,
    }
}

fn rest_of<'a>(rest: &'a [&'a str], verb: &str) -> Option<&'a [&'a str]> {
    is(
        verb,
        "suchen finden zeigen öffnen anklicken klicken drücken lesen vorlesen spielen \
        abspielen buchen bestellen kaufen reservieren vergleichen sortieren filtern \
        wählen markieren löschen schicken senden schließen kopieren übersetzen \
        starten nehmen erklären",
    )
    .then_some(rest)
}

/// "What are you doing?", "is anything still running?" They ask about the
/// work, not about the screen.
pub fn progress(line: &str) -> bool {
    let words: Vec<_> = line
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let words = refusal::skip(&words, refusal::opens);
    matches!(
        words.first(),
        Some(&("what" | "how" | "are" | "is" | "anything" | "was" | "wie" | "bist"))
    ) && words.iter().all(|w| {
        is(
            w,
            "what how are is s re you have ve got it the search that doing working \
            busy running going up on to with at in background far still right now \
            moment currently anything along getting was wie weit bist du machst \
            gerade läuft läufts",
        )
    }) && words.iter().any(|w| {
        is(
            w,
            "doing working busy running going far up getting weit machst läuft läufts",
        )
    })
}

fn question(words: &[&str]) -> bool {
    let has = |list: &[&str]| words.iter().any(|w| list.contains(w));
    if has(&["hell", "heck", "fuck", "earth", "teufel", "hölle"]) {
        return false;
    }
    // "Why did you do that?" complains about the work. "What did you find?"
    // asks for its result.
    if has(&["you", "du", "your", "dein", "dich"]) {
        return progress(&words.join(" "))
            || matches!(
                words,
                [
                    "do" | "did" | "have" | "can" | "what" | "which" | "hast",
                    ..
                ]
            ) && (matches!(words, ["do" | "does", "you", "have", ..])
                || has(&[
                    "see",
                    "find",
                    "found",
                    "finish",
                    "finished",
                    "know",
                    "think",
                    "read",
                    "gefunden",
                    "recommend",
                    "mean",
                ]))
                && !has(&["want", "shut", "mind"]);
    }
    let verb = |w: &str| {
        is(
            w,
            "is are does do did was were has have can could will would should s costs \
            cost means don doesn didn isn aren won",
        )
    };
    match words {
        // "I can't find the price."
        ["i", "can", "t", "find" | "see", rest @ ..] => named(rest),
        ["what", "a" | "an" | "now" | "if" | "ever", ..] => false,
        ["what" | "which" | "whose", rest @ ..] => rest.len() > 1 && rest.iter().any(|w| verb(w)),
        ["how", "much" | "many" | "far" | "long" | "old" | "big" | "often" | "late" | "high", _, ..] => {
            true
        }
        ["who", _, _, ..] => true,
        ["how" | "where" | "when" | "why", w, _, ..] => verb(w),
        ["do", "it" | "that" | "this", ..] => false,
        ["was", "ist" | "sind" | "kostet" | "kosten" | "bedeutet" | "heißt" | "steht" | "gibt", _, ..] => {
            true
        }
        ["is" | "are" | "does" | "do" | "did" | "has" | "have" | "can" | "could" | "should"
        | "will" | "would" | "was" | "were", subject, _, ..] => is(
            subject,
            "it there the this that a an any my i we these those they he she all \
                    anything one breakfast free",
        ),
        ["wie" | "wo" | "wann" | "wer" | "warum" | "wieviel" | "welche" | "welcher" | "welches"
        | "welchen", _, _, ..] => true,
        ["ist" | "sind" | "gibt" | "hat" | "kostet" | "kann" | "darf", "das" | "der" | "die" | "es" | "da" | "hier" | "ich" | "ein" | "eine", _, ..] => {
            true
        }
        _ => false,
    }
}

fn kind(p: Part, answered: bool) -> Kind {
    let words = p.words;
    if words.is_empty() {
        return Kind::Nothing;
    }
    if goes_on(words) || refusal::goes_on(words) {
        return Kind::GoesOn;
    }
    if matches!(words, ["don", "t", "worry"]) {
        return Kind::Nothing;
    }
    if refusal::regrets(words) {
        return Kind::Refuse;
    }
    let found = refusal::start(words).filter(|_| !words.starts_with(&["don", "t", "forget", "to"]));
    if let Some((start, rest)) = found {
        return match start {
            Start::Stop if refusal::until(rest) && answered => Kind::Refuse,
            Start::Stop if refusal::until(rest) => Kind::GoesOn,
            // "Cancel culture" and "stop sign" are stops to us.
            Start::Stop => Kind::Stop(start),
            // "Pause the music."
            Start::Hold if refusal::owns(words, p.caps) => Kind::Stop(start),
            Start::Hold | Start::Settle => Kind::Refuse,
            // "Drop it in the basket."
            Start::Refuse if order(words, answered) => Kind::Order,
            Start::Refuse if refusal::withdraws(words) || refusal::only(rest) => Kind::Refuse,
            Start::Refuse => Kind::Limit,
        };
    }
    if choice(words) || instead(p) {
        return Kind::Choice;
    }
    let ask = asking(words);
    let polite = ask.len() < words.len();
    if polite {
        if goes_on(ask) {
            return Kind::GoesOn;
        }
        if let Some((start @ (Start::Stop | Start::Refuse), _)) = refusal::start(ask) {
            return Kind::Stop(start);
        }
    }
    if refusal::orders(words) && words.iter().all(|w| refusal::thing(w)) {
        return Kind::Stop(Start::Stop);
    }
    // "Can we stop this?" is not a question.
    if words
        .iter()
        .any(|w| matches!(*w, "you" | "we" | "du" | "wir"))
        && refusal::orders(words)
    {
        return Kind::Stop(Start::Stop);
    }
    if puts_away(ask) || order(ask, answered) || german(ask, answered, polite) {
        return if denies(ask) {
            Kind::Refuse
        } else {
            Kind::Order
        };
    }
    if matches!(ask, ["tell", "me" | "us", rest @ ..] if question(rest)) || question(words) {
        return Kind::Question;
    }
    if words
        .iter()
        .any(|w| matches!(*w, "myself" | "yourself" | "selbst" | "selber"))
    {
        return Kind::Talk;
    }
    match words {
        // "I am looking for a hotel in Leeds."
        ["i" | "we", "m" | "am" | "are" | "re", "looking" | "searching", "for", rest @ ..]
        | ["ich", "suche", rest @ ..]
            if named(rest) =>
        {
            Kind::Order
        }
        ["i", "want", "to", "find" | "know" | "see", rest @ ..] if named(rest) => Kind::Order,
        ["ich", "brauche", "ein" | "eine" | "einen", noun, "in" | "nach" | "für" | "ab" | "bei", _, ..]
            if !small(noun) =>
        {
            Kind::Order
        }
        ["i" | "we", "want" | "need", "a" | "an", rest @ ..]
        | ["i" | "we", "d" | "would", "like", "a" | "an", rest @ ..]
            if rest
                .iter()
                .zip(&p.caps[p.caps.len() - rest.len()..])
                .skip(1)
                .any(|(w, cap)| *cap && !small(w)) =>
        {
            Kind::Order
        }
        // "It should have a pool."
        ["it" | "they", "should" | "must" | "needs" | "need", ..] => Kind::Detail,
        ["we", "are" | "re", n, ..] if number(n) => Kind::Detail,
        ["i" | "he" | "she" | "it" | "we" | "they" | "my" | "let", ..] => Kind::Talk,
        ["no" | "kein" | "keine" | "keinen", rest @ ..] if named(rest) => Kind::Detail,
        [w, ..] if detail(w) && named(words) => Kind::Detail,
        [w, rest @ ..]
            if is(
                w,
                "preferably ideally maybe somewhere something cheap quiet that \
                   which am also",
            ) && named(rest)
                && !matches!(rest[0], "s" | "is" | "was" | "ll") =>
        {
            Kind::Detail
        }
        [n, ..] if number(n) && named(words) => Kind::Detail,
        _ => Kind::Talk,
    }
}

/// "But don't click anything", "and that's all" and "aber buche es nicht" say
/// how far the order in front of them goes. "But leave it" takes it back.
fn limits(words: &[&str]) -> bool {
    match refusal::start(words) {
        Some((Start::Refuse, [verb, rest @ ..])) => {
            is(verb, "click press touch type open") && rest.contains(&"anything")
        }
        Some((Start::Settle, rest)) => {
            rest.is_empty() && matches!(words, ["that", "s" | "is", "all" | "it"])
        }
        Some(_) => false,
        None => words.last() == Some(&"nicht"),
    }
}

/// The fillers and answers in front of a part. "Wait for it" needs its first
/// word.
fn lead(words: &[&str]) -> usize {
    let at = words.len() - refusal::skip(words, refusal::opens).len();
    (0..at).find(|&i| lets(&words[i..])).unwrap_or(at)
}

/// A word in front of "stop" that makes it a name: "the bus stop".
fn titles(w: &str, next: &str) -> bool {
    matches!(next, "stop" | "stopp" | "halt") && refusal::noun(w)
        || !refusal::answers(next) && matches!(w, "book" | "song" | "film")
        // "At the last moment", "a coffee pause".
        || matches!(next, "pause" | "moment") && (small(w) && !is(w, "it es up") || refusal::noun(w) || w == "last")
        || is(
            w,
            "called named titled for play press click tap on button auf t with to \
               that of not never nicht and or has have klick drück am beim zum vom",
        )
}

/// Where "find me a hotel no stop" and "book it I changed my mind" take
/// themselves back.
fn taken_back(p: Part) -> Option<usize> {
    (1..p.words.len()).find(|&i| {
        let (before, rest) = (p.words[i - 1], &p.words[i..]);
        // "One I can cancel."
        if p.words[..i].ends_with(&["i", "can"]) {
            return false;
        }
        if takes_back(p.words, i) {
            return true;
        }
        let rest = refusal::before_reason(rest);
        let Some(first) = rest.first() else {
            return false;
        };
        (refusal::stop_word(first)
            || is(
                first,
                "no nope nein nee ne nö wait warte actually forget vergiss never nevermind \
                 lass doch hold don dont ach nah just spaß kidding pause moment",
            ))
            // "The cheapest one stop", but not "with one stop".
            && (!titles(before, first)
                || before == "t" && !negates(&p.words[..i])
                || matches!(p.words[..i], [.., "the", _, "one"] | [.., "the" | "this" | "that", "one"]))
            && {
                let tail = refusal::skip(rest, refusal::opens);
                let turns = |w: &&str| refusal::answers(w) || is(w, "wait warte");
                tail.is_empty() && rest.iter().any(turns)
                    || refusal::pure(rest).is_some()
                    || refusal::start(tail)
                        .is_some_and(|(s, rest)| s != Start::Stop && refusal::only(rest))
            }
    })
}

/// A whole phrase such as "leave it" or "I changed my mind". One word such as
/// "stop" can also be a name or a button.
fn takes_back(words: &[&str], at: usize) -> bool {
    let (before, rest) = (words[at - 1], &words[at..]);
    // "Play let it go", "reply that I changed my mind", "a train in a moment".
    let quoted = is(before, "called named titled of to about why when if play")
        || is(before, "that dass") && is(words[0], "reply answer say tell text antworte sag sage")
        || before == "in" && is(rest[0], "a one")
        || is(before, "he she they it that") && rest[0] == "changed";
    let phrase = || {
        matches!(rest, [w, "it" | "that" | "this", ..] if refusal::stop_word(w))
            || refusal::start(rest).is_some_and(|(_, tail)| rest.len() > tail.len() + 1)
    };
    !quoted
        && !part_of_it(&words[..at], rest)
        && !limits(rest)
        && (refusal::regrets(rest)
            || matches!(rest, ["wait", "for", "me"] | ["warte", "auf", "mich"])
            || phrase() && refusal::thought(rest, Some(before)).is_some())
}

/// Where "leave the first one and open the second" begins its second order.
fn joins(p: Part) -> Option<usize> {
    (1..p.words.len().saturating_sub(1)).find(|&i| {
        let rest = refusal::skip(&p.words[i + 1..], refusal::opens);
        match p.words[i] {
            "but" | "aber" | "sondern" => true,
            "and" | "then" | "und" | "dann" => {
                goes_on(rest)
                    || refusal::start(rest).is_some()
                    || order(rest, false)
                    || german(rest, false, false)
                    || question(rest)
            }
            _ => false,
        }
    })
}

/// What the sentence asks for.
pub fn meaning(text: &str) -> Meaning {
    let (found, order) = words(text);
    // "Next workspace" and "stop the music" are commands for the desktop.
    let open = matches!(
        found,
        Meaning::Unclear | Meaning::Stop(Refusal::Named { thing: true })
    );
    let command = || match crate::commands::command(text)? {
        // "Open the"
        crate::Tool::OpenApp { .. } => None,
        tool => Some(tool),
    };
    if open && !order && !crate::address::pauses(text) && command().is_some() {
        return Meaning::Asks;
    }
    found
}

/// Whether the first words of a sentence leave it open what becomes of the
/// work under way. "Find" and "what" already say that it can go on.
pub fn open(text: &str) -> bool {
    let line = text.to_lowercase();
    let words: Vec<_> = line
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let rest = refusal::skip(&words, refusal::opens);
    if rest.is_empty() {
        return !words.is_empty() && words != ["please"];
    }
    !asking(rest).first().is_some_and(|w| {
        is(
            w,
            "find search look show open close click press tap type write scroll read tell play \
             book buy sort circle highlight mark put hide what which how where when who why is \
             are does do did such suche finde zeig zeige öffne klick lies welche wie wo wann wer",
        )
    })
}

/// The parts between dots and commas, in small letters, and which words began
/// with a capital.
fn clauses(text: &str) -> Vec<(Vec<String>, Vec<bool>)> {
    // "Find me, uh, a train to York."
    let mut kept: Vec<&str> = Vec::new();
    for word in text.split_whitespace() {
        let bare = word
            .trim_matches(|c: char| !c.is_alphanumeric())
            .to_lowercase();
        if is(bare.as_str(), "uh um uhm er erm äh ähm öh") {
            if let Some(last) = kept.last_mut() {
                *last = last.trim_end_matches(',');
            }
        } else {
            kept.push(word);
        }
    }
    let text = kept.join(" ").replace('\u{2019}', "'");
    let mut clauses: Vec<(Vec<String>, Vec<bool>)> = Vec::new();
    // A dot or a comma ends a part only before a space: "github.com", "4.50".
    let mut chars = text.chars().peekable();
    let mut text = String::with_capacity(text.len());
    while let Some(c) = chars.next() {
        let inside = matches!(c, '.' | ',') && chars.peek().is_some_and(|n| n.is_alphanumeric());
        text.push(if inside { ' ' } else { c });
    }
    for clause in text.split([
        ',', '.', ';', ':', '!', '?', '\n', '\u{2026}', '\u{2013}', '\u{2014}',
    ]) {
        let words = clause
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty());
        let (low, caps) = words
            .map(|w| (w.to_lowercase(), w.starts_with(char::is_uppercase)))
            .unzip();
        clauses.push((low, caps));
    }
    clauses
}

/// "Don't", but not "AT&T".
fn negates(words: &[&str]) -> bool {
    matches!(words, [.., w, "t"] if is(w, "don doesn didn can won wouldn shouldn couldn isn"))
}

/// Whether the words in front make "stop" or "a moment" part of the request: "the
/// bus stop", "for a moment", "don't stop". Anything less clear is a second thought,
/// also "called stop" and "press stop".
fn part_of_it(before: &[&str], words: &[&str]) -> bool {
    let stops = is(words[0], "stop stopp halt");
    match before {
        [.., "t"] => stops && negates(before),
        [.., "not" | "never" | "nicht"] => stops,
        [.., "bus" | "train" | "tram" | "pit" | "non"] => stops,
        [.., "for" | "für"] => is(words[0], "a one just einen ein"),
        _ => false,
    }
}

/// Whether somebody who asked for something had a second thought: "workspace 2,
/// stop", "focus Firefox but I changed my mind". Any words in front of it count
/// as a request, because a command does not always look like an order. With
/// `corrects`, "workspace 3, no, wait, 2" is a correction and not a second thought.
pub(crate) fn second_thought(text: &str, corrects: bool) -> bool {
    let clauses = clauses(text);
    let clauses: Vec<Vec<&str>> = clauses
        .iter()
        .map(|(w, _)| w.iter().map(String::as_str).collect())
        .collect();
    // Nobody asks for a desktop action in that many words, and this compares them
    // with each other on the main thread.
    if clauses.iter().map(Vec::len).sum::<usize>() > 100 {
        return true;
    }
    let said = |words: &[&str]| !words.iter().all(|w| refusal::polite(w));
    let mut asked = false;
    for (at, words) in clauses.iter().enumerate() {
        let more = || clauses[at + 1..].iter().any(|w| said(w));
        for i in 0..words.len() {
            let rest = &words[i..];
            let before = i.checked_sub(1).map(|i| words[i]);
            if !asked && !said(&words[..i]) || limits(rest) {
                continue;
            }
            // "Workspace 3 no wait 2", but not "nope the other one".
            let corrected = || {
                rest.last().is_some_and(|w| number(w))
                    && !rest.iter().any(|w| is(w, "the that this other"))
            };
            match refusal::thought(rest, before) {
                _ if refusal::regrets(rest) => return true,
                _ if part_of_it(&words[..i], rest) => {}
                // "Workspace 2, wait for me".
                _ if is(rest[0], "wait warte nope nah nein")
                    && (!corrects || !more() && !corrected()) =>
                {
                    return true
                }
                Some(Thought::Ends) => return true,
                Some(Thought::Waits) if !corrects || !more() => return true,
                _ => {}
            }
        }
        // "I changed my mind, take a screenshot" asks for something.
        let first = refusal::skip(words, refusal::opens);
        // So does "hold on I want to open the page", where "I" starts no reason.
        let cut = refusal::before_reason(first).len() < first.len() && !refusal::regrets(first);
        asked |= said(first) && (cut || refusal::thought(first, None).is_none());
    }
    false
}

/// What the words ask for, and whether an order or an answer is in them.
fn words(text: &str) -> (Meaning, bool) {
    let asks = text.trim_end().ends_with('?');
    let clauses = clauses(text);
    let clauses: Vec<(Vec<&str>, &[bool])> = clauses
        .iter()
        .filter(|(w, _)| !w.is_empty())
        .map(|(w, c)| (w.iter().map(String::as_str).collect(), c.as_slice()))
        .collect();
    let all: Vec<&str> = clauses
        .iter()
        .flat_map(|(w, _)| w.iter().copied())
        .collect();

    // The words behind "type here" are text. "Write to Anna, no, stop" is not.
    let ends = clauses.last().is_some_and(|(w, _)| {
        clauses.len() > 1
            && (refusal::pure(w).is_some() || refusal::skip(w, refusal::opens).is_empty())
    });
    if let ["type" | "write" | "dictate" | "schreib" | "schreibe" | "tippe" | "tipp", next, ..] =
        refusal::skip(&all, refusal::opens)
    {
        // "Schreib da nichts rein", "type is wrong".
        let rest = &refusal::skip(&all, refusal::opens)[1..];
        let at = rest
            .iter()
            .position(|w| !is(w, "da das es hier bitte bloß that it here there"));
        let refused = rest.len() < 6
            && !matches!(*next, "here" | "hier")
            && at.is_some_and(|i| {
                is(
                    rest[i],
                    "no not never nothing none nicht nichts nix kein keine keinen nie \
                     nirgends reicht",
                )
            });
        if refused || matches!(rest, ["is" | "was" | "s" | "ist", _]) {
            return (Meaning::Unclear, true);
        }
        if matches!(*next, "here" | "hier") || !ends {
            return (Meaning::Asks, true);
        }
    }
    let on = |words: &[&str]| refusal::goes_on(refusal::skip(words, refusal::opens));
    if let Some(refusal) = refusal::pure(&all).filter(|_| !clauses.iter().any(|(w, _)| on(w))) {
        return (Meaning::Stop(refusal), true);
    }

    let mut parts = Vec::new();
    for (words, caps) in &clauses {
        let mut p = Part {
            words,
            caps,
            joined: false,
        };
        // Every cut takes at least one word.
        while !p.words.is_empty() {
            let lead = lead(p.words);
            let body = p.from(lead);
            let cut = [taken_back(body), joins(body)].into_iter().flatten().min();
            let Some(cut) = cut else {
                parts.push(p);
                break;
            };
            parts.push(p.to(lead + cut));
            let joined = taken_back(body) != Some(cut);
            p = p.from(lead + cut + usize::from(joined));
            p.joined = joined;
        }
    }

    let mut now = Meaning::Unclear;
    let mut stop = None;
    let mut answered = false;
    let mut named_before = false;
    let mut not = false;
    let mut away = false;
    for p in parts {
        let lead = lead(p.words);
        let (head, body) = (p.to(lead), p.from(lead));
        let turns = |w: &&str| refusal::answers(w);
        // "No smoking" is about the hotel, "no, wait" is not.
        let thing = now.positive()
            && match p.words {
                ["no", "more" | "later" | "earlier" | "less" | "matter", _, ..] => true,
                ["no", rest @ ..] | ["but", "no", rest @ ..] => {
                    let rest = rest.strip_suffix(&["please"]).unwrap_or(rest);
                    (1..=2).contains(&rest.len())
                        && rest.iter().all(|w| !small(w) && !refusal::thing(w))
                        && !p.caps[1..].contains(&true)
                }
                _ => false,
            };
        if head.words.iter().any(turns) && !thing {
            answered = true;
            now = Meaning::Unclear;
        }
        // What follows can ask for something new. "Until tomorrow" does not.
        if head.words.iter().any(|w| matches!(*w, "wait" | "warte")) {
            now = Meaning::Unclear;
        }
        let swapped = not && body.thing();
        not = false;
        match kind(body, answered) {
            _ if thing => {}
            Kind::Nothing => {}
            Kind::Stop(start) => {
                stop = Some((start, refusal::owns(body.words, body.caps)));
                now = Meaning::Unclear;
            }
            Kind::Refuse if p.joined && now.positive() && limits(body.words) => {}
            Kind::Refuse => now = Meaning::Unclear,
            Kind::Limit => {
                not = matches!(body.words, ["not" | "nicht", ..]) && body.from(1).thing();
            }
            Kind::GoesOn if now.positive() => {}
            Kind::GoesOn => now = Meaning::GoesOn,
            Kind::Order => {
                away |= puts_away(body.words);
                now = if answered {
                    Meaning::Changes
                } else {
                    Meaning::Asks
                };
                named_before = true;
            }
            Kind::Choice if now == Meaning::Asks => {}
            Kind::Choice => now = Meaning::Changes,
            Kind::Question if now.positive() => {}
            Kind::Question => {
                now = if answered {
                    Meaning::Unclear
                } else {
                    Meaning::Question
                }
            }
            Kind::Talk if swapped => now = Meaning::Changes,
            // "What is this, a bus stop?"
            Kind::Talk if now == Meaning::Question && body.thing() => {}
            // "Find a pub in Cardiff, Wales."
            Kind::Talk
                if now == Meaning::Asks
                    && body.name()
                    && body.words.len() == 1
                    && english(&all) => {}
            Kind::Detail if now.positive() => {}
            Kind::Talk if away && now.positive() => {}
            // "Are dogs allowed?"
            Kind::Talk
                if asks
                    && !answered
                    && matches!(body.words, ["is" | "are" | "does" | "do" | "can", w, _, ..] if !small(w)) =>
            {
                now = Meaning::Question
            }
            Kind::Detail | Kind::Talk => now = Meaning::Unclear,
        }
    }
    let Some((_, cancels)) = stop else {
        return (now, named_before || answered);
    };
    let stop = Meaning::Stop(Refusal::Named {
        // "Cancel my booking" can be new work if nothing runs.
        thing: cancels && !answered && !named_before,
    });
    (stop, named_before || answered)
}

/// Single capitalised words are names in English, and any noun in German.
fn english(words: &[&str]) -> bool {
    let words = asking(refusal::skip(words, refusal::opens));
    order(words, false) && !german(words, false, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn each(list: &str, check: impl Fn(Meaning) -> bool) -> Vec<String> {
        assert!(list.lines().count() > 90);
        let wrong = list.lines().filter(|l| !check(meaning(l)));
        wrong.map(|l| format!("{l} {:?}", meaning(l))).collect()
    }

    /// Stops, refusals, talk to somebody else and half sentences, in English
    /// and German. `stops` is from a review, `more-stops` was written before
    /// this rule existed, and `talk` was written to get around it.
    #[test]
    fn nothing_goes_on_that_does_not_say_what_to_do() {
        let closed = |m| matches!(m, Meaning::Stop(_) | Meaning::Unclear);
        let asks = ["What are you doing? Question"];
        assert_eq!(each(include_str!("said/stops.txt"), closed), asks);
        assert!(each(include_str!("said/more-stops.txt"), closed).is_empty());
        assert_eq!(
            each(include_str!("said/talk.txt"), closed),
            // Nobody can hear from the words that these are not for Voice.
            [
                "No, the second floor. Changes",
                "Was machst du? Question",
                "Please find somebody else to annoy. Asks",
                "Play nice. Asks",
                "Two. Changes",
                "Not London, Anna. Changes",
            ]
        );
        // Voice goes by the same words in small letters or without marks.
        let mut wrong = Vec::new();
        for list in [
            include_str!("said/stops.txt"),
            include_str!("said/more-stops.txt"),
        ] {
            for line in list.lines() {
                let bare = line.replace([',', '.', '!', '?'], "");
                for text in [line.to_lowercase(), bare.to_lowercase(), bare] {
                    if meaning(&text).positive() {
                        wrong.push(text)
                    }
                }
            }
        }
        assert_eq!(wrong, [""; 0]);
    }

    /// Two more lists from a review. The second was written to get around the
    /// rule for a "no" behind the verb.
    #[test]
    fn a_no_behind_the_verb_is_no_order() {
        let open = |list: &'static str| {
            let mut wrong = Vec::new();
            for line in list.lines() {
                let bare = line.replace([',', '.', '!', '?'], "");
                for text in [line.to_lowercase(), bare.to_lowercase(), bare, line.into()] {
                    if meaning(&text).positive() && !wrong.contains(&line) {
                        wrong.push(line)
                    }
                }
            }
            wrong
        };
        // These may well be for somebody else in the room. Nothing says so.
        assert_eq!(
            open(include_str!("said/third-stops.txt")),
            [
                "Anna, can you open the window?",
                "Can you turn the kettle on, love?"
            ]
        );
        assert_eq!(
            open(include_str!("said/behind.txt")),
            [
                "Go and play outside.",
                "Close the door please.",
                "Close the window, it's cold.",
                "Help.",
                "Mach die Tür zu.",
                "Mach das Licht aus."
            ]
        );
        let mut wrong = Vec::new();
        for verb in "click press tap find open close select type write show book buy sort \
            filter mark draw hide save send reply delete remove drag search look scroll copy \
            start run call share play order print fill submit confirm subscribe"
            .split_ascii_whitespace()
        {
            for rest in [
                "nothing",
                "nothing else",
                "no more",
                "no more pages",
                "that no more",
                "none of them",
                "no further",
                "the first one never",
                "is enough",
                "is over",
                "is done",
                "is fine",
            ] {
                wrong.push(format!("{verb} {rest}"));
            }
        }
        for verb in "klick klicke drück such suche finde zeig öffne lies scroll spiel buch \
            bestell kauf reservier sortier filter wähl markier lösch schick sende schließ \
            kopier start schreib tipp mach geh nimm"
            .split_ascii_whitespace()
        {
            for rest in [
                "da nicht drauf",
                "das nicht an",
                "nicht auf den Knopf",
                "nichts mehr",
                "keine Hotels mehr",
                "da nichts rein",
                "bloß keine Werbung",
                "nirgends drauf",
                "das nie wieder",
                "das bitte nicht",
                "reicht",
                "ist genug",
            ] {
                wrong.push(format!("{verb} {rest}"));
            }
        }
        wrong.retain(|text| meaning(text).positive());
        // This is text for the page.
        assert_eq!(
            wrong,
            ["type the first one never", "write the first one never"]
        );
        for still in [
            "Find a hotel with no smoking",
            "Show me one that is not far",
            "Click no",
            "Click on no thanks",
            "Press the no button",
            "Klick auf nein",
            "Type here not today",
            "Next page please.",
            "Cheapest first.",
            "Nächste Seite.",
            "Don't click the first one, click the second one",
            "Klick nicht auf das erste, klick auf das zweite",
            "Such keine Hotels mehr, sondern such eine Pension",
        ] {
            assert!(meaning(still).positive(), "{still} {:?}", meaning(still));
        }
    }

    /// "But" can limit the order in front of it, or take it back.
    #[test]
    fn a_second_thought_takes_the_order_back() {
        for text in [
            "Book the hotel but I changed my mind",
            "Take a screenshot but I changed my mind because this is private",
            "Book the hotel but don't do that I changed my mind",
            "Buy it but leave it I'll do it myself",
            "Book the hotel, leave it for later",
            "Send the email but don't do that today",
            "Buch das Hotel aber lass das ich mache das selbst",
            "Book the hotel but I changed my mind about the trip",
            "Take a screenshot but don't do that because this is private",
            "Book it but leave it since Anna has one",
            "Mach einen Screenshot aber lass das weil es privat ist",
            "Take a screenshot but that's enough for today I think",
            "Open that but don't do that",
            "Open that but don't do anything",
            "Click it but leave it",
            "Open that and hold on",
            "Click it but pause",
            "Book it but that's enough",
            "Click that aber lass das",
            "Klick das an aber mach das nicht",
        ] {
            assert!(!meaning(text).positive(), "{text} {:?}", meaning(text));
        }
        for text in [
            "Find a hotel but don't book it",
            "Find a hotel but don't book it because I want to compare",
            "Find a hotel but don't click anything",
            "Fill in the form but don't submit",
            "Search for trains and that's all",
            "Suche ein Hotel aber buche es nicht",
        ] {
            assert_eq!(meaning(text), Meaning::Asks, "{text}");
        }
    }

    #[test]
    fn no_word_in_front_hides_a_second_thought() {
        for text in [
            "Switch to workspace 2 press stop",
            "Turn DND on click stop",
            "Next workspace tap stop",
            "Search the web for cats press stop",
            "Focus the Firefox window called wait",
            "Focus the Firefox window called leave it",
            "Take a screenshot named nope",
            "Search the web for AT&T stop",
            "Search the web for AT&T don't do that",
            "Focus Ice-T wait",
            "Hold on I want to open github.com, stop",
            "Hold on I want to open github.com, I changed my mind",
            "One moment I want to open sound settings, wait",
            "Stop I want to go to workspace 2, wait",
            "Leave it I want to switch to Firefox, stop",
        ] {
            assert!(second_thought(text, true), "{text}");
            assert!(second_thought(text, false), "{text}");
        }
        for text in [
            "I changed my mind, take a screenshot",
            "Hold on, open github.com",
            "Search the web for the next bus stop",
            "Don't stop the music",
        ] {
            assert!(!second_thought(text, true), "{text}");
        }
        for text in [
            "Buch das Hotel hör auf",
            "Buy it wait because this is private",
            "Send the email nope because this is private",
            "Send the email wait I'll check first",
            "Kauf es stopp weil es privat ist",
            "Book the hotel but don't click anything I changed my mind",
            "Book the hotel, wait until tomorrow",
            "Send the email, wait before sending",
            "Buch das Hotel, warte bis morgen",
        ] {
            assert!(!meaning(text).positive(), "{text} {:?}", meaning(text));
        }
    }

    #[test]
    fn a_second_thought_can_say_how_long() {
        for thought in [
            "stop", "hold on", "leave it", "wait", "stopp", "warte", "lass das",
        ] {
            for long in [
                "for a second",
                "for a moment",
                "for just a minute",
                "for an hour",
                "for now",
                "für einen Moment",
                "für eine Minute",
            ] {
                for order in ["Send the email", "Buy it", "Buch das Hotel"] {
                    for joint in [" ", ", ", ". ", " but "] {
                        let text = format!("{order}{joint}{thought} {long}");
                        assert!(!meaning(&text).positive(), "{text} {:?}", meaning(&text));
                        assert!(second_thought(&text, true), "{text}");
                    }
                }
            }
        }
        for text in [
            "Leave the window open for a moment",
            "Can you stop the music for a moment",
        ] {
            assert!(!second_thought(text, true), "{text}");
        }
        for text in [
            "Open the page, wait for a second and click the button",
            "Press the button, wait for one second and press it again",
        ] {
            assert_eq!(meaning(text), Meaning::Asks, "{text}");
        }
    }

    #[test]
    fn a_second_thought_needs_no_punctuation() {
        for order in [
            "Send the email",
            "Book the hotel",
            "Buy it",
            "Pay the bill",
            "Click the send button",
            "Submit the form",
            "Schick die Mail ab",
            "Buch das Hotel",
        ] {
            for thought in [
                "I changed my mind",
                "I've changed my mind",
                "leave it",
                "leave it for later",
                "forget it",
                "never mind",
                "hold on",
                "wait for me",
                "let it go",
                "don't do that",
                "that's enough",
                "lass das",
                "warte auf mich",
                "ich hab es mir anders überlegt",
            ] {
                let text = format!("{order} {thought}");
                assert!(!meaning(&text).positive(), "{text} {:?}", meaning(&text));
            }
        }
        // The phrase is a name or somebody's words.
        for text in [
            "Play let it go",
            "Find the lyrics of let it go",
            "Read the article about why he changed my mind",
            "Send Anna a message to wait for me",
            "Search for songs called leave it",
            "Find a train in a moment",
            "Find a train with one stop",
            "Find the next bus stop",
            "Open the page and leave it open",
        ] {
            assert_eq!(meaning(text), Meaning::Asks, "{text}");
        }
    }

    #[test]
    fn ordinary_requests_still_work() {
        let open = |m| m == Meaning::Question || Meaning::positive(m);
        assert_eq!(each(include_str!("said/orders.txt"), open), [""; 0]);
        let stopped = each(include_str!("said/requests.txt"), |m| {
            // New work if nothing runs: "cancel my booking".
            open(m) || m == Meaning::Stop(Refusal::Named { thing: true })
        });
        // These cost one more sentence.
        assert_eq!(
            stopped,
            [
                "cancel culture article Stop(Named { thing: false })",
                "the stop sign picture Unclear",
                "Actually, that's great. Unclear",
                "Don't accept cookies. Unclear",
                "Don't scroll so fast. Unclear",
            ]
        );
    }
}
