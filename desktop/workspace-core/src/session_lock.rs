//! A lock starts in the compositor. The client may disappear at any point.
mod pointer;
use crate::{ClientState, WorkspaceCore};
use calloop::timer::{TimeoutAction, Timer};
use smithay::{
    backend::allocator::Fourcc,
    backend::renderer::{
        element::{
            memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
            surface::{render_elements_from_surface_tree, WaylandSurfaceTexture},
            texture::{TextureBuffer, TextureRenderElement},
            Element, Kind,
        },
        gles::{GlesRenderer, GlesTexture},
        utils::SurfaceView,
    },
    input::keyboard::{GrabStartData, KeyboardGrab, KeyboardInnerHandle, Keycode, ModifiersState},
    output::Output,
    reexports::wayland_server::{
        backend::{ClientId, DisconnectReason, ObjectId},
        protocol::{wl_output::WlOutput, wl_surface::WlSurface},
        DisplayHandle, Resource,
    },
    utils::{IsAlive, Physical, Point, Serial, Transform, SERIAL_COUNTER},
    wayland::{
        compositor::get_role,
        session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker},
        shell::xdg::XDG_TOPLEVEL_ROLE,
    },
};
use std::{
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

const SHOW_RECOVERY_AFTER: u32 = 3;

pub fn lock_recovery(nested: bool) -> String {
    if nested {
        return "Close this window to end\nthe nested session.".into();
    }
    // Without an argument loginctl would unlock the text console itself.
    let id = std::env::var("WORKSPACE_LOGIN_SESSION").or_else(|_| std::env::var("XDG_SESSION_ID"));
    let id = id
        .as_deref()
        .ok()
        .filter(|s| !s.is_empty() && s.len() <= 16 && s.bytes().all(|b| b.is_ascii_alphanumeric()));
    let (hint, id) = match id {
        Some(id) => ("Press Ctrl+Alt+F3, sign in and run", id),
        None => ("Ctrl+Alt+F3. Sign in. Find the ID with loginctl.", "ID"),
    };
    format!("{hint}\nloginctl unlock-session {id}")
}

fn locker_path() -> std::io::Result<std::path::PathBuf> {
    Ok(std::env::current_exe()?.with_file_name("workspace-lock"))
}

fn executable(path: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    path.is_file()
        && std::ffi::CString::new(path.as_os_str().as_bytes()).is_ok_and(|path| {
            // SAFETY: path is a live, nul-terminated string.
            unsafe { libc::access(path.as_ptr(), libc::X_OK) == 0 }
        })
}

pub(crate) fn check_locker() {
    let path = locker_path();
    if !path.as_ref().is_ok_and(|p| executable(p)) {
        tracing::error!(?path, "workspace-lock is missing or not executable. Install it beside workspace-core before locking the session.");
    }
}

fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs(1 << failures.saturating_sub(1).min(5))
}

// workspace-lock draws two SHM surfaces at scale one. Keep only the imported
// textures and their viewport destinations. A surface element would also
// hold a client buffer, and a full output copy would cost 32 MiB at 4K.
struct LockLayer {
    texture: TextureBuffer<GlesTexture>,
    location: Point<i32, Physical>,
    view: SurfaceView,
}

pub(crate) type UnlockElement = TextureRenderElement<GlesTexture>;

struct LockPicture {
    layers: Vec<LockLayer>,
    entry: Fade,
    alpha: f32,
}

#[derive(Clone, Copy)]
struct Fade {
    since: Instant,
    duration: Duration,
    curve: crate::easing::Curve,
}

impl Fade {
    fn new(ms: u64) -> Self {
        let curve = crate::scene::curve();
        Self {
            since: Instant::now(),
            duration: Duration::from_millis(ms)
                .mul_f64(crate::scene::animation_scale() * curve.stretch()),
            curve,
        }
    }

    fn progress(self, now: Instant) -> f64 {
        self.curve.ease_unit(
            now.saturating_duration_since(self.since).as_secs_f64() / self.duration.as_secs_f64(),
        )
    }
}

pub(crate) struct Lock {
    manager: SessionLockManagerState,
    pub(crate) children: Vec<std::process::Child>,
    generation: u64,
    pictures: std::collections::HashMap<Output, LockPicture>,
    exit: Option<Fade>,
    pub(crate) active: Option<u64>,
    failures: u32,
    recovery: Option<MemoryRenderBuffer>,
    cover_timer: Option<calloop::RegistrationToken>,
    owner: Option<ClientId>,
    request: Option<ObjectId>,
    confirmation: Option<SessionLocker>,
    confirmed: bool,
    nested_presented: bool,
    surfaces: Vec<(Output, LockSurface, (u32, u32))>,
    pub(crate) restore: Option<WlSurface>,
    pub(crate) sleeping: bool,
    pub(crate) inhibitor: Option<zbus::OwnedFd>,
    pub(crate) held_buttons: std::collections::HashSet<(String, u32)>,
    pub(crate) released_buttons: std::collections::HashSet<(String, u32)>,
    drained: Vec<u32>,
    pub(crate) released_keys: std::collections::HashSet<Keycode>,
}

impl Lock {
    pub fn new(dh: &DisplayHandle) -> Self {
        Self {
            manager: SessionLockManagerState::new::<WorkspaceCore, _>(dh, |c| {
                c.get_data::<ClientState>()
                    .is_some_and(|s| s.locker.is_some())
            }),
            children: Vec::new(),
            generation: 0,
            pictures: Default::default(),
            exit: None,
            active: None,
            failures: 0,
            recovery: None,
            cover_timer: None,
            owner: None,
            request: None,
            confirmation: None,
            confirmed: false,
            nested_presented: false,
            surfaces: Vec::new(),
            restore: None,
            sleeping: false,
            inhibitor: None,
            released_keys: Default::default(),
            held_buttons: Default::default(),
            released_buttons: Default::default(),
            drained: Vec::new(),
        }
    }

    pub fn nested_frame(&mut self) {
        if self.active.is_some() {
            self.nested_presented = true;
        }
    }

    fn accepts(&self, id: &ClientId) -> bool {
        self.active.is_some() && self.owner.as_ref() == Some(id)
    }

    pub fn owns_surface(&self, surface: &WlSurface) -> bool {
        self.surfaces
            .iter()
            .any(|(_, s, _)| s.wl_surface() == surface && s.alive())
    }

    fn focus(&self) -> Option<WlSurface> {
        self.surfaces
            .iter()
            .find(|(_, s, _)| s.alive() && s.current_state().size.is_some())
            .map(|(_, s, _)| s.wl_surface().clone())
    }
}

impl WorkspaceCore {
    pub(crate) fn locked(&self) -> bool {
        self.lock.active.is_some()
    }

    pub(crate) fn request_lock(&mut self) {
        if self.locked() || self.shutdown_fade_started.is_some() {
            return;
        }
        self.cover_session();
        self.start_locker();
    }

    pub(crate) fn prepare_for_sleep(&mut self, fd: Option<zbus::OwnedFd>) {
        self.lock.sleeping = true;
        self.lock.inhibitor = fd;
        // A password check started before suspend may complete after resume.
        // Revoke its connection now. Keep the cover while a fresh client starts.
        if let Some(owner) = self.lock.owner.clone() {
            self.display_handle
                .backend_handle()
                .kill_client(owner.clone(), DisconnectReason::ConnectionClosed);
            self.forget_locker();
            // A deliberate replacement is not a crash.
            self.schedule_locker(Duration::from_secs(1));
        } else {
            self.request_lock();
        }
        self.queue_redraw();
    }

    pub(crate) fn cover_session(&mut self) {
        self.lock.generation = self.lock.generation.wrapping_add(1);
        self.lock.active = Some(self.lock.generation);
        self.lock.exit = None;
        self.lock.pictures.clear();
        self.ws_slide = None;
        self.lock.failures = 0;
        self.shared
            .agents
            .suspend(crate::agent::Suspension::LOCK, true);
        self.agent_cancel();
        self.shared
            .session_locked
            .store(true, std::sync::atomic::Ordering::Release);
        self.gamepads_let_go();
        self.close_magic();
        self.end_style_fade();
        self.voice_lock();
        self.lock.nested_presented = false;
        self.lock.restore = self.seat.get_keyboard().and_then(|k| k.current_focus());
        self.clear_lock_pointer();
        self.drag_icon = None; // a drop leaves its picture for a moment
        self.dismiss_popup_grab();
        self.gesture_abort();
        self.reset_lock_shortcuts();
        // An in-flight prompt must not acquire its grab after this point.
        if let Some((reply, _)) = &self.pending_confirm {
            self.cancel_prompt(&reply.downgrade());
        }
        self.stop_recording();
        self.block_copies();
        self.cancel_switcher();
        self.cancel_gesture_recording();
        self.snap_assist_dismiss();
        self.recent_inputs = Default::default();
        self.set_overview(false, false);
        self.clear_drag_preview();
        self.polish.release_all_pictures();
        self.text_renderer.clear_cache();
        crate::blur::release_locked_caches(self);
        self.constraint_queue_refresh();
        self.refresh_pointer_focus();
        if let Some(k) = self.seat.get_keyboard() {
            self.freeze_grab = false;
            self.focus_after_freeze = None;
            k.unset_grab(self);
            let serial = SERIAL_COUNTER.next_serial();
            k.set_focus(self, None, serial);
            // No start focus. Smithay drops grabs whose start surface dies.
            k.set_grab(self, LockGrab(GrabStartData { focus: None }), serial);
        }
        self.idle_lock_changed();
        self.queue_redraw();
    }

    fn start_locker(&mut self) {
        if !self.locked() || self.lock.owner.is_some() {
            return;
        }
        if let Err(e) = self.spawn_locker() {
            tracing::error!(error=%e, "cannot start workspace-lock, keeping the session covered");
            self.retry_locker();
        }
    }

    fn spawn_locker(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let path = locker_path()?;
        let mut cmd = Command::new(path);
        cmd.env(
            "WORKSPACE_LOCK_NESTED",
            if self.winit_backend.is_some() {
                "1"
            } else {
                "0"
            },
        );
        cmd.env(
            "WORKSPACE_LOCK_WORKSPACE",
            self.active_workspace.to_string(),
        );
        cmd.env_remove("WORKSPACE_LOCK_DARK");
        if self.overview.dark {
            cmd.env("WORKSPACE_LOCK_DARK", "1");
        }
        cmd.env_remove("LD_PRELOAD")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("WAYLAND_DEBUG")
            .env("WAYLAND_SOCKET", "3");
        // The socketpair itself is a Wayland connection. Only this end gets
        // the lock global. No path, token, process name or pid grants access.
        let (server, child_fd) = self
            .attach_control_fd(&mut cmd)
            .ok_or("no private socket")?;
        let child = cmd.spawn()?;
        drop(child_fd);
        if !self.watch_child_exit(child.id()) {
            self.arm_reap_watch();
        }
        self.lock.children.push(child);
        self.register_locker(server)
    }

    pub(crate) fn register_locker(
        &mut self,
        server: std::os::unix::net::UnixStream,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let client = self.display_handle.insert_client(
            server,
            Arc::new(ClientState {
                locker: self.dbus_cmd_tx.clone(),
                ..Default::default()
            }),
        )?;
        self.lock.owner = Some(client.id());
        Ok(())
    }

    pub(crate) fn locker_gone(&mut self, id: ClientId) {
        if !self.lock.accepts(&id) {
            return;
        }
        self.forget_locker();
        self.queue_redraw();
        self.retry_locker();
    }

    fn forget_locker(&mut self) {
        self.lock.owner = None;
        self.lock.request = None;
        self.lock.confirmation = None;
        self.lock.confirmed = false;
        self.lock.surfaces.clear();
        if self.locked() {
            self.lock.pictures.clear();
        }
    }

    fn retry_locker(&mut self) {
        self.lock.failures = self.lock.failures.saturating_add(1);
        if self.lock.failures >= SHOW_RECOVERY_AFTER {
            self.queue_redraw();
        }
        self.schedule_locker(retry_delay(self.lock.failures));
    }

    fn schedule_locker(&mut self, delay: Duration) {
        let generation = self.lock.active;
        if let Err(e) =
            self.loop_handle
                .insert_source(Timer::from_duration(delay), move |_, _, data| {
                    if data.state.lock.active == generation {
                        data.state.start_locker();
                    }
                    TimeoutAction::Drop
                })
        {
            tracing::error!(error=%e, "cannot arm workspace-lock restart");
            self.lock.failures = SHOW_RECOVERY_AFTER;
            self.queue_redraw();
        }
    }

    // Called after dispatch. Every newly connected CRTC counts, even before
    // the client has heard about it. A queued flip alone is insufficient.
    // Output hashes and compares the address of its Arc, so changes inside it
    // cannot move a key.
    #[allow(clippy::mutable_key_type)]
    pub(crate) fn update_lock(&mut self) {
        let Some(generation) = self.lock.active else {
            return;
        };
        let space = &self.space;
        let pictures = &mut self.lock.pictures;
        self.lock.surfaces.retain_mut(|(output, surface, size)| {
            let Some(geo) = space.output_geometry(output).filter(|_| surface.alive()) else {
                pictures.remove(output);
                return false;
            };
            let target = (geo.size.w.max(1) as u32, geo.size.h.max(1) as u32);
            if *size != target {
                *size = target;
                surface.with_pending_state(|s| s.size = Some(target.into()));
                surface.send_configure();
            }
            true
        });
        if let Some(k) = self.seat.get_keyboard() {
            let focus = self.lock.focus();
            if k.current_focus() != focus {
                k.set_focus(self, focus, SERIAL_COUNTER.next_serial());
            }
        }
        let covered = self.udev.as_ref().map_or(self.lock.nested_presented, |u| {
            u.backends
                .values()
                .flat_map(|b| b.surfaces.values())
                .all(|s| s.lock_covered(generation))
        });
        self.idle_lock_coverage(covered);
        // Keep checking new outputs even after we have confirmed the lock,
        // including when the locker itself never started.
        if !covered && self.udev.is_some() && self.lock.cover_timer.is_none() {
            match self.loop_handle.insert_source(
                Timer::from_duration(Duration::from_millis(500)),
                move |_, _, data| {
                    let state = &mut data.state;
                    state.lock.cover_timer = None;
                    if state.lock.active == Some(generation) {
                        crate::udev::blank_uncovered(state, generation);
                    }
                    TimeoutAction::Drop
                },
            ) {
                Ok(token) => self.lock.cover_timer = Some(token),
                Err(e) => {
                    tracing::error!(error=%e, "cannot arm lock cover timeout");
                    crate::udev::blank_uncovered(self, generation);
                }
            }
        }
        if covered {
            if let Some(token) = self.lock.cover_timer.take() {
                self.loop_handle.remove(token);
            }
            self.lock.inhibitor = None;
            if let Some(confirmation) = self.lock.confirmation.take() {
                self.lock.confirmed = true;
                confirmation.lock();
                let _ = self.display_handle.flush_clients();
            }
        }
    }

    fn lock_surface(&self, output: &Output) -> Option<&WlSurface> {
        self.lock
            .surfaces
            .iter()
            .find(|(o, s, _)| o == output && s.alive())
            .map(|(_, s, _)| s.wl_surface())
    }

    pub(crate) fn lock_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
    ) -> Vec<crate::overview::OverviewElement> {
        use crate::overview::OverviewElement;
        if self.idle.blanked() {
            return Vec::new();
        }
        let scale = output.current_scale().fractional_scale();
        if let Some(surface) = self.lock_surface(output) {
            let animate = self.window_animations();
            let entry = self.lock.pictures.get(output).map(|p| p.entry);
            // Both backends have already excluded the entire desktop. The
            // lock client fades in over the opaque clear colour alone.
            let alpha = if animate {
                entry.map_or(0.0, |f| f.progress(Instant::now()) as f32)
            } else {
                1.0
            };
            let elements: Vec<OverviewElement> = render_elements_from_surface_tree(
                renderer,
                surface,
                (0, 0),
                scale,
                alpha,
                Kind::Unspecified,
            );
            if !elements.is_empty() {
                if animate {
                    let picture =
                        self.lock
                            .pictures
                            .entry(output.clone())
                            .or_insert_with(|| LockPicture {
                                layers: Vec::new(),
                                entry: Fade::new(140),
                                alpha,
                            });
                    picture.alpha = alpha;
                    picture.layers.clear();
                    for e in &elements {
                        let OverviewElement::Layer(e) = e else {
                            continue;
                        };
                        if let WaylandSurfaceTexture::Texture(tex) = e.texture() {
                            picture.layers.push(LockLayer {
                                texture: TextureBuffer::from_texture(
                                    renderer,
                                    tex.clone(),
                                    1,
                                    e.transform(),
                                    None,
                                ),
                                location: e.geometry(scale.into()).loc,
                                view: e.view(),
                            });
                        }
                    }
                    if alpha < 1.0 {
                        self.queue_redraw_output(output);
                    }
                }
                return elements;
            }
        }
        if self.lock.failures < SHOW_RECOVERY_AFTER {
            return Vec::new();
        }
        let size = self.space.output_geometry(output).unwrap_or_default().size;
        const W: i32 = 480;
        const H: i32 = 32;
        let buffer = self.lock.recovery.get_or_insert_with(|| {
            let message = format!(
                "The lock screen failed to start.\n{}",
                lock_recovery(self.winit_backend.is_some())
            );
            let pixels: Vec<_> = message
                .lines()
                .flat_map(|line| {
                    self.text_renderer
                        .rasterize(line, W, H, 18., [255; 3], true)
                })
                .collect();
            MemoryRenderBuffer::from_slice(
                &pixels,
                Fourcc::Abgr8888,
                (W, H * 3),
                1,
                Transform::Normal,
                None,
            )
        });
        let location = smithay::utils::Point::<i32, smithay::utils::Logical>::from((
            (size.w - W) / 2,
            (size.h - H * 3) / 2,
        ));
        MemoryRenderBufferRenderElement::from_buffer(
            renderer,
            location.to_physical_precise_round(scale),
            buffer,
            Some(1.),
            None,
            None,
            Kind::Unspecified,
        )
        .into_iter()
        .map(OverviewElement::Text)
        .collect()
    }

    /// Draw on the physical output after composing the live desktop. This
    /// pass has no Wayland surfaces and cannot receive input.
    pub(crate) fn paint_unlock<E: From<UnlockElement>>(
        &mut self,
        output: &Output,
        elements: &mut Vec<E>,
    ) {
        let Some(exit) = self.lock.exit else { return };
        let Some(picture) = self.lock.pictures.get(output) else {
            return;
        };
        let t = exit.progress(Instant::now());
        if t >= 1.0 {
            self.lock.pictures.remove(output);
            return;
        }
        let alpha = picture.alpha * (1.0 - t) as f32;
        // Front to back in the surface tree. Lift the panel while the
        // wallpaper stays full size so no edge of the screen is exposed.
        for (i, layer) in picture.layers.iter().rev().enumerate() {
            let mut loc = layer.location.to_f64();
            if i > 0 {
                loc.y -= 32.0 * t * output.current_scale().fractional_scale();
            }
            elements.insert(
                0,
                UnlockElement::from_texture_buffer(
                    loc,
                    &layer.texture,
                    Some(alpha),
                    Some(layer.view.src),
                    Some(layer.view.dst),
                    Kind::Unspecified,
                )
                .into(),
            );
        }
        self.queue_redraw_output(output);
    }

    fn start_unlock_fade(&mut self) {
        if self.lock.pictures.is_empty() || !self.window_animations() || self.idle.blanked() {
            self.lock.pictures.clear();
            return;
        }
        let exit = Fade::new(250);
        // Release even if every output disappears or the VT stops painting.
        // An older timer must never touch a new lock or its exit.
        let generation = self.lock.generation;
        let timer = Timer::from_duration(exit.duration);
        if self
            .loop_handle
            .insert_source(timer, move |_, _, data| {
                let lock = &mut data.state.lock;
                if lock.generation == generation {
                    lock.exit = None;
                    lock.pictures.clear();
                }
                TimeoutAction::Drop
            })
            .is_ok()
        {
            self.lock.exit = Some(exit);
        } else {
            self.lock.pictures.clear();
        }
    }

    pub(crate) fn logind_unlock(&mut self) {
        if !self.locked() || self.lock.sleeping {
            return;
        }
        if let Some(owner) = self.lock.owner.take() {
            self.display_handle
                .backend_handle()
                .kill_client(owner, DisconnectReason::ConnectionClosed);
        }
        self.end_lock();
    }

    fn finish_unlock(&mut self) {
        // A PAM result already in flight cannot undo a new sleep lock.
        // The client disconnects after this request, so it will be replaced.
        if !self.lock.confirmed || self.lock.sleeping {
            return;
        }
        self.end_lock();
    }

    pub(crate) fn end_lock(&mut self) {
        self.lock.active = None;
        self.start_unlock_fade();
        self.forget_locker();
        self.lock.recovery = None;
        if let Some(token) = self.lock.cover_timer.take() {
            self.loop_handle.remove(token);
        }
        self.shared
            .session_locked
            .store(false, std::sync::atomic::Ordering::Release);
        self.lock.inhibitor = None;
        if let Some(k) = self.seat.get_keyboard() {
            // A key still down at authentication must never appear in the
            // next application's wl_keyboard.enter or as a stray release.
            let _quiet = tracing::dispatcher::set_default(&tracing::Dispatch::none());
            self.lock.released_keys = k.pressed_keys();
            for key in self.lock.released_keys.clone() {
                k.input::<(), _>(
                    self,
                    key,
                    smithay::backend::input::KeyState::Released,
                    SERIAL_COUNTER.next_serial(),
                    0,
                    |_, _, _| smithay::input::keyboard::FilterResult::Forward,
                );
            }
            k.unset_grab(self);
            let before = self.modal.clone().or(self.lock.restore.take());
            let restore = before.and_then(|s| {
                // Its app can have closed or minimised the window meanwhile, and a
                // surface can outlive its window. Layers have no window.
                let window = get_role(&s) == Some(XDG_TOPLEVEL_ROLE);
                if s.alive() && (!window || self.window_for_surface(&s).is_some()) {
                    // A dialog can have opened while the session was locked.
                    Some(self.answering_surface(s))
                } else {
                    self.top_window_surface()
                }
            });
            k.set_focus(self, restore, SERIAL_COUNTER.next_serial());
        }
        // A workspace that had to wait for the lock screen goes now.
        self.ensure_workspace_invariant();
        if crate::udev::frozen_now(self) {
            self.start_input_freeze();
        }
        self.refresh_layer_keyboard_focus();
        self.refresh_pointer_focus();
        self.idle_activity();
        self.idle_lock_changed();
        self.queue_redraw();
        self.shared
            .agents
            .suspend(crate::agent::Suspension::LOCK, false);
    }
}

impl SessionLockHandler for WorkspaceCore {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.lock.manager
    }
    fn lock(&mut self, confirmation: SessionLocker) {
        let lock = confirmation.ext_session_lock();
        if self.lock.request.is_some() || !lock.client().is_some_and(|c| self.lock.accepts(&c.id()))
        {
            return;
        }
        self.lock.request = Some(lock.id());
        self.lock.confirmation = Some(confirmation);
    }
    fn unlock(&mut self) {
        self.finish_unlock();
    }

    fn new_surface(&mut self, surface: LockSurface, output: WlOutput) {
        if !surface
            .wl_surface()
            .client()
            .is_some_and(|c| self.lock.accepts(&c.id()))
        {
            return;
        }
        let Some(output) = Output::from_resource(&output) else {
            return;
        };
        let Some(geo) = self.space.output_geometry(&output) else {
            return;
        };
        let size = (geo.size.w.max(1) as u32, geo.size.h.max(1) as u32);
        surface.with_pending_state(|s| s.size = Some(size.into()));
        self.lock.surfaces.push((output, surface, size));
    }
}

// Smithay 0.7 calls unlock even after reporting an invalid unlock request.
// Check the client and the exact protocol object before delegating it.
use smithay::reexports::{
    wayland_protocols::ext::session_lock::v1::server::{
        ext_session_lock_manager_v1::ExtSessionLockManagerV1,
        ext_session_lock_surface_v1::ExtSessionLockSurfaceV1,
        ext_session_lock_v1::{self, ExtSessionLockV1},
    },
    wayland_server::{delegate_dispatch, delegate_global_dispatch, Client, DataInit, Dispatch},
};
use smithay::wayland::session_lock::{
    ExtLockSurfaceUserData, SessionLockManagerGlobalData, SessionLockState,
};
delegate_global_dispatch!(WorkspaceCore: [ExtSessionLockManagerV1: SessionLockManagerGlobalData] => SessionLockManagerState);
delegate_dispatch!(WorkspaceCore: [ExtSessionLockManagerV1: ()] => SessionLockManagerState);
delegate_dispatch!(WorkspaceCore: [ExtSessionLockSurfaceV1: ExtLockSurfaceUserData] => SessionLockManagerState);

impl Dispatch<ExtSessionLockV1, SessionLockState> for WorkspaceCore {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &ExtSessionLockV1,
        request: ext_session_lock_v1::Request,
        data: &SessionLockState,
        dh: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if !state.lock.accepts(&client.id())
            || state.lock.request.as_ref() != Some(&resource.id())
            || (matches!(request, ext_session_lock_v1::Request::UnlockAndDestroy)
                && !state.lock.confirmed)
        {
            resource.post_error(
                ext_session_lock_v1::Error::InvalidUnlock,
                "inactive session lock",
            );
            return;
        }
        <SessionLockManagerState as Dispatch<_, _, WorkspaceCore>>::request(
            state, client, resource, request, data, dh, init,
        );
    }
}

struct LockGrab(GrabStartData<WorkspaceCore>);
impl KeyboardGrab<WorkspaceCore> for LockGrab {
    fn input(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut KeyboardInnerHandle<'_, WorkspaceCore>,
        key: Keycode,
        state: smithay::backend::input::KeyState,
        mods: Option<ModifiersState>,
        serial: Serial,
        time: u32,
    ) {
        if !data.lock.sleeping
            && handle
                .current_focus()
                .is_some_and(|s| data.lock.owns_surface(s))
        {
            handle.input(data, key, state, mods, serial, time);
        }
    }
    fn set_focus(
        &mut self,
        data: &mut WorkspaceCore,
        handle: &mut KeyboardInnerHandle<'_, WorkspaceCore>,
        focus: Option<WlSurface>,
        serial: Serial,
    ) {
        if focus == data.lock.focus() {
            handle.set_focus(data, focus, serial);
        }
    }
    fn start_data(&self) -> &GrabStartData<WorkspaceCore> {
        &self.0
    }
    fn unset(&mut self, _: &mut WorkspaceCore) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CalloopData;
    use smithay::{
        output::{Mode, PhysicalProperties, Subpixel},
        reexports::wayland_server::Display,
    };
    use smithay_client_toolkit::reexports::protocols::ext::idle_notify::v1::client::{
        ext_idle_notification_v1::{Event as IdleEvent, ExtIdleNotificationV1 as Watch},
        ext_idle_notifier_v1::ExtIdleNotifierV1 as Notifier,
    };
    use smithay_client_toolkit::reexports::protocols::ext::session_lock::v1::client::{
        ext_session_lock_manager_v1::ExtSessionLockManagerV1 as Manager,
        ext_session_lock_v1::{Event as LockEvent, ExtSessionLockV1 as ClientLock},
    };
    use std::os::unix::net::UnixStream;
    use wayland_client::protocol::wl_seat::WlSeat;
    use wayland_client::{
        protocol::wl_registry::{self, WlRegistry},
        Connection, EventQueue, QueueHandle,
    };

    #[derive(Default)]
    struct App {
        server: Option<Client>,
        compositor: Option<WlCompositor>,
        devices: Option<WlDataDeviceManager>,
        offer: Option<WlDataOffer>,
        accepted: bool,
        dropped: bool,
        cancelled: bool,
        left: bool,
        pointer_events: usize,
        manager: Option<Manager>,
        locked: bool,
        idle: Option<Notifier>,
        seat: Option<WlSeat>,
        idled: usize,
        resumed: usize,
        inhibit: bool,
    }

    impl wayland_client::Dispatch<WlRegistry, ()> for App {
        fn event(
            app: &mut Self,
            registry: &WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global {
                name, interface, ..
            } = event
            {
                match interface.as_str() {
                    "ext_session_lock_manager_v1" => {
                        app.manager = Some(registry.bind(name, 1, qh, ()))
                    }
                    "ext_idle_notifier_v1" => app.idle = Some(registry.bind(name, 2, qh, ())),
                    "wl_compositor" => app.compositor = Some(registry.bind(name, 1, qh, ())),
                    "wl_data_device_manager" => app.devices = Some(registry.bind(name, 3, qh, ())),
                    "wl_seat" => app.seat = Some(registry.bind(name, 1, qh, ())),
                    "zwp_idle_inhibit_manager_v1" => app.inhibit = true,
                    _ => {}
                }
            }
        }
    }
    wayland_client::delegate_noop!(App: ignore Manager);
    wayland_client::delegate_noop!(App: ignore WlSeat);
    wayland_client::delegate_noop!(App: ignore Notifier);
    impl wayland_client::Dispatch<Watch, ()> for App {
        fn event(
            app: &mut Self,
            _: &Watch,
            event: IdleEvent,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                IdleEvent::Idled => app.idled += 1,
                IdleEvent::Resumed => app.resumed += 1,
                _ => {}
            }
        }
    }
    impl wayland_client::Dispatch<ClientLock, ()> for App {
        fn event(
            app: &mut Self,
            _: &ClientLock,
            event: LockEvent,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            app.locked = matches!(event, LockEvent::Locked);
        }
    }
    struct Peer(Connection, EventQueue<App>, App);
    struct World(calloop::EventLoop<'static, CalloopData>, CalloopData);
    impl World {
        fn new() -> Self {
            let mut el = calloop::EventLoop::try_new().unwrap();
            let display = Display::new().unwrap();
            let display_handle = display.handle();
            let state = WorkspaceCore::new(&mut el, display);
            Self(
                el,
                CalloopData {
                    state,
                    display_handle,
                },
            )
        }
        fn connect(&mut self, private: bool) -> Peer {
            let (ours, theirs) = UnixStream::pair().unwrap();
            let mut app = App::default();
            if private {
                self.1.state.register_locker(ours).unwrap();
            } else {
                app.server = Some(
                    self.1
                        .display_handle
                        .insert_client(ours, Arc::new(ClientState::default()))
                        .unwrap(),
                );
            }
            let conn = Connection::from_socket(theirs).unwrap();
            let queue = conn.new_event_queue();
            let _registry = conn.display().get_registry(&queue.handle(), ());
            let mut peer = Peer(conn, queue, app);
            self.pump(&mut peer);
            peer
        }
        fn pump(&mut self, peer: &mut Peer) {
            for _ in 0..6 {
                peer.0.flush().unwrap();
                self.0
                    .dispatch(Duration::from_millis(1), &mut self.1)
                    .unwrap();
                self.1.state.update_lock();
                self.1.display_handle.flush_clients().unwrap();
                if let Some(guard) = peer.0.prepare_read() {
                    let _ = guard.read();
                }
                peer.1.dispatch_pending(&mut peer.2).unwrap();
            }
        }
    }

    #[test]
    fn fade_samples_the_configured_curve_and_stops_at_the_endpoint() {
        let since = Instant::now();
        let duration = Duration::from_millis(250);
        use crate::easing::Curve::*;
        for curve in [Linear, Smooth, EaseInOut, Springy] {
            let fade = Fade {
                since,
                duration,
                curve,
            };
            assert_eq!(fade.progress(since), 0.0);
            assert_eq!(fade.progress(since + duration / 4), curve.ease_unit(0.25));
            assert_eq!(fade.progress(since + duration), 1.0);
            assert_eq!(fade.progress(since + duration * 2), 1.0);
        }
    }

    #[test]
    fn only_a_released_lock_can_fade_and_relocking_discards_the_picture() {
        let mut world = World::new();
        let state = &mut world.1.state;
        let output = Output::new(
            "test".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "test".into(),
                model: "test".into(),
            },
        );
        let mock_picture = || LockPicture {
            layers: Vec::new(),
            entry: Fade::new(140),
            alpha: 1.0,
        };
        state.reduced_animations = false;
        state.cover_session();
        state.lock.pictures.insert(output.clone(), mock_picture());
        state.finish_unlock();
        assert!(state.locked() && state.lock.exit.is_none());
        assert!(!state.screenshot_rate_ok());
        assert!(state.seat.get_keyboard().unwrap().is_grabbed());
        state.logind_unlock();
        assert!(!state.locked() && state.lock.exit.is_some());
        assert!(!state.seat.get_keyboard().unwrap().is_grabbed());
        assert_eq!(state.shared.agents.check_list(), Ok(()));
        state.cover_session();
        assert!(state.locked() && state.lock.exit.is_none());
        assert!(state.lock.pictures.is_empty());
        state.lock.pictures.insert(output, mock_picture());
        state.reduced_animations = true;
        state.logind_unlock();
        assert!(!state.locked() && state.lock.exit.is_none());
        assert!(state.lock.pictures.is_empty());
    }

    #[test]
    fn recovery_matches_the_backend() {
        let nested = lock_recovery(true);
        assert!(nested.contains("Close this window"));
        assert!(!nested.contains("loginctl"));
        assert!(lock_recovery(false).contains("loginctl unlock-session "));
    }

    #[test]
    fn idle_notification_resumes_on_input_without_disclosing_lock_keystrokes() {
        let mut world = World::new();
        let mut normal = world.connect(false);
        let watch = normal.2.idle.as_ref().unwrap().get_input_idle_notification(
            0,
            normal.2.seat.as_ref().unwrap(),
            &normal.1.handle(),
            (),
        );
        world.pump(&mut normal);
        assert_eq!((normal.2.idled, normal.2.resumed), (1, 0));
        world.1.state.idle_activity();
        world.pump(&mut normal);
        assert_eq!((normal.2.idled, normal.2.resumed), (2, 1));
        world.1.state.cover_session();
        world.1.state.idle_activity();
        world.pump(&mut normal);
        assert_eq!((normal.2.idled, normal.2.resumed), (2, 1));
        watch.destroy();
        world.pump(&mut normal);
    }

    #[test]
    fn only_a_private_connection_can_claim_and_release_the_lock() {
        let mut world = World::new();
        let normal = world.connect(false);
        assert!(normal.2.manager.is_none());
        assert!(normal.2.idle.is_some() && normal.2.inhibit);
        world.1.state.cover_session();
        let mut peer = world.connect(true);
        let lock = peer.2.manager.as_ref().unwrap().lock(&peer.1.handle(), ());
        world.pump(&mut peer);
        assert!(!peer.2.locked);
        assert!(world.1.state.locked());
        world.1.state.lock.nested_frame();
        world.pump(&mut peer);
        assert!(peer.2.locked);
        lock.unlock_and_destroy();
        world.pump(&mut peer);
        assert!(!world.1.state.locked());
        assert!(!world.1.state.seat.get_keyboard().unwrap().is_grabbed());
    }

    #[test]
    fn agent_runs_go_on_behind_the_lock_but_not_on_another_vt() {
        use crate::agent::Suspension;

        let mut world = World::new();
        let state = &mut world.1.state;
        let agents = state.shared.agents.clone();
        // Agents ask for the list, the bar for what it may show of the runs.
        let list = || agents.check_list();
        let shown = || agents.check_shown();
        assert_eq!((list(), shown()), (Ok(()), Ok(())));

        state.cover_session();
        assert_eq!((list(), shown()), (Ok(()), Err("Suspended")));
        agents.suspend(Suspension::VT, true);
        assert_eq!((list(), shown()), (Err("Suspended"), Err("Suspended")));
        agents.suspend(Suspension::VT, false);
        assert_eq!((list(), shown()), (Ok(()), Err("Suspended")));

        agents.suspend(Suspension::VT, true);
        state.logind_unlock();
        assert_eq!((list(), shown()), (Err("Suspended"), Err("Suspended")));
        agents.suspend(Suspension::VT, false);
        assert_eq!((list(), shown()), (Ok(()), Ok(())));
    }

    #[test]
    fn sleep_revokes_in_flight_authentication_even_after_resume() {
        let mut world = World::new();
        world.1.state.cover_session();
        let mut peer = world.connect(true);
        let _lock = peer.2.manager.as_ref().unwrap().lock(&peer.1.handle(), ());
        world.1.state.lock.nested_frame();
        world.pump(&mut peer);
        assert!(peer.2.locked);
        let state = &mut world.1.state;
        let old_owner = state.lock.owner.clone().unwrap();
        state.prepare_for_sleep(None);
        assert!(state.lock.sleeping);
        state.lock.sleeping = false;
        assert!(!state.lock.accepts(&old_owner));
        state.finish_unlock();
        assert!(state.locked());
        assert!(state
            .shared
            .session_locked
            .load(std::sync::atomic::Ordering::Acquire));
    }

    #[test]
    fn disconnect_and_hotplug_keep_the_session_covered() {
        let mut world = World::new();
        world.1.state.cover_session();
        let mut peer = world.connect(true);
        let old_owner = world.1.state.lock.owner.clone().unwrap();
        let lock = peer.2.manager.as_ref().unwrap().lock(&peer.1.handle(), ());
        world.1.state.lock.nested_frame();
        world.pump(&mut peer);
        assert!(peer.2.locked);
        drop((peer, lock));
        let mut normal = world.connect(false);
        // A program that another test starts holds a copy of the socket until it
        // runs, so the end of the connection can come late.
        let end = Instant::now() + Duration::from_secs(10);
        while world.1.state.lock.owner.is_some() && Instant::now() < end {
            world.pump(&mut normal);
        }
        assert!(world.1.state.locked());
        assert!(world.1.state.lock.owner.is_none());
        let state = &mut world.1.state;
        let output = Output::new(
            "hotplug".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "test".into(),
                model: "test".into(),
            },
        );
        let mode = Mode {
            size: (800, 600).into(),
            refresh: 60000,
        };
        output.change_current_state(Some(mode), None, None, None);
        state.space.map_output(&output, (0, 0));
        state.update_lock();
        assert!(state.lock_surface(&output).is_none());
        assert!(state.pointer_surface_under((12., 33.).into()).is_none());
        assert!(state.seat.get_keyboard().unwrap().is_grabbed());
        assert!(!state.screenshot_rate_ok());
        state.screenshot_hook = Some(std::rc::Rc::new(|_, _, _, _| {
            panic!("capture while locked")
        }));
        state.take_screenshot_on(None, "test", None, true, crate::screenshot::Pointer::Off);
        let mut replacement = world.connect(true);
        let lock = replacement
            .2
            .manager
            .as_ref()
            .unwrap()
            .lock(&replacement.1.handle(), ());
        world.pump(&mut replacement);
        world.1.state.locker_gone(old_owner);
        assert!(world.1.state.lock.confirmed);
        lock.unlock_and_destroy();
        world.pump(&mut replacement);
        assert!(!world.1.state.locked());
    }
    use wayland_client::protocol::{
        wl_compositor::WlCompositor,
        wl_data_device::{self, WlDataDevice},
        wl_data_device_manager::{DndAction, WlDataDeviceManager},
        wl_data_offer::WlDataOffer,
        wl_data_source::{self, WlDataSource},
        wl_pointer::{self, WlPointer},
        wl_surface::WlSurface as ClientSurface,
    };
    wayland_client::delegate_noop!(App: ignore WlCompositor);
    wayland_client::delegate_noop!(App: ignore WlDataDeviceManager);
    wayland_client::delegate_noop!(App: ignore ClientSurface);
    wayland_client::delegate_noop!(App: ignore WlDataOffer);
    impl wayland_client::Dispatch<WlDataDevice, ()> for App {
        wayland_client::event_created_child!(App, WlDataDevice, [
            wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ())
        ]);
        fn event(
            app: &mut Self,
            _: &WlDataDevice,
            event: wl_data_device::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wl_data_device::Event::Enter {
                    serial,
                    id: Some(offer),
                    ..
                } => {
                    offer.accept(serial, Some("text/plain".into()));
                    offer.set_actions(DndAction::Copy, DndAction::Copy);
                    app.offer = Some(offer);
                }
                wl_data_device::Event::Drop => app.dropped = true,
                wl_data_device::Event::Leave => app.left = true,
                _ => (),
            }
        }
    }

    impl wayland_client::Dispatch<WlDataSource, ()> for App {
        fn event(
            app: &mut Self,
            _: &WlDataSource,
            event: wl_data_source::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wl_data_source::Event::Cancelled => app.cancelled = true,
                wl_data_source::Event::Action { dnd_action } => {
                    app.accepted = dnd_action == wayland_client::WEnum::Value(DndAction::Copy)
                }
                wl_data_source::Event::Send { .. } => {
                    assert!(app.dropped, "a cancelled drag gave its data away")
                }
                _ => (),
            }
        }
    }

    impl wayland_client::Dispatch<WlPointer, ()> for App {
        fn event(
            app: &mut Self,
            _: &WlPointer,
            event: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if matches!(
                event,
                wl_pointer::Event::Enter { .. }
                    | wl_pointer::Event::Motion { .. }
                    | wl_pointer::Event::Button { .. }
            ) {
                app.pointer_events += 1;
            }
        }
    }

    #[test]
    fn lock_leaves_an_accepted_drag_and_drains_buttons_without_client_events() {
        check_drag(false, false);
    }

    #[test]
    fn lock_ends_an_accepted_drag_after_its_origin_dies() {
        check_drag(true, false);
    }

    #[test]
    fn a_dropped_picture_stays_for_a_moment_but_not_on_the_lock_screen() {
        check_drag(false, true);
    }

    fn check_drag(destroy_origin: bool, let_go: bool) {
        use smithay::{
            backend::input::ButtonState,
            input::pointer::{ButtonEvent, MotionEvent},
        };
        use std::os::fd::AsFd;
        use wayland_client::Proxy;
        let mut world = World::new();
        let mut peer = world.connect(false);
        let q = peer.1.handle();
        let device =
            peer.2
                .devices
                .as_ref()
                .unwrap()
                .get_data_device(peer.2.seat.as_ref().unwrap(), &q, ());
        let _ptr = peer.2.seat.as_ref().unwrap().get_pointer(&q, ());
        let source = peer.2.devices.as_ref().unwrap().create_data_source(&q, ());
        source.offer("text/plain".into());
        source.set_actions(DndAction::Copy);
        let origin = peer.2.compositor.as_ref().unwrap().create_surface(&q, ());
        let destination = peer.2.compositor.as_ref().unwrap().create_surface(&q, ());
        let icon = peer.2.compositor.as_ref().unwrap().create_surface(&q, ());
        // From before the drag, so it must not move the picture.
        icon.attach(None, 90, 90);
        icon.commit();
        world.pump(&mut peer);
        let server_surface = |surface: &ClientSurface| -> WlSurface {
            peer.2
                .server
                .as_ref()
                .unwrap()
                .object_from_protocol_id(&world.1.display_handle, surface.id().protocol_id())
                .unwrap()
        };
        let start = server_surface(&origin);
        let target = server_surface(&destination);
        let picture = server_surface(&icon);
        let pointer = world.1.state.seat.get_pointer().unwrap();
        let motion = |state: &mut WorkspaceCore, target: &WlSurface| {
            pointer.motion(
                state,
                Some((target.clone(), (0., 0.).into())),
                &MotionEvent {
                    serial: SERIAL_COUNTER.next_serial(),
                    time: 0,
                    location: (1., 1.).into(),
                },
            )
        };
        let button = |state: &mut WorkspaceCore, button, status| {
            let serial = SERIAL_COUNTER.next_serial();
            pointer.button(
                state,
                &ButtonEvent {
                    serial,
                    time: 0,
                    button,
                    state: status,
                },
            );
            serial
        };
        motion(&mut world.1.state, &start);
        let serial = button(&mut world.1.state, 0x110, ButtonState::Pressed);
        assert!(world.1.state.drag_icon.is_none());
        // The app starts another drag at once, which replaces the first.
        let first = peer.2.compositor.as_ref().unwrap().create_surface(&q, ());
        device.start_drag(None, &origin, Some(&first), serial.into());
        device.start_drag(Some(&source), &origin, Some(&icon), serial.into());
        world.pump(&mut peer);
        assert_eq!(world.1.state.drags, 1);
        let place =
            |state: &WorkspaceCore| state.drag_icon.as_ref().map(|i| (i.offset.x, i.offset.y));
        assert_eq!(place(&world.1.state), Some((0., 0.)));
        for _ in 0..2 {
            icon.attach(None, -5, -7);
            icon.commit();
        }
        world.pump(&mut peer);
        assert_eq!(place(&world.1.state), Some((-10., -14.)));
        // It gets its frame callbacks with the pointer's own picture.
        assert!(world.1.state.pointer_surfaces().contains(&picture));
        motion(&mut world.1.state, &target);
        button(&mut world.1.state, 0x111, ButtonState::Pressed);
        world.pump(&mut peer);
        assert!(peer.2.accepted);
        if let_go {
            let state = &mut world.1.state;
            let drawn = Some((40., 50.).into());
            state.drag_icon.as_ref().unwrap().seen.set(drawn);
            button(state, 0x111, ButtonState::Released);
            button(state, 0x110, ButtonState::Released);
            assert_eq!(state.drags, 0);
            // The pointer goes on without it.
            motion(state, &start);
            assert_eq!(state.drag_icon.as_ref().unwrap().dropped, drawn);
            state.cover_session();
            assert!(state.drag_icon.is_none());
            return;
        }
        if destroy_origin {
            icon.destroy();
            world.pump(&mut peer);
            assert!(world.1.state.drag_icon.is_none());
            origin.destroy();
            world.pump(&mut peer);
            assert!(!start.alive());
            assert!(target.alive());
        }
        let events = peer.2.pointer_events;
        world.1.state.cover_session();
        assert!(world.1.state.drag_icon.is_none());
        assert_eq!(world.1.state.drags, 0);
        assert!(!world.1.state.pointer_surfaces().contains(&picture));
        world.pump(&mut peer);
        // Smithay drops a drag whose window died, before the screen is locked.
        assert!(peer.2.left);
        assert_eq!(
            (peer.2.dropped, peer.2.cancelled),
            (destroy_origin, !destroy_origin)
        );
        assert_eq!(peer.2.pointer_events, events);
        assert!(pointer.current_focus().is_none());
        let (sink, _) = UnixStream::pair().unwrap();
        peer.2
            .offer
            .as_ref()
            .unwrap()
            .receive("text/plain".into(), sink.as_fd());
        world.pump(&mut peer);
        world.1.state.logind_unlock();
        button(&mut world.1.state, 0x112, ButtonState::Pressed);
        button(&mut world.1.state, 0x112, ButtonState::Released);
        assert!(!pointer.is_grabbed());

        // A normal click grab has a desktop focus to restore, unlike DnD.
        motion(&mut world.1.state, &target);
        button(&mut world.1.state, 0x110, ButtonState::Pressed);
        world.pump(&mut peer);
        let events = peer.2.pointer_events;
        world.1.state.cover_session();
        world.pump(&mut peer);
        assert!(pointer.current_focus().is_none());
        assert_eq!(peer.2.pointer_events, events);
    }

    #[test]
    fn logind_recovery_revokes_pending_locker_and_resets_shortcuts() {
        let mut world = World::new();
        let state = &mut world.1.state;
        state
            .shortcut_keys
            .insert(("kbd".into(), 21), std::time::Instant::now());
        state.picker_keys.insert(("kbd".into(), 36), true);
        state.pending_super_overview = true;
        state.last_super_tap = Some(Duration::ZERO);
        state.cover_session();
        assert!(state.shortcut_keys.is_empty() && state.picker_keys.is_empty());
        assert!(!state.pending_super_overview && state.last_super_tap.is_none());
        let mut peer = world.connect(true);
        let _lock = peer.2.manager.as_ref().unwrap().lock(&peer.1.handle(), ());
        world.pump(&mut peer);
        let state = &mut world.1.state;
        assert!(state.lock.confirmation.is_some());
        state.lock.sleeping = true;
        state.logind_unlock();
        assert!(state.locked());
        state.lock.sleeping = false;
        state.logind_unlock();
        assert!(!state.locked());
        assert!(state.lock.owner.is_none() && state.lock.confirmation.is_none());
        assert!(!state.seat.get_keyboard().unwrap().is_grabbed());
    }

    #[test]
    fn failed_starts_back_off_without_exposing_the_desktop() {
        assert_eq!(
            [1, 2, 3, 6, 7, u32::MAX].map(|n| retry_delay(n).as_secs()),
            [1, 2, 4, 32, 32, 32]
        );
        assert!(executable(&std::env::current_exe().unwrap()));
        assert!(!executable(std::path::Path::new(env!(
            "CARGO_MANIFEST_DIR"
        ))));
        let mut world = World::new();
        let state = &mut world.1.state;
        state.cover_session();
        for _ in 0..SHOW_RECOVERY_AFTER {
            state.retry_locker();
        }
        assert!(state.locked());
        assert_eq!(state.lock.failures, SHOW_RECOVERY_AFTER);
        state.logind_unlock();
        assert!(!state.locked());
        state.cover_session();
        assert_eq!(state.lock.failures, 0);
    }

    #[test]
    fn locking_releases_transient_desktop_caches() {
        let mut world = World::new();
        let state = &mut world.1.state;
        // Seed transient caches that should not stay pinned while locked.
        let _ = state
            .text_renderer
            .rasterize("Desktop", 120, 24, 16.0, [255; 3], false);
        state.cover_session();
        assert_eq!(state.blur.texture_bytes(), 0);
        assert!(!state.backdrop.has_blurred());
        assert!(state.drag_preview.is_none());
    }
}
