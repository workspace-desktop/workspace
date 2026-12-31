//! Optional reads for a single focused window. Only the worker connects to
//! a bus. The compositor owns the shutdown end of each read.
pub(crate) mod bus;
use super::*;
#[cfg(test)]
pub(super) use bus::fake;
use eyes::Picture;
use smithay::{
    desktop::{layer_map_for_output, PopupManager, Window},
    reexports::{
        rustix::event::{poll, PollFd, PollFlags},
        wayland_server::{DisplayHandle, Resource},
    },
    wayland::shell::wlr_layer::Layer,
};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::Arc;

// The Wayland backend owns this socket until it removes the client.
// Only use its number on the display thread, while the client is registered.
// SO_PEERPIDFD pins the original peer, even if its process id was reused.
pub(crate) struct PeerSocket(std::os::fd::RawFd);

impl PeerSocket {
    pub fn new(stream: &UnixStream) -> Self {
        Self(stream.as_raw_fd())
    }

    pub fn pin(&self) -> Option<OwnedFd> {
        let mut fd = -1i32;
        let mut len = std::mem::size_of_val(&fd) as libc::socklen_t;
        // SAFETY: getsockopt receives writable storage for one int. Linux
        // returns a new descriptor for the original peer even after PID reuse.
        unsafe {
            if libc::getsockopt(
                self.0,
                libc::SOL_SOCKET,
                libc::SO_PEERPIDFD,
                (&mut fd as *mut i32).cast(),
                &mut len,
            ) == 0
                && fd >= 0
            {
                Some(OwnedFd::from_raw_fd(fd))
            } else {
                None
            }
        }
    }
}
pub(crate) fn alive(fd: &impl std::os::fd::AsFd) -> bool {
    matches!(
        poll(
            &mut [PollFd::new(fd, PollFlags::IN)],
            Some(&Default::default())
        ),
        Ok(0)
    )
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Geometry {
    pid: u32,
    pub(crate) serial: u64,
    // xdg and surface coordinates differ when the app draws shadows.
    xdg: (i32, i32),
    surface: (i32, i32),
    inset: (i32, i32),
}

impl Geometry {
    pub(crate) fn read(
        win: &Window,
        dh: &DisplayHandle,
        info: &WindowInfo,
        pin: &OwnedFd,
    ) -> Option<Self> {
        let surface = win.toplevel()?.wl_surface();
        if !info.focused
            || !alive(pin)
            || info.title.is_empty()
            || PopupManager::popups_for_surface(surface).next().is_some()
        {
            return None;
        }
        let (title, app) = crate::overview::window_metadata(win);
        let same = eyes::described(info.window, &title, &app);
        if same.title != info.title || same.app != info.app || !eyes::allowed(&title, &app) {
            return None;
        }
        Self::size(win, dh)
    }

    /// Where the window lies in its surface, and whose it is.
    pub(super) fn size(win: &Window, dh: &DisplayHandle) -> Option<Self> {
        let surface = win.toplevel()?.wl_surface();
        let credentials = dh.get_client(surface.id()).ok()?.get_credentials(dh).ok()?;
        if credentials.pid <= 0
            || credentials.uid != smithay::reexports::rustix::process::geteuid().as_raw()
        {
            return None;
        }
        let geo = win.geometry();
        let size = smithay::wayland::compositor::with_states(surface, |states| {
            states
                .data_map
                .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()?
                .lock()
                .ok()?
                .surface_size()
        })?;
        if !eyes::Rect::from_size(size).contains_rect(geo) {
            return None;
        }
        Some(Self {
            pid: credentials.pid as u32,
            serial: 0,
            xdg: (geo.size.w, geo.size.h),
            surface: (size.w, size.h),
            inset: (geo.loc.x, geo.loc.y),
        })
    }
    pub(super) fn pid(&self) -> u32 {
        self.pid
    }

    /// A place in the picture, from the top left corner of the window.
    pub(super) fn local(&self, w: &WindowInfo, at: Point) -> (f32, f32) {
        (
            (at.x - w.area.x) * self.xdg.0 as f32 / w.area.w,
            (at.y - w.area.y) * self.xdg.1 as f32 / w.area.h,
        )
    }

    fn viewport(&self, origin: (i32, i32), size: (i32, i32)) -> Option<Area> {
        // Firefox reports the visible root at the xdg inset. GTK 3
        // reports the whole surface including the shadows.
        let (x, y) = if size == self.xdg && (origin == (0, 0) || origin == self.inset) {
            origin
        } else if size == self.surface && origin == (0, 0) {
            self.inset
        } else {
            return None;
        };
        (x.unsigned_abs() <= 256 && y.unsigned_abs() <= 256).then_some(Area {
            x: x as f32,
            y: y as f32,
            w: self.xdg.0 as f32,
            h: self.xdg.1 as f32,
        })
    }
}

// A hidden compositor closes this socket when the app ends or the next
// picture is ready.
#[derive(Clone)]
pub(crate) struct Watch(pub Arc<UnixStream>);
impl PartialEq for Watch {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Picture {
    /// `exact` also refuses if the app has drawn anything since this picture.
    pub(super) fn controls(
        &self,
        core: &WorkspaceCore,
        window: u64,
        exact: bool,
    ) -> Option<Geometry> {
        let [w] = self.windows.as_slice() else {
            return None;
        };
        if w.window != window
            || !w.focused
            || hands::terminal(core, self, w)
            || !core.live_unobstructed()
        {
            return None;
        }
        match &self.place {
            Place::Screen { .. } => return None,
            Place::Hidden { run } => {
                if core.shared.agents.live_number(run).is_none() || !alive(&*self.watch.as_ref()?.0)
                {
                    return None;
                }
                return self.geometry.clone();
            }
            Place::Window { window: id } if *id == window => {}
            _ => return None,
        }
        let (out, rect, ..) = self.output.as_ref()?;
        if !self.matches_scene(core, exact) || hands::menu_root(core).is_some() {
            return None;
        }
        let (win, _) = core.window_by_id(window.try_into().ok()?)?;
        let surface = win.toplevel()?.wl_surface();
        if core.focused_window().as_ref() != Some(&win) || core.live.fields.terminal(&win) {
            return None;
        }
        let client = surface.client()?;
        let pin = client
            .get_data::<crate::state::ClientState>()?
            .wayland_peer
            .as_ref()?
            .pin()?;
        for above in core.space.elements().rev().take_while(|v| **v != win) {
            if crate::layout::is_covered(above) {
                continue;
            }
            let mut bounds = above.bbox_with_popups();
            bounds.loc += core.space.element_location(above)? - above.geometry().loc;
            if bounds.overlaps(self.bounds) {
                return None;
            }
        }
        let layers = layer_map_for_output(out);
        for layer in layers
            .layers_on(Layer::Overlay)
            .chain(layers.layers_on(Layer::Top))
        {
            if core.reveal.suppress_frame(layer) {
                continue;
            }
            let mut bounds = layers.layer_geometry(layer)?;
            bounds.loc += rect.loc;
            if bounds.overlaps(self.bounds) {
                return None;
            }
        }
        Geometry::read(&win, &core.display_handle, w, &pin)
    }
}

use std::{
    io::{self, BufRead, Read},
    path::PathBuf,
    process::{Command, Stdio},
    sync::OnceLock,
};

// The session can shut down a guard even while a worker is still
// waiting for the launcher's address. No worker owns the setting.
struct Desktop {
    since: Instant,
    parent: UnixStream,
    path: Arc<OnceLock<Option<PathBuf>>>,
}
/// After no address, Core starts no new process for this long.
const ADDRESS_AGAIN: Duration = Duration::from_secs(10);

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.parent.shutdown(std::net::Shutdown::Both);
    }
}
impl Desktop {
    fn start() -> Option<Self> {
        let (parent, child) = UnixStream::pair().ok()?;
        parent.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
        let stdin = child.try_clone().ok()?;
        std::thread::Builder::new()
            .name("live-access".into())
            .spawn(move || {
                if let Ok(exe) = std::env::current_exe() {
                    let mut command = Command::new(exe.with_file_name("workspace-agent"));
                    crate::state::usual_memory_score(&mut command);
                    let _ = command
                        .arg("--live-access")
                        .stdin(OwnedFd::from(stdin))
                        .stdout(OwnedFd::from(child))
                        .stderr(Stdio::null())
                        .status();
                }
            })
            .ok()?;
        Some(Self {
            since: Instant::now(),
            parent,
            path: Arc::default(),
        })
    }

    /// It gave no address, and that was a while ago. Another one may.
    fn failed(&self) -> bool {
        self.path.get() == Some(&None) && self.since.elapsed() > ADDRESS_AGAIN
    }

    fn address(parent: UnixStream) -> Option<PathBuf> {
        let mut line = String::new();
        io::BufReader::new(parent.take(109))
            .read_line(&mut line)
            .ok()?;
        let path = PathBuf::from(line.strip_suffix('\n')?);
        path.is_absolute().then_some(path)
    }
}

struct ReadRequest {
    window: u64,
    frame: u64,
    pending: Option<async_channel::Receiver<ControlGrant>>,
    _close: UnixStream,
    until: Instant,
    seen: bus::Seen,
}

#[derive(Default)]
pub(super) struct Reads {
    workers: Arc<()>,
    desktop: Option<Desktop>,
    active: HashMap<TaskId, ReadRequest>,
    wake: Option<(calloop::ping::Ping, RegistrationToken)>,
    #[cfg(test)]
    pub test_bus: Option<PathBuf>,
}
type Source = Box<dyn FnOnce() -> Option<PathBuf> + Send>;

impl Reads {
    /// The bus with the controls of these apps. Only a worker may wait for it.
    pub fn source(
        &mut self,
        core: &WorkspaceCore,
        place: &Place,
    ) -> Option<(Arc<()>, Source, calloop::ping::Ping)> {
        if Arc::strong_count(&self.workers) > 4 {
            return None;
        }
        let slot = self.workers.clone();
        let wake = self.wake(core)?;
        #[cfg(test)]
        if !matches!(place, Place::Hidden { .. }) {
            let socket = self.test_bus.clone()?;
            return Some((slot, Box::new(move || Some(socket)), wake));
        }
        if let Place::Hidden { run } = place {
            let services = core.shared.agents.live_services(run)?;
            let run = run.clone();
            let dir =
                PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(format!("ws-a-{run}"));
            let socket = move || {
                services.upgrade()?.access(&run, &dir);
                Some(dir.join("at-spi/bus"))
            };
            return Some((slot, Box::new(socket), wake));
        }
        if self.desktop.as_ref().is_none_or(Desktop::failed) {
            self.desktop = Some(Desktop::start()?);
        }
        let guard = self.desktop.as_ref()?;
        let (path, parent) = (guard.path.clone(), guard.parent.try_clone().ok()?);
        let socket = move || path.get_or_init(|| Desktop::address(parent)).clone();
        Some((slot, Box::new(socket), wake))
    }

    pub fn close(&mut self, core: &WorkspaceCore) {
        self.active.clear();
        self.desktop = None;
        if let Some((_, token)) = self.wake.take() {
            core.loop_handle.remove(token)
        }
    }
    pub fn deadline(&self) -> Option<Instant> {
        self.active.values().map(|r| r.until).min()
    }
    fn wake(&mut self, core: &WorkspaceCore) -> Option<calloop::ping::Ping> {
        if let Some((ping, _)) = &self.wake {
            return Some(ping.clone());
        }
        let (ping, source) = calloop::ping::make_ping().ok()?;
        // check_live runs after every dispatch, including this ping.
        let token = core.loop_handle.insert_source(source, |_, _, _| {}).ok()?;
        self.wake = Some((ping.clone(), token));
        Some(ping)
    }
}

impl Session {
    pub(super) fn withdraw(&mut self, task: TaskId) -> Result<(), ()> {
        if let Some(r) = self.reads.active.remove(&task) {
            self.send(ToHelper::Controls {
                task,
                frame: r.frame,
                window: r.window,
                grant: None,
            })?;
        }
        Ok(())
    }

    /// A new picture is out. The controls of the last one stay valid for a
    /// step that is being decided, because Core asks for their labels again.
    pub(super) fn superseded(&mut self, task: TaskId) -> Result<(), ()> {
        match self.reads.active.get(&task) {
            Some(r) if r.pending.is_none() => {
                self.reads.active.remove(&task);
                Ok(())
            }
            _ => self.withdraw(task),
        }
    }

    fn eligible(
        &self,
        core: &WorkspaceCore,
        task: TaskId,
        frame: u64,
        window: u64,
    ) -> Option<(&Picture, Geometry)> {
        let p = self.picture(task, frame).ok()?;
        if self.grants.get(&task)?.pictures.back()?.frame != frame || !self.follows(core, task, p) {
            return None;
        }
        // An animation elsewhere must not end the read. Core compares the
        // target's pixels and asks for its label again before any input.
        Some((p, p.controls(core, window, false)?))
    }

    pub(super) fn read_controls(
        &mut self,
        core: &WorkspaceCore,
        task: TaskId,
        frame: u64,
        window: u64,
    ) -> Result<(), ()> {
        self.withdraw(task)?;
        if self.reads.active.len() < 4 && self.start_read(core, task, frame, window).is_some() {
            return Ok(());
        }
        self.send(ToHelper::Controls {
            task,
            frame,
            window,
            grant: None,
        })
    }

    fn start_read(
        &mut self,
        core: &WorkspaceCore,
        task: TaskId,
        frame: u64,
        window: u64,
    ) -> Option<()> {
        if self
            .grants
            .get(&task)?
            .next_read
            .is_some_and(|at| Instant::now() < at)
        {
            return None;
        }
        let helper = core.live_helper_pid()?;
        let (p, g) = self.eligible(core, task, frame, window)?;
        let title = p.windows[0].title.clone();
        let place = p.place.clone();
        // The worker watches process exit directly. The hidden compositor
        // folds its pidfd and content changes into a single hangup.
        let lifetime = if let Some(hidden) = &p.watch {
            OwnedFd::from(hidden.0.try_clone().ok()?)
        } else {
            let (win, _) = core.window_by_id(window.try_into().ok()?)?;
            let client = win.toplevel()?.wl_surface().client()?;
            client
                .get_data::<crate::state::ClientState>()?
                .wayland_peer
                .as_ref()?
                .pin()?
        };
        // Pending cancellation and a slow launcher still count towards
        // the limit. Replacing requests cannot create unlimited workers.
        let (slot, socket, wake) = self.reads.source(core, &place)?;
        self.grants.get_mut(&task)?.next_read = Some(Instant::now() + Duration::from_millis(10));
        let (close, end) = UnixStream::pair().ok()?;
        let (tx, rx) = async_channel::bounded(1);
        let seen = bus::Seen::default();
        let notes = seen.clone();
        std::thread::Builder::new()
            .name("live-controls".into())
            .spawn(move || {
                let _slot = slot;
                if let Some(socket) = socket().filter(|_| !tx.is_closed()) {
                    let cancel = async {
                        let end = async_io::Async::new(end)?;
                        let lifetime = async_io::Async::new(lifetime)?;
                        futures_lite::future::or(end.readable(), lifetime.readable()).await?;
                        Ok(())
                    };
                    bus::timed(
                        350,
                        futures_lite::future::or(
                            cancel,
                            bus::serve(socket, g, title, tx.clone(), wake.clone(), helper, notes),
                        ),
                    );
                }
                drop(tx);
                wake.ping();
            })
            .ok()?;
        self.reads.active.insert(
            task,
            ReadRequest {
                window,
                frame,
                pending: Some(rx),
                _close: close,
                until: Instant::now() + Duration::from_secs(2),
                seen,
            },
        );
        Some(())
    }

    pub(super) fn check_reads(&mut self, core: &WorkspaceCore) -> Result<(), ()> {
        // Turning it off and on again costs the app more than keeping it.
        if self.reads.desktop.is_some()
            && self.look.is_none()
            && self.prompt.is_none()
            && !self
                .grants
                .values()
                .any(|g| !g.paused && g.output.is_some())
        {
            self.reads.desktop = None;
        }
        if self.reads.active.is_empty() {
            return Ok(());
        }
        let mut tasks = [TaskId(0); 4];
        let count = self.reads.active.len();
        for (id, &task) in tasks.iter_mut().zip(self.reads.active.keys()) {
            *id = task
        }
        for &task in &tasks[..count] {
            let r = &self.reads.active[&task];
            let (frame, window) = (r.frame, r.window);
            if Instant::now() >= r.until && r.pending.is_none() {
                // The helper has long finished this read.
                self.reads.active.remove(&task);
                continue;
            }
            if Instant::now() >= r.until || self.eligible(core, task, frame, window).is_none() {
                self.withdraw(task)?;
                continue;
            }
            if let Some(rx) = &r.pending {
                match rx.try_recv() {
                    Ok(grant) => {
                        self.send(ToHelper::Controls {
                            task,
                            frame,
                            window,
                            grant: Some(grant),
                        })?;
                        let r = self.reads.active.get_mut(&task).ok_or(())?;
                        r.pending = None;
                        self.grants
                            .get_mut(&task)
                            .and_then(|g| g.pictures.back_mut())
                            .ok_or(())?
                            .seen = Some(r.seen.clone());
                    }
                    Err(async_channel::TryRecvError::Closed) => self.withdraw(task)?,
                    Err(_) => {}
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn root_requires_an_exact_logical_window_or_surface() {
        let g = Geometry {
            pid: 1,
            serial: 0,
            xdg: (520, 407),
            surface: (572, 459),
            inset: (26, 23),
        };
        let visible = Area {
            x: 26.,
            y: 23.,
            w: 520.,
            h: 407.,
        };
        assert_eq!(g.viewport((0, 0), g.surface), Some(visible));
        assert_eq!(g.viewport(g.inset, g.xdg), Some(visible));
        assert_eq!(
            g.viewport((0, 0), g.xdg),
            Some(Area {
                x: 0.,
                y: 0.,
                ..visible
            })
        );
        assert_eq!(g.viewport((1, 1), g.xdg), None);
        assert_eq!(g.viewport((0, 0), (1040, 814)), None);
        assert_eq!(g.viewport((0, 0), (519, 407)), None);
    }

    #[test]
    fn stopping_during_activation_does_not_wait_for_the_reader() {
        let (parent, child) = UnixStream::pair().unwrap();
        let pending = parent.try_clone().unwrap();
        let guard = Desktop {
            since: Instant::now(),
            parent,
            path: Arc::default(),
        };
        assert!(alive(&child));
        drop(guard);
        assert!(!alive(&child));
        assert!(Desktop::address(pending).is_none());
    }

    #[test]
    fn a_missing_address_is_asked_for_again_later() {
        let ages = [Duration::ZERO, ADDRESS_AGAIN + Duration::from_secs(1)];
        for (age, address, again) in [
            (ages[0], None, false),
            (ages[1], None, true),
            (ages[1], Some("/run/bus".into()), false),
        ] {
            let guard = Desktop {
                since: Instant::now().checked_sub(age).unwrap(),
                parent: UnixStream::pair().unwrap().0,
                path: Arc::default(),
            };
            assert!(!guard.failed(), "it is still being read");
            guard.path.set(address.clone()).unwrap();
            assert_eq!(guard.failed(), again, "{age:?} {address:?}");
        }
    }

    #[test]
    fn hidden_watch_ends_on_close_without_another_picture() {
        let (a, b) = UnixStream::pair().unwrap();
        let other = b.try_clone().unwrap();
        assert!(alive(&a));
        drop(b);
        assert!(alive(&a));
        drop(other);
        assert!(!alive(&a));
    }
}
