//! Low memory warnings. The monitor never walks /proc. Only the private
//! control thread of a memory prompt can list apps or request a close.
pub(crate) mod apps;
mod watch;
mod x11;

use crate::bus::{DbusCmd, PromptMode};
use crate::state::WorkspaceCore;
use calloop::channel::Sender;
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::reexports::wayland_server::Resource;
use std::collections::HashMap;
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(crate) const SILENCE: Duration = Duration::from_secs(10);
pub(crate) use apps::Target;
use watch::Source;
pub(crate) use x11::{classes_of as x11_classes, Marked};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Gpu,
    Ram,
}

#[derive(Debug)]
pub struct Warning {
    born: Instant,
    heartbeat: AtomicU64,
    fallback: AtomicBool,
    delivered: AtomicBool,
    worse_at: AtomicU64,
    kind: Kind,
    total: u64,
    used: AtomicU64,
    active: AtomicBool,
    end: (async_channel::Sender<()>, async_channel::Receiver<()>),
    background: AtomicU32,
    stopped: Mutex<HashMap<String, apps::Stopped>>,
}

impl Warning {
    fn new(r: watch::Reading) -> Self {
        Self {
            born: Instant::now(),
            heartbeat: 0.into(),
            fallback: false.into(),
            delivered: false.into(),
            worse_at: 0.into(),
            kind: r.kind,
            total: r.total,
            used: r.used.into(),
            active: true.into(),
            background: 0.into(),
            end: async_channel::bounded(1),
            stopped: Mutex::default(),
        }
    }

    fn touch(&self) {
        self.heartbeat
            .store(self.born.elapsed().as_millis() as u64, Ordering::Release);
    }

    fn remaining(&self, now: Instant) -> Duration {
        let last = Duration::from_millis(self.heartbeat.load(Ordering::Acquire));
        SILENCE.saturating_sub(now.duration_since(self.born).saturating_sub(last))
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
    // Keep the receiver alive so CancelPrompt can upgrade the sender on lock.
    reply: Option<async_channel::Receiver<String>>,
    source: Option<Source>,
    enabled: bool,
    worker: Option<UnixStream>,
    awake: bool,
    pending: Option<Arc<Warning>>,
    pub session: Option<apps::Session>,
    pub token: Option<String>,
    /// By screen: size and colour differ, and one that changes is drawn again.
    dim: HashMap<String, SolidColorBuffer>,
    pub current: Option<Arc<Warning>>,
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
        self.source = Some(Source::Primary(device));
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
}

#[derive(Default)]
struct Limits {
    last_open: Option<Instant>,
    kept: Option<(Instant, u64)>,
}

impl Limits {
    // An interrupted prompt can return as a notification. A worsening
    // shortage during a dismissal still goes through the quiet limit.
    fn resume_notice(&self, w: &Warning) -> bool {
        self.kept.is_none() && w.delivered.load(Ordering::Acquire) && w.live()
    }

    fn keep(&mut self, w: &Warning, now: Instant) {
        // A further loss of half the remaining headroom warrants one
        // silent notice, even if the original shortage never cleared.
        let free = w.free();
        self.kept = Some((now, free.saturating_mul(10000) / w.total));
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
        if let Some((at, left)) = self.kept {
            if now.duration_since(at) < Duration::from_secs(600) {
                if left > 0 && w.free().saturating_mul(10000) / w.total <= left / 2 {
                    self.kept = Some((at, 0));
                    return Route::Quiet;
                }
                if left > 0 {
                    let limit = w.total.saturating_mul(left) / 20000;
                    w.worse_at.store(w.total - limit, Ordering::Release);
                }
                return Route::Skip;
            }
            self.kept = None;
        }
        // A user can reopen after the five-second polite close interval.
        if self.last_open.is_some_and(|t| {
            now.duration_since(t) < Duration::from_secs(if requested { 4 } else { 60 })
        }) {
            return Route::Skip;
        }
        if fullscreen && !requested {
            Route::Notify
        } else {
            Route::Prompt
        }
    }
}

impl Monitor {
    pub fn keep(&mut self, token: &str) {
        if self.token.as_deref() == Some(token) {
            if let Some(w) = &self.current {
                self.limits.keep(w, Instant::now());
                // The user has answered: no notice after the prompt.
                w.fallback.store(true, Ordering::Release);
            }
        }
    }

    pub fn remaining(&self, token: &str) -> Option<Duration> {
        (self.token.as_deref() == Some(token))
            .then(|| self.current.as_ref().map(|w| w.remaining(Instant::now())))
            .flatten()
    }
}

impl WorkspaceCore {
    pub(crate) fn memory_activity(&mut self, active: bool) {
        if self.locked() {
            if let Some(w) = &self.memory.current {
                // Resume an interrupted prompt through a notification.
                self.memory.pending = Some(w.clone());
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
                if self.memory.limits.resume_notice(&w) {
                    if let Some(tx) = self.dbus_cmd_tx.clone() {
                        self.memory_notice(w, tx, false);
                    }
                } else {
                    self.memory_warning(w, false);
                }
            }
        }
    }

    pub(crate) fn memory_warning(&mut self, w: Arc<Warning>, requested: bool) {
        if !self.memory.enabled || !w.live() {
            return;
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
        // A worsening episode may send a silent update. Only a new
        // episode can open another automatic prompt after the cooldown.
        if !requested
            && route != Route::Wait
            && w.delivered.swap(true, Ordering::AcqRel)
            && route != Route::Quiet
        {
            return;
        }
        match route {
            Route::Wait => self.memory.pending = Some(w),
            Route::Quiet => self.memory_notice(w, tx, true),
            Route::Skip => {}
            Route::Notify => self.memory_notice(w, tx, false),
            Route::Prompt if self.pending_confirm.is_some() || self.agent_watch.is_some() => {
                if !requested {
                    self.memory_notice(w, tx, false)
                }
            }
            Route::Prompt => {
                let Some(source) = self.memory.source.clone() else {
                    return;
                };
                self.memory.limits.last_open = Some(now);
                w.touch();
                self.memory.session = Some(apps::Session::new(
                    w.clone(),
                    self.shared.clone(),
                    source,
                    self.alerts_are_silent(),
                ));
                let (reply, rx) = async_channel::bounded(1);
                self.memory.reply = Some(rx);
                self.spawn_prompt_ui("", "", reply, PromptMode::Memory);
                if self.memory.session.take().is_some() {
                    self.memory.reply = None;
                    self.memory_fallback(w);
                } else {
                    self.warning_sound();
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

    fn memory_fallback(&self, w: Arc<Warning>) {
        if !self.locked()
            && self.memory.enabled
            && w.live()
            && !w.fallback.swap(true, Ordering::AcqRel)
        {
            if let Some(tx) = self.dbus_cmd_tx.clone() {
                self.memory_notice(w, tx, false);
            }
        }
    }

    pub(crate) fn memory_finished(&mut self, token: &str, shown: bool) {
        if self.memory.token.as_deref() != Some(token) {
            return;
        }
        self.memory.token = None;
        self.memory.reply = None;
        self.memory.dim.clear();
        if let Some(w) = self.memory.current.take() {
            if !shown {
                self.memory_fallback(w);
            }
        }
    }

    // Only the reader of this particular modal can ask. A request never
    // contains an app-supplied window id or a process id from the UI.
    pub(crate) fn memory_close(
        &mut self,
        token: String,
        pids: Vec<(u32, Arc<std::os::fd::OwnedFd>)>,
        force: bool,
        reply: std::sync::mpsc::Sender<bool>,
    ) {
        if !self.memory.enabled
            || self.locked()
            || self.modal_ns.as_ref() != Some(&token)
            || self.memory.token.as_ref() != Some(&token)
            || !self.memory.current.as_ref().is_some_and(|w| w.live())
            || !self.modal.as_ref().is_some_and(|s| s.is_alive())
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

    pub(crate) fn memory_dim(
        &mut self,
        output: &smithay::output::Output,
    ) -> Option<SolidColorRenderElement> {
        if self.memory.token.is_none() || self.memory.token != self.modal_ns {
            return None;
        }
        let modal = self.modal.as_ref()?;
        let primary = smithay::desktop::layer_map_for_output(output)
            .layer_for_surface(modal, smithay::desktop::WindowSurfaceType::TOPLEVEL)
            .is_some();
        let size = self.space.output_geometry(output)?.size;
        // Only the central panel needs a client buffer, even on a 4K screen.
        let color = if primary {
            let [_, r, g, b] = self
                .memory
                .current
                .as_ref()?
                .background
                .load(Ordering::Acquire)
                .to_be_bytes();
            [r as f32 / 255., g as f32 / 255., b as f32 / 255., 1.]
        } else {
            [0.0, 0.0, 0.0, 0.65]
        };
        let dim = self
            .memory
            .dim
            .entry(output.name())
            .or_insert_with(|| SolidColorBuffer::new(size, color));
        dim.update(size, color);
        Some(SolidColorRenderElement::from_buffer(
            dim,
            (0, 0),
            output.current_scale().fractional_scale(),
            1.0,
            smithay::backend::renderer::element::Kind::Unspecified,
        ))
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

    #[test]
    fn keep_survives_recovery_and_limits_even_a_different_shortage() {
        let now = Instant::now();
        let mut limits = Limits::default();
        let warning = |kind, used| {
            Warning::new(watch::Reading {
                kind,
                total: 100,
                used,
            })
        };
        let first = warning(Kind::Gpu, 92);
        limits.keep(&first, now);
        let mut route = |seconds, used| {
            limits.route(
                &warning(Kind::Ram, used),
                now + Duration::from_secs(seconds),
                false,
                false,
                false,
            )
        };
        assert_eq!(route(5, 92), Route::Skip);
        assert_eq!(route(10, 96), Route::Quiet);
        assert_eq!(route(599, 99), Route::Skip);
        assert_eq!(route(600, 99), Route::Prompt);
        let mut limits = Limits {
            last_open: Some(now),
            ..Default::default()
        };
        assert_eq!(limits.route(&first, now, false, false, true), Route::Skip);
        assert_eq!(
            limits.route(&first, now + Duration::from_secs(5), false, false, true),
            Route::Prompt
        );
        assert_eq!(
            limits.route(&first, now + Duration::from_secs(20), false, false, false),
            Route::Skip
        );
    }

    #[test]
    fn only_a_current_memory_prompt_gets_a_rolling_deadline() {
        let w = Arc::new(Warning::new(watch::Reading {
            kind: Kind::Ram,
            total: 100,
            used: 95,
        }));
        let mut monitor = Monitor {
            token: Some("one".into()),
            current: Some(w.clone()),
            ..Default::default()
        };
        assert_eq!(monitor.remaining("other"), None);
        assert_eq!(w.remaining(w.born + SILENCE), Duration::ZERO);
        w.heartbeat.store(8500, Ordering::Release);
        assert_eq!(w.remaining(w.born + SILENCE), Duration::from_millis(8500));
        // Neither does a notice follow the answer to it.
        monitor.keep("other");
        assert!(!w.fallback.load(Ordering::Acquire));
        monitor.keep("one");
        assert!(w.fallback.load(Ordering::Acquire));
    }

    #[test]
    fn unlock_never_promotes_a_quiet_update_to_a_critical_notice() {
        let w = Warning::new(watch::Reading {
            kind: Kind::Gpu,
            total: 100,
            used: 92,
        });
        let mut limits = Limits::default();
        w.delivered.store(true, Ordering::Release);
        assert!(limits.resume_notice(&w));
        let now = Instant::now();
        limits.keep(&w, now);
        w.used.store(98, Ordering::Release);
        assert_eq!(limits.route(&w, now, true, false, false), Route::Wait);
        assert!(!limits.resume_notice(&w));
        assert_eq!(limits.route(&w, now, false, false, false), Route::Quiet);
        assert!(!limits.resume_notice(&w));
        assert_eq!(limits.route(&w, now, false, false, false), Route::Skip);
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
