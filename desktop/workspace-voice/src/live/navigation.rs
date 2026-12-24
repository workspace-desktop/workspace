//! Reversible commands with a narrow grammar. A speech guess never authorizes
//! typing, submitting a form or choosing a link.
use super::*;

pub(super) fn browser(p: &Picture) -> bool {
    p.focused_app().is_some_and(|app| {
        matches!(
            app.to_ascii_lowercase().as_str(),
            "firefox"
                | "org.mozilla.firefox"
                | "chromium"
                | "google-chrome"
                | "org.chromium.chromium"
        )
    })
}

pub(super) enum Navigation {
    Scroll(i8),
    Shortcut(&'static str),
}

pub(super) fn parse(line: &str) -> Option<Navigation> {
    let line = line.strip_prefix("please ").unwrap_or(line);
    let line = line.strip_suffix(" please").unwrap_or(line);
    match line {
        "go back" | "go back a page" | "go back one page" => Some(Navigation::Shortcut("Alt+Left")),
        "next tab" | "go to the next tab" | "switch to the next tab" => {
            Some(Navigation::Shortcut("Ctrl+Tab"))
        }
        "previous tab" | "go to the previous tab" => Some(Navigation::Shortcut("Ctrl+Shift+Tab")),
        "new tab" | "open a new tab" | "open another tab" => Some(Navigation::Shortcut("Ctrl+T")),
        _ => {
            let tail = line
                .strip_prefix("scroll ")
                .or_else(|| line.strip_prefix("crawl "))
                .or_else(|| line.strip_prefix("cool "))?;
            let (direction, amount) = tail.split_once(' ').unwrap_or((tail, ""));
            let count = match amount {
                "" | "this page" | "this pea" | "this pay" | "this document" | "the pane"
                | "the page" | "on this page" | "a page" | "one page" | "1 page" | "one pea"
                | "one pay" => 5,
                "a bit"
                | "a little"
                | "a little on this page"
                | "a little on this pea"
                | "a little bit" => 3,
                _ => return None,
            };
            Some(Navigation::Scroll(match direction {
                "up" => -count,
                "down" => count,
                _ => return None,
            }))
        }
    }
}

impl Navigation {
    pub fn step(&self, p: &Picture) -> Option<Step> {
        if !browser(p) {
            return None;
        }
        let w = p.windows.iter().find(|w| w.focused)?;
        Some(match self {
            Self::Scroll(steps) => Step::Scroll {
                at: center(w.area),
                steps: *steps,
            },
            Self::Shortcut(key) => Step::Press { key: (*key).into() },
        })
    }
}

// Evaluate only fully spoken integer sums. Never evaluate text from a page.
pub(super) fn sum(line: &str) -> Option<String> {
    let expr = ["what is ", "what s ", "calculate "]
        .iter()
        .find_map(|s| line.strip_prefix(s))
        .unwrap_or(line);
    let (a, b) = expr
        .split_once(" plus ")
        .or_else(|| expr.strip_prefix("add ")?.split_once(" and "))?;
    fn number(s: &str) -> Option<u32> {
        const SMALL: [&str; 21] = [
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
            "twenty",
        ];
        s.parse()
            .ok()
            .or_else(|| SMALL.iter().position(|v| *v == s).map(|i| i as u32))
    }
    let (a, b) = (number(a)?, number(b)?);
    Some(format!("{a} + {b} = {}", a.checked_add(b)?))
}

#[test]
fn no_navigation_from_a_compound_command() {
    for s in [
        "crawl down this pea",
        "scroll up",
        "go back",
        "open a new tab",
    ] {
        assert!(parse(s).is_some());
    }
    for s in [
        "go back and send it",
        "crawl down to buy",
        "scroll down and pay",
        "type scroll up",
    ] {
        assert!(parse(s).is_none());
    }
    assert_eq!(
        sum("what is twelve plus 45").as_deref(),
        Some("12 + 45 = 57")
    );
    assert_eq!(sum("add 4294967295 and 1"), None);
    assert_eq!(sum("send twelve plus one"), None);
}

pub(super) fn scroll_then_read(line: &str) -> bool {
    [
        "scroll down this article and tell me ",
        "scroll down the page and tell me ",
        "scroll down and read ",
        "scroll down and tell me ",
    ]
    .iter()
    .any(|prefix| line.strip_prefix(prefix).is_some_and(|s| !s.is_empty()))
}

// Only a reading question can use a homophone from the current view.
pub(super) fn reading_hint(line: &str, picture: &Picture) -> Option<&'static str> {
    if matches!(
        picture.focused_app(),
        Some("org.gnome.Nautilus" | "nautilus")
    ) && line
        .split_whitespace()
        .any(|w| w.len() > 5 && w.ends_with("fold"))
    {
        return Some("A name ending in fold may mean the preceding word followed by folder. Read the matching folder name in the picture.");
    }
    if browser(picture)
        && line.split_whitespace().any(|w| w == "bookies")
        && picture
            .windows
            .iter()
            .any(|w| w.focused && w.title.to_lowercase().contains("bookcase"))
    {
        return Some("The spoken word bookies may mean bookcases here. Compare with the picture.");
    }
    None
}

// Compare the average brightness of small tiles across the picture. Single
// points miss a few new lines of text. A blinking caret or hover effect
// cannot establish that the browser moved to new content.
pub(super) fn sample(p: &Picture) -> Vec<u8> {
    let (w, h) = (p.width as usize, p.height as usize);
    (0..32)
        .flat_map(|y| {
            (0..48).map(move |x| {
                let (mut sum, mut count) = (0, 0);
                for row in (y * h / 32..(y + 1) * h / 32).step_by(2) {
                    for column in (x * w / 48..(x + 1) * w / 48).step_by(2) {
                        sum += usize::from(p.bgra[4 * (row * w + column) + 1]);
                        count += 1;
                    }
                }
                (sum / count.max(1)) as u8
            })
        })
        .collect()
}

pub(super) fn changed(old: &[u8], p: &Picture) -> bool {
    old.iter()
        .zip(sample(p))
        .filter(|(a, b)| a.abs_diff(*b) > 10)
        .take(24)
        .count()
        >= 24
}

#[test]
fn compound_scroll_only_permits_reading_afterwards() {
    assert!(scroll_then_read(
        "scroll down this article and tell me about bees"
    ));
    assert!(!scroll_then_read("scroll down and order the shoes"));
}

// A partial is evidence only for an exact, harmless navigation request.
// The action still requires a focused browser on a fresh frame.
pub(super) fn resolve(words: String, partial: &str) -> String {
    let line = host::normalized(&words);
    if let Some(tail) = line.strip_prefix("cool ") {
        if parse(&line).is_some() {
            return format!("scroll {tail}");
        }
    }
    if matches!(line.as_str(), "crawdow 1 page" | "crawdow one page")
        && host::normalized(partial).starts_with("crawl down ")
    {
        return "Scroll down one page".into();
    }
    match (line.as_str(), host::normalized(partial).as_str()) {
        ("go back one pay" | "go back one pea", "go back one page")
        | ("crawl down this pea", "scroll down this page") => partial.into(),
        _ => words,
    }
}

pub(super) fn maybe_dictation(line: &str) -> Option<&str> {
    let (begin, text) = line.split_once([',', ':', '.'])?;
    let text = text.trim();
    (matches!(host::normalized(begin).as_str(), "tight here" | "pipe here")
        && valid(text, MAX_TYPED_BYTES)
        && !text.contains(['\n', '\r', '\t']))
    .then_some(text)
}

#[test]
fn hearing_alternatives_are_bounded_by_the_current_sentence() {
    let last = "Go back one page.";
    assert_eq!(resolve("Go back one pay.".into(), last), last);
    assert_eq!(resolve("Go back one pay.".into(), ""), "Go back one pay.");
    assert_eq!(resolve("Go back and pay".into(), last), "Go back and pay");
    assert_eq!(
        maybe_dictation("Tight here, blue coat."),
        Some("blue coat.")
    );
    assert_eq!(maybe_dictation("Pipe here, X\nY"), None);
}

// Alternatives are single words from this hold. Accept a substitution only
// when it completes a whole reversible browser command. The focused app
// check still runs on the actual picture.
pub(super) fn interpret(
    words: String,
    partial: &str,
    hints: &[crate::speech::Alternative],
) -> (String, bool) {
    let words = resolve(words, partial);
    let line = host::normalized(&words);
    if let Some(body) = line.strip_prefix("type here ") {
        // A conflicting command prefix can turn a question into typing.
        // Confirm changed words and unfinished endings only one pass heard.
        let preview = host::normalized(partial);
        let disagreement = if let Some(earlier) = preview.strip_prefix("type here ") {
            let mut final_words = body.split_whitespace();
            earlier
                .split_whitespace()
                .any(|w| final_words.next() != Some(w))
                || (!words.trim_end().ends_with(['.', '?', '!']) && final_words.next().is_some())
        } else {
            !preview.is_empty() && !matches!(preview.as_str(), "type" | "type here")
        };
        let doubtful = disagreement
            || hints.iter().any(|a| {
                body.split_whitespace()
                    .any(|w| w.eq_ignore_ascii_case(&a.heard))
            });
        return (words, doubtful);
    }
    if parse(&line).is_some() {
        return (words, false);
    }
    let tokens: Vec<_> = line.split_whitespace().collect();
    for a in hints {
        let other = a.other.to_lowercase();
        if !matches!(other.as_str(), "scroll" | "page" | "tab" | "type" | "here") {
            continue;
        }
        for (i, word) in tokens.iter().enumerate() {
            if !word.eq_ignore_ascii_case(&a.heard) {
                continue;
            }
            let mut candidate = tokens.clone();
            candidate[i] = &other;
            let repaired = candidate.join(" ");
            if parse(&repaired).is_some() {
                return (repaired, false);
            }
            if i < 2 && repaired.starts_with("type here ") {
                if let Some((_, body)) = words
                    .split_once(char::is_whitespace)
                    .and_then(|(_, s)| s.trim_start().split_once(char::is_whitespace))
                {
                    return (format!("Type here, {body}"), true);
                }
            }
        }
    }
    (words, false)
}

#[test]
fn hints_never_replace_dictation_or_authorize_a_longer_command() {
    let hint = |a: &str, b: &str| crate::speech::Alternative {
        heard: a.into(),
        other: b.into(),
    };
    let fix = |s: &str| interpret(s.into(), "", &[hint("tap", "tab"), hint("cool", "scroll")]);
    assert_eq!(fix("Switch to the next tap.").0, "switch to the next tab");
    assert_eq!(fix("Cool down this page.").0, "scroll down this page");
    assert_eq!(
        fix("Open a new tap and send it.").0,
        "Open a new tap and send it."
    );
    let words = "Type here, Fix the tap.";
    assert_eq!(fix(words), (words.into(), true));
}

#[test]
fn conflicting_dictation_is_shown_without_rewriting_the_final_words() {
    for (preview, final_words, doubt) in [
        (
            "Type here, the garden.",
            "Type here, the garden is quite",
            true,
        ),
        (
            "Type here, we need it.",
            "Type here, we meet at noon.",
            true,
        ),
        (
            "Pipe here, the garden is.",
            "Type here, the garden is quite",
            true,
        ),
        (
            "Type here, the garden is.",
            "Type here, the garden is quite",
            true,
        ),
        ("What is here?", "Type here, where is the railway?", true),
        ("Type here, blue.", "Type here, blue coat.", false),
        ("Type here, tea.", "Type here, tea", false),
    ] {
        assert_eq!(
            interpret(final_words.into(), preview, &[]),
            (final_words.into(), doubt)
        );
    }
    assert!(parse("cool up a little").is_some());
    assert!(parse("cool down the oven").is_none());
    assert!(parse("crawdow 1 page").is_none());
    assert_eq!(
        resolve("Crawdow 1 page.".into(), "Crawl down one peg."),
        "Scroll down one page"
    );
}
