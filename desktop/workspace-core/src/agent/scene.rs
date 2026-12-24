mod card;
mod desk;
mod hands;
mod host;
mod user;
use super::worker::Peer;
use smithay::{
    backend::{
        allocator::{Buffer as _, Fourcc},
        renderer::{
            element::{surface::WaylandSurfaceRenderElement, AsRenderElements, Element},
            pixman::PixmanRenderer,
            utils::{draw_render_elements, on_commit_buffer_handler, with_renderer_surface_state},
            Bind, Color32F, Frame, ImportAll, Renderer,
        },
    },
    delegate_compositor, delegate_data_device, delegate_output, delegate_seat, delegate_xdg_shell,
    desktop::{
        find_popup_root_surface, get_popup_toplevel_coords, PopupKind, PopupManager, Space, Window,
    },
    input::{pointer::CursorImageStatus, Seat, SeatHandler, SeatState},
    output::{Mode, Output, PhysicalProperties, Subpixel},
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel::{ResizeEdge, State},
        wayland_server::{
            backend::ObjectId,
            protocol::{
                wl_buffer::WlBuffer, wl_output::WlOutput, wl_seat::WlSeat, wl_surface::WlSurface,
            },
            Client, DisplayHandle, Resource,
        },
    },
    utils::{IsAlive, Logical, Point, Rectangle, Serial, Transform, SERIAL_COUNTER},
    wayland::{
        buffer::BufferHandler,
        compositor::{
            add_pre_commit_hook, get_parent, with_states, BufferAssignment, CompositorClientState,
            CompositorHandler, CompositorState, SubsurfaceCachedState, SurfaceAttributes,
            SUBSURFACE_ROLE,
        },
        dmabuf::get_dmabuf,
        fractional_scale::{
            with_fractional_scale, FractionalScaleHandler, FractionalScaleManagerState,
        },
        output::OutputHandler,
        selection::{
            data_device::{
                set_data_device_focus, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState,
                ServerDndGrabHandler,
            },
            SelectionHandler, SelectionSource, SelectionTarget,
        },
        shell::xdg::{
            Configure, PopupSurface, PositionerState, ToplevelSurface, XdgShellHandler,
            XdgShellState, XdgToplevelSurfaceData,
        },
        shm::{with_buffer_contents, ShmHandler, ShmState},
        viewporter::ViewporterState,
    },
};
use std::{
    collections::HashMap,
    io,
    ptr::NonNull,
    time::{Duration, Instant},
};

use desk::Wish;
pub(crate) use desk::TAG;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Default)]
struct ReplyBytes {
    data: Vec<u8>,
    overflow: bool,
}

pub(super) enum Response {
    Bytes(Vec<u8>),
    InvalidWindow,
    TooLarge,
    InputError(&'static str),
}

impl std::io::Write for ReplyBytes {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self.overflow || bytes.len() > super::MAX_REPLY - self.data.len() {
            self.overflow = true;
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        self.data.write(bytes)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Anonymous or memfd-backed mapping for one offscreen Pixman target.
///
/// Going straight to mmap avoids the redundant calloc inside Pixman and keeps
/// glibc's dynamic mmap threshold from pinning an 8 MiB framebuffer on the
/// worker heap after the second capture.
pub(super) struct TargetBuffer {
    ptr: NonNull<u8>,
    len: usize,
    offset: usize,
    width: usize,
    height: usize,
    stride: usize,
}

impl TargetBuffer {
    fn size(&self) -> smithay::utils::Size<i32, smithay::utils::Physical> {
        (self.width as i32, self.height as i32).into()
    }

    #[cfg(test)]
    pub(super) fn new(size: (i32, i32)) -> Result<Self> {
        Self::allocate(size, None)
    }

    fn allocate(size: (i32, i32), file: Option<(&std::fs::File, usize)>) -> Result<Self> {
        use std::os::fd::AsRawFd;
        let width = usize::try_from(size.0).ok().filter(|&w| w > 0);
        let height = usize::try_from(size.1).ok().filter(|&h| h > 0);
        let (Some(width), Some(height)) = (width, height) else {
            return Err("Invalid capture size".into());
        };
        let offset = file.map_or(0, |(_, o)| o);
        if !offset.is_multiple_of(4) {
            return Err("Unaligned target offset".into());
        }
        let stride = width.checked_mul(4).ok_or("Capture stride overflow")?;
        let pixel_len = stride.checked_mul(height).ok_or("Capture size overflow")?;
        let len = pixel_len
            .checked_add(offset)
            .ok_or("Capture size overflow")?;
        let (flags, fd) = if let Some((file, _)) = file {
            file.set_len(len as u64)?;
            (libc::MAP_SHARED, file.as_raw_fd())
        } else {
            (libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1)
        };
        // SAFETY: the target is anonymous or a private new memfd extended to len.
        // No other process receives a descriptor until we unmap and seal it.
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                flags,
                fd,
                0,
            )
        };
        if raw == libc::MAP_FAILED {
            return Err(io::Error::last_os_error().into());
        }
        let ptr = NonNull::new(raw.cast::<u8>()).ok_or("Null capture mapping")?;
        Ok(Self {
            ptr,
            len,
            offset,
            width,
            height,
            stride,
        })
    }

    #[cfg(test)]
    pub(super) fn with_image<T>(
        &mut self,
        render: impl FnOnce(&mut smithay::reexports::pixman::Image<'static, 'static>) -> Result<T>,
    ) -> Result<T> {
        self.with_image_format(Fourcc::Abgr8888, render)
    }

    fn with_image_format<T>(
        &mut self,
        fourcc: Fourcc,
        render: impl FnOnce(&mut smithay::reexports::pixman::Image<'static, 'static>) -> Result<T>,
    ) -> Result<T> {
        let format = smithay::reexports::pixman::FormatCode::try_from(fourcc)?;
        // SAFETY: `self.ptr.add(self.offset)` is 4-byte aligned (256-byte aligned for
        // SMALL frames) and valid for `self.stride * self.height` bytes. `image` is
        // dropped before `with_image_format` returns, so it cannot outlive `self`.
        let mut image = unsafe {
            smithay::reexports::pixman::Image::from_raw_mut(
                format,
                self.width,
                self.height,
                self.ptr.as_ptr().add(self.offset).cast::<u32>(),
                self.stride,
                false,
            )?
        };
        if image.stride() != self.stride {
            return Err("Unexpected pixel stride".into());
        }
        render(&mut image)
    }

    /// Copy RGBA rows, with red and blue swapped if `bgra`.
    fn fill(&mut self, rows: &[u8], bgra: bool) -> Result<()> {
        let offset = self.offset;
        let target = &mut self.mapping_mut()[offset..];
        if target.len() != rows.len() {
            return Err("Unexpected picture size".into());
        }
        if bgra {
            for (to, from) in target.chunks_exact_mut(4).zip(rows.chunks_exact(4)) {
                to.copy_from_slice(&[from[2], from[1], from[0], from[3]]);
            }
        } else {
            target.copy_from_slice(rows);
        }
        Ok(())
    }

    fn mapping_mut(&mut self) -> &mut [u8] {
        // SAFETY: the mapping covers len writable bytes and the borrow is exclusive.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    pub(super) fn as_bytes(&self) -> &[u8] {
        // SAFETY: `self.ptr.add(self.offset)` points to `self.len - self.offset` bytes
        // zeroed by the kernel on fault and written by the render pass.
        unsafe {
            std::slice::from_raw_parts(self.ptr.as_ptr().add(self.offset), self.len - self.offset)
        }
    }
}

impl Drop for TargetBuffer {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` and `self.len` come directly from `libc::mmap` in `Self::new`.
        unsafe {
            libc::munmap(self.ptr.as_ptr().cast(), self.len);
        }
    }
}

type Drawn<R> = (Vec<WaylandSurfaceRenderElement<R>>, (i32, i32));

/// How soon a window that hid itself on the desktop may come back there.
const RETURN: Duration = Duration::from_secs(1);

struct Entry {
    window: Window,
    handle: Option<u64>,
    /// The user has it on the desktop.
    out: bool,
    /// When it hid itself there. Some toolkits show the window again at once.
    hid: Option<Instant>,
}

pub(super) struct Scene {
    id: String,
    size: (i32, i32),
    compositor: CompositorState,
    shm: ShmState,
    pools: shm::Pools,
    display: DisplayHandle,
    data_device: DataDeviceState,
    shell: XdgShellState,
    seats: SeatState<Self>,
    seat: Seat<Self>,
    output: Output,
    popups: PopupManager,
    space: Space<Window>,
    entries: Vec<Entry>,
    layout: Vec<(ObjectId, Rectangle<i32, Logical>)>,
    revision: u64,
    frame_number: u64,
    cursor: Option<Point<i32, Logical>>,
    serial: u64,
    attached: HashMap<ObjectId, u64>,
    renderer: PixmanRenderer,
    card: Option<card::Card>,
    _viewporter: ViewporterState,
    start: Instant,
    pub pending: bool,
    pub dirty: bool,
    pub read_watch: Option<(std::os::unix::net::UnixStream, std::os::fd::OwnedFd)>,
    read_serial: u64,
    pub(super) fields: crate::live::purpose::Fields,
    held: Option<hands::Held>,
    user: user::User,
    /// Where Core tells what the user does, and reads our answers.
    pub wire: Option<std::os::unix::net::UnixDatagram>,
    /// Open menus on the hidden screen that asked for the keyboard.
    menus: Vec<PopupSurface>,
    desk: Option<desk::Desk>,
    /// The agent is done here, and this was the last time the user had a
    /// window of this run.
    kept: Option<Instant>,
}

impl Scene {
    pub fn new(
        dh: &DisplayHandle,
        id: String,
        size: (i32, i32),
        card: Option<&std::path::Path>,
    ) -> Result<Self> {
        #[cfg(test)]
        if std::env::var_os("TEST_AGENT_NO_RENDERER").is_some() {
            return Err("Simulated Pixman setup failure".into());
        }
        let renderer = PixmanRenderer::new()?;
        // Without it the run still works for apps that draw in software. Core
        // decides whether that is enough.
        let card = card.and_then(|path| {
            card::Card::open(path, dh)
                .inspect_err(|e| eprintln!("agent: no graphics card for this run: {e}"))
                .ok()
        });
        let output = Output::new(
            "agent".into(),
            PhysicalProperties {
                size: (0, 0).into(),
                subpixel: Subpixel::Unknown,
                make: "Workspace".into(),
                model: "Virtual".into(),
            },
        );
        let mode = Mode {
            size: size.into(),
            refresh: 60000,
        };
        output.change_current_state(
            Some(mode),
            Some(Transform::Normal),
            Some(smithay::output::Scale::Integer(1)),
            Some((0, 0).into()),
        );
        output.set_preferred(mode);
        output.create_global::<Self>(dh);
        let mut space = Space::default();
        space.map_output(&output, (0, 0));
        let mut seats = SeatState::new();
        let mut seat = seats.new_wl_seat(dh, "agent");
        seat.add_keyboard(user::agent_keys(), 200, 25)?;
        crate::live::purpose::Fields::install::<Self>(dh);
        seat.add_pointer();
        smithay::wayland::relative_pointer::RelativePointerManagerState::new::<Self>(dh);
        smithay::wayland::pointer_constraints::PointerConstraintsState::new::<Self>(dh);
        smithay::wayland::cursor_shape::CursorShapeManagerState::new::<Self>(dh);
        FractionalScaleManagerState::new::<Self>(dh);
        Ok(Self {
            id,
            size,
            renderer,
            card,
            _viewporter: ViewporterState::new::<Self>(dh),
            output,
            space,
            seat,
            seats,
            compositor: CompositorState::new::<Self>(dh),
            display: dh.clone(),
            data_device: DataDeviceState::new::<Self>(dh),
            pools: Default::default(),
            shm: ShmState::new::<Self>(dh, vec![]),
            shell: XdgShellState::new::<Self>(dh),
            popups: Default::default(),
            entries: vec![],
            layout: vec![],
            revision: 1,
            frame_number: 0,
            cursor: None,
            serial: 0,
            attached: HashMap::new(),
            start: Instant::now(),
            pending: false,
            dirty: false,
            read_watch: None,
            read_serial: 0,
            fields: Default::default(),
            held: None,
            user: Default::default(),
            wire: None,
            menus: vec![],
            desk: None,
            kept: None,
        })
    }

    pub fn refresh(&mut self) {
        self.popups.cleanup();
        self.entries.retain(|entry| entry.window.alive());
        self.space.refresh();
        self.menus.retain(|menu| menu.alive());
        self.check_layout();
        let on_top = self.space.elements().next_back().cloned();
        let top = on_top
            .as_ref()
            .and_then(|w| w.toplevel())
            .map(|top| top.wl_surface().clone());
        let focus = if self.user.hand == Some(user::Hand::Window) {
            self.desk_focus()
        } else {
            on_top.and_then(|w| self.menu_of(&w)).or(top.clone())
        };
        if let Some(keyboard) = self.seat.get_keyboard() {
            if keyboard.current_focus() != focus {
                keyboard.set_focus(self, focus, SERIAL_COUNTER.next_serial());
                for window in self.space.elements() {
                    if let Some(surface) = window.toplevel() {
                        if window.set_activated(Some(surface.wl_surface()) == top.as_ref()) {
                            surface.send_pending_configure();
                        }
                    }
                }
            }
        }
    }

    // Compare the drawing order after Smithay applies the whole batch of commits.
    // Moving or removing a subsurface need not damage any buffer.
    fn check_layout(&mut self) {
        let mut count = 0;
        let mut changed = false;
        let mut compare = |node| {
            if self.layout.get(count) != Some(&node) {
                changed = true;
                self.layout.truncate(count);
                self.layout.push(node);
            }
            count += 1;
        };
        for window in self.space.elements() {
            let geometry = window.geometry();
            window.with_surfaces(|surface, states| {
                let rect = if states.role == Some(SUBSURFACE_ROLE) {
                    let mut state = states.cached_state.get::<SubsurfaceCachedState>();
                    Rectangle::new(state.current().location, Default::default())
                } else {
                    geometry
                };
                compare((surface.id(), rect));
                if let Some(size) = states
                    .data_map
                    .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()
                    .and_then(|state| state.lock().ok()?.surface_size())
                {
                    compare((surface.id(), Rectangle::from_size(size)));
                }
            });
            // The same offset that the renderer uses.
            for (popup, offset) in window
                .toplevel()
                .into_iter()
                .flat_map(|top| PopupManager::popups_for_surface(top.wl_surface()))
            {
                let loc = offset - popup.geometry().loc;
                compare((
                    popup.wl_surface().id(),
                    Rectangle::new(loc, Default::default()),
                ));
            }
        }
        if changed || self.layout.len() != count {
            self.dirty = true;
            self.revision += 1;
        }
        self.layout.truncate(count);
    }

    fn place_popup(&self, popup: &PopupSurface, positioner: PositionerState) -> bool {
        let kind = PopupKind::Xdg(popup.clone());
        let Some(origin) = find_popup_root_surface(&kind).ok().and_then(|root| {
            let window = self
                .space
                .elements()
                .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == &root))?;
            self.space.element_location(window)
        }) else {
            popup.send_popup_done();
            return false;
        };
        let mut bounds = self.bounds();
        bounds.loc -= origin + get_popup_toplevel_coords(&kind);
        popup.with_pending_state(|s| {
            s.geometry = positioner.get_unconstrained_geometry(bounds);
            s.positioner = positioner;
        });
        true
    }

    pub fn frame(&mut self) {
        self.pending = false;
        self.cursor_frames();
        for window in self.space.elements() {
            window.send_frame(&self.output, self.start.elapsed(), None, |_, _| {
                Some(self.output.clone())
            });
        }
    }

    pub fn windows(&self) -> Result<Vec<u8>> {
        let windows: Vec<_> = self
            .entries
            .iter()
            .filter_map(|entry| {
                let handle = entry.handle?;
                let app_id = with_states(entry.window.toplevel()?.wl_surface(), |states| {
                    states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|d| {
                            let data = d.lock().ok()?;
                            data.app_id.as_ref().filter(|s| s.len() <= 255).cloned()
                        })
                });
                if entry.out {
                    return Some(serde_json::json!({
                        "handle": format!("{}-{handle}", self.id),
                        "app_id": app_id,
                        "taken": true,
                    }));
                }
                let geometry = self.space.element_geometry(&entry.window)?;
                Some(serde_json::json!({
                    "handle": format!("{}-{handle}", self.id),
                    "app_id": app_id,
                    "revision": self.revision,
                    "frame": self.frame_number,
                    "focused": self.space.elements().next_back() == Some(&entry.window),
                    "x": geometry.loc.x,
                    "y": geometry.loc.y,
                    "width": geometry.size.w,
                    "height": geometry.size.h,
                }))
            })
            .collect();
        let mut bytes = ReplyBytes::default();
        serde_json::to_writer(&mut bytes, &windows)?;
        Ok(bytes.data)
    }

    /// What to draw and how large: the whole screen for handle 0, or one window.
    fn elements<R>(
        &self,
        renderer: &mut R,
        handle: u64,
        size: (i32, i32),
        scale: f64,
        private: bool,
    ) -> Option<Drawn<R>>
    where
        R: Renderer + ImportAll,
        R::TextureId: Clone + 'static,
    {
        if handle != 0 {
            let entry = self
                .entries
                .iter()
                .find(|e| e.handle == Some(handle) && !e.out)?;
            let geo = entry.window.geometry();
            let size = (geo.size.w, geo.size.h);
            if size.0 <= 0 || size.1 <= 0 || size.0 > self.size.0 || size.1 > self.size.1 {
                return None;
            }
            let elements = entry.window.render_elements(
                renderer,
                (Point::<i32, Logical>::default() - geo.loc).to_physical(1),
                1.0.into(),
                1.0,
            );
            return Some((elements, size));
        }
        let mut elements = vec![];
        for window in self.space.elements().rev() {
            if private {
                let (title, app) = crate::overview::window_metadata(window);
                if self.fields.sensitive(window) || !crate::live::eyes::allowed(&title, &app) {
                    continue;
                }
            }
            let loc = self.space.element_location(window).unwrap() - window.geometry().loc;
            elements.extend(window.render_elements::<WaylandSurfaceRenderElement<_>>(
                renderer,
                loc.to_physical_precise_round(scale),
                scale.into(),
                1.0,
            ));
        }
        Some((elements, size))
    }

    fn render(
        &mut self,
        handle: u64,
        size: (i32, i32),
        scale: f64,
        format: Fourcc,
        file: Option<(&std::fs::File, usize)>,
        skip_clear_if_covered: bool,
    ) -> Result<Option<TargetBuffer>> {
        let private = format == Fourcc::Argb8888 && file.is_some();
        if let Some(mut card) = self.card.take() {
            let drawn = self.elements(card.renderer(), handle, size, scale, private);
            let result = drawn
                .map(|(elements, size)| {
                    let mut buffer = TargetBuffer::allocate(size, file)?;
                    card.draw(&elements, size.into(), scale, Color32F::BLACK, |rows| {
                        buffer.fill(rows, format != Fourcc::Abgr8888)
                    })??;
                    Ok(buffer)
                })
                .transpose();
            self.card = Some(card);
            return result;
        }
        let mut renderer = std::mem::replace(&mut self.renderer, PixmanRenderer::new()?);
        let drawn = self.elements(&mut renderer, handle, size, scale, private);
        self.renderer = renderer;
        let Some((elements, size)) = drawn else {
            return Ok(None);
        };
        let mut buffer = TargetBuffer::allocate(size, file)?;
        buffer.with_image_format(format, |target| {
            let mut framebuffer = self.renderer.bind(target)?;
            let mut frame =
                self.renderer
                    .render(&mut framebuffer, size.into(), Transform::Normal)?;
            let full = Rectangle::from_size(size.into());
            let damage = [full];
            let covered = skip_clear_if_covered
                && elements.iter().any(|e| {
                    let geo = e.geometry(scale.into());
                    e.opaque_regions(scale.into()).iter().any(|r| {
                        let mut r = *r;
                        r.loc += geo.loc;
                        r.contains_rect(full)
                    })
                });
            if !covered {
                frame.clear(Color32F::BLACK, &damage)?;
            }
            draw_render_elements(&mut frame, scale, &elements, &damage)?;
            let _ = frame.finish()?;
            Ok(())
        })?;
        Ok(Some(buffer))
    }

    /// Whether this run draws on the graphics card.
    pub fn accelerated(&self) -> bool {
        self.card.is_some()
    }

    pub fn rest(&mut self) {
        if let Some(card) = &mut self.card {
            card.rest();
        }
    }

    pub fn live_info(
        &mut self,
        token: u64,
    ) -> Result<(Vec<u8>, Option<std::os::unix::net::UnixStream>)> {
        use voice_protocol::live::{Area, WindowInfo};
        let size = super::frames::dimensions((self.size.0 as u32, self.size.1 as u32), token);
        let scale = (size.0 as f32 / self.size.0 as f32).min(size.1 as f32 / self.size.1 as f32);
        let mut caret = None;
        let windows: Vec<_> = self
            .space
            .elements()
            .rev()
            .filter_map(|win| {
                let window = self.entries.iter().find(|e| e.window == *win)?.handle?;
                let geo = self.space.element_geometry(win)?;
                let (title, app) = crate::overview::window_metadata(win);
                if self.fields.sensitive(win) || !crate::live::eyes::allowed(&title, &app) {
                    return None;
                }
                let info = WindowInfo {
                    window,
                    title: title.chars().take(64).collect(),
                    app: app.chars().take(48).collect(),
                    focused: self.space.elements().next_back() == Some(win),
                    area: Area {
                        x: geo.loc.x as f32 * scale,
                        y: geo.loc.y as f32 * scale,
                        w: geo.size.w as f32 * scale,
                        h: geo.size.h as f32 * scale,
                    },
                };
                if info.focused {
                    let origin = self.space.element_location(win)? - win.geometry().loc;
                    caret = self.fields.caret(win, &info, origin, scale as f64, size);
                }
                Some(info)
            })
            .take(24)
            .collect();
        self.read_serial = self.read_serial.wrapping_add(1);
        let reading = (|| {
            let [info] = windows.as_slice() else {
                return None;
            };
            let win = self.space.elements().next_back()?;
            if self.space.elements().count() != 1
                || self.fields.terminal(win)
                || !Rectangle::from_size(self.size.into())
                    .contains_rect(self.space.element_geometry(win)?)
            {
                return None;
            }
            let surface = win.toplevel()?.wl_surface();
            if self.seat.get_keyboard()?.current_focus().as_ref() != Some(surface) {
                return None;
            }
            let client = surface.client()?;
            let pin = client.get_data::<Peer>()?.socket.pin()?;
            let mut geometry =
                crate::live::controls::Geometry::read(win, &self.display, info, &pin)?;
            geometry.serial = self.read_serial;
            let (a, b) = std::os::unix::net::UnixStream::pair().ok()?;
            self.read_watch = Some((a, pin));
            Some((geometry, b))
        })();
        let (geometry, watch) = reading.unzip();
        Ok((
            serde_json::to_vec(&super::frames::LiveInfo {
                geometry,
                watch: None,
                caret,
                bounds: self.size,
                size,
                revision: self.revision,
                at_ns: crate::voice::monotonic_ns().unwrap_or_default(),
                windows,
            })?,
            watch,
        ))
    }

    pub fn stream(&mut self, token: u64) -> Result<std::os::fd::OwnedFd> {
        use super::frames;
        use smithay::reexports::rustix::fs::{memfd_create, MemfdFlags};
        use std::fs::File;
        let mode = token & frames::MODE_MASK;
        let (w, h) = frames::dimensions((self.size.0 as u32, self.size.1 as u32), token);
        let scale = (w as f64 / self.size.0 as f64).min(h as f64 / self.size.1 as f64);
        let file = File::from(memfd_create(
            c"agent-frame",
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )?);
        let offset = if mode == frames::SMALL {
            frames::HEADER
        } else {
            0
        };
        let format = if mode == frames::LIVE {
            Fourcc::Argb8888
        } else if mode == frames::FULL {
            Fourcc::Xrgb8888
        } else {
            Fourcc::Abgr8888
        };
        let mut target = self
            .render(
                0,
                (w as i32, h as i32),
                scale,
                format,
                Some((&file, offset)),
                true,
            )?
            .ok_or("Missing output")?;
        if mode == frames::FULL {
            if let Some(cursor) = self.cursor {
                target.draw_cursor(cursor.to_physical_precise_round(scale));
            }
        }
        if mode == frames::SMALL {
            let header = &mut target.mapping_mut()[..offset];
            if let Some(top) = self.space.elements().next_back().and_then(|w| w.toplevel()) {
                with_states(top.wl_surface(), |states| {
                    header[0] = 1;
                    if let Some(data) = states
                        .data_map
                        .get::<XdgToplevelSurfaceData>()
                        .and_then(|d| d.lock().ok())
                    {
                        if let Some(name) = data.app_id.as_ref().filter(|s| s.len() < header.len())
                        {
                            header[1..=name.len()].copy_from_slice(name.as_bytes());
                        }
                    }
                });
            }
        }
        drop(target);
        Ok(super::finish_memfd(file)?)
    }

    pub fn capture(&mut self, handle: u64) -> Result<Response> {
        let Some(buffer) = self.render(handle, self.size, 1.0, Fourcc::Abgr8888, None, false)?
        else {
            return Ok(Response::InvalidWindow);
        };
        let size = (buffer.width, buffer.height);
        let mut bytes = ReplyBytes::default();
        let mut encoder = png::Encoder::new(&mut bytes, size.0 as u32, size.1 as u32);
        encoder.set_color(png::ColorType::Rgba);
        encoder.add_text_chunk("revision".into(), self.revision.to_string())?;
        encoder.add_text_chunk("frame".into(), self.frame_number.to_string())?;
        // A 4K frame can exceed the reply limit. Stream large frames into
        // the bounded sink so encoding stops as soon as the PNG is too big.
        let large = buffer.as_bytes().len() > super::MAX_REPLY;
        encoder.set_compression(if large {
            png::Compression::Fastest
        } else {
            png::Compression::Fast
        });
        let mut writer = encoder.write_header()?;
        let encode = || -> std::result::Result<(), png::EncodingError> {
            if large {
                use std::io::Write;
                let mut stream = writer.stream_writer_with_size(super::STREAM_CHUNK)?;
                stream.write_all(buffer.as_bytes())?;
                stream.finish()?;
            } else {
                writer.write_image_data(buffer.as_bytes())?;
            }
            // Dropping the writer would discard a failure on the final chunk.
            writer.finish()
        };
        let result = encode();
        if bytes.overflow {
            return Ok(Response::TooLarge);
        }
        result?;
        Ok(Response::Bytes(bytes.data))
    }
}

impl CompositorHandler for Scene {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor
    }
    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        &client.get_data::<Peer>().unwrap().compositor
    }
    fn new_surface(&mut self, surface: &WlSurface) {
        if self.attached.len() >= 128 {
            surface.post_error(0u32, "Too many agent surfaces");
            return;
        }
        self.attached.insert(surface.id(), 0);
        // Charge the last attachment on each surface, including synchronized
        // subsurfaces whose commits wait for a parent.
        add_pre_commit_hook::<Self, _>(surface, |scene, _, surface| {
            let bytes = with_states(surface, |states| {
                let mut attributes = states.cached_state.get::<SurfaceAttributes>();
                let pending = attributes.pending();
                match pending.buffer.as_ref()? {
                    BufferAssignment::Removed => Some(0),
                    BufferAssignment::NewBuffer(buffer) => {
                        with_buffer_contents(buffer, |_, _, data| {
                            (data.stride as u64).saturating_mul(data.height as u64)
                        })
                        .ok()
                        .or_else(|| {
                            let size = get_dmabuf(buffer).ok()?.size();
                            Some(size.w as u64 * size.h as u64 * 4)
                        })
                    }
                }
            });
            if let Some(bytes) = bytes {
                let previous = scene.attached.remove(&surface.id());
                if previous.is_some()
                    && bytes <= (256u64 << 20).saturating_sub(scene.attached.values().sum())
                {
                    scene.attached.insert(surface.id(), bytes);
                } else {
                    surface.post_error(0u32, "Agent buffer limit exceeded");
                }
            }
        });
    }
    fn destroyed(&mut self, surface: &WlSurface) {
        self.dirty = true;
        self.attached.remove(&surface.id());
    }
    fn commit(&mut self, surface: &WlSurface) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let out = self.is_out(&root);
        self.committed(surface, out);
        self.desk_commit(&root);
    }
}

impl Scene {
    fn committed(&mut self, surface: &WlSurface, out: bool) {
        // Smithay applies synchronized children when their parent commits.
        // Read the new state before the renderer takes the buffer and damage.
        with_states(surface, |states| {
            let mut attributes = states.cached_state.get::<SurfaceAttributes>();
            let current = attributes.current();
            if !out && (current.buffer.is_some() || !current.damage.is_empty()) {
                self.dirty = true;
                self.frame_number += 1;
            }
            // Smithay drains damage only for a newly attached buffer.
            if !matches!(current.buffer, Some(BufferAssignment::NewBuffer(_))) {
                current.damage.clear();
            }
        });
        on_commit_buffer_handler::<Self>(surface);
        self.popups.commit(surface);
        if !out {
            self.pending = true;
        }
        if let Some(PopupKind::Xdg(popup)) = self.popups.find_popup(surface) {
            if !popup.is_initial_configure_sent() {
                if out {
                    self.menu_ready(surface);
                } else {
                    let _ = popup.send_configure();
                }
            }
        }
        let Some(entry) = self.entries.iter_mut().find(|e| {
            e.window
                .toplevel()
                .is_some_and(|top| top.wl_surface() == surface)
        }) else {
            return;
        };
        let window = &entry.window;
        let top = window.toplevel().unwrap();
        if !top.is_initial_configure_sent() {
            top.send_configure();
        }
        window.on_commit();
        if with_renderer_surface_state(surface, |state| state.buffer().is_some()) != Some(true) {
            if std::mem::take(&mut entry.out) {
                entry.hid = Some(Instant::now());
            }
            if entry.handle.take().is_some() {
                self.space.unmap_elem(window);
                self.sweep();
            }
            return;
        }
        if entry.out {
            return;
        }
        let size = window.geometry().size;
        let loc = ((self.size.0 - size.w) / 2, (self.size.1 - size.h) / 2);
        if entry.handle.is_none() {
            self.serial += 1;
            entry.handle = Some(self.serial);
            let window = window.clone();
            let hid = entry.hid.take().is_some_and(|t| t.elapsed() < RETURN);
            if hid || self.follows(&window) {
                self.show_outside(&window);
            } else {
                self.space.map_element(window, loc, false);
            }
        } else if self.space.element_location(window) != Some(loc.into()) {
            self.space.map_element(window.clone(), loc, false);
        }
    }
}

fn configure(size: (i32, i32), top: ToplevelSurface, state: State, enabled: bool) {
    top.with_pending_state(|pending| {
        if enabled {
            pending.states.set(state);
        } else {
            pending.states.unset(state);
        }
        pending.size = (pending.states.contains(State::Fullscreen)
            || pending.states.contains(State::Maximized))
        .then(|| size.into());
    });
    if top.is_initial_configure_sent() {
        top.send_configure();
    }
}

impl XdgShellHandler for Scene {
    fn xdg_shell_state(&mut self) -> &mut XdgShellState {
        &mut self.shell
    }
    fn new_toplevel(&mut self, top: ToplevelSurface) {
        top.with_pending_state(|pending| pending.bounds = Some(self.size.into()));
        self.entries.push(Entry {
            window: Window::new_wayland_window(top),
            handle: None,
            out: false,
            hid: None,
        });
    }
    fn title_changed(&mut self, top: ToplevelSurface) {
        self.renamed(&top);
    }
    fn app_id_changed(&mut self, top: ToplevelSurface) {
        self.renamed(&top);
    }
    fn fullscreen_request(&mut self, top: ToplevelSurface, _: Option<WlOutput>) {
        if !self.ask(&top, Wish::Fullscreen(true)) {
            configure(self.size, top, State::Fullscreen, true);
        }
    }
    fn unfullscreen_request(&mut self, top: ToplevelSurface) {
        if !self.ask(&top, Wish::Fullscreen(false)) {
            configure(self.size, top, State::Fullscreen, false);
        }
    }
    fn maximize_request(&mut self, top: ToplevelSurface) {
        if !self.ask(&top, Wish::Maximize(true)) {
            configure(self.size, top, State::Maximized, true);
        }
    }
    fn unmaximize_request(&mut self, top: ToplevelSurface) {
        if !self.ask(&top, Wish::Maximize(false)) {
            configure(self.size, top, State::Maximized, false);
        }
    }
    fn minimize_request(&mut self, top: ToplevelSurface) {
        self.ask(&top, Wish::Minimize);
    }
    fn move_request(&mut self, top: ToplevelSurface, _: WlSeat, _: Serial) {
        self.ask(&top, Wish::Move);
    }
    fn resize_request(&mut self, top: ToplevelSurface, _: WlSeat, _: Serial, edges: ResizeEdge) {
        self.ask(&top, Wish::Resize(edges));
    }
    fn show_window_menu(
        &mut self,
        top: ToplevelSurface,
        _: WlSeat,
        _: Serial,
        at: Point<i32, Logical>,
    ) {
        self.ask(&top, Wish::Menu(at));
    }
    fn ack_configure(&mut self, surface: WlSurface, configure: Configure) {
        if let Configure::Toplevel(configure) = configure {
            self.confirmed(&surface, configure.serial);
        }
    }
    fn new_popup(&mut self, popup: PopupSurface, positioner: PositionerState) {
        if self.open_menu(&popup, &positioner) || self.place_popup(&popup, positioner) {
            let _ = self.popups.track_popup(PopupKind::Xdg(popup));
        }
    }
    fn grab(&mut self, popup: PopupSurface, _: WlSeat, _: Serial) {
        // It stays open until a click somewhere else, like on any desktop.
        if !self.grab_menu(&popup) {
            self.menus.push(popup);
        }
    }
    fn reposition_request(&mut self, popup: PopupSurface, positioner: PositionerState, token: u32) {
        if self.move_menu(&popup, &positioner, token) {
            return;
        }
        if self.place_popup(&popup, positioner) {
            popup.send_repositioned(token);
        }
    }
}

crate::live::purpose::implement!(Scene);
impl crate::live::purpose::HasFields for Scene {
    fn field_changed(&mut self) {
        self.dirty = true;
    }
    fn fields(&mut self) -> &mut crate::live::purpose::Fields {
        &mut self.fields
    }
}
impl SeatHandler for Scene {
    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&WlSurface>) {
        self.fields.focus(focused);
        let client = focused.and_then(|surface| self.display.get_client(surface.id()).ok());
        set_data_device_focus(&self.display, seat, client);
    }
    fn cursor_image(&mut self, _: &Seat<Self>, image: CursorImageStatus) {
        self.set_cursor(image);
    }
    type KeyboardFocus = WlSurface;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;
    fn seat_state(&mut self) -> &mut SeatState<Self> {
        &mut self.seats
    }
}
impl BufferHandler for Scene {
    fn buffer_destroyed(&mut self, buffer: &WlBuffer) {
        self.pools.buffer_destroyed(buffer);
        if let Some(card) = &mut self.card {
            card.forget(&buffer.id());
        }
    }
}
impl ShmHandler for Scene {
    fn shm_state(&self) -> &ShmState {
        &self.shm
    }
}
impl OutputHandler for Scene {}
delegate_compositor!(Scene);
mod shm;
delegate_seat!(Scene);
delegate_output!(Scene);
delegate_xdg_shell!(Scene);

// GTK requires a data device. This seat and its selections die with the worker.
impl SelectionHandler for Scene {
    /// Which offer of the desktop's clipboard.
    type SelectionUserData = u64;

    fn new_selection(
        &mut self,
        target: SelectionTarget,
        source: Option<SelectionSource>,
        _: Seat<Self>,
    ) {
        if let (SelectionTarget::Clipboard, Some(source)) = (target, source) {
            self.copied(source.mime_types());
        }
    }

    fn send_selection(
        &mut self,
        target: SelectionTarget,
        mime: String,
        fd: std::os::fd::OwnedFd,
        _: Seat<Self>,
        offer: &u64,
    ) {
        if target == SelectionTarget::Clipboard {
            self.paste(mime, fd, *offer);
        }
    }
}
impl DataDeviceHandler for Scene {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device
    }
}
impl ClientDndGrabHandler for Scene {}
impl ServerDndGrabHandler for Scene {}
delegate_data_device!(Scene);

impl FractionalScaleHandler for Scene {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        let mut root = surface.clone();
        while let Some(parent) = get_parent(&root) {
            root = parent;
        }
        let scale = self.scale_of(&root);
        with_states(&surface, |states| {
            with_fractional_scale(states, |f| f.set_preferred_scale(scale));
        });
    }
}
smithay::delegate_fractional_scale!(Scene);

impl smithay::wayland::tablet_manager::TabletSeatHandler for Scene {}
smithay::delegate_cursor_shape!(Scene);

smithay::delegate_relative_pointer!(Scene);
smithay::delegate_viewporter!(Scene);
