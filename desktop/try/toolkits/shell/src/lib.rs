//! Throwaway: a bar (and a dock) as layer surfaces, one popup with a grab, and a loop that draws
//! a surface only when it has changed, at most once per frame callback.

pub mod ime;
pub mod scale;
pub mod spec;

pub use resvg::tiny_skia;
pub use smithay_client_toolkit as sctk;
pub use wayland_client;

use sctk::compositor::{CompositorHandler, CompositorState, Surface};
use sctk::output::{OutputHandler, OutputState};
use sctk::reexports::calloop::EventLoop;
use sctk::reexports::calloop::channel::Event;
use sctk::reexports::calloop::timer::{TimeoutAction, Timer};
use sctk::reexports::calloop_wayland_source::WaylandSource;
use sctk::registry::{ProvidesRegistryState, RegistryState};
use sctk::seat::keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers};
use sctk::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use sctk::seat::{Capability, SeatHandler, SeatState};
use sctk::shell::WaylandSurface;
use sctk::shell::wlr_layer::*;
use sctk::shell::xdg::popup::{Popup, PopupConfigure, PopupHandler};
use sctk::shell::xdg::window::{Window, WindowConfigure, WindowHandler};
use sctk::shell::xdg::{XdgPositioner, XdgShell};
use sctk::shm::{Shm, ShmHandler};
use spec::{BAR_H, POPUP};
use std::time::{Duration, Instant};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_surface};
use wayland_client::{Connection, Proxy, QueueHandle};
use wayland_protocols::xdg::shell::client::xdg_positioner::{Anchor as PAnchor, Gravity};
use sctk::reexports::protocols as wayland_protocols;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Surf {
    Bar,
    Dock,
    Popup,
}

pub enum Ev {
    Motion(f32, f32),
    Leave,
    Press(f32, f32),
    Release(f32, f32),
    /// Downwards, in pixels.
    Scroll(f32),
    Escape,
    Backspace,
    Text(String),
    Ime(ime::Step),
}

pub enum Ask {
    Nothing,
    Redraw,
    OpenPopup(i32),
    ClosePopup,
}

/// Lets another thread wake the loop with a message for one surface.
pub type Wake<M> = sctk::reexports::calloop::channel::Sender<(Surf, M)>;

pub trait App: 'static {
    /// What other threads send to the loop.
    type Msg: Send + 'static;

    fn message(&mut self, _: Surf, _: Self::Msg) -> Ask {
        Ask::Nothing
    }
    /// The surface got or lost the keyboard.
    fn focus(&mut self, _: Surf, _: bool) {}
    /// The text field of the surface, asked after each frame.
    fn field(&mut self, _: Surf) -> Option<ime::Field> {
        None
    }
    /// Something that came up while drawing, such as a click by a screen reader.
    fn take_ask(&mut self) -> Option<Ask> {
        None
    }
    fn event(&mut self, s: Surf, ev: Ev) -> Ask;
    /// Draw and commit a buffer for the logical `size` at `scale`. Returns true while something
    /// moves.
    fn draw(&mut self, s: Surf, wl: &wl_surface::WlSurface, size: (u32, u32), scale: f32) -> bool;
    /// Called before the surface goes away.
    fn closed(&mut self, s: Surf);
}

#[derive(Default)]
pub(crate) struct Slot {
    size: Option<(u32, u32)>,
    dirty: bool,
    waiting: bool,
}

pub struct State<A> {
    scaling: scale::Scaling,
    ime: ime::Ime,
    /// Where the popup is, from the corner of the bar.
    popup_at: (i32, i32),
    app: A,
    registry: RegistryState,
    outputs: OutputState,
    seats: SeatState,
    shm: Shm,
    compositor: CompositorState,
    xdg: XdgShell,
    bar: LayerSurface,
    dock: Option<LayerSurface>,
    popup: Option<Popup>,
    slots: [Slot; 3],
    seat: Option<wl_seat::WlSeat>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    focus: Surf,
    clicked: Option<Instant>,
    first: bool,
    /// The popup was opened without an input event, so it has no grab and no keyboard of its own.
    /// The bar takes the keyboard for it.
    borrowed_keyboard: bool,
    /// Where on the bar the popup is anchored.
    popup_x: i32,
}

pub fn run<A: App>(make: impl FnOnce(&Connection, &Shm, Wake<A::Msg>) -> A) {
    let conn = Connection::connect_to_env().expect("no Wayland display");
    let (globals, queue) = registry_queue_init::<State<A>>(&conn).unwrap();
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).unwrap();
    let layers = LayerShell::bind(&globals, &qh).expect("no layer-shell");
    let shm = Shm::bind(&globals, &qh).unwrap();
    let layer = |anchor| {
        let surface = compositor.create_surface(&qh);
        let layer = layers.create_layer_surface(&qh, surface, Layer::Top, Some("try"), None);
        layer.set_anchor(anchor | Anchor::LEFT | Anchor::RIGHT);
        layer.set_size(0, BAR_H);
        layer.set_exclusive_zone(BAR_H as i32);
        layer.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
        layer.commit();
        layer
    };
    let bar = layer(Anchor::TOP);
    let dock = std::env::var_os("DOCK").map(|_| layer(Anchor::BOTTOM));
    let (wake, woken) = sctk::reexports::calloop::channel::channel();
    let app = make(&conn, &shm, wake);
    let mut scaling = scale::Scaling::bind(&globals, &qh);
    scaling.attach(Surf::Bar, bar.wl_surface(), &qh);
    if let Some(dock) = &dock {
        scaling.attach(Surf::Dock, dock.wl_surface(), &qh);
    }
    let mut state = State {
        ime: ime::Ime::bind(&globals, &qh),
        popup_at: (0, 0),
        scaling,
        app,
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        seats: SeatState::new(&globals, &qh),
        shm,
        xdg: XdgShell::bind(&globals, &qh).unwrap(),
        compositor,
        bar,
        dock,
        popup: None,
        slots: Default::default(),
        seat: None,
        keyboard: None,
        pointer: None,
        focus: Surf::Bar,
        clicked: None,
        first: true,
        borrowed_keyboard: false,
        popup_x: 0,
    };
    eprintln!("pid={}", std::process::id());
    let mut events = EventLoop::<State<A>>::try_new().unwrap();
    WaylandSource::new(conn.clone(), queue).insert(events.handle()).unwrap();
    // The clock: one wake-up at each full minute.
    let to_minute = || {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap();
        Duration::from_secs(60) - Duration::from_nanos((now.as_nanos() % 60_000_000_000) as u64)
    };
    events
        .handle()
        .insert_source(Timer::from_duration(to_minute()), move |_, _, state| {
            state.slots[Surf::Bar as usize].dirty = true;
            TimeoutAction::ToDuration(to_minute())
        })
        .unwrap();
    let from_thread = qh.clone();
    events
        .handle()
        .insert_source(woken, move |event, _, state| {
            if let Event::Msg((s, msg)) = event {
                let ask = state.app.message(s, msg);
                state.answer(&from_thread, s, ask, None);
            }
        })
        .unwrap();
    loop {
        events.dispatch(None, &mut state).unwrap();
        state.pump(&qh);
    }
}

impl<A: App> State<A> {
    fn wl(&self, s: Surf) -> Option<wl_surface::WlSurface> {
        match s {
            Surf::Bar => Some(self.bar.wl_surface().clone()),
            Surf::Dock => self.dock.as_ref().map(|d| d.wl_surface().clone()),
            Surf::Popup => self.popup.as_ref().map(|p| p.wl_surface().clone()),
        }
    }

    fn which(&self, wl: &wl_surface::WlSurface) -> Option<Surf> {
        [Surf::Bar, Surf::Dock, Surf::Popup].into_iter().find(|&s| self.wl(s).as_ref() == Some(wl))
    }

    fn pump(&mut self, qh: &QueueHandle<Self>) {
        for s in [Surf::Bar, Surf::Dock, Surf::Popup] {
            let Some(wl) = self.wl(s) else { continue };
            let slot = &mut self.slots[s as usize];
            let Some(size) = slot.size else { continue };
            if !slot.dirty || slot.waiting {
                continue;
            }
            (slot.dirty, slot.waiting) = (false, true);
            wl.frame(qh, wl.clone());
            let start = Instant::now();
            let scale = self.scaling.apply(s, size);
            if self.app.draw(s, &wl, size, scale) {
                self.slots[s as usize].dirty = true;
            }
            spec::log_frame(start);
            if self.ime_target() == Some(s) {
                self.send_field(s);
            }
            if let Some(ask) = self.app.take_ask() {
                self.answer(qh, s, ask, None);
            }
            if s == Surf::Bar && std::mem::take(&mut self.first) {
                spec::log_start();
            }
            if s == Surf::Popup
                && let Some(clicked) = self.clicked.take()
            {
                eprintln!("popup_ms={:.1}", clicked.elapsed().as_secs_f64() * 1000.0);
            }
        }
    }

    /// Tell the input method about the text field of a surface.
    fn send_field(&mut self, s: Surf) {
        let mut field = self.app.field(s);
        // The keyboard is on the bar, so the compositor counts from its corner.
        if let (true, Some(field)) = (self.borrowed_keyboard, &mut field) {
            field.cursor_rect[0] += self.popup_at.0;
            field.cursor_rect[1] += self.popup_at.1;
        }
        self.ime.update(field);
    }

    /// The surface that an input method writes to.
    fn ime_target(&self) -> Option<Surf> {
        match self.ime.focus {
            Some(_) if self.borrowed_keyboard && self.popup.is_some() => Some(Surf::Popup),
            focus => focus,
        }
    }

    fn close_popup(&mut self) {
        if std::mem::take(&mut self.borrowed_keyboard) {
            self.bar.set_keyboard_interactivity(KeyboardInteractivity::OnDemand);
            self.bar.commit();
        }
        if self.popup.is_some() {
            self.app.closed(Surf::Popup);
            self.scaling.detach(Surf::Popup);
            self.popup = None;
            self.slots[Surf::Popup as usize] = Slot::default();
            if std::mem::replace(&mut self.focus, Surf::Bar) == Surf::Popup {
                self.app.focus(Surf::Bar, true);
            }
        }
    }

    fn handle(&mut self, qh: &QueueHandle<Self>, s: Surf, ev: Ev, serial: u32) {
        let ask = self.app.event(s, ev);
        self.answer(qh, s, ask, Some(serial));
    }

    fn positioner(&self, x: i32) -> XdgPositioner {
        let positioner = XdgPositioner::new(&self.xdg).unwrap();
        positioner.set_size(POPUP.0 as i32, POPUP.1 as i32);
        positioner.set_anchor_rect(x, 0, 1, BAR_H as i32);
        positioner.set_anchor(PAnchor::Bottom);
        positioner.set_gravity(Gravity::BottomLeft);
        positioner
    }

    fn move_popup(&mut self, by: i32) {
        let Some(popup) = self.popup.as_ref().map(|p| p.xdg_popup().clone()) else { return };
        // Only xdg_popup 3 and later can move. Without it the popup has to close.
        if popup.version() < 3 {
            return self.close_popup();
        }
        self.popup_x += by;
        popup.reposition(&self.positioner(self.popup_x), 0);
    }

    /// `serial` is that of the input event, and None if there was none.
    fn answer(&mut self, qh: &QueueHandle<Self>, s: Surf, ask: Ask, serial: Option<u32>) {
        match ask {
            Ask::Nothing => {}
            Ask::Redraw => self.slots[s as usize].dirty = true,
            Ask::ClosePopup => self.close_popup(),
            Ask::OpenPopup(x) => {
                if self.popup.is_some() {
                    return self.close_popup();
                }
                self.clicked = Some(Instant::now());
                self.popup_x = x;
                let positioner = self.positioner(x);
                let surface = Surface::new(&self.compositor, qh).unwrap();
                let popup =
                    Popup::from_surface(None, &positioner, qh, surface, &self.xdg).unwrap();
                self.scaling.attach(Surf::Popup, popup.wl_surface(), qh);
                self.bar.get_popup(popup.xdg_popup());
                match (&self.seat, serial) {
                    (Some(seat), Some(serial)) => popup.xdg_popup().grab(seat, serial),
                    // A grab needs an input event. Without one the compositor would dismiss the
                    // popup, so the bar takes the keyboard while it is open.
                    _ => {
                        self.borrowed_keyboard = true;
                        self.bar.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
                        self.bar.commit();
                        // The bar may have the keyboard already, and then there is no new enter.
                        self.app.focus(self.focus, false);
                        self.focus = Surf::Popup;
                        self.app.focus(Surf::Popup, true);
                    }
                }
                popup.wl_surface().commit();
                self.popup = Some(popup);
            }
        }
    }
}

impl<A: App> CompositorHandler for State<A> {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, wl: &wl_surface::WlSurface, _: u32) {
        if let Some(s) = self.which(wl) {
            self.slots[s as usize].waiting = false;
        }
    }
}

impl<A: App> LayerShellHandler for State<A> {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &LayerSurface) {
        std::process::exit(0);
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, layer: &LayerSurface, c: LayerSurfaceConfigure, _: u32) {
        let s = if layer.wl_surface() == self.bar.wl_surface() { Surf::Bar } else { Surf::Dock };
        // The popup hangs below the right end of the bar, which moves when the width changes.
        if s == Surf::Bar
            && let Some((old, _)) = self.slots[s as usize].size
            && old != c.new_size.0
        {
            self.move_popup(c.new_size.0 as i32 - old as i32);
        }
        let slot = &mut self.slots[s as usize];
        (slot.size, slot.dirty) = (Some(c.new_size), true);
    }
}

impl<A: App> WindowHandler for State<A> {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {}
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window, _: WindowConfigure, _: u32) {}
}

impl<A: App> PopupHandler for State<A> {
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Popup, c: PopupConfigure) {
        self.popup_at = c.position;
        let slot = &mut self.slots[Surf::Popup as usize];
        (slot.size, slot.dirty) = (Some((c.width as u32, c.height as u32)), true);
    }
    fn done(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Popup) {
        self.close_popup();
    }
}

impl<A: App> SeatHandler for State<A> {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seats.get_keyboard(qh, &seat, None).ok();
        }
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
        }
        self.ime.seat(&seat, qh);
        self.seat = Some(seat);
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, _: Capability) {}
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl<A: App> KeyboardHandler for State<A> {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, wl: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {
        self.focus = self.which(wl).unwrap_or(Surf::Bar);
        if self.borrowed_keyboard && self.popup.is_some() {
            self.focus = Surf::Popup;
        }
        eprintln!("keyboard_enter surf={}", self.focus as usize);
        self.app.focus(self.focus, true);
    }
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {
        eprintln!("keyboard_leave surf={}", self.focus as usize);
        self.app.focus(self.focus, false);
    }
    fn press_key(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, serial: u32, key: KeyEvent) {
        let ev = match key.keysym {
            Keysym::Escape => Ev::Escape,
            Keysym::BackSpace => Ev::Backspace,
            _ => match key.utf8 {
                Some(t) if !t.chars().any(char::is_control) => Ev::Text(t),
                _ => return,
            },
        };
        if self.borrowed_keyboard && self.popup.is_some() {
            self.focus = Surf::Popup;
        }
        self.handle(qh, self.focus, ev, serial);
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: Modifiers, _: RawModifiers, _: u32) {}
}

impl<A: App> PointerHandler for State<A> {
    fn pointer_frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events {
            let Some(s) = self.which(&e.surface) else { continue };
            let (x, y) = (e.position.0 as f32, e.position.1 as f32);
            let (ev, serial) = match e.kind {
                PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                    (Ev::Motion(x, y), 0)
                }
                PointerEventKind::Leave { .. } => (Ev::Leave, 0),
                _ if matches!(e.kind, PointerEventKind::Enter { .. } | PointerEventKind::Leave { .. }) && {
                    eprintln!("pointer surf={} enter={}", s as usize, matches!(e.kind, PointerEventKind::Enter { .. }));
                    false
                } => continue,
                PointerEventKind::Press { serial, .. } => {
                    eprintln!("press surf={} x={x} y={y}", s as usize);
                    (Ev::Press(x, y), serial)
                }
                PointerEventKind::Release { serial, .. } => (Ev::Release(x, y), serial),
                PointerEventKind::Axis { vertical, .. } => (Ev::Scroll(vertical.absolute as f32), 0),
            };
            self.handle(qh, s, ev, serial);
        }
    }
}

impl<A: App> OutputHandler for State<A> {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl<A: App> ShmHandler for State<A> {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl<A: App> ProvidesRegistryState for State<A> {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    sctk::registry_handlers![OutputState, SeatState];
}

sctk::delegate_compositor!(@<A: App> State<A>);
sctk::delegate_output!(@<A: App> State<A>);
sctk::delegate_shm!(@<A: App> State<A>);
sctk::delegate_seat!(@<A: App> State<A>);
sctk::delegate_keyboard!(@<A: App> State<A>);
sctk::delegate_pointer!(@<A: App> State<A>);
sctk::delegate_layer!(@<A: App> State<A>);
sctk::delegate_xdg_shell!(@<A: App> State<A>);
sctk::delegate_xdg_popup!(@<A: App> State<A>);
sctk::delegate_registry!(@<A: App> State<A>);

pub fn resvg_tree(data: &[u8]) -> resvg::usvg::Tree {
    resvg::usvg::Tree::from_data(data, &Default::default()).unwrap()
}

/// The icon as a square of `side` pixels.
pub fn render_icon(tree: &resvg::usvg::Tree, side: u32) -> tiny_skia::Pixmap {
    let mut pixmap = tiny_skia::Pixmap::new(side, side).unwrap();
    let scale = side as f32 / tree.size().width().max(tree.size().height());
    let at = tiny_skia::Transform::from_scale(scale, scale);
    resvg::render(tree, at, &mut pixmap.as_mut());
    pixmap
}
