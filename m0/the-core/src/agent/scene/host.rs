//! The worker as a client of the desktop. This file only speaks the protocol:
//! it binds what the desktop offers and turns its events into a list. `desk`
//! decides what they mean for the windows behind it.
use crate::agent::user::{Keys, Wheel};
use smithay::input::pointer::CursorIcon;
use smithay_client_toolkit::reexports::{
    client::{
        delegate_noop, event_created_child,
        globals::{registry_queue_init, GlobalList, GlobalListContents},
        protocol::{
            wl_buffer::{self, WlBuffer},
            wl_callback::{self, WlCallback},
            wl_compositor::WlCompositor,
            wl_data_device::{self, WlDataDevice},
            wl_data_device_manager::WlDataDeviceManager,
            wl_data_offer::{self, WlDataOffer},
            wl_data_source::{self, WlDataSource},
            wl_keyboard::{self, WlKeyboard},
            wl_pointer::{self, WlPointer},
            wl_region::WlRegion,
            wl_registry::{self, WlRegistry},
            wl_seat::WlSeat,
            wl_shm::WlShm,
            wl_shm_pool::WlShmPool,
            wl_surface::WlSurface,
        },
        Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
    },
    protocols::{
        wp::{
            cursor_shape::v1::client::{
                wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1},
                wp_cursor_shape_manager_v1::WpCursorShapeManagerV1,
            },
            fractional_scale::v1::client::{
                wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1,
                wp_fractional_scale_v1::{self, WpFractionalScaleV1},
            },
            linux_dmabuf::zv1::client::{
                zwp_linux_buffer_params_v1::{self, ZwpLinuxBufferParamsV1},
                zwp_linux_dmabuf_v1::{self, ZwpLinuxDmabufV1},
            },
            pointer_constraints::zv1::client::{
                zwp_locked_pointer_v1::{self, ZwpLockedPointerV1},
                zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
            },
            relative_pointer::zv1::client::{
                zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1,
                zwp_relative_pointer_v1::{self, ZwpRelativePointerV1},
            },
            viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
        },
        xdg::shell::client::{
            xdg_popup::{self, XdgPopup},
            xdg_positioner::XdgPositioner,
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        },
    },
};
use std::{
    fs::File,
    os::{
        fd::{AsFd, BorrowedFd, OwnedFd},
        unix::net::UnixStream,
    },
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Names one of our surfaces on the desktop.
pub(super) type Key = u64;

#[derive(Debug)]
pub(super) enum Event {
    Size {
        key: Key,
        size: (i32, i32),
        states: Vec<u32>,
    },
    Place {
        key: Key,
        at: (i32, i32),
        size: (i32, i32),
    },
    Moved {
        key: Key,
        token: u32,
    },
    Configure {
        key: Key,
        serial: u32,
    },
    Close(Key),
    Dismiss(Key),
    /// The desktop drew the last picture and wants the next one.
    Drawn(Key),
    /// A buffer is free again.
    Freed,
    Scale(Key, f64),
    Hover {
        key: Key,
        at: (f64, f64),
    },
    Away,
    Button {
        button: u32,
        down: bool,
    },
    Wheel(Wheel),
    Nudge {
        delta: (f64, f64),
        raw: (f64, f64),
    },
    Locked(bool),
    Focus(Key),
    Blur(Key),
    Key {
        code: u32,
        down: bool,
    },
    /// The layout or a lock key changed. `Host::keys` has the new state.
    Locks,
    Clipboard,
    /// Another app took the clipboard.
    Lost,
    Wanted {
        source: WlDataSource,
        mime: String,
        fd: OwnedFd,
    },
}

/// The desktop's clipboard, as it offers it to us.
#[derive(Default)]
pub(super) struct Offer {
    pub offer: Option<WlDataOffer>,
    pub mimes: Vec<String>,
}

#[derive(Default)]
pub(super) struct Host {
    pub events: Vec<Event>,
    pub keys: Keys,
    /// The last press, for requests that need one.
    pub press: u32,
    pub entered: u32,
    wheel: Wheel,
    scrolled: bool,
    over: Option<Key>,
    incoming: Vec<(WlDataOffer, Vec<String>)>,
    pub offer: Offer,
    /// DRM formats with their modifiers.
    pub formats: Vec<(u32, u64)>,
    tested: Option<bool>,
}

pub(super) struct Link {
    pub conn: Connection,
    pub queue: EventQueue<Host>,
    pub host: Host,
    pub qh: QueueHandle<Host>,
    pub compositor: WlCompositor,
    pub shm: WlShm,
    pub shell: XdgWmBase,
    pub seat: WlSeat,
    pub pointer: WlPointer,
    _keyboard: WlKeyboard,
    pub viewporter: WpViewporter,
    fractional: Option<WpFractionalScaleManagerV1>,
    pub dmabuf: Option<ZwpLinuxDmabufV1>,
    _relative: Option<ZwpRelativePointerV1>,
    constraints: Option<ZwpPointerConstraintsV1>,
    shapes: Option<WpCursorShapeDeviceV1>,
    clipboard: Option<(WlDataDeviceManager, WlDataDevice)>,
}

impl Link {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::from_socket(UnixStream::connect(path)?)?;
        let (globals, queue) = registry_queue_init::<Host>(&conn)?;
        let qh = queue.handle();
        fn optional<I>(globals: &GlobalList, qh: &QueueHandle<Host>, max: u32) -> Option<I>
        where
            I: Proxy + 'static,
            Host: Dispatch<I, ()>,
        {
            globals.bind(qh, 1..=max, ()).ok()
        }
        let seat: WlSeat = globals.bind(&qh, 5..=8, ())?;
        let pointer = seat.get_pointer(&qh, ());
        let keyboard = seat.get_keyboard(&qh, ());
        let relative = optional::<ZwpRelativePointerManagerV1>(&globals, &qh, 1)
            .map(|m| m.get_relative_pointer(&pointer, &qh, ()));
        let shapes = optional::<WpCursorShapeManagerV1>(&globals, &qh, 1)
            .map(|m| m.get_pointer(&pointer, &qh, ()));
        let clipboard = optional::<WlDataDeviceManager>(&globals, &qh, 3).map(|m| {
            let device = m.get_data_device(&seat, &qh, ());
            (m, device)
        });
        let mut link = Self {
            compositor: globals.bind(&qh, 4..=5, ())?,
            shm: globals.bind(&qh, 1..=1, ())?,
            shell: globals.bind(&qh, 1..=5, ())?,
            viewporter: globals.bind(&qh, 1..=1, ())?,
            fractional: optional(&globals, &qh, 1),
            // Version 3 lists the formats as plain events.
            dmabuf: globals.bind(&qh, 3..=3, ()).ok(),
            constraints: optional(&globals, &qh, 1),
            _relative: relative,
            shapes,
            clipboard,
            _keyboard: keyboard,
            pointer,
            seat,
            host: Host::default(),
            conn,
            qh,
            queue: {
                queue.flush()?;
                queue
            },
        };
        link.queue.roundtrip(&mut link.host)?;
        Ok(link)
    }

    /// Reads what has arrived, without waiting.
    pub fn read(&mut self) -> Result<()> {
        loop {
            self.queue.dispatch_pending(&mut self.host)?;
            let Some(guard) = self.queue.prepare_read() else {
                continue;
            };
            use smithay_client_toolkit::reexports::client::backend::WaylandError;
            match guard.read() {
                Ok(0) => break,
                Ok(_) => continue,
                Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e.into()),
            }
        }
        self.queue.dispatch_pending(&mut self.host)?;
        Ok(())
    }

    pub fn flush(&self) -> Result<()> {
        use smithay_client_toolkit::reexports::client::backend::WaylandError;
        match self.conn.flush() {
            Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => Ok(()),
            result => Ok(result?),
        }
    }

    pub fn fd(&self) -> BorrowedFd<'_> {
        self.conn.as_fd()
    }

    pub fn surface(&self, key: Key) -> WlSurface {
        self.compositor.create_surface(&self.qh, key)
    }

    pub fn fractional(&self, surface: &WlSurface, key: Key) -> Option<WpFractionalScaleV1> {
        Some(
            self.fractional
                .as_ref()?
                .get_fractional_scale(surface, &self.qh, key),
        )
    }

    /// Whether the desktop can show a graphics buffer like this one.
    pub fn accepts(
        &mut self,
        params: &ZwpLinuxBufferParamsV1,
        w: i32,
        h: i32,
        format: u32,
    ) -> bool {
        self.host.tested = None;
        params.create(w, h, format, zwp_linux_buffer_params_v1::Flags::empty());
        let _ = self.queue.roundtrip(&mut self.host);
        self.host.tested == Some(true)
    }

    pub fn shm_buffer(&self, file: &File, (w, h): (i32, i32), busy: Arc<AtomicBool>) -> WlBuffer {
        use smithay_client_toolkit::reexports::client::protocol::wl_shm::Format;
        let pool = self.shm.create_pool(file.as_fd(), w * h * 4, &self.qh, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, Format::Argb8888, &self.qh, busy);
        pool.destroy();
        buffer
    }

    pub fn lock(&self, surface: &WlSurface) -> Option<ZwpLockedPointerV1> {
        Some(self.constraints.as_ref()?.lock_pointer(
            surface,
            &self.pointer,
            None,
            Lifetime::Persistent,
            &self.qh,
            (),
        ))
    }

    pub fn shape(&self, icon: CursorIcon) {
        match &self.shapes {
            Some(shapes) => shapes.set_shape(self.host.entered, shape(icon)),
            None => self.pointer.set_cursor(self.host.entered, None, 0, 0),
        }
    }

    /// Offers the run's clipboard to the desktop.
    pub fn copy(&self, mimes: &[String], serial: u32) -> Option<WlDataSource> {
        let (manager, device) = self.clipboard.as_ref()?;
        let source = manager.create_data_source(&self.qh, ());
        for mime in mimes {
            source.offer(mime.clone());
        }
        device.set_selection(Some(&source), serial);
        Some(source)
    }
}

fn shape(icon: CursorIcon) -> Shape {
    match icon {
        CursorIcon::ContextMenu => Shape::ContextMenu,
        CursorIcon::Help => Shape::Help,
        CursorIcon::Pointer => Shape::Pointer,
        CursorIcon::Progress => Shape::Progress,
        CursorIcon::Wait => Shape::Wait,
        CursorIcon::Cell => Shape::Cell,
        CursorIcon::Crosshair => Shape::Crosshair,
        CursorIcon::Text => Shape::Text,
        CursorIcon::VerticalText => Shape::VerticalText,
        CursorIcon::Alias => Shape::Alias,
        CursorIcon::Copy => Shape::Copy,
        CursorIcon::Move => Shape::Move,
        CursorIcon::NoDrop => Shape::NoDrop,
        CursorIcon::NotAllowed => Shape::NotAllowed,
        CursorIcon::Grab => Shape::Grab,
        CursorIcon::Grabbing => Shape::Grabbing,
        CursorIcon::EResize => Shape::EResize,
        CursorIcon::NResize => Shape::NResize,
        CursorIcon::NeResize => Shape::NeResize,
        CursorIcon::NwResize => Shape::NwResize,
        CursorIcon::SResize => Shape::SResize,
        CursorIcon::SeResize => Shape::SeResize,
        CursorIcon::SwResize => Shape::SwResize,
        CursorIcon::WResize => Shape::WResize,
        CursorIcon::EwResize => Shape::EwResize,
        CursorIcon::NsResize => Shape::NsResize,
        CursorIcon::NeswResize => Shape::NeswResize,
        CursorIcon::NwseResize => Shape::NwseResize,
        CursorIcon::ColResize => Shape::ColResize,
        CursorIcon::RowResize => Shape::RowResize,
        CursorIcon::AllScroll => Shape::AllScroll,
        CursorIcon::ZoomIn => Shape::ZoomIn,
        CursorIcon::ZoomOut => Shape::ZoomOut,
        _ => Shape::Default,
    }
}

fn key_of(surface: &WlSurface) -> Option<Key> {
    surface.data::<Key>().copied()
}

impl Dispatch<WlRegistry, GlobalListContents> for Host {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

/// `on!(Interface, Data, |host, proxy, event, data| ...)`
macro_rules! on {
    ($interface:ty, $data:ty, |$host:pat_param, $proxy:pat_param, $event:pat_param, $value:pat_param| $body:expr) => {
        on!($interface, $data, |$host, $proxy, $event, $value| $body, {});
    };
    ($interface:ty, $data:ty, |$host:pat_param, $proxy:pat_param, $event:pat_param, $value:pat_param| $body:expr, {$($more:tt)*}) => {
        impl Dispatch<$interface, $data> for Host {
            fn event(
                $host: &mut Self,
                $proxy: &$interface,
                $event: <$interface as Proxy>::Event,
                $value: &$data,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                $body
            }
            $($more)*
        }
    };
}

delegate_noop!(Host: ignore WlCompositor);
delegate_noop!(Host: ignore WlShm);
delegate_noop!(Host: ignore WlShmPool);
delegate_noop!(Host: ignore WlSeat);
delegate_noop!(Host: ignore WlRegion);
delegate_noop!(Host: ignore WpViewporter);
delegate_noop!(Host: ignore WpViewport);
delegate_noop!(Host: ignore WpFractionalScaleManagerV1);
delegate_noop!(Host: ignore WpCursorShapeManagerV1);
delegate_noop!(Host: ignore WpCursorShapeDeviceV1);
delegate_noop!(Host: ignore ZwpRelativePointerManagerV1);
delegate_noop!(Host: ignore ZwpPointerConstraintsV1);
delegate_noop!(Host: ignore XdgPositioner);
delegate_noop!(Host: ignore WlDataDeviceManager);

on!(WlSurface, Key, |_, _, _, _| ());
on!(XdgWmBase, (), |_, shell, event, _| {
    if let xdg_wm_base::Event::Ping { serial } = event {
        shell.pong(serial);
    }
});
on!(XdgSurface, Key, |host, _, event, key| {
    if let xdg_surface::Event::Configure { serial } = event {
        host.events.push(Event::Configure { key: *key, serial });
    }
});
on!(XdgToplevel, Key, |host, _, event, key| match event {
    xdg_toplevel::Event::Configure {
        width,
        height,
        states,
    } => host.events.push(Event::Size {
        key: *key,
        size: (width, height),
        states: states
            .chunks_exact(4)
            .map(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            .collect(),
    }),
    xdg_toplevel::Event::Close => host.events.push(Event::Close(*key)),
    _ => (),
});
on!(XdgPopup, Key, |host, _, event, key| match event {
    xdg_popup::Event::Configure {
        x,
        y,
        width,
        height,
    } => host.events.push(Event::Place {
        key: *key,
        at: (x, y),
        size: (width, height),
    }),
    xdg_popup::Event::PopupDone => host.events.push(Event::Dismiss(*key)),
    xdg_popup::Event::Repositioned { token } => host.events.push(Event::Moved { key: *key, token }),
    _ => (),
});
on!(WlCallback, Key, |host, _, event, key| {
    if let wl_callback::Event::Done { .. } = event {
        host.events.push(Event::Drawn(*key));
    }
});
on!(WlBuffer, Arc<AtomicBool>, |host, _, event, busy| {
    if let wl_buffer::Event::Release = event {
        busy.store(false, Ordering::Relaxed);
        host.events.push(Event::Freed);
    }
});
on!(WpFractionalScaleV1, Key, |host, _, event, key| {
    if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
        host.events
            .push(Event::Scale(*key, f64::from(scale.max(1)) / 120.0));
    }
});
on!(ZwpLinuxDmabufV1, (), |host, _, event, _| {
    if let zwp_linux_dmabuf_v1::Event::Modifier {
        format,
        modifier_hi,
        modifier_lo,
    } = event
    {
        host.formats.push((
            format,
            u64::from(modifier_hi) << 32 | u64::from(modifier_lo),
        ));
    }
});
on!(
    ZwpLinuxBufferParamsV1,
    (),
    |host, _, event, _| match event {
        zwp_linux_buffer_params_v1::Event::Created { buffer } => {
            buffer.destroy();
            host.tested = Some(true);
        }
        _ => host.tested = Some(false),
    },
    {
        event_created_child!(Host, ZwpLinuxBufferParamsV1, [
            zwp_linux_buffer_params_v1::EVT_CREATED_OPCODE => (WlBuffer, Arc::new(AtomicBool::new(false)))
        ]);
    }
);
on!(ZwpRelativePointerV1, (), |host, _, event, _| {
    if let zwp_relative_pointer_v1::Event::RelativeMotion {
        dx,
        dy,
        dx_unaccel,
        dy_unaccel,
        ..
    } = event
    {
        host.events.push(Event::Nudge {
            delta: (dx, dy),
            raw: (dx_unaccel, dy_unaccel),
        });
    }
});
on!(ZwpLockedPointerV1, (), |host, _, event, _| {
    host.events.push(Event::Locked(matches!(
        event,
        zwp_locked_pointer_v1::Event::Locked
    )));
});
on!(WlPointer, (), |host, _, event, _| match event {
    wl_pointer::Event::Enter {
        serial,
        surface,
        surface_x,
        surface_y,
    } => {
        host.entered = serial;
        host.over = key_of(&surface);
        if let Some(key) = host.over {
            host.events.push(Event::Hover {
                key,
                at: (surface_x, surface_y),
            });
        }
    }
    wl_pointer::Event::Leave { .. } => {
        host.over = None;
        host.events.push(Event::Away);
    }
    wl_pointer::Event::Motion {
        surface_x,
        surface_y,
        ..
    } => {
        if let Some(key) = host.over {
            let at = (surface_x, surface_y);
            // A fast mouse sends many of these before we get to look.
            if let Some(Event::Hover { key: last, at: old }) = host.events.last_mut() {
                if *last == key {
                    *old = at;
                    return;
                }
            }
            host.events.push(Event::Hover { key, at });
        }
    }
    wl_pointer::Event::Button {
        serial,
        button,
        state,
        ..
    } => {
        let down = state == WEnum::Value(wl_pointer::ButtonState::Pressed);
        if down {
            host.press = serial;
        }
        host.events.push(Event::Button { button, down });
    }
    wl_pointer::Event::Axis { axis, value, .. } => {
        host.scrolled = true;
        if axis == WEnum::Value(wl_pointer::Axis::HorizontalScroll) {
            host.wheel.value.0 += value;
        } else {
            host.wheel.value.1 += value;
        }
    }
    wl_pointer::Event::AxisSource { axis_source } => {
        host.wheel.source = Some(match axis_source {
            WEnum::Value(source) => source as u32,
            WEnum::Unknown(n) => n,
        });
    }
    wl_pointer::Event::AxisStop { axis, .. } => {
        host.scrolled = true;
        if axis == WEnum::Value(wl_pointer::Axis::HorizontalScroll) {
            host.wheel.stop.0 = true;
        } else {
            host.wheel.stop.1 = true;
        }
    }
    wl_pointer::Event::AxisValue120 { axis, value120 } => {
        host.scrolled = true;
        if axis == WEnum::Value(wl_pointer::Axis::HorizontalScroll) {
            host.wheel.v120.0 += value120;
        } else {
            host.wheel.v120.1 += value120;
        }
    }
    wl_pointer::Event::AxisDiscrete { axis, discrete } => {
        if axis == WEnum::Value(wl_pointer::Axis::HorizontalScroll) {
            host.wheel.v120.0 += discrete * 120;
        } else {
            host.wheel.v120.1 += discrete * 120;
        }
    }
    wl_pointer::Event::Frame => {
        let wheel = std::mem::take(&mut host.wheel);
        if std::mem::take(&mut host.scrolled) {
            host.events.push(Event::Wheel(wheel));
        }
    }
    _ => (),
});
on!(WlKeyboard, (), |host, _, event, _| match event {
    wl_keyboard::Event::Keymap { fd, size, .. } => {
        if let Some(keymap) = read_keymap(fd, size) {
            host.keys.keymap = keymap;
            host.events.push(Event::Locks);
        }
    }
    wl_keyboard::Event::RepeatInfo { rate, delay } => host.keys.repeat = (rate, delay),
    wl_keyboard::Event::Enter { surface, .. } => {
        if let Some(key) = key_of(&surface) {
            host.events.push(Event::Focus(key));
        }
    }
    wl_keyboard::Event::Leave { surface, .. } => {
        if let Some(key) = key_of(&surface) {
            host.events.push(Event::Blur(key));
        }
    }
    wl_keyboard::Event::Key {
        serial, key, state, ..
    } => {
        let down = state == WEnum::Value(wl_keyboard::KeyState::Pressed);
        if down {
            host.press = serial;
        }
        host.events.push(Event::Key {
            // XKB counts from 8.
            code: key + 8,
            down,
        });
    }
    wl_keyboard::Event::Modifiers {
        mods_locked, group, ..
    } => {
        // Caps Lock and Num Lock sit at these bits in every XKB keymap.
        let (caps, num) = (mods_locked & 2 != 0, mods_locked & 16 != 0);
        if (host.keys.caps, host.keys.num, host.keys.layout) != (caps, num, group) {
            host.keys.caps = caps;
            host.keys.num = num;
            host.keys.layout = group;
            host.events.push(Event::Locks);
        }
    }
    _ => (),
});
on!(
    WlDataDevice,
    (),
    |host, _, event, _| match event {
        wl_data_device::Event::DataOffer { id } => {
            // Offers for a drag end up here too, and nobody takes those.
            for (old, _) in host.incoming.drain(..) {
                old.destroy();
            }
            host.incoming.push((id, vec![]));
        }
        wl_data_device::Event::Selection { id } => {
            if let Some(old) = host.offer.offer.take() {
                old.destroy();
            }
            host.offer.mimes.clear();
            if let Some(id) = id {
                if let Some(i) = host.incoming.iter().position(|(o, _)| *o == id) {
                    host.offer.mimes = host.incoming.remove(i).1;
                }
                host.offer.offer = Some(id);
            }
            host.events.push(Event::Clipboard);
        }
        _ => (),
    },
    {
        event_created_child!(Host, WlDataDevice, [
            wl_data_device::EVT_DATA_OFFER_OPCODE => (WlDataOffer, ())
        ]);
    }
);
on!(WlDataOffer, (), |host, offer, event, _| {
    if let wl_data_offer::Event::Offer { mime_type } = event {
        if let Some((_, mimes)) = host.incoming.iter_mut().find(|(o, _)| o == offer) {
            if mimes.len() < 64 && mime_type.len() <= 255 {
                mimes.push(mime_type);
            }
        }
    }
});
on!(WlDataSource, (), |host, source, event, _| match event {
    wl_data_source::Event::Send { mime_type, fd } => host.events.push(Event::Wanted {
        source: source.clone(),
        mime: mime_type,
        fd,
    }),
    wl_data_source::Event::Cancelled => {
        source.destroy();
        host.events.push(Event::Lost);
    }
    _ => (),
});

fn read_keymap(fd: OwnedFd, size: u32) -> Option<String> {
    use std::os::unix::fs::FileExt;
    let mut bytes = vec![0; usize::try_from(size).ok().filter(|n| *n < 1 << 20)?];
    File::from(fd).read_exact_at(&mut bytes, 0).ok()?;
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    String::from_utf8(bytes).ok()
}
