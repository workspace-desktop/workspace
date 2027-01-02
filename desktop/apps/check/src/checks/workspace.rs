//! What Workspace itself needs: the bridge for older apps, access for apps, its own parts and
//! how the last logins ended.

use std::collections::HashMap;

use serde::Serialize;
use serde_json::{Value, json};

use super::*;
use crate::io::{Bus, Io};
use crate::js;

// The parts Workspace installs. Other units carry numbers of their own in the name.
pub const UNITS: [&str; 10] = [
    "compositor",
    "bar",
    "wallpaper",
    "widgets",
    "notifications",
    "xwayland",
    "xsettings",
    "x11-hold",
    "recover",
    "trash-cleanup",
];

// These run all the time. The others wait for something, or can be turned off.
const ALWAYS: [&str; 3] = ["bar", "wallpaper", "notifications"];
// "X11 apps" says when their bridge stopped.
const BRIDGE: [&str; 2] = ["xwayland", "x11-hold"];

pub fn part(name: &str) -> Option<&'static str> {
    Some(match name {
        "compositor" => "the window manager",
        "bar" => "the bar",
        "wallpaper" => "the wallpaper",
        "widgets" => "the widgets",
        "notifications" => "the notifications",
        "xsettings" => "the look of older apps",
        "recover" => "the repair after a crash",
        "trash-cleanup" => "the cleaning of the trash",
        _ => return None,
    })
}

#[derive(Serialize)]
struct Unit {
    name: String,
    state: String,
    restarts: u64,
    hours: Option<f64>,
    cpu_percent: Option<f64>,
    peak_mb: Option<f64>,
}

impl Unit {
    fn json(&self) -> Value {
        json!({
            "name": self.name, "state": self.state, "restarts": self.restarts,
            "hours": self.hours.map(js::number), "cpu_percent": self.cpu_percent.map(js::number),
            "peak_mb": self.peak_mb.map(js::number),
        })
    }
}

/// The parts that are installed, or None when systemd gives no answer. systemd counts the
/// processor time and the highest memory of each one from its start, so nothing has to watch.
fn units(io: &dyn Io) -> Option<Vec<Unit>> {
    let names: Vec<String> = UNITS
        .iter()
        .map(|u| format!("workspace-{u}.service"))
        .collect();
    let mut argv = vec![
        "systemctl",
        "--user",
        "show",
        "-p",
        "Id,LoadState,ActiveState,NRestarts,ActiveEnterTimestampMonotonic,CPUUsageNSec,MemoryPeak",
    ];
    argv.extend(names.iter().map(String::as_str));
    let show = io.run(&argv, 4000);
    if !show.ok {
        return None;
    }
    let number = |v: Option<&&str>| {
        v.filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|v| js::parse(v))
    };
    Some(
        show.stdout
            .split("\n\n")
            .map(|block| {
                block
                    .trim()
                    .split('\n')
                    .map(|l| {
                        let mut f = l.split('=');
                        (f.next().unwrap_or_default(), f.next().unwrap_or_default())
                    })
                    .collect::<HashMap<&str, &str>>()
            })
            .filter(|u| u.get("LoadState") == Some(&"loaded"))
            .map(|u| {
                let field = |k: &str| u.get(k).copied().unwrap_or_default();
                let active = if field("ActiveState") == "active" {
                    io.monotonic() as f64
                        - js::parse(field("ActiveEnterTimestampMonotonic")).unwrap_or(0.0)
                } else {
                    0.0
                };
                let id = field("Id");
                let name = id.strip_prefix("workspace-").unwrap_or(id);
                Unit {
                    name: name.strip_suffix(".service").unwrap_or(name).to_string(),
                    state: field("ActiveState").to_string(),
                    restarts: js::parse(field("NRestarts")).unwrap_or(0.0) as u64,
                    hours: (active > 0.0).then(|| active / 3.6e9),
                    // Of one processor core, on average since the part started.
                    cpu_percent: number(u.get("CPUUsageNSec"))
                        .filter(|_| active > 0.0)
                        .map(|n| n / 10.0 / active),
                    peak_mb: number(u.get("MemoryPeak")).map(|n| n / 1_048_576.0),
                }
            })
            .collect(),
    )
}

fn no_session(parts: Option<&[Unit]>) -> &'static str {
    match parts {
        Some(_) => "Workspace does not run as a session",
        None => "The parts of Workspace could not be listed, because systemctl gave no answer",
    }
}

fn state_of<'a>(parts: Option<&'a [Unit]>, name: &str) -> Option<&'a str> {
    parts?
        .iter()
        .find(|u| u.name == name)
        .map(|u| u.state.as_str())
}

pub fn x11(io: &dyn Io) -> Outcome {
    let installed = io.has("xwayland-satellite");
    let parts = units(io);
    let parts = parts.as_deref();
    let unit = state_of(parts, "xwayland");
    let data = json!({ "installed": installed, "unit": unit });
    const OLDER: &str = "Steam and other X11 apps need a bridge";
    if !installed {
        let next = format!("Install the package xwayland-satellite. {LOG_IN}");
        return problem(
            "Older apps cannot open",
            format!("{OLDER}, and it is not installed"),
            &next,
            data,
            "",
        );
    }
    // The units are installed too while another desktop runs. The bridge is off then.
    if state_of(parts, "compositor") != Some("active") {
        return untested_with(no_session(parts), data);
    }
    if unit == Some("active") {
        return works("The bridge for older apps runs", data);
    }
    problem(
        "Older apps cannot open",
        format!("{OLDER} (xwayland-satellite), and it does not run"),
        LOG_IN,
        data,
        "",
    )
}

const PORTALS: [(&str, &str); 4] = [
    ("ScreenCast", "share the screen"),
    ("Screenshot", "take screenshots"),
    ("FileChooser", "open and save files"),
    ("Settings", "follow the dark or light style"),
];
const PORTAL: &str = "The system service that apps ask for this (xdg-desktop-portal)";
const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const OBJECT: &str = "/org/freedesktop/portal/desktop";

pub fn portals(io: &dyn Io) -> Outcome {
    let xml = io.call(
        Bus::Session,
        DESKTOP,
        OBJECT,
        "org.freedesktop.DBus.Introspectable",
        "Introspect",
        &[],
    );
    let Some(xml) = xml.as_ref().and_then(Value::as_str) else {
        let data = json!({ "answers": false, "missing": [] });
        // The first app that needs it starts it. The check does not.
        let known = io.call(
            Bus::Session,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "ListActivatableNames",
            &[],
        );
        let can_start = known
            .as_ref()
            .and_then(Value::as_array)
            .is_some_and(|all| all.iter().any(|n| n == DESKTOP));
        if can_start {
            return untested_with(
                "The service that gives apps files and screens has not started yet",
                data,
            );
        }
        let next = format!("Install the package xdg-desktop-portal if it is missing. {LOG_IN}");
        return problem(
            "Some apps cannot open files or share the screen",
            format!("{PORTAL} is not installed or does not answer"),
            &next,
            data,
            "",
        );
    };
    let gone: Vec<(&str, &str)> = PORTALS
        .into_iter()
        .filter(|(p, _)| !xml.contains(&format!("\"org.freedesktop.portal.{p}\"")))
        .collect();
    // It can offer screen sharing and still have no screen to give.
    let sources = io.call(
        Bus::Session,
        DESKTOP,
        OBJECT,
        "org.freedesktop.DBus.Properties",
        "Get",
        &["org.freedesktop.portal.ScreenCast", "AvailableSourceTypes"],
    );
    let missing: Vec<&str> = gone.iter().map(|(p, _)| *p).collect();
    let data = json!({ "answers": true, "missing": missing, "screen_sources": sources });
    if sources.is_none() && gone.is_empty() {
        return untested_with(
            "The service that gives apps files and screens did not say which screens it has",
            data,
        );
    }
    // 1 stands for whole screens, 2 for windows, 4 for screens made for it.
    let screens = sources.as_ref().and_then(Value::as_u64).unwrap_or(0);
    if gone.is_empty() && screens & 1 == 0 {
        return problem(
            "Apps cannot share the screen",
            format!("{PORTAL} has no screen to offer"),
            LOG_IN,
            data,
            "",
        );
    }
    if !gone.is_empty() {
        let cannot = gone
            .iter()
            .map(|(_, what)| *what)
            .collect::<Vec<_>>()
            .join(" or ");
        return problem(
            format!("Some apps cannot {cannot}"),
            format!("{PORTAL} does not offer it"),
            LOG_IN,
            data,
            "",
        );
    }
    works(
        "Apps can share the screen, take screenshots, open files and read the style",
        data,
    )
}

pub fn shell(io: &dyn Io) -> Outcome {
    let parts = units(io);
    let json_parts = parts
        .as_ref()
        .map(|p| p.iter().map(Unit::json).collect::<Vec<_>>());
    if state_of(parts.as_deref(), "compositor") != Some("active") {
        return untested_with(no_session(parts.as_deref()), json!({ "parts": json_parts }));
    }
    let parts = parts.unwrap_or_default();
    // One entry for each program, None when its memory cannot be read.
    let memory = io.shell_memory();
    let mb = |field: fn(&crate::io::Memory) -> u64| {
        (memory.iter().flatten().map(field).sum::<u64>() as f64 / 1024.0).round()
    };
    let (pss, swapped) = (mb(|m| m.pss_kb), mb(|m| m.swap_pss_kb));
    let unread = memory.iter().filter(|m| m.is_none()).count();
    let cpu: Vec<f64> = parts.iter().filter_map(|u| u.cpu_percent).collect();
    let cpu = (!cpu.is_empty()).then(|| cpu.iter().sum::<f64>());
    let data = json!({
        "parts": json_parts, "agents": io.agent_installed(),
        "agents_on": io.config()["agentWorkspaces"]["enabled"] == true,
        "cpu_percent": cpu.map(js::number), "memory_mb": (pss != 0.0).then(|| js::number(pss)),
        "swapped_mb": js::number(swapped), "unread": unread,
    });
    let names = |list: &[&Unit]| {
        list.iter()
            .map(|u| part(&u.name).unwrap_or(&u.name))
            .collect::<Vec<_>>()
            .join(" and ")
    };
    let failed: Vec<&Unit> = parts
        .iter()
        .filter(|u| u.state == "failed" && !BRIDGE.contains(&u.name.as_str()))
        .collect();
    // systemd says the same of a part that waits for its next try after an error.
    let starting: Vec<&Unit> = parts
        .iter()
        .filter(|u| ALWAYS.contains(&u.name.as_str()) && u.state == "activating" && u.restarts == 0)
        .collect();
    let off: Vec<&Unit> = parts
        .iter()
        .filter(|u| {
            ALWAYS.contains(&u.name.as_str())
                && !["active", "failed"].contains(&u.state.as_str())
                && !starting.iter().any(|s| s.name == u.name)
        })
        .collect();
    let restarts: u64 = parts.iter().map(|u| u.restarts).sum();
    let mut text = format!(
        "{} running",
        count(
            parts.iter().filter(|u| u.state == "active").count() as i64,
            "part"
        )
    );
    if pss != 0.0 {
        text += &format!(
            ", {}{pss} MB of memory",
            if unread > 0 { "at least " } else { "" }
        );
    }
    if swapped != 0.0 {
        text += &format!(" and {swapped} MB in swap");
    }
    if let Some(cpu) = cpu {
        text += &format!(
            ", {} % of one processor core since login",
            js::fixed(cpu, 1)
        );
    }
    if restarts > 0 {
        text += &format!(", {}", count(restarts as i64, "restart"));
    }
    if failed.is_empty() && off.is_empty() {
        return match starting.is_empty() {
            false => untested_with(
                format!("{text}. Still starting: {}", names(&starting)),
                data,
            ),
            true => works(text, data),
        };
    }
    let bad: Vec<&Unit> = failed.iter().chain(&off).copied().collect();
    let many = bad.len() > 1 || ["notifications", "widgets"].contains(&bad[0].name.as_str());
    let more = match (failed.is_empty(), off.is_empty()) {
        (true, _) => String::new(),
        (false, false) => format!("{} stopped with an error", js::upper(&names(&failed))),
        (false, true) => format!("{} stopped with an error", if many { "They" } else { "It" }),
    };
    let headline = format!(
        "{} {} not run",
        js::upper(&names(&bad)),
        if many { "do" } else { "does" }
    );
    problem(headline, more, LOG_IN, data, &text)
}

struct Crash {
    result: Option<String>,
    status: Option<f64>,
}

struct Session {
    at: String,
    boot: String,
    pid: String,
    crashes: Vec<Crash>,
    /// The exit code of its end. None while there is no end.
    end: Option<f64>,
    gave_up: bool,
}

/// The sessions in the log, the oldest first. The session script writes one line at a start, a
/// crash and an end. It says there too when it gave up.
fn sessions(log: &str) -> Vec<Session> {
    let mut list: Vec<Session> = Vec::new();
    let line = regex!(r"(?m)^=== workspace session (start|crash|end): (\S+) (boot=.*) ===$");
    for c in line.captures_iter(log) {
        let (what, at) = (&c[1], &c[2]);
        let facts: HashMap<&str, &str> = c[3]
            .split(' ')
            .map(|f| {
                let mut f = f.split('=');
                (f.next().unwrap_or_default(), f.next().unwrap_or_default())
            })
            .collect();
        let fact = |k: &str| facts.get(k).copied();
        let (boot, pid) = (
            fact("boot").unwrap_or_default(),
            fact("pid").unwrap_or_default(),
        );
        if what == "start" {
            list.push(Session {
                at: at.into(),
                boot: boot.into(),
                pid: pid.into(),
                crashes: Vec::new(),
                end: None,
                gave_up: false,
            });
        }
        // The next login can start before the last one has ended.
        let Some(own) = list
            .iter_mut()
            .rev()
            .find(|s| s.boot == boot && s.pid == pid)
        else {
            continue;
        };
        match what {
            "crash" => own.crashes.push(Crash {
                result: fact("result").map(str::to_string),
                status: fact("status").and_then(js::parse),
            }),
            "end" => {
                own.end = Some(fact("rc").and_then(js::parse).unwrap_or(0.0));
                own.gave_up = fact("gave_up") == Some("1");
            }
            _ => {}
        }
    }
    list
}

const RECENT: usize = 5;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Failed,
    Killed,
    Stopped,
    Crashed,
    Fine,
}

impl Kind {
    fn id(self) -> &'static str {
        match self {
            Kind::Failed => "failed",
            Kind::Killed => "killed",
            Kind::Stopped => "stopped",
            Kind::Crashed => "crashed",
            Kind::Fine => "fine",
        }
    }
}

pub fn starts(io: &dyn Io) -> Outcome {
    let log = io.run(
        &["grep", "-a", "-h", "^=== workspace session ", io.log()],
        3000,
    );
    let all = sessions(&log.stdout);
    if all.is_empty() {
        return untested("No start of Workspace is written down yet");
    }
    let boot: Option<String> = io
        .read("/proc/sys/kernel/random/boot_id")
        .map(|b| b.replace('-', "").chars().take(8).collect());
    let last = &all[all.len().saturating_sub(RECENT)..];
    let kinds: Vec<Kind> = last
        .iter()
        .map(|s| {
            if s.end.is_some_and(|rc| rc != 0.0) || s.gave_up {
                return Kind::Failed;
            }
            let same_boot = Some(&s.boot) == boot.as_ref();
            if s.end.is_none()
                && !(same_boot && io.read(&format!("/proc/{}/stat", s.pid)).is_some())
            {
                return if same_boot {
                    Kind::Killed
                } else {
                    Kind::Stopped
                };
            }
            if s.crashes.is_empty() {
                Kind::Fine
            } else {
                Kind::Crashed
            }
        })
        .collect();
    let of = |kind: Kind| kinds.iter().filter(|k| **k == kind).count();
    let last_of = |kind: Kind| {
        last.iter()
            .zip(&kinds)
            .rev()
            .find(|(_, k)| **k == kind)
            .map(|(s, _)| js::when(&s.at))
            .unwrap_or_default()
    };
    let crashes: Vec<&Crash> = last.iter().flat_map(|s| &s.crashes).collect();
    let (failed, stopped, killed) = (of(Kind::Failed), of(Kind::Stopped), of(Kind::Killed));
    let local: Vec<Value> = last
        .iter()
        .zip(&kinds)
        .rev()
        .map(|(s, kind)| json!({ "at": s.at, "kind": kind.id(), "crashes": s.crashes.len(), "runs": s.end.is_none() }))
        .collect();
    let data = json!({
        "sessions": last.len(), "failed": failed, "stopped": stopped, "killed": killed,
        "crashes": crashes.len(), "result": crashes.last().and_then(|c| c.result.clone()),
        "status": crashes.last().and_then(|c| c.status).map(js::number), "local": local,
    });
    let span = if last.len() == 1 {
        "last login".to_string()
    } else {
        format!("last {} logins", last.len())
    };
    let seen = format!("This is from the {span}");
    if failed > 0 {
        let day = last_of(Kind::Failed);
        return problem(
            "Workspace could not start",
            format!("On {day} it stopped again and ended the login"),
            REPORT,
            data,
            &seen,
        );
    }
    if !crashes.is_empty() {
        let crashed = last.iter().rev().find(|s| !s.crashes.is_empty());
        let (day, n) = crashed.map_or((String::new(), 0), |s| {
            (js::when(&s.at), s.crashes.len() as i64)
        });
        let more = format!(
            "The login of {day} had {}. Workspace started again by itself",
            count_of(n, "crash", "crashes")
        );
        return problem("Workspace crashed", more, REPORT, data, &seen);
    }
    if stopped > 0 {
        let more = format!(
            "The login of {} never ended. The computer froze, lost power or was turned off with its button",
            last_of(Kind::Stopped)
        );
        return problem(
            "The computer stopped while Workspace ran",
            more,
            "If it froze, send the report. It helps us find out why",
            data,
            &seen,
        );
    }
    if killed > 0 {
        let more = format!("Something ended the login of {}", last_of(Kind::Killed));
        return problem("The login ended by itself", more, REPORT, data, &seen);
    }
    works(format!("No crash in the {span}"), data)
}
