//! One session-bus endpoint for all runs. Only the worker owns Wayland objects.
mod access;
mod frames;
pub(crate) mod games;
pub mod input;
pub(crate) mod live;
pub(crate) use frames::{Frame, Screen};
mod private_bus;
mod scene;
pub(crate) use scene::TAG;
mod systemd;
pub(crate) mod user;
pub(crate) mod web;
mod worker;
mod x11;
pub use crate::live::controls::bus::desktop as access_main;
pub use web::proxy_main;

use crate::cfgwatch::{AgentUnwatchedFps, AgentWorkspacesCfg};
use smithay::reexports::rustix::{
    event::{poll, PollFd, PollFlags, Timespec},
    fs::{fcntl_add_seals, memfd_create, MemfdFlags, SealFlags},
};
use std::{
    collections::{BTreeMap, VecDeque},
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::{
            net::{UnixDatagram, UnixStream},
            process::CommandExt,
        },
    },
    process::Command,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Condvar, Mutex,
    },
    time::{Duration, Instant},
};
use zbus::fdo;

pub use worker::worker_main;

pub const PATH: &str = "/org/workspacedesktop/AgentWorkspaces";
pub const INTERFACE: &str = "org.workspacedesktop.AgentWorkspaces1";
const FRAMES_FD: &str = "WORKSPACE_AGENT_FRAMES";
const USER_FD: &str = "WORKSPACE_AGENT_USER";
const IDLE: Duration = Duration::from_secs(30 * 60);
const DEADLINE: Duration = Duration::from_secs(5);
const RENDERER_FAILURE: u32 = u32::MAX - 1;
const TOO_LARGE: u32 = u32::MAX - 2;
const CAPTURE_BUDGET: u64 = 128 * 1024 * 1024;
const MAX_REPLY: usize = 10 * 1024 * 1024;
const PNG_HEAD: &[u8; 16] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
const PNG_TAIL: &[u8; 12] = b"\0\0\0\0IEND\xae\x42\x60\x82";
const STREAM_CHUNK: usize = 32 * 1024;

#[derive(Debug)]
pub(crate) enum Payload {
    Bytes(Vec<u8>),
    Sealed(OwnedFd),
}

impl Payload {
    fn into_sealed_fd(self) -> io::Result<OwnedFd> {
        match self {
            Self::Bytes(bytes) => seal_bytes(&bytes),
            Self::Sealed(fd) => Ok(fd),
        }
    }

    #[cfg(test)]
    fn into_bytes(self) -> io::Result<Vec<u8>> {
        match self {
            Self::Bytes(bytes) => Ok(bytes),
            Self::Sealed(fd) => {
                let mut bytes = Vec::new();
                File::from(fd).read_to_end(&mut bytes)?;
                Ok(bytes)
            }
        }
    }
}

pub(crate) type Reply = Result<Payload, &'static str>;

fn same_user(uid: u32) -> bool {
    uid == smithay::reexports::rustix::process::geteuid().as_raw()
}

const SLICE_PREFIX: &str = "workspaceagent";

pub fn app_slice(id: &str) -> String {
    format!("{SLICE_PREFIX}{id}.slice")
}

pub(crate) struct Service(pub Arc<Manager>, pub async_channel::Receiver<()>);

/// Marks a sweep that could not list units although a user manager may run.
const UNSCANNED: &str = "";

/// Stops agent slices a previous Core left behind. Slices that do not stop
/// stay on record, and new runs wait until a later sweep retires them.
pub(crate) fn cleanup_leftovers(manager: &Manager) {
    let failed: Vec<String> = match systemd::leftovers() {
        Ok(slices) => slices
            .into_iter()
            .filter(|slice| {
                // Voice works before the first sweep. Its runs are not left over.
                let runs = &manager.slot.lock().unwrap().runs;
                !runs.keys().any(|id| app_slice(id) == *slice)
            })
            .filter(|slice| match systemd::stop(slice) {
                Ok(()) => false,
                Err(error) => {
                    tracing::warn!(%error, %slice, "Could not stop a previous agent run");
                    true
                }
            })
            .collect(),
        Err(error) => {
            tracing::warn!(%error, "Could not list previous agent runs");
            // Without a user manager there are no agent slices to wait for.
            // Any other failure keeps what is known and closes admission
            // until a sweep succeeds.
            if !manager_absent(&error) {
                let mut slot = manager.slot.lock().unwrap();
                if slot.leftovers.is_empty() {
                    slot.leftovers.push(UNSCANNED.into());
                }
            }
            return;
        }
    };
    let previous = std::mem::replace(&mut manager.slot.lock().unwrap().leftovers, failed);
    drop(previous);
}

/// True when the bus says no systemd user manager runs. A transport error
/// proves nothing, so it keeps admission closed like a timeout.
fn manager_absent(error: &zbus::Error) -> bool {
    matches!(
        error,
        zbus::Error::FDO(error) if matches!(
            **error,
            fdo::Error::ServiceUnknown(_) | fdo::Error::NameHasNoOwner(_)
        )
    )
}

async fn verify_user(
    header: zbus::message::Header<'_>,
    conn: &zbus::Connection,
) -> fdo::Result<()> {
    let denied = || fdo::Error::AccessDenied("Agent runs require the session UID".into());
    let sender = header.sender().ok_or_else(denied)?;
    let uid = fdo::DBusProxy::new(conn)
        .await?
        .get_connection_unix_user(sender.to_owned().into())
        .await?;
    if !same_user(uid) {
        return Err(denied());
    }
    Ok(())
}

impl Service {
    /// Voice's own runs belong to the shell. The user watches and stops them from the
    /// bar. An agent that asks for one hears the same as for a run that is not there.
    async fn verify(
        &self,
        id: &str,
        header: &zbus::message::Header<'_>,
        conn: &zbus::Connection,
    ) -> fdo::Result<()> {
        verify_user(header.clone(), conn).await?;
        if self.0.private(id) && crate::bus::authorize_component(header, conn).await.is_err() {
            return Err(fdo::Error::Failed("UnknownRun".into()));
        }
        Ok(())
    }
}

#[zbus::interface(name = "org.workspacedesktop.AgentWorkspaces1")]
impl Service {
    #[zbus(signal)]
    pub(crate) async fn changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
    ) -> zbus::Result<()>;

    async fn input(
        &self,
        id: &str,
        len: u32,
        socket: zbus::OwnedFd,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> fdo::Result<zbus::OwnedFd> {
        self.verify(id, &header, conn).await?;
        let error = |e: &str| fdo::Error::Failed(e.into());
        let request = input::Request::receive(&self.0, id, socket.into(), len).map_err(error)?;
        self.0
            .request_inner("input", id, "", Some(Arc::new(request)), |payload| {
                payload
                    .into_sealed_fd()
                    .map(Into::into)
                    .map_err(|_| "Unavailable")
            })
            .await
            .map_err(error)
    }

    async fn request(
        &self,
        action: &str,
        id: &str,
        window: &str,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] conn: &zbus::Connection,
    ) -> fdo::Result<zbus::OwnedFd> {
        self.verify(id, &header, conn).await?;
        let error = |e: &str| fdo::Error::Failed(e.into());
        let local = match action {
            "subscribe" => Some(self.0.subscribe(id, window)),
            "preview" => Some(self.0.preview(id)),
            // Every run, also Voice's own.
            "status" => {
                crate::bus::authorize_component(&header, conn).await?;
                Some(self.0.status())
            }
            "lock-state" => Some(self.0.lock_state()),
            // The user's switch. A stuck agent must not flip it by accident.
            "lock" | "unlock" => {
                crate::bus::authorize_component(&header, conn).await?;
                self.0.set_lock(action == "lock");
                Some(Ok(Payload::Bytes(vec![])))
            }
            // The user's choice for one run, from the bar. An agent cannot
            // keep the computer awake by itself.
            "work-dark" | "pause-dark" => {
                crate::bus::authorize_component(&header, conn).await?;
                Some(
                    self.0
                        .set_dark(id, action == "work-dark")
                        .map(|()| Payload::Bytes(vec![])),
                )
            }
            "watch" => {
                if id.len() != 32 || window.len() > 128 {
                    return Err(error("BadRequest"));
                }
                if self.0.slot.lock().unwrap().holds(id) {
                    return Err(error("Locked"));
                }
                let (reply, rx) = async_channel::bounded(1);
                self.0
                    .commands
                    .get()
                    .ok_or_else(|| error("Unavailable"))?
                    .send(crate::bus::DbusCmd::AgentWatch(
                        id.into(),
                        window.into(),
                        reply,
                    ))
                    .map_err(|_| error("Unavailable"))?;
                rx.recv()
                    .await
                    .map_err(|_| error("Unavailable"))?
                    .map_err(error)?;
                Some(Ok(Payload::Bytes(vec![])))
            }
            _ => None,
        };
        if let Some(result) = local {
            return result
                .map_err(error)?
                .into_sealed_fd()
                .map(Into::into)
                .map_err(|_| error("Unavailable"));
        }
        // The sweep thread closes the channel after it checks for old runs.
        if matches!(action, "start" | "start-gpu") {
            if !self.0.slot.lock().unwrap().config.enabled {
                return Err(fdo::Error::Failed("Disabled".into()));
            }
            if !self.1.is_closed() {
                return Err(fdo::Error::Failed("CleanupPending".into()));
            }
        }
        self.0
            .request(action, id, window, |payload| {
                payload
                    .into_sealed_fd()
                    .map(Into::into)
                    .map_err(|_| "Unavailable")
            })
            .await
            .map_err(|e| fdo::Error::Failed(e.into()))
    }
}

#[derive(Default)]
pub(crate) struct Manager {
    #[cfg(test)]
    test_idle_ms: Option<u64>,
    #[cfg(test)]
    fail_renderer: bool,
    pub(crate) commands: std::sync::OnceLock<calloop::channel::Sender<crate::bus::DbusCmd>>,
    pub(crate) redraw: std::sync::atomic::AtomicBool,
    developer: bool,
    /// The render node the desktop draws with.
    pub(crate) render_node: std::sync::OnceLock<std::path::PathBuf>,
    /// The desktop's own Wayland socket, for windows the user pulls out.
    pub(crate) desktop: std::sync::OnceLock<std::path::PathBuf>,
    windows: Mutex<Desktop>,
    slot: Mutex<Slot>,
    capture_bytes: AtomicU64,
    stopped: Condvar,
    enabled: Condvar,
}

/// The desktop's windows as of the last change, and who looks for games in them.
#[derive(Default)]
struct Desktop {
    open: Vec<games::Open>,
    watcher: Option<std::sync::mpsc::Sender<Vec<games::Open>>>,
}

struct CaptureReservation<'a> {
    total: &'a AtomicU64,
    bytes: u64,
}

impl Drop for CaptureReservation<'_> {
    fn drop(&mut self) {
        self.total.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

bitflags::bitflags! {
    #[derive(Default, Clone, Copy)]
    pub(crate) struct Suspension: u8 {
        const BLANK = 1 << 2;
        const VT = 1 << 0;
        const LOCK = 1 << 1;
    }
}

#[derive(Default)]
struct Slot {
    // Every transition invalidates replies, even across a quick pause and resume.
    // Odd while anything holds the real screens back. What the user sees or
    // touches of a run ends then: Watch, previews and taking control.
    epoch: u64,
    /// Counts the switches to and from another console, which stop every run.
    consoles: u64,
    suspension: Suspension,
    exiting: bool,
    config: AgentWorkspacesCfg,
    watch: Option<String>,
    /// The run the user works in from Watch.
    user: Option<String>,
    watch_bounds: Option<(u32, u32)>,
    covered: Vec<String>,
    hidden_bars: Vec<String>,
    overview: bool,
    lock: Lock,
    ever_enabled: bool,
    runs: BTreeMap<String, Run>,
    /// Slices from a previous Core that did not stop.
    leftovers: Vec<String>,
    sweeping: bool,
}

/// Keeps agents from using the computer while the user wants it for something
/// else. Runs freeze, and no new one starts. Voice's own runs go on.
#[derive(Default)]
struct Lock {
    user: bool,
    /// The name of an open game.
    game: Option<String>,
    /// The user unlocked while a game was open. Holds until none is: a game
    /// can change its window and its name while it starts.
    waived: bool,
    /// Counts the changes, so a picture from before is not waited for.
    changes: u64,
}

impl Slot {
    fn by_game(&self) -> Option<&str> {
        let game = self.lock.game.as_deref()?;
        (self.config.lock_for_games && !self.lock.waived).then_some(game)
    }

    fn locked(&self) -> bool {
        self.lock.user || self.by_game().is_some()
    }

    fn holds(&self, id: &str) -> bool {
        self.locked() && self.runs.get(id).is_some_and(|r| !r.feed.owned)
    }

    /// Runs an agent still has.
    fn open_runs(&self) -> usize {
        self.runs.values().filter(|r| !r.desk.kept).count()
    }

    /// Whether a new run would have to wait now.
    fn new_run_paused(&self, private: bool) -> bool {
        waits(self.suspension, !private && self.config.work_while_dark)
    }

    /// What to remember when a run is asked for, see [`Slot::paused_since`].
    fn pauses(&self) -> (u64, u64) {
        (self.epoch, self.consoles)
    }

    /// Whether a new run would have had to wait at any time since `asked`, by the
    /// setting as it is now. One asked for before a pause does not start after it.
    fn paused_since(&self, asked: (u64, u64), private: bool) -> bool {
        let goes_on = !private && self.config.work_while_dark;
        self.new_run_paused(private)
            || self.consoles != asked.1
            || (!goes_on && self.epoch != asked.0)
    }

    /// Gives each run whose pause changed a new epoch. True if any did.
    fn sync_runs(&mut self) -> bool {
        let (suspension, default) = (self.suspension, self.config.work_while_dark);
        let mut any = false;
        for run in self.runs.values_mut() {
            if waits(suspension, run.works_dark(default)) != run.paused() {
                run.epoch += 1;
                any = true;
            }
        }
        any
    }
}

/// Another console stops every run. A dark or locked screen stops only the
/// runs that are not set to work on then.
fn waits(suspension: Suspension, works_dark: bool) -> bool {
    suspension.contains(Suspension::VT)
        || suspension.intersects(Suspension::BLANK | Suspension::LOCK) && !works_dark
}

#[derive(Clone, Copy)]
enum Phase {
    Starting,
    Live,
    Stopping,
    CleanupFailed,
}

impl Phase {
    fn active(self) -> bool {
        matches!(self, Self::Starting | Self::Live)
    }
}

struct Run {
    /// May use the graphics card. Starting a run settles it.
    gpu: bool,
    /// Every pause and resume of this run invalidates its replies. Odd while
    /// it waits.
    epoch: u64,
    /// The user's choice for this run while the screens are dark or locked.
    /// None follows the setting.
    dark: Option<bool>,
    feed: frames::Feed,
    phase: Phase,
    size: (u32, u32),
    wake: UnixStream,
    control: Option<UnixStream>,
    stop: Option<async_channel::Sender<Reply>>,
    pending: VecDeque<Job>,
    capturing: bool,
    captures: VecDeque<Instant>,
    inputs: input::Limit,
    desk: user::Desk,
}

impl Run {
    fn paused(&self) -> bool {
        self.epoch % 2 == 1
    }

    /// Voice's own runs belong to what the user does on the screen.
    fn works_dark(&self, default: bool) -> bool {
        !self.feed.owned && self.dark.unwrap_or(default)
    }

    /// Agents, Voice and the previews can use it. After a stop it may live on
    /// for the user's windows on the desktop.
    fn open(&self) -> bool {
        matches!(self.phase, Phase::Live) && !self.desk.kept
    }

    fn revoke(&mut self, reply: Option<async_channel::Sender<Reply>>) {
        self.feed.end_apps();
        self.phase = Phase::Stopping;
        self.stop = reply;
        // Interrupt both the idle poll and any exchange in progress.
        if let Some(control) = &self.control {
            let _ = control.shutdown(std::net::Shutdown::Both);
        }
    }

    fn enqueue(&mut self, job: Job) -> Result<(), &'static str> {
        let capture = job.action.captures();
        if self.pending.len() >= 8 || (capture && self.capturing) {
            return Err("Busy");
        }
        if capture {
            self.captures
                .retain(|t| t.elapsed() < Duration::from_secs(1));
            if self.captures.len() >= 2 {
                return Err("RateLimited");
            }
        }
        if let Action::Input(input) = &job.action {
            self.inputs.admit(input.text_bytes)?;
        }
        self.wake.write_all(&[1]).map_err(|_| "Unavailable")?;
        self.capturing |= capture;
        self.pending.push_back(job);
        Ok(())
    }
}

struct Job {
    action: Action,
    epoch: u64,
    reply: async_channel::Sender<Reply>,
}

#[derive(Clone)]
enum Action {
    Start,
    Launch,
    Windows,
    Screenshot(u64),
    Input(Arc<input::Request>),
    Rate(u32),
    Stream(u64),
    Pause,
    Resume,
}

impl Action {
    fn captures(&self) -> bool {
        matches!(self, Self::Screenshot(_)) || matches!(self, Self::Input(i) if i.picture)
    }
}

fn handle(id: &str, window: &str) -> Result<u64, &'static str> {
    window
        .strip_prefix(id)
        .and_then(|s| s.strip_prefix('-'))
        .filter(|s| !s.starts_with('0') && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|n| n.parse().ok())
        .filter(|n| *n != 0)
        .ok_or("InvalidWindow")
}

fn fps(config: AgentWorkspacesCfg) -> u32 {
    match config.unwatched_fps {
        AgentUnwatchedFps::Full => 60,
        AgentUnwatchedFps::Cap(rate) => rate,
    }
}

/// A free screen, and whether its apps may use the graphics card.
fn pick_screen(
    config: AgentWorkspacesCfg,
    taken: &[u8],
    want_gpu: bool,
) -> Result<(u8, bool), &'static str> {
    let allowed = |n: &u8| config.gpu & 1 << (n - 1) != 0;
    let free = |n: &u8| !taken.contains(n);
    let mut screens = 1..=config.count;
    let number = if want_gpu {
        if !screens.clone().any(|n| allowed(&n)) {
            return Err("GpuOff");
        }
        screens.find(|n| allowed(n) && free(n)).ok_or("GpuBusy")?
    } else {
        // Leave the screens with the graphics card to agents that ask for it.
        screens
            .find(|n| free(n) && !allowed(n))
            .or_else(|| (1..=8).find(free))
            .ok_or("NoCapacity")?
    };
    Ok((number, allowed(&number)))
}

impl Manager {
    pub(crate) fn new() -> Arc<Self> {
        let manager = Arc::new(Self {
            developer: std::env::var_os("WORKSPACE_AGENT").as_deref()
                == Some(std::ffi::OsStr::new("1")),
            ..Default::default()
        });
        manager.configure(crate::cfgwatch::agent_workspaces_config());
        manager
    }

    pub(crate) fn configure(&self, mut config: AgentWorkspacesCfg) {
        config.enabled |= self.developer;
        let mut slot = self.slot.lock().unwrap();
        let before = std::mem::replace(&mut slot.config, config);
        if !slot.ever_enabled && config.enabled {
            slot.ever_enabled = true;
            self.enabled.notify_one();
        }
        if before.lock_for_games != config.lock_for_games {
            self.lock_changed(&mut slot);
        } else if fps(before) != fps(config) {
            Self::wake_all(&mut slot);
        }
        if before.work_while_dark != config.work_while_dark {
            // Also while the screens are on: automatic sleep asks again.
            let _ = slot.sync_runs();
            self.changed();
            Self::wake_all(&mut slot);
        }
        if before.enabled != config.enabled {
            self.changed();
        }
    }

    fn change_lock(&self, change: impl FnOnce(&mut Lock)) {
        let mut slot = self.slot.lock().unwrap();
        let before = (slot.locked(), slot.by_game().map(str::to_owned));
        change(&mut slot.lock);
        if before != (slot.locked(), slot.by_game().map(str::to_owned)) {
            self.lock_changed(&mut slot);
        }
    }

    fn lock_changed(&self, slot: &mut Slot) {
        slot.lock.changes += 1;
        if slot.user.as_ref().is_some_and(|id| slot.holds(id)) {
            Self::end_user(slot);
        }
        self.changed();
        Self::wake_all(slot);
    }

    pub(crate) fn set_lock(&self, on: bool) {
        self.change_lock(|lock| {
            lock.user = on;
            lock.waived = !on && lock.game.is_some();
        });
    }

    /// The windows that are open on the desktop.
    pub(crate) fn windows_changed(self: &Arc<Self>, open: Vec<games::Open>) {
        let enabled = self.slot.lock().unwrap().config.enabled;
        let mut windows = self.windows.lock().unwrap();
        // Once it watches it goes on, or a game that closes after AI workspaces
        // were turned off would hold their last runs.
        if !enabled && windows.watcher.is_none() {
            return;
        }
        let Desktop {
            open: last,
            watcher,
        } = &mut *windows;
        let same = last.len() == open.len() && last.iter().zip(&open).all(|(a, b)| a.same(b));
        if same && watcher.is_some() {
            return;
        }
        if watcher.is_none() {
            let (send, receive) = std::sync::mpsc::channel();
            let manager = Arc::downgrade(self);
            let spawned = std::thread::Builder::new()
                .name("agent-games".into())
                .spawn(move || games::watch(receive, manager));
            if let Err(error) = spawned {
                tracing::warn!(%error, "open games do not lock AI workspaces");
                return;
            }
            *watcher = Some(send);
        }
        if let Some(watcher) = watcher {
            let _ = watcher.send(open.clone());
        }
        *last = open;
    }

    fn game_open(&self) -> bool {
        self.slot.lock().unwrap().lock.game.is_some()
    }

    /// The open game, or none.
    fn set_game(&self, name: Option<String>) {
        self.change_lock(|lock| {
            lock.waived &= name.is_some();
            lock.game = name;
        });
    }

    pub(crate) fn lock_state(&self) -> Reply {
        let slot = self.slot.lock().unwrap();
        let state = serde_json::json!({
            "enabled": slot.config.enabled,
            "locked": slot.locked(),
            "user": slot.lock.user,
            "game": slot.by_game(),
            "runs": slot.runs.values().filter(|r| !r.feed.owned && !r.desk.kept).count(),
        });
        drop(slot);
        serde_json::to_vec(&state)
            .map(Payload::Bytes)
            .map_err(|_| "Unavailable")
    }

    /// A node that can draw but not change a display.
    fn graphics(&self) -> Option<std::path::PathBuf> {
        if let Some(path) = self.render_node.get() {
            return Some(path.clone());
        }
        if cfg!(test) {
            return None;
        }
        let mut nodes: Vec<_> = std::fs::read_dir("/dev/dri")
            .ok()?
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.as_encoded_bytes().starts_with(b"renderD"))
            })
            .collect();
        nodes.sort();
        nodes.into_iter().next()
    }

    // Delay the one startup sweep until admission opens, so disabled sessions
    // never contact systemd. It blocks, so never call it on the shell bus thread.
    pub(crate) fn wait_for_enable(&self) -> bool {
        let slot = self
            .enabled
            .wait_while(self.slot.lock().unwrap(), |s| !s.ever_enabled && !s.exiting)
            .unwrap();
        !slot.exiting
    }

    // The event loop has ended. The bus can still receive requests until exit.
    pub(crate) fn shutdown(self: &Arc<Self>) {
        let mut slot = self.slot.lock().unwrap();
        slot.exiting = true;
        self.enabled.notify_one();
        let mut retry = vec![];
        for (id, run) in &mut slot.runs {
            match run.phase {
                Phase::Starting | Phase::Live => run.revoke(None),
                Phase::Stopping => (),
                Phase::CleanupFailed => {
                    run.phase = Phase::Stopping;
                    retry.push(id.clone());
                }
            }
        }
        drop(slot);
        for id in retry {
            if self.retry_stop(&id).is_err() {
                self.finish_run(&id, true);
            }
        }
        let _wait = self
            .stopped
            .wait_timeout_while(
                self.slot.lock().unwrap(),
                DEADLINE + Duration::from_secs(1),
                |slot| {
                    slot.runs
                        .values()
                        .any(|run| matches!(run.phase, Phase::Stopping))
                },
            )
            .unwrap();
    }

    fn wake_all(slot: &mut Slot) {
        for run in slot.runs.values_mut() {
            // A full pipe already has a wake queued. Never wait on the VT thread.
            let _ = run.wake.write(&[1]);
        }
    }

    pub(crate) fn suspend(&self, reason: Suspension, paused: bool) {
        let mut slot = self.slot.lock().unwrap();
        let was_paused = !slot.suspension.is_empty();
        let before = slot.suspension;
        slot.suspension.set(reason, paused);
        if (before ^ slot.suspension).contains(Suspension::VT) {
            slot.consoles += 1;
        }
        let is_paused = !slot.suspension.is_empty();
        let runs = slot.sync_runs();
        if was_paused != is_paused {
            slot.epoch += 1;
            Self::end_user(&mut slot);
            slot.watch = None;
            slot.watch_bounds = None;
            for run in slot.runs.values_mut() {
                run.feed.reset();
            }
        }
        if was_paused != is_paused || runs {
            self.changed();
            Self::wake_all(&mut slot);
        }
    }

    /// The user lets one run go on, or wait, while the screens are dark or locked.
    pub(crate) fn set_dark(&self, id: &str, works: bool) -> Result<(), &'static str> {
        let mut slot = self.slot.lock().unwrap();
        let run = slot
            .runs
            .get_mut(id)
            .filter(|r| r.phase.active() && !r.desk.kept && !r.feed.owned)
            .ok_or("UnknownRun")?;
        run.dark = Some(works);
        let _ = slot.sync_runs();
        self.changed();
        Self::wake_all(&mut slot);
        Ok(())
    }

    /// An agent's run works while the screens are dark, so automatic sleep
    /// must wait. A run the user locked does nothing and keeps nobody awake.
    pub(crate) fn keeps_awake(&self) -> bool {
        let slot = self.slot.lock().unwrap();
        let default = slot.config.work_while_dark;
        slot.runs.iter().any(|(id, run)| {
            run.phase.active() && !run.desk.kept && run.works_dark(default) && !slot.holds(id)
        })
    }

    #[cfg(test)]
    pub(crate) fn check_list(&self) -> Result<(), &'static str> {
        self.list(|_| Ok(()))
    }

    /// Whether the real screens may show the runs.
    #[cfg(test)]
    pub(crate) fn check_shown(&self) -> Result<(), &'static str> {
        self.status().map(|_| ())
    }

    fn retry_stop(self: &Arc<Self>, id: &str) -> io::Result<()> {
        let manager = self.clone();
        let id = id.to_owned();
        std::thread::Builder::new()
            .name("agent-stop".into())
            .spawn(move || manager.finish_run(&id, true))?;
        Ok(())
    }

    /// Starts a run. Its first epoch is 0, and its start job carries that.
    /// `asked` is [`Slot::pauses`] from when the run was asked for.
    fn reserve_run(
        self: &Arc<Self>,
        asked: (u64, u64),
        reply: async_channel::Sender<Reply>,
        private: bool,
        want_gpu: bool,
    ) -> Result<String, &'static str> {
        let (wake, reader) = UnixStream::pair().map_err(|_| "Unavailable")?;
        wake.set_nonblocking(true).map_err(|_| "Unavailable")?;
        let mut random = [0; 16];
        File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut random))
            .map_err(|_| "Unavailable")?;
        let id = format!("{:032x}", u128::from_ne_bytes(random));
        let mut slot = self.slot.lock().unwrap();
        if slot.exiting || slot.runs.contains_key(&id) {
            return Err("Unavailable");
        }
        if slot.paused_since(asked, private) {
            return Err("Suspended");
        }
        let config = slot.config;
        // The helper permission is independent of the public agent launcher.
        if !config.enabled && !private {
            return Err("Disabled");
        }
        if slot.locked() && !private {
            return Err("Locked");
        }
        let limit = if config.enabled {
            usize::from(config.count)
        } else {
            4
        };
        if slot.open_runs() >= limit
            || private
                && slot
                    .runs
                    .values()
                    .filter(|r| r.feed.owned && !r.desk.kept)
                    .count()
                    >= 4
        {
            return Err("NoCapacity");
        }
        if !slot.leftovers.is_empty() || slot.sweeping {
            if !slot.sweeping {
                slot.sweeping = true;
                drop(slot);
                let manager = self.clone();
                if std::thread::Builder::new()
                    .name("agent-sweep".into())
                    .spawn(move || {
                        cleanup_leftovers(&manager);
                        manager.slot.lock().unwrap().sweeping = false;
                    })
                    .is_err()
                {
                    self.slot.lock().unwrap().sweeping = false;
                }
            }
            return Err("CleanupPending");
        }
        let taken: Vec<u8> = slot.runs.values().map(|r| r.feed.number).collect();
        let (number, gpu) = pick_screen(config, &taken, want_gpu)?;
        let gpu = gpu && !private;
        slot.runs.insert(
            id.clone(),
            Run {
                gpu,
                epoch: 0,
                dark: None,
                feed: {
                    let mut f = frames::Feed::new(number);
                    f.owned = private;
                    f
                },
                phase: Phase::Starting,
                size: (config.width, config.height),
                wake,
                control: None,
                stop: None,
                capturing: false,
                captures: VecDeque::new(),
                inputs: Default::default(),
                desk: Default::default(),
                pending: VecDeque::new(),
            },
        );
        drop(slot);
        let manager = self.clone();
        self.changed();
        let child_id = id.clone();
        if std::thread::Builder::new()
            .name("agent-run".into())
            .spawn(move || {
                manager.serve(
                    reader,
                    child_id,
                    want_gpu,
                    Job {
                        action: Action::Start,
                        epoch: 0,
                        reply,
                    },
                );
            })
            .is_err()
        {
            self.finish_run(&id, false);
            return Err("Unavailable");
        }
        Ok(id)
    }

    /// Whether `id` is a run Voice started for itself.
    fn private(&self, id: &str) -> bool {
        let slot = self.slot.lock().unwrap();
        slot.runs.get(id).is_some_and(|r| r.feed.owned)
    }

    fn list<T>(
        &self,
        finish: impl FnOnce(Payload) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        // Snapshot at most eight runs. A stalled worker cannot hide a cleanup failure.
        // Runs that wait for the screens are listed: they answer "Suspended".
        let (consoles, rows) = {
            let slot = self.slot.lock().unwrap();
            if slot.exiting {
                return Err("Unavailable");
            }
            if slot.suspension.contains(Suspension::VT) {
                return Err("Suspended");
            }
            let rows = slot
                .runs
                .iter()
                .filter(|(_, run)| !run.desk.kept && !run.feed.owned)
                .map(|(id, run)| (id.clone(), run.size, run.phase))
                .collect::<Vec<_>>();
            (slot.consoles, rows)
        };
        let mut bytes = vec![];
        for (id, (w, h), phase) in &rows {
            let state = match phase {
                Phase::Starting => "starting",
                Phase::Live => "live",
                Phase::Stopping => "stopping",
                Phase::CleanupFailed => "cleanup-failed",
            };
            writeln!(bytes, "{id}\t{w}x{h}\t{state}").unwrap();
        }
        let result = finish(Payload::Bytes(bytes));
        let slot = self.slot.lock().unwrap();
        if slot.consoles != consoles {
            return Err("Suspended");
        }
        for (id, _, phase) in &rows {
            let run = slot.runs.get(id).ok_or("UnknownRun")?;
            if phase.active() && !run.phase.active() {
                return Err("UnknownRun");
            }
        }
        result
    }

    async fn request<T>(
        self: &Arc<Self>,
        action: &str,
        id: &str,
        window: &str,
        finish: impl FnOnce(Payload) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        self.request_inner(action, id, window, None, finish).await
    }

    async fn request_inner<T>(
        self: &Arc<Self>,
        action: &str,
        id: &str,
        window: &str,
        input: Option<Arc<input::Request>>,
        finish: impl FnOnce(Payload) -> Result<T, &'static str>,
    ) -> Result<T, &'static str> {
        // The VT thread shares this lock. Bound all caller strings before taking it.
        if id.len() > 32 || action.len() > 10 {
            return Err("BadRequest");
        }
        if window.len() > 53 || (action != "screenshot" && !window.is_empty()) {
            return Err("InvalidWindow");
        }
        if action == "list" && id.is_empty() {
            return self.list(finish);
        }
        let picture = action == "screenshot" || input.as_ref().is_some_and(|i| i.picture);
        let generation;
        let (reply, rx) = async_channel::bounded(1);
        let epoch;
        {
            let mut slot = self.slot.lock().unwrap();
            if slot.exiting {
                return Err("Unavailable");
            }
            let start = matches!(action, "start" | "start-gpu") && id.is_empty();
            if start {
                if slot.new_run_paused(false) {
                    return Err("Suspended");
                }
                if !slot.config.enabled {
                    return Err("Disabled");
                }
                if slot.locked() {
                    return Err("Locked");
                }
                if slot.open_runs() >= usize::from(slot.config.count) {
                    return Err("NoCapacity");
                }
                let asked = slot.pauses();
                drop(slot);
                generation = self.reserve_run(asked, reply, false, action == "start-gpu")?;
                epoch = 0;
            } else {
                let held = slot.holds(id);
                let in_control = slot.user.as_deref() == Some(id);
                let run = slot
                    .runs
                    .get_mut(id)
                    .filter(|r| !r.desk.kept)
                    .ok_or("UnknownRun")?;
                epoch = run.epoch;
                if run.paused() && action != "stop" {
                    return Err("Suspended");
                }
                generation = id.to_owned();
                if action == "stop" && run.keep() {
                    let _ = reply.try_send(Ok(Payload::Bytes(vec![])));
                    if in_control {
                        Self::end_user(&mut slot);
                    }
                    self.changed();
                } else if action == "stop" {
                    let retry = match run.phase {
                        Phase::Stopping => return Err("Busy"),
                        Phase::CleanupFailed => true,
                        Phase::Starting | Phase::Live => false,
                    };
                    run.revoke(Some(reply));
                    self.changed();
                    if retry {
                        drop(slot);
                        if self.retry_stop(id).is_err() {
                            let mut slot = self.slot.lock().unwrap();
                            let run = slot.runs.get_mut(id).unwrap();
                            run.phase = Phase::CleanupFailed;
                            run.stop = None;
                            self.stopped.notify_all();
                            return Err("Unavailable");
                        }
                    }
                } else {
                    if !run.phase.active() {
                        return Err("UnknownRun");
                    }
                    if held {
                        return Err("Locked");
                    }
                    if in_control && matches!(action, "input" | "screenshot") {
                        return Err("UserInControl");
                    }
                    let action = match action {
                        "launch" => Action::Launch,
                        "windows" => Action::Windows,
                        "screenshot" if window.is_empty() => Action::Screenshot(0),
                        "screenshot" => Action::Screenshot(handle(id, window)?),
                        "input" => Action::Input(input.ok_or("BadRequest")?),
                        _ => return Err("BadRequest"),
                    };
                    run.enqueue(Job {
                        action,
                        epoch,
                        reply,
                    })?;
                }
            }
        }
        let result = rx
            .recv()
            .await
            .unwrap_or(Err("WorkerExited"))
            .and_then(finish);
        if action == "stop" || matches!(result, Err("PartialInput")) {
            return result;
        }
        // Check after sealing the fd. A stop or a pause can race the copy.
        let teardown = {
            let mut slot = self.slot.lock().unwrap();
            let suspended = slot.runs.get(&generation).is_some_and(|r| r.epoch != epoch);
            // It can show what the user does since they took control.
            if picture && result.is_ok() && slot.user.as_ref() == Some(&generation) {
                return Err(match action {
                    "input" => "InputSentButUserInControl",
                    _ => "UserInControl",
                });
            }
            let run = slot
                .runs
                .get_mut(&generation)
                .filter(|r| r.phase.active() && !r.desk.kept);
            if !suspended && (run.is_some() || result.is_err()) {
                return result;
            }
            if !suspended {
                return Err("UnknownRun");
            }
            // Also when only the picture after it failed: sending it again would
            // do it twice.
            let sent = |e: &&str| e.starts_with("InputSentBut");
            if action == "input" && (result.is_ok() || result.as_ref().is_err_and(sent)) {
                return Err("InputSentButSuspended");
            }
            if matches!(action, "start" | "start-gpu") {
                run.map(|run| {
                    let (reply, rx) = async_channel::bounded(1);
                    run.revoke(Some(reply));
                    rx
                })
            } else {
                None
            }
        };
        if let Some(done) = teardown {
            let _ = done.recv().await;
        }
        Err("Suspended")
    }

    // A window capture can use up to the whole screen. Only the worker
    // knows the window geometry when it allocates the target.
    fn reserve_capture(&self, (w, h): (u32, u32)) -> Result<CaptureReservation<'_>, &'static str> {
        let bytes = u64::from(w)
            .checked_mul(u64::from(h))
            .and_then(|pixels| pixels.checked_mul(4))
            .ok_or("BudgetExceeded")?;
        self.capture_bytes
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes).filter(|&n| n <= CAPTURE_BUDGET)
            })
            .map_err(|_| "BudgetExceeded")?;
        Ok(CaptureReservation {
            total: &self.capture_bytes,
            bytes,
        })
    }

    // One thread per occupied slot. It owns the Child, including error paths.
    // The desktop loop only updates the gate and wakes this thread.
    fn serve(&self, mut wake: UnixStream, id: String, want_gpu: bool, start: Job) {
        let mut job = Some(start);
        let mut failure = "WorkerUnavailable";
        let mut child = None;
        let mut dir = None;
        let mut launched = false;
        // An interrupted exchange can leave the target mapped until the child exits.
        let mut capture = None;
        let _result = (|| -> io::Result<()> {
            let directory = dir.insert(worker::Directory::create(&id)?);
            crate::usage::count("ai-workspaces");
            let path = &directory.path;
            let (_bus, bus_watch) = private_bus::Bus::start(directory)?;
            let (mut control, peer) = UnixStream::pair()?;
            let interrupt = control.try_clone()?;
            let mut screen = x11::Display::reserve();
            let size;
            let mut gpu;
            let mut rate;
            {
                let mut slot = self.slot.lock().unwrap();
                rate = fps(slot.config);
                let run = slot.runs.get_mut(&id).unwrap();
                if !matches!(run.phase, Phase::Starting) {
                    return Ok(());
                }
                run.control = Some(interrupt);
                size = run.size;
                gpu = run.gpu;
            }
            control.set_nonblocking(true)?;
            let mut command = Command::new(std::env::current_exe()?);
            #[cfg(not(test))]
            command.args(["--agent-worker", &id]);
            #[cfg(test)]
            command
                .args(["--exact", "agent::tests::worker_entry"])
                .env("TEST_AGENT_ID", &id);
            #[cfg(test)]
            if let Some(ms) = self.test_idle_ms {
                command.env("TEST_AGENT_IDLE", ms.to_string());
            }
            #[cfg(test)]
            if self.fail_renderer {
                command.env("TEST_AGENT_NO_RENDERER", "1");
            }
            crate::state::usual_memory_score(&mut command);
            let frames = datagram_channel(&mut command, FRAMES_FD)?;
            let user = datagram_channel(&mut command, USER_FD)?;
            if let Some(path) = self.desktop.get() {
                command.env("WORKSPACE_AGENT_DESKTOP", path);
            }
            let mut stream = frames::Stream::default();
            if let Some(node) = gpu.then(|| self.graphics()).flatten() {
                command.env("WORKSPACE_AGENT_GPU", node);
            }
            let started = child.insert(
                command
                    .env("WORKSPACE_AGENT_WIDTH", size.0.to_string())
                    .env("WORKSPACE_AGENT_HEIGHT", size.1.to_string())
                    .env("WORKSPACE_AGENT_FPS", rate.to_string())
                    .current_dir(directory.cwd())
                    .stdin(OwnedFd::from(peer))
                    .env_remove("XKB_DEFAULT_VARIANT")
                    .env_remove("XKB_DEFAULT_OPTIONS")
                    .env_remove("WAYLAND_SOCKET")
                    .env_remove("WAYLAND_DISPLAY")
                    .env_remove("DISPLAY")
                    .env_remove("DBUS_SESSION_BUS_ADDRESS")
                    .spawn()?,
            );
            drop(command);
            if let Some(run) = self.slot.lock().unwrap().runs.get_mut(&id) {
                run.desk.socket = Some(user);
                run.desk.pid = started.id();
            }
            let mut paused = false;
            // A scope can appear just after the freeze. Try a few more times.
            let mut tries = 0;
            // A freeze worked during this lock.
            let mut frozen = false;
            // They may be frozen, and no thaw worked since.
            let mut asleep = false;
            loop {
                let (epoch, held, busy, desired, left) = {
                    let mut slot = self.slot.lock().unwrap();
                    let left = Self::owes(&mut slot, &id);
                    let run = slot.runs.get_mut(&id).unwrap();
                    if !run.phase.active() {
                        break;
                    }
                    if job.is_none() {
                        job = run.pending.pop_front();
                    }
                    (
                        slot.runs[&id].epoch,
                        slot.holds(&id),
                        slot.runs[&id].desk.busy(),
                        if slot.watch.as_ref() == Some(&id) || slot.runs[&id].feed.live.is_some() {
                            60
                        } else {
                            fps(slot.config)
                        },
                        left,
                    )
                };
                // What the user has on the desktop goes on.
                let hold = held && !busy;
                if !hold && (tries > 0 || asleep) {
                    // Wake the apps before the screen asks them for frames. A
                    // freeze that failed may still have taken effect.
                    let woken =
                        systemd::thaw(&app_slice(&id)).or_else(|_| systemd::thaw(&app_slice(&id)));
                    if let Err(error) = &woken {
                        tracing::warn!(%error, "Could not wake the apps of an agent run");
                    }
                    // Frozen apps need it, so ask again in a second. They may
                    // be awake all the same, so the next lock freezes again.
                    // Without a user manager nothing ever froze them.
                    asleep = woken.is_err_and(|e| asleep || !manager_absent(&e));
                    tries = 0;
                    frozen = false;
                }
                if paused != (hold || epoch % 2 == 1 && !busy) {
                    paused = !paused;
                    exchange(
                        &mut control,
                        if paused {
                            Action::Pause
                        } else {
                            Action::Resume
                        },
                    )?
                    .map_err(io::Error::other)?;
                }
                if hold && launched && !frozen && tries < 5 {
                    tries += 1;
                    match systemd::freeze(&app_slice(&id)) {
                        Ok(()) => (frozen, asleep) = (true, true),
                        Err(error) => {
                            tracing::debug!(%error, "Could not freeze the apps of an agent run")
                        }
                    }
                }
                if rate != desired {
                    exchange(&mut control, Action::Rate(desired))?.map_err(io::Error::other)?;
                    rate = desired;
                }
                if let Some(request) = &job {
                    let mut response = if request.epoch != epoch {
                        Err("Suspended")
                    } else if held && !matches!(request.action, Action::Start) {
                        Err("Locked")
                    } else if request.action.captures() {
                        match self.reserve_capture(size) {
                            Ok(reservation) => {
                                capture = Some(reservation);
                                let reply = exchange(&mut control, request.action.clone())?;
                                drop(capture.take());
                                reply
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        exchange(&mut control, request.action.clone())?
                    };
                    if matches!(request.action, Action::Start) {
                        match response {
                            // One byte says that it draws on the card.
                            Ok(Payload::Bytes(bytes)) => gpu &= !bytes.is_empty(),
                            Ok(_) => (),
                            Err(error) => {
                                failure = error;
                                break;
                            }
                        }
                        if want_gpu && !gpu {
                            failure = "RendererUnavailable";
                            break;
                        }
                        {
                            let mut slot = self.slot.lock().unwrap();
                            let run = slot.runs.get_mut(&id).unwrap();
                            if !matches!(run.phase, Phase::Starting) {
                                break;
                            }
                            run.phase = Phase::Live;
                            run.gpu = gpu;
                            self.changed();
                        }
                        failure = "WorkerExited";
                        response = Ok(Payload::Bytes(
                            format!(
                                "{id}\nWAYLAND_DISPLAY={}\nGPU={}\n",
                                path.join("wayland").display(),
                                if gpu { "on" } else { "off" }
                            )
                            .into_bytes(),
                        ));
                    } else if response.is_ok() && matches!(request.action, Action::Launch) {
                        launched = true;
                        let _ = Self::act(&mut self.slot.lock().unwrap(), &id, &user::Act::Launch);
                        let mut bytes = path.join("wayland").into_os_string().into_encoded_bytes();
                        write!(bytes, "\nGPU={}", if gpu { "on" } else { "off" })?;
                        if let Some(screen) = screen.as_ref().filter(|s| s.usable()) {
                            write!(bytes, "\nDISPLAY=:{}", screen.number)?;
                        }
                        response = Ok(Payload::Bytes(bytes));
                    }
                    if request.action.captures() {
                        let mut slot = self.slot.lock().unwrap();
                        let run = slot.runs.get_mut(&id).unwrap();
                        run.capturing = false;
                        if matches!(
                            response,
                            Ok(_) | Err("TooLarge" | "InputSentButPictureTooLarge")
                        ) {
                            run.captures.push_back(Instant::now());
                        }
                    }
                    let _ = job.take().unwrap().reply.try_send(response);
                }
                let readers = stream.update(self, &id, &mut control)?;
                let mut fds = vec![
                    PollFd::new(&wake, PollFlags::IN),
                    PollFd::new(&control, PollFlags::IN),
                    PollFd::new(&bus_watch, PollFlags::IN),
                ];
                let x11 = screen
                    .as_ref()
                    .filter(|_| !paused)
                    .map_or(vec![], |screen| screen.watched());
                let x11_fds: Vec<_> = x11.iter().map(|s| s.fd()).collect();
                fds.extend(x11_fds.iter().map(|fd| PollFd::new(fd, PollFlags::IN)));
                let rest = fds.len();
                fds.push(PollFd::new(&frames, PollFlags::IN));
                fds.extend(readers.iter().map(|s| PollFd::new(&**s, PollFlags::IN)));
                let retry = if hold {
                    launched && !frozen && tries < 5
                } else {
                    asleep
                };
                let wait = (retry || left).then_some(Timespec {
                    tv_sec: 1,
                    tv_nsec: 0,
                });
                match poll(&mut fds, wait.as_ref()) {
                    Err(smithay::reexports::rustix::io::Errno::INTR) => continue,
                    result => {
                        result?;
                    }
                }
                let woken = !fds[0].revents().is_empty();
                if fds[1..3].iter().any(|fd| !fd.revents().is_empty()) {
                    break;
                }
                let connected = fds[3..rest].iter().any(|fd| !fd.revents().is_empty());
                stream.dispatch(self, &id, size, &frames, &readers, &fds[rest..])?;
                drop(fds);
                drop(x11_fds);
                drop(x11);
                if let Some(screen) = screen.as_mut().filter(|_| connected) {
                    screen.dispatch(&path.join("wayland"), gpu);
                }
                if woken && wake.read(&mut [0])? == 0 {
                    break;
                }
            }
            Ok(())
        })();
        {
            let mut slot = self.slot.lock().unwrap();
            let run = slot.runs.get_mut(&id).unwrap();
            run.phase = Phase::Stopping;
            run.control = None;
            run.desk.socket = None;
            run.feed.end_apps();
            run.feed.reset();
            self.changed();
            let pending = std::mem::take(&mut run.pending);
            if slot.user.as_ref() == Some(&id) {
                slot.user = None;
            }
            drop(slot);
            drop(pending);
        }
        if let Some(mut child) = child {
            let _ = child.kill();
            let _ = child.wait();
        }
        drop(capture);
        // Remove the run endpoints before stopping the slice. A late scope
        // must pass the in-scope check before it can exec the app.
        drop(dir);
        self.finish_run(&id, launched);
        if let Some(job) = job {
            if matches!(job.action, Action::Input(_)) {
                // The worker may have finished a batch before the channel closed.
                failure = "InputInterrupted";
            }
            let _ = job.reply.try_send(Err(failure));
        }
    }

    fn finish_run(&self, id: &str, launched: bool) {
        let stopped = launched.then(|| systemd::stop(&app_slice(id))).transpose();
        let mut slot = self.slot.lock().unwrap();
        let run = slot.runs.get_mut(id).unwrap();
        let stop = run.stop.take();
        let result = match stopped {
            Ok(_) => {
                let removed = slot.runs.remove(id);
                drop(slot);
                drop(removed);
                Ok(Payload::Bytes(Vec::new()))
            }
            Err(error) => {
                run.phase = Phase::CleanupFailed;
                drop(slot);
                tracing::warn!(%error, "Could not stop the agent app slice");
                Err("AppTeardownFailed")
            }
        };
        self.changed();
        self.stopped.notify_all();
        if let Some(stop) = stop {
            let _ = stop.try_send(result);
        }
    }
}

// The worker echoes the opcode, handle, sequence number and random challenge.
// Handle zero selects the whole output. Only a capture can return a PNG.
const COMMAND_SIZE: usize = 25;
// At most 128 mapped surfaces, with room for JSON escaping in each app ID.
const MAX_WINDOWS_REPLY: usize = 128 * 2048;

fn expect_idle(mut stream: &UnixStream) -> io::Result<()> {
    match stream.read(&mut [0]) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::other("unexpected worker traffic or EOF")),
    }
}

fn exchange(stream: &mut UnixStream, action: Action) -> io::Result<Reply> {
    exchange_until(stream, action, Instant::now() + DEADLINE)
}

fn exchange_until(stream: &mut UnixStream, action: Action, end: Instant) -> io::Result<Reply> {
    let (code, handle) = match action {
        Action::Start | Action::Launch => (b'?', 0),
        Action::Windows => (b'w', 0),
        Action::Input(ref input) => (b'i', input.bytes.len() as u64),
        Action::Screenshot(handle) => (b's', handle),
        Action::Rate(rate) => (b'f', rate.into()),
        Action::Stream(token) => (b'v', token),
        Action::Pause => (b'p', 0),
        Action::Resume => (b'r', 0),
    };
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let mut command = [0; COMMAND_SIZE];
    command[0] = code;
    command[1..9].copy_from_slice(&handle.to_le_bytes());
    command[9..17].copy_from_slice(&SEQUENCE.fetch_add(1, Ordering::Relaxed).to_le_bytes());
    // A worker can guess the next sequence number and race the idle check.
    std::fs::File::open("/dev/urandom")?.read_exact(&mut command[17..])?;
    expect_idle(stream)?;
    transfer(stream, end, &mut command, PollFlags::OUT)?;
    if let Action::Input(input) = &action {
        input::check_batches(stream, end, input)?;
    }
    let mut echo = [0; COMMAND_SIZE];
    transfer(stream, end, &mut echo, PollFlags::IN)?;
    if echo != command {
        return Err(io::Error::other("mismatched worker reply"));
    }
    let mut size = [0; 4];
    transfer(stream, end, &mut size, PollFlags::IN)?;
    let len = u32::from_le_bytes(size);
    match (&action, len) {
        (Action::Input(_), n) if n >= input::ERROR_BASE => {
            let error = input::ERRORS
                .get((n - input::ERROR_BASE) as usize)
                .ok_or(io::ErrorKind::InvalidData)?;
            expect_idle(stream)?;
            return Ok(Err(error));
        }
        (Action::Input(i), 0) if !i.picture => (),
        (Action::Screenshot(_), TOO_LARGE) => {
            expect_idle(stream)?;
            return Ok(Err("TooLarge"));
        }
        (Action::Screenshot(n), u32::MAX) if *n != 0 => {
            expect_idle(stream)?;
            return Ok(Err("InvalidWindow"));
        }
        (Action::Start, RENDERER_FAILURE) => return Ok(Err("RendererUnavailable")),
        (Action::Windows, n) if (2..=MAX_WINDOWS_REPLY).contains(&(n as usize)) => (),
        (_, n) if action.captures() && (57..=MAX_REPLY).contains(&(n as usize)) => (),
        (Action::Start | Action::Launch, 0 | 1)
        | (Action::Rate(_) | Action::Stream(_) | Action::Pause | Action::Resume, 0) => {}
        _ => return Err(io::Error::other("invalid worker reply length")),
    }
    if action.captures() {
        let fd = stream_sealed_png(stream, end, len as usize)?;
        return Ok(Ok(Payload::Sealed(fd)));
    }
    let mut bytes = vec![0; len as usize];
    transfer(stream, end, &mut bytes, PollFlags::IN)?;
    expect_idle(stream)?;
    if matches!(action, Action::Windows) {
        serde_json::from_slice::<Vec<serde::de::IgnoredAny>>(&bytes)?;
    }
    Ok(Ok(Payload::Bytes(bytes)))
}

fn finish_memfd(mut file: File) -> io::Result<OwnedFd> {
    file.seek(SeekFrom::Start(0))?;
    fcntl_add_seals(
        &file,
        SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE,
    )?;
    Ok(OwnedFd::from(file))
}

pub(crate) fn seal_bytes(bytes: &[u8]) -> io::Result<OwnedFd> {
    let fd = memfd_create(c"agent", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?;
    let mut file = File::from(fd);
    file.write_all(bytes)?;
    finish_memfd(file)
}

/// Streams a PNG reply straight into a sealed memfd using a small stack buffer.
/// Core never allocates a frame-sized Vec on its thread heap and avoids a
/// second copy when handing the descriptor to D-Bus.
fn stream_sealed_png(stream: &mut UnixStream, end: Instant, len: usize) -> io::Result<OwnedFd> {
    let fd = memfd_create(c"agent", MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING)?;
    let mut file = File::from(fd);
    let mut buf = [0u8; STREAM_CHUNK];
    let mut head = [0u8; PNG_HEAD.len()];
    let mut tail = [0u8; PNG_TAIL.len()];
    let tail_start = len - PNG_TAIL.len();
    let mut written = 0usize;
    while written < len {
        let take = (len - written).min(buf.len());
        let chunk = &mut buf[..take];
        transfer(stream, end, chunk, PollFlags::IN)?;
        if written < PNG_HEAD.len() {
            let copy = (PNG_HEAD.len() - written).min(take);
            head[written..written + copy].copy_from_slice(&chunk[..copy]);
        }
        let chunk_end = written + take;
        if chunk_end > tail_start {
            let src_start = tail_start.saturating_sub(written);
            let dst_start = written.saturating_sub(tail_start);
            let copy = take - src_start;
            tail[dst_start..dst_start + copy].copy_from_slice(&chunk[src_start..]);
        }
        file.write_all(chunk)?;
        written = chunk_end;
    }
    expect_idle(stream)?;
    if &head != PNG_HEAD || &tail != PNG_TAIL {
        return Err(io::Error::other("invalid worker PNG"));
    }
    finish_memfd(file)
}

fn datagram_channel(cmd: &mut Command, var: &str) -> io::Result<UnixDatagram> {
    let (parent, child) = UnixDatagram::pair()?;
    parent.set_nonblocking(true)?;
    child.set_nonblocking(true)?;
    cmd.env(var, child.as_raw_fd().to_string());
    // SAFETY: only async-signal-safe fcntl in the forked child. Keep CLOEXEC
    // in the parent and in every unrelated child of this multithreaded process.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(child.as_raw_fd(), libc::F_SETFD, 0) < 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(parent)
}

fn inherited_datagram(var: &str) -> io::Result<Option<UnixDatagram>> {
    let Some(fd) = std::env::var_os(var) else {
        return Ok(None);
    };
    let fd = fd
        .to_str()
        .and_then(|s| s.parse::<i32>().ok())
        .filter(|n| *n > 2)
        .ok_or(io::ErrorKind::InvalidInput)?;
    // SAFETY: duplicate the inherited descriptor before taking ownership.
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if copy < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful fcntl returned a fresh descriptor.
    Ok(Some(unsafe { UnixDatagram::from_raw_fd(copy) }))
}

// The nonblocking stream shares one deadline across the command, length and body.
fn transfer(
    mut stream: &UnixStream,
    end: Instant,
    mut bytes: &mut [u8],
    direction: PollFlags,
) -> io::Result<()> {
    while !bytes.is_empty() {
        let remaining = end
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        let result = if direction == PollFlags::IN {
            stream.read(bytes)
        } else {
            stream.write(bytes)
        };
        match result {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => bytes = &mut bytes[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [PollFd::new(stream, direction)];
                match poll(
                    &mut fds,
                    Some(&remaining.try_into().map_err(io::Error::other)?),
                ) {
                    Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
                    Ok(_) | Err(smithay::reexports::rustix::io::Errno::INTR) => (),
                    Err(e) => return Err(e.into()),
                }
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
