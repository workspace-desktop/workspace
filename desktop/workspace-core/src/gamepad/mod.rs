//! Using the desktop with a game controller.
//!
//! The Core reads the controller itself, through its seat session, so a VT
//! switch revokes the device and the lock screen is decided where all other
//! input is. [`map`] turns events into motion, clicks, keys and shell actions,
//! [`backend`] feeds those through [`crate::input`] like a mouse's, and
//! [`device`] finds controllers and reads them.
//!
//! **What it costs.** Off, or with no controller: one udev socket that sleeps
//! until a device comes or goes. On: the controller's events, and a timer only
//! while a stick is tilted or a flick coasts.
//!
//! **No double input.** A Steam Controller can act as a mouse and keyboard by
//! itself. The kernel driver (`hid_steam`) keeps its gamepad device silent
//! while it does, and holding Menu for half a second switches between the two.
//! So exactly one of them talks at any time and the Core writes nothing to the
//! controller.
//!
//! **Games come first.** The Core lets go of the controller the moment any other
//! app opens it (inotify on its nodes, so nothing polls), closes it if that app
//! stays, and takes it back when no app has it open. Steam takes a Steam Controller over through hidraw, and
//! then the kernel removes the gamepad device itself. While a full screen or
//! Steam window has the focus, events are followed but do nothing. The device
//! is never grabbed.

pub(crate) mod backend;
pub(crate) mod device;
pub(crate) mod map;

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use smithay::backend::input::InputEvent;
use smithay::reexports::calloop::{
    channel::{self, Sender},
    generic::Generic,
    timer::{TimeoutAction, Timer},
    Interest, Mode as PollMode, PostAction, RegistrationToken,
};
use smithay::utils::IsAlive;

use self::backend::{Button, Key, Motion, PadBackend, PadDevice, PadEvent, Scroll};
use self::device::{Found, Opens, SeatFd, Seen};
use self::map::{
    GamepadCfg, Mapper, Mode, Next, Out, Raw, KEY_LEFTALT, KEY_LEFTCTRL, KEY_LEFTMETA,
    KEY_LEFTSHIFT,
};
use crate::gesture_bind::{Action, ShellAction};
use crate::shortcuts::Chord;
use crate::state::WorkspaceCore;

/// How long after a node was opened or closed we look who has it. Long enough
/// for udev, libinput and a game that only lists controllers to be done.
const SETTLE: Duration = Duration::from_millis(300);
/// The step of coasting and stick motion.
const TICK: Duration = Duration::from_millis(8);
/// A stick tilted this long without any news is not held by a hand.
const RESTING: u64 = 30_000_000;
/// Controllers followed at once. Nobody needs more, and each costs a few nodes.
const MAX_PADS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    /// The switch is off, or another VT has the seat.
    Off,
    /// Looking whether an app has it open.
    Checking,
    /// Ours.
    Ready,
    /// An app has it open, or took the whole device over.
    Taken,
    /// It did not open.
    Failed,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Status::Off => "off",
            Status::Checking => "checking",
            Status::Ready => "ready",
            Status::Taken => "taken",
            Status::Failed => "failed",
        }
    }
}

struct Pad {
    id: Arc<str>,
    found: Found,
    /// The gamepad device is there. Not so while Steam has the controller.
    here: bool,
    status: Status,
    /// Which apps have it open, when we may see that.
    by: Vec<String>,
    wds: Vec<i32>,
    /// How many times others opened it since the last close.
    opens: u32,
    /// How many of those may be over, because our own close hid theirs.
    unsure: u32,
    /// Our own opens and closes that the watch is yet to report. They are
    /// forgotten with the next settled look, so a lost one hides nothing.
    own: (u32, u32),
    /// Counts opens and closes, so a late answer about the state before the
    /// last one is not used.
    change: u64,
    source: Option<RegistrationToken>,
    mapper: Option<Mapper>,
    monotonic: bool,
    quiet: bool,
    /// When it last reported anything.
    heard: u64,
    /// The key Voice was started with from this controller.
    voice: Option<u32>,
    /// The recorded shortcuts it holds down, with the keys that went down for
    /// each, in order.
    chords: Vec<(Chord, Vec<u32>)>,
    /// Where the test stream comes from, instead of a device.
    stream: Option<PathBuf>,
}

enum Msg {
    /// Who has the controllers open: id, [`Pad::change`] and the names.
    Holders(Vec<(Arc<str>, u64, Vec<String>)>),
    OpenSettings,
}

/// All controllers.
#[derive(Default)]
pub struct Gamepads {
    cfg: Rc<GamepadCfg>,
    pads: Vec<Pad>,
    /// Set once the seat is up. Nothing happens before.
    started: bool,
    /// Our VT has the seat.
    active: bool,
    seat: String,
    opens: Option<Opens>,
    tx: Option<Sender<Msg>>,
    tick: Option<RegistrationToken>,
    check: Option<RegistrationToken>,
    offered: bool,
    published: String,
}

/// Steam itself and the games it runs through Proton. Native games have their
/// own names, but Steam has the controller open then.
fn steam_window(app_id: &str) -> bool {
    app_id.starts_with("steam_app_")
        || ["steam", "steamwebhelper", "steam_proton", "gamescope"]
            .iter()
            .any(|name| app_id.eq_ignore_ascii_case(name))
}

fn now_usec() -> u64 {
    crate::voice::monotonic_ns().unwrap_or(0) / 1000
}

impl WorkspaceCore {
    /// Read the `gamepad` section again.
    pub(crate) fn reload_gamepad(&mut self, doc: &crate::shellcfg::ConfigDoc) {
        use crate::shellcfg::ConfigDoc;
        let cfg = match doc {
            ConfigDoc::Parsed(doc) => GamepadCfg::parse(Some(doc)),
            ConfigDoc::Missing => GamepadCfg::default(),
            ConfigDoc::Failed => return,
        };
        if *self.gamepads.cfg == cfg {
            return;
        }
        let switched = self.gamepads.cfg.enabled != cfg.enabled;
        self.gamepads.cfg = Rc::new(cfg);
        if switched {
            self.gamepads_settle();
        }
    }

    /// Follow controllers on the seat. Called once the session is up.
    pub(crate) fn start_gamepads(&mut self) {
        let Some((seat, active)) = self.udev.as_ref().map(|u| {
            use smithay::backend::session::Session;
            (u.session.seat(), u.session.is_active())
        }) else {
            return;
        };
        self.gamepads.active = active;
        self.gamepads.seat = seat.clone();
        if !self.gamepads_channel() {
            return;
        }
        let monitor = match device::monitor() {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(error = %e, "gamepad: no udev events, controllers are not followed");
                return;
            }
        };
        let source = Generic::new(monitor, Interest::READ, PollMode::Level);
        let inserted = self.loop_handle.insert_source(source, |_, monitor, data| {
            for event in monitor.iter() {
                data.state.gamepad_udev(&event);
            }
            Ok(PostAction::Continue)
        });
        if let Err(e) = inserted {
            tracing::warn!(error = %e, "gamepad: cannot follow udev");
            return;
        }
        self.gamepads.started = true;
        match device::enumerate(&seat) {
            Ok(all) => all.into_iter().for_each(|f| self.gamepad_found(f, None)),
            Err(e) => tracing::warn!(error = %e, "gamepad: cannot list controllers"),
        }
        self.publish_gamepads();
    }

    /// A nested Core never reads a real controller: the host desktop does. For
    /// tests it reads evdev records from the pipe `WORKSPACE_FAKE_GAMEPAD` and
    /// treats an open of `WORKSPACE_FAKE_GAMEPAD_NODE` as an app opening the
    /// controller. Both stand for a 2026 Steam Controller.
    pub(crate) fn start_fake_gamepad(&mut self) {
        if self.udev.is_some() {
            return;
        }
        let Some(stream) = std::env::var_os("WORKSPACE_FAKE_GAMEPAD").map(PathBuf::from) else {
            return;
        };
        let node = std::env::var_os("WORKSPACE_FAKE_GAMEPAD_NODE").map(PathBuf::from);
        self.fake_gamepad(stream, node);
    }

    pub(crate) fn fake_gamepad(&mut self, stream: PathBuf, node: Option<PathBuf>) {
        self.gamepads.active = true;
        if !self.gamepads_channel() {
            return;
        }
        self.gamepads.started = true;
        let found = Found {
            syspath: stream.clone(),
            node: stream.clone(),
            hid: None,
            name: "Steam Controller".into(),
            vendor: map::VALVE,
            product: 0x1302,
            nodes: node.into_iter().collect(),
        };
        self.gamepad_found(found, Some(stream));
        self.publish_gamepads();
    }

    fn gamepads_channel(&mut self) -> bool {
        let (tx, rx) = channel::channel();
        let inserted = self.loop_handle.insert_source(rx, |event, _, data| {
            if let channel::Event::Msg(msg) = event {
                data.state.gamepad_message(msg);
            }
        });
        if let Err(e) = inserted {
            tracing::warn!(error = %e, "gamepad: no message channel");
            return false;
        }
        self.gamepads.tx = Some(tx);
        true
    }

    fn gamepad_udev(&mut self, event: &smithay::reexports::udev::Event) {
        use smithay::reexports::udev::EventType;
        match event.event_type() {
            EventType::Add => {
                if let Some(found) = device::gamepad(event, &self.gamepads.seat) {
                    self.gamepad_found(found, None);
                    self.publish_gamepads();
                }
            }
            EventType::Remove => {
                let path = event.syspath().to_path_buf();
                self.gamepad_removed(&path);
            }
            _ => {}
        }
    }

    fn gamepad_found(&mut self, found: Found, stream: Option<PathBuf>) {
        // The same controller, back from Steam with a new node.
        let same =
            |p: &Pad| p.found.syspath == found.syspath || (!p.here && p.found.hid == found.hid);
        if let Some(old) = self.gamepads.pads.iter().position(same) {
            self.gamepad_close(old);
            self.gamepad_unwatch(old);
            self.gamepads.pads.remove(old);
        }
        if self.gamepads.pads.len() >= MAX_PADS {
            return;
        }
        let node = found.node.file_name().unwrap_or_default().to_string_lossy();
        let id: Arc<str> = format!("{}{node}", backend::ID_PREFIX).into();
        tracing::info!(name = %found.name, kind = found.kind(), %id, "gamepad: connected");
        self.gamepads.pads.push(Pad {
            id,
            found,
            here: true,
            status: Status::Off,
            by: Vec::new(),
            wds: Vec::new(),
            opens: 0,
            unsure: 0,
            own: (0, 0),
            change: 0,
            source: None,
            mapper: None,
            monotonic: false,
            quiet: false,
            heard: 0,
            voice: None,
            chords: Vec::new(),
            stream,
        });
        self.gamepads_settle();
        self.gamepad_offer();
    }

    /// `path` left sysfs: a gamepad's node, or the whole HID device behind it.
    fn gamepad_removed(&mut self, path: &Path) {
        // An adapter can have several controllers on one HID device.
        let gone = |p: &Pad| p.found.syspath == path || p.found.hid.as_deref() == Some(path);
        for i in (0..self.gamepads.pads.len()).rev() {
            if gone(&self.gamepads.pads[i]) {
                self.gamepad_gone(i, path);
            }
        }
        self.publish_gamepads();
    }

    fn gamepad_gone(&mut self, i: usize, path: &Path) {
        self.gamepad_close(i);
        self.gamepad_unwatch(i);
        let pad = &mut self.gamepads.pads[i];
        let whole = pad.found.hid.as_deref().is_none_or(|h| h == path);
        if whole {
            let pad = self.gamepads.pads.remove(i);
            tracing::info!(id = %pad.id, "gamepad: disconnected");
        } else {
            // Steam has the controller, or a wireless one went to sleep. When
            // it was unplugged the HID device goes next and tells us.
            pad.here = false;
            pad.status = Status::Taken;
            pad.by.clear();
        }
    }

    /// Watch or leave every controller as the switch and the seat say.
    fn gamepads_settle(&mut self) {
        let want = self.gamepads.started && self.gamepads.active && self.gamepads.cfg.enabled;
        for i in 0..self.gamepads.pads.len() {
            if !self.gamepads.pads[i].here {
                continue;
            }
            if want {
                if self.gamepads.pads[i].status == Status::Off {
                    self.gamepads.pads[i].status = Status::Checking;
                    self.gamepad_watch(i);
                }
            } else {
                self.gamepad_close(i);
                self.gamepad_unwatch(i);
                let pad = &mut self.gamepads.pads[i];
                pad.status = Status::Off;
                (pad.opens, pad.unsure) = (0, 0);
                pad.own = (0, 0);
                pad.change += 1;
                pad.by.clear();
            }
        }
        if want {
            self.gamepad_check_soon();
        } else {
            for token in [self.gamepads.check.take(), self.gamepads.tick.take()]
                .into_iter()
                .flatten()
            {
                self.loop_handle.remove(token);
            }
        }
        self.publish_gamepads();
    }

    fn gamepad_watch(&mut self, i: usize) {
        if self.gamepads.opens.is_none() {
            self.gamepads.opens = self.gamepad_start_watching();
        }
        let (Some(opens), Some(pad)) = (&self.gamepads.opens, self.gamepads.pads.get_mut(i)) else {
            return;
        };
        for (n, node) in pad.found.nodes.iter().enumerate() {
            // A node we may not read is one the user's games may not either.
            match opens.watch(node) {
                Ok(wd) => pad.wds.push(wd),
                // Reading it unseen would move the pointer during a game.
                Err(e) if n == 0 => {
                    tracing::warn!(error = %e, "gamepad: cannot see other apps open it");
                    break;
                }
                Err(_) => {}
            }
        }
    }

    fn gamepad_start_watching(&self) -> Option<Opens> {
        let opens = Opens::new()
            .and_then(|o| Ok((o.try_clone()?, o)))
            .inspect_err(|e| tracing::warn!(error = %e, "gamepad: cannot see other apps open it"));
        let (fd, opens) = opens.ok()?;
        let source = Generic::new(fd, Interest::READ, PollMode::Level);
        self.loop_handle
            .insert_source(source, |_, _, data| {
                data.state.gamepad_drain_opens();
                Ok(PostAction::Continue)
            })
            .inspect_err(|e| tracing::warn!(error = %e, "gamepad: cannot follow opens"))
            .ok()?;
        Some(opens)
    }

    fn gamepad_unwatch(&mut self, i: usize) {
        let wds = std::mem::take(&mut self.gamepads.pads[i].wds);
        // Two controllers on one adapter share its HID node, and with it the watch.
        let shared = |wd: &i32| self.gamepads.pads.iter().any(|p| p.wds.contains(wd));
        if let Some(opens) = &self.gamepads.opens {
            let alone = wds.into_iter().filter(|wd| !shared(wd));
            alone.for_each(|wd| opens.unwatch(wd));
        }
    }

    fn gamepad_drain_opens(&mut self) {
        let opens = self.gamepads.opens.as_ref();
        let seen = opens.map(Opens::drain).unwrap_or_default();
        self.gamepad_opens(&seen);
    }

    fn gamepad_opens(&mut self, seen: &[Seen]) {
        let mut others = false;
        for event in seen {
            for i in 0..self.gamepads.pads.len() {
                others |= self.gamepad_seen(i, *event);
            }
        }
        if others && self.gamepads.cfg.enabled && self.gamepads.active {
            self.gamepad_check_soon();
        }
    }

    /// Whether what happened on a node says that somebody else came or went.
    fn gamepad_seen(&mut self, i: usize, event: Seen) -> bool {
        let pad = &mut self.gamepads.pads[i];
        match event {
            Seen::Opened(wd) if pad.wds.contains(&wd) => {
                if pad.own.0 > 0 {
                    pad.own.0 -= 1;
                    return false;
                }
                // Let go first, ask who it was afterwards. Many apps only take a
                // look. Ours stays open until then: the kernel can report the
                // close of such an app and ours as one.
                self.gamepad_let_go(i);
                let pad = &mut self.gamepads.pads[i];
                pad.opens = pad.opens.saturating_add(1);
                pad.change += 1;
                if pad.status == Status::Ready {
                    pad.status = Status::Checking;
                }
            }
            Seen::Closed(wd) if pad.wds.contains(&wd) => {
                if pad.own.1 > 0 {
                    pad.own.1 -= 1;
                    if pad.opens == 0 {
                        return false;
                    }
                    pad.unsure = pad.opens;
                    pad.change += 1;
                    return true;
                }
                // The kernel reports two closes in a row as one, so a count
                // of them would stay too high. Look who is left instead.
                (pad.opens, pad.unsure) = (0, 0);
                pad.change += 1;
            }
            Seen::Lost => {
                (pad.opens, pad.unsure) = (0, 0);
                pad.change += 1;
            }
            _ => return false,
        }
        true
    }

    /// Look who has the controllers open once things are quiet for a moment.
    fn gamepad_check_soon(&mut self) {
        if let Some(token) = self.gamepads.check.take() {
            self.loop_handle.remove(token);
        }
        let timer = Timer::from_duration(SETTLE);
        self.gamepads.check = self
            .loop_handle
            .insert_source(timer, |_, _, data| {
                data.state.gamepads.check = None;
                data.state.gamepad_check();
                TimeoutAction::Drop
            })
            .inspect_err(|e| tracing::warn!(error = %e, "gamepad: no timer"))
            .ok();
    }

    fn gamepad_check(&mut self) {
        let asked: Vec<_> = self
            .gamepads
            .pads
            .iter()
            .filter(|p| p.here && p.status != Status::Off)
            .map(|p| (p.id.clone(), p.change, p.found.nodes.clone()))
            .collect();
        let Some(tx) = self.gamepads.tx.clone().filter(|_| !asked.is_empty()) else {
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("gamepad-holders".into())
            .spawn(move || {
                let found = asked
                    .into_iter()
                    .map(|(id, change, nodes)| (id, change, device::holders(&nodes)))
                    .collect();
                let _ = tx.send(Msg::Holders(found));
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "gamepad: cannot look who has it open");
        }
    }

    fn gamepad_message(&mut self, msg: Msg) {
        match msg {
            Msg::Holders(all) => {
                // An app may have closed it just before the look. If ours closed
                // now, the kernel would report the two as one.
                self.gamepad_drain_opens();
                for (id, change, names) in all {
                    self.gamepad_holders(&id, change, names);
                }
                self.publish_gamepads();
            }
            Msg::OpenSettings => {
                if !self.locked() {
                    self.open_settings_at("gamepad", None);
                }
            }
        }
    }

    fn gamepad_holders(&mut self, id: &str, change: u64, names: Vec<String>) {
        let enabled = self.gamepads.cfg.enabled && self.gamepads.active;
        let Some(i) = self.gamepads.pads.iter().position(|p| *p.id == *id) else {
            return;
        };
        let pad = &mut self.gamepads.pads[i];
        // A newer look is on its way, or nobody wants to know any more.
        if pad.change != change || !enabled || !pad.here || pad.status == Status::Off {
            return;
        }
        pad.own = (0, 0);
        // Those we could name have left. Whoever came later is one we cannot name.
        let hidden = std::mem::take(&mut pad.unsure);
        if names.is_empty() && !pad.by.is_empty() {
            pad.opens = pad.opens.saturating_sub(hidden);
        }
        let taken = !names.is_empty() || pad.opens > 0;
        pad.by = names;
        if taken {
            if pad.status != Status::Taken {
                tracing::info!(id, by = ?pad.by, "gamepad: an app has it, letting go");
            }
            pad.status = Status::Taken;
            self.gamepad_close(i);
        } else if pad.source.is_none() {
            self.gamepad_open(i);
        } else {
            pad.status = Status::Ready;
            if pad.mapper.as_ref().is_some_and(Mapper::moving) {
                // The app only took a look, and the stick is still tilted.
                self.gamepad_tick_soon();
            }
        }
    }

    fn gamepad_open(&mut self, i: usize) {
        let pad = &mut self.gamepads.pads[i];
        if pad.wds.is_empty() && !pad.found.nodes.is_empty() {
            pad.status = Status::Failed;
            return;
        }
        let opened = self.gamepad_open_fd(i);
        let pad = &mut self.gamepads.pads[i];
        match opened {
            Ok(token) => {
                pad.source = Some(token);
                pad.status = Status::Ready;
                pad.own.0 += u32::from(pad.stream.is_none());
                tracing::info!(id = %pad.id, "gamepad: ready");
                // Settles `own`.
                self.gamepad_check_soon();
            }
            Err(e) => {
                pad.status = Status::Failed;
                tracing::warn!(id = %pad.id, error = %e, "gamepad: cannot open it");
            }
        }
    }

    fn gamepad_open_fd(&mut self, i: usize) -> std::io::Result<RegistrationToken> {
        use std::os::fd::AsFd;
        let pad = &self.gamepads.pads[i];
        let (fd, abs, keys) = match &pad.stream {
            Some(path) => {
                use std::os::unix::fs::OpenOptionsExt;
                // For writing as well, so the pipe never reports its end.
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
                    .open(path)?;
                (
                    SeatFd::plain(file.into()),
                    map::steam_axes(),
                    [false; map::KEY_CNT],
                )
            }
            None => {
                let session = self
                    .udev
                    .as_ref()
                    .map(|u| &u.session)
                    .ok_or(std::io::ErrorKind::NotConnected)?;
                let fd = SeatFd::open(session, &pad.found.node)?;
                let (abs, keys) = device::state(fd.as_fd())?;
                (fd, abs, keys)
            }
        };
        let mut caps = device::caps(&pad.found, abs);
        caps.mode_switch |= pad.stream.is_some();
        let monotonic = device::use_monotonic_clock(fd.as_fd()).is_ok();
        let mut mapper = Mapper::new(&caps);
        mapper.seed(&abs, &keys);
        let id = pad.id.clone();
        let mut events = Vec::new();
        let source = Generic::new(fd, Interest::READ, PollMode::Level);
        let token = self
            .loop_handle
            .insert_source(source, move |_, fd, data| {
                events.clear();
                let read = device::read(fd.as_fd(), &mut events);
                data.state
                    .gamepad_events(&id, &events, || device::state(fd.as_fd()).ok());
                if let Err(e) = read {
                    // Unplugged, or the seat went to another VT.
                    tracing::debug!(%id, error = %e, "gamepad: reading ended");
                    data.state.gamepad_lost(&id);
                    return Ok(PostAction::Remove);
                }
                Ok(PostAction::Continue)
            })
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let pad = &mut self.gamepads.pads[i];
        pad.mapper = Some(mapper);
        pad.monotonic = monotonic;
        pad.quiet = false;
        Ok(token)
    }

    /// Release what the controller holds and close it.
    fn gamepad_close(&mut self, i: usize) {
        self.gamepad_let_go(i);
        let token = self.gamepads.pads[i].source.take();
        self.gamepads.pads[i].mapper = None;
        if let Some(token) = token {
            let pad = &mut self.gamepads.pads[i];
            pad.own.1 += u32::from(pad.stream.is_none());
            self.loop_handle.remove(token);
        }
    }

    /// The device stopped answering. Its source removes itself.
    fn gamepad_lost(&mut self, id: &str) {
        let Some(i) = self.gamepads.pads.iter().position(|p| *p.id == *id) else {
            return;
        };
        self.gamepad_let_go(i);
        let pad = &mut self.gamepads.pads[i];
        pad.source = None;
        pad.mapper = None;
        pad.status = Status::Failed;
        self.publish_gamepads();
    }

    /// Release every key and button this controller holds down.
    fn gamepad_let_go(&mut self, i: usize) {
        let pad = &mut self.gamepads.pads[i];
        let id = pad.id.clone();
        let talking = pad.voice.is_some();
        let mut out = Vec::new();
        if let Some(mapper) = pad.mapper.as_mut() {
            mapper.let_go(&mut out);
        }
        if talking {
            // Half a sentence is not a request.
            self.cancel_voice();
        }
        self.gamepad_do(&id, &out, now_usec());
    }

    /// The same for every controller, before the lock screen comes up.
    pub(crate) fn gamepads_let_go(&mut self) {
        for i in 0..self.gamepads.pads.len() {
            self.gamepad_let_go(i);
        }
    }

    /// After every step of the main loop. A game can come to the front while a
    /// button is held, and the controller may have nothing new to report.
    pub(crate) fn check_gamepads(&mut self) {
        let holds = |p: &Pad| p.mapper.as_ref().is_some_and(Mapper::holds);
        if self.gamepads.pads.iter().any(holds) && self.gamepad_quiet() {
            self.gamepads_let_go();
        }
    }

    /// The controller is read but must do nothing.
    fn gamepad_quiet(&self) -> bool {
        self.locked()
            || !self.gamepads.cfg.enabled
            || self.shutdown_fade_started.is_some()
            || self.gamepad_yields()
    }

    /// The window in front may be a game.
    fn gamepad_yields(&self) -> bool {
        // The overview covers the window, and it is how to get away from it.
        if self.overview_showing() {
            return false;
        }
        let Some(window) = self.focused_window() else {
            return false;
        };
        let steam = window.toplevel().is_some_and(|t| {
            crate::idle::app_id(t.wl_surface(), |id| id.is_some_and(steam_window))
        });
        // Full screen that the Core made for an ordinary app keeps the app's
        // own controls on screen, so it is not a game's.
        let full =
            crate::layout::is_fullscreen(&window) && !crate::compositor_fullscreen::is_on(&window);
        steam || full && !self.gamepads.cfg.full_screen
    }

    pub(crate) fn gamepad_events(
        &mut self,
        id: &Arc<str>,
        events: &[Raw],
        state: impl Fn() -> Option<device::State>,
    ) {
        if events.is_empty() {
            return;
        }
        let Some(i) = self.gamepads.pads.iter().position(|p| p.id == *id) else {
            return;
        };
        let quiet = self.gamepads.pads[i].status != Status::Ready || self.gamepad_quiet();
        if quiet && !self.gamepads.pads[i].quiet {
            self.gamepad_let_go(i);
        }
        let cfg = self.gamepads.cfg.clone();
        let now = now_usec();
        let mut out = Vec::new();
        let pad = &mut self.gamepads.pads[i];
        pad.quiet = quiet;
        pad.heard = now;
        let Some(mapper) = pad.mapper.as_mut() else {
            return;
        };
        let before = mapper.mode();
        for mut ev in events.iter().copied() {
            // Never trust a stamp from another clock or from long ago.
            if !pad.monotonic || ev.usec > now || now - ev.usec > 1_000_000 {
                ev.usec = now;
            }
            if mapper.event(ev, &cfg, quiet, &mut out) == Next::Resync {
                if let Some((abs, keys)) = state() {
                    mapper.resync(ev.usec, &abs, &keys, &cfg, quiet, &mut out);
                }
            }
        }
        let moving = mapper.moving();
        let switched = mapper.mode() != before;
        let usec = events.last().map_or(now, |e| e.usec);
        let usec = if pad.monotonic && usec <= now {
            usec
        } else {
            now
        };
        if quiet && self.locked() && events.iter().any(|e| e.kind == map::EV_KEY && e.value == 1) {
            // A button wakes the screen. The lock screen gets nothing else.
            self.idle_activity();
        }
        self.gamepad_do(id, &out, usec);
        if moving && !quiet {
            self.gamepad_tick_soon();
        }
        if switched {
            self.publish_gamepads();
        }
    }

    fn gamepad_tick_soon(&mut self) {
        if self.gamepads.tick.is_some() {
            return;
        }
        let timer = Timer::from_duration(TICK);
        self.gamepads.tick = self
            .loop_handle
            .insert_source(timer, |_, _, data| {
                if data.state.gamepad_tick() {
                    TimeoutAction::ToDuration(TICK)
                } else {
                    data.state.gamepads.tick = None;
                    TimeoutAction::Drop
                }
            })
            .inspect_err(|e| tracing::warn!(error = %e, "gamepad: no timer"))
            .ok();
    }

    /// Returns whether anything still moves.
    pub(crate) fn gamepad_tick(&mut self) -> bool {
        if self.gamepad_quiet() {
            self.gamepads_let_go();
            return false;
        }
        let cfg = self.gamepads.cfg.clone();
        let now = now_usec();
        let mut again = false;
        for i in 0..self.gamepads.pads.len() {
            let mut out = Vec::new();
            let pad = &mut self.gamepads.pads[i];
            // An app may have opened it, and who that was is not known yet.
            if pad.status != Status::Ready {
                continue;
            }
            let Some(mapper) = pad.mapper.as_mut().filter(|m| m.moving()) else {
                continue;
            };
            // A controller lying on its stick must not keep the screen on.
            if now.saturating_sub(pad.heard) > RESTING {
                continue;
            }
            mapper.tick(now, &cfg, &mut out);
            again |= mapper.moving();
            let id = pad.id.clone();
            self.gamepad_do(&id, &out, now);
        }
        again
    }

    /// Act as if a mouse and a keyboard had done `out`.
    fn gamepad_do(&mut self, id: &Arc<str>, out: &[Out], usec: u64) {
        let device = PadDevice(id.clone());
        macro_rules! event {
            ($what:expr) => {
                PadEvent {
                    device: device.clone(),
                    usec,
                    what: $what,
                }
            };
        }
        for &one in out {
            let release = matches!(
                one,
                Out::Key(_, false)
                    | Out::Chord(_, false)
                    | Out::Button(_, false)
                    | Out::Voice(false)
                    | Out::ScrollEnd
            );
            // The lock may be due while its timer has not run. Lock first, so
            // that nothing goes down that the lock would leave down.
            if !release && !self.locked() && self.idle_lock_due() {
                self.request_lock();
                self.idle_activity();
            }
            // An earlier one of these may have locked the screen.
            if self.locked() && !release {
                continue;
            }
            let event: InputEvent<PadBackend> = match one {
                Out::Motion(x, y) => InputEvent::PointerMotion {
                    event: event!(Motion(x, y)),
                },
                Out::Button(code, pressed) => InputEvent::PointerButton {
                    event: event!(Button { code, pressed }),
                },
                Out::Key(code, pressed) => InputEvent::Keyboard {
                    event: event!(Key { code, pressed }),
                },
                Out::Chord(chord, pressed) => {
                    if pressed {
                        self.gamepad_press(id, chord, usec);
                    } else {
                        self.gamepad_release(id, chord, usec);
                    }
                    continue;
                }
                Out::Scroll { x, y, finger } => InputEvent::PointerAxis {
                    event: event!(Scroll {
                        x,
                        y,
                        finger,
                        end: false,
                    }),
                },
                Out::ScrollEnd => InputEvent::PointerAxis {
                    event: event!(Scroll {
                        x: 0.0,
                        y: 0.0,
                        finger: true,
                        end: true,
                    }),
                },
                Out::Voice(pressed) => {
                    // Voice knows one way to be held: its key. While Voice is
                    // off there is nothing to press.
                    let key = self.voice.evdev_key();
                    let Some(pad) = self.gamepads.pads.iter_mut().find(|p| p.id == *id) else {
                        continue;
                    };
                    let code = if pressed { key } else { pad.voice.take() };
                    let Some(code) = code else { continue };
                    if pressed {
                        pad.voice = Some(code);
                    }
                    InputEvent::Keyboard {
                        event: event!(Key { code, pressed }),
                    }
                }
                Out::Shell(action) => {
                    // The screen may still show what was there before a GPU loss.
                    if !crate::udev::display_frozen(self, usec) {
                        self.gamepad_action(action);
                    }
                    continue;
                }
            };
            self.process_input_event(event);
        }
    }

    /// Press a recorded shortcut like a hand on the keyboard: its modifiers, then
    /// its key. A modifier that is down already stays whoever's it is.
    fn gamepad_press(&mut self, id: &Arc<str>, chord: Chord, usec: u64) {
        let Some(keyboard) = self.seat.get_keyboard() else {
            return;
        };
        let held = keyboard.modifier_state();
        let key = keyboard.with_xkb_state(self, |ctx| {
            let xkb = ctx.xkb().lock().unwrap();
            // SAFETY: the keymap is only borrowed while the lock is held.
            chord.evdev_key(unsafe { xkb.keymap() }, xkb.active_layout().0)
        });
        let Some(key) = key else {
            tracing::info!("gamepad: the keyboard layout has no key for a recorded shortcut");
            return;
        };
        let codes = [
            (chord.logo && !held.logo).then_some(KEY_LEFTMETA),
            (chord.ctrl && !held.ctrl).then_some(KEY_LEFTCTRL),
            (chord.alt && !held.alt).then_some(KEY_LEFTALT),
            (chord.shift && !held.shift).then_some(KEY_LEFTSHIFT),
            Some(key),
        ];
        if let Some(pad) = self.gamepads.pads.iter_mut().find(|p| p.id == *id) {
            pad.chords.push((chord, Vec::new()));
        }
        for code in codes.into_iter().flatten() {
            // A key may lock the screen or close the controller, and then
            // everything was let go.
            let down = self
                .gamepads
                .pads
                .iter_mut()
                .find(|p| p.id == *id)
                .and_then(|p| p.chords.iter_mut().find(|(c, _)| *c == chord));
            let Some((_, down)) = down else { return };
            down.push(code);
            self.gamepad_do(id, &[Out::Key(code, true)], usec);
        }
    }

    fn gamepad_release(&mut self, id: &Arc<str>, chord: Chord, usec: u64) {
        let Some(pad) = self.gamepads.pads.iter_mut().find(|p| p.id == *id) else {
            return;
        };
        let Some(i) = pad.chords.iter().position(|(c, _)| *c == chord) else {
            return;
        };
        let mut down = pad.chords.remove(i).1;
        // A button still held may count on a modifier of this one, and takes it over.
        down.retain(|code| {
            let needs = |c: &Chord| match *code {
                KEY_LEFTMETA => c.logo,
                KEY_LEFTCTRL => c.ctrl,
                KEY_LEFTALT => c.alt,
                KEY_LEFTSHIFT => c.shift,
                _ => false,
            };
            let other = pad.chords.iter_mut().find(|(c, _)| needs(c));
            // In front of its key, which comes last.
            let hand = |keys: &mut Vec<u32>| keys.insert(keys.len().saturating_sub(1), *code);
            other.map(|(_, keys)| hand(keys)).is_none()
        });
        for code in down.into_iter().rev() {
            self.gamepad_do(id, &[Out::Key(code, false)], usec);
        }
    }

    /// Run a shell action, under the rules of a bound mouse button.
    fn gamepad_action(&mut self, action: ShellAction) {
        if self.idle_lock_due() {
            self.request_lock();
        }
        self.idle_activity();
        if self.locked()
            || self.modal.as_ref().is_some_and(|s| s.alive())
            || self.switcher.is_open()
            || self.agent_watch.is_some()
            || self.voice.held()
            || self.seat.get_pointer().is_some_and(|p| p.is_grabbed())
        {
            return;
        }
        if self.live.connected() {
            self.live_physical(false);
        }
        self.reset_magic();
        self.pending_super_overview = false;
        self.run_binding_action(&Action::Shell(action));
    }

    /// Another VT has the seat, or we have it back.
    pub(crate) fn gamepad_session(&mut self, active: bool) {
        self.gamepads.active = active;
        self.gamepads_settle();
    }

    /// The controllers as JSON for `Core1.Gamepads`.
    fn publish_gamepads(&mut self) {
        let pads: Vec<_> = self
            .gamepads
            .pads
            .iter()
            .map(|p| {
                json!({
                    "id": &*p.id,
                    "name": p.found.name,
                    "kind": p.found.kind(),
                    "status": p.status.name(),
                    "by": p.by,
                    "mouseMode": p.mapper.as_ref().is_some_and(|m| m.mode() == Mode::Mouse),
                    "hid": p.found.hid.as_ref().filter(|_| p.here),
                })
            })
            .collect();
        let json = json!({ "pads": pads }).to_string();
        if json == self.gamepads.published {
            return;
        }
        self.gamepads.published.clone_from(&json);
        self.shared.set_gamepads_json(json);
        if let Some(tx) = self.bus_signal_tx.as_ref() {
            let _ = tx.send(crate::bus::BusSignal::GamepadsChanged);
        }
    }

    /// Say once, ever, that the controller can do this.
    fn gamepad_offer(&mut self) {
        if self.gamepads.offered || self.gamepads.cfg.known {
            return;
        }
        self.gamepads.offered = true;
        let Some((tx, marker)) = self.gamepads.tx.clone().zip(offer_marker()) else {
            return;
        };
        let locked = self.shared.session_locked.clone();
        let _ = std::thread::Builder::new()
            .name("gamepad-offer".into())
            .spawn(move || {
                if marker.exists() {
                    return;
                }
                // At login the notification service starts after the Core.
                for _ in 0..30 {
                    std::thread::sleep(Duration::from_secs(4));
                    if locked.load(std::sync::atomic::Ordering::Acquire) {
                        continue;
                    }
                    match async_io::block_on(offer(&marker)) {
                        Ok(true) => {
                            let _ = tx.send(Msg::OpenSettings);
                            return;
                        }
                        Ok(false) => return,
                        Err(e) => tracing::debug!(error = %e, "gamepad: no notification yet"),
                    }
                }
            });
    }
}

fn offer_marker() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state")))
        .filter(|p| p.is_absolute())?;
    Some(state.join("workspace/gamepad-offered"))
}

/// Show the offer. `true` when the user wants to set it up.
async fn offer(marker: &Path) -> zbus::Result<bool> {
    use futures_lite::StreamExt;
    use zbus::zvariant::Value;
    const NAME: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";
    let conn = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(&conn, NAME, PATH, NAME).await?;
    let mut actions = proxy.receive_signal("ActionInvoked").await?;
    let mut closed = proxy.receive_signal("NotificationClosed").await?;
    let hints = std::collections::HashMap::from([("urgency", Value::from(1u8))]);
    let id: u32 = proxy
        .call(
            "Notify",
            &(
                "Workspace",
                0u32,
                "input-gaming",
                "Game controller connected",
                "You can use your desktop with it: move the pointer, switch workspaces and talk to Voice.",
                vec!["setup", "Set up"],
                hints,
                -1i32,
            ),
        )
        .await?;
    if let Some(dir) = marker.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(marker, b"") {
        tracing::warn!(error = %e, "gamepad: the offer may show again");
    }
    let chosen = async {
        while let Some(message) = actions.next().await {
            let (target, key): (u32, String) = message.body().deserialize()?;
            if target == id {
                return Ok(key == "setup");
            }
        }
        Ok(false)
    };
    let dismissed = async {
        while let Some(message) = closed.next().await {
            let (target, _reason): (u32, u32) = message.body().deserialize()?;
            if target == id {
                return Ok(false);
            }
        }
        Ok(false)
    };
    let late = async {
        async_io::Timer::after(Duration::from_secs(600)).await;
        Ok(false)
    };
    futures_lite::future::or(chosen, futures_lite::future::or(dismissed, late)).await
}

#[cfg(test)]
pub(crate) mod tests;
