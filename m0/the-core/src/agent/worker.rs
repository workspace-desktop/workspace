use super::{
    same_user,
    scene::{Response, Scene},
    COMMAND_SIZE, DEADLINE, IDLE,
};
use smithay::reexports::{
    rustix::{
        event::{poll, PollFd, PollFlags, Timespec},
        fs::{fstat, mkdirat, open, openat, statat, unlinkat, AtFlags, Mode, OFlags},
        net::sockopt::socket_peercred,
    },
    wayland_server::{
        backend::{ClientData, ClientId, DisconnectReason},
        Display,
    },
};
use smithay::wayland::compositor::CompositorClientState;
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, OwnedFd},
        unix::net::{SocketAddr, UnixListener, UnixStream},
    },
    path::PathBuf,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

const MAX_CLIENTS: usize = 16;
fn interval(rate: u64) -> Result<Duration> {
    match rate {
        5 | 15 | 30 | 60 => Ok(Duration::from_nanos(1_000_000_000u64.div_ceil(rate))),
        _ => Err("Invalid frame rate".into()),
    }
}
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub(super) struct Directory {
    runtime: OwnedFd,
    name: String,
    fd: OwnedFd,
    pub path: PathBuf,
}

impl Directory {
    pub fn create(id: &str) -> io::Result<Self> {
        Self::open(id, true)
    }

    fn open(id: &str, create: bool) -> io::Result<Self> {
        let root = PathBuf::from(
            std::env::var_os("XDG_RUNTIME_DIR")
                .ok_or_else(|| io::Error::other("No runtime directory"))?,
        );
        if !root.is_absolute() || id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(io::Error::other("Invalid agent directory"));
        }
        let name = format!("ws-a-{id}");
        let path = root.join(&name);
        SocketAddr::from_pathname(path.join("wayland"))?;
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::RDONLY;
        let runtime = open(&root, flags, Mode::empty())?;
        let verify = |fd: &OwnedFd| -> io::Result<()> {
            let stat = fstat(fd)?;
            if !same_user(stat.st_uid) || stat.st_mode & 0o7777 != 0o700 {
                return Err(io::Error::other("Expected a private agent directory"));
            }
            Ok(())
        };
        verify(&runtime)?;
        let fd = if create {
            mkdirat(&runtime, &name, Mode::RWXU)?;
            openat(&runtime, &name, flags, Mode::empty())?
        } else {
            // The parent passed its pinned directory as the worker's cwd.
            open(".", flags, Mode::empty())?
        };
        verify(&fd)?;
        if !Self::matches(&runtime, &name, &fd) {
            return Err(io::Error::other("Agent directory changed"));
        }
        Ok(Self {
            runtime,
            name,
            fd,
            path,
        })
    }

    fn matches(runtime: &OwnedFd, name: &str, fd: &OwnedFd) -> bool {
        matches!((statat(runtime, name, AtFlags::SYMLINK_NOFOLLOW), fstat(fd)),
            (Ok(entry), Ok(dir)) if entry.st_dev == dir.st_dev && entry.st_ino == dir.st_ino)
    }

    pub fn cwd(&self) -> String {
        format!("/proc/self/fd/{}", self.fd.as_raw_fd())
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = unlinkat(&self.fd, "access.passwd", AtFlags::empty());
        let _ = unlinkat(&self.fd, "access.conf", AtFlags::empty());
        if let Ok(dir) = openat(
            &self.fd,
            "at-spi",
            OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::RDONLY,
            Mode::empty(),
        ) {
            let _ = unlinkat(&dir, "bus", AtFlags::empty());
            let _ = unlinkat(&self.fd, "at-spi", AtFlags::REMOVEDIR);
        }
        let _ = unlinkat(&self.fd, "web", AtFlags::empty());
        let _ = unlinkat(&self.fd, "browser.json", AtFlags::empty());
        let _ = unlinkat(&self.fd, "wayland", AtFlags::empty());
        let _ = unlinkat(&self.fd, "bus.conf", AtFlags::empty());
        let _ = unlinkat(&self.fd, "bus", AtFlags::empty());
        if Self::matches(&self.runtime, &self.name, &self.fd) {
            let _ = unlinkat(&self.runtime, &self.name, AtFlags::REMOVEDIR);
        }
    }
}

pub fn worker_main() -> Result<()> {
    let id = std::env::args().nth(2).ok_or("Missing run ID")?;
    run(id, IDLE)
}

pub(super) fn run(id: String, idle: Duration) -> Result<()> {
    let mut control = UnixStream::from(io::stdin().as_fd().try_clone_to_owned()?);
    let cred = socket_peercred(&control)?;
    if !same_user(cred.uid.as_raw())
        || cred.pid.as_raw_nonzero().get() != std::os::unix::process::parent_id() as i32
    {
        return Err("Missing parent channel".into());
    }
    control.set_read_timeout(Some(DEADLINE))?;
    control.set_write_timeout(Some(DEADLINE))?;
    let _directory = Directory::open(&id, false)?;
    use crate::cfgwatch::{AGENT_HEIGHT_MAX, AGENT_HEIGHT_MIN, AGENT_WIDTH_MAX, AGENT_WIDTH_MIN};
    let width: u32 = std::env::var("WORKSPACE_AGENT_WIDTH")?.parse()?;
    let height: u32 = std::env::var("WORKSPACE_AGENT_HEIGHT")?.parse()?;
    if !(AGENT_WIDTH_MIN..=AGENT_WIDTH_MAX).contains(&width)
        || !(AGENT_HEIGHT_MIN..=AGENT_HEIGHT_MAX).contains(&height)
    {
        return Err("Invalid virtual screen size".into());
    }
    let frame = interval(std::env::var("WORKSPACE_AGENT_FPS")?.parse()?)?;
    let display = Display::<Scene>::new()?;
    let card = std::env::var_os("WORKSPACE_AGENT_GPU").map(PathBuf::from);
    let scene = match Scene::new(
        &display.handle(),
        id,
        (width as i32, height as i32),
        card.as_deref(),
    ) {
        Ok(scene) => scene,
        Err(error) => {
            // Complete the startup exchange before closing the stream.
            let mut request = [0; COMMAND_SIZE];
            control.read_exact(&mut request)?;
            control.write_all(&request)?;
            control.write_all(&super::RENDERER_FAILURE.to_le_bytes())?;
            return Err(error);
        }
    };
    // This process only serves this run. Create both entries with mode 0600.
    smithay::reexports::rustix::process::umask(Mode::from_raw_mode(0o177));
    File::create_new("bus.conf")?.write_all(include_bytes!("bus.conf"))?;
    let listener = UnixListener::bind("wayland")?;
    listener.set_nonblocking(true)?;

    let result = serve(&mut control, idle, display, scene, listener, frame);
    // Stop closes the parent channel, including during a batch, picture or
    // reply. A hangup here is the same normal shutdown as EOF in the loop.
    if result.is_err() {
        let mut fds = [PollFd::new(&control, PollFlags::RDHUP)];
        if poll(&mut fds, Some(&Timespec::default())).is_ok()
            && fds[0]
                .revents()
                .intersects(PollFlags::HUP | PollFlags::RDHUP)
        {
            return Ok(());
        }
    }
    result
}

fn serve(
    control: &mut UnixStream,
    idle: Duration,
    mut display: Display<Scene>,
    mut scene: Scene,
    listener: UnixListener,
    mut frame: Duration,
) -> Result<()> {
    let clients = Arc::new(AtomicUsize::new(0));
    let mut paused = false;
    let mut last_call = Instant::now();
    let mut last_frame = None;
    let frames = super::inherited_datagram(super::FRAMES_FD)?;
    let mut token = 0u64;
    let mut credit = false;
    let mut next = Instant::now();
    scene.wire = super::inherited_datagram(super::USER_FD).ok().flatten();
    loop {
        if scene.kept_until().is_some_and(|at| at <= Instant::now()) {
            break;
        }
        // What the user has on the desktop goes on when the agent has to wait.
        let still = paused && !scene.any_out();
        let connected = clients.load(Ordering::Relaxed);
        let deadline = deadline(
            connected,
            last_call + idle,
            scene.pending && !still,
            last_frame.map_or(last_call, |last: Instant| last + frame),
        );
        let deadline = if credit && scene.dirty && !paused {
            Some(deadline.map_or(next, |d| d.min(next)))
        } else {
            deadline
        };
        let deadline = match scene.hold_deadline() {
            Some(at) => Some(deadline.map_or(at, |d| d.min(at))),
            None => deadline,
        };
        let deadline = match scene.kept_until() {
            Some(at) => Some(deadline.map_or(at, |d| d.min(at))),
            None => deadline,
        };
        let timeout = deadline
            .map(|t| Timespec::try_from(t.saturating_duration_since(Instant::now())))
            .transpose()?;
        let mut fds = vec![PollFd::new(&*control, PollFlags::IN)];
        if !still {
            fds.push(PollFd::new(&display, PollFlags::IN));
            fds.push(PollFd::new(&listener, PollFlags::IN));
            fds.extend(
                scene
                    .read_watch
                    .iter()
                    .map(|(_, pid)| PollFd::new(pid, PollFlags::IN)),
            );
        }
        let died = scene.read_watch.is_some() && !still;
        fds.extend(watched(&scene));
        match poll(&mut fds, timeout.as_ref()) {
            Err(smithay::reexports::rustix::io::Errno::INTR) => continue,
            result => {
                result?;
            }
        }
        let ready = |i: usize| fds.get(i).is_some_and(|fd| !fd.revents().is_empty());
        let (command, dispatch) = (ready(0), !still && ready(1));
        let (accept, died) = (!still && ready(2), died && ready(3));
        drop(fds);
        if died {
            scene.read_watch = None;
        }
        if connected == 0 && last_call.elapsed() >= idle {
            break;
        }
        let mut request = [0; COMMAND_SIZE];
        if command {
            if let Err(e) = control.read_exact(&mut request) {
                if e.kind() == io::ErrorKind::UnexpectedEof {
                    break;
                }
                return Err(e.into());
            }
            match request[0] {
                b'f' => frame = interval(u64::from_le_bytes(request[1..9].try_into()?))?,
                b'v' => {
                    let request = u64::from_le_bytes(request[1..9].try_into()?);
                    if token != request {
                        scene.release_live();
                        scene.dirty = true;
                        if matches!(request & 3, super::frames::FULL | super::frames::LIVE) {
                            next = Instant::now();
                        }
                    }
                    token = request;
                    credit = token & 3 != 0;
                }
                b'p' => {
                    scene.rest();
                    scene.release_live();
                    paused = true;
                    credit = false;
                }
                b'r' => paused = false,
                _ => last_call = Instant::now(),
            }
        }
        scene
            .fields
            .track(!paused && token & 3 == super::frames::LIVE);
        attend(&mut scene)?;
        if !still {
            if accept {
                for _ in 0..8 {
                    let (stream, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) => return Err(e.into()),
                    };
                    if clients.load(Ordering::Relaxed) < MAX_CLIENTS
                        && socket_peercred(&stream).is_ok_and(|c| same_user(c.uid.as_raw()))
                    {
                        let data = Arc::new(Peer {
                            compositor: Default::default(),
                            socket: crate::live::controls::PeerSocket::new(&stream),
                            clients: clients.clone(),
                        });
                        let _ = display.handle().insert_client(stream, data);
                    }
                }
            }
            if dispatch || command {
                display.dispatch_clients(&mut scene)?;
                scene.refresh();
                if connected > 0 && clients.load(Ordering::Relaxed) == 0 {
                    last_call = Instant::now();
                }
            }
            scene.tick_live();
            scene.desk_turn();
            if scene.pending && last_frame.is_none_or(|last| last.elapsed() >= frame) {
                scene.frame();
                last_frame = Some(Instant::now());
            }
            display.flush_clients()?;
        }
        if command {
            let handle = u64::from_le_bytes(request[1..9].try_into()?);
            let response = match request[0] {
                b'i' => {
                    let len = usize::try_from(handle)?;
                    if len > super::input::MAX_BYTES {
                        return Err("Invalid input size".into());
                    }
                    let mut bytes = zeroize::Zeroizing::new(vec![0; len]);
                    control.read_exact(&mut bytes)?;
                    let input = serde_json::from_slice(&bytes).map_err(|_| "Invalid input")?;
                    let reply = if paused {
                        Response::InputError("Cancelled")
                    } else {
                        perform(
                            control,
                            &mut display,
                            &mut scene,
                            input,
                            frame,
                            &mut last_frame,
                        )?
                    };
                    control.write_all(b".")?;
                    reply
                }
                b'?' => Response::Bytes(vec![1; usize::from(scene.accelerated())]),
                b's' if !paused => scene.capture(handle)?,
                b'w' if !paused => Response::Bytes(scene.windows()?),
                b'p' | b'r' | b'f' | b'v' => Response::Bytes(vec![]),
                _ => Response::InvalidWindow,
            };
            let captured = matches!(&response, Response::Bytes(b) if !b.is_empty())
                || matches!(
                    response,
                    Response::InputError("InputSentButPictureTooLarge")
                );
            control.write_all(&request)?;
            match response {
                Response::Bytes(bytes) => {
                    control.write_all(&u32::try_from(bytes.len())?.to_le_bytes())?;
                    control.write_all(&bytes)?;
                }
                Response::InputError(error) => {
                    let index = super::input::ERRORS
                        .iter()
                        .position(|&s| s == error)
                        .ok_or("Unknown input error")?;
                    control.write_all(&(super::input::ERROR_BASE + index as u32).to_le_bytes())?;
                }
                Response::InvalidWindow => control.write_all(&u32::MAX.to_le_bytes())?,
                Response::TooLarge => control.write_all(&super::TOO_LARGE.to_le_bytes())?,
            }
            if request[0] == b's' || (request[0] == b'i' && captured) {
                if token & 3 == 0 {
                    scene.rest();
                }
                trim_idle_heap();
            }
        }
        if paused || token & 3 != super::frames::LIVE {
            scene.read_watch = None;
        }
        if credit && !paused && scene.dirty && Instant::now() >= next {
            let mode = token & 3;
            let interval = if mode == super::frames::LIVE {
                Duration::from_nanos(1_000_000_000u64.div_ceil((token >> 59).clamp(1, 30)))
            } else if mode == super::frames::FULL {
                frame
            } else {
                Duration::from_millis(500)
            };
            next = Instant::now() + interval;
            let socket = frames.as_ref().ok_or("Missing frame channel")?;
            if mode == super::frames::LIVE {
                let (info, watch) = scene.live_info(token)?;
                super::frames::send_with_info(socket, token, scene.stream(token)?, &info, watch)?;
            } else {
                super::frames::send(socket, token, scene.stream(token)?)?;
            }
            scene.dirty = false;
            credit = false;
        }
    }
    Ok(())
}

fn perform(
    control: &mut UnixStream,
    display: &mut Display<Scene>,
    scene: &mut Scene,
    input: super::input::Input,
    frame: Duration,
    last_frame: &mut Option<Instant>,
) -> Result<Response> {
    let (handle, chords) = match scene.prepare(&input) {
        Ok(plan) => plan,
        Err(reason) => return Ok(Response::InputError(reason)),
    };
    // Apply changes that arrived while reading or preparing the request.
    display.dispatch_clients(scene)?;
    scene.refresh();
    let mut stamp = None;
    let batches = chords.len().max(1).div_ceil(super::input::BATCH);
    for n in 0..batches {
        if input.picture && n + 1 == batches {
            stamp = scene.stamp(handle);
        }
        // Ask Core again after preflight and between balanced batches. The
        // caller may have gone away or the session may have locked.
        control.write_all(b"?")?;
        let mut grant = [0];
        control.read_exact(&mut grant)?;
        if grant[0] != 1 {
            return Ok(Response::InputError(if n == 0 {
                "Cancelled"
            } else {
                "PartialInput"
            }));
        }
        let start = n * super::input::BATCH;
        let batch = &chords[start..chords.len().min(start + super::input::BATCH)];
        if let Err(reason) = scene.deliver(handle, &input, batch, n == 0) {
            return Ok(Response::InputError(if n == 0 {
                reason
            } else {
                "PartialInput"
            }));
        }
        display.flush_clients()?;
        if n + 1 < batches {
            // Give the client time to consume and react before the next batch.
            let until = Instant::now() + Duration::from_millis(3);
            while Instant::now() < until {
                pump(control, display, scene, frame, last_frame, until)?;
            }
        }
    }
    if !input.picture {
        return Ok(Response::Bytes(vec![]));
    }
    let start = Instant::now();
    let mut end = start + Duration::from_millis(300);
    // Browsers often draw hover feedback first. Collect the first few
    // commits together, but never wait for an animation to stop.
    let earliest = start + Duration::from_millis(50);
    while Instant::now() < end {
        pump(control, display, scene, frame, last_frame, end)?;
        if end != earliest && scene.stamp(handle) != stamp {
            end = earliest;
        }
    }
    Ok(match scene.capture(handle)? {
        Response::TooLarge => Response::InputError("InputSentButPictureTooLarge"),
        Response::InvalidWindow => Response::InputError("InputSentButWindowClosed"),
        reply => reply,
    })
}

/// What the user does, and the desktop's side of the windows they took out.
fn watched(scene: &Scene) -> impl Iterator<Item = PollFd<'_>> {
    let wire = scene.wire.as_ref().map(|s| s.as_fd());
    wire.into_iter()
        .chain(scene.desk_fd())
        .map(|fd| PollFd::from_borrowed_fd(fd, PollFlags::IN))
}

/// Does what the user asks for.
fn attend(scene: &mut Scene) -> Result<()> {
    let Some(wire) = scene.wire.take() else {
        return Ok(());
    };
    let mut buffer = vec![];
    let result = (|| {
        while let Some(act) = super::user::receive(&wire, &mut buffer)? {
            scene.act(act);
        }
        while let Some(note) = scene.user_note() {
            match super::user::send(&wire, &note) {
                Err(e) if e.kind() != io::ErrorKind::WouldBlock => return Err(e),
                _ => (),
            }
        }
        Ok(())
    })();
    scene.wire = Some(wire);
    Ok(result?)
}

fn pump(
    control: &UnixStream,
    display: &mut Display<Scene>,
    scene: &mut Scene,
    frame: Duration,
    last_frame: &mut Option<Instant>,
    end: Instant,
) -> Result<()> {
    let now = Instant::now();
    if scene.pending && last_frame.is_none_or(|last| last.elapsed() >= frame) {
        scene.frame();
        *last_frame = Some(now);
    }
    scene.desk_turn();
    display.flush_clients()?;
    let next = if scene.pending {
        last_frame.map_or(end, |last| end.min(last + frame))
    } else {
        end
    };
    let timeout = Timespec::try_from(next.saturating_duration_since(Instant::now()))?;
    let mut fds = vec![
        PollFd::new(control, PollFlags::IN),
        PollFd::new(&*display, PollFlags::IN),
    ];
    fds.extend(watched(scene));
    match poll(&mut fds, Some(&timeout)) {
        Err(smithay::reexports::rustix::io::Errno::INTR) => return Ok(()),
        result => {
            result?;
        }
    }
    if !fds[0].revents().is_empty() {
        return Err("Parent disconnected".into());
    }
    drop(fds);
    attend(scene)?;
    display.dispatch_clients(scene)?;
    scene.refresh();
    Ok(())
}

fn trim_idle_heap() {
    #[cfg(target_env = "gnu")]
    // SAFETY: malloc_trim(0) is a thread-safe glibc hint that returns free
    // pages above the top of the heap to the kernel after a capture reply.
    unsafe {
        libc::malloc_trim(0);
    }
}

pub(super) fn deadline(
    clients: usize,
    expiry: Instant,
    pending: bool,
    next: Instant,
) -> Option<Instant> {
    match (clients == 0, pending) {
        (true, true) => Some(expiry.min(next)),
        (true, false) => Some(expiry),
        (false, true) => Some(next),
        (false, false) => None,
    }
}

pub(super) struct Peer {
    pub socket: crate::live::controls::PeerSocket,
    pub compositor: CompositorClientState,
    clients: Arc<AtomicUsize>,
}
impl ClientData for Peer {
    fn initialized(&self, _: ClientId) {
        self.clients.fetch_add(1, Ordering::Relaxed);
    }
    fn disconnected(&self, _: ClientId, _: DisconnectReason) {
        self.clients.fetch_sub(1, Ordering::Relaxed);
    }
}
