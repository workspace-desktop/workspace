//! The report. Every field is named here with the shape it may have, and nothing is copied
//! over: a value that does not fit its shape becomes null, and a field that is not in the list
//! cannot get in. The website holds copies of these lists, and tests/same.rs compares this file
//! with lib/report.js of the old check.

use std::collections::BTreeMap;

use regex::Regex;
use serde_json::{Map, Value};

use crate::checks::{ENCODERS, MAKER_NAMES, Outcome, State, UNITS, re, regex};
use crate::js;

pub const NOTE_MAX: usize = 500;
pub const REPORT_MAX_BYTES: usize = 16 * 1024;

/// The results of the checks by id.
pub type Results = BTreeMap<String, Outcome>;
/// The answers by question id.
pub type Answers = BTreeMap<String, String>;

/// A question only a person can answer. `no` says what does not work.
pub struct Question {
    pub id: &'static str,
    pub title: &'static str,
    pub ask: &'static str,
    pub no: &'static str,
    pub hint: &'static str,
    /// Gets the data of the checks.
    fits: fn(&Results) -> bool,
}

fn data<'a>(results: &'a Results, id: &str, field: &str) -> &'a Value {
    static NONE: Value = Value::Null;
    results.get(id).map_or(&NONE, |r| &r.data[field])
}

const fn question(
    id: &'static str,
    title: &'static str,
    ask: &'static str,
    no: &'static str,
    hint: &'static str,
    fits: fn(&Results) -> bool,
) -> Question {
    Question {
        id,
        title,
        ask,
        no,
        hint,
        fits,
    }
}

pub const QUESTIONS: [Question; 10] = [
    question(
        "sound",
        "Sound",
        "Do you hear the sound?",
        "You hear no sound",
        "Press Play. If it is quiet, turn the volume up first.",
        |r| data(r, "sound", "outputs").as_f64() != Some(0.0),
    ),
    question(
        "microphone",
        "Microphone",
        "Does the microphone work?",
        "The microphone does not work",
        "Press Record and say something. After four seconds you hear it back. The recording is not saved or sent.",
        |r| data(r, "sound", "inputs").as_f64() != Some(0.0),
    ),
    question(
        "flicker",
        "Picture",
        "Is the picture calm?",
        "The picture is not calm",
        "No flicker and no torn lines, also while you move a window around.",
        |_| true,
    ),
    question(
        "lock",
        "Lock and unlock",
        "Can you lock the screen and come back?",
        "Locking the screen does not work",
        "Lock it, then type your password.",
        |_| true,
    ),
    question(
        "sleep",
        "Sleep and wake up",
        "Does it wake up well after sleep?",
        "It does not wake up well",
        "Save your work first. The computer sleeps and wakes up by itself after about 40 seconds.\n\nIf it stays dark, press a key. If that does not help, hold the power button until it turns off, start the computer and open this check again. It sees what happened and puts it into the report.",
        |r| !matches!(data(r, "power", "sleep").as_str(), None | Some("no" | "na")),
    ),
    question(
        "second_screen",
        "A second screen",
        "Does a second screen work?",
        "A second screen does not work",
        "Plug one in, and take it out again.",
        |r| {
            data(r, "screens", "connectors")
                .as_f64()
                .is_some_and(|n| n > 1.0)
        },
    ),
    question(
        "gestures",
        "Touchpad gestures",
        "Do touchpad gestures work?",
        "Touchpad gestures do not work",
        "Swipe with three or four fingers.",
        |r| {
            data(r, "input", "touchpads")
                .as_f64()
                .is_some_and(|n| n > 0.0)
        },
    ),
    question(
        "video",
        "Video in the browser",
        "Do videos play well?",
        "Videos do not play well",
        "In the browser, without stutter, also in full screen.",
        |_| true,
    ),
    question(
        "game",
        "A game",
        "Does a game run well?",
        "A game does not run well",
        "It starts, and it is as fast as you expect.",
        |r| data(r, "graphics", "renderer") != "software",
    ),
    question(
        "x11",
        "An older app",
        "Does an older app open and look right?",
        "An older app does not open or looks wrong",
        "Steam or GIMP 2, for example. They still use X11.",
        |r| data(r, "x11", "installed") == true,
    ),
];

/// How a sleep test can end. "held off": an app keeps the computer awake. "no wake": it was
/// started again. "closed": only this window was.
pub const SLEEP_RESULTS: [&str; 5] = ["woke", "held off", "no sleep", "no wake", "closed"];
pub const ANSWERS: [&str; 3] = ["works", "problem", "not tried"];

pub fn questions_for(results: &Results) -> Vec<&'static Question> {
    QUESTIONS.iter().filter(|q| (q.fits)(results)).collect()
}

enum Shape {
    /// A text of at most 120 characters that fits the pattern.
    Text(fn() -> &'static Regex),
    OneOf(&'static [&'static str]),
    /// From 0 up to the first, with so many digits after the point.
    Number(f64, usize),
    Bool,
    Object(&'static [(&'static str, Shape)]),
    /// At most so many entries.
    List(&'static Shape, usize),
    Custom(fn(&Value) -> Option<String>),
}

fn fit(shape: &Shape, v: &Value) -> Value {
    let string = |s: Option<&str>| s.map_or(Value::Null, Value::from);
    match shape {
        Shape::Text(pattern) => string(
            v.as_str()
                .filter(|s| s.encode_utf16().count() <= 120 && pattern().is_match(s)),
        ),
        Shape::OneOf(list) => string(v.as_str().filter(|s| list.contains(s))),
        Shape::Number(max, digits) => v
            .as_f64()
            .filter(|n| *n >= 0.0 && n <= max)
            .and_then(|n| js::fixed(n, *digits).parse().ok())
            .map_or(Value::Null, js::number),
        Shape::Bool => v.as_bool().map_or(Value::Null, Value::from),
        Shape::Object(fields) => Value::Object(object(fields, v)),
        Shape::List(shape, max) => Value::Array(v.as_array().map_or_else(Vec::new, |a| {
            a.iter().take(*max).map(|e| fit(shape, e)).collect()
        })),
        Shape::Custom(f) => f(v).map_or(Value::Null, Value::String),
    }
}

fn object(fields: &[(&str, Shape)], v: &Value) -> Map<String, Value> {
    fields
        .iter()
        .map(|(name, shape)| (name.to_string(), fit(shape, &v[*name])))
        .collect()
}

macro_rules! pattern {
    ($p:expr) => {
        Shape::Text(|| regex!($p))
    };
}

const PCI: Shape = pattern!(r"^[0-9a-fA-F]{4}$");
const DRIVER: Shape = pattern!(r"^[a-zA-Z][a-zA-Z0-9_-]{1,31}$");
const VERSION: Shape = pattern!(r"^[0-9]+(\.[0-9]+){1,2}$");
const DAY: Shape = pattern!(r"^20[0-9][0-9]-[01][0-9]-[0-3][0-9]$");
const FEW: Shape = Shape::Number(99.0, 0);
const SLEEP: Shape = Shape::OneOf(&[
    "yes",
    "no",
    "na",
    "challenge",
    "inhibited",
    "inhibitor-blocked",
    "challenge-inhibitor-blocked",
]);

// A virtual machine can give its processor any name, and a home install takes its version from
// the nearest tag in git. So only a maker, its series and one model number are read out of the
// name. What comes after the number (cores, graphics, clock speed) is left out.
const SERIES: &str = r"Core2 Core M Ultra Xeon Pentium Celeron Atom Gold Silver Bronze Platinum Max Duo Quad Extreme Processor i3 i5 i7 i9 3 5 7 9 X7 X9
    Ryzen RYZEN Threadripper EPYC EPYC-Milan EPYC-Rome EPYC-Genoa Athlon Phenom Opteron Embedded Custom APU AI MAX\+ MAX PRO HX II X2 X3 X4 X6 Z1 Z2";
const MODEL: &str = r"(?:(?:i[3579]|m[357]?|M|x[357]|w[3579]|[EWD][0-9]?|FX|A[0-9]{1,2}|E[12]|Z[12])-)?(?:S[LPU]|QX|[A-Z])?[0-9]{1,5}(?:[A-Z]{1,3}[0-9]{0,2}[A-Z]?)?";

fn processor(v: &Value) -> Option<String> {
    static CPU: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        let series = SERIES.split_whitespace().collect::<Vec<_>>().join("|");
        re(&format!(
            r"^((?:[0-9]{{1,2}}(?:st|nd|rd|th) Gen )?(?:Intel|AMD)(?: (?:{series}))*(?: {MODEL}(?: v[0-9])?)?)(?: |$)"
        ))
    });
    let name = first_units(v.as_str()?, 120);
    let name = regex!(r"(?i-u)\((R|TM)\)").replace_all(&name, "");
    // " CPU" before a space goes, but not in "CPU version".
    let mut plain = String::new();
    let mut rest: &str = &name;
    while let Some(at) = rest.find(" CPU ") {
        let (before, after) = rest.split_at(at);
        plain.push_str(before);
        rest = &after[4..];
        plain.push_str(if rest.starts_with(" version") {
            " CPU"
        } else {
            " "
        });
    }
    plain.push_str(rest);
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    let virtual_cpu =
        regex!(r"^(QEMU Virtual CPU|Common( 32-bit)? KVM processor|VirtualApple)(?: |$)");
    Some(
        CPU.captures(&plain)
            .or_else(|| virtual_cpu.captures(&plain))?[1]
            .to_string(),
    )
}

// The graphics card in the same way.
fn card(v: &Value) -> Option<String> {
    static CARD: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        let words = "Radeon GeForce Quadro Tesla TITAN Arc Iris Xe Plus Pro PRO Max HD UHD FirePro Custom Vega Graphics GPU RTX GTX GTS GT RX WX XT XTX XTXH GRE Ti SUPER Xp X Laptop Mobile Series Ultra";
        let words = words.split_whitespace().collect::<Vec<_>>().join("|");
        re(&format!(
            r"^((?:AMD|ATI|NVIDIA|Intel|Apple)(?: (?:{words}|(?:MX|[ABKMPRTVW])?[0-9]{{1,5}}[A-Z]{{0,3}}))*)(?: |$)"
        ))
    });
    Some(CARD.captures(&first_units(v.as_str()?, 120))?[1].to_string())
}

/// The first so many UTF-16 units, which is how JavaScript counts.
fn first_units(text: &str, max: usize) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= max
        })
        .collect()
}

// Somebody who builds a system of their own can give it their own name.
const DISTRIBUTIONS: &str = "almalinux alpine arch archarm artix aurora bazzite bluefin cachyos centos chimera debian deepin elementary endeavouros
    fedora garuda gentoo kali kubuntu linuxmint manjaro mageia neon nixos nobara opensuse-leap opensuse-slowroll opensuse-tumbleweed
    pika pop raspbian rhel rocky slackware solus steamos ubuntu ultramarine void zorin";

fn distribution(v: &Value) -> Option<String> {
    let v = v.as_str()?;
    Some(if DISTRIBUTIONS.split_whitespace().any(|d| d == v) {
        v.into()
    } else {
        "other".into()
    })
}

// A kernel somebody built can carry any name after the numbers.
fn kernel(v: &Value) -> Option<String> {
    let found =
        regex!(r"^[0-9]{1,3}\.[0-9]{1,3}(\.[0-9]{1,4})?(-rc[0-9]{1,2})?").find(v.as_str()?)?;
    Some(found.as_str().into())
}

// A release, a nightly or preview build, or a commit, maybe after a release.
const OUR_VERSION: Shape = pattern!(
    r"^(?:(v?[0-9]{1,3}(\.[0-9]{1,3}|-?(alpha|beta)(\.[0-9]{1,3})?)?(\.r[0-9]+\.g[0-9a-f]{7,10})?|(nightly|preview)(-[0-9]{8}-[0-9a-f]{6,10})?)(-[0-9]+-g[0-9a-f]{7,10})?(-dirty)?|[0-9a-f]{7,10}(-dirty)?)$"
);

const SYSTEM: &[(&str, Shape)] = &[
    ("install", Shape::OneOf(&["package", "home", "source"])),
    ("distribution", Shape::Custom(distribution)),
    (
        "distribution_version",
        pattern!(r"^([0-9]+(\.[0-9]+){0,2}|rolling)$"),
    ),
    ("kernel", Shape::Custom(kernel)),
    ("packages", DAY),
    (
        "versions",
        Shape::Object(&[
            ("gtk", VERSION),
            ("gjs", VERSION),
            ("pipewire", VERSION),
            ("systemd", pattern!(r"^[0-9]{3}$")),
        ]),
    ),
    ("processor", Shape::Custom(processor)),
    ("cores", Shape::Number(1024.0, 0)),
    ("threads", Shape::Number(1024.0, 0)),
    ("memory_gb", Shape::Number(65536.0, 0)),
];

// The names a maker gave the computer, the board and the BIOS. Not what looks like a serial
// number or an address.
fn named(v: &Value) -> Option<String> {
    let v = v.as_str()?;
    let shape = regex!(r"^[A-Za-z0-9][0-9A-Za-z_ +.,()/&-]{0,59}$");
    let private = regex!(
        r"(?i)[0-9]{7}|[0-9a-f]{12}|([0-9a-f]{2}[-. ]){5}[0-9a-f]{2}|(?-u:\b)s[/.] ?n|(?-u:\b)sn(?:[^a-z]|$)|sn[-_. ]?[0-9]{3}|(?-u:\b)ser[-_. ]{0,2}n[or]|serial|(?-u:\b)(10|100|127|169|172|192)(\.[0-9]{1,3}){3}(?-u:\b)"
    );
    (shape.is_match(v) && !private.is_match(v)).then(|| v.to_string())
}

const NAMED: Shape = Shape::Custom(named);
const WRITTEN: [&str; 3] = ["model", "board", "bios"];
const MAKER: Shape = Shape::OneOf(&MAKER_NAMES);
const COUNT: Shape = Shape::Number(1e6, 0);
const MILLIS: Shape = Shape::Number(10000.0, 0);
const UNIT_STATE: Shape = Shape::OneOf(&[
    "active",
    "inactive",
    "activating",
    "deactivating",
    "reloading",
    "failed",
]);

const CHECK_DATA: &[(&str, &[(&str, Shape)])] = &[
    (
        "graphics",
        &[
            (
                "cards",
                Shape::List(
                    &Shape::Object(&[("vendor", PCI), ("device", PCI), ("driver", DRIVER)]),
                    4,
                ),
            ),
            ("name", Shape::Custom(card)),
            ("mesa", VERSION),
            ("nvidia", VERSION),
            (
                "renderer",
                Shape::OneOf(&["hardware", "software", "unknown"]),
            ),
        ],
    ),
    (
        "drawing",
        &[
            ("moving", Shape::Bool),
            ("frames", COUNT),
            ("fps", MILLIS),
            ("average_ms", Shape::Number(10000.0, 1)),
            ("slowest_ms", Shape::Number(10000.0, 1)),
            ("hz", Shape::Number(2000.0, 1)),
        ],
    ),
    (
        "screens",
        &[
            ("connectors", FEW),
            (
                "screens",
                Shape::List(
                    &Shape::Object(&[
                        ("width", Shape::Number(65536.0, 0)),
                        ("height", Shape::Number(65536.0, 0)),
                        ("hz", Shape::Number(2000.0, 1)),
                        ("scale", Shape::Number(10.0, 2)),
                        ("rotation", pattern!(r"^[a-z0-9-]{1,16}$")),
                    ]),
                    8,
                ),
            ),
        ],
    ),
    (
        "firmware",
        &[
            ("maker", MAKER),
            ("model", NAMED),
            ("board_maker", MAKER),
            ("board", NAMED),
            ("bios", NAMED),
            ("bios_date", DAY),
            ("uefi", Shape::Bool),
            ("secure_boot", Shape::Bool),
            ("tpm", FEW),
            ("virtualization", Shape::Bool),
            ("iommu", Shape::Bool),
            (
                "threads",
                Shape::OneOf(&["on", "off", "forceoff", "notsupported", "notimplemented"]),
            ),
            ("sleep", Shape::OneOf(&["deep", "s2idle", "shallow"])),
            ("largest_bar_mb", Shape::Number(1e7, 0)),
        ],
    ),
    (
        "recording",
        &[
            ("encoder", Shape::OneOf(&ENCODERS)),
            ("installed", Shape::Bool),
        ],
    ),
    (
        "sound",
        &[("answers", Shape::Bool), ("outputs", FEW), ("inputs", FEW)],
    ),
    (
        "network",
        &[
            (
                "adapters",
                Shape::List(
                    &Shape::Object(&[
                        ("kind", Shape::OneOf(&["wifi", "cable"])),
                        ("driver", DRIVER),
                        ("up", Shape::Bool),
                    ]),
                    8,
                ),
            ),
            ("undriven", FEW),
            ("router", Shape::Bool),
            ("router_ms", MILLIS),
            ("answered", FEW),
            ("fastest_ms", MILLIS),
            ("ipv6", Shape::Bool),
            ("names", Shape::Bool),
        ],
    ),
    ("bluetooth", &[("adapters", FEW), ("driver", DRIVER)]),
    (
        "power",
        &[
            ("battery", Shape::Bool),
            ("brightness", Shape::Bool),
            ("lid", Shape::Bool),
            ("sleep", SLEEP),
            ("hibernate", SLEEP),
            (
                "profiles",
                Shape::List(
                    &Shape::OneOf(&["power-saver", "balanced", "performance"]),
                    3,
                ),
            ),
        ],
    ),
    (
        "input",
        &[
            ("keyboards", FEW),
            ("mice", FEW),
            ("touchpads", FEW),
            ("touchscreens", FEW),
            ("pens", FEW),
            ("controllers", FEW),
        ],
    ),
    ("x11", &[("installed", Shape::Bool), ("unit", UNIT_STATE)]),
    (
        "portals",
        &[
            ("answers", Shape::Bool),
            (
                "missing",
                Shape::List(
                    &Shape::OneOf(&["ScreenCast", "Screenshot", "FileChooser", "Settings"]),
                    4,
                ),
            ),
            ("screen_sources", FEW),
        ],
    ),
    (
        "shell",
        &[
            ("agents", Shape::Bool),
            ("agents_on", Shape::Bool),
            ("cpu_percent", Shape::Number(1e5, 1)),
            ("memory_mb", COUNT),
            ("swapped_mb", COUNT),
            ("unread", FEW),
            (
                "parts",
                Shape::List(
                    &Shape::Object(&[
                        ("name", Shape::OneOf(&UNITS)),
                        ("state", UNIT_STATE),
                        ("restarts", COUNT),
                        ("hours", Shape::Number(1e6, 1)),
                        ("cpu_percent", Shape::Number(1e5, 1)),
                        ("peak_mb", Shape::Number(1e7, 0)),
                    ]),
                    UNITS.len(),
                ),
            ),
        ],
    ),
    (
        "starts",
        &[
            ("sessions", FEW),
            ("failed", FEW),
            ("stopped", FEW),
            ("killed", FEW),
            ("crashes", FEW),
            (
                "result",
                Shape::OneOf(&[
                    "exit-code",
                    "signal",
                    "core-dump",
                    "watchdog",
                    "timeout",
                    "oom-kill",
                    "resources",
                    "protocol",
                ]),
            ),
            ("status", Shape::Number(255.0, 0)),
        ],
    ),
];

// What the buttons on the question pages found out.
const TESTS: &[(&str, &[(&str, Shape)])] = &[
    (
        "microphone",
        &[
            ("result", Shape::OneOf(&["heard", "silent", "failed"])),
            ("loudest_percent", Shape::Number(100.0, 0)),
        ],
    ),
    (
        "sleep",
        &[
            ("result", Shape::OneOf(&SLEEP_RESULTS)),
            ("by_itself", Shape::Bool),
            ("seconds", COUNT),
            (
                "lost",
                Shape::List(&Shape::OneOf(&["network", "sound", "screens"]), 3),
            ),
        ],
    ),
];

/// Who the computer belongs to, as far as the system knows. It is only there to keep it out.
fn personal(name: &str, owner: &Value) -> bool {
    let words = |text: &str| {
        regex!(r"[^\p{L}\p{N}]+")
            .split(&text.to_lowercase())
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let spaced = format!(" {} ", words(name).join(" "));
    let has = |part: &str| spaced.contains(&format!(" {} ", words(part).join(" ")));
    let host = owner["host"].as_str().unwrap_or_default();
    let own = words(host);
    let of_people = owner["people"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .flat_map(words)
        .any(|w| w.encode_utf16().count() > 2 && has(&w));
    of_people
        || if own.len() > 1 {
            has(host)
        } else {
            own.len() == 1 && words(name).concat() == own[0]
        }
}

/// What a person typed: one paragraph per line, no control characters.
pub fn clean_note(note: &str) -> String {
    let control = regex!(r"^\p{C}$");
    let mut buffer = [0; 4];
    let kept: String = note
        .chars()
        .filter(|c| *c == '\n' || !control.is_match(c.encode_utf8(&mut buffer)))
        .take(NOTE_MAX)
        .collect();
    kept.trim().to_string()
}

/// The object that Send, Copy, Save and `--json` give. `facts` is what `checks::system` gives,
/// `tests` what the microphone and the sleep test found.
pub fn build(
    facts: &Value,
    results: &Results,
    answers: &Answers,
    tests: &Value,
    note: &str,
) -> Value {
    let mut checks = Map::new();
    for (id, fields) in CHECK_DATA {
        let result = results.get(*id);
        let mut entry = Map::new();
        entry.insert(
            "state".into(),
            result.map_or(Value::Null, |r| Value::from(r.state.id())),
        );
        entry.append(&mut object(
            fields,
            result.map_or(&Value::Null, |r| &r.data),
        ));
        checks.insert((*id).into(), Value::Object(entry));
    }
    let answered: Map<String, Value> = QUESTIONS
        .iter()
        .filter_map(|q| {
            let answer = answers
                .get(q.id)
                .filter(|a| ANSWERS.contains(&a.as_str()))?;
            Some((q.id.to_string(), Value::from(answer.clone())))
        })
        .collect();
    let tested: Map<String, Value> = TESTS
        .iter()
        .filter(|(id, _)| js::truthy(&tests[*id]))
        .map(|(id, fields)| (id.to_string(), Value::Object(object(fields, &tests[*id]))))
        .collect();

    if let Some(firmware) = checks.get_mut("firmware").and_then(Value::as_object_mut) {
        for name in WRITTEN {
            if firmware
                .get(name)
                .and_then(Value::as_str)
                .is_some_and(|v| personal(v, &facts["owner"]))
            {
                firmware.insert(name.into(), Value::Null);
            }
        }
    }
    let mut report = Map::new();
    report.insert("schema".into(), 1.into());
    report.insert("workspace".into(), fit(&OUR_VERSION, &facts["workspace"]));
    report.insert("system".into(), Value::Object(object(SYSTEM, facts)));
    report.insert("checks".into(), Value::Object(checks));
    report.insert("answers".into(), Value::Object(answered));
    report.insert("tests".into(), Value::Object(tested));
    report.insert("note".into(), clean_note(note).into());
    Value::Object(report)
}

/// The text that is sent, copied and saved.
pub fn text(report: &Value) -> String {
    let mut text = serde_json::to_string_pretty(report).unwrap_or_default();
    text.push('\n');
    text
}

/// The states there are, for the tests of the lists.
pub fn state_ids() -> [&'static str; 4] {
    State::ALL.map(State::id)
}
