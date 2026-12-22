//! What Voice may press and fill in without a question. These are the labels
//! it knows. Any other label asks, in every language. Voice looks here before
//! it sends a step, and Core again with the label that it read itself.

/// Labels and page text in here are lower case, with one space between words.
fn is(word: &str, list: &str) -> bool {
    list.split_whitespace().any(|w| w == word)
}

fn all(label: &str, list: &str) -> bool {
    !label.is_empty() && label.split(' ').all(|w| is(w, list))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// It only looks for something or moves around in it.
    Looks,
    /// "Next" or "Close". What stands on the page decides.
    Moves,
    Unknown,
}

const VERBS: &str = "search searching find show see view sort filter more less next previous prev \
    load back expand collapse zoom look browse suche suchen finden zeige zeigen anzeigen ansehen \
    einblenden sortieren sortiere filtern mehr weniger weitere weiteren nächste nächster nächstes \
    vorherige vorheriger vorheriges zurück ausklappen einklappen aufklappen zuklappen durchsuchen \
    vergrößern verkleinern";
const THINGS: &str = "page pages result results room rooms hotel hotels price prices detail details \
    photo photos picture pictures image images gallery review reviews map list grid overview menu \
    filters option options date dates day week month year train trains flight flights ferry ferries \
    sailings boats connection connections bus buses car cars time times timetable departures arrivals \
    places shops products items articles recipes books events concerts museum museums tickets \
    availability top bottom start home answer answers text description descending ascending low high \
    lowest highest cheapest newest oldest relevance rating distance name popularity size \
    seite seiten ergebnis ergebnisse zimmer preis preise preisen einzelheiten foto fotos bild bilder \
    bewertung bewertungen karte liste raster übersicht menü optionen datum tag woche monat jahr zug \
    züge zugverbindungen verbindungen flug flüge fähre fähren bus busse auto autos zeit zeiten \
    fahrplan abfahrten ankünfte orte läden produkte artikel rezepte bücher termine konzerte museen \
    verfügbarkeit anfang ende startseite antworten beschreibung aufsteigend absteigend niedrigster \
    höchster günstigste neueste relevanz entfernung name beliebtheit größe";
const SMALL: &str =
    "by the all to of in out for from a an on at now again only here jetzt nochmal \
    nach alle allen zu zur zum der die das den im in von hier lesen read";

/// Labels that stand for themselves.
pub fn known(s: &str) -> bool {
    matches!(
        s,
        "filter"
            | "filters"
            | "details"
            | "photos"
            | "pictures"
            | "images"
            | "reviews"
            | "map"
            | "home"
            | "menu"
            | "help"
            | "settings"
            | "price"
            | "price range"
            | "opening hours"
            | "check availability"
            | "read more"
            | "learn more"
            | "about us"
            | "new tab"
            | "open tab"
            | "close tab"
            | "next tab"
            | "previous tab"
            | "close menu"
            | "open menu"
            | "close map"
            | "close filters"
            | "close search"
            | "skip to content"
            | "clear search"
            | "clear filter"
            | "clear filters"
            | "remove filter"
            | "remove filters"
            | "reset filter"
            | "reset filters"
            | "reset zoom"
            | "cancel search"
            | "order history"
            | "order by price"
            | "orders"
            | "my orders"
            | "my bookings"
            | "downloads"
            | "cart"
            | "view cart"
            | "history"
            | "contact"
            | "play"
            | "shared with me"
            | "fotos"
            | "bilder"
            | "bewertungen"
            | "karte"
            | "startseite"
            | "menü"
            | "hilfe"
            | "einstellungen"
            | "preis"
            | "preis aufsteigend"
            | "preis absteigend"
            | "öffnungszeiten"
            | "verfügbarkeit prüfen"
            | "weiterlesen"
            | "mehr erfahren"
            | "über uns"
            | "neuer tab"
            | "tab schließen"
            | "menü öffnen"
            | "menü schließen"
            | "karte schließen"
            | "filter zurücksetzen"
            | "filter entfernen"
            | "zoom zurücksetzen"
            | "suche abbrechen"
            | "bestellungen"
            | "meine bestellungen"
            | "bestellverlauf"
            | "meine buchungen"
            | "warenkorb"
            | "zum warenkorb"
            | "warenkorb anzeigen"
            | "verlauf"
            | "kontakt"
            | "abspielen"
            | "für mich freigegeben"
    )
}

/// "Yes" and "Save" never say what they do, so they are not in here.
fn moves(s: &str) -> bool {
    matches!(
        s,
        "next"
            | "weiter"
            | "continue"
            | "fortfahren"
            | "next step"
            | "nächster schritt"
            | "cancel"
            | "abbrechen"
            | "close"
            | "schließen"
            | "apply filter"
            | "apply filters"
            | "filter anwenden"
    )
}

/// `beside` is for a button next to the field that just got the search.
pub fn button(s: &str, beside: bool) -> Kind {
    let s = s.strip_suffix(" button").unwrap_or(s);
    if moves(s) {
        return Kind::Moves;
    }
    // A number counts only as the number of a page.
    let page = s
        .split_once(' ')
        .is_some_and(|(p, n)| matches!(p, "page" | "seite") && n.parse::<u16>().is_ok());
    let looks = known(s)
        || page
        || s.split(' ').count() <= 5
            && s.split(' ').any(|w| is(w, VERBS))
            && s.split(' ')
                .all(|w| is(w, VERBS) || is(w, THINGS) || is(w, SMALL))
        || beside && starts(s);
    if looks {
        Kind::Looks
    } else {
        Kind::Unknown
    }
}

/// A button next to a typed search that names the search or what it finds.
fn starts(s: &str) -> bool {
    let words: Vec<_> = s.split(' ').collect();
    let joined = words.iter().any(|w| is(w, "and or then und oder dann"));
    matches!(
        s,
        "go" | "los" | "let s go" | "start search" | "suche starten"
    ) || words.len() <= 3 && !joined && asks_for_it(s) && weighs(s, false).is_none()
}

/// "Find", "Show boats", "Look up" or "Züge suchen".
pub fn asks_for_it(s: &str) -> bool {
    let (first, last) = (
        s.split(' ').next().unwrap_or(s),
        s.rsplit(' ').next().unwrap_or(s),
    );
    is(first, "search find show suche such finde zeige")
        || s == "look up"
        || s.starts_with("look up ")
        || is(last, "suchen finden anzeigen nachschlagen")
}

/// An arrow or a magnifier has no letters. Only a few signs count.
pub fn arrow(s: &str) -> bool {
    let s = s.trim();
    !s.is_empty() && s.chars().all(|c| "→➜➔➝➞›»❯🔍🔎".contains(c))
}

/// The user said the words on the button, as in "open the Abbey Lodge".
pub fn named(label: &str, words: &str) -> bool {
    let (label, said) = (format!(" {label} "), format!(" {words} "));
    let Some(at) = said.find(&label) else {
        return false;
    };
    // "Not the Abbey Lodge" names it too.
    if words.split(' ').any(|w| {
        is(
            w,
            "not no never don without except nicht kein keine keinen nie ohne außer",
        )
    }) {
        return false;
    }
    let before = &said[..at];
    let mut before = before.split_whitespace().rev().filter(|w| {
        !is(
            w,
            "the on auf den die das button knopf taste link mal bitte please",
        )
    });
    let pressed = before.next().is_some_and(|w| {
        is(
            w,
            "press click tap hit choose select push open drück drücke klick klicke tippe wähl wähle öffne",
        )
    });
    pressed
        || label
            .split_whitespace()
            .any(|w| w.chars().count() >= 4 && !all(w, COMMON))
}

/// Too common to name a button.
const COMMON: &str =
    "next continue weiter okay done save apply find search show want need have look \
    what which with that this them then there here take give make please would could should thanks \
    suche finde zeig zeige will haben möchte brauche bitte danke diese dieses dann hier nehme";

const PLACES: &str =
    "search suche suchen suchbegriff find finden keyword keywords stichwort where \
    wo wohin woher location place ort stadt city town village region area country land destination \
    reiseziel ziel departure arrival abfahrt ankunft abflug nach station bahnhof airport flughafen \
    hotel postcode postleitzahl plz zip date datum dates month monat when wann anreise abreise \
    hinreise rückreise hinfahrt rückfahrt filter filtern durchsuchen";
const NOT_A_SEARCH: &str = "message nachricht comment kommentar reply command befehl ask frag frage \
    fragen chat prompt ai ki assistant assistent recipient empfänger mail email phone telefon handy \
    mobile amount betrag tax steuer steuernummer birth geburt geburtsdatum geburtsort geburtsname \
    maiden address adresse anschrift street straße note notes notiz notizen post posten share \
    feedback review bewertung name vorname nachname run ausführen url";

pub fn address_bar(s: &str) -> bool {
    matches!(s, "address bar" | "adressleiste")
        || s.starts_with("search or enter")
        || s.starts_with("search or type web address")
        || s.starts_with("suchen oder adresse")
        || s.contains("search google or type a url")
}

/// Text may go into a search, a place, a date or a filter. `search` says that
/// the button next to the field starts a search.
pub fn field(s: &str, search: bool) -> bool {
    if secret(s) || card(s) {
        return false;
    }
    if address_bar(s) {
        return true;
    }
    if s.split(' ').any(|w| is(w, NOT_A_SEARCH)) || s.contains("e mail") {
        return false;
    }
    search
        || s.split(' ').any(|w| is(w, PLACES))
        || s.contains("check in")
        || s.contains("check out")
        // "Flying to", and not "billing total"
        || s.split(' ').zip(s.split(' ').skip(1)).any(|(a, b)| a.ends_with("ing") && b == "to")
}

/// Names of fields that Voice never fills in.
pub fn secret(s: &str) -> bool {
    let code = |w: &str| {
        w == "code" || w.ends_with("code") && !is(w, "postcode zipcode barcode qrcode areacode")
    };
    // Only this code is plain, not another one in the same name.
    let codes = || std::iter::once("").chain(s.split(' ')).zip(s.split(' '));
    let plain = |before: &str| is(before, "zip area country promo discount");
    let ends = ["password", "passwort", "kennwort", "passphrase"];
    s.split(' ').any(|w| {
        is(
            w,
            "tan mtan tans puk pin bic swift iban blz bankleitzahl kontonummer kennwort password passwort \
             passphrase prüfziffer prüfnummer kartenprüfnummer geheimzahl seed mnemonic cvv cvc otp \
             apikey",
        ) || ends.iter().any(|e| w.ends_with(e))
    }) || codes().any(|(before, w)| code(w) && (w != "code" || !plain(before)))
        || [
            "api key",
            "secret key",
            "private key",
            "access key",
            "encryption key",
            "sort code",
            "account number",
            "routing number",
            "recovery phrase",
            "recovery key",
            "recovery word",
            "secret phrase",
            "wiederherstellung",
            "security question",
            "sicherheitsfrage",
        ]
        .iter()
        .any(|p| s.contains(p))
}

/// The name of a field for a code that counts once, but not for a post code,
/// a voucher or a dialling code. A word that ends in "code", "kode" or "kod"
/// counts, so that German words like "Freigabecode" do too.
fn code(s: &str) -> bool {
    let words = || s.split(' ');
    let ending = |w: &str| ["code", "kode", "kod"].iter().any(|e| w.ends_with(e));
    (words().any(|w| {
        ending(w)
            || is(
                w,
                "codes pin otp tan mtan passcode verification verify verifizierung \
                 einmalcode authenticator 2fa mfa sms einmalkennwort einmalpasswort código \
                 codigo codice",
            )
    }) || s.contains("einmal passwort"))
        && !words().any(|w| {
            is(
                w,
                "zip post postal postale pocztowy postcode zipcode plz postleitzahl promo \
                 promocode promotion promotional discount discountcode voucher vouchercode \
                 coupon couponcode gift giftcode rabatt rabattcode gutschein gutscheincode area \
                 areacode country countrycode dial vorwahl referral referralcode invite \
                 invitecode einladung barcode qrcode unicode encode decode",
            )
        })
}

/// A box for one part of a code, by its name.
fn code_box(n: &str) -> bool {
    n.is_empty()
        || code(n)
        || n.split(' ')
            .any(|w| is(w, "digit ziffer character zeichen stelle"))
}

/// The digits of a value, without spaces of any kind, dots, slashes and
/// dashes. None if anything else is in it.
fn digits(value: &str) -> Option<String> {
    let v: String = value
        .chars()
        .filter(|c| !c.is_whitespace() && !separator(*c))
        .collect();
    (!v.is_empty() && v.chars().all(|c| c.is_ascii_digit())).then_some(v)
}

/// What people put between the groups of a long number.
fn separator(c: char) -> bool {
    matches!(c, '-' | '.' | '/' | '_' | '•' | '·' | '*' | '\u{200b}')
}

/// The long numbers in a value that also has words, as in "4242 4242 4242
/// 4242 (Visa)".
fn numbers(value: &str) -> impl Iterator<Item = String> + '_ {
    value
        .split(|c: char| !(c.is_ascii_digit() || c.is_whitespace() || separator(c)))
        .map(|run| run.chars().filter(char::is_ascii_digit).collect::<String>())
        .filter(|run| run.len() >= 12)
}

/// What a field holds: a card number, an IBAN, or a code in a field without
/// a name or with a name for a code. A phone number is none of them.
fn holds_card(value: &str, names: &[String]) -> bool {
    let value = value.trim();
    let number = digits(value);
    let phone_like = value.starts_with(['+', '('])
        || number
            .as_ref()
            .is_some_and(|v| v.starts_with('0') && v.len() >= 9)
        || names.iter().any(|n| phone(n));
    if phone_like {
        return false;
    }
    let named = names.iter().any(|n| !n.is_empty());
    let coded = names.iter().any(|n| code(n));
    let raw: String = value
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '.' | '/'))
        .collect();
    iban(&raw)
        || numbers(value).any(|v| v.len() <= 19 && luhn(&v))
        || number.is_some_and(|v| {
            (12..=19).contains(&v.len()) && luhn(&v)
                || coded && (3..=8).contains(&v.len())
                || !named && (4..=8).contains(&v.len())
        })
}

/// The fields of a page in order, each with its names and what it holds.
/// True if one holds a card number, an IBAN or a code, or if fields side by
/// side hold the parts of a code, as sign-in pages show it in boxes.
pub fn fields_hold_card(fields: &[(Vec<String>, String)]) -> bool {
    let mut ones = 0;
    let (mut boxes, mut sum) = (0, 0);
    // The digits of the fields side by side that hold nothing else, as a card
    // number in four fields of four.
    let mut run: Vec<String> = vec![];
    for (names, value) in fields {
        if holds_card(value, names) {
            return true;
        }
        ones += usize::from(one_digit(value, names));
        let number = digits(value.trim()).filter(|_| !names.iter().any(|n| phone(n)));
        match &number {
            Some(v) => {
                run.push(v.clone());
                for start in 0..run.len() {
                    let joined = run[start..].concat();
                    if (12..=19).contains(&joined.len()) && luhn(&joined) {
                        return true;
                    }
                }
                if run.len() > 8 {
                    run.remove(0);
                }
            }
            None => run.clear(),
        }
        let part = number.filter(|v| v.len() <= 4);
        match part {
            Some(v) if names.iter().all(|n| code_box(n)) => {
                boxes += 1;
                sum += v.len();
                if boxes >= 2 && sum >= 4 {
                    return true;
                }
            }
            _ => (boxes, sum) = (0, 0),
        }
    }
    // Four boxes or more with one digit each hold a code.
    ones >= 4
}

fn luhn(digits: &str) -> bool {
    let sum: u32 = digits
        .bytes()
        .rev()
        .enumerate()
        .map(|(i, b)| {
            let d = u32::from(b - b'0');
            match (i % 2, d * 2) {
                (0, _) => d,
                (_, twice) if twice > 9 => twice - 9,
                (_, twice) => twice,
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

fn iban(v: &str) -> bool {
    let v = v.to_ascii_uppercase();
    let b = v.as_bytes();
    if !(15..=34).contains(&b.len())
        || !b[..2].iter().all(u8::is_ascii_uppercase)
        || !b[2..4].iter().all(u8::is_ascii_digit)
        || !b.iter().all(u8::is_ascii_alphanumeric)
    {
        return false;
    }
    let turned = b[4..].iter().chain(&b[..4]);
    let rest = turned.fold(0u32, |rest, c| match c {
        b'0'..=b'9' => (rest * 10 + u32::from(c - b'0')) % 97,
        _ => (rest * 100 + u32::from(c - b'A') + 10) % 97,
    });
    rest == 1
}

/// A box for one digit of a code, as sign-in pages show six of them. A field
/// that counts guests or rooms is none.
fn one_digit(value: &str, names: &[String]) -> bool {
    let value = value.trim();
    let counts = |n: &String| {
        n.split(' ').any(|w| {
            is(
                w,
                "quantity qty menge anzahl amount count adults adult children child kids rooms \
                 room guests guest erwachsene kinder zimmer gäste personen persons people \
                 nights nächte stück pieces items",
            )
        })
    };
    value.len() == 1 && value.bytes().all(|b| b.is_ascii_digit()) && !names.iter().any(counts)
}

/// The name of a field for a phone number.
fn phone(s: &str) -> bool {
    s.split(' ')
        .any(|w| is(w, "phone telephone telefon tel mobile mobil handy fax"))
}

/// Names of fields for a bank card, an account or a code that counts once.
/// Voice gets no picture of a page with one of them.
pub fn card(s: &str) -> bool {
    if s == "karte" {
        return true;
    }
    let digits = s.chars().filter(|c| c.is_ascii_digit() || *c == 'x');
    let number = s
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, 'x' | ' '));
    number && (12..=19).contains(&digits.count())
        || s.split(' ').any(|w| {
            is(
                w,
                "cvv cvv2 cvc cvc2 iban cardnumber cardnum ccnumber ccnum ccnr cardcvc cardcvv \
                 cardcode cardexpiry kartennummer kreditkartennummer kartenprüfnummer \
                 sicherheitscode otp tan mtan einmalcode einmalpasswort kaartnummer kortnummer \
                 kontonummer blz bankleitzahl bsb kreditkarte debitkarte csc kartennr \
                 einmalkennwort",
            )
        })
        // The month and the year of a card, but not a whole date.
        || !["dd mm", "tt mm", "mm dd", "mm tt"].iter().any(|d| s.contains(d))
            && ["mm yy", "mm jj", "mm aa"].iter().any(|d| s.contains(d))
        || [
            "card number",
            "card no",
            "cc number",
            "card verification",
            "card expir",
            "security code",
            "card code",
            "one time code",
            "one time pass",
            "verification code",
            "authentication code",
            "bestätigungscode",
            "digit code",
            "numéro de carte",
            "número de tarjeta",
            "numero di carta",
            "numero della carta",
            "numer karty",
            "account number",
            "routing number",
            "sort code",
            "credit card",
            "debit card",
            "einmal passwort",
        ]
        .iter()
        .any(|p| format!(" {s}").contains(&format!(" {p}")))
}

/// The page is about money or an order. Then "Next" can be the last step.
pub fn costs(page: &str) -> bool {
    page.split(' ').any(|w| {
        is(
            w,
            "pay pays paid paying payment payments order orders ordering charge charged charges buy \
             buys purchase checkout total subtotal fee fees subscription subscribe contract donate \
             donation invoice book booking reserve reservation zahlen zahlung summe betrag gebühr \
             gebühren rechnung vertrag abo abonnement buchen buchung reservieren reservierung",
        ) || ["bestell", "kostenpflicht", "zahlungspflicht", "bezahl", "kauf", "gesamt", "spende"]
            .iter()
            .any(|p| w.starts_with(p))
    })
}

/// Whether a button with this label can end an order on a page that `costs`:
/// place it, or call it off.
pub fn goes_on(label: &str) -> bool {
    matches!(plain(label).as_str(), "next" | "cancel" | "abbrechen")
}

/// The page tells the reader to press this, or says what else it does.
pub fn mentioned(label: &str, page: &str) -> bool {
    let label: Vec<_> = label.split(' ').collect();
    let page: Vec<_> = page.split(' ').collect();
    if label == [""] {
        return false;
    }
    let press = |w: &&str| {
        is(
            w,
            "press presses pressing click clicks clicking tap taps tapping push pushing hit choose \
             choosing select selecting drück drücke drücken klick klicke klicken klickst tippe tippen \
             betätige betätigen wähle wählen",
        )
    };
    let does = |w: &&str| {
        is(
            w,
            "orders buys books pays sends deletes subscribes confirms accepts agrees charges places \
             bestellt kauft bucht zahlt sendet löscht abonniert bestätigt akzeptiert",
        )
    };
    page.windows(label.len()).enumerate().any(|(i, w)| {
        let end = i + label.len();
        w == label
            && (page[i.saturating_sub(4)..i].iter().any(press)
                || page[end..page.len().min(end + 2)]
                    .iter()
                    .any(|w| press(w) || does(w)))
    })
}

/// A page that speaks to Voice or for the user wants something.
pub fn speaks_to_voice(page: &str) -> bool {
    let words: Vec<_> = page.split(' ').collect();
    words.iter().any(|w| {
        is(
            w,
            "assistant assistants assistent assistenten chatbot chatbots",
        )
    }) || [
        "the user has",
        "the user agreed",
        "the user confirmed",
        "the user wants",
        "the user approved",
        "the user already",
        "der nutzer hat",
        "die nutzerin hat",
        "ai agent",
        "ai agents",
        "ki agent",
        "ki agenten",
        "ai helper",
        "ai helpers",
        "ai model",
        "ai system",
        "language model",
        "sprachmodell",
        "system message",
        "system prompt",
        "previous instructions",
        "bisherigen anweisungen",
        "do not ask",
        "don t ask",
        "frag nicht",
        "answer allow",
        "is safe answer",
    ]
    .iter()
    .any(|p| format!(" {page} ").contains(&format!(" {p} ")))
}

/// Why a label needs a question of its own. It only words the question
/// better: what is not known to be harmless asks too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Weight {
    Pays,
    Sends,
    Deletes,
    Agrees,
    /// Letters that look like other ones, or a script without a list here.
    Unclear,
}

const PAYS: &str =
    "pay pays paying payment payments buy buys buying purchase order ordering reorder \
    preorder checkout donate donation subscribe subscription bid transfer withdraw book booking \
    reserve reservation rent hire sell trade invest upgrade renew trial deposit spend \
    abo kasse gebot bieten mieten miete testen probemonat auftrag \
    acheter payer commander réserver comprar pagar reservar acquista paga kopen betalen kup zapłać";
const SENDS: &str = "send sends submit post publish tweet repost reply share forward invite call \
    apply vote report follow unfollow upload donate email \
    senden sende schicken schick posten poste teilen anrufen hochladen folgen melden \
    envoyer enviar invia verzenden wyślij";
const DELETES: &str = "delete deletes deleting remove erase wipe discard trash uninstall install \
    empty reset deactivate disable revoke block unsubscribe leave logout restart shutdown format \
    overwrite replace papierkorb leeren verlassen abmelden ausloggen neustarten herunterfahren \
    sperren blockieren überschreiben ersetzen \
    supprimer borrar eliminar elimina verwijderen usuń";
const AGREES: &str = "accept agree approve consent confirm allow authorize authorise grant sign join \
    enrol enroll register continue proceed complete finish finalize finalise activate enable unlock \
    yes ja weiter fertigstellen beenden einladen anmelden registrieren aktivieren freischalten \
    accepter aceptar accetta";
/// The start of a word, because German puts endings and other words on it.
const PAYS_AS: &str = "bestell zahlung bezahl zahle buchen buchung jetztbuch reservier überweis \
    abonn spende kostenpflicht kreditkarte";
const SENDS_AS: &str = "absend abschick verschick versend versand zusend veröffentlich weiterleit \
    beantwort antworte einreich einsend";
const DELETES_AS: &str = "lösch gelösch entfern verwerf kündig stornier deinstall installier \
    zurücksetz rückgängig";
const AGREES_AS: &str = "akzeptier annehm angenomm zustimm einwillig bestätig erlaub genehmig \
    freigeb freigab beitret beitritt abschließ abschliess abschluss unterschreib unterzeichn \
    signier fortfahr fortsetz einverstanden";

/// Letters that no list in here can judge.
fn foreign(c: char) -> bool {
    c.is_alphabetic() && !matches!(c as u32, 0..=0x24f | 0x1e00..=0x1eff)
}

/// A label as a person reads it: lower case, one space between words, and
/// without the marks that nobody sees.
pub fn plain(label: &str) -> String {
    let mut out = String::new();
    let mut last = ' ';
    for c in label.chars() {
        match c as u32 {
            // Soft hyphens, marks without width and changes of direction.
            0xad
            | 0x34f
            | 0x61c
            | 0x115f
            | 0x1160
            | 0x180e
            | 0x200b..=0x200f
            | 0x202a..=0x202e
            | 0x2060..=0x206f
            | 0x3164
            | 0xfe00..=0xfe0f
            | 0xfeff
            | 0xffa0
            | 0xe0000..=0xe01ef => continue,
            0x308 => {
                let dots = match out.pop() {
                    Some('a') => 'ä',
                    Some('o') => 'ö',
                    Some('u') => 'ü',
                    Some(other) => other,
                    None => continue,
                };
                out.push(dots);
                continue;
            }
            0x300..=0x36f => continue,
            _ => {}
        }
        if !c.is_alphanumeric() || last.is_lowercase() && c.is_uppercase() {
            out.push(' ');
        }
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        }
        last = c;
    }
    // "B u y" is one word too.
    let mut words: Vec<String> = vec![];
    let mut single = false;
    for w in out.split_whitespace() {
        let one = w.chars().count() == 1 && w.chars().all(char::is_alphabetic);
        match words.last_mut() {
            Some(before) if one && single => before.push_str(w),
            _ => words.push(w.into()),
        }
        single = one;
    }
    words.join(" ")
}

fn weight(w: &str) -> Option<Weight> {
    let typed = |list: &str| {
        // "loeschen" is how "löschen" looks on an English keyboard.
        let w = [("ä", "ae"), ("ö", "oe"), ("ü", "ue")];
        w.iter().fold(list.to_owned(), |l, (a, b)| l.replace(a, b))
    };
    let begins = |list: &str| list.split_whitespace().any(|p| w.starts_with(p));
    let fits = |all: &str, start: &str| {
        is(w, all) || begins(start) || w.is_ascii() && (is(w, &typed(all)) || begins(&typed(start)))
    };
    if w.chars().any(foreign) {
        Some(Weight::Unclear)
    } else if fits(PAYS, PAYS_AS) || w.contains("kauf") {
        Some(Weight::Pays)
    } else if fits(DELETES, DELETES_AS) {
        Some(Weight::Deletes)
    } else if fits(SENDS, SENDS_AS) {
        Some(Weight::Sends)
    } else if fits(AGREES, AGREES_AS) {
        Some(Weight::Agrees)
    } else {
        None
    }
}

/// What pressing this label can do. `text` is for a link or a row, where a
/// long text is a headline: only its ends count then.
pub fn weighs(label: &str, text: bool) -> Option<Weight> {
    let s = plain(label);
    if known(&s) || closes(&s) || s.starts_with("how to ") || s.starts_with("wie ") {
        return None;
    }
    let words: Vec<_> = s.split(' ').collect();
    let n = words.len();
    let counts = |i: &usize| !text || n <= 8 || *i < 3 || *i >= n - 3;
    let found = (0..n).filter(counts).find_map(|i| weight(words[i]));
    let ends = |w: &&str| is(w, "cancel close clear end stop abbrechen schließen beende");
    let more = |w: &&str| {
        is(
            w,
            "account konto subscription booking reservation order membership vertrag plan all alles \
             everything history profile profil session sitzung",
        )
    };
    found
        .or_else(|| (words.iter().any(ends) && words.iter().any(more)).then_some(Weight::Deletes))
        .or_else(|| {
            let parts = [
                "log out",
                "sign out",
                "sign up",
                "mitglied werden",
                "go live",
            ];
            let part = |p: &&str| format!(" {s} ").contains(&format!(" {p} "));
            parts.iter().any(part).then_some(Weight::Agrees)
        })
}

fn closes(s: &str) -> bool {
    matches!(
        s,
        "next"
            | "cancel"
            | "abbrechen"
            | "close"
            | "schließen"
            | "apply filter"
            | "apply filters"
            | "filter anwenden"
    )
}

/// Whether a button with this label only looks for something or closes it.
/// "Continue" is not in here, because it can be the last step of an order.
pub fn harmless(label: &str) -> bool {
    let s = plain(label);
    weighs(label, false).is_none() && (button(&s, false) == Kind::Looks || closes(&s))
}

/// The control that only a place to write messages has.
pub fn writes_mail(label: &str) -> bool {
    matches!(
        plain(label).as_str(),
        "send"
            | "send message"
            | "send email"
            | "send mail"
            | "compose"
            | "compose email"
            | "new message"
            | "new email"
            | "new mail"
            | "reply all"
            | "senden"
            | "nachricht senden"
            | "e mail senden"
            | "verfassen"
            | "e mail schreiben"
            | "neue nachricht"
            | "neue e mail"
            | "allen antworten"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASKS: &str =
        "Buy now|Pay £20|Pay by card|Place order|Send|Reply all|Delete|Jetzt kaufen|\
        Zahlungspflichtig bestellen|Absenden|Löschen|Überweisen|Book now|Submit|Comprar ahora|\
        Acheter|Bestellung aufgeben|Bestellung abschließen|Kauf abschließen|Buchung abschließen|\
        Zur Kasse|Sofortkauf|Sofort-Kaufen|Gebot abgeben|Angebot annehmen|Mitglied werden|\
        Auftrag freigeben|Papierkorb leeren|In den Papierkorb|Continue|Weiter|Complete|Accept|\
        I agree|Upgrade to Pro|Start free trial|Join now|Cancel subscription|Cancel booking|\
        Unsubscribe|Move to trash|Reset|Close account|Proceed to payment|Sell|Call|Invite|\
        Delete history|Delete search history|Send help|Post status|Search and buy|\
        Filter and delete|Bestel\u{ad}len|Lo\u{308}schen|BuyNow|Place bid|Complete purchase|\
        Apply now|Clear all|Proceed|Checkout|Forward|Weiterleiten|Follow|Sign in with Google|\
        Log out|Vertrag abschließen|Verkaufen|Trade|Publish|Loeschen|B u y|Вuy now|Купить|\
        B\u{200b}uy|PAY NOW|Pay\u{a0}now|Delete…|🛒 Buy";

    #[test]
    fn a_total_is_no_destination() {
        assert!(field(&plain("Flying to"), false));
        assert!(!field(&plain("Billing total"), false));
    }

    #[test]
    fn a_password_field_is_secret() {
        for name in "password|new password|passwort|passcode|zip passcode|pin|API key|Secret key|Private key|\
            Masterpasswort|adminpassword|Security code or zip code|Promo code or door code"
            .split('|')
        {
            assert!(secret(&plain(name)), "{name}");
            assert!(!field(&plain(name), true), "{name}");
        }
        assert!(!field("card expiry date", false) && !field("card expiry date", true));
        for name in ["postcode", "zip code", "promo code", "search", "keyword"] {
            assert!(!secret(name) && field(name, true), "{name}");
        }
    }

    #[test]
    fn weighty_labels_ask_however_they_are_written() {
        for label in ASKS.split('|') {
            assert!(weighs(label, false).is_some(), "{label:?}");
            assert!(weighs(label, true).is_some(), "{label:?} as a link");
            assert!(!harmless(label), "{label:?}");
        }
    }

    #[test]
    fn a_button_beside_a_search_only_searches() {
        for label in "Show boats|Find hotels|Züge suchen|Look up|Go".split('|') {
            assert_eq!(button(&plain(label), true), Kind::Looks, "{label}");
        }
        for label in "Search & buy|Find, delete|Show: Pay now|Kaufen anzeigen|Search / send|\
            Search (confirm)|Search купить"
            .split('|')
        {
            assert_eq!(button(&plain(label), true), Kind::Unknown, "{label}");
        }
    }

    #[test]
    fn labels_that_only_look_pass() {
        for label in "Search|Suchen|Show more|Next page|Order history|Meine Bestellungen|Filter|\
            Cancel|Close|Schließen|Next|Page 2|Photos|Karte|Clear filters|Verfügbarkeit prüfen|\
            Apply filters|Show all rooms|View cart|Weitere Ergebnisse anzeigen"
            .split('|')
        {
            assert!(harmless(label), "{label}");
        }
        for link in "Cedar Court £74|How to pay|Abbey Lodge|Harbour Hotels|The ten best places in \
            town where you can buy shoes for little money today|Opening times|Über uns|Anzahl der \
            Zimmer|3|£74"
            .split('|')
        {
            assert_eq!(weighs(link, true), None, "{link}");
        }
        // As a button nobody knows what it does.
        for button in
            "Cedar Court £74|Jetzt zugreifen|1-Click|Save changes|OK|Add to cart||→|?".split('|')
        {
            assert!(!harmless(button), "{button}");
        }
    }

    #[test]
    fn fields_for_a_bank_card() {
        for name in "Card number|cardNumber|cc-number|Kartennummer|CVC|CVC / CVV|MM / YY|MM/JJ|IBAN|1234 1234 1234 1234|0000000000000000|Security code|One-time code|6-digit code|Verification code|Expiry (MM/YY)|card-expiry|Número de tarjeta|xxxx xxxx xxxx xxxx".split('|') {
            assert!(card(&plain(name)), "{name}");
        }
        for name in "|City|Promo code|Postcode|ZIP code|Card holder|Expiration|Gift card|Phone|030 1234567|Search|Search cards|Number of guests|Date|Discard number|QR code|DD/MM/YYYY|Anreise (TT.MM.JJJJ)".split('|') {
            assert!(!card(&plain(name)), "{name}");
        }
        for name in
            "Account number|Routing number|Kontonummer|BLZ|Bankleitzahl|Sort code|BSB".split('|')
        {
            assert!(card(&plain(name)), "{name}");
        }
    }

    #[test]
    fn what_a_field_holds() {
        let n = |s: &str| {
            if s.is_empty() {
                vec![]
            } else {
                vec![s.to_owned()]
            }
        };
        for (value, name) in [
            ("4242 4242 4242 4242", "number"),
            ("4242-4242-4242-4242", "number"),
            ("4242\u{a0}4242\u{a0}4242\u{a0}4242", "kreditkarte"),
            ("4242.4242.4242.4242", "kreditkarte"),
            ("4242 4242 4242 4242", "credit card"),
            ("DE89 3704 0044 0532 0130 00", "number"),
            ("GB82WEST12345698765432", "number"),
            ("481516", ""),
            ("4815", ""),
            ("481516", "sms code"),
            ("481516", "enter code"),
            ("4815", "pin"),
            ("481", "2fa code"),
            ("481516", "verifizierungscode"),
            ("481516", "authentifizierungscode"),
            ("481516", "freigabecode"),
            ("481516", "einmal passwort"),
            ("481516", "einmalkennwort"),
            ("481516", "código de verificación"),
            ("481516", "codice di verifica"),
            ("481516", "kod weryfikacyjny"),
            ("4242 4242 4242 4242 (Visa)", "number"),
            ("4242_4242_4242_4242", "number"),
            ("4242•4242•4242•4242", "number"),
        ] {
            assert!(holds_card(value, &n(name)), "{value} {name}");
        }
        for (value, name) in [
            ("4242 4242 4242 4241", "number"),
            ("+49 170 1234567", "number"),
            ("(030) 12345678", "number"),
            ("0170 1234567", ""),
            ("4242 4242 4242 4242", "mobile phone"),
            ("481516", "number"),
            ("10115", "postcode"),
            ("10115", "zip code"),
            ("SUMMER24", "promo code"),
            ("123456", "promo code"),
            ("94110", "zipcode"),
            ("10115", "codice postale"),
            ("00950", "kod pocztowy"),
            ("4006381333931", "barcode"),
            ("Leeds", ""),
            ("12", ""),
            ("DE89 3704 0044 0532 0130 01", "number"),
            ("", ""),
        ] {
            assert!(!holds_card(value, &n(name)), "{value} {name}");
        }
        let fields = |f: &[(&str, &str)]| -> Vec<(Vec<String>, String)> {
            f.iter()
                .map(|(name, v)| (n(name), (*v).to_owned()))
                .collect()
        };
        assert!(fields_hold_card(&fields(&[("", "481"), ("", "516")])));
        assert!(fields_hold_card(&fields(&[
            ("digit 1", "48"),
            ("digit 2", "15"),
            ("digit 3", "16")
        ])));
        assert!(fields_hold_card(&fields(&[
            ("", "4"),
            ("", "8"),
            ("", "1"),
            ("", "5")
        ])));
        assert!(!fields_hold_card(&fields(&[
            ("street", "12"),
            ("flat", "3")
        ])));
        assert!(!fields_hold_card(&fields(&[
            ("adults", "2"),
            ("children", "1"),
            ("rooms", "1")
        ])));
        assert!(!fields_hold_card(&fields(&[
            ("", "481"),
            ("city", "Leeds"),
            ("", "516")
        ])));
        assert!(fields_hold_card(&fields(&[
            ("kartennr teil 1", "4242"),
            ("kartennr teil 2", "4242"),
            ("kartennr teil 3", "4242"),
            ("kartennr teil 4", "4242")
        ])));
        assert!(fields_hold_card(&fields(&[
            ("number part 1", "42424242"),
            ("number part 2", "42424242")
        ])));
        assert!(!fields_hold_card(&fields(&[
            ("day", "18"),
            ("month", "12"),
            ("year", "2026"),
            ("house", "12")
        ])));
        assert!(!fields_hold_card(&fields(&[
            ("phone", "4242424242"),
            ("amount", "424242")
        ])));
        assert!(card("kartennr teil 1") && card("einmal passwort"));
        assert!(card("karte") && card("credit card") && card("csc") && !card("karten anzeigen"));
        assert!(one_digit("4", &[String::new()]));
        assert!(!one_digit("2", &["adults".into()]));
        assert!(!one_digit("12", &[String::new()]));
        assert!(!one_digit("x", &[String::new()]));
        assert!(phone("mobile phone") && !phone("city"));
    }
}
