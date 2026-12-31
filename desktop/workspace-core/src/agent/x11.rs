//! An X11 display for one run. Core holds both sockets from the start and only
//! starts the bridge when an X11 app connects, so runs without one pay nothing.
//! The bridge is a client of the run's screen. It never sees the desktop's.
use smithay::reexports::rustix::process::{
    pidfd_open, set_parent_process_death_signal, Pid, PidfdFlags, Signal,
};
use std::{
    fs, io,
    os::{
        fd::{AsRawFd, OwnedFd},
        linux::net::SocketAddrExt,
        unix::{
            fs::{FileTypeExt, MetadataExt, PermissionsExt},
            net::{SocketAddr, UnixListener},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

const DIR: &str = "/tmp/.X11-unix";
// The login uses 12. Display managers and nested servers count up from 0.
const NUMBERS: std::ops::Range<u32> = 40..104;
const MAX_STARTS: u32 = 5;

pub(super) struct Display {
    pub number: u32,
    // Same order as the bridge expects: libxcb tries the abstract one first.
    listeners: [UnixListener; 2],
    socket: (u64, u64),
    bridge: Option<(Child, OwnedFd)>,
    starts: u32,
}

fn find(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

/// The bridge program, if this computer has one that takes our sockets. Older
/// releases would bind the display themselves.
fn program() -> Option<&'static Path> {
    static PROGRAM: OnceLock<Option<PathBuf>> = OnceLock::new();
    PROGRAM
        .get_or_init(|| {
            find("Xwayland")?;
            let path = std::env::var_os("WORKSPACE_XWS_BIN")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| find("xwayland-satellite"))?;
            let fits = Command::new("timeout")
                .args(["--kill-after=2", "5"])
                .arg(&path)
                .args([":12", "--test-listenfd-support"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            fits.then_some(path)
        })
        .as_deref()
}

/// The directory every distribution creates: root owns it, and nobody can
/// replace another user's socket in it. One of our own is as good.
fn safe_directory() -> bool {
    let me = smithay::reexports::rustix::process::geteuid().as_raw();
    fs::symlink_metadata(DIR)
        .is_ok_and(|m| m.is_dir() && [0, me].contains(&m.uid()) && m.mode() & 0o1000 != 0)
}

/// An X server that was killed leaves its lock file. Like another X server
/// would, take one of our own away when its process is gone.
fn free_lock(number: u32) -> io::Result<()> {
    let path = format!("/tmp/.X{number}-lock");
    let Ok(meta) = fs::symlink_metadata(&path) else {
        return Ok(());
    };
    let taken = || io::Error::from(io::ErrorKind::AddrInUse);
    let me = smithay::reexports::rustix::process::geteuid().as_raw();
    if !meta.is_file() || meta.uid() != me || meta.len() > 32 {
        return Err(taken());
    }
    let pid = fs::read_to_string(&path)?.trim().parse::<i32>().ok();
    // Zero and below would name a group of processes.
    let pid = pid.filter(|pid| *pid > 0).and_then(Pid::from_raw);
    let pid = pid.ok_or_else(taken)?;
    match smithay::reexports::rustix::process::test_kill_process(pid) {
        Err(smithay::reexports::rustix::io::Errno::SRCH) => fs::remove_file(&path),
        _ => Err(taken()),
    }
}

impl Display {
    pub fn reserve() -> Option<Self> {
        program()?;
        if !safe_directory() {
            return None;
        }
        NUMBERS.into_iter().find_map(|n| Self::bind(n).ok())
    }

    fn bind(number: u32) -> io::Result<Self> {
        free_lock(number)?;
        let path = format!("{DIR}/X{number}");
        let abstract_ = UnixListener::bind_addr(&SocketAddr::from_abstract_name(&path)?)?;
        // Fails if anything has the name already. Never remove what is there.
        let listener = UnixListener::bind(&path)?;
        let meta = fs::symlink_metadata(&path)?;
        let display = Self {
            number,
            listeners: [abstract_, listener],
            socket: (meta.dev(), meta.ino()),
            bridge: None,
            starts: 0,
        };
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        Ok(display)
    }

    /// Whether an X11 app that starts now would get an answer.
    pub fn usable(&self) -> bool {
        self.bridge.is_some() || self.starts < MAX_STARTS
    }

    /// What to wait for: a first app, or the end of the bridge.
    pub fn watched(&self) -> Vec<&dyn AsFdRef> {
        match &self.bridge {
            Some((_, ended)) => vec![ended],
            None if self.starts >= MAX_STARTS => vec![],
            None => self.listeners.iter().map(|l| l as &dyn AsFdRef).collect(),
        }
    }

    /// Something in [`Self::watched`] happened.
    pub fn dispatch(&mut self, wayland: &Path, gpu: bool) {
        if self.bridge.is_some() {
            tracing::warn!(
                display = self.number,
                "The X11 bridge of an agent run ended"
            );
            self.end();
            return;
        }
        self.starts += 1;
        match self.start(wayland, gpu) {
            Ok(bridge) => self.bridge = Some(bridge),
            Err(error) => tracing::warn!(%error, "Could not start the X11 bridge of an agent run"),
        }
    }

    fn start(&self, wayland: &Path, gpu: bool) -> io::Result<(Child, OwnedFd)> {
        let program = program().ok_or(io::ErrorKind::NotFound)?;
        let parent = std::process::id();
        let mut command = Command::new(program);
        command
            .arg(format!(":{}", self.number))
            .args(["-listenfd", "3", "-listenfd", "4"])
            .env("WAYLAND_DISPLAY", wayland)
            .env_remove("WAYLAND_SOCKET")
            .env_remove("DISPLAY")
            .env_remove("XAUTHORITY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // The bridge starts Xwayland. End both together.
            .process_group(0);
        if !gpu {
            command.env("LIBGL_ALWAYS_SOFTWARE", "1");
        }
        crate::state::usual_memory_score(&mut command);
        // Free the numbers 3 and 4 first: one of the copies may have them.
        let fds = self.listeners.each_ref().map(|l| l.as_raw_fd());
        // SAFETY: the child only calls prctl, getppid, fcntl and dup2.
        unsafe {
            command.pre_exec(move || {
                set_parent_process_death_signal(Some(Signal::KILL))?;
                if std::os::unix::process::parent_id() != parent {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                let mut high = [0; 2];
                for (to, from) in high.iter_mut().zip(fds) {
                    *to = libc::fcntl(from, libc::F_DUPFD_CLOEXEC, 10);
                    if *to < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                for (to, from) in (3..).zip(high) {
                    if libc::dup2(from, to) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        match pidfd_open(Pid::from_child(&child), PidfdFlags::empty()) {
            Ok(ended) => Ok((child, ended)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error.into())
            }
        }
    }

    fn end(&mut self) {
        if let Some((mut child, _)) = self.bridge.take() {
            // Xwayland removes its lock file when it is asked to end. Not waited
            // for yet, so the number still belongs to our group.
            let group = -(child.id() as i32);
            // SAFETY: plain system calls.
            unsafe { libc::kill(group, libc::SIGTERM) };
            let lock = format!("/tmp/.X{}-lock", self.number);
            let until = Instant::now() + Duration::from_millis(300);
            while fs::symlink_metadata(&lock).is_ok() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            unsafe { libc::kill(group, libc::SIGKILL) };
            let _ = child.wait();
        }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.end();
        let path = format!("{DIR}/X{}", self.number);
        if fs::symlink_metadata(&path)
            .is_ok_and(|m| m.file_type().is_socket() && (m.dev(), m.ino()) == self.socket)
        {
            let _ = fs::remove_file(path);
        }
    }
}

/// Both kinds of descriptor in one list.
pub(super) trait AsFdRef {
    fn fd(&self) -> std::os::fd::BorrowedFd<'_>;
}
impl<T: std::os::fd::AsFd> AsFdRef for T {
    fn fd(&self) -> std::os::fd::BorrowedFd<'_> {
        self.as_fd()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_display_belongs_to_one_run() {
        if !safe_directory() {
            return;
        }
        let Some(first) = NUMBERS.into_iter().find_map(|n| Display::bind(n).ok()) else {
            return;
        };
        let path = format!("{DIR}/X{}", first.number);
        assert!(Display::bind(first.number).is_err());
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o700);
        assert_eq!(first.watched().len(), 2);
        drop(first);
        assert!(fs::symlink_metadata(&path).is_err());
    }
    #[test]
    fn a_lock_file_without_its_server_frees_the_number() {
        // Far from the numbers that servers use.
        let number = 9000 + std::process::id() % 900;
        let path = format!("/tmp/.X{number}-lock");
        assert!(free_lock(number).is_ok());
        fs::write(&path, format!("{:>10}\n", std::process::id())).unwrap();
        assert!(free_lock(number).is_err(), "its server runs");
        let mut gone = Command::new("true").spawn().unwrap();
        gone.wait().unwrap();
        fs::write(&path, format!("{:>10}\n", gone.id())).unwrap();
        assert!(free_lock(number).is_ok());
        assert!(fs::symlink_metadata(&path).is_err());
        for text in ["what", "0", "-1"] {
            fs::write(&path, text).unwrap();
            assert!(free_lock(number).is_err());
        }
        fs::remove_file(&path).unwrap();
    }
}
