//! Only a guard which changed false to true owns the restore. A persistent
//! marker survives the whole compositor unit being killed at logout.
use super::*;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;

const STATUS: &str = "org.a11y.Status";

fn marker() -> io::Result<PathBuf> {
    crate::live::state_file("restore-accessibility").ok_or(io::ErrorKind::NotFound.into())
}

fn mark(file: &Path) -> io::Result<()> {
    let dir = file.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(file)?
        .sync_all()?;
    File::open(dir)?.sync_all()
}

fn clear(file: &Path) -> io::Result<()> {
    fs::remove_file(file)?;
    File::open(file.parent().ok_or(io::ErrorKind::InvalidInput)?)?.sync_all()
}

fn lock() -> io::Result<File> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").ok_or(io::ErrorKind::NotFound)?;
    OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(PathBuf::from(runtime).join("workspace-access.lock"))
}

fn session() -> io::Result<PathBuf> {
    path(&std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default())
        .map_err(|_| io::ErrorKind::NotConnected.into())
}

// This launcher may expose only IsEnabled. A screen reader can also
// be switched on directly through the desktop's settings.
fn screen_reader() -> io::Result<bool> {
    use smithay::reexports::rustix::process::{pidfd_open, Pid, PidfdFlags};
    if !Path::new("/usr/share/glib-2.0/schemas/org.gnome.desktop.a11y.applications.gschema.xml")
        .exists()
    {
        return Ok(false);
    }
    let mut child = Command::new("/usr/bin/gsettings")
        .args([
            "get",
            "org.gnome.desktop.a11y.applications",
            "screen-reader-enabled",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let ready = pidfd_open(Pid::from_child(&child), PidfdFlags::empty()).is_ok_and(|pid| {
        let timeout = Duration::from_millis(300).try_into().ok();
        matches!(
            poll(&mut [PollFd::new(&pid, PollFlags::IN)], timeout.as_ref()),
            Ok(1)
        )
    });
    if !ready {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::ErrorKind::TimedOut.into());
    }
    let out = child.wait_with_output()?;
    match out.stdout.as_slice() {
        b"true\n" => Ok(true),
        b"false\n" => Ok(false),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

fn restore(file: &Path, bus: &Bus, id: &str) -> io::Result<()> {
    if !screen_reader()? {
        timed(500, enable(bus, id, false)).ok_or(io::ErrorKind::NotConnected)?;
    }
    clear(file)
}

pub(crate) fn recover() {
    // No bus traffic at login unless a previous guard left work behind.
    let _ = std::thread::Builder::new()
        .name("access-restore".into())
        .spawn(|| -> io::Result<()> {
            let file = marker()?;
            if file.try_exists()? {
                let lock = lock()?;
                if lock.try_lock().is_ok() && file.try_exists()? {
                    let (bus, id, _) =
                        timed(1200, launcher(&session()?)).ok_or(io::ErrorKind::NotConnected)?;
                    restore(&file, &bus, &id)?;
                }
            }
            Ok(())
        });
}

fn signals() -> io::Result<OwnedFd> {
    // SAFETY: called in the single-threaded guard before async-io starts.
    // The mask is initialized before use. signalfd returns a new descriptor.
    unsafe {
        let mut mask = std::mem::zeroed();
        libc::sigemptyset(&mut mask);
        for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            libc::sigaddset(&mut mask, sig);
        }
        if libc::sigprocmask(libc::SIG_BLOCK, &mask, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = libc::signalfd(-1, &mask, libc::SFD_CLOEXEC | libc::SFD_NONBLOCK);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(OwnedFd::from_raw_fd(fd))
    }
}

async fn changes(session: &Path, id: &str) -> Result<Bus> {
    let bus = Bus::connect(session).await?;
    let signal = format!("type='signal',sender='{id}',path='{BUS_PATH}',interface='{PROPS}',member='PropertiesChanged',arg0='{STATUS}'");
    bus.daemon::<()>("AddMatch", &signal).await?;
    // Setting true twice emits no change signal. Where the session bus
    // permits it, observe just writes to this one boolean as well.
    let set = format!("type='method_call',path='{BUS_PATH}',interface='{PROPS}',member='Set',arg0='{STATUS}',arg1='IsEnabled',eavesdrop='true'");
    let _ = bus.daemon::<()>("AddMatch", &set).await;
    Ok(bus)
}

fn user_choice(m: &Message, id: &str, own: &str) -> bool {
    let h = m.header();
    let sender = h.sender().map(|s| s.as_str());
    if sender.is_none()
        || sender == Some(own)
        || h.path().map(|p| p.as_str()) != Some(BUS_PATH)
        || h.interface().map(|p| p.as_str()) != Some(PROPS)
    {
        return false;
    }
    match (h.message_type(), h.member().map(|s| s.as_str())) {
        (Type::MethodCall, Some("Set"))
            if h.destination()
                .is_some_and(|p| p.as_str() == id || p.as_str() == LAUNCHER) =>
        {
            m.body()
                .deserialize::<(&str, &str, zbus::zvariant::Value)>()
                .is_ok_and(|(key, name, value)| {
                    key == STATUS && name == "IsEnabled" && bool::try_from(value).is_ok()
                })
        }
        (Type::Signal, Some("PropertiesChanged")) if sender == Some(id) => {
            type Changed<'a> = (
                &'a str,
                HashMap<&'a str, zbus::zvariant::Value<'a>>,
                Vec<&'a str>,
            );
            m.body()
                .deserialize::<Changed>()
                .is_ok_and(|(key, props, _)| {
                    key == STATUS
                        && props
                            .get("IsEnabled")
                            .is_some_and(|v| matches!(v, zbus::zvariant::Value::Bool(false)))
                })
        }
        _ => false,
    }
}

fn wait(input: &io::Stdin, stop: &OwnedFd, changes: Option<&Bus>, id: &str, own: &str) -> bool {
    loop {
        let mut fds = [
            PollFd::new(input, PollFlags::IN),
            PollFd::new(stop, PollFlags::IN),
            PollFd::new(input, PollFlags::IN),
        ];
        if let Some(bus) = changes {
            fds[2] = PollFd::new(&*bus.socket, PollFlags::IN)
        }
        if poll(&mut fds, None).is_err() {
            return false;
        }
        if let Some(bus) = changes.filter(|_| !fds[2].revents().is_empty()) {
            let Some(m) = timed(100, message(&bus.socket)) else {
                return false;
            };
            if user_choice(&m, id, own) {
                return true;
            }
            continue;
        }
        return false;
    }
}

pub fn desktop() -> io::Result<()> {
    let stop = signals()?;
    let input = io::stdin();
    let cred = smithay::reexports::rustix::net::sockopt::socket_peercred(&input)?;
    if cred.pid.as_raw_nonzero().get() as u32 != std::os::unix::process::parent_id() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let lock = lock()?;
    let started = Instant::now();
    while lock.try_lock().is_err() {
        if started.elapsed() >= Duration::from_millis(1200) || !alive(&input) || !alive(&stop) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let file = marker()?;
    let session = session()?;
    let (bus, id, socket) = timed(1200, launcher(&session)).ok_or(io::ErrorKind::NotConnected)?;
    if file.try_exists()? {
        restore(&file, &bus, &id)?
    }
    let enabled = timed(400, async {
        let value: zbus::zvariant::OwnedValue = bus
            .call(&id, BUS_PATH, PROPS, "Get", &(STATUS, "IsEnabled"))
            .await?;
        Ok(bool::try_from(value)?)
    })
    .ok_or(io::ErrorKind::NotConnected)?;
    let changes = if !enabled {
        let watch = timed(400, changes(&session, &id)).ok_or(io::ErrorKind::NotConnected)?;
        if !alive(&input) || !alive(&stop) {
            return Ok(());
        }
        mark(&file)?;
        timed(400, enable(&bus, &id, true)).ok_or(io::ErrorKind::NotConnected)?;
        Some(watch)
    } else {
        None
    };
    let path = socket.as_os_str().as_encoded_bytes();
    if path.len() < 108
        && !path.contains(&b'\n')
        && writeln!(io::stdout(), "{}", socket.display()).is_ok()
        && io::stdout().flush().is_ok()
        && wait(&input, &stop, changes.as_ref(), &id, &bus.name)
    {
        return clear(&file);
    }
    if !enabled {
        restore(&file, &bus, &id)?
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_different_writer_can_claim_the_setting() {
        let set = |sender: &'static str, property: &str| {
            Message::method_call(BUS_PATH, "Set")
                .unwrap()
                .destination(LAUNCHER)
                .unwrap()
                .sender(sender)
                .unwrap()
                .interface(PROPS)
                .unwrap()
                .build(&(STATUS, property, zbus::zvariant::Value::from(true)))
                .unwrap()
        };
        assert!(!user_choice(&set(":1.2", "IsEnabled"), ":1.1", ":1.2"));
        assert!(!user_choice(&set(":1.3", "Other"), ":1.1", ":1.2"));
        assert!(user_choice(&set(":1.3", "IsEnabled"), ":1.1", ":1.2"));
        for value in [true, false] {
            let change = Message::signal(BUS_PATH, PROPS, "PropertiesChanged")
                .unwrap()
                .sender(":1.1")
                .unwrap()
                .build(&(
                    STATUS,
                    HashMap::from([("IsEnabled", zbus::zvariant::Value::from(value))]),
                    Vec::<String>::new(),
                ))
                .unwrap();
            assert_eq!(user_choice(&change, ":1.1", ":1.2"), !value);
        }
    }
}
