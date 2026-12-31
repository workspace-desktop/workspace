//! One bus per run. It has no service directories and cannot activate host apps.
use super::{seal_bytes, transfer, worker::Directory, DEADLINE};
use smithay::reexports::rustix::{
    event::PollFlags,
    io::{fcntl_setfd, FdFlags},
    process::{pidfd_open, set_parent_process_death_signal, Pid, PidfdFlags, Signal},
};
use std::{
    io,
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    process::{Child, Command, Stdio},
    time::Instant,
};

pub(super) struct Bus(Child);

impl Bus {
    pub fn start(directory: &Directory) -> io::Result<(Self, OwnedFd)> {
        let (ready, writer) = UnixStream::pair()?;
        ready.set_nonblocking(true)?;
        let config = seal_bytes(include_bytes!("bus.conf"))?;
        let parent = std::process::id();
        let mut command = Command::new("dbus-daemon");
        command
            .arg(format!(
                "--config-file=/proc/self/fd/{}",
                config.as_raw_fd()
            ))
            .args(["--nofork", "--address=unix:path=bus", "--print-address=1"])
            .current_dir(directory.cwd())
            .env_clear()
            .stdin(Stdio::null())
            .stdout(OwnedFd::from(writer));
        crate::state::usual_memory_score(&mut command);
        // SAFETY: The child only calls prctl, getppid and fcntl. Let it inherit
        // the sealed config without changing the parent's descriptor flags.
        unsafe {
            command.pre_exec(move || {
                set_parent_process_death_signal(Some(Signal::KILL))?;
                if std::os::unix::process::parent_id() != parent {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                fcntl_setfd(&config, FdFlags::empty())?;
                Ok(())
            });
        }
        let bus = Self(command.spawn()?);
        drop(command);
        let pid = Pid::from_child(&bus.0);
        let watch = pidfd_open(pid, PidfdFlags::empty())?;
        let mut prefix = [0; b"unix:path=bus,".len()];
        transfer(
            &ready,
            Instant::now() + DEADLINE,
            &mut prefix,
            PollFlags::IN,
        )?;
        if &prefix != b"unix:path=bus," {
            return Err(io::Error::other("Unexpected private bus address"));
        }
        Ok((bus, watch))
    }
}

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
