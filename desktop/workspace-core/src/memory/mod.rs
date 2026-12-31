//! Low memory warnings. One thread watches how much is free. While the warning is up
//! one lists the apps, and two end those that the user stops, so a press never waits
//! for the list or for the password that another program needs. The Core draws the
//! warning itself (`panel`, `screen`), so nothing has to start when memory is full.
pub(crate) mod apps;
pub(crate) mod code;
mod panel;
mod screen;
mod typed;
mod watch;
mod x11;

use crate::bus::DbusCmd;
use crate::state::WorkspaceCore;
use calloop::channel::Sender;
use smithay::backend::renderer::element::solid::SolidColorBuffer;
use smithay::reexports::wayland_server::Resource;
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) use apps::Target;
pub(crate) use screen::{Asker, News};
use watch::Source;
pub(crate) use x11::{classes_of as x11_classes, Marked};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Gpu,
    Ram,
}

#[derive(Debug)]
pub struct Warning {
    delivered: AtomicBool,
    worse_at: AtomicU64,
    kind: Kind,
    total: u64,
    used: AtomicU64,
    active: AtomicBool,
    end: (async_channel::Sender<()>, async_channel::Receiver<()>),
    stopped: Mutex<HashMap<String, apps::Stopped>>,
}

impl Warning {
    fn new(r: watch::Reading) -> Self {
        Self {
            delivered: false.into(),
            worse_at: 0.into(),
            kind: r.kind,
            total: r.total,
            used: r.used.into(),
            active: true.into(),
            end: async_channel::bounded(1),
            stopped: Mutex::default(),
        }
    }

    fn free(&self) -> u64 {
        self.total.saturating_sub(self.used.load(Ordering::Acquire))
    }

    fn live(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }
}

#[derive(Default)]
pub(crate) struct Monitor {
    limits: Limits,
    source: Option<Source>,
    enabled: bool,
    worker: Option<UnixStream>,
    awake: bool,
    pending: Option<Arc<Warning>>,
    lister: Option<screen::Lister>,
    screen: Option<screen::Screen>,
    /// How many times the user pressed a button in a list.
    presses: u64,
    /// The displays that have the textures for the warning.
    ready: Vec<panel::Ready>,
    /// By screen: the sizes differ, and one that changes is drawn again.
    dim: HashMap<String, SolidColorBuffer>,
    back: Option<SolidColorBuffer>,
}

impl Monitor {
    pub fn awake(&self) -> bool {
        self.awake
    }
    pub fn parked(&self) -> bool {
        self.worker.is_some() && !self.awake
    }

    pub fn primary(
        &mut self,
        device: Option<(std::path::PathBuf, smithay::backend::drm::WeakDrmDeviceFd)>,
        tx: Option<&Sender<DbusCmd>>,
    ) {
        let source = Source::Primary(device);
        if let Some(lister) = &self.lister {
            let _ = lister.asks.send(apps::Ask::Source(source.clone()));
        }
        self.source = Some(source);
        self.ready.clear();
        if self.enabled {
            self.worker = None;
            self.start(tx);
        }
    }

    pub fn nested(&mut self) {
        if cfg!(debug_assertions) {
            self.source =
                std::env::var_os("WORKSPACE_FAKE_MEMORY").map(|p| Source::Nested(p.into()));
        }
    }

    pub fn configure(&mut self, doc: &crate::shellcfg::ConfigDoc, tx: Option<&Sender<DbusCmd>>) {
        use crate::shellcfg::ConfigDoc;
        let enabled = match doc {
            ConfigDoc::Parsed(v) => v
                .pointer("/notifications/memoryWarning")
                .and_then(|b| b.as_bool())
                .unwrap_or(true),
            ConfigDoc::Missing => true,
            ConfigDoc::Failed => return,
        };
        self.enabled = enabled;
        if !enabled {
            self.worker = None;
            self.pending = None;
            self.awake = false;
        } else if self.worker.is_none() {
            self.start(tx);
        }
    }

    fn start(&mut self, tx: Option<&Sender<DbusCmd>>) {
        let (Some(source), Some(tx)) = (self.source.clone(), tx.cloned()) else {
            return;
        };
        let Ok((mut wake, reader)) = UnixStream::pair() else {
            return;
        };
        if wake.set_nonblocking(true).is_ok()
            && (!self.awake || wake.write_all(&[1]).is_ok())
            && std::thread::Builder::new()
                .name("memory".into())
                .spawn(move || watch::run(reader, source, tx))
                .is_ok()
        {
            self.worker = Some(wake);
        }
    }
}

#[derive(PartialEq, Debug)]
enum Route {
    Wait,
    Notify,
    Prompt,
    Quiet,
    Skip,
    /// The last one opened moments ago. Look again after this time.
    Later(Duration),
}

/// How long after one screen the next may open by itself. A runaway program can
/// fill the memory again in seconds. Graphics memory moves up and down in games.
fn pause(kind: Kind) -> Duration {
    Duration::from_secs(match kind {
        Kind::Ram => 5,
        Kind::Gpu => 60,
    })
}

/// For each kind of memory: to keep everything running on a full graphics card
/// says nothing about normal memory.
#[derive(Default)]
struct Limits {
    last_open: HashMap<Kind, Instant>,
    /// When, and how much was free then, in parts of 10000.
    kept: HashMap<Kind, (Instant, u64)>,
}

impl Limits {
    /// The user waits for an app to close. The warning returns if half of what
    /// is still free is used up meanwhile.
    fn aside(&mut self, w: &Warning) {
        w.worse_at.store(w.total - w.free() / 2, Ordering::Release);
    }

    fn keep(&mut self, w: &Warning, now: Instant) {
        // Half of what is left now is worth another message, also if the
        // shortage never ended.
        let free = w.free();
        let left = free.saturating_mul(10000) / w.total;
        self.kept.insert(w.kind, (now, left));
        if free > 0 {
            w.worse_at.store(w.total - free / 2, Ordering::Release);
        }
    }

    fn route(
        &mut self,
        w: &Warning,
        now: Instant,
        locked: bool,
        fullscreen: bool,
        requested: bool,
    ) -> Route {
        if locked {
            return Route::Wait;
        }
        if let Some((at, left)) = self.kept.get(&w.kind).copied() {
            if now.duration_since(at) < Duration::from_secs(600) {
                let now_left = w.free().saturating_mul(10000) / w.total;
                if left > 0 && now_left <= left / 2 {
                    // Normal memory that goes on filling up ends in closed
                    // apps, so that needs the user again.
                    if w.kind == Kind::Ram {
                        self.kept.remove(&w.kind);
                        return Route::Prompt;
                    }
                    self.kept.insert(w.kind, (at, 0));
                    return Route::Quiet;
                }
                if left > 0 {
                    let limit = w.total.saturating_mul(left) / 20000;
                    w.worse_at.store(w.total - limit, Ordering::Release);
                }
                return Route::Skip;
            }
            self.kept.remove(&w.kind);
        }
        if let Some(at) = self.last_open.get(&w.kind).filter(|_| !requested) {
            let wait = pause(w.kind).saturating_sub(now.duration_since(*at));
            if !wait.is_zero() {
                return Route::Later(wait);
            }
        }
        // A game uses all graphics memory it can get, and runs on. Normal
        // memory that is full stops the game too.
        if fullscreen && !requested && w.kind == Kind::Gpu {
            Route::Notify
        } else {
            Route::Prompt
        }
    }
}

impl WorkspaceCore {
    /// Set everything aside that the warning needs. Runs at login, not when
    /// memory is full.
    pub(crate) fn memory_prepare(&mut self) {
        let memory = &self.memory;
        if !memory.enabled || memory.lister.is_some() {
            return;
        }
        let (Some(source), Some(tx)) = (memory.source.clone(), self.dbus_cmd_tx.clone()) else {
            return;
        };
        self.memory.lister = screen::lister(source, self.shared.clone(), tx, &self.text_renderer);
    }

    pub(crate) fn memory_activity(&mut self, active: bool) {
        if self.locked() {
            // It comes back after the unlock.
            if let Some(w) = self.memory.screen.as_ref().map(|s| s.warning().clone()) {
                w.delivered.store(false, Ordering::Release);
                self.memory.limits.last_open.clear();
                self.memory.pending = Some(w);
                self.memory_shut();
            }
        }
        let active = active && !self.locked();
        if self.memory.awake == active {
            return;
        }
        let Some(wake) = self.memory.worker.as_mut() else {
            // An idle timer for a missing worker would fire without end.
            self.memory.awake = false;
            return;
        };
        if wake.write_all(&[active as u8]).is_err() {
            self.memory.worker = None;
            self.memory.awake = false;
            return;
        }
        self.memory.awake = active;
        if active {
            if let Some(w) = self.memory.pending.take() {
                self.memory_warning(w, false);
            }
        }
    }

    pub(crate) fn memory_warning(&mut self, w: Arc<Warning>, requested: bool) {
        if !self.memory.enabled || !w.live() {
            return;
        }
        if let Some(open) = &self.memory.screen {
            if Arc::ptr_eq(open.warning(), &w) {
                return;
            }
            // Normal memory comes first: without it nothing runs on.
            if open.warning().live() && w.kind == Kind::Gpu {
                self.memory_later(pause(Kind::Ram), |state| state.memory_warning(w, false));
                return;
            }
        }
        let Some(tx) = self.dbus_cmd_tx.clone() else {
            return;
        };
        let fullscreen = self.space.elements().any(crate::barhide::is_fullscreen);
        let now = Instant::now();
        let route = self.memory.limits.route(
            &w,
            now,
            !self.memory.awake || self.locked(),
            fullscreen,
            requested,
        );
        // Each time graphics memory runs low it says so once. For normal memory
        // a second message means that it got worse.
        if !requested
            && w.kind == Kind::Gpu
            && !matches!(route, Route::Wait | Route::Quiet | Route::Later(_))
            && w.delivered.swap(true, Ordering::AcqRel)
        {
            return;
        }
        match route {
            Route::Wait => self.memory.pending = Some(w),
            Route::Quiet => self.memory_notice(w, tx, true),
            Route::Skip => {}
            Route::Later(wait) => {
                self.memory_later(wait, move |state| state.memory_warning(w, false));
            }
            Route::Notify => self.memory_notice(w, tx, false),
            Route::Prompt => {
                self.memory_shut();
                self.memory.limits.last_open.insert(w.kind, now);
                if !self.memory_open(w.clone()) {
                    self.memory_notice(w, tx, false);
                }
            }
        }
    }

    fn memory_notice(&self, w: Arc<Warning>, tx: Sender<DbusCmd>, quiet: bool) {
        let locked = self.shared.session_locked.clone();
        // "None" as the alert sound silences this one too.
        notify(
            w,
            tx,
            locked,
            None,
            quiet,
            quiet || self.alerts_are_silent(),
        );
    }

    /// Ask the windows of these processes to close, as their close button does.
    /// Only the listing thread sends this, and only while its warning is up.
    pub(crate) fn memory_close(
        &mut self,
        warning: Arc<Warning>,
        pids: Vec<(u32, Arc<std::os::fd::OwnedFd>)>,
        force: bool,
        reply: std::sync::mpsc::Sender<bool>,
    ) {
        let current = self.memory.screen.as_ref().map(|s| s.warning());
        if !self.memory.enabled
            || self.locked()
            || !current.is_some_and(|w| Arc::ptr_eq(w, &warning) && w.live())
        {
            return;
        }
        let mut closed = false;
        if !force {
            for win in self.shared.windows_snapshot() {
                if !pids
                    .iter()
                    .any(|(pid, fd)| *pid == win.pid && crate::authz::pidfd_alive(fd))
                {
                    continue;
                }
                let Some((window, _)) = self.window_by_id(win.id) else {
                    continue;
                };
                let Some(top) = window.toplevel() else {
                    continue;
                };
                let peer = top
                    .wl_surface()
                    .client()
                    .and_then(|c| c.get_credentials(&self.display_handle).ok());
                if peer.is_some_and(|p| {
                    self.client_pid_of(&window) == win.pid
                        && p.uid == smithay::reexports::rustix::process::geteuid().as_raw()
                }) {
                    top.send_close();
                    closed = true;
                }
            }
        }
        let _ = reply.send(closed);
    }
}

// A notification click can only open a still-current prompt. It never
// authorizes a stop. Critical banners are visible above fullscreen windows.
/// Cut the X11 app `pid` off from its display, while `app` still holds that
/// process. See [`crate::forceclose`].
pub(crate) fn disconnect_x11(pid: u32, app: &std::os::fd::OwnedFd) {
    x11::disconnect(pid, app);
}

fn notify(
    w: Arc<Warning>,
    tx: Sender<DbusCmd>,
    locked: Arc<AtomicBool>,
    closing: Option<Vec<Arc<std::os::fd::OwnedFd>>>,
    quiet: bool,
    silent: bool,
) {
    let _ = std::thread::Builder::new()
        .name("memory-notice".into())
        .spawn(move || {
            let after_close = closing.is_some();
            if let Some(handles) = closing {
                std::thread::sleep(Duration::from_secs(5));
                if !handles.iter().any(crate::authz::pidfd_alive) {
                    return;
                }
            }
            if !w.live() {
                return;
            }
            if locked.load(Ordering::Acquire) {
                if !quiet {
                    let _ = tx.send(DbusCmd::MemoryWarning(w, false));
                }
                return;
            }
            let summary = match w.kind {
                Kind::Gpu => "Your graphics memory is almost full",
                Kind::Ram => "Your memory is almost full",
            };
            let body = if after_close {
                "If the app is still running, you can force it to stop."
            } else {
                "Your desktop may slow down and apps may close."
            };
            let result = zbus::block_on(futures_lite::future::race(
                action(summary, body, &w, quiet, silent),
                async {
                    async_io::Timer::after(Duration::from_secs(60)).await;
                    Ok(false)
                },
            ));
            if matches!(result, Ok(true)) && w.live() {
                let _ = tx.send(DbusCmd::MemoryWarning(w, true));
            }
        });
}

async fn action(
    summary: &str,
    body: &str,
    warning: &Warning,
    quiet: bool,
    silent: bool,
) -> zbus::Result<bool> {
    use futures_lite::StreamExt;
    let conn = zbus::Connection::session().await?;
    let proxy = zbus::Proxy::new(
        &conn,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )
    .await?;
    let mut actions = proxy.receive_signal("ActionInvoked").await?;
    let mut closed = proxy.receive_signal("NotificationClosed").await?;
    let hints = HashMap::from([
        (
            "urgency",
            zbus::Variant::from(if quiet { 0u8 } else { 2u8 }),
        ),
        ("suppress-sound", zbus::Variant::from(silent)),
        (
            "sound-file",
            zbus::Variant::from(crate::sounds::warning_file()),
        ),
    ]);
    let id: u32 = proxy
        .call(
            "Notify",
            &(
                "Workspace",
                0u32,
                "dialog-warning",
                summary,
                body,
                if quiet {
                    vec![]
                } else {
                    vec!["review", "Review apps"]
                },
                hints,
                30000i32,
            ),
        )
        .await?;
    if quiet {
        return Ok(false);
    }
    let selected = async {
        while let Some(message) = actions.next().await {
            let (target, key): (u32, String) = message.body().deserialize()?;
            if target == id {
                return Ok(key == "review");
            }
        }
        Ok(false)
    };
    let expired = async {
        let _ = warning.end.1.recv().await;
        let _: () = proxy.call("CloseNotification", &(id,)).await?;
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
    futures_lite::future::or(selected, futures_lite::future::race(expired, dismissed)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_parks_off_seat_and_during_lock_and_exits_when_disabled() {
        use crate::shellcfg::ConfigDoc;
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let (tx, _rx) = calloop::channel::channel();
        state.memory.source = Some(Source::Nested("/dev/null".into()));
        state.memory.configure(&ConfigDoc::Missing, Some(&tx));
        state.reload_idle(&ConfigDoc::Missing);
        assert!(state.memory.awake());
        state.idle_session_active(false);
        state.idle_activity();
        assert!(state.memory.parked());
        state.idle_session_active(true);
        assert!(state.memory.awake());
        state.cover_session();
        state.idle_activity();
        assert!(state.memory.parked());
        let off = ConfigDoc::Parsed(serde_json::json!({"notifications":{"memoryWarning":false}}));
        state.memory.configure(&off, Some(&tx));
        assert!(state.memory.worker.is_none());
    }

    #[test]
    fn a_worker_that_does_not_start_again_leaves_no_idle_timer() {
        use crate::shellcfg::ConfigDoc;
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let (tx, _rx) = calloop::channel::channel();
        state.memory.source = Some(Source::Nested("/dev/null".into()));
        state.memory.configure(&ConfigDoc::Missing, Some(&tx));
        state.reload_idle(&ConfigDoc::Missing);
        assert!(state.memory.awake());
        state.memory.primary(None, None);
        assert!(state.memory.worker.is_none());
        state.memory_activity(false);
        assert!(!state.memory.awake());
    }

    fn warning(kind: Kind, used: u64) -> Warning {
        Warning::new(watch::Reading {
            kind,
            total: 100,
            used,
        })
    }

    #[test]
    fn after_keep_only_a_worse_shortage_comes_back() {
        let now = Instant::now();
        let mut limits = Limits::default();
        limits.keep(&warning(Kind::Gpu, 92), now);
        let mut route = |seconds, kind, used| {
            limits.route(
                &warning(kind, used),
                now + Duration::from_secs(seconds),
                false,
                false,
                false,
            )
        };
        // That says nothing about normal memory.
        assert_eq!(route(5, Kind::Ram, 92), Route::Prompt);
        assert_eq!(route(5, Kind::Gpu, 92), Route::Skip);
        // Graphics memory says it once, in a notice.
        assert_eq!(route(10, Kind::Gpu, 96), Route::Quiet);
        assert_eq!(route(599, Kind::Gpu, 99), Route::Skip);
        assert_eq!(route(600, Kind::Gpu, 99), Route::Prompt);
        // Normal memory opens the screen again, as often as half is used up.
        let first = warning(Kind::Ram, 92);
        limits.keep(&first, now);
        assert_eq!(first.worse_at.load(Ordering::Acquire), 96);
        // Also over a game.
        let mut route = |used| limits.route(&warning(Kind::Ram, used), now, false, true, false);
        assert_eq!(route(95), Route::Skip);
        assert_eq!(route(96), Route::Prompt);
    }

    #[test]
    fn a_second_screen_waits_for_a_moment() {
        let now = Instant::now();
        let mut limits = Limits {
            last_open: [Kind::Ram, Kind::Gpu].map(|kind| (kind, now)).into(),
            ..Default::default()
        };
        let mut route = |kind, seconds, requested| {
            limits.route(
                &warning(kind, 92),
                now + Duration::from_secs(seconds),
                false,
                false,
                requested,
            )
        };
        let later = |seconds| Route::Later(Duration::from_secs(seconds));
        assert_eq!(route(Kind::Ram, 1, false), later(4));
        assert_eq!(route(Kind::Ram, 5, false), Route::Prompt);
        assert_eq!(route(Kind::Gpu, 5, false), later(55));
        // A click on the notification opens it at once.
        assert_eq!(route(Kind::Gpu, 5, true), Route::Prompt);
    }

    #[test]
    fn a_warning_waits_behind_the_lock_and_returns_after_it() {
        let mut limits = Limits::default();
        let now = Instant::now();
        let w = warning(Kind::Ram, 92);
        assert_eq!(limits.route(&w, now, true, false, false), Route::Wait);
        limits.keep(&w, now);
        w.used.store(98, Ordering::Release);
        assert_eq!(limits.route(&w, now, true, false, false), Route::Wait);
        assert_eq!(limits.route(&w, now, false, false, false), Route::Prompt);
    }

    #[test]
    fn a_full_memory_shows_up_over_fullscreen_apps_too() {
        let mut limits = Limits::default();
        let now = Instant::now();
        for (kind, route) in [(Kind::Ram, Route::Prompt), (Kind::Gpu, Route::Notify)] {
            assert_eq!(
                limits.route(&warning(kind, 92), now, false, true, false),
                route
            );
        }
    }

    #[test]
    fn lock_wins_over_review_and_fullscreen() {
        let w = Warning::new(watch::Reading {
            kind: Kind::Gpu,
            total: 100,
            used: 92,
        });
        let route = |locked, full, requested| {
            Limits::default().route(&w, Instant::now(), locked, full, requested)
        };
        assert_eq!(route(true, true, true), Route::Wait);
        assert_eq!(route(false, true, false), Route::Notify);
        assert_eq!(route(false, true, true), Route::Prompt);
        assert_eq!(route(false, false, false), Route::Prompt);
    }
}
