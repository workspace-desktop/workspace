//! The words of the window: a few for the tile of each check, and all that it found as rows of
//! a name and a value. Names of devices and addresses come from `data.local`, which the report
//! never takes.

use serde_json::Value;

use crate::checks::{
    self, Blocker, Outcome, SERVERS, State, count, count_of, full_name, holding, join,
};
use crate::js;

/// The order of the tiles, which is not the order the checks run in.
pub const TILES: [&str; 14] = [
    "graphics",
    "drawing",
    "sound",
    "screens",
    "recording",
    "network",
    "firmware",
    "bluetooth",
    "power",
    "input",
    "x11",
    "portals",
    "shell",
    "starts",
];

fn str_of(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn num(v: &Value) -> Option<f64> {
    v.as_f64()
}

/// A number that is not zero.
fn some_num(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| *n != 0.0)
}

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

/// With a full stop at the end.
pub fn stop(text: &str) -> String {
    match text {
        "" => String::new(),
        t => format!("{}.", t.strip_suffix('.').unwrap_or(t)),
    }
}

/// "a, b and c"
pub fn listed<S: AsRef<str>>(names: &[S]) -> String {
    let names: Vec<&str> = names.iter().map(AsRef::as_ref).collect();
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    }
}

/// Whether a screen stands on its side.
pub fn turned(screen: &Value) -> bool {
    let digits: String = js::text(&screen["rotation"])
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    digits == "90" || digits == "270"
}

/// One screen in words.
pub fn screen_text(s: &Value) -> String {
    let size = format!("{} × {}", js::text(&s["width"]), js::text(&s["height"]));
    let hz = format!("{} Hz", num(&s["hz"]).unwrap_or(0.0).round());
    let scale = num(&s["scale"])
        .filter(|v| *v != 1.0)
        .map(|v| format!("{} %", (v * 100.0).round()))
        .unwrap_or_default();
    join(
        ", ",
        [
            size.as_str(),
            &hz,
            &scale,
            if turned(s) { "upright" } else { "" },
        ],
    )
}

fn blockers(v: &Value) -> Vec<Blocker> {
    serde_json::from_value(v.clone()).unwrap_or_default()
}

/// The large words of a tile of a check that is fine, and the line below them.
fn fine(id: &str, d: &Value, detail: &str) -> (String, String) {
    match id {
        "graphics" => {
            let name = str_of(&d["name"]).map_or_else(
                || detail.split(',').next().unwrap_or_default().to_string(),
                str::to_string,
            );
            let version = match str_of(&d["nvidia"]) {
                Some(v) => format!("version {v}"),
                None => str_of(&d["mesa"])
                    .map(|m| format!("Mesa {m}"))
                    .unwrap_or_default(),
            };
            (
                name,
                join(
                    ", ",
                    [
                        str_of(&d["cards"][0]["driver"]).unwrap_or_default(),
                        &version,
                    ],
                ),
            )
        }
        "drawing" => {
            let every = some_num(&d["hz"]).map(|hz| {
                format!(
                    " Your screen shows a new one every {} ms.",
                    js::fixed(1000.0 / hz, 1)
                )
            });
            let small = every.map_or_else(
                || "to draw a picture".into(),
                |e| format!("to draw a picture.{e}"),
            );
            (
                format!("{} ms", js::fixed(num(&d["average_ms"]).unwrap_or(0.0), 1)),
                small,
            )
        }
        "sound" => {
            let inputs = some_num(&d["inputs"])
                .map_or_else(|| "No microphone".into(), |n| count(n as i64, "input"));
            (
                count(num(&d["outputs"]).unwrap_or(0.0) as i64, "output"),
                inputs,
            )
        }
        "screens" => {
            let screens = list(&d["screens"]);
            (
                count(screens.len() as i64, "screen"),
                screens
                    .iter()
                    .map(screen_text)
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        }
        "recording" => {
            let who = if d["encoder"] == checks::ENCODERS[0] {
                "graphics card"
            } else {
                "processor"
            };
            ("Ready".into(), format!("The {who} makes the video"))
        }
        "network" => {
            let mut kinds: Vec<&str> = Vec::new();
            for a in list(&d["adapters"]).iter().filter(|a| a["up"] == true) {
                let kind = if a["kind"] == "wifi" {
                    "Wi-Fi"
                } else {
                    "cable"
                };
                if !kinds.contains(&kind) {
                    kinds.push(kind);
                }
            }
            let answers = match num(&d["fastest_ms"]) {
                Some(ms) => format!("the internet answers in {} ms", ms.round()),
                None => "over IPv6".into(),
            };
            (
                "Online".into(),
                js::upper(&join(", ", [kinds.join(" and ").as_str(), &answers])),
            )
        }
        "firmware" => {
            let name = match str_of(&d["model"]) {
                Some(model) => full_name(str_of(&d["maker"]), Some(model)),
                None => full_name(str_of(&d["board_maker"]), str_of(&d["board"])),
            };
            let bios = match str_of(&d["bios_date"]).and_then(js::month) {
                Some(month) => format!("BIOS from {month}"),
                None => str_of(&d["bios"])
                    .map(|b| format!("BIOS {b}"))
                    .unwrap_or_default(),
            };
            let secure = d["secure_boot"]
                .as_bool()
                .map(|on| format!("Secure Boot {}", if on { "on" } else { "off" }))
                .unwrap_or_default();
            (
                name.unwrap_or_else(|| "Name not known".into()),
                join(", ", [bios.as_str(), &secure]),
            )
        }
        "bluetooth" => (
            count(num(&d["adapters"]).unwrap_or(0.0) as i64, "adapter"),
            str_of(&d["driver"]).unwrap_or_default().into(),
        ),
        "power" => {
            let held = blockers(&d["local"]["blockers"]);
            let small = if held.is_empty() {
                let profiles = list(&d["profiles"]).len();
                let profiles = if profiles > 0 {
                    count(profiles as i64, "power profile")
                } else {
                    String::new()
                };
                let parts = [
                    if d["battery"] == true {
                        "battery"
                    } else {
                        "no battery"
                    },
                    if d["lid"] == true { "lid" } else { "" },
                    if d["brightness"] == true {
                        "brightness"
                    } else {
                        ""
                    },
                    &profiles,
                ];
                js::upper(&join(", ", parts))
            } else {
                format!("{} it off right now", holding(&held, "holds", "hold"))
            };
            ("Can sleep".into(), small)
        }
        "input" => {
            let parts: Vec<&str> = detail.split(", ").collect();
            let split = parts.len().min(2);
            (
                parts[..split].join(", "),
                js::upper(&parts[split..].join(", ")),
            )
        }
        "x11" => ("Ready".into(), "Steam and other older apps can open".into()),
        "portals" => (
            "Ready".into(),
            "Files, screenshots and screen sharing".into(),
        ),
        "shell" => {
            let large = some_num(&d["memory_mb"]).map_or_else(
                || "All running".into(),
                |mb| format!("{} MB", js::number(mb)),
            );
            let active = list(&d["parts"])
                .iter()
                .filter(|p| p["state"] == "active")
                .count();
            let cpu = num(&d["cpu_percent"])
                .map(|c| format!("{} % of one processor core since login", js::fixed(c, 1)))
                .unwrap_or_default();
            (
                large,
                join(", ", [count(active as i64, "part").as_str(), &cpu]),
            )
        }
        "starts" => {
            let n = num(&d["sessions"]).unwrap_or(0.0) as i64;
            (
                "No crash".into(),
                if n == 1 {
                    "In the last login".into()
                } else {
                    format!("In the last {n} logins")
                },
            )
        }
        _ => (String::new(), String::new()),
    }
}

/// The two texts of a tile.
pub fn words_of(id: &str, result: &Outcome) -> (String, String) {
    if result.state == State::Works {
        return fine(id, &result.data, &result.detail);
    }
    match result.headline.as_deref().filter(|h| !h.is_empty()) {
        Some(headline) => (
            headline.into(),
            stop(result.more.as_deref().unwrap_or_default()),
        ),
        None => ("Not tested".into(), stop(&result.detail)),
    }
}

/// How a sleep test ended. `by` are the apps that held it off.
pub fn sleep_words(test: &Value) -> String {
    match test["result"].as_str().unwrap_or_default() {
        "held off" => {
            let by = blockers(&test["by"]);
            let who = if by.is_empty() {
                "An app keeps".into()
            } else {
                holding(&by, "keeps", "keep")
            };
            let why = by
                .first()
                .filter(|b| !b.why.is_empty() && by.len() == 1)
                .map(|b| format!(": \"{}\"", b.why))
                .unwrap_or_default();
            let close = if by.len() > 1 {
                "Close them or let them finish"
            } else {
                "Close it or let it finish"
            };
            format!("{who} this computer awake{why}. {close}, then try again.")
        }
        "no wake" => {
            "The last sleep test did not end. The computer had to be started again.".into()
        }
        "closed" => {
            "The last sleep test did not end, because this window closed before it was over.".into()
        }
        "no sleep" => "The computer did not fall asleep, and no app holds it off.".into(),
        _ => {
            let parts = |ids: &[Value], screens: &str| {
                let named: Vec<String> = ["screens", "sound", "network"]
                    .iter()
                    .filter(|id| ids.iter().any(|v| v == **id))
                    .map(|id| {
                        if *id == "screens" {
                            screens.to_string()
                        } else {
                            format!("the {id}")
                        }
                    })
                    .collect();
                listed(&named)
            };
            let (lost, back) = (list(&test["lost"]), list(&test["back"]));
            // On another desktop it does not know about the screens.
            let rest = if !lost.is_empty() {
                format!("Not back yet: {}.", parts(lost, "a screen"))
            } else if !back.is_empty() {
                format!(
                    "{} {} back.",
                    js::upper(&parts(back, "the picture")),
                    if back.len() == 1 { "is" } else { "are" }
                )
            } else {
                String::new()
            };
            let seconds = count(num(&test["seconds"]).unwrap_or(0.0) as i64, "second");
            let woken = if test["by_itself"] == true {
                ""
            } else {
                ", until somebody woke it"
            };
            format!("It slept for {seconds}{woken}. {rest}")
                .trim()
                .to_string()
        }
    }
}

const PORTAL_PARTS: [(&str, &str); 4] = [
    ("ScreenCast", "Share the screen"),
    ("Screenshot", "Take screenshots"),
    ("FileChooser", "Open and save files"),
    ("Settings", "Follow the dark or light style"),
];
const DEVICES: [(&str, &str); 6] = [
    ("keyboards", "Keyboard"),
    ("mice", "Mouse"),
    ("touchpads", "Touchpad"),
    ("touchscreens", "Touchscreen"),
    ("pens", "Pen"),
    ("controllers", "Controller"),
];
const WAITS: [&str; 3] = ["x11-hold", "recover", "trash-cleanup"];

fn size(mb: f64) -> String {
    if mb >= 1024.0 {
        let gb: f64 = js::fixed(mb / 1024.0, 1).parse().unwrap_or(0.0);
        format!("{} GB", js::number(gb))
    } else {
        format!("{} MB", js::number(mb))
    }
}

/// A zero shows as it is, which is what `value && words` did in the old check.
fn or_zero(v: &Value, words: impl Fn(f64) -> String) -> Option<String> {
    num(v).map(|n| if n == 0.0 { "0".into() } else { words(n) })
}

fn millis(time: &Value) -> Option<String> {
    let t = num(time)?;
    Some(if t < 10.0 {
        format!("{} ms", js::fixed(t, 1))
    } else {
        format!("{} ms", t.round())
    })
}

fn flag(v: &Value, yes: &str, no: &str) -> Option<String> {
    v.as_bool().map(|on| if on { yes } else { no }.to_string())
}

type Rows = Vec<(String, String)>;

fn push(rows: &mut Rows, name: impl Into<String>, value: Option<String>) {
    if let Some(value) = value.filter(|v| !v.is_empty()) {
        rows.push((name.into(), value));
    }
}

/// One row for each thing. Two of a kind get a number.
fn each<'a>(rows: &mut Rows, name: &str, values: impl ExactSizeIterator<Item = &'a str>) {
    let many = values.len() > 1;
    for (i, value) in values.enumerate() {
        let name = if many {
            format!("{name} {}", i + 1)
        } else {
            name.to_string()
        };
        push(rows, name, Some(value.to_string()));
    }
}

fn strings(v: &Value) -> impl ExactSizeIterator<Item = &str> {
    list(v).iter().map(|s| s.as_str().unwrap_or_default())
}

/// The rows for one check, without the ones nobody knows.
pub fn details_of(id: &str, result: &Outcome) -> Rows {
    let d = &result.data;
    let local = &d["local"];
    let mut rows = Rows::new();
    let r = &mut rows;
    let text = |v: &Value| str_of(v).map(str::to_string);
    let number = |v: &Value| v.is_number().then(|| js::text(v));
    match id {
        "graphics" => {
            push(r, "Name", text(&d["name"]));
            let cards = list(&d["cards"]);
            for (i, c) in cards.iter().enumerate() {
                let own = &local["cards"][i];
                let of = |what: &str| {
                    if cards.len() > 1 {
                        format!("Card {}, {}", i + 1, what.to_lowercase())
                    } else {
                        what.to_string()
                    }
                };
                let maker = str_of(&c["vendor"])
                    .and_then(checks::vendor)
                    .unwrap_or("Unknown maker");
                let ids = str_of(&c["vendor"])
                    .map(|v| format!("{v}:{}", str_of(&c["device"]).unwrap_or("null")))
                    .unwrap_or_default();
                push(r, of("Maker and number"), Some(join(", ", [maker, &ids])));
                push(
                    r,
                    of("Driver"),
                    Some(str_of(&c["driver"]).unwrap_or("None").into()),
                );
                let memory = some_num(&own["memory_mb"]).map(|mb| {
                    let used = some_num(&own["used_mb"])
                        .map(|u| format!("{} in use", size(u)))
                        .unwrap_or_default();
                    join(", ", [size(mb).as_str(), &used])
                });
                push(r, of("Memory"), memory);
                let slot = &own["slot"];
                let slot = str_of(&slot["now"]).map(|now| {
                    match str_of(&slot["most"]).filter(|m| *m != now) {
                        Some(most) => format!("{now} right now, {most} at most"),
                        None => now.into(),
                    }
                });
                push(r, of("Slot"), slot);
            }
            push(r, "Mesa", text(&d["mesa"]));
            push(r, "NVIDIA driver", text(&d["nvidia"]));
            push(r, "OpenGL", text(&local["opengl"]));
            let who = match d["renderer"].as_str() {
                Some("hardware") => Some("The graphics card"),
                Some("software") => Some("The processor"),
                Some("unknown") => Some("Not known"),
                _ => None,
            };
            push(r, "Who draws", who.map(str::to_string));
        }
        "drawing" => {
            push(r, "One picture, on average", millis(&d["average_ms"]));
            push(r, "The slowest picture", millis(&d["slowest_ms"]));
            let hz = some_num(&d["hz"]);
            push(
                r,
                "Your screen shows a new one every",
                hz.map(|hz| {
                    format!(
                        "{} ({} Hz)",
                        millis(&js::number(1000.0 / hz)).unwrap_or_default(),
                        hz.round()
                    )
                }),
            );
            let share = hz.and_then(|hz| {
                or_zero(&d["average_ms"], |ms| {
                    format!("{} %", (ms * hz / 10.0).round())
                })
            });
            push(r, "Share of that time, on average", share);
            push(r, "Pictures measured", number(&d["frames"]));
            push(
                r,
                "Pictures a second, all screens together",
                num(&d["fps"]).map(|f| f.round().to_string()),
            );
        }
        "screens" => {
            for (i, s) in list(&d["screens"]).iter().enumerate() {
                let own = &local[i];
                let name = join(
                    ", ",
                    [
                        str_of(&own["name"]).unwrap_or_default(),
                        str_of(&own["model"]).unwrap_or_default(),
                    ],
                );
                let name = if name.is_empty() {
                    format!("Screen {}", i + 1)
                } else {
                    name
                };
                let cm = own["cm"]
                    .as_array()
                    .map(|c| {
                        format!(
                            "{} cm",
                            c.iter().map(js::text).collect::<Vec<_>>().join(" × ")
                        )
                    })
                    .unwrap_or_default();
                push(r, name, Some(join(", ", [screen_text(s).as_str(), &cm])));
            }
            push(r, "Connectors for screens", number(&d["connectors"]));
        }
        "recording" => {
            let encoder = str_of(&d["encoder"]);
            push(r, "Encoder", encoder.map(str::to_string));
            let who = encoder.map(|e| {
                if e == checks::ENCODERS[0] {
                    "The graphics card"
                } else {
                    "The processor"
                }
            });
            push(r, "Who makes the video", who.map(str::to_string));
        }
        "sound" => {
            each(r, "Output", strings(&local["outputs"]));
            each(r, "Input", strings(&local["inputs"]));
        }
        "network" => {
            let adapters = if local["adapters"].is_null() {
                &d["adapters"]
            } else {
                &local["adapters"]
            };
            for a in list(adapters) {
                let kind = if a["kind"] == "wifi" {
                    "Wi-Fi"
                } else {
                    "Cable"
                };
                let driver = format!("driver {}", js::text(&a["driver"]));
                let speed = if a["up"] == true {
                    some_num(&a["mbits"])
                        .map(|m| {
                            let m = if m >= 1000.0 {
                                format!("{} Gbit", js::number(m / 1000.0))
                            } else {
                                format!("{} Mbit", js::number(m))
                            };
                            format!("{m} a second")
                        })
                        .unwrap_or_default()
                } else {
                    "not connected".into()
                };
                push(
                    r,
                    str_of(&a["name"]).unwrap_or("Adapter"),
                    Some(join(", ", [kind, &driver, &speed])),
                );
            }
            let router = str_of(&local["router"]).map(|address| {
                let how = match millis(&d["router_ms"]) {
                    Some(ms) => format!("answers in {ms}"),
                    None if d["router"] == true => "there, but does not say anything".into(),
                    None => "no answer".into(),
                };
                format!("{address}, {how}")
            });
            push(r, "Router", router);
            if let Some(servers) = local["servers"].as_object() {
                for (name, time) in servers {
                    let address = SERVERS
                        .iter()
                        .find(|(n, _)| n == name)
                        .map_or("undefined", |(_, a)| a);
                    push(
                        r,
                        format!("{name}, {address}"),
                        Some(millis(time).unwrap_or_else(|| "No answer".into())),
                    );
                }
            }
            push(r, "IPv6", flag(&d["ipv6"], "Works", "No answer"));
            each(r, "DNS server", strings(&local["dns"]["servers"]));
            push(r, "Asked through", text(&local["dns"]["through"]));
            let looked = if d["names"] == false {
                Some("No answer".into())
            } else {
                millis(&local["names_ms"])
            };
            push(r, "Looking up a name", looked);
        }
        "firmware" => {
            push(
                r,
                "Computer",
                str_of(&d["model"]).and_then(|m| full_name(str_of(&d["maker"]), Some(m))),
            );
            push(
                r,
                "Mainboard",
                str_of(&d["board"]).and_then(|b| full_name(str_of(&d["board_maker"]), Some(b))),
            );
            push(r, "BIOS", text(&d["bios"]));
            push(
                r,
                "BIOS from",
                str_of(&d["bios_date"]).and_then(js::long_day),
            );
            push(
                r,
                "Starts with",
                flag(&d["uefi"], "UEFI", "The old way, without UEFI"),
            );
            push(r, "Secure Boot", flag(&d["secure_boot"], "On", "Off"));
            push(
                r,
                "TPM",
                Some(
                    some_num(&d["tpm"])
                        .map_or_else(|| "None".into(), |t| format!("Version {}", js::number(t))),
                ),
            );
            push(
                r,
                "Virtual machines (KVM)",
                flag(&d["virtualization"], "Ready", "Off or not supported"),
            );
            push(r, "IOMMU", flag(&d["iommu"], "On", "Off"));
            let threads = str_of(&d["threads"]).map(|t| match t {
                "on" => "On",
                "off" | "forceoff" => "Off",
                _ => "Not supported",
            });
            push(r, "Two threads for each core", threads.map(str::to_string));
            let sleep = match d["sleep"].as_str() {
                Some("deep") => Some("Deep (S3)"),
                Some("s2idle") => Some("Light (s2idle)"),
                Some("shallow") => Some("Shallow (S1)"),
                _ => None,
            };
            push(r, "Kind of sleep", sleep.map(str::to_string));
            let bar = some_num(&d["largest_bar_mb"]).map(|mb| {
                let on = if mb > 256.0 { "On" } else { "Off" };
                format!(
                    "{on}, the processor sees {} of the graphics memory at once",
                    size(mb.round())
                )
            });
            push(r, "Resizable BAR", bar);
        }
        "bluetooth" => {
            push(r, "Adapters", number(&d["adapters"]));
            push(r, "Driver", text(&d["driver"]));
            push(r, "Turned on", flag(&local["on"], "Yes", "No"));
            push(r, "Devices that are paired", number(&local["paired"]));
            push(r, "Devices that are connected", number(&local["connected"]));
        }
        "power" => {
            let available = |v: &Value| {
                str_of(v).map(|s| {
                    if s == "no" || s == "na" {
                        "Not available"
                    } else {
                        "Available"
                    }
                    .to_string()
                })
            };
            push(r, "Sleep", available(&d["sleep"]));
            for b in blockers(&local["blockers"]) {
                let value = if b.why.is_empty() {
                    b.who
                } else {
                    format!("{}: \"{}\"", b.who, b.why)
                };
                push(r, "Holds off sleep right now", Some(value));
            }
            push(r, "Hibernate", available(&d["hibernate"]));
            let batteries: Vec<String> = list(&local["batteries"])
                .iter()
                .map(|b| {
                    let charge = some_num(&b["charge"])
                        .map(|c| format!("{} % full", js::number(c)))
                        .unwrap_or_default();
                    let health = some_num(&b["health"])
                        .map(|h| {
                            format!("holds {} % of what it held when it was new", js::number(h))
                        })
                        .unwrap_or_default();
                    let cycles = some_num(&b["cycles"])
                        .map(|c| count(c as i64, "charge"))
                        .unwrap_or_default();
                    let all = join(", ", [charge.as_str(), &health, &cycles]);
                    if all.is_empty() { "Found".into() } else { all }
                })
                .collect();
            each(r, "Battery", batteries.iter().map(String::as_str));
            push(r, "Lid", flag(&d["lid"], "Found", "None"));
            push(
                r,
                "Screen brightness",
                flag(&d["brightness"], "Can be changed", "Cannot be changed here"),
            );
            let profiles = strings(&d["profiles"])
                .map(|p| js::upper(&p.replacen('-', " ", 1)))
                .collect::<Vec<_>>()
                .join(", ");
            push(r, "Power profiles", Some(profiles));
        }
        "input" => {
            for (kind, name) in DEVICES {
                let called =
                    strings(&local[kind]).map(|c| if c.is_empty() { "Without a name" } else { c });
                each(r, name, called);
            }
        }
        "x11" => {
            push(
                r,
                "Bridge (xwayland-satellite)",
                flag(&d["installed"], "Installed", "Not installed"),
            );
            let state = str_of(&d["unit"]).map(|u| {
                if u == "active" {
                    "Running".into()
                } else {
                    js::upper(u)
                }
            });
            push(r, "State", state);
        }
        "portals" => {
            if d["answers"] == true {
                for (part, name) in PORTAL_PARTS {
                    let gone = list(&d["missing"]).iter().any(|m| m == part);
                    push(r, name, Some(if gone { "Missing" } else { "Ready" }.into()));
                }
            }
            let sources = or_zero(&d["screen_sources"], |s| {
                let kinds = ["whole screens", "single windows", "virtual screens"];
                let offered = kinds
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| (s as u64) & (1 << i) != 0);
                offered.map(|(_, k)| *k).collect::<Vec<_>>().join(", ")
            });
            push(r, "Apps can share", sources);
        }
        "shell" => {
            push(r, "Memory of all parts", or_zero(&d["memory_mb"], size));
            push(r, "Moved to swap", or_zero(&d["swapped_mb"], size));
            let cpu = num(&d["cpu_percent"]).map(|c| format!("{} % of one core", js::fixed(c, 1)));
            push(r, "Processor time since login", cpu);
            push(r, "AI workspaces", flag(&d["agents_on"], "On", "Off"));
            for p in list(&d["parts"]) {
                let name = p["name"].as_str().unwrap_or_default();
                let called = checks::part(name).unwrap_or(match name {
                    "xwayland" => "the bridge for older apps",
                    "x11-hold" => "the start of the bridge for older apps",
                    other => other,
                });
                let called = js::upper(called.strip_prefix("the ").unwrap_or(called));
                let restarts = some_num(&p["restarts"])
                    .map(|n| count(n as i64, "restart"))
                    .unwrap_or_default();
                let state = p["state"].as_str().unwrap_or_default();
                let value = if state == "active" {
                    let hours = num(&p["hours"])
                        .map(|h| {
                            if h < 1.0 {
                                count((h * 60.0).round() as i64, "minute")
                            } else {
                                count(h.round() as i64, "hour")
                            }
                        })
                        .unwrap_or_default();
                    let cpu = num(&p["cpu_percent"])
                        .map(|c| format!("{} % of one core", js::fixed(c, 1)))
                        .unwrap_or_default();
                    let peak = num(&p["peak_mb"])
                        .map(|m| format!("at most {}", size(m.round())))
                        .unwrap_or_default();
                    join(", ", ["Running", &hours, &cpu, &peak, &restarts])
                } else {
                    let how = match state {
                        "inactive" if WAITS.contains(&name) => "Starts when it is needed".into(),
                        "inactive" => "Off".into(),
                        "failed" => "Stopped with an error".into(),
                        other => js::upper(other),
                    };
                    join(", ", [how.as_str(), &restarts])
                };
                push(r, called, Some(value));
            }
        }
        "starts" => {
            for s in list(&d["local"]) {
                let how = match s["kind"].as_str() {
                    Some("failed") => {
                        "Workspace stopped again and again, and the login ended".into()
                    }
                    Some("stopped") => "The computer stopped".into(),
                    Some("killed") => "Something ended the login".into(),
                    _ => {
                        let how = if s["runs"] == true {
                            "Runs now"
                        } else {
                            "Ended as it should"
                        };
                        let crashes = some_num(&s["crashes"])
                            .map(|n| count_of(n as i64, "crash", "crashes"))
                            .unwrap_or_default();
                        join(", ", [how, &crashes])
                    }
                };
                push(r, js::when(s["at"].as_str().unwrap_or_default()), Some(how));
            }
        }
        _ => {}
    }
    rows
}
