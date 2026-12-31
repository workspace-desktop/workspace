//! The socket never enters control::serve. The worker owns the child until wait().
use calloop::channel::{self, Channel, SyncSender};
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::{net::UnixStream, process::CommandExt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc,
};
use std::time::{Duration, Instant};
use voice_protocol::{encode, Body, Decoder, Message, MAX_PENDING};

pub(super) fn path() -> Option<PathBuf> {
    let path = std::env::var_os("WORKSPACE_VOICE_BIN")
        .map(PathBuf::from)
        .or_else(|| {
            Some(
                std::env::current_exe()
                    .ok()?
                    .with_file_name("workspace-voice"),
            )
        })?;
    path.is_absolute().then_some(path)
}

pub(super) struct Peer(
    UnixStream,
    async_channel::Receiver<(u64, Instant)>,
    Arc<AtomicU32>,
);

impl Peer {
    pub fn spawn(
        path: PathBuf,
        service: bool,
        live: bool,
    ) -> io::Result<(Self, Channel<Delivery>, Option<UnixStream>)> {
        if !path.is_absolute() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (socket, child) = UnixStream::pair()?;
        socket.set_nonblocking(true)?;
        let reader = socket.try_clone()?;
        let (live_parent, live_child) = if live {
            let (parent, child) = UnixStream::pair()?;
            parent.set_nonblocking(true)?;
            // Keep the source above both destination descriptors across dup2.
            let child = std::os::fd::AsFd::as_fd(&child).try_clone_to_owned()?;
            (Some(parent), Some(child))
        } else {
            (None, None)
        };
        let (tx, rx) = channel::sync_channel(MAX_PENDING + 3);
        let (closed, receipt) = async_channel::bounded(1);
        let pid = Arc::new(AtomicU32::new(0));
        let child_pid = pid.clone();
        std::thread::Builder::new()
            .name("voice-control".into())
            .spawn(move || {
                let _ = run(
                    path, child, reader, &tx, service, live_child, closed, child_pid,
                );
                // Closed is delivered after reaping, even if the reply queue was full.
                drop(tx);
            })?;
        Ok((Self(socket, receipt, pid), rx, live_parent))
    }

    pub(super) fn pid(&self) -> Arc<AtomicU32> {
        self.2.clone()
    }

    pub(super) fn closed_by(&self, turn: u64, deadline: Instant) -> bool {
        self.1
            .try_recv()
            .is_ok_and(|(id, at)| id == turn && at <= deadline)
    }

    // There is no outbound backlog. Each command needs a reply before the
    // next stage. Stop and Cancel can always bypass pending progress reports.
    pub fn send(&mut self, message: &Message) -> Result<(), ()> {
        let bytes = encode(message).map_err(|_| ())?;
        self.0.write_all(&bytes).map_err(|_| ())
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        // Wake poll even when the child is stuck in a decoder.
        let _ = self.0.shutdown(Shutdown::Both);
    }
}

// Runs on the thread of one child and takes over everything that child owns.
#[allow(clippy::too_many_arguments)]
fn run(
    path: PathBuf,
    child: UnixStream,
    reader: UnixStream,
    tx: &SyncSender<Delivery>,
    service: bool,
    live: Option<std::os::fd::OwnedFd>,
    closed: async_channel::Sender<(u64, Instant)>,
    pid: Arc<AtomicU32>,
) -> io::Result<()> {
    let mut command = Command::new(path);
    command
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(if service {
            Stdio::inherit()
        } else {
            Stdio::null()
        });
    for name in [
        "HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
        "PIPEWIRE_RUNTIME_DIR",
        "PIPEWIRE_REMOTE",
    ] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    crate::state::deny_core_dumps(&mut command);
    crate::state::usual_memory_score(&mut command);
    crate::state::inherit_control_fd(&mut command, child.as_raw_fd());
    let live_fd = live.as_ref().map(AsRawFd::as_raw_fd);
    // SAFETY: the raw syscall takes only integers and touches only the
    // child's descriptor flags. The helper restores CLOEXEC on 3 after exec.
    unsafe {
        command.pre_exec(move || {
            if let Some(fd) = live_fd {
                if libc::dup2(fd, 4) < 0 || libc::fcntl(4, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if libc::syscall(
                libc::SYS_close_range,
                if live_fd.is_some() { 5u32 } else { 4u32 },
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut process = command.spawn()?;
    pid.store(process.id(), Ordering::Release);
    drop(child);
    receive(reader, tx, closed);
    // Retire the identity before wait can make this pid reusable.
    pid.store(0, Ordering::Release);
    // Allow a normal Quit to finish. Never block the compositor on a child.
    for _ in 0..10 {
        if let Ok(Some(_)) = process.try_wait() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let _ = process.kill();
    process.wait().map(|_| ())
}

pub(super) enum Delivery {
    Required(Message),
    Progress(async_channel::Receiver<Message>),
}

impl Delivery {
    pub fn take(self) -> Option<Message> {
        match self {
            Self::Required(message) => Some(message),
            Self::Progress(slot) => slot.try_recv().ok(),
        }
    }
}

type Slot = (
    async_channel::Sender<Message>,
    async_channel::Receiver<Message>,
);

/// One notification per unread kind. Never replace across a required
/// frame, in particular across Closed, Transcript or the end of a turn.
#[derive(Default)]
struct Pending([Option<Slot>; 3]);

impl Pending {
    fn send(&mut self, tx: &SyncSender<Delivery>, message: Message) -> Result<(), ()> {
        let index = match message.body {
            Body::Level { .. } => 0,
            Body::Partial { .. } => 1,
            Body::Text { .. } => 2,
            _ => {
                *self = Self::default();
                return tx.try_send(Delivery::Required(message)).map_err(|_| ());
            }
        };
        let (sender, receiver) = self.0[index].get_or_insert_with(|| async_channel::bounded(1));
        if sender.force_send(message).map_err(|_| ())?.is_none() {
            tx.try_send(Delivery::Progress(receiver.clone()))
                .map_err(|_| ())?;
        }
        Ok(())
    }
}

fn receive(
    mut socket: UnixStream,
    tx: &SyncSender<Delivery>,
    closed: async_channel::Sender<(u64, Instant)>,
) {
    let mut pending = Pending::default();
    let mut decoder = Decoder::default();
    let mut bytes = [0; 4096];
    let mut fd = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        match socket.read(&mut bytes) {
            Ok(0) => return,
            Ok(n) => {
                let mut input = &bytes[..n];
                while !input.is_empty() {
                    match decoder.decode(&mut input) {
                        Ok(Some(message)) => {
                            // The deadline timer and progress can both dispatch
                            // before this message. Keep the receipt on this peer.
                            if matches!(message.body, Body::Closed {}) {
                                let _ = closed.force_send((message.turn, Instant::now()));
                            }
                            if pending.send(tx, message).is_err() {
                                return;
                            }
                        }
                        Ok(None) => break,
                        Err(_) => return,
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                // SAFETY: fd is live for the duration of poll.
                if unsafe { libc::poll(&mut fd, 1, -1) } < 0
                    && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
                {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

#[test]
fn stalled_consumer_gets_latest_progress_before_required_messages() {
    let (tx, rx) = channel::sync_channel(MAX_PENDING + 3);
    let mut pending = Pending::default();
    let mut send = |body| pending.send(&tx, Message { turn: 1, body }).unwrap();
    send(Body::Live {});
    for value in 1..=100 {
        send(Body::Level { value });
        send(Body::Partial {
            revision: value.into(),
            text: value.to_string(),
        });
    }
    send(Body::Closed {});
    send(Body::Transcript {
        text: "question".into(),
        asked_ns: None,
        anyone: false,
    });
    for i in 1..=100 {
        send(Body::Text {
            text: i.to_string(),
        });
    }
    send(Body::Result(voice_protocol::Tool::Reply {
        text: "done".into(),
        mark: None,
    }));
    let next = || rx.try_recv().unwrap().take().unwrap().body;
    assert_eq!(next(), Body::Live {});
    assert_eq!(next(), Body::Level { value: 100 });
    assert!(matches!(next(), Body::Partial { revision: 100, .. }));
    assert_eq!(next(), Body::Closed {});
    assert!(matches!(next(), Body::Transcript { .. }));
    assert_eq!(next(), Body::Text { text: "100".into() });
    assert!(matches!(next(), Body::Result(_)));
    assert!(rx.try_recv().is_err());
}
