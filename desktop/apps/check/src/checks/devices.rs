//! Sound, Bluetooth, battery and sleep, keyboard and mouse.

use serde_json::{Value, json};

use super::*;
use crate::io::{Bus, Io};
use crate::js;

pub fn sound(io: &dyn Io) -> Outcome {
    // pw-dump would start PipeWire if only its socket was there.
    let service = io.run(
        &[
            "systemctl",
            "--user",
            "show",
            "-p",
            "ActiveState",
            "--value",
            "pipewire.service",
        ],
        1500,
    );
    let service = service.stdout.trim().to_string();
    if service == "failed" {
        return problem(
            "No sound",
            "The sound service (PipeWire) stopped with an error",
            LOG_IN,
            json!({ "answers": false }),
            "",
        );
    }
    if service != "active" {
        return untested(
            "The sound service (PipeWire) does not run, and the check does not start it",
        );
    }
    if !io.has("pw-dump") {
        return untested("The sound devices could not be listed, because pw-dump is not installed");
    }
    let dump = io.run(&["pw-dump"], 3000);
    let Ok(Value::Array(nodes)) = serde_json::from_str::<Value>(&dump.stdout) else {
        return untested_with(
            "The sound devices could not be listed, because pw-dump gave no answer",
            json!({ "answers": false }),
        );
    };
    let props: Vec<&Value> = nodes
        .iter()
        .map(|n| &n["info"]["props"])
        .filter(|p| p["node.name"] != "auto_null")
        .collect();
    let names = |kind: &str| -> Vec<String> {
        let class = format!("Audio/{kind}");
        props
            .iter()
            .filter(|p| p["media.class"] == class.as_str() || p["media.class"] == "Audio/Duplex")
            .map(|p| {
                let name = p["node.description"].as_str().or(p["node.name"].as_str());
                clean(name.unwrap_or_default())
            })
            .collect()
    };
    let (outputs, inputs) = (names("Sink"), names("Source"));
    let text = format!(
        "{}, {}",
        count(outputs.len() as i64, "output"),
        count(inputs.len() as i64, "input")
    );
    let data = json!({
        "answers": true, "outputs": outputs.len(), "inputs": inputs.len(),
        "local": { "outputs": outputs, "inputs": inputs },
    });
    if !outputs.is_empty() {
        return works(text, data);
    }
    problem(
        "No speakers or headphones found",
        format!("The sound service found {text}"),
        "Plug in speakers or headphones and check again",
        data,
        "",
    )
}

pub fn bluetooth(io: &dyn Io) -> Outcome {
    let drivers: Vec<String> = io
        .list("/sys/class/bluetooth")
        .iter()
        .filter(|n| {
            n.strip_prefix("hci")
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        })
        .map(|n| {
            base(io.link(&format!("/sys/class/bluetooth/{n}/device/driver")))
                .unwrap_or_else(|| "unknown".into())
        })
        .collect();
    let mut data = json!({ "adapters": drivers.len(), "driver": drivers.first() });
    if drivers.is_empty() {
        return missing("No Bluetooth adapter", data);
    }
    let things: Vec<Value> = io
        .call(
            Bus::System,
            "org.bluez",
            "/",
            "org.freedesktop.DBus.ObjectManager",
            "GetManagedObjects",
            &[],
        )
        .and_then(|v| v.as_object().map(|o| o.values().cloned().collect()))
        .unwrap_or_default();
    let devices: Vec<&Value> = things
        .iter()
        .map(|t| &t["org.bluez.Device1"])
        .filter(|d| js::truthy(d))
        .collect();
    let on = things
        .iter()
        .map(|t| &t["org.bluez.Adapter1"]["Powered"])
        .find(|p| !p.is_null());
    let number = |field: &str| {
        (!things.is_empty()).then(|| devices.iter().filter(|d| js::truthy(&d[field])).count())
    };
    data["local"] =
        json!({ "on": on, "paired": number("Paired"), "connected": number("Connected") });
    works(
        format!(
            "{}, driver {}",
            count(drivers.len() as i64, "adapter"),
            drivers[0]
        ),
        data,
    )
}

fn login(io: &dyn Io, method: &str) -> Option<Value> {
    io.call(
        Bus::System,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
        method,
        &[],
    )
}

/// An app that keeps the computer awake right now.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Blocker {
    pub who: String,
    pub why: String,
}

/// The apps that keep the computer awake. Others only want to know before it sleeps.
pub fn blockers(io: &dyn Io) -> Vec<Blocker> {
    let all = login(io, "ListInhibitors").unwrap_or_default();
    let mut found: Vec<Blocker> = Vec::new();
    for entry in all.as_array().into_iter().flatten() {
        let field = |i: usize| entry[i].as_str().unwrap_or_default();
        if !field(0).split(':').any(|w| w == "sleep") || field(3) != "block" {
            continue;
        }
        let who = Some(clean(field(1)))
            .filter(|w| !w.is_empty())
            .unwrap_or_else(|| "An app".into());
        if !found.iter().any(|b| b.who == who) {
            found.push(Blocker {
                who,
                why: clean(field(2)),
            });
        }
    }
    found
}

/// "T3 Code", "T3 Code and VLC" or "T3 Code and 2 more", with the verb.
pub fn holding(blockers: &[Blocker], one: &str, many: &str) -> String {
    let who = if blockers.len() > 2 {
        format!("{} and {} more", blockers[0].who, blockers.len() - 1)
    } else {
        blockers
            .iter()
            .map(|b| b.who.as_str())
            .collect::<Vec<_>>()
            .join(" and ")
    };
    format!("{who} {}", if blockers.len() == 1 { one } else { many })
}

pub fn power(io: &dyn Io) -> Outcome {
    // Newer versions of the service use the first name, older ones only the second.
    let profiles = [
        "org.freedesktop.UPower.PowerProfiles",
        "net.hadess.PowerProfiles",
    ]
    .iter()
    .find_map(|name| {
        let path = format!("/{}", name.replace('.', "/"));
        io.call(
            Bus::System,
            name,
            &path,
            "org.freedesktop.DBus.Properties",
            "Get",
            &[name, "Profiles"],
        )
    });
    let profiles: Vec<Value> = profiles
        .as_ref()
        .and_then(Value::as_array)
        .map(|all| all.iter().map(|p| p["Profile"].clone()).collect())
        .unwrap_or_default();
    let supply = |n: &str, file: &str| line(io, &format!("/sys/class/power_supply/{n}/{file}"));
    // A wireless mouse has a battery too, with the scope Device.
    let batteries: Vec<String> = io
        .list("/sys/class/power_supply")
        .into_iter()
        .filter(|n| {
            supply(n, "type").as_deref() == Some("Battery")
                && supply(n, "scope").as_deref() != Some("Device")
        })
        .collect();
    let sleep = login(io, "CanSuspend");
    let hibernate = login(io, "CanHibernate");
    let blockers = blockers(io);
    let brightness = !io.list("/sys/class/backlight").is_empty();
    let lid = io
        .read("/proc/bus/input/devices")
        .unwrap_or_default()
        .contains("Name=\"Lid Switch\"");
    let health: Vec<Value> = batteries
        .iter()
        .map(|n| {
            let number = |file: &str| {
                supply(n, file)
                    .and_then(|t| js::parse(&t))
                    .filter(|v| *v != 0.0)
            };
            let [full, design] = ["full", "full_design"]
                .map(|f| number(&format!("energy_{f}")).or_else(|| number(&format!("charge_{f}"))));
            let health = full
                .zip(design)
                .map(|(f, d)| (f / d * 100.0).round().min(100.0));
            json!({
                "charge": number("capacity").map(js::number),
                "health": health.map(js::number),
                "cycles": number("cycle_count").map(js::number),
            })
        })
        .collect();
    let sleeps = !matches!(
        sleep.as_ref().map(|s| s.as_str()),
        None | Some(Some("no" | "na"))
    );
    let parts = [
        (!batteries.is_empty(), "battery"),
        (lid, "lid"),
        (brightness, "screen brightness"),
        (!profiles.is_empty(), "power profiles"),
    ];
    let parts = parts
        .iter()
        .filter(|(there, _)| *there)
        .map(|(_, name)| *name)
        .collect::<Vec<_>>()
        .join(", ");
    let found = if parts.is_empty() {
        "No battery".into()
    } else {
        format!("Found: {parts}")
    };
    let held = if blockers.is_empty() {
        String::new()
    } else {
        format!(
            ", but {} it off right now",
            holding(&blockers, "holds", "hold")
        )
    };
    let text = format!(
        "{found}. Sleep is {}{held}",
        if sleeps { "available" } else { "not available" }
    );
    let no_answer = sleep.is_none();
    let data = json!({
        "battery": !batteries.is_empty(), "brightness": brightness, "lid": lid, "profiles": profiles,
        "sleep": sleep, "hibernate": hibernate,
        "local": { "blockers": blockers, "batteries": health },
    });
    if no_answer {
        return untested_with("The login service does not answer", data);
    }
    if !batteries.is_empty() && !brightness {
        return problem("The brightness cannot be changed", text, REPORT, data, "");
    }
    if sleeps {
        return works(text, data);
    }
    problem(
        "This computer cannot sleep",
        found,
        "Look for a sleep setting in the BIOS. If there is none, the computer does not support it",
        data,
        "",
    )
}

/// The kinds of input devices, and what udev calls them.
pub const INPUTS: [(&str, &str); 6] = [
    ("keyboards", "KEYBOARD"),
    ("mice", "MOUSE"),
    ("touchpads", "TOUCHPAD"),
    ("touchscreens", "TOUCHSCREEN"),
    ("pens", "TABLET"),
    ("controllers", "JOYSTICK"),
];

pub fn input(io: &dyn Io) -> Outcome {
    let mut found: [Vec<String>; 6] = Default::default();
    let mut called: std::collections::HashMap<String, String> = Default::default();
    let mut unknown = 0i64;
    for n in io.list("/sys/class/input") {
        if !n
            .strip_prefix("event")
            .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        {
            continue;
        }
        let dir = format!("/sys/class/input/{n}");
        let path = io.link(&dir).unwrap_or_default();
        // Programs make devices too. Bluetooth ones come through uhid and are real.
        if path.contains("/virtual/") && !path.contains("/uhid/") {
            continue;
        }
        let number = line(io, &format!("{dir}/dev")).unwrap_or_else(|| "undefined".into());
        let kinds = io
            .read(&format!("/run/udev/data/c{number}"))
            .unwrap_or_default();
        if kinds.is_empty() {
            unknown += 1;
        }
        // One device often has several entries. They share this key, which stays in here.
        let phys = line(io, &format!("{dir}/device/phys"))
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| n.clone());
        let phys = regex!(r"/input[0-9]+$").replace(&phys, "");
        let key = format!(
            "{phys} {}",
            io.read(&format!("{dir}/device/uniq")).unwrap_or_default()
        );
        called
            .entry(key.clone())
            .or_insert_with(|| clean(&io.read(&format!("{dir}/device/name")).unwrap_or_default()));
        for (set, (_, udev)) in found.iter_mut().zip(INPUTS) {
            let marked = format!("E:ID_INPUT_{udev}=1\n");
            if kinds.contains(&marked) && !set.contains(&key) {
                set.push(key.clone());
            }
        }
    }
    // Many mice also call themselves a keyboard, and many touchpads a mouse.
    let without = |set: &[String], other: &[String]| {
        set.iter()
            .filter(|k| !other.contains(k))
            .cloned()
            .collect::<Vec<_>>()
    };
    let mice = without(&found[1], &found[2]);
    let keyboards = without(&found[0], &found[1]);
    let mut numbers: Vec<usize> = found.iter().map(Vec::len).collect();
    numbers[0] = if keyboards.is_empty() {
        found[0].len().min(1)
    } else {
        keyboards.len()
    };
    numbers[1] = mice.len();
    let mut kept = found.clone();
    if !keyboards.is_empty() {
        kept[0] = keyboards;
    }
    kept[1] = mice;
    let local: serde_json::Map<String, Value> = INPUTS
        .iter()
        .zip(&kept)
        .map(|((kind, _), set)| {
            (
                kind.to_string(),
                set.iter()
                    .map(|k| Value::from(called[k].clone()))
                    .collect::<Vec<_>>()
                    .into(),
            )
        })
        .collect();
    let mut data = serde_json::Map::new();
    for ((kind, _), n) in INPUTS.iter().zip(&numbers) {
        data.insert(kind.to_string(), Value::from(*n));
    }
    data.insert("local".into(), Value::Object(local));
    let data = Value::Object(data);
    let text = INPUTS
        .iter()
        .zip(&numbers)
        .filter(|(_, n)| **n > 0)
        .map(|((kind, _), n)| {
            let one = match *kind {
                "mice" => "mouse",
                "touchscreens" => "touchscreen",
                other => &other[..other.len() - 1],
            };
            count_of(*n as i64, one, kind)
        })
        .collect::<Vec<_>>()
        .join(", ");
    let typing = numbers[0] > 0 || numbers[3] > 0;
    if !typing && unknown > 0 {
        let them = if unknown == 1 { "it" } else { "them" };
        return untested_with(
            format!(
                "{} of an unknown kind, because udev has no notes about {them}",
                count(unknown, "device")
            ),
            data,
        );
    }
    if !typing {
        let headline = if text.is_empty() {
            "No keyboard or mouse"
        } else {
            "No keyboard"
        };
        let more = if text.is_empty() {
            String::new()
        } else {
            format!("Found: {text}")
        };
        return problem(headline, more, "Plug one in and check again", data, "");
    }
    works(text, data)
}
