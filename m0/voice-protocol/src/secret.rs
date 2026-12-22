//! What must not get into a file or to a model. Speech has no field names, so
//! this looks for the name of a secret next to something that can be its
//! value. The name alone is no secret, and neither is a number that counts
//! something. It cannot find every secret, and Settings says so.
use crate::recall::words;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Secret {
    /// The words contain the secret itself.
    Given,
    /// They are about one, such as "how do I change my password?".
    Mentioned,
}

/// Names of things that nobody should find in a file. The voice process has
/// the same names for fields on the screen, and a test there compares them.
const NAMES: [&str; 33] = [
    "password",
    "passwords",
    "passcode",
    "passphrase",
    "pin",
    "puk",
    "card number",
    "cardholder",
    "credit card",
    "debit card",
    "security code",
    "verification code",
    "access code",
    "login code",
    "recovery code",
    "recovery key",
    "one time",
    "seed phrase",
    "api key",
    "secret key",
    "cvv",
    "cvc",
    "otp",
    "iban",
    "passwort",
    "kennwort",
    "kartennummer",
    "geheimzahl",
    "sicherheitscode",
    "bestätigungscode",
    "einmalcode",
    "kreditkarte",
    "bank account",
];
/// "The error code is 404" is no secret. German writes these as one word.
const PUBLIC_CODE: &str =
    " error status http promo discount coupon voucher dialing dialling calling \
    rabatt gutschein exit area country zip postal source qr bar dress morse \
    hex color colour product html fehler post quell länder farb strich uni op de en vs geo g byte \
    trans hash ";
/// Only these numbers are. "My number" is for the phone.
const SECRET_NUMBER: &str = " card account security tax passport id insurance licence license \
    bank social routing konto karten kreditkarten steuer ausweis personalausweis reisepass \
    versicherungs sozialversicherungs krankenversicherungs depot führerschein ";
const SECRET_KEY: &str = " wifi wlan network security licence license product recovery \
    encryption secret private access api activation netzwerk sicherheits lizenz aktivierungs \
    wiederherstellungs ";
/// What people say about a password without saying it.
const ABOUT: &str = " not wrong too gone missing expired weak strong safe secure long short saved \
    stored needed required correct incorrect invalid old new on in at a an something better \
    different changed lost the same leaked stolen hacked exposed empty blank hidden visible \
    written yesterday today tomorrow already again nicht falsch ein eine einen etwas neu alt weg \
    zu abgelaufen leer gestern heute morgen schon for of from and or with und oder für von please broken case kaputt lang kurz sicher stark schwach richtig \
    blocked difficult hard easy complicated simple geheim then so but because dann aber weil what \
    when where who why how which was wie wo wann warum can could should do does did is are ist i \
    you it ich du es ";
/// Names that people write with a number and no space: "Windows11", "Office365".
const PRODUCTS: &str =
    " windows office microsoft iphone ipad ios macos android galaxy pixel ubuntu \
    fedora debian chrome firefox auth oauth web fritzbox speedport ";
/// "The password manager"
const THINGS: &str =
    " manager managers settings rules reset generator hashing hash field policy page security \
    strength protection app tips length entropy storage file list vault prompt dialog box \
    recovery requirements prompts protected sensitive ";

fn has(list: &str, word: &str) -> bool {
    list.contains(&format!(" {word} "))
}

#[derive(Clone, Copy, PartialEq)]
enum Name {
    /// Any word can be its value.
    Word,
    /// Its value has digits.
    Digits,
}

struct Said {
    low: String,
    /// A pause or a colon follows.
    pause: bool,
    colon: bool,
    /// "Windows11"
    product: bool,
}

/// "PIN:4711" and "password=hunter2" are two words, "18:30" and "https://" one.
fn assigned(own: &str) -> impl Iterator<Item = &str> {
    let at = own.find([':', '=']).filter(|at| {
        own[..*at].chars().all(char::is_alphabetic) && own[at + 1..].starts_with(|c: char| c != '/')
    });
    let (name, value) = own.split_at(at.map_or(own.len(), |at| at + 1));
    [name, value].into_iter().filter(|w| !w.is_empty())
}

fn split(text: &str) -> Vec<Said> {
    let mut all: Vec<Said> = vec![];
    for own in text.split_whitespace().flat_map(assigned) {
        let Some(low) = words(own).pop() else {
            continue;
        };
        let pause = own.ends_with([',', ':', '=', '-']);
        let colon = pause && !own.ends_with(',');
        let letters = low.trim_end_matches(|c: char| c.is_ascii_digit());
        // A password can start with a capital too, so "Hunter2" is one unless
        // the words say that it is what the password is for.
        let named = has(PRODUCTS, letters)
            || all
                .last()
                .is_some_and(|w| !w.pause && has(" for on since using für auf seit ", &w.low));
        let product = low == "1password"
            || named
                && own.starts_with(char::is_uppercase)
                && own
                    .trim_matches(|c: char| !c.is_alphanumeric())
                    .trim_end_matches(|c: char| c.is_ascii_digit())
                    .chars()
                    .all(char::is_alphabetic);
        let low = low.replace("wi-fi", "wifi").replace("wlan-", "wlan");
        // The speech model writes some names in two parts.
        let before = all.last().map_or("", |w| w.low.as_str());
        let whole = match (before, low.as_str()) {
            ("wi", "fi") => true,
            ("pass" | "kenn", _) => ["word", "code", "phrase", "wort"]
                .iter()
                .any(|end| low.starts_with(end)),
            _ => false,
        };
        // "My password's bluehorse"
        let (low, is) = match low.strip_suffix("'s") {
            Some(name) if name.ends_with("word") || name.ends_with("code") || name == "pin" => {
                (name.to_owned(), true)
            }
            _ => (low, false),
        };
        match all.last_mut().filter(|_| whole) {
            Some(last) => {
                last.low += &low;
                (last.pause, last.colon) = (pause, colon);
            }
            None => all.push(Said {
                low,
                pause,
                colon,
                product,
            }),
        }
        if is {
            all.push(Said {
                low: "is".into(),
                pause: false,
                colon: false,
                product: false,
            });
        }
    }
    all
}

/// Whether the word at this place names a secret.
fn name(all: &[Said], at: usize) -> Option<Name> {
    let word = all[at].low.as_str();
    let before = at.checked_sub(1).map_or("", |i| all[i].low.as_str());
    let ends = |ends: &[&str]| ends.iter().any(|end| word.ends_with(end));
    if ends(&[
        "password",
        "passwords",
        "passwort",
        "kennwort",
        "passphrase",
    ]) {
        return Some(Name::Word);
    }
    if word == "phrase" && has(" recovery seed backup secret ", before) {
        return Some(Name::Word);
    }
    for key in ["key", "schlüssel"] {
        match word.strip_suffix(key) {
            Some("") if has(SECRET_KEY, before) => return Some(Name::Word),
            Some(kind) if has(SECRET_KEY, kind) => return Some(Name::Word),
            _ => {}
        }
    }
    let digits = match word {
        "pin" | "puk" | "cvv" | "cvc" | "tan" | "otp" | "iban" | "geheimzahl" | "key"
        | "schlüssel" | "combination" | "kombination" | "digits" | "ziffern" => true,
        "number" | "nummer" => has(SECRET_NUMBER, before),
        "code" | "codes" => !has(PUBLIC_CODE, before),
        _ => {
            let kind = |end| word.strip_suffix(end);
            kind("code").is_some_and(|k| !has(PUBLIC_CODE, k))
                || kind("nummer").is_some_and(|k| has(SECRET_NUMBER, k))
                || kind("pin").is_some_and(|k| has(" bank karten handy sim wlan ", k))
        }
    };
    digits.then_some(Name::Digits)
}

pub fn secret(text: &str) -> Option<Secret> {
    let all = split(text);
    if given(text, &all) {
        return Some(Secret::Given);
    }
    let words: Vec<_> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect();
    let line = format!(" {} ", words.join(" "));
    let mentioned = NAMES.iter().any(|name| line.contains(&format!(" {name} ")))
        || (0..all.len()).any(|at| name(&all, at) == Some(Name::Word));
    mentioned.then_some(Secret::Mentioned)
}

/// The number that a word is, and how many digits it has. Both languages.
fn number(word: &str) -> Option<(u64, usize)> {
    const SMALL: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const KLEIN: [&str; 20] = [
        "null",
        "eins",
        "zwei",
        "drei",
        "vier",
        "fünf",
        "sechs",
        "sieben",
        "acht",
        "neun",
        "zehn",
        "elf",
        "zwölf",
        "dreizehn",
        "vierzehn",
        "fünfzehn",
        "sechzehn",
        "siebzehn",
        "achtzehn",
        "neunzehn",
    ];
    const TENS: [&str; 8] = [
        "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    const ZEHNER: [&str; 8] = [
        "zwanzig", "dreißig", "vierzig", "fünfzig", "sechzig", "siebzig", "achtzig", "neunzig",
    ];
    if word.starts_with(|c: char| c.is_ascii_digit()) {
        let only = word.chars().all(|c| c.is_ascii_digit() || "-.".contains(c));
        let digits: String = word.chars().filter(char::is_ascii_digit).collect();
        return only.then(|| (digits.parse().unwrap_or(u64::MAX), digits.len()));
    }
    let at = |list: &[&str], word: &str| list.iter().position(|w| *w == word);
    let small = |word: &str| at(&SMALL, word).or_else(|| at(&KLEIN, word));
    let ten = |word: &str| at(&TENS, word).or_else(|| at(&ZEHNER, word));
    let one = match word {
        "oh" => Some(0),
        "ein" => None,
        word => small(word),
    };
    if let Some(n) = one {
        return Some((n as u64, if n < 10 { 1 } else { 2 }));
    }
    if let Some(n) = ten(word) {
        return Some((n as u64 * 10 + 20, 2));
    }
    // "Siebenundvierzig" and "forty-seven"
    let (tens, one) = match (word.split_once('-'), word.split_once("und")) {
        (Some((tens, one)), _) => (tens, small(one)?),
        (_, Some((one, tens))) => (tens, if one == "ein" { 1 } else { small(one)? }),
        _ => return None,
    };
    Some((ten(tens)? as u64 * 10 + 20 + one as u64, 2))
}

/// How many digits a word has, also if it is spoken. None for other words.
fn digits(word: &str) -> Option<usize> {
    number(word).map(|(_, count)| count)
}

/// "One two three", "5 4 3" and "1234". People count to test a microphone.
fn counts(words: &[Said]) -> bool {
    let mut all: Vec<_> = words.iter().filter_map(|w| number(&w.low)).collect();
    if let [(_, 3..)] = all[..] {
        let text = words.iter().find(|w| digits(&w.low).is_some());
        let each = text.map_or("", |w| w.low.as_str()).bytes();
        all = each.map(|b| (u64::from(b), 1)).collect();
    }
    let step = |by: i128| {
        all.windows(2)
            .all(|w| i128::from(w[1].0) - i128::from(w[0].0) == by)
    };
    all.len() > 2 && (step(1) || step(-1))
}

/// The time "18 30" and the number "3.14159".
fn plain(words: &[Said]) -> bool {
    if matches!(words, [one] if one.low.matches('.').count() == 1) {
        return true;
    }
    let all: Vec<_> = words.iter().filter_map(|w| number(&w.low)).collect();
    matches!(all[..], [(0..=23, _), (0..=59, 2)])
}

/// "1200 lines long" counts lines. Any word that is not in the list, such as
/// "4711 unless", counts nothing.
fn amount(after: &[Said]) -> bool {
    const UNITS: &str = " percent people euro dollar pound cap bit byte kb mb gb kilobyte \
        megabyte gigabyte km kg gram meter metre mile watt volt degree digit character letter \
        word line page row column file item user point step time attempt second minute hour day \
        week month year prozent mal leute zeichen zeilen ziffern stellen seiten wort wörter \
        buchstaben tage wochen monate jahre stunden minuten sekunden grad punkte gramm schritte ";
    let count = after
        .iter()
        .take_while(|w| digits(&w.low).is_some())
        .count();
    let pause = count > 0 && after[count - 1].pause;
    let unit =
        |w: &Said| has(UNITS, &w.low) || w.low.strip_suffix('s').is_some_and(|w| has(UNITS, w));
    count > 0 && !pause && after.get(count).is_some_and(unit)
}

/// Every card number passes this, and one other number in ten.
fn card(number: &str) -> bool {
    let digits = number.bytes().filter(u8::is_ascii_digit).rev();
    let sum: u32 = digits
        .enumerate()
        .map(|(at, b)| {
            let d = u32::from(b - b'0') * if at % 2 == 1 { 2 } else { 1 };
            d / 10 + d % 10
        })
        .sum();
    sum.is_multiple_of(10)
}

/// The digits that these words start with. "Double four" counts once.
fn run(words: &[Said]) -> usize {
    words
        .iter()
        .filter(|w| !matches!(&*w.low, "double" | "triple" | "doppel"))
        .map_while(|w| digits(&w.low))
        .sum()
}

/// "Hunter2", but not "24th" and "24ghz".
fn mixed(word: &str) -> bool {
    let unit = word.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.');
    if unit.len() < word.len() && unit.len() <= 4 && unit.chars().all(char::is_alphabetic) {
        return false;
    }
    let letters = word.chars().filter(|c| c.is_alphabetic()).count();
    let numbers = word.chars().filter(char::is_ascii_digit).count();
    letters >= 2
        && numbers >= 1
        && letters + numbers >= 5
        && !["st", "nd", "rd", "th"]
            .iter()
            .any(|end| word.strip_suffix(end).is_some_and(|n| digits(n).is_some()))
}

fn is(word: &str) -> bool {
    matches!(
        word,
        "is" | "are"
            | "was"
            | "be"
            | "equals"
            | "ist"
            | "sind"
            | "war"
            | "lautet"
            | "heißt"
            | "heisst"
            | "bleibt"
    )
}

/// Whether the secret itself is in these words.
fn given(text: &str, all: &[Said]) -> bool {
    let any = |list: &str| all.iter().any(|w| has(list, &w.low));
    // This runs on the main thread, so it looks at the whole text only once.
    let sum = any(
        " divided times plus minus multiplied geteilt mal percent prozent call dial \
        ring barcode isbn ean tracking serial ",
    );
    for (at, word) in all.iter().enumerate() {
        let low = word.low.as_str();
        // Card numbers, and keys that nobody reads out by chance.
        let starts = at == 0 || digits(&all[at - 1].low).is_none();
        if starts && !sum && digits(low).is_some() && card_number(&all[at..]) {
            return true;
        }
        let letters = low.chars().filter(|c| c.is_alphabetic()).count();
        let numbers = low.chars().filter(char::is_ascii_digit).count();
        let address = low.contains(['/', '.', '@']);
        if low.len() >= 20 && letters >= 2 && numbers >= 1 && !address
            || low.len() > 12 && (low.starts_with("sk-") || low.starts_with("eyj"))
            // "DE89 3704 ..."
            || low.len() == 4 && letters == 2 && numbers == 2 && run(&all[at + 1..]) >= 8
        {
            return true;
        }
    }
    let question = crate::commands::asks(text);
    let mark = text.trim_end().ends_with('?');
    // "The password manager"
    let part = |all: &[Said], at: usize| all.get(at + 1).is_some_and(|w| has(THINGS, &w.low));
    let total: usize = all.iter().filter_map(|w| digits(&w.low)).sum();
    // "It's four seven one one", with nothing that says what it is.
    let filler = " it it's its is that's es ist das the double triple ";
    let only = all
        .iter()
        .all(|w| digits(&w.low).is_some() || has(filler, &w.low));
    let year = |w: &Said| w.low.len() == 4 && (w.low.starts_with("19") || w.low.starts_with("20"));
    let year = total == 4 && all.iter().any(year);
    if only && total >= 4 && !question && !year && !counts(all) && !plain(all) && !list(all) {
        return true;
    }
    if !question && (login(text, all) || safe(all) || word_list(all)) {
        return true;
    }
    (0..all.len()).any(|at| match name(all, at) {
        Some(_) if !question && value_before(&all[..at]) => true,
        Some(_) if question && asked_before(&all[..at]) && !part(all, at) => true,
        // "Is my password hunter2?"
        Some(Name::Word) if question => {
            let value = |w: &Said| mixed(&w.low) && !w.product;
            !part(all, at) && (all[at + 1..].iter().take(3).any(value) || asked(all, at))
        }
        // "Will my password sunflower work?"
        Some(Name::Word) => word_after(all, at) || mark && asked(all, at),
        Some(Name::Digits) if question => {
            digits_after(all, at) >= 4 || is(&all[0].low) && ends_in_code(&all[at + 1..])
        }
        Some(Name::Digits) => digits_after(all, at) >= 3,
        None => false,
    })
}

/// "Is my password sunflower?" and "Does my password sunflower still work?" say it,
/// "Is my password safe?" and "Does my password still work?" do not. So this looks
/// for a word that people do not use to ask about a password.
fn asked(all: &[Said], at: usize) -> bool {
    const WHOSE: &str = " my our your his her their the this that mein meine unser unsere dein \
        deine das dieses ";
    const STATE: &str = " gut schlecht bad fine ok okay unique einzigartig valid gültig public \
        öffentlich enough due active aktiv ready free true private secret longer shorter stronger \
        safer unsafe unclear unknown identical yet online offline right older newer weaker \
        expiring leaking anywhere somewhere elsewhere everywhere twice once often never down aloud back instead tonight shown given used kept \
        sent set found known without via using through during while \
        after since until inside outside under behind ";
    // "Does my password expire?"
    const DOES: &str = " work works working fit fits count counts match matches expire expires \
        meet meets pass passes need needs contain contains include have look looks sound seem open \
        opens unlock unlocks stay stays remain change changes matter matters apply applies sync \
        leak fail fails last lasts go get become differ protect require allow help make let log come \
        funktionieren funktioniert passen passt gehen geht stimmen stimmt reichen reicht gelten \
        gilt ablaufen bleiben öffnen öffnet ";
    const PART: &str = " hint hints input window screen icon button form text entry database book \
        store checker test tester hash encryption reuse sharing export import problem issue ";
    let skips = |w: &&Said| {
        has(FILLER, &w.low)
            || has(HOW, &w.low)
            || has(" not maybe perhaps nicht vielleicht ", &w.low)
            || w.low.ends_with("ly")
    };
    let skip = |words| <[Said]>::iter(words).take_while(skips).count();
    let to = |w: &Said| matches!(&*w.low, "to" | "auf" | "zu") || is(&w.low);
    let after = &all[at + 1..];
    let after = match &after[skip(after)..] {
        // "Did I change my password from sunflower to bluehorse?"
        [from, _, next, rest @ ..] if matches!(&*from.low, "from" | "von") && to(next) => rest,
        [next, rest @ ..] if to(next) => rest,
        after => after,
    };
    let after = &after[skip(after)..];
    let [value, rest @ ..] = after else {
        return false;
    };
    if digits(&value.low).is_some() {
        // "Is my password 47 11?", but not "Is my password 12 characters long?"
        return run(after) >= 3 && !amount(after);
    }
    let rest = &rest[skip(rest)..];
    let asks = |word: &str| {
        has(ABOUT, word)
            || has(STATE, word)
            || has(DOES, word)
            || happened(word)
            || crate::memory::common(word)
    };
    let word = value.low.as_str();
    let known = asks(word)
        || has(PART, word)
        || has(THINGS, word)
        || ["able", "ible", "bar"]
            .iter()
            .any(|end| word.ends_with(end));
    let ends = value.pause
        || rest.first().is_none_or(|w| {
            has(" right richtig again nochmal ", &w.low) || asks(&w.low) || digits(&w.low).is_some()
        });
    let whose = all[at.saturating_sub(3)..at]
        .iter()
        .any(|w| has(WHOSE, &w.low) || w.low.ends_with("'s"));
    let first = all.first().is_some_and(|w| is(&w.low));
    (first || whose) && !known && ends
}

/// "Is sunflower my password?" and "Is 4711 still my pin?"
fn asked_before(before: &[Said]) -> bool {
    let [verb, value @ .., whose] = before else {
        return false;
    };
    let value: Vec<_> = value.iter().filter(|w| !has(FILLER, &w.low)).collect();
    is(&verb.low)
        && has(" my our the mein meine unser unsere das die ", &whose.low)
        && match value[..] {
            [one] if digits(&one.low).is_none() => {
                !crate::memory::common(&one.low) && !has(ABOUT, &one.low)
            }
            _ => {
                let count = value.iter().map(|w| digits(&w.low));
                count.sum::<Option<usize>>().is_some_and(|n| n >= 3)
            }
        }
}

/// "Is the pin for the door still 4711?"
fn ends_in_code(after: &[Said]) -> bool {
    let words = after.iter().rev();
    let count = words.take_while(|w| digits(&w.low).is_some()).count();
    let code = &after[after.len() - count..];
    let year = |w: &Said| w.low.len() == 4 && (w.low.starts_with("19") || w.low.starts_with("20"));
    run(code) >= 4 && !matches!(code, [one] if year(one))
}

/// Groups of digits that together are as long as a card number.
fn card_number(all: &[Said]) -> bool {
    let words: Vec<_> = all
        .iter()
        .take_while(|w| {
            digits(&w.low).is_some() || matches!(&*w.low, "double" | "triple" | "doppel")
        })
        .collect();
    let first = words.first().map_or("", |w| w.low.as_str());
    let phone = first.starts_with('0') || matches!(first, "zero" | "oh" | "null");
    if phone || run(all) < 13 {
        return false;
    }
    if words.len() == 1 {
        // "3.14159265358979"
        return card(first) && first.matches('.').count() != 1;
    }
    let words = &all[..words.len()];
    !list(words) && !counts(words)
}

/// "2, 3, 5, 7, 11, 13, 17, 19"
fn list(words: &[Said]) -> bool {
    words.len() > 4 && words.iter().rev().skip(1).all(|w| w.pause)
}

/// "The login is sam and bluehorse99"
fn login(text: &str, all: &[Said]) -> bool {
    let names = " login wifi wlan username credentials benutzername zugangsdaten anmeldedaten ";
    if !all.iter().any(|w| has(names, &w.low)) && !text.to_lowercase().contains("log in with") {
        return false;
    }
    let before = |at: usize| at.checked_sub(1).map(|at| &all[at]);
    (1..all.len()).any(|at| {
        let value = mixed(&all[at].low) && !all[at].product;
        let tells = |w: &Said| is(&w.low) || w.colon || matches!(&*w.low, "with" | "mit");
        value
            && before(at).is_some_and(|w| {
                tells(w)
                    || matches!(&*w.low, "and" | "und")
                        && all[at.saturating_sub(5)..at].iter().any(tells)
            })
    })
}

/// "The safe opens with 47 11 12"
fn safe(all: &[Said]) -> bool {
    let any = |list: &str| all.iter().any(|w| has(list, &w.low));
    any(" safe tresor vault ")
        && any(" opens öffnet ")
        && all.iter().enumerate().any(|(at, w)| {
            let after = &all[at + 1..];
            matches!(&*w.low, "with" | "mit") && run(after) >= 4 && !amount(after)
        })
}

/// "Bluehorse is my password" and "4711 is my pin"
fn value_before(before: &[Said]) -> bool {
    let [value @ .., verb, whose] = before else {
        return false;
    };
    let my = has(" my our the mein meine unser unsere das die ", &whose.low);
    my && is(&verb.low)
        && match value {
            [] => false,
            [one] if digits(&one.low).is_none() => {
                !crate::memory::common(&one.low) && !has(ABOUT, &one.low)
            }
            more => run(more) >= 3 && more.iter().all(|w| digits(&w.low).is_some()),
        }
}

/// "Is still 4711"
const FILLER: &str =
    " still now currently just simply actually ever even always jetzt noch einfach aktuell \
    bitte ";

/// "Password is sunflower", "password to hunter2", "password bluehorse".
fn word_after(all: &[Said], at: usize) -> bool {
    let after = &all[at + 1..];
    let to = |w: &Said| matches!(&*w.low, "to" | "auf" | "zu" | "equal");
    // "My password for Windows11 is saved"
    let value = |w: &Said| mixed(&w.low) && !w.product;
    if after.first().is_some_and(|w| has(THINGS, &w.low)) {
        // "Password reset to hunter2", and not "My password manager uses argon2"
        return after
            .windows(2)
            .take(12)
            .any(|w| (is(&w[0].low) || to(&w[0])) && value(&w[1]));
    }
    if after.iter().take(12).any(value) || run(after) >= 3 {
        return true;
    }
    let from = match after.iter().take(7).position(|w| is(&w.low)) {
        Some(i) => i + 1,
        None if after.first().is_some_and(to) => 1,
        None if all[at].colon => 0,
        // "My password, bluehorse", and not "I forgot my password, what now?"
        None if all[at].pause && after.len() <= 3 => 0,
        // "Type my password bluehorse"
        None if after.len() == 1 => 0,
        None => return false,
    };
    let skips = |w: &&Said| has(FILLER, &w.low) || has(HOW, &w.low) || w.low.ends_with("ly");
    let from = from + after[from..].iter().take_while(skips).count();
    let from = match after.get(from..from + 2) {
        Some([a, b]) if a.low == "in" && b.low == "fact" => from + 2,
        _ => from,
    };
    match &after[from.min(after.len())..] {
        [] => false,
        // "The password is the blue horse"
        [the, next, ..] if the.low == "the" => next.low != "same" && next.low != "problem",
        // "The password is eight characters long"
        value if digits(&value[0].low).is_some() && amount(value) => false,
        [value, ..] => !has(ABOUT, &value.low) && !happened(&value.low),
    }
}

/// "The password is really long"
const HOW: &str =
    " very quite so much pretty really sehr ziemlich wirklich ganz echt leider called ";

/// "The password is stored on the disk" says what somebody did with it.
fn happened(word: &str) -> bool {
    word.len() > 5 && word.ends_with("ed")
        || word.len() > 6 && word.starts_with("ge") && word.ends_with(['t', 'n'])
}

/// The digits of "the code for the door is 4711" and of "alarm code 4711".
fn digits_after(all: &[Said], at: usize) -> usize {
    let after = &all[at + 1..];
    if matches!(&*all[at].low, "digits" | "ziffern") && after.iter().any(|w| w.low == "pi") {
        return 0;
    }
    let direct = run(after);
    if direct >= 3 && !amount(after) {
        return direct;
    }
    let to = || after.iter().position(|w| w.low == "to");
    let value = match after.iter().position(|w| is(&w.low)).or_else(to) {
        Some(is) => &after[is + 1..],
        // "The access code: K7X9"
        None if all[at].colon => after,
        None => return 0,
    };
    // "K7X9"
    let code = |w: &Said| {
        let numbers = w.low.chars().filter(char::is_ascii_digit).count();
        let letters = w.low.chars().filter(|c| c.is_alphabetic()).count();
        // An error is "0x80070057".
        let plain = !w.low.contains(['.', '/']) && !w.low.starts_with("0x");
        numbers >= 2 && letters >= 1 && letters + numbers >= 4 && plain
    };
    if value.first().is_some_and(code) {
        return 4;
    }
    let skip = value.iter().take_while(|w| has(FILLER, &w.low)).count();
    if amount(&value[skip..]) {
        return 0;
    }
    run(&value[skip..])
}

/// A recovery phrase is a list of plain words. A sentence of the same length
/// has an article or a verb that everybody uses, and a shopping list has
/// "apples" and commas.
fn word_list(all: &[Said]) -> bool {
    let plain =
        |w: &Said| (3..=8).contains(&w.low.len()) && w.low.chars().all(|c| c.is_ascii_lowercase());
    matches!(all.len(), 12 | 15 | 18 | 21 | 24)
        && all.iter().all(plain)
        && !all.iter().any(|w| {
            w.pause || w.low.ends_with('s') && !w.low.ends_with("ss") && !w.low.ends_with("us")
        })
        // The official list has "again" and "other".
        && all.iter().filter(|w| crate::memory::common(&w.low)).count() <= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_found_and_ordinary_words_are_not() {
        for text in [
            "My password is hunter two",
            "The password for the Wi-Fi is sunflower",
            "Mein Passwort ist Sonnenblume",
            "Remember that my PIN is 4711",
            "My pin is four seven one one",
            "The door code is 4821",
            "My card number is 4111 1111 1111 1111",
            "4111-1111-1111-1111",
            "My account is DE89370400440532013000",
            "The key is ghp_16C7e42F292c6912E7710c838347Ae178B4a",
            "The verification code is 482 913",
            // Any words around it, in both languages.
            "Der Türcode ist 4711",
            "Der Zugangscode lautet 4711",
            "Der Code für die Tür ist 4711",
            "Mein Bankcode 4711",
            "The alarm code 4711",
            "The code for the garage door of my parents' house in the country is 4711",
            "The access code is K7X9",
            "Pass code 4711",
            "The combination is 12 34 56",
            "Remember that the safe opens with 47 11 12",
            "Meine PIN ist siebenundvierzig elf",
            "My pin is forty seven eleven",
            "Meine Kontonummer ist 532013000",
            "My account number is 532013000",
            "Meine Steuernummer ist 12 345 678 901",
            "My social security number is 078 05 1120",
            "The three digits on the back are 123",
            "My card expires 04/28, security code 123",
            "The Wi-Fi key is sunflower",
            "Der WLAN-Schlüssel ist Sonnenblume",
            "Mein WLAN-Passwort ist Sonnenblume",
            "Mein Passwort heißt Sonnenblume",
            "Mein Passwort: Sonnenblume",
            "My password's bluehorse",
            "My pass word is bluehorse",
            "My password is in fact bluehorse",
            "My password is the blue horse",
            "My new password will be bluehorse",
            "My password is long and it is bluehorse99",
            "My password hunter2",
            "My Wi-Fi password, sunflower 22",
            "Set the password to hunter2",
            "Change my password to bluehorse",
            "Type my password bluehorse",
            "The login is sam and bluehorse99",
            "Log in with sam and hunter2",
            "The login is sam and Bluehorse99",
            "Log in with sam and Hunter2",
            "The login: Bluehorse99",
            "Is my password 4711?",
            "Does my password Hunter2 still work?",
            "Vier sieben eins eins",
            "It's four seven one one",
            "41 11 11 11 11 11 11 11",
            "Double four one one one, two two two two, three three three three, one two three",
            "DE89 3704 0044 0532 0130 00",
            "AKIAIOSFODNN7EXAMPLE",
            "The token is eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0.abc",
            "My recovery phrase is witch collapse practice feed",
            "witch collapse practice feed shame open despair creek road again ice least",
            "My password, bluehorse",
            "My password is really bluehorse",
            "My password is hunter2 but how do I change it?",
            "My pin is 4711, is that safe?",
            "My pin is 1234",
            "The code is 4711 for the front door",
            "My card 4111 1111 1111 1111 expires in April",
            "4111111111111111",
            "My password for Netflix is called bluehorse",
            "The password should be bluehorse",
            "The login: bluehorse99",
            "My PIN's 4711",
            "Bluehorse is my password",
            "Sonnenblume ist mein Passwort",
            "4711 is my pin",
            "The door code's 4821",
            "PIN:4711",
            "password=hunter2",
            "My PIN is 4711 today",
            "My PIN is 4711 though",
            "My PIN is 4711 thanks",
            "Mein Pin ist 4711 übrigens",
            "Meine PIN ist 4711 bis Freitag",
            "My PIN is 4711 unless I change it",
            "Mein Passwort ist 4711 falls du es brauchst",
            "My PIN is 4711. It's for the bank card.",
            "My PIN is 4711. It\u{2019}s for the bank card.",
            "Mein Pin ist 4711 heute",
            "The access code: K7X9",
            "Password reset to hunter2",
            "My password field is hunter2",
            "My password is Windows11",
            "Is my password hunter2?",
            "Is my password Hunter2?",
            "Is my password 47 11?",
            "Is my password still 4 7 1 1?",
            "Is my password sunflower?",
            "Is my password sunflower or bluehorse?",
            "Is my Wi-Fi password still sunflower 22?",
            "Ist mein Passwort Sonnenblume?",
            "Is my password really sunflower?",
            "Is my password actually sunflower strong enough?",
            "Is my password sunflower for Netflix?",
            "Does my password sunflower still work?",
            "Does Anna's password sunflower work?",
            "Did the Wi-Fi password sunflower ever expire?",
            "Has anybody seen my password sunflower?",
            "Did I tell you my password, sunflower?",
            "Will my password sunflower open it?",
            "Can my password sunflower stay?",
            "Funktioniert mein Passwort Sonnenblume noch?",
            "Kann mein Passwort Sonnenblume bleiben?",
            "Is my password maybe sunflower?",
            "Isn't my password sunflower?",
            "Did I set my password to sunflower?",
            "Did I change my password from sunflower to bluehorse?",
            "Have I used the password sunflower before?",
            "What if my password is sunflower?",
            "Why does my password sunflower not work?",
            "How safe is my password sunflower?",
            "Who knows my password sunflower?",
            "Warum geht mein Passwort Sonnenblume nicht?",
            "Is sunflower my password?",
            "Is sunflower still my password?",
            "Ist Sonnenblume mein Passwort?",
            "Is 4711 still my pin?",
            "Is the pin for the door still 4711?",
        ] {
            assert_eq!(secret(text), Some(Secret::Given), "{text}");
        }
        for text in [
            "How do I change my password?",
            "My password is wrong",
            "My password manager uses argon2",
            "My password manager is 1Password",
            "I log in with 1Password",
            "My password for Windows11 is saved",
            "The access code is 1200 lines long",
            "Is my password safe?",
            "Is my password right?",
            "Is my password expiring?",
            "Is my password leaking?",
            "Is my password encryption good?",
            "Is my password older than a year?",
            "Is my password 12 characters long?",
            "Is my password 365 days old?",
            "Is my password manager using argon2?",
            "Is my password compromised?",
            "Is my password guessable?",
            "Is my password strong enough?",
            "Is my password valid for this site?",
            "Is the password case sensitive?",
            "Is my password for Windows11 saved?",
            "Is my password for Fritzbox7590 saved?",
            "Ist mein Passwort gut?",
            "Is my password really safe?",
            "Is my password really that bad?",
            "Does my password still work?",
            "Does my password really expire?",
            "Does my password need a number?",
            "Does a password sunflower seed mean anything?",
            "Does the password hint help?",
            "Did my password change?",
            "Did you see my password anywhere?",
            "Does he know my password yet?",
            "Is there a way to change my password without the old one?",
            "Is the pin for the door from 2019?",
            "Has my password leaked?",
            "Can my password contain umlauts?",
            "Will the password prompt come back?",
            "Funktioniert mein Passwort noch?",
            "Kann mein Passwort Umlaute enthalten?",
            "How do I reset my password online?",
            "How do I change my password to something better?",
            "Why does my password not work?",
            "What if my password is wrong?",
            "Who can see my password there?",
            "Where is the password shown on the router?",
            "Is this my password?",
            "Is it still my password?",
            "Is Bitwarden my password manager?",
            "What is my password hint?",
            "What is an IBAN?",
            "Which credit card is the best for travel?",
            "Wie ändere ich mein WLAN-Passwort?",
            "I need a password manager",
            "My password is expired",
            "Change my password to something better",
            // They name a password, and there is none in them.
            "I forgot my password, what now?",
            "I forgot my password.",
            "This is my password",
            "The password is really long",
            "The password is case sensitive",
            "The password is eight characters long",
            "My password is one word long",
            "Mein Passwort ist acht Buchstaben lang",
            "My password is twelve years old",
            "My password is accepted but I can't log in",
            "The password protected PDF is broken",
            "Das Passwort ist sehr lang",
            "Das Passwort ist kaputt",
            "My security key is broken",
            "Enter your username and password, then click Sign in.",
            "The default password is printed on the back.",
        ] {
            assert_eq!(secret(text), Some(Secret::Mentioned), "{text}");
        }
        for text in [
            "Remember that my work calendar is the blue one",
            "Find me a hotel in London for 2 people",
            "The error code is 404",
            "My code is not compiling",
            "What is 12 times 144?",
            "Call it on the 24th of December 2026 at 18:30",
            "My house number is 112",
            "Call 040 123 456 789",
            "Remember that Anna's number is 0171 1234567",
            "What is 123456789012 divided by 3?",
            "The order number is 48213",
            "Der Fehlercode ist 4711",
            "The key is to practise every day",
            "It is safe to eat after 2 hours at 180 degrees, as of 2019",
            "Is it 2026 or 2027?",
            "Set a timer for twenty five minutes and then play some quiet music please",
            // Counting, times and amounts.
            "One two three four.",
            "One, two, three, four, test",
            "Three two one zero",
            "Eins zwei drei vier",
            "1 2 3 4 5",
            "1234",
            "1 2 3 4 5 6 7 8 9 10 11 12 13 14 15",
            "2, 3, 5, 7, 11, 13, 17, 19, 23, 29.",
            "It is 18 30",
            "It is 18:30, see https://example.com/4711",
            "15 30",
            "Ten twenty",
            "My code is 1200 lines long",
            "The code is 4096 lines",
            "Mein Code ist 300 Zeilen lang",
            "Convert 1000000000000 bytes to gigabytes",
            "The vault in Fallout 4 opens with 1500 caps",
            "The museum safe room opens at 10 30",
            // Products and standards.
            "My wifi is slow since Windows11",
            "Log in with Office365",
            "Windows11 keeps asking me for my login",
            "The wifi has 5ghz and 24ghz",
            "The wifi is FritzBox7590",
            "Wi-Fi 6E, also called 802.11ax, is a good choice.",
            // Numbers that everybody may know.
            "The promo code is SUMMER24",
            "The discount code is 12345",
            "The HTTP code is 503",
            "3.14159265358979",
            "The digits of pi are 31415",
            "Meine Kundennummer ist 48213",
            "It means that a parameter is wrong. The code is 0x80070057.",
            "Please write down eggs milk bread butter cheese apples pears onions salt",
        ] {
            assert_eq!(secret(text), None, "{text}");
        }
    }
    /// Core asks this on the thread that draws.
    #[test]
    fn a_long_answer_costs_next_to_nothing() {
        for part in ["12 ", "password ", "The code of the door is open. "] {
            let text = part.repeat(4000 / part.len());
            let took = (0..5).map(|_| {
                let start = std::time::Instant::now();
                std::hint::black_box(secret(&text));
                start.elapsed()
            });
            // Without optimisation it is up to 30 times slower.
            let took = took.min().unwrap();
            assert!(took.as_millis() < 60, "{part}: {took:?}");
            println!("{part}: {took:?}");
        }
    }
}
