//! Commands share a Core-owned run ID. Only this process launches an app.
use std::{
    env,
    fs::File,
    io::{self, Read, Write},
    os::{fd::OwnedFd, unix::process::CommandExt},
    process::Command,
};
use workspace_core::{
    agent::{
        app_slice,
        input::{Button, Gesture, Input, MAX_TEXT},
        INTERFACE, PATH,
    },
    bus::BUS_NAME,
};
use zbus::{Connection, Proxy};

const USAGE: &str = "usage: workspace-agent start [--gpu] | list | stop ID | watch ID | windows ID | screenshot ID [--window HANDLE] | launch ID -- PROGRAM [ARGS...] | move ID HANDLE REV X Y | click ID HANDLE REV X Y [left|right|middle|double] | drag ID HANDLE REV X Y TO_X TO_Y | scroll ID HANDLE REV X Y STEPS | type ID HANDLE REV | key ID HANDLE REV KEY";

fn help() {
    println!("{}", USAGE.replace(" | ", "\n       workspace-agent "));
    println!(
        "
Start prints the run ID, its Wayland display and whether its apps may use the
graphics card. Add --gpu for games and other apps that need the card. X11 apps
work in every run. Watch opens a view on the desktop.
Use the handle and revision from windows. Count pixels from the top left of the
window screenshot. Click to focus before typing. Positive scroll steps go down.
Type reads up to 4096 bytes of UTF-8 from stdin. Use printf to omit the newline.
The hidden keyboard uses a US layout. A newline presses Enter. Examples of keys
include Ctrl+L, Ctrl+Shift+Tab, Alt+Left, Enter, Escape, PageDown and F5.

Add --picture to an input command to write a window PNG to stdout after the
window draws or 300 ms pass. Redirect it to a file. Pictures share the limit
of two per second. After StaleGeometry, check windows and take a new screenshot.
After PartialInput, InputInterrupted or a lost reply, check the window before
repeating an action. An InputSent error means only the picture or reply failed.
Locked means the user wants the computer for themselves: runs freeze and go on
later. Wait, or ask the user to unlock AI workspaces.
UserInControl means the user is using the run. Wait, then take a new screenshot.
A window with \"taken\": true is on the user's desktop until they put it back."
    );
}

fn gesture(
    args: &[std::ffi::OsString],
    stdin: impl Read,
) -> Result<Input, Box<dyn std::error::Error>> {
    let picture = args.last().is_some_and(|s| s == "--picture");
    let args = &args[..args.len() - usize::from(picture)];
    let arg = |i: usize| args.get(i).and_then(|s| s.to_str()).ok_or(USAGE);
    let window = arg(2)?.to_owned();
    let revision = arg(3)?.parse()?;
    let action = match (arg(0)?, args.len()) {
        ("move", 6) => Gesture::Move {
            x: arg(4)?.parse()?,
            y: arg(5)?.parse()?,
        },
        ("click", 6 | 7) => Gesture::Click {
            x: arg(4)?.parse()?,
            y: arg(5)?.parse()?,
            button: match args.get(6).and_then(|s| s.to_str()) {
                None if args.len() == 6 => Button::Left,
                Some("left") => Button::Left,
                Some("right") => Button::Right,
                Some("middle") => Button::Middle,
                Some("double") => Button::Double,
                _ => return Err(USAGE.into()),
            },
        },
        ("scroll", 7) => Gesture::Scroll {
            x: arg(4)?.parse()?,
            y: arg(5)?.parse()?,
            steps: arg(6)?.parse()?,
        },
        ("drag", 8) => Gesture::Drag {
            x: arg(4)?.parse()?,
            y: arg(5)?.parse()?,
            to_x: arg(6)?.parse()?,
            to_y: arg(7)?.parse()?,
        },
        ("key", 5) => Gesture::Key(arg(4)?.to_owned()),
        ("type", 4) => {
            let mut text = String::new();
            stdin.take(MAX_TEXT as u64 + 1).read_to_string(&mut text)?;
            if text.is_empty() || text.len() > MAX_TEXT {
                return Err("Type needs 1 to 4096 bytes on stdin".into());
            }
            Gesture::Type(text)
        }
        _ => return Err(USAGE.into()),
    };
    Ok(Input {
        control_frame: None,
        window,
        revision,
        action,
        picture,
    })
}

fn send_input(id: &str, input: Input) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = zeroize::Zeroizing::new(serde_json::to_vec(&input)?);
    let (mut client, socket) = std::os::unix::net::UnixStream::pair()?;
    client.write_all(&bytes)?;
    let fd: zbus::OwnedFd = zbus::block_on(async {
        let conn = Connection::session().await?;
        let proxy = Proxy::new(&conn, BUS_NAME, PATH, INTERFACE).await?;
        let body = (id, bytes.len() as u32, zbus::Fd::from(&socket));
        proxy.call("Input", &body).await
    })?;
    io::copy(&mut File::from(OwnedFd::from(fd)), &mut io::stdout().lock())?;
    Ok(())
}

// A scope moves the caller without resetting the compositor's inherited
// OOM score. Raise it here before starting either the browser or its proxy.
fn live_child(web: bool) -> io::Result<()> {
    std::fs::write("/proc/self/oom_score_adj", b"800")?;
    if web {
        return workspace_core::agent::proxy_main();
    }
    // Only signal readiness after systemd-run has entered the scope.
    io::stdout().write_all(&[1])?;
    io::stdout().flush()?;
    Err(Command::new("/usr/bin/bwrap")
        .args(env::args_os().skip(2))
        .env_clear()
        .stdout(std::process::Stdio::null())
        .exec())
}

fn main() {
    if let Some(mode) = env::args_os().nth(1) {
        if mode == "--live-access" {
            if workspace_core::agent::access_main().is_err() {
                std::process::exit(1)
            }
            return;
        }
        if mode == "--agent-web" || mode == "--agent-app" {
            if live_child(mode == "--agent-web").is_err() {
                std::process::exit(1);
            }
            return;
        }
    }
    if let Err(e) = run() {
        eprintln!("workspace-agent: {e}");
        if let Some(hint) = hint(&e.to_string()) {
            eprintln!("{hint}");
        }
        std::process::exit(1);
    }
}

/// What to do about the errors that only the user or some waiting can solve.
fn hint(error: &str) -> Option<&'static str> {
    Some(match error.rsplit(": ").next()? {
        "Locked" => {
            "The user locked AI workspaces, or a game is open. Your apps are frozen and go on \
             when the lock opens. Wait, or ask the user. Do not open the app on the user's screens."
        }
        "InputSentButSuspended" => {
            "The app got your input, then this AI workspace began to wait: the user's screen \
             went off, or they switched to another console. Do not send the input again. Take \
             a screenshot when the workspace goes on, and look what the app did with it."
        }
        "Suspended" => {
            "The user switched to another console, or their screen is off or locked and they \
             set this AI workspace to wait then. Your apps stay open. Wait and try again later. \
             Do not open the app on the user's screens."
        }
        "UserInControl" | "InputSentButUserInControl" => {
            "The user is using this AI workspace right now. Wait until they give it back, then \
             take a new screenshot: the app may look different."
        }
        "GpuOff" => {
            "The graphics card is off for every AI workspace. The user can turn it on in \
             Settings > AI workspaces."
        }
        "GpuBusy" => {
            "Every AI workspace with the graphics card is in use. Stop your own run there, \
             or wait."
        }
        _ => return None,
    })
}

/// Hides the graphics devices from an app, so it draws on the processor.
fn without_card(devices: &[&std::path::Path]) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = ["--dev-bind", "/", "/"].map(Into::into).into();
    for device in devices {
        if device.is_dir() {
            args.extend(["--tmpfs".into(), device.into()]);
        } else {
            args.extend(["--dev-bind".into(), "/dev/null".into(), device.into()]);
        }
    }
    args.push("--".into());
    args
}

fn graphics_devices() -> Vec<std::path::PathBuf> {
    let Ok(dev) = std::fs::read_dir("/dev") else {
        return vec![];
    };
    dev.filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            matches!(name.as_ref(), "dri" | "kfd") || name.starts_with("nvidia")
        })
        .collect()
}

/// The display and the permission for the graphics card, from Core's answer.
struct Screen<'a> {
    wayland: &'a str,
    x11: Option<&'a str>,
    gpu: bool,
}

impl<'a> Screen<'a> {
    fn parse(reply: &'a str) -> Option<Self> {
        let mut lines = reply.lines();
        let wayland = lines.next()?;
        let rest: Vec<_> = lines.filter_map(|l| l.split_once('=')).collect();
        let value = |key| rest.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
        std::path::Path::new(wayland).is_absolute().then_some(Self {
            wayland,
            x11: value("DISPLAY"),
            gpu: value("GPU") == Some("on"),
        })
    }
}

fn compositor_service(cgroup: &str) -> bool {
    cgroup
        .lines()
        .any(|line| line.ends_with("/workspace-compositor.service"))
}

/// Core's answer to a request, and whether the login service runs this Core.
/// Only a launch needs to know that.
async fn ask(
    request: &str,
    id: &str,
    window: &str,
) -> Result<(bool, zbus::OwnedFd), Box<dyn std::error::Error>> {
    let conn = Connection::session().await?;
    let managed = if request == "launch" {
        let dbus = zbus::fdo::DBusProxy::new(&conn).await?;
        if !dbus
            .name_has_owner("org.freedesktop.systemd1".try_into()?)
            .await?
        {
            return Err("Agent launches require a running systemd user manager".into());
        }
        // A nested Core can inherit WORKSPACE_APP_SLICE from the login session.
        // Check the bus owner's unit before adding a dependency on the service.
        let pid = dbus
            .get_connection_unix_process_id(BUS_NAME.try_into()?)
            .await?;
        compositor_service(&std::fs::read_to_string(format!("/proc/{pid}/cgroup"))?)
    } else {
        false
    };
    let proxy = Proxy::new(&conn, BUS_NAME, PATH, INTERFACE).await?;
    let fd = proxy.call("Request", &(request, id, window)).await?;
    Ok((managed, fd))
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    // systemd-run has entered the scope by now. A launch that raced stop
    // must find the same run still present before it can execute the app.
    if let [mode, program, rest @ ..] = args.as_slice() {
        if mode == "--in-scope" {
            let display = std::path::PathBuf::from(env::var_os("WAYLAND_DISPLAY").ok_or(USAGE)?);
            File::open(display.with_file_name("bus.conf"))?;
            let bus = display.with_file_name("bus");
            std::os::unix::net::UnixStream::connect(&bus)?;
            use zbus::address::transport::{Unix, UnixSocket};
            let address = Unix::new(UnixSocket::File(bus));
            let mut command = Command::new(program);
            if env::var_os("WORKSPACE_AGENT_GPU").is_some_and(|v| v == "off") {
                let devices = graphics_devices();
                let devices: Vec<_> = devices.iter().map(|d| d.as_path()).collect();
                let wrap = without_card(&devices);
                let works = Command::new("bwrap")
                    .args(&wrap)
                    .arg("true")
                    .stdin(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if works {
                    command = Command::new("bwrap");
                    command.args(wrap).arg(program);
                } else {
                    eprintln!(
                        "workspace-agent: bwrap does not work here, so the app can still find \
                         the graphics card."
                    );
                }
            }
            return Err(command
                .args(rest)
                .env_remove("WORKSPACE_AGENT_GPU")
                .env("DBUS_SESSION_BUS_ADDRESS", address.to_string())
                .exec()
                .into());
        }
    }
    let action = args.first().and_then(|s| s.to_str()).ok_or(USAGE)?;
    let arg = |i: usize| {
        args.get(i)
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .ok_or(USAGE)
    };
    let (id, window) = match (action, args.len()) {
        ("--help" | "-h" | "help", 1) => {
            help();
            return Ok(());
        }
        ("move" | "click" | "drag" | "scroll" | "type" | "key", _) => {
            return send_input(arg(1)?, gesture(&args, io::stdin().lock())?);
        }
        ("start" | "list", 1) => ("", ""),
        ("windows" | "watch" | "stop" | "screenshot", 2) => (arg(1)?, ""),
        ("screenshot", 4) if arg(2)? == "--window" => (arg(1)?, arg(3)?),
        ("launch", 4..) if arg(2)? == "--" => (arg(1)?, ""),
        // Every run has X11. The flag stays for agents that still send it.
        ("start", 2..) if args[1..].iter().all(|a| a == "--gpu" || a == "--x11") => ("", ""),
        _ => return Err(USAGE.into()),
    };
    let request = match action {
        "start" if args.iter().any(|a| a == "--gpu") => "start-gpu",
        other => other,
    };
    let (managed, fd) = zbus::block_on(ask(request, id, window))?;
    let mut reply = File::from(OwnedFd::from(fd));
    if action == "launch" {
        let mut text = String::new();
        reply.read_to_string(&mut text)?;
        let screen = Screen::parse(&text).ok_or("Missing agent display")?;
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid agent ID".into());
        }
        let mut command = Command::new("systemd-run");
        command
            .args([
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--expand-environment=no",
            ])
            .arg(format!("--slice={}", app_slice(id)))
            .arg(format!(
                "--unit=workspace-agent-{id}-{}.scope",
                std::process::id()
            ));
        // An app that ignores SIGTERM must not hold up the session for
        // systemd's default 90 seconds.
        command.arg("--property=TimeoutStopSec=5s");
        if managed {
            // PartOf stops the scope with the login compositor. Unlike BindsTo
            // it never starts the compositor for a scope that arrives after
            // logout. No After=, so the logout does not wait for the scope.
            command.arg("--property=PartOf=workspace-compositor.service");
        }
        command.arg("--").arg(env::current_exe()?).arg("--in-scope");
        for key in [
            "DISPLAY",
            "XAUTHORITY",
            "WAYLAND_SOCKET",
            "XDG_ACTIVATION_TOKEN",
            "DESKTOP_STARTUP_ID",
            "DBUS_SESSION_BUS_ADDRESS",
            "DBUS_STARTER_ADDRESS",
            "DBUS_STARTER_BUS_TYPE",
            "CORE_WAYLAND_DISPLAY",
        ] {
            command.env_remove(key);
        }
        if let Some(display) = screen.x11 {
            command.env("DISPLAY", display);
        }
        if screen.gpu {
            command.env("WORKSPACE_AGENT_GPU", "on");
        } else {
            command
                .env("WORKSPACE_AGENT_GPU", "off")
                .env("LIBGL_ALWAYS_SOFTWARE", "1")
                .env("GSK_RENDERER", "cairo");
        }
        let error = command
            .args(&args[3..])
            .env("WAYLAND_DISPLAY", screen.wayland)
            .env("GDK_BACKEND", "wayland")
            .env("QT_QPA_PLATFORM", "wayland")
            .env("GTK_A11Y", "none")
            .exec();
        return Err(format!(
            "Agent launches require systemd-run and a systemd user manager. {error}"
        )
        .into());
    }
    io::copy(&mut reply, &mut io::stdout().lock())?;
    if action == "windows" {
        println!();
    }
    Ok(())
}

#[test]
fn bind_only_to_the_login_compositor() {
    assert!(compositor_service(
        "0::/session.slice/workspace-compositor.service\n"
    ));
    assert!(!compositor_service("0::/app.slice/dev.scope\n"));
    assert!(!compositor_service(
        "0::/session.slice/other-workspace-compositor.service\n"
    ));
}

#[test]
fn input_arguments() {
    let parse = |command: &str, text: &[u8]| {
        let args: Vec<_> = command
            .split_whitespace()
            .map(std::ffi::OsString::from)
            .collect();
        gesture(&args, text)
    };
    let click = parse("click run handle 4 80 20 double --picture", b"").unwrap();
    assert!(click.picture && click.revision == 4);
    assert!(matches!(
        click.action,
        Gesture::Click {
            x: 80,
            y: 20,
            button: Button::Double
        }
    ));
    assert!(parse("click run handle 80 20", b"").is_err());
    assert!(parse("key run handle 4 Ctrl+L extra", b"").is_err());
    assert!(parse("type run handle 4 text", b"").is_err());
    assert!(parse("type run handle 4", &[b'a'; 4097]).is_err());
    assert!(parse("type run handle 4", &[0xff]).is_err());
    assert!(
        matches!(parse("type run handle 4",b"hi\n").unwrap().action,Gesture::Type(t) if t=="hi\n")
    );
}

#[test]
fn launch_replies() {
    let full = Screen::parse("/run/ws/wayland\nGPU=on\nDISPLAY=:62").unwrap();
    assert_eq!(
        (full.wayland, full.x11, full.gpu),
        ("/run/ws/wayland", Some(":62"), true)
    );
    let plain = Screen::parse("/run/ws/wayland\nGPU=off").unwrap();
    assert_eq!((plain.x11, plain.gpu), (None, false));
    assert!(Screen::parse("wayland-0\nGPU=on").is_none());
    assert!(Screen::parse("").is_none());
}

#[test]
fn hints_and_hidden_devices() {
    assert!(hint("org.freedesktop.DBus.Error.Failed: Locked").is_some());
    assert!(hint("org.freedesktop.DBus.Error.Failed: UserInControl").is_some());
    assert!(hint("org.freedesktop.DBus.Error.Failed: Busy").is_none());
    let args = without_card(&["/dev".as_ref(), "/dev/null".as_ref()]);
    let args: Vec<_> = args.iter().map(|a| a.to_str().unwrap()).collect();
    assert_eq!(
        args.join(" "),
        "--dev-bind / / --tmpfs /dev --dev-bind /dev/null /dev/null --"
    );
}
