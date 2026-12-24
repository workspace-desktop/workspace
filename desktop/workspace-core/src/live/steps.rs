//! The few steps that Voice may take without a question. Every step with hands
//! comes through here, also in a hidden browser. What is not on the list asks,
//! and Core words the question with what it read itself.
use super::{
    controls::bus::page::{Page, Spot},
    *,
};
use voice_protocol::harmless::{self, Weight};

#[derive(Debug, PartialEq)]
pub(super) enum Verdict {
    Pass,
    Refuse,
    Ask(String),
}

/// Where a step happens, as Core knows it.
#[derive(Default)]
pub(super) struct Where<'a> {
    pub page: Option<&'a Page>,
    /// A browser that gave its address.
    pub browser: bool,
    /// Voice only reads in a mailbox.
    pub mail: bool,
    /// The browser that Core started for Voice.
    pub private: bool,
    /// The owner let Voice play this game.
    pub game: bool,
    /// Plain words that Voice typed into the field with this path.
    pub searched: Option<&'a str>,
    /// Voice wants a question, or the owner wants one for each step.
    pub ask: bool,
    /// A link under the click goes from a list of results to another site.
    pub away: bool,
}

/// On one line, and with a mark where something is missing.
fn short(text: &str, most: usize) -> String {
    let words: Vec<_> = text.split_whitespace().collect();
    let words = words.join(" ");
    let mut cut: String = words.chars().take(most).collect();
    if cut.len() < words.len() {
        cut.push('…');
    }
    format!("{cut:?}")
}

fn quoted(label: &str) -> String {
    short(label, 120)
}

/// What Voice wrote, on one line. It stands beside the question of Core and
/// is no part of it.
pub(super) fn said(words: &str) -> String {
    format!("Voice says: {}", short(words, 240))
}

fn does(weight: Option<Weight>) -> &'static str {
    match weight {
        Some(Weight::Pays) => " This can pay or order something.",
        Some(Weight::Sends) => " This can send or post something.",
        Some(Weight::Deletes) => " This can delete or cancel something.",
        Some(Weight::Agrees) => " This can agree to something or confirm it.",
        Some(Weight::Unclear) | None => " Workspace doesn't know what it does.",
    }
}

const ORDERS: &str = " This can place or cancel an order.";

impl Spot {
    /// A button such as "Next". What the page is about is only known from the
    /// parts that Voice asked for, so it always needs a question.
    pub(super) fn goes_on(&self) -> bool {
        !self.opens() && (self.next || harmless::goes_on(&self.name))
    }

    fn weight(&self) -> Option<Weight> {
        harmless::weighs(&self.name, self.long()).or(self.inside)
    }

    /// A left click on it only looks around.
    fn safe(&self) -> bool {
        if self.cut || self.weight().is_some() {
            return false;
        }
        if self.entry() {
            return true;
        }
        // Around plain words, anything can wait for the click.
        if !self.pressable() {
            return false;
        }
        let label = self.label();
        let readable = label.chars().any(char::is_alphanumeric);
        let looks = |s: &str| s.is_empty() || harmless::harmless(s);
        readable && (self.opens() || looks(&label) && looks(&self.shown))
    }

    /// Its name, and the words that show if they are others.
    fn called(&self) -> String {
        let name = self.label();
        let shown = harmless::plain(&self.shown);
        if shown.is_empty() || harmless::plain(&name) == shown {
            return quoted(&name);
        }
        format!("{}, which shows {}", quoted(&name), quoted(&self.shown))
    }
}

/// Keys that only move around in a page.
pub(super) fn moves(key: &str) -> bool {
    let key = key.to_ascii_lowercase().replace(['_', ' '], "");
    matches!(
        key.as_str(),
        "up" | "down"
            | "left"
            | "right"
            | "pageup"
            | "pagedown"
            | "home"
            | "end"
            | "escape"
            | "esc"
            | "tab"
            | "shift+tab"
    )
}

/// The browser goes back or forward one page.
fn back(key: &str) -> bool {
    matches!(key.to_ascii_lowercase().as_str(), "alt+left" | "alt+right")
}

fn enter(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "enter" | "return" | "kp_enter"
    )
}

/// Words that a browser searches for. Anything else can be an address.
fn searches(text: &str) -> bool {
    // Browsers read these like the letters and signs of ASCII.
    let ascii = |c| match c {
        '！'..='～' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
        '。' | '｡' => '.',
        _ => c,
    };
    let text: String = text.trim().chars().map(ascii).collect();
    // What follows these belongs to the address of the first word, spaces
    // too: "evil.example?q=two words".
    let first = text.split_whitespace().next().unwrap_or_default();
    !text.contains([':', '/', '\\', '@'])
        && !first.contains(['?', '#'])
        && !text.eq_ignore_ascii_case("localhost")
        && (text.contains(' ') || !text.contains('.'))
}

/// It leaves nothing in an address bar but words to search for. Next to what
/// stood there, the same words can make another address.
pub(super) fn types_search(step: &Step) -> bool {
    matches!(step, Step::Type { text, replace: true } if searches(text))
}

fn walks(key: &str) -> bool {
    matches!(
        key.to_ascii_lowercase().as_str(),
        "ctrl" | "shift" | "space" | "w" | "a" | "s" | "d" | "up" | "down" | "left" | "right"
    )
}

fn plays(step: &Step) -> bool {
    let plain = |key: &String| {
        let key = key.to_ascii_lowercase();
        let function = key
            .strip_prefix('f')
            .is_some_and(|n| n.parse::<u8>().is_ok());
        !function
            && !["alt", "super", "meta", "win"]
                .iter()
                .any(|m| key.contains(m))
    };
    match step {
        Step::Click { .. } | Step::Drag { .. } => true,
        Step::Press { key } => plain(key) && !key.contains('+'),
        // Ctrl is for crouching. With a letter that moves nobody it is a
        // shortcut, and Ctrl+Q quits many games.
        Step::Hold { keys, .. } => {
            let has_ctrl = keys.iter().any(|k| k.eq_ignore_ascii_case("ctrl"));
            keys.iter().all(|k| plain(k) && (!has_ctrl || walks(k)))
        }
        _ => false,
    }
}

/// Whether Core has to read the app before it can judge this step: the places
/// in the picture, and whether it needs the field with the focus.
pub(super) fn reads(step: &Step) -> (Vec<Point>, bool) {
    match step {
        Step::Click { at, .. } => (vec![*at], false),
        Step::Drag { from, to } => (vec![*from, *to], false),
        Step::Press { key } if moves(key) || back(key) => (vec![], false),
        Step::Type { .. } | Step::Press { .. } | Step::Hold { .. } => (vec![], true),
        _ => (vec![], false),
    }
}

pub(super) fn judge(step: &Step, w: &Where) -> Verdict {
    use Verdict::*;
    let spot = |i: usize| w.page.and_then(|p| p.spots.get(i)?.as_ref());
    let focus = w.page.and_then(|p| p.focus.as_ref());
    let secret = |s: &Spot| s.secret() || s.field() && harmless::secret(&harmless::plain(&s.name));
    if w.game && !w.ask && plays(step) {
        return Pass;
    }
    let (pass, question) = match step {
        Step::Click { at: _, button } => {
            let spot = spot(0);
            if spot.is_some_and(Spot::secret) {
                return Refuse;
            }
            let how = match button {
                Button::Left => "Press",
                Button::Double => "Double-click",
                Button::Right => "Right-click",
                Button::Middle => "Middle-click",
            };
            let name = spot.map(Spot::label).unwrap_or_default();
            let last = spot.is_some_and(Spot::goes_on);
            let question = if name.is_empty() {
                format!("{how} a place without a name? Workspace can't read what is there.")
            } else {
                let weight = spot.and_then(Spot::weight);
                let last = weight.is_none() && last;
                let what = if last { ORDERS } else { does(weight) };
                let called = spot.map(Spot::called).unwrap_or_default();
                format!("{how} {}?{what}", called)
            };
            // Nobody knows where the rest of a cut link leads.
            let away = |s: &Spot| w.away && s.link.is_some() && !s.cut;
            let safe = spot.is_some_and(|s| s.safe() || away(s)) && !last;
            let reads = matches!(button, Button::Left | Button::Double)
                && !name.is_empty()
                && spot.is_some_and(|s| s.weight().is_none());
            if w.mail && !reads {
                return Refuse;
            }
            (safe && *button == Button::Left, question)
        }
        Step::Drag { .. } => {
            let name = |s: Option<&Spot>| match s {
                Some(s) if !s.label().is_empty() => s.called(),
                _ => "a place without a name".into(),
            };
            let ends = [spot(0), spot(1)];
            let weight = ends.into_iter().flatten().find_map(Spot::weight);
            let question = format!(
                "Hold the mouse button on {} and let go on {}?{}",
                name(ends[0]),
                name(ends[1]),
                weight.map_or("", |w| does(Some(w)))
            );
            (false, question)
        }
        Step::Press { key } => {
            let around = moves(key) || w.browser && back(key);
            let search = enter(key)
                && focus.is_some_and(|f| {
                    let name = harmless::plain(&f.name);
                    let bar = harmless::address_bar(&name);
                    f.one_line()
                        && harmless::field(&name, false)
                        && (!bar || w.private || w.searched == Some(&f.path))
                });
            if focus.is_some_and(secret) {
                return Refuse;
            }
            let name = if key == " " { "space" } else { key };
            let mut question = format!("Press the key {}?", quoted(name));
            question += &gets(focus);
            if enter(key) {
                question += " This can send or confirm something.";
            }
            if w.mail && !around {
                return Refuse;
            }
            (around || search, question)
        }
        Step::Type { text, replace } => {
            let name = focus.map(|f| harmless::plain(&f.name)).unwrap_or_default();
            if w.mail || focus.is_some_and(secret) {
                return Refuse;
            }
            let safe = focus.is_some_and(Spot::one_line)
                && !text.chars().any(char::is_control)
                && harmless::field(&name, false)
                && (!harmless::address_bar(&name) || w.private || types_search(step));
            let how = match replace {
                true => "Replace all the text there with this?",
                false => "Type this?",
            };
            (safe, format!("{how}{}\n\n{text:?}", gets(focus)))
        }
        Step::Hold {
            keys, buttons, ms, ..
        } => {
            let mut held: Vec<_> = keys.iter().map(|k| quoted(k)).collect();
            held.extend(buttons.iter().map(|b| match b {
                Button::Left | Button::Double => "the left mouse button".into(),
                Button::Right => "the right mouse button".to_owned(),
                Button::Middle => "the middle mouse button".into(),
            }));
            let held = held.join(" and ");
            (
                false,
                format!("Hold {held} for {ms} ms? Workspace can't tell what this does."),
            )
        }
        _ => return Pass,
    };
    if w.mail && !pass && !matches!(step, Step::Click { .. }) {
        return Refuse;
    }
    if pass && !w.ask {
        Pass
    } else {
        Ask(question)
    }
}

/// Where the keys go.
fn gets(focus: Option<&Spot>) -> String {
    match focus.map(Spot::label) {
        Some(name) if !name.is_empty() => format!(" It goes to {}.", quoted(&name)),
        _ => " Workspace can't read where it goes.".into(),
    }
}
