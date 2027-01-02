//! What the hardware check looks at. Every fact comes through [`Io`], so the tests run the
//! checks with made-up computers.
//!
//! A check gives a state, a line for the person and its data. A problem also says in parts what
//! does not work, why, and what the person can do about it. "Not there" is for hardware this
//! computer does not have and for parts that are optional. Something that is missing and stops a
//! feature is a problem. Only `data` can reach the report, and `report.rs` picks what does.
//! `data.local` never does: it holds names and addresses for the page with the details.

mod devices;
mod graphics;
mod network;
mod system;
mod workspace;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use devices::{Blocker, blockers, holding};
pub use graphics::{ENCODERS, vendor};
pub use network::SERVERS;
pub use system::{MAKER_NAMES, system};
pub use workspace::{UNITS, part};

use crate::io::Io;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Works,
    Problem,
    Missing,
    #[default]
    Untested,
}

impl State {
    pub const ALL: [State; 4] = [
        State::Works,
        State::Problem,
        State::Missing,
        State::Untested,
    ];

    /// The word in the report.
    pub fn id(self) -> &'static str {
        match self {
            State::Works => "works",
            State::Problem => "problem",
            State::Missing => "missing",
            State::Untested => "untested",
        }
    }

    pub fn words(self) -> &'static str {
        match self {
            State::Works => "Works",
            State::Problem => "Problem",
            State::Missing => "Not there",
            State::Untested => "Not tested",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Outcome {
    pub state: State,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headline: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    pub detail: String,
    #[serde(default)]
    pub data: Value,
}

pub fn works(detail: impl Into<String>, data: Value) -> Outcome {
    Outcome {
        state: State::Works,
        detail: detail.into(),
        data,
        ..Outcome::default()
    }
}

/// `figures` are only in the detail line.
pub fn problem(
    headline: impl Into<String>,
    more: impl Into<String>,
    next: &str,
    data: Value,
    figures: &str,
) -> Outcome {
    let (headline, more) = (headline.into(), more.into());
    let detail = join(". ", [headline.as_str(), more.as_str(), figures]);
    Outcome {
        state: State::Problem,
        headline: Some(headline),
        more: Some(more),
        next: Some(next.into()),
        detail,
        data,
    }
}

pub fn missing(headline: &str, data: Value) -> Outcome {
    Outcome {
        state: State::Missing,
        headline: Some(headline.into()),
        more: Some(String::new()),
        next: None,
        detail: headline.into(),
        data,
    }
}

pub fn untested(detail: impl Into<String>) -> Outcome {
    untested_with(detail, json!({}))
}

pub fn untested_with(detail: impl Into<String>, data: Value) -> Outcome {
    Outcome {
        state: State::Untested,
        detail: detail.into(),
        data,
        ..Outcome::default()
    }
}

/// What helps with more than one problem.
const LOG_IN: &str = "When you are done here, log out and in again";
const REPORT: &str = "Send the report. It helps us find out why";

/// The parts that are not empty, with `with` between them.
pub fn join<'a>(with: &str, parts: impl IntoIterator<Item = &'a str>) -> String {
    parts
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(with)
}

pub fn count_of(n: impl Into<i64>, one: &str, many: &str) -> String {
    let n = n.into();
    format!("{n} {}", if n == 1 { one } else { many })
}

pub fn count(n: impl Into<i64>, one: &str) -> String {
    count_of(n, one, &format!("{one}s"))
}

/// Text that a program or a device gives about itself, as one short line.
pub fn clean(text: &str) -> String {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || regex_lite_other(c))
        .filter(|w| !w.is_empty())
        .collect();
    words.join(" ").chars().take(80).collect()
}

fn regex_lite_other(c: char) -> bool {
    static OTHER: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| re(r"^\p{C}$"));
    let mut buffer = [0; 4];
    OTHER.is_match(c.encode_utf8(&mut buffer))
}

/// A pattern of this program. All of them are tried by the tests.
pub(crate) fn re(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).unwrap_or_else(|e| panic!("{e}"))
}

/// A pattern that is built once.
macro_rules! regex {
    ($pattern:expr) => {{
        static RE: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| crate::checks::re($pattern));
        &*RE
    }};
}
pub(crate) use regex;

/// A maker and a name that may already start with it.
pub fn full_name(maker: Option<&str>, name: Option<&str>) -> Option<String> {
    match maker {
        Some(maker)
            if !name.is_some_and(|n| n.to_lowercase().starts_with(&maker.to_lowercase())) =>
        {
            Some(join(" ", [maker, name.unwrap_or_default()]))
        }
        _ => name.map(str::to_string),
    }
}

fn base(path: Option<String>) -> Option<String> {
    path?
        .rsplit('/')
        .next()
        .filter(|b| !b.is_empty())
        .map(str::to_string)
}

/// A file of the kernel without its line break.
fn line(io: &dyn Io, path: &str) -> Option<String> {
    io.read(path).map(|t| t.trim().to_string())
}

pub type Run = fn(&dyn Io) -> Outcome;

#[derive(Clone, Copy)]
pub struct Check {
    pub id: &'static str,
    pub title: &'static str,
    pub run: Run,
    /// The limit in milliseconds.
    pub ms: u64,
}

const fn check(id: &'static str, title: &'static str, run: Run, ms: u64) -> Check {
    Check { id, title, run, ms }
}

/// In the order they run. Drawing goes first, before the others keep the computer busy.
pub const CHECKS: [Check; 14] = [
    check("drawing", "Drawing speed", graphics::drawing, 13_000),
    check("graphics", "Graphics", graphics::graphics, 5000),
    check("screens", "Screens", graphics::screens, 5000),
    check("firmware", "Computer and BIOS", system::firmware, 5000),
    check("recording", "Screen recording", graphics::recording, 10_000),
    check("sound", "Sound", devices::sound, 5000),
    check("network", "Network", network::network, 5000),
    check("bluetooth", "Bluetooth", devices::bluetooth, 5000),
    check("power", "Battery and sleep", devices::power, 7000),
    check("input", "Keyboard and mouse", devices::input, 5000),
    check("x11", "X11 apps", workspace::x11, 5000),
    check("portals", "Access for apps", workspace::portals, 5000),
    check("shell", "Parts of Workspace", workspace::shell, 5000),
    check("starts", "Starts and crashes", workspace::starts, 5000),
];

pub fn by_id(id: &str) -> Option<&'static Check> {
    CHECKS.iter().find(|c| c.id == id)
}
