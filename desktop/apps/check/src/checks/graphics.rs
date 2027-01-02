//! The graphics card, the screens, how fast Workspace draws and what records the screen.

use serde_json::{Value, json};

use super::*;
use crate::io::{Bus, Io};
use crate::js;

const VENDORS: [(&str, &str); 8] = [
    ("1002", "AMD"),
    ("8086", "Intel"),
    ("10de", "NVIDIA"),
    ("1af4", "Virtual"),
    ("15ad", "VMware"),
    ("80ee", "VirtualBox"),
    ("1234", "QEMU"),
    ("1b36", "QEMU"),
];
const VIRTUAL: [&str; 5] = ["1af4", "15ad", "80ee", "1234", "1b36"];

pub fn vendor(id: &str) -> Option<&'static str> {
    VENDORS
        .iter()
        .find(|(v, _)| *v == id)
        .map(|(_, name)| *name)
}

/// The longest look at the drawing speed. A screen with 30 pictures a second fills the 240 of
/// Workspace in it.
const DRAWING_MS: u64 = 8500;

fn cards(io: &dyn Io) -> Vec<String> {
    io.list("/sys/class/drm")
        .into_iter()
        .filter(|n| {
            n.strip_prefix("card")
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
        })
        .collect()
}

/// How a card is connected, or None for one that is part of the processor.
fn slot(io: &dyn Io, card: &str) -> Option<Value> {
    let path = io.link(&format!("/sys/class/drm/{card}"))?;
    // The first device behind the processor. Some cards have a bridge of their own, and the link
    // behind that says nothing.
    let first = regex!(r"(?i)[0-9a-f]{4}:[0-9a-f]{2}:[0-9a-f]{2}\.[0-9]")
        .find_iter(&path)
        .nth(1)?
        .as_str();
    let link = |which: &str| {
        let number = |field: &str| {
            let text = io.read(&format!(
                "/sys/bus/pci/devices/{first}/{which}_link_{field}"
            ))?;
            let start = regex!(r"^\s*([0-9]+(\.[0-9]+)?)").captures(&text)?;
            js::parse(&start[1])
        };
        let (speed, width) = (number("speed"), number("width"));
        let version = match speed? {
            2.5 => "1.0",
            5.0 => "2.0",
            8.0 => "3.0",
            16.0 => "4.0",
            32.0 => "5.0",
            64.0 => "6.0",
            _ => return None,
        };
        let width = width.filter(|w| *w != 0.0)?;
        Some(format!("PCIe {version} x{}", js::text(&js::number(width))))
    };
    Some(json!({ "now": link("current")?, "most": link("max") }))
}

struct Card {
    vendor: Option<String>,
    device: Option<String>,
    driver: Option<String>,
}

pub fn graphics(io: &dyn Io) -> Outcome {
    let names = io.list("/sys/class/drm");
    let card_names = cards(io);
    let cards: Vec<Card> = card_names
        .iter()
        .map(|n| {
            let dir = format!("/sys/class/drm/{n}/device");
            let id = |file: &str| {
                line(io, &format!("{dir}/{file}"))
                    .map(|t| t.strip_prefix("0x").unwrap_or(&t).to_string())
            };
            Card {
                vendor: id("vendor"),
                device: id("device"),
                driver: base(io.link(&format!("{dir}/driver"))),
            }
        })
        .collect();
    let local_cards: Vec<Value> = card_names
        .iter()
        .map(|n| {
            let mb = |file: &str| {
                let bytes = io.read(&format!("/sys/class/drm/{n}/device/mem_info_vram_{file}"));
                let bytes = bytes.map_or(Some(0.0), |t| js::parse(&t))?;
                let mb = (bytes / 1_048_576.0).round();
                (mb != 0.0).then(|| js::number(mb))
            };
            json!({ "memory_mb": mb("total"), "used_mb": mb("used"), "slot": slot(io, n) })
        })
        .collect();
    // Mesa puts its version into the name of its main library.
    let mesa = [
        "/usr/lib",
        "/usr/lib64",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
    ]
    .iter()
    .flat_map(|dir| io.list(dir))
    .find_map(|f| {
        regex!(r"^libgallium-([0-9][0-9.]*[0-9])")
            .captures(&f)
            .map(|c| c[1].to_string())
    });
    let nvidia = line(io, "/sys/module/nvidia/version");
    // Without a render node nothing draws in 3D. With one, only eglinfo can tell. It looks at the
    // first card alone, so with two cards its answer could be about the wrong one.
    let mut renderer = if names.iter().any(|n| n.starts_with("renderD")) {
        "unknown"
    } else {
        "software"
    };
    let mut name = None;
    let mut opengl = None;
    if renderer == "unknown" && cards.len() == 1 {
        let egl = io.run(&["eglinfo", "-B", "-p", "gbm"], 3000);
        let drawn = regex!(r"(?m)^GBM platform:\n(?:.+\n)*?.*renderer: *(.+)$")
            .captures(&egl.stdout)
            .filter(|_| egl.ok)
            .map(|c| c[1].to_string());
        if let Some(drawn) = drawn {
            let software =
                regex!(r"(?i)llvmpipe|softpipe|swrast|swiftshader|software").is_match(&drawn);
            renderer = if software { "software" } else { "hardware" };
            if renderer == "hardware" {
                let plain = regex!(r"(?i-u)\((R|TM)\)")
                    .replace_all(&drawn, "")
                    .into_owned();
                let plain = plain.strip_prefix("Mesa ").unwrap_or(&plain);
                let plain = regex!(r"(/PCIe|/SSE2| \(|;).*$").replace(plain, "");
                name = Some(plain.trim().to_string());
            }
        }
        opengl =
            regex!(r"(?m)^GBM platform:\n(?:.+\n)*?OpenGL core profile version: *([0-9]+\.[0-9]+)")
                .captures(&egl.stdout)
                .map(|c| c[1].to_string());
    }

    let data = json!({
        "cards": cards.iter().map(|c| json!({ "vendor": c.vendor, "device": c.device, "driver": c.driver })).collect::<Vec<_>>(),
        "name": name, "mesa": mesa, "nvidia": nvidia, "renderer": renderer,
        "local": { "opengl": opengl, "cards": local_cards },
    });
    if cards.is_empty() {
        return problem("No graphics card found", "", REPORT, data, "");
    }
    let version = |c: &Card| match c.driver.as_deref() {
        Some("nvidia") => format!(
            "NVIDIA {}",
            nvidia.as_deref().unwrap_or("(version unknown)")
        ),
        _ => mesa
            .as_ref()
            .map(|m| format!("Mesa {m}"))
            .unwrap_or_default(),
    };
    let text = cards
        .iter()
        .map(|c| {
            let maker = c.vendor.as_deref().and_then(vendor).unwrap_or("Unknown");
            let card = format!("{maker} card");
            let driver = format!(
                "graphics driver {}",
                c.driver.as_deref().unwrap_or("missing")
            );
            join(", ", [card.as_str(), driver.as_str(), version(c).as_str()])
        })
        .collect::<Vec<_>>()
        .join(". ");
    if cards.iter().any(|c| c.driver.is_none()) {
        return problem(
            "The graphics card has no driver",
            text,
            "Install the driver that your distribution has for this card, then restart the computer",
            data,
            "",
        );
    }
    if renderer == "software" {
        let virtual_machine = cards
            .iter()
            .all(|c| c.vendor.as_deref().is_some_and(|v| VIRTUAL.contains(&v)));
        let next = if virtual_machine {
            "Turn on 3D acceleration in the settings of the virtual machine"
        } else {
            "Install Mesa or the driver for this card, then restart the computer"
        };
        return problem(
            "The graphics card is not used",
            format!("The processor draws everything, which is slow. {text}"),
            next,
            data,
            "",
        );
    }
    if cards.len() > 1 {
        return untested_with(
            format!("{text}. The check cannot see which of them draws"),
            data,
        );
    }
    if renderer == "unknown" {
        let why = if io.has("eglinfo") {
            "eglinfo gave no answer"
        } else {
            "eglinfo is not installed"
        };
        return untested_with(
            format!("{text}. {why}, so the check cannot tell if the card or the processor draws"),
            data,
        );
    }
    works(text, data)
}

/// The screens that are on, as Workspace says. None when it does not answer.
fn outputs(io: &dyn Io) -> Option<Vec<Value>> {
    let state = io.call(
        Bus::Session,
        "org.workspacedesktop.Core",
        "/org/workspacedesktop/Outputs",
        "org.workspacedesktop.Outputs1",
        "GetState",
        &[],
    )?;
    let state: Value = serde_json::from_str(state.as_str()?).ok()?;
    let all = state.get("outputs")?.as_array()?;
    Some(
        all.iter()
            .filter(|o| js::truthy(&o["enabled"]) && js::truthy(&o["current_mode"]))
            .cloned()
            .collect(),
    )
}

fn stats(io: &dyn Io) -> Option<Value> {
    let stats = io.call(
        Bus::Session,
        "org.workspacedesktop.Core",
        "/org/workspacedesktop/Diagnostics",
        "org.workspacedesktop.Diagnostics1",
        "GetStats",
        &[],
    )?;
    serde_json::from_str(stats.as_str()?).ok()
}

const SLOW: &str = "Close apps that keep the computer busy and check again. If it stays like this, send the report";

fn number_of(v: &Value) -> f64 {
    v.as_f64().unwrap_or(0.0)
}

fn hz_of(output: &Value) -> f64 {
    number_of(&output["current_mode"]["refresh_mhz"]) / 1000.0
}

// Workspace gives the pictures a second over the last two seconds, all screens together, and the
// time over the last `window_frames` pictures, which can be old ones.
pub fn drawing(io: &dyn Io) -> Outcome {
    let (Some(before), Some(screens)) = (stats(io), outputs(io)) else {
        return untested("Workspace is not running");
    };
    let rates: Vec<f64> = screens.iter().map(hz_of).filter(|hz| *hz > 0.0).collect();
    let mut after;
    let mut waited = 0;
    let (total, window) = (number_of(&before["frames_total"]), |v: &Value| {
        number_of(&v["window_frames"])
    });
    loop {
        let step = if waited > 0 { 500 } else { 2500 };
        io.sleep(step);
        waited += step;
        let Some(now) = stats(io) else {
            return untested("This check stopped with an error");
        };
        after = now;
        if number_of(&after["frames_total"]) < total {
            return untested("Workspace started again during the check");
        }
        let frames = number_of(&after["frames_total"]) - total;
        // Go on while the old pictures can still drop out in time.
        let again = frames < window(&after)
            && waited < DRAWING_MS
            && (waited < 4000 || frames / waited as f64 * DRAWING_MS as f64 >= window(&after));
        if !again {
            break;
        }
    }
    let frames = number_of(&after["frames_total"]) - total;
    let fps = if frames != 0.0 {
        number_of(&after["fps"])
    } else {
        0.0
    };
    let (average, slowest) = (
        number_of(&after["frame_ms_avg"]),
        number_of(&after["frame_ms_max"]),
    );
    let fastest = rates.iter().copied().reduce(f64::max);
    let data = json!({
        "moving": io.moving(), "frames": js::number(frames), "fps": js::number(fps),
        "average_ms": js::number(average), "slowest_ms": js::number(slowest), "hz": fastest.map(js::number),
    });
    // The window can be on any screen, so the slowest one says what has to come at least.
    let hz = rates.iter().copied().reduce(f64::min).unwrap_or(60.0);
    // Above 144 Hz nobody sees the difference in a small ring, and the window may not keep up.
    if io.moving() && fps < hz.min(144.0) * 2.0 / 3.0 {
        let only = count(fps.round() as i64, "picture");
        let more = format!(
            "Only {only} a second came while the ring in this window turned. The screen can show {}",
            hz.round()
        );
        return problem("Movement can stutter", more, SLOW, data, "");
    }
    if frames == 0.0 || frames < window(&after) {
        let hint = if io.moving() {
            ""
        } else {
            ". The window of the check turns a ring for this"
        };
        return untested_with(
            format!(
                "Only {}, too few to measure{hint}",
                count(frames as i64, "new picture")
            ),
            data,
        );
    }
    let (average_text, slowest_text) = (js::fixed(average, 1), js::fixed(slowest, 1));
    if average > 16.0 {
        let more = format!(
            "A picture takes {average_text} ms on average. It should take less than 16 ms. The slowest took {slowest_text} ms"
        );
        return problem("Movement can stutter", more, SLOW, data, "");
    }
    // Not the pictures a second. They are fewer when less moves, which looks like a fault.
    let screen = fastest.map_or(String::new(), |hz| {
        format!(
            ". The screen gives {} ms at {} Hz",
            js::fixed(1000.0 / hz, 1),
            hz.round()
        )
    });
    works(
        format!(
            "The processor needs {average_text} ms for a picture, {slowest_text} ms for the slowest{screen}"
        ),
        data,
    )
}

pub fn screens(io: &dyn Io) -> Outcome {
    let connectors = io
        .list("/sys/class/drm")
        .iter()
        .filter(|n| {
            let Some(rest) = n.strip_prefix("card") else {
                return false;
            };
            let after = rest.trim_start_matches(|c: char| c.is_ascii_digit());
            after.len() < rest.len()
                && after
                    .strip_prefix('-')
                    .is_some_and(|c| !c.starts_with("Writeback") && !c.starts_with("Virtual"))
        })
        .count();
    let Some(on) = outputs(io) else {
        return untested_with(
            "Workspace is not running",
            json!({ "connectors": connectors }),
        );
    };
    let list: Vec<Value> = on
        .iter()
        .map(|o| {
            let mode = &o["current_mode"];
            let hz = (number_of(&mode["refresh_mhz"]) / 100.0).round() / 10.0;
            json!({
                "width": mode["width"], "height": mode["height"], "hz": js::number(hz),
                "scale": o["scale"], "rotation": o["orientation"],
            })
        })
        .collect();
    let local: Vec<Value> = on
        .iter()
        .map(|o| {
            let mm = ["mm_width", "mm_height"].map(|k| o[k].as_f64().filter(|v| *v != 0.0));
            let cm = match mm {
                [Some(w), Some(h)] => json!([
                    js::number((w / 10.0).round()),
                    js::number((h / 10.0).round())
                ]),
                _ => Value::Null,
            };
            let name = |k: &str| clean(o[k].as_str().unwrap_or_default());
            json!({ "name": name("name"), "model": name("model"), "cm": cm })
        })
        .collect();
    let text = list
        .iter()
        .map(|s| {
            let turned = if s["rotation"] == "normal" {
                ""
            } else {
                ", rotated"
            };
            format!(
                "{} × {} at {} Hz, {} %{turned}",
                js::text(&s["width"]),
                js::text(&s["height"]),
                number_of(&s["hz"]).round(),
                (number_of(&s["scale"]) * 100.0).round()
            )
        })
        .collect::<Vec<_>>()
        .join(". ");
    let data = json!({ "connectors": connectors, "screens": list, "local": local });
    if on.is_empty() {
        return problem("No screen is on", "", REPORT, data, "");
    }
    works(text, data)
}

/// What the screen recorder can use, best first. Only the first one is the graphics card.
pub const ENCODERS: [&str; 5] = ["vah264enc", "x264enc", "openh264enc", "vp9enc", "vp8enc"];

pub fn recording(io: &dyn Io) -> Outcome {
    // The recorder tries its encoders itself, with two small test pictures.
    let recorder = format!("{}/workspace-shot/run-recorder.sh", io.root());
    let probe = io
        .run(&[&recorder, "--probe"], 8500)
        .stdout
        .trim()
        .to_string();
    let encoder = ENCODERS.iter().find(|e| **e == probe).copied();
    if encoder == Some(ENCODERS[0]) {
        return works(
            "Workspace can record the screen. The graphics card encodes the video",
            json!({ "encoder": encoder }),
        );
    }
    if let Some(found) = encoder {
        return works(
            format!("Workspace can record the screen. The processor encodes the video ({found})"),
            json!({ "encoder": found }),
        );
    }
    let Some(reason) = probe
        .strip_prefix("none: ")
        .filter(|r| !r.is_empty() && !r.contains('\n'))
    else {
        return untested_with(
            "Recording could not be tested, because the recorder gave no answer",
            json!({ "encoder": null }),
        );
    };
    let missing = reason.contains("not installed");
    let next = if missing {
        "Install it and check again"
    } else {
        REPORT
    };
    problem(
        "The screen cannot be recorded",
        format!("The recorder misses a part: {reason}"),
        next,
        json!({ "encoder": null, "installed": !missing }),
        "",
    )
}
