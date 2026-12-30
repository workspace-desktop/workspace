//! An ext-session-lock client. The only connection is the compositor's
//! inherited socket. There is no session bus or public unlock command.
mod auth;
mod draw;
mod packs;

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{
            channel::{channel, Event, Sender},
            timer::{TimeoutAction, Timer},
            EventLoop,
        },
        calloop_wayland_source::WaylandSource,
        protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        Capability, SeatHandler, SeatState,
    },
    session_lock::{
        SessionLock, SessionLockHandler, SessionLockState, SessionLockSurface,
        SessionLockSurfaceConfigure,
    },
    shm::{raw::RawPool, slot::SlotPool, Shm, ShmHandler},
    subcompositor::SubcompositorState,
};
use std::{sync::Arc, time::Instant};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{
        wl_buffer, wl_keyboard::WlKeyboard, wl_output::WlOutput, wl_seat::WlSeat, wl_shm,
        wl_subsurface::WlSubsurface, wl_surface::WlSurface,
    },
    Connection, QueueHandle,
};
use zeroize::Zeroize;

struct Screen {
    output: WlOutput,
    surface: SessionLockSurface,
    viewport: Option<WpViewport>,
    child: WlSubsurface,
    panel: WlSurface,
    configured: bool,
}
impl Drop for Screen {
    fn drop(&mut self) {
        if let Some(vp) = self.viewport.take() {
            vp.destroy();
        }
        self.child.destroy();
        self.panel.destroy();
    }
}

struct Locker {
    registry: RegistryState,
    compositor: CompositorState,
    subs: SubcompositorState,
    viewporter: Option<WpViewporter>,
    outputs: OutputState,
    seats: SeatState,
    keyboard: Option<WlKeyboard>,
    shm: Shm,
    pool: SlotPool,
    lock: SessionLock,
    screens: Vec<Screen>,
    ui: draw::Ui,
    user: Arc<auth::User>,
    password: auth::Password,
    attempts: auth::Attempts,
    result: Sender<auth::Outcome>,
    caps: bool,
    dirty: bool,
    done: bool,
    failed: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Keep typed secrets out of core dumps.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    if std::env::var("WAYLAND_SOCKET").as_deref() != Ok("3") {
        return Err("Missing private Wayland connection".into());
    }
    let conn = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    let mut event_loop = EventLoop::<Locker>::try_new()?;
    let compositor = CompositorState::bind(&globals, &qh)?;
    let subs = SubcompositorState::bind(compositor.wl_compositor().clone(), &globals, &qh)?;
    let viewporter = globals.bind::<WpViewporter, _, _>(&qh, 1..=1, ()).ok();
    let shm = Shm::bind(&globals, &qh)?;
    let pool = SlotPool::new(draw::BYTES, &shm)?;
    let lock = SessionLockState::new(&globals, &qh).lock(&qh)?;
    let outputs = OutputState::new(&globals, &qh);
    let seats = SeatState::new(&globals, &qh);
    // Flush lock and output binds before local UI init so the compositor can
    // start preparing outputs and configure events in parallel.
    conn.flush()?;
    let user = Arc::new(auth::User::current().ok_or("Cannot identify the session user")?);
    let (result, rx) = channel();
    let handle = event_loop.handle();
    let timer_handle = handle.clone();
    handle.insert_source(rx, move |event, _, app| {
        if let Event::Msg(outcome) = event {
            let now = Instant::now();
            app.done = app.attempts.finish(outcome, now);
            app.dirty = true;
            if let Some(wait) = app.attempts.delay(now) {
                let _ = timer_handle.insert_source(Timer::from_duration(wait), |_, _, app| {
                    app.dirty = true;
                    TimeoutAction::Drop
                });
            }
        }
    })?;
    handle.insert_source(Timer::from_duration(draw::next_minute()), |_, _, app| {
        app.dirty = true;
        TimeoutAction::ToDuration(draw::next_minute())
    })?;
    let mut app = Locker {
        compositor,
        subs,
        viewporter,
        shm,
        pool,
        result,
        lock,
        registry: RegistryState::new(&globals),
        outputs,
        seats,
        keyboard: None,
        screens: Vec::new(),
        ui: draw::Ui::new(&user),
        user,
        password: auth::empty(),
        attempts: Default::default(),
        caps: false,
        dirty: false,
        done: false,
        failed: false,
    };
    WaylandSource::new(conn.clone(), queue).insert(handle)?;
    while !app.done && !app.failed {
        event_loop.dispatch(None, &mut app)?;
        if app.dirty {
            app.paint()?;
        }
        conn.flush()?;
    }
    if app.done && app.lock.is_locked() {
        app.lock.unlock();
        conn.roundtrip()?;
    }
    Ok(())
}

impl Locker {
    fn paint(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        self.dirty = false;
        let recovery;
        let status = if self.attempts.pending() {
            "Checking password..."
        } else if self.attempts.unavailable && self.password.is_empty() {
            let nested = std::env::var("WORKSPACE_LOCK_NESTED").as_deref() == Ok("1");
            recovery = format!(
                "Password check unavailable.\n{}",
                workspace_core::lock_recovery(nested)
            );
            &recovery
        } else if self.attempts.delay(Instant::now()).is_some() {
            if self.attempts.unavailable {
                "Password check unavailable. Wait to try again."
            } else {
                "Incorrect password. Wait to try again."
            }
        } else if self.caps {
            "Caps Lock is on"
        } else if self.attempts.failed() && self.password.is_empty() {
            "Incorrect password. Try again."
        } else {
            "Press Enter to unlock"
        };
        let (w, h) = draw::PANEL;
        for screen in self.screens.iter().filter(|s| s.configured) {
            let (buffer, bytes) = self
                .pool
                .create_buffer(w, h, w * 4, wl_shm::Format::Abgr8888)?;
            self.ui
                .panel(bytes, &self.user, self.password.chars().count(), status);
            buffer.attach_to(&screen.panel)?;
            screen.panel.damage_buffer(0, 0, w, h);
            screen.panel.commit();
            screen.surface.wl_surface().commit();
        }
        Ok(())
    }

    fn authenticate(&mut self) {
        if !self.lock.is_locked()
            || self.password.is_empty()
            || !self.attempts.begin(Instant::now())
        {
            return;
        }
        let password = std::mem::replace(&mut self.password, auth::empty());
        let user = self.user.clone();
        let reply = self.result.clone();
        if std::thread::Builder::new()
            .name("pam".into())
            .spawn(move || {
                let outcome =
                    std::panic::catch_unwind(|| auth::verify(&auth::Pam, &user, password))
                        .unwrap_or(auth::Outcome::Unavailable);
                let _ = reply.send(outcome);
            })
            .is_err()
        {
            let _ = self.result.send(auth::Outcome::Unavailable);
        }
    }

    fn configure_screen(
        &mut self,
        qh: &QueueHandle<Self>,
        idx: usize,
        (w, h): (u32, u32),
    ) -> Result<(), Box<dyn std::error::Error>> {
        if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 64 * 1024 * 1024 {
            return Err("Invalid lock size".into());
        }
        let screen = &mut self.screens[idx];
        let name = self
            .outputs
            .info(&screen.output)
            .and_then(|o| o.name)
            .unwrap_or_default();
        // The background is a small blurred wallpaper or smooth gradient.
        // Scale it on the GPU via wp_viewporter instead of allocating a full
        // screen SHM buffer (up to 32 MB on 4K) per output.
        let (bw, bh) = if screen.viewport.is_some() {
            draw::background_buffer_size(w, h)
        } else {
            (w, h)
        };
        let mut pool = RawPool::new(bw as usize * bh as usize * 4, &self.shm)?;
        self.ui.background(pool.mmap(), bw, bh, &name);
        let wl = screen.surface.wl_surface();
        let (w, h) = (w as i32, h as i32);
        let (bw, bh) = (bw as i32, bh as i32);
        let buffer = pool.create_buffer(0, bw, bh, bw * 4, wl_shm::Format::Abgr8888, (), qh);
        wl.attach(Some(&buffer), 0, 0);
        if let Some(vp) = &screen.viewport {
            vp.set_destination(w, h);
        }
        wl.damage_buffer(0, 0, bw, bh);
        wl.commit();
        let (pw, ph) = draw::PANEL;
        screen
            .child
            .set_position((w - pw) / 2, ((h - ph) / 2).min(h - ph));
        screen.configured = true;
        self.dirty = true;
        buffer.destroy();
        Ok(())
    }
}

impl SessionLockHandler for Locker {
    fn locked(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {}
    fn finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        self.failed = true;
    }
    fn configure(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        surface: SessionLockSurface,
        config: SessionLockSurfaceConfigure,
        _: u32,
    ) {
        if let Some(idx) = self
            .screens
            .iter()
            .position(|s| s.surface.wl_surface() == surface.wl_surface())
        {
            if self.configure_screen(qh, idx, config.new_size).is_err() {
                self.failed = true;
            }
        }
    }
}

impl OutputHandler for Locker {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: WlOutput) {
        let root = self.compositor.create_surface(qh);
        let viewport = self
            .viewporter
            .as_ref()
            .map(|vp| vp.get_viewport(&root, qh, ()));
        let (child, panel) = self.subs.create_subsurface(root.clone(), qh);
        let surface = self.lock.create_lock_surface(root, &output, qh);
        self.screens.push(Screen {
            output,
            surface,
            viewport,
            child,
            panel,
            configured: false,
        });
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: WlOutput) {
        self.screens.retain(|s| s.output != output);
    }
}

impl SeatHandler for Locker {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seats.get_keyboard::<Self, Self>(qh, &seat, None).ok();
            self.failed = self.keyboard.is_none();
        }
    }
    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: WlSeat,
        cap: Capability,
    ) {
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: WlSeat) {}
}
impl KeyboardHandler for Locker {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: &WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
    }
    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: &WlSurface,
        _: u32,
    ) {
        self.password = auth::empty();
        self.dirty = true;
    }
    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        mut event: KeyEvent,
    ) {
        if !self.attempts.pending() && self.lock.is_locked() {
            let changed = match event.keysym {
                Keysym::Return | Keysym::KP_Enter => {
                    self.authenticate();
                    self.attempts.pending()
                }
                Keysym::Escape => {
                    let had = !self.password.is_empty();
                    self.password = auth::empty();
                    had
                }
                Keysym::BackSpace => self.password.pop().is_some(),
                _ => {
                    if let Some(s) = &event.utf8 {
                        if !s.is_empty()
                            && self.password.len() + s.len() <= auth::LIMIT
                            && !s.chars().any(char::is_control)
                        {
                            self.password.push_str(s);
                            true
                        } else {
                            false
                        }
                    } else {
                        false
                    }
                }
            };
            self.dirty |= changed;
        }
        event.utf8.zeroize();
    }
    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }
    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        mut event: KeyEvent,
    ) {
        event.utf8.zeroize();
    }
    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlKeyboard,
        _: u32,
        mods: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.dirty |= self.caps != mods.caps_lock;
        self.caps = mods.caps_lock;
    }
}
impl CompositorHandler for Locker {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: i32,
    ) {
    }
    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: wl_output::Transform,
    ) {
    }
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: u32) {}
    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlSurface,
        _: &WlOutput,
    ) {
    }
}
impl ProvidesRegistryState for Locker {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}
impl ShmHandler for Locker {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}
use wayland_client::protocol::wl_output;
smithay_client_toolkit::delegate_compositor!(Locker);
smithay_client_toolkit::delegate_subcompositor!(Locker);
smithay_client_toolkit::delegate_output!(Locker);
smithay_client_toolkit::delegate_shm!(Locker);
smithay_client_toolkit::delegate_registry!(Locker);
smithay_client_toolkit::delegate_session_lock!(Locker);
smithay_client_toolkit::delegate_seat!(Locker);
smithay_client_toolkit::delegate_keyboard!(Locker);
wayland_client::delegate_noop!(Locker: ignore wl_buffer::WlBuffer);
wayland_client::delegate_noop!(Locker: ignore WpViewporter);
wayland_client::delegate_noop!(Locker: ignore WpViewport);
