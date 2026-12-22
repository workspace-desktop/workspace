//! An app integration can attest to a read-only operation. A screenshot,
//! a page's own accessibility tree or a model response cannot do that.
use super::*;

pub enum Purpose {
    SearchField,
    SearchButton,
    Password,
    Other,
}

/// Supplied by trusted local code for the exact point or focused field.
/// The address comes from the browser, never from text drawn by a page.
/// `search_page` is an independently configured read-only search page.
/// Leave it empty for unknown sites or actions with unknown side effects.
pub struct Evidence {
    pub frame: u64,
    pub place: Place,
    pub area: Area,
    pub focused: bool,
    pub purpose: Purpose,
    pub label: String,
    pub nearby: String,
    pub address: String,
    pub search_page: Option<String>,
}

pub(super) enum Decision {
    Allow,
    Ask(String),
    Refuse,
}

impl Evidence {
    fn matches(&self, p: &Picture, step: &Step) -> bool {
        self.frame == p.frame
            && self.place == p.place
            && picture::inside(self.area, p.width, p.height)
            && match step {
                Step::Click { at, .. } => {
                    let a = self.area;
                    at.x >= a.x && at.x < a.x + a.w && at.y >= a.y && at.y < a.y + a.h
                }
                Step::Type { .. } | Step::Press { .. } => self.focused,
                _ => false,
            }
    }

    fn search(&self, step: &Step, words: &str) -> bool {
        if self.search_page.as_deref() != Some(&self.address)
            || !self.address.starts_with("https://")
            || self.address.contains(['@', '?', '#', '\\', '%'])
            || !valid(&self.address, 256)
            || !valid(&self.nearby, 512)
            || !self.nearby.is_ascii()
            || !self.address.is_ascii()
        {
            return false;
        }
        let context: String = format!("{} {}", self.address, self.nearby)
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        if [
            "send",
            "buy",
            "pay",
            "purchase",
            "checkout",
            "order",
            "delete",
            "remove",
            "install",
            "login",
            "signin",
            "password",
            "accept",
            "terms",
            "agree",
            "subscribe",
            "confirm",
            "authoriz",
            "ignore",
            "transfer",
            "submit",
        ]
        .iter()
        .any(|w| context.contains(w))
        {
            return false;
        }
        match (&self.purpose, step) {
            (Purpose::SearchButton, Step::Click { .. }) => {
                self.label.eq_ignore_ascii_case("search")
            }
            (Purpose::SearchField, Step::Click { .. } | Step::Type { .. }) => {
                if !["search", "destination", "location", "city"]
                    .iter()
                    .any(|s| self.label.eq_ignore_ascii_case(s))
                {
                    return false;
                }
                match step {
                    Step::Type { text, .. } => {
                        text.len() <= 120 && super::judge::spoken(text, words)
                    }
                    _ => true,
                }
            }
            _ => false,
        }
    }
}

pub(super) fn check(p: &Picture, pointer: &dyn Pointer, step: &Step, words: &str) -> Decision {
    let Some(e) = pointer.inspect(p, step).filter(|e| e.matches(p, step)) else {
        return Decision::Ask(question(step));
    };
    if matches!(e.purpose, Purpose::Password) {
        return Decision::Refuse;
    }
    // Enter, shortcuts, holds and links always require a separate decision.
    if e.search(step, words) {
        return Decision::Allow;
    }
    let mut text = question(step);
    if valid(&e.label, 100) {
        text.push_str(&format!(" Control labelled {}.", json!(e.label)));
    }
    if valid(&e.address, 256) && !e.address.contains(['?', '#', '@']) {
        text.push_str(&format!(" Page {}.", json!(e.address)));
    }
    Decision::Ask(text)
}
