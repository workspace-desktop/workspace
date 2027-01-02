//! What the setup asks of the rest of the desktop: the light or dark style, the Core,
//! other programs and the file chooser. No shell strings anywhere, and a limit on how
//! long each answer may take.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use zbus::blocking::{Connection, Proxy, connection};
use zbus::proxy::MethodFlags;
use zbus::zvariant::{OwnedValue, Value};

const SCHEMA: &str = "org.gnome.desktop.interface";
const CORE: &str = "org.workspacedesktop.Core";

/// Run a program and return what it printed, or `None` if it failed or took too long.
/// For short answers only: the output is read after the program ended.
pub fn output(mut command: Command, input: Option<&[u8]>, limit: Duration) -> Option<String> {
    command.stdin(match input {
        Some(_) => Stdio::piped(),
        None => Stdio::null(),
    });
    command.stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = command.spawn().ok()?;
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        let _ = stdin.write_all(input);
    }
    let end = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut text = String::new();
    child
        .stdout
        .take()?
        .take(64 * 1024)
        .read_to_string(&mut text)
        .ok()?;
    status.success().then_some(text)
}

// --- the light or dark style --------------------------------------------------------

/// `org.gnome.desktop.interface color-scheme`, which the quick settings and apps use.
/// It is not in config.json. `gsettings` is what reads and writes it.
fn gsettings(args: &[&str], backend: Option<&str>) -> Option<String> {
    let mut command = Command::new("gsettings");
    command.args(args);
    if let Some(backend) = backend {
        command.env("GSETTINGS_BACKEND", backend);
    }
    let text = output(command, None, Duration::from_secs(5))?;
    Some(text.trim().trim_matches('\'').to_owned())
}

/// The style now, or `None` on a computer without the setting.
pub fn style() -> Option<String> {
    gsettings(&["get", SCHEMA, "color-scheme"], None)
}

/// What the style is while nobody set it.
pub fn default_style() -> Option<String> {
    gsettings(&["get", SCHEMA, "color-scheme"], Some("memory"))
}

pub fn style_writable() -> bool {
    gsettings(&["writable", SCHEMA, "color-scheme"], None).is_some_and(|t| t == "true")
}

pub fn set_style(value: &str) -> bool {
    gsettings(&["set", SCHEMA, "color-scheme", value], None).is_some()
}

pub fn reset_style() -> bool {
    gsettings(&["reset", SCHEMA, "color-scheme"], None).is_some()
}

/// Whether the person turned animations off for all apps.
pub fn animations_off() -> bool {
    gsettings(&["get", SCHEMA, "enable-animations"], None).is_some_and(|t| t == "false")
}

// --- the Core -----------------------------------------------------------------------

fn bus(limit: Duration) -> zbus::Result<Connection> {
    connection::Builder::session()?
        .method_timeout(limit)
        .build()
}

fn core<B, R>(
    limit: Duration,
    path: &str,
    interface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<Option<R>>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    let bus = bus(limit)?;
    let proxy = Proxy::new(&bus, CORE, path, interface)?;
    proxy.call_with_flags(method, MethodFlags::NoAutoStart.into(), body)
}

/// The Core takes a copy of every screen, which fades out over what repaints below it.
/// Without a Core there is no fade, and that is fine.
pub fn fade(dark: Option<bool>) {
    let limit = Duration::from_millis(300);
    let path = "/org/workspacedesktop/Core";
    let interface = "org.workspacedesktop.Core1";
    let _ = match dark {
        Some(dark) => core::<_, ()>(limit, path, interface, "SwitchStyle", &(dark,)),
        None => core::<_, ()>(limit, path, interface, "FadeLook", &()),
    };
}

const WORKSPACES: &str = "/org/workspacedesktop/Workspaces";

/// The mode of each open workspace.
pub fn workspace_layouts() -> Option<Vec<String>> {
    let body = ("org.workspacedesktop.Workspaces1", "Layouts");
    let value: OwnedValue = core(
        Duration::from_secs(1),
        WORKSPACES,
        "org.freedesktop.DBus.Properties",
        "Get",
        &body,
    )
    .ok()??;
    let text = String::try_from(value).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn set_workspace_layout(index: u32, mode: &str) -> bool {
    core::<_, ()>(
        Duration::from_secs(1),
        WORKSPACES,
        "org.workspacedesktop.Workspaces1",
        "SetLayout",
        &(index, mode),
    )
    .is_ok()
}

// --- other programs -----------------------------------------------------------------

/// Start a program that stays after the setup closes. It gets its own scope under a
/// systemd session, as the shell's launcher does it (`workspace-launcher/apps.js`).
pub fn start(argv: &[&str]) -> std::io::Result<()> {
    let slice = std::env::var("WORKSPACE_APP_SLICE").is_ok_and(|v| v == "1");
    let wrapper: &[&str] = match slice {
        true => &[
            "systemd-run",
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--slice=app.slice",
            "--property=After=workspace-session.target",
            "--property=BindsTo=workspace-session.target",
            "--",
        ],
        false => &["setsid", "--"],
    };
    let all = [wrapper, argv].concat();
    let mut command = Command::new(all[0]);
    let display = std::env::var_os("WAYLAND_DISPLAY").unwrap_or_else(|| "wayland-1".into());
    command
        .args(&all[1..])
        .env("CORE_WAYLAND_DISPLAY", display)
        .env_remove("LD_PRELOAD")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command.spawn()?;
    // Collect it when it ends, as long as this program runs.
    std::thread::spawn(move || child.wait());
    Ok(())
}

/// Whether the computer has GitHub runners, as Settings lists them.
pub fn has_runners(root: &Path) -> bool {
    let helper = root.join("workspace-settings/tools/github_runners.py");
    let mut command = Command::new("/usr/bin/python3");
    command
        .args(["-I", "-B"])
        .arg(helper)
        .env_remove("LD_PRELOAD");
    let request = b"{\"action\":\"list\"}\n";
    output(command, Some(request), Duration::from_secs(20))
        .and_then(|text| {
            let line = text.lines().last()?;
            let answer: serde_json::Value = serde_json::from_str(line).ok()?;
            Some(!answer.get("rows")?.as_array()?.is_empty())
        })
        .unwrap_or(false)
}

/// Screens that are connected, as `/sys` lists them.
pub fn screens() -> usize {
    let Ok(cards) = std::fs::read_dir("/sys/class/drm") else {
        return 1;
    };
    cards
        .flatten()
        .filter(|c| {
            let status = std::fs::read_to_string(c.path().join("status"));
            status.is_ok_and(|s| s.trim() == "connected")
        })
        .count()
}

// --- the file chooser ---------------------------------------------------------------

/// Ask for a picture with the file chooser of the desktop. Blocks until the person is
/// done. `Ok(None)` if they closed it.
pub fn choose_picture() -> zbus::Result<Option<PathBuf>> {
    let bus = Connection::session()?;
    let name = bus
        .unique_name()
        .map(|n| n.trim_start_matches(':').replace('.', "_"));
    let token = format!("setup{}", std::process::id());
    let request = format!(
        "/org/freedesktop/portal/desktop/request/{}/{token}",
        name.unwrap_or_default()
    );
    // Listen before asking, so that a quick answer is not missed.
    let answer = Proxy::new(
        &bus,
        "org.freedesktop.portal.Desktop",
        request,
        "org.freedesktop.portal.Request",
    )?;
    let mut responses = answer.receive_signal("Response")?;
    let chooser = Proxy::new(
        &bus,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
    )?;
    let filter = vec![(
        "Pictures",
        vec![(1u32, "image/jpeg"), (1, "image/png"), (1, "image/webp")],
    )];
    let options = HashMap::from([
        ("handle_token", Value::from(token.as_str())),
        ("filters", Value::from(filter)),
    ]);
    let _: zbus::zvariant::OwnedObjectPath =
        chooser.call("OpenFile", &("", "Choose a wallpaper", options))?;
    let Some(response) = responses.next() else {
        return Ok(None);
    };
    let (code, results): (u32, HashMap<String, OwnedValue>) = response.body().deserialize()?;
    let uris = results
        .get("uris")
        .and_then(|v| v.try_clone().ok())
        .and_then(|v| Vec::<String>::try_from(v).ok());
    Ok(uris
        .filter(|_| code == 0)
        .and_then(|uris| file_path(uris.first()?)))
}

/// The path of a `file://` address.
fn file_path(uri: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let rest = uri.strip_prefix("file://")?;
    let mut bytes = Vec::new();
    let mut left = rest.bytes();
    while let Some(byte) = left.next() {
        match byte {
            b'%' => {
                let hex = [left.next()?, left.next()?];
                let hex = std::str::from_utf8(&hex).ok()?;
                bytes.push(u8::from_str_radix(hex, 16).ok()?);
            }
            _ => bytes.push(byte),
        }
    }
    let path = PathBuf::from(std::ffi::OsString::from_vec(bytes));
    path.is_absolute().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_address_becomes_its_path() {
        let path = file_path("file:///home/alex/My%20pictures/a.jpg").unwrap();
        assert_eq!(path, PathBuf::from("/home/alex/My pictures/a.jpg"));
        assert_eq!(file_path("https://example.org/a.jpg"), None);
        assert_eq!(file_path("file:///a%2"), None);
    }
}
