//! Simple German requests in the words the English grammar knows. App names
//! and search words stay as they were said. Anything else returns None.

fn noun(words: &[&str]) -> Option<&'static str> {
    let words = match words {
        ["den" | "die" | "das" | "der" | "dem" | "mein" | "meine" | "meinen", rest @ ..] => rest,
        words => words,
    };
    Some(match words {
        ["nachtlicht" | "nachtmodus" | "blaulichtfilter"] => "night light",
        ["nicht", "stören"] | ["bitte", "nicht", "stören"] => "do not disturb",
        ["dunkelmodus"] | ["dunklen" | "dunkler" | "dunkle", "modus"] | ["dark", "mode"] => {
            "dark mode"
        }
        ["ton" | "sound" | "lautstärke"] => "sound",
        _ => return None,
    })
}

fn state(word: &str) -> Option<&'static str> {
    match word {
        "ein" | "an" => Some("on"),
        "aus" | "ab" => Some("off"),
        _ => None,
    }
}

pub(crate) fn english(words: &[&str]) -> Option<String> {
    let mut words = words;
    loop {
        words = match words {
            ["bitte" | "mal" | "jetzt" | "schnell" | "also" | "und" | "dann", rest @ ..]
            | [rest @ .., "bitte" | "mal" | "jetzt" | "schnell" | "danke"]
            | [rest @ .., "für", "mich"] => rest,
            _ => break,
        }
    }
    let whole = words.join(" ");
    if let Some(fixed) = fixed(&whole) {
        return Some(fixed.into());
    }
    // "Nicht öffnen" and "öffne Firefox nicht" ask for nothing.
    if words.contains(&"nicht") && !whole.contains("nicht stören") {
        return None;
    }
    let plain = |words: &[&str]| {
        let words: Vec<_> = words
            .iter()
            .copied()
            .filter(|w| !matches!(*w, "bitte" | "mal" | "mir"))
            .collect();
        match &words[..] {
            ["den" | "die" | "das" | "der" | "mein" | "meine" | "meinen", rest @ ..]
                if !rest.is_empty() =>
            {
                rest
            }
            words => words,
        }
        .join(" ")
    };
    match words {
        ["öffne" | "starte" | "öffnen" | "start", name @ ..] => match name {
            [name @ .., "in", "einem", "neuen", "fenster"] => {
                Some(format!("open {} in a new window", plain(name)))
            }
            ["ein", "neues", name @ .., "fenster"] => {
                Some(format!("open a new {} window", plain(name)))
            }
            [] => None,
            name => Some(format!("open {}", plain(name))),
        },
        ["mach" | "mache", name @ .., "auf"] if !name.is_empty() => {
            Some(format!("open {}", plain(name)))
        }
        ["zeig" | "zeige", "mir" | "mal", name @ ..] => Some(format!("show me {}", plain(name))),
        ["geh" | "gehe" | "wechsle" | "wechsel", "zu" | "zum" | "zur" | "auf", "arbeitsfläche" | "arbeitsbereich" | "desktop", n] => {
            Some(format!("go to workspace {}", number(n)))
        }
        ["geh" | "gehe" | "bring" | "wechsle" | "wechsel", "mich" | "mal", "zu" | "zum" | "zur", name @ ..]
        | ["geh" | "gehe" | "wechsle" | "wechsel", "zu" | "zum" | "zur" | "auf", name @ ..] => {
            Some(format!("go to {}", plain(name)))
        }
        ["kannst" | "könntest" | "kannste" | "würdest", "du", rest @ ..] => {
            let rest: Vec<_> = rest
                .iter()
                .copied()
                .filter(|w| !matches!(*w, "bitte" | "mal" | "mir"))
                .collect();
            infinitive(&rest)
        }
        ["ich", "möchte" | "will" | "würde" | "brauche", rest @ ..] => {
            let rest = rest
                .strip_prefix(&["gern"])
                .or(rest.strip_prefix(&["gerne"]))
                .unwrap_or(rest);
            infinitive(rest)
        }
        ["schalte" | "schalt" | "mach" | "mache", thing @ .., last] if state(last).is_some() => {
            Some(format!("turn {} {}", state(last)?, noun(&strip(thing))?))
        }
        ["aktiviere", thing @ ..] => Some(format!("turn on {}", noun(&strip(thing))?)),
        ["deaktiviere", thing @ ..] => Some(format!("turn off {}", noun(&strip(thing))?)),
        ["stell" | "stelle" | "setz" | "setze", "die", rest @ ..] => level(rest),
        ["such" | "suche", "im", "internet" | "web" | "netz", "nach", query @ ..]
        | ["such" | "suche", "nach", query @ .., "im", "internet" | "web" | "netz"]
        | ["such" | "suche" | "google", "nach", query @ ..]
        | ["such" | "suche", "mal", "nach", query @ ..]
            if !query.is_empty() =>
        {
            Some(format!("search for {}", query.join(" ")))
        }
        ["besuche", name @ ..] if !name.is_empty() => Some(format!("visit {}", plain(name))),
        [thing @ .., last] if state(last).is_some() && noun(thing).is_some() => {
            Some(format!("{} {}", noun(thing)?, state(last)?))
        }
        _ => level(words).or_else(|| infinitive(words)),
    }
}

fn strip<'a>(words: &[&'a str]) -> Vec<&'a str> {
    words
        .iter()
        .copied()
        .filter(|w| !matches!(*w, "bitte" | "mal"))
        .collect()
}

fn number(word: &str) -> &str {
    match word {
        "eins" => "1",
        "zwei" => "2",
        "drei" => "3",
        "vier" => "4",
        "fünf" => "5",
        "sechs" => "6",
        "sieben" => "7",
        "acht" => "8",
        "neun" => "9",
        "zehn" => "10",
        word => word,
    }
}

fn level(words: &[&str]) -> Option<String> {
    let (thing, n) = match words {
        [thing, "auf", n] | [thing, "auf", n, "prozent"] | [thing, n, "prozent"] => (*thing, *n),
        _ => return None,
    };
    let thing = match thing {
        "lautstärke" => "volume",
        "helligkeit" => "brightness",
        _ => return None,
    };
    let n = match n {
        "zehn" => "10",
        "zwanzig" => "20",
        "dreißig" => "30",
        "vierzig" => "40",
        "fünfzig" => "50",
        "sechzig" => "60",
        "siebzig" => "70",
        "achtzig" => "80",
        "neunzig" => "90",
        "hundert" => "100",
        n => n.trim_end_matches('%'),
    };
    Some(format!("set {thing} to {n} percent"))
}

/// "Firefox öffnen" puts the verb last.
fn infinitive(words: &[&str]) -> Option<String> {
    if let Some(fixed) = fixed(&words.join(" ")) {
        return Some(fixed.into());
    }
    // A question or a second clause keeps its other words. Do not guess.
    if matches!(
        words.first(),
        Some(
            &("soll"
                | "wie"
                | "was"
                | "wann"
                | "warum"
                | "wer"
                | "wo"
                | "ich"
                | "wir"
                | "kann"
                | "darf"
                | "muss")
        )
    ) {
        return None;
    }
    match words {
        [name @ .., "öffnen" | "starten" | "aufmachen"] if !name.is_empty() => {
            let name = match name {
                ["den" | "die" | "das" | "der" | "mein" | "meine" | "meinen", rest @ ..]
                    if !rest.is_empty() =>
                {
                    rest
                }
                name => name,
            };
            Some(format!("open {}", name.join(" ")))
        }
        [thing @ .., "einschalten" | "anschalten" | "anmachen" | "aktivieren"] => {
            Some(format!("turn on {}", noun(thing)?))
        }
        [thing @ .., "ausschalten" | "ausmachen" | "deaktivieren"] => {
            Some(format!("turn off {}", noun(thing)?))
        }
        _ => None,
    }
}

fn fixed(whole: &str) -> Option<&'static str> {
    Some(match whole {
        "was kannst du"
        | "was kannst du alles"
        | "was kannst du tun"
        | "was kannst du machen"
        | "hilfe"
        | "was kann ich sagen" => "what can you do",
        "lauter" | "mach lauter" | "mach es lauter" => "louder",
        "leiser" | "mach leiser" | "mach es leiser" => "quieter",
        "stumm" | "stummschalten" | "ton aus" | "ton ausschalten" | "schalte den ton aus" => "mute",
        "ton an" | "ton einschalten" | "schalte den ton ein" | "schalte den ton an" => "unmute",
        "heller" | "mach heller" | "mach es heller" => "brighter",
        "dunkler" | "mach dunkler" => "dimmer",
        "bildschirm sperren"
        | "sperre den bildschirm"
        | "sperr den bildschirm"
        | "den bildschirm sperren"
        | "computer sperren"
        | "sperre den computer" => "lock the screen",
        "herunterfahren" | "computer herunterfahren" | "fahre den computer herunter" => "shut down",
        "neu starten" | "neustart" | "computer neu starten" | "starte den computer neu" => {
            "restart"
        }
        "abmelden" | "melde mich ab" | "mich abmelden" => "log out",
        "musik abspielen" | "spiel musik" | "spiele musik" | "musik an" | "spiel die musik ab" => {
            "play music"
        }
        "musik pausieren" | "pausiere die musik" | "musik anhalten" | "stopp die musik"
        | "musik aus" | "musik stoppen" => "pause music",
        "nächstes lied" | "nächster titel" | "nächster song" | "das nächste lied" => {
            "next song"
        }
        "voriges lied" | "vorheriges lied" | "letztes lied" => "previous song",
        "fenster minimieren"
        | "minimiere das fenster"
        | "minimiere dieses fenster"
        | "dieses fenster minimieren" => "minimize this window",
        "fenster maximieren"
        | "maximiere das fenster"
        | "maximiere dieses fenster"
        | "dieses fenster maximieren" => "maximize this window",
        "fenster schließen"
        | "dieses fenster schließen"
        | "das fenster schließen"
        | "schließe das fenster"
        | "schließe dieses fenster"
        | "schließ das fenster"
        | "schließ dieses fenster" => "close this window",
        "bildschirmfoto"
        | "mach ein bildschirmfoto"
        | "mache ein bildschirmfoto"
        | "mach einen screenshot" => "take a screenshot",
        "nicht stören" | "bitte nicht stören" => "do not disturb",
        "vollbild" => "full screen",
        _ => return None,
    })
}
