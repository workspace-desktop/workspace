//! The launcher, its daemon and the registry see only the private session
//! bus. Keep the broker in the Wayland worker's PID namespace so both see
//! the same kernel credentials for clients in separate app sandboxes.
use super::live::Scope;
use smithay::reexports::rustix::{
    event::{poll, PollFd, PollFlags},
    process::{pidfd_open, Pid, PidfdFlags},
};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};

/// Fedora and Debian, openSUSE, Arch.
const LAUNCHERS: [&str; 3] = [
    "/usr/libexec/at-spi-bus-launcher",
    "/usr/libexec/at-spi2/at-spi-bus-launcher",
    "/usr/lib/at-spi-bus-launcher",
];

pub(super) fn start(id: &str, dir: &Path) -> io::Result<UnixStream> {
    let launcher = LAUNCHERS
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .ok_or(io::ErrorKind::NotFound)?;
    let (parent, mut lifetime) = UnixStream::pair()?;
    let (mut owner, control) = UnixStream::pair()?;
    File::create_new(dir.join("access.conf"))?.write_all(include_bytes!("access.conf"))?;
    let uid = smithay::reexports::rustix::process::geteuid().as_raw();
    writeln!(
        File::create_new(dir.join("access.passwd"))?,
        "agent:x:{uid}:{uid}::/tmp:/bin/false"
    )?;
    let mut command = Scope::Access.command(id)?;
    command
        .args([
            "--die-with-parent",
            "--unshare-net",
            "--unshare-ipc",
            "--new-session",
            "--clearenv",
            "--size",
            "8388608",
            "--tmpfs",
            "/",
            // libdbus checks peer pidfds through /proc/self/fdinfo. Only the
            // trusted broker shares the worker's PID namespace.
            "--proc",
            "/proc",
            "--remount-ro",
            "/proc",
            "--ro-bind",
            "/usr",
            "/usr",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--symlink",
            // Arch has a link there, others have the loader in it.
            "usr/lib64",
            "/lib64",
            "--size",
            "8388608",
            "--tmpfs",
            "/tmp",
            "--dev-bind",
            "/dev/null",
            "/dev/null",
            "--dev-bind",
            "/dev/urandom",
            "/dev/urandom",
            "--perms",
            "0700",
            "--dir",
            "/run/app",
            "--setenv",
            "XDG_RUNTIME_DIR",
            "/run/app",
            "--setenv",
            "HOME",
            "/tmp",
            "--setenv",
            "PATH",
            "/usr/bin",
            "--setenv",
            "ATSPI_DBUS_IMPLEMENTATION",
            "dbus-daemon",
            "--setenv",
            "GSETTINGS_BACKEND",
            "memory",
            "--setenv",
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/run/app/bus",
            "--ro-bind",
        ])
        .arg(dir.join("bus"))
        .args(["/run/app/bus", "--bind"])
        .arg(dir.join("at-spi"))
        .args(["/run/app/at-spi", "--ro-bind"])
        .arg(dir.join("access.passwd"))
        .args(["/etc/passwd", "--ro-bind"])
        .arg(dir.join("access.conf"))
        .args([
            "/usr/share/defaults/at-spi2/accessibility.conf",
            "--chdir",
            "/tmp",
            "--",
            launcher,
            "--launch-immediately",
        ])
        .stdin(Stdio::null())
        .stdout(OwnedFd::from(control))
        .stderr(Stdio::null());
    crate::state::usual_memory_score(&mut command);
    std::thread::Builder::new()
        .name("live-a11y".into())
        .spawn(move || {
            let Ok(mut child) = command.spawn() else {
                return;
            };
            drop(command);
            if let Ok(pid) = pidfd_open(Pid::from_child(&child), PidfdFlags::empty()) {
                let mut fds = [
                    PollFd::new(&pid, PollFlags::IN),
                    PollFd::new(&lifetime, PollFlags::IN),
                ];
                let _ = poll(&mut fds, None);
            }
            let _ = child.kill();
            let _ = child.wait();
            let _ = lifetime.write_all(&[0]);
        })?;
    owner.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut ready = [0];
    owner.read_exact(&mut ready)?;
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) && crate::live::controls::alive(&parent) {
        if dir.join("at-spi/bus").exists() && crate::live::controls::bus::hidden_ready(dir) {
            return Ok(parent);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Err(io::ErrorKind::TimedOut.into())
}
