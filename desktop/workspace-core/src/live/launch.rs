//! An app in a hidden run must not forward a link to the user's existing
//! browser. Each launch gets a fresh home. All sockets belong to the run.
use super::*;
use crate::{agent::web, appsearch, voice::tools};
use std::{
    io::Read,
    net::ToSocketAddrs,
    os::fd::OwnedFd,
    process::{Command, Stdio},
};

pub(super) fn app(name: &str) -> Result<appsearch::AppEntry, Outcome> {
    let entries = appsearch::all_entries();
    let app = tools::resolve_app(&entries, name).map_err(|_| Outcome::NotAllowed)?;
    if !eyes::allowed(&app.name, &app.path.to_string_lossy())
        || !eyes::allowed(&app.name_c, &app.exec)
    {
        return Err(Outcome::NotAllowed);
    }
    Ok(app.clone())
}

// Only these fixed binaries can run offline. Never interpret a desktop
// entry's Exec line or forward arbitrary arguments into the sandbox.
fn offline_app(step: &Step) -> Option<&'static str> {
    let Step::OpenApp { name } = step else {
        return None;
    };
    match name.to_ascii_lowercase().as_str() {
        "calculator" | "gnome-calculator" | "org.gnome.calculator" | "taschenrechner" => {
            Some("/usr/bin/gnome-calculator")
        }
        "gedit" | "org.gnome.gedit" | "text editor" | "texteditor" => Some("/usr/bin/gedit"),
        _ => None,
    }
}

fn sandbox(run: &str, root: &std::path::Path, browser: bool) -> Result<Command, Outcome> {
    if run.len() != 32 || !run.bytes().all(|b| b.is_ascii_hexdigit()) || !root.is_absolute() {
        return Err(Outcome::NotAllowed);
    }
    let dir = root.join(format!("ws-a-{run}"));
    let mut cmd = Command::new("/usr/bin/bwrap");
    cmd.args([
        "--die-with-parent",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-net",
        "--new-session",
        "--clearenv",
        "--size",
        "8388608",
        "--tmpfs",
        "/",
        "--ro-bind",
        "/usr",
        "/usr",
        "--proc",
        "/proc",
        "--size",
        "1048576",
        "--tmpfs",
        "/dev",
        "--size",
        "134217728",
        "--tmpfs",
        "/dev/shm",
        "--size",
        "134217728",
        "--tmpfs",
        "/tmp",
        "--perms",
        "0700",
        "--dir",
        "/run/app",
        "--size",
        "268435456",
        "--tmpfs",
        "/home/app",
        "--chdir",
        "/home/app",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
        "--setenv",
        "HOME",
        "/home/app",
        "--setenv",
        "XDG_RUNTIME_DIR",
        "/run/app",
        "--setenv",
        "LANG",
        "C.UTF-8",
        "--setenv",
        "WAYLAND_DISPLAY",
        "/run/app/wayland",
        "--setenv",
        "DBUS_SESSION_BUS_ADDRESS",
        "unix:path=/run/app/bus",
        "--setenv",
        "GDK_BACKEND",
        "wayland",
        "--setenv",
        "QT_QPA_PLATFORM",
        "wayland",
        "--setenv",
        "GSK_RENDERER",
        "cairo",
        "--setenv",
        "MOZ_ENABLE_WAYLAND",
        "1",
        "--setenv",
        "LIBGL_ALWAYS_SOFTWARE",
        "1",
    ]);
    // Bubblewrap's --dev creates an unrestricted tmpfs. The apps need
    // these character devices and shared memory, but no terminal or GPU.
    for device in [
        "/dev/null",
        "/dev/zero",
        "/dev/full",
        "/dev/random",
        "/dev/urandom",
    ] {
        cmd.args(["--dev-bind", device, device]);
    }
    // GTK's image loader starts its own bubblewrap, which expects this
    // path to exist. Do not expose a controlling terminal to either app.
    cmd.args(["--dev-bind", "/dev/null", "/dev/tty"]);
    cmd.args([
        "--symlink",
        "/proc/self/fd",
        "/dev/fd",
        "--remount-ro",
        "/dev",
    ]);
    for path in [
        "/bin",
        "/lib",
        "/lib64",
        "/etc/fonts",
        "/etc/ld.so.cache",
        "/etc/ssl/certs",
        "/etc/ca-certificates",
        // The start script of openSUSE's Firefox reads it.
        "/etc/os-release",
    ] {
        cmd.args(["--ro-bind-try", path, path]);
    }
    cmd.arg("--ro-bind")
        .arg(dir.join("wayland"))
        .arg("/run/app/wayland");
    // The launcher adds its socket after the first control request.
    cmd.arg("--ro-bind")
        .arg(dir.join("at-spi"))
        .arg("/run/app/at-spi");
    if !browser {
        cmd.args([
            "--setenv",
            "AT_SPI_BUS_ADDRESS",
            "unix:path=/run/app/at-spi/bus",
        ]);
    } else {
        for socket in ["bus", "web"] {
            cmd.arg("--ro-bind")
                .arg(dir.join(socket))
                .arg(format!("/run/app/{socket}"));
        }
        cmd.args(["--size", "1048576", "--tmpfs", "/etc/firefox", "--ro-bind"])
            .arg(dir.join("browser.json"))
            .args([
                "/etc/firefox/policies/policies.json",
                "--remount-ro",
                "/etc/firefox",
            ]);
    }
    cmd.arg("--");
    Ok(cmd)
}

impl Session {
    pub(super) fn memory_alert(
        &mut self,
        core: &WorkspaceCore,
    ) -> Result<calloop::ping::Ping, Outcome> {
        if let Some((ping, _)) = &self.memory {
            return Ok(ping.clone());
        }
        let (ping, source) = calloop::ping::make_ping().map_err(|_| Outcome::Failed)?;
        let token = core
            .loop_handle
            .insert_source(source, |_, _, data| {
                if let Some(s) = &mut data.state.live.session {
                    s.memory_until = Some(Instant::now() + Duration::from_secs(8));
                    data.state.queue_redraw();
                }
            })
            .map_err(|_| Outcome::Failed)?;
        self.memory = Some((ping.clone(), token));
        Ok(ping)
    }
}

// Read only this launch's cgroup. The test manager and older kernels may
// provide no such file. A signal alone cannot tell us why an app died.
fn memory_events(pid: u32, run: &str) -> Option<std::fs::File> {
    let membership = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let path = membership
        .lines()
        .find_map(|line| line.strip_prefix("0::/"))?;
    let dir = std::path::Path::new(path);
    if !dir.file_name()?.to_str()?.ends_with(".scope")
        || dir.parent()?.file_name()?.to_str()? != crate::agent::app_slice(run)
    {
        return None;
    }
    std::fs::File::open(
        std::path::Path::new("/sys/fs/cgroup")
            .join(dir)
            .join("memory.events"),
    )
    .ok()
}

fn killed(file: &mut std::fs::File) -> Option<bool> {
    use std::io::Seek;
    file.rewind().ok()?;
    let mut text = String::new();
    file.take(4096).read_to_string(&mut text).ok()?;
    Some(
        text.lines()
            .find_map(|line| line.strip_prefix("oom_kill "))?
            .parse::<u64>()
            .ok()?
            > 0,
    )
}

pub(super) fn hidden(
    core: &WorkspaceCore,
    run: &str,
    step: &Step,
    alert: calloop::ping::Ping,
) -> Result<async_channel::Receiver<crate::agent::Reply>, Outcome> {
    let root = std::env::var_os("XDG_RUNTIME_DIR").ok_or(Outcome::Failed)?;
    let offline = offline_app(step);
    let mut cmd = sandbox(run, root.as_ref(), offline.is_none())?;
    let host = if let Some(exe) = offline {
        cmd.arg(exe);
        None
    } else {
        configure(&mut cmd, step)?
    };
    let (tx, rx) = async_channel::bounded(1);
    let dir = std::path::Path::new(&root).join(format!("ws-a-{run}"));
    let (guard, proxy) = core
        .shared
        .agents
        .live_lifetime(run)
        .ok_or(Outcome::NotAllowed)?;
    let manager = core.shared.agents.clone();
    let run = run.to_owned();
    std::thread::Builder::new()
        .name("live-app".into())
        .spawn(move || {
            use smithay::reexports::rustix::{
                event::{poll, PollFd, PollFlags},
                process::{pidfd_open, Pid, PidfdFlags},
            };
            // Check every DNS answer away from the compositor. Cancelling
            // the task drops the receiver, including during resolution.
            if let Some(host) = host {
                let allowed = (host.as_str(), 0).to_socket_addrs().is_ok_and(|mut addrs| {
                    addrs.next().is_some_and(|a| web::public(a.ip()))
                        && addrs.all(|a| web::public(a.ip()))
                });
                if !allowed {
                    let _ = tx.try_send(Err("PrivateAddress"));
                    return;
                }
            }
            if tx.is_closed() {
                return;
            }
            if !manager.prepare_live_launch(&run) || tx.is_closed() {
                let _ = tx.try_send(Err("Unavailable"));
                return;
            }
            if proxy.upgrade().is_none()
                || std::fs::create_dir(dir.join("at-spi"))
                    .is_err_and(|e| e.kind() != std::io::ErrorKind::AlreadyExists)
            {
                let _ = tx.try_send(Err("Unavailable"));
                return;
            }
            // An app joins the accessibility bus as it starts. If that bus comes
            // up after its window, a browser needs seconds to join, and Core
            // gives up on its page before that.
            let ready = std::thread::scope(|s| {
                let access = || {
                    if let Some(p) = proxy.upgrade() {
                        p.access(&run, &dir);
                    }
                };
                let name = "live-access".into();
                let _ = std::thread::Builder::new()
                    .name(name)
                    .spawn_scoped(s, access);
                match offline {
                    Some(exe) => std::path::Path::new(exe).is_file(),
                    None => proxy.upgrade().is_some_and(|p| p.ready(&run, &dir)),
                }
            });
            if !ready {
                let _ = tx.try_send(Err("Unavailable"));
                return;
            }
            if tx.is_closed() {
                return;
            }
            let Ok(mut child) = scoped_app(&run, cmd, offline.is_none()) else {
                let _ = tx.try_send(Err("Unavailable"));
                return;
            };
            let _ = tx.try_send(Ok(crate::agent::Payload::Bytes(vec![])));
            if let Ok(pid) = pidfd_open(Pid::from_child(&child), PidfdFlags::empty()) {
                // memory.events wakes poll on changes, including when a
                // Firefox content process dies but the browser survives.
                let mut events = memory_events(child.id(), &run);
                loop {
                    if let Some(file) = &mut events {
                        match killed(file) {
                            Some(false) => {}
                            Some(true) => {
                                alert.ping();
                                events = None;
                            }
                            None => events = None,
                        }
                    }
                    let mut fds = [
                        PollFd::new(&pid, PollFlags::IN),
                        PollFd::new(&guard, PollFlags::IN),
                        PollFd::new(&pid, PollFlags::IN),
                    ];
                    let count = if let Some(file) = &events {
                        fds[2] = PollFd::new(file, PollFlags::PRI);
                        3
                    } else {
                        2
                    };
                    if poll(&mut fds[..count], None).is_err() || !fds[1].revents().is_empty() {
                        break;
                    }
                    if !fds[0].revents().is_empty() {
                        if events.as_mut().and_then(killed) == Some(true) {
                            alert.ping();
                        }
                        let _ = child.wait();
                        return;
                    }
                    if !fds[2].revents().contains(PollFlags::PRI) {
                        events = None;
                    }
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        })
        .map(|_| rx)
        .map_err(|_| Outcome::Failed)
}

fn scoped_app(run: &str, sandbox: Command, browser: bool) -> std::io::Result<std::process::Child> {
    let (mut owner, ready) = UnixStream::pair()?;
    owner.set_read_timeout(Some(Duration::from_secs(5)))?;
    use crate::agent::live::Scope;
    let role = if browser { Scope::Browser } else { Scope::App };
    let mut child = role
        .command(run)?
        .args(sandbox.get_args())
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(ready))
        .stderr(Stdio::null())
        .spawn()?;
    let mut ack = [0];
    if owner.read_exact(&mut ack).is_ok() && ack == [1] {
        return Ok(child);
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(std::io::Error::other("Could not start the app scope"))
}

fn configure(cmd: &mut Command, step: &Step) -> Result<Option<String>, Outcome> {
    cmd.args(["/usr/bin/firefox", "--no-remote", "--profile", "/home/app"]);
    match step {
        Step::OpenApp { name }
            if [
                "firefox",
                "firefox web browser",
                "browser",
                "web browser",
                "org.mozilla.firefox",
            ]
            .iter()
            .any(|id| name.eq_ignore_ascii_case(id)) =>
        {
            Ok(None)
        }
        Step::OpenLink { url } if step.valid() && !url.contains(char::is_whitespace) => {
            let (_, rest) = url.split_once("://").ok_or(Outcome::NotAllowed)?;
            let authority = rest
                .split(['/', '?', '#'])
                .next()
                .ok_or(Outcome::NotAllowed)?;
            let host = match authority.split_once(':') {
                Some((host, port)) if port.parse::<u16>().is_ok() => host,
                Some(_) => return Err(Outcome::NotAllowed),
                None => authority,
            }
            .to_ascii_lowercase();
            if !web::valid_host(&host) {
                return Err(Outcome::NotAllowed);
            }
            cmd.arg(url);
            Ok(Some(host))
        }
        _ => Err(Outcome::NotAllowed),
    }
}

pub(super) fn open_link(core: &mut WorkspaceCore, url: &str) -> Result<(), Outcome> {
    let launched = core.note_own_launch();
    let socket = core.socket_name.clone();
    let argv = ["/usr/bin/xdg-open".into(), url.to_owned()];
    std::thread::Builder::new()
        .name("live-launch".into())
        .spawn(move || {
            appsearch::spawn_app("Open link", &argv, None, &socket, &[], &mut |pid| {
                appsearch::note_launched(&launched, pid);
            });
        })
        .map(|_| ())
        .map_err(|_| Outcome::Failed)
}

#[test]
fn private_launch_has_only_the_granted_sockets() {
    let run = "0123456789abcdef0123456789abcdef";
    let root = std::path::Path::new("/run/user/1000");
    assert!(sandbox("../../", root, true).is_err());
    let cmd = sandbox(run, root, true).unwrap();
    let args: Vec<_> = cmd.get_args().map(|s| s.to_string_lossy()).collect();
    assert!(args.contains(&"--clearenv".into()));
    assert!(args.contains(&"--unshare-net".into()));
    assert!(args.contains(&"/run/app/web".into()));
    assert!(args.contains(&"/etc/firefox/policies/policies.json".into()));
    assert_eq!(
        args.iter().filter(|s| s.starts_with("/run/user")).count(),
        5
    );
    for name in ["at-spi", "bus", "wayland", "web", "browser.json"] {
        assert!(args.contains(&format!("/run/user/1000/ws-a-{run}/{name}").into()));
    }
}

#[test]
fn offline_apps_get_only_wayland_and_private_controls() {
    let cmd = sandbox(
        "0123456789abcdef0123456789abcdef",
        std::path::Path::new("/run/user/1000"),
        false,
    )
    .unwrap();
    let args: Vec<_> = cmd.get_args().map(|s| s.to_string_lossy()).collect();
    assert!(args.contains(&"--unshare-net".into()));
    assert!(args.contains(&"/run/app/wayland".into()));
    assert!(!args.iter().any(|arg| arg.contains("firefox")
        || arg.ends_with("/web")
        || arg.as_ref() == "/run/app/bus"));
    assert_eq!(
        args.iter().filter(|s| s.starts_with("/run/user")).count(),
        2
    );
    assert!(args.contains(&"/run/app/at-spi".into()));
    for (name, exe) in [
        ("Calculator", "/usr/bin/gnome-calculator"),
        ("gedit", "/usr/bin/gedit"),
    ] {
        assert_eq!(offline_app(&Step::OpenApp { name: name.into() }), Some(exe));
    }
}

#[test]
fn hidden_launch_rejects_unknown_apps_and_private_links() {
    let mut cmd = Command::new("bwrap");
    for url in [
        "http://localhost/",
        "https://127.0.0.1",
        "http://127.1",
        "http://0x7f000001",
        "http://[::1]",
        "http://[::ffff:192.168.1.1]/",
        "http://10.2.3.4:90/",
        "http://192.168.1.2",
        "https://169.254.169.254/",
        "https://public.example@127.0.0.1",
        "http://router.local/",
    ] {
        assert_eq!(
            configure(&mut cmd, &Step::OpenLink { url: url.into() }),
            Err(Outcome::NotAllowed),
            "{url}"
        );
    }
    for name in [
        "Terminal",
        "Konsole",
        "org.gnome.Console",
        "Firefox --new-tab",
        "Files",
        "gedit --help",
    ] {
        assert_eq!(offline_app(&Step::OpenApp { name: name.into() }), None);
        assert_eq!(
            configure(&mut cmd, &Step::OpenApp { name: name.into() }),
            Err(Outcome::NotAllowed)
        );
    }
    configure(
        &mut cmd,
        &Step::OpenApp {
            name: "Firefox".into(),
        },
    )
    .unwrap();
    assert_eq!(cmd.get_args().next().unwrap(), "/usr/bin/firefox");
    configure(
        &mut Command::new("bwrap"),
        &Step::OpenLink {
            url: "https://example.org/a".into(),
        },
    )
    .unwrap();
}

#[test]
fn live_sandbox_caps_each_writable_mount() {
    let run = "0123456789abcdef0123456789abcdef";
    let cmd = sandbox(run, std::path::Path::new("/run/user/1000"), true).unwrap();
    let args: Vec<_> = cmd.get_args().map(|s| s.to_string_lossy()).collect();
    assert!(args
        .windows(3)
        .any(|a| a == ["--dev-bind", "/dev/null", "/dev/tty"]));
    assert!(!args.iter().any(|arg| arg == "--dev"));
    for dest in ["/", "/dev", "/dev/shm", "/tmp", "/home/app", "/etc/firefox"] {
        assert!(
            args.windows(4).any(|a| a[0] == "--size"
                && a[1].parse::<usize>().is_ok_and(|v| v > 0)
                && a[2] == "--tmpfs"
                && a[3] == dest),
            "{dest}"
        );
    }
}

#[test]
fn pressure_is_not_an_out_of_memory_kill() {
    for (count, expected) in [(0, false), (1, true)] {
        let text = format!("low 12\nhigh 66\nmax 15\noom 1\noom_kill {count}\noom_group_kill 0\n");
        let mut file = std::fs::File::from(crate::agent::seal_bytes(text.as_bytes()).unwrap());
        assert_eq!(killed(&mut file), Some(expected));
    }
}
