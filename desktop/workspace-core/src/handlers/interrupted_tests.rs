//! Drags, resizes and workspace changes that something cuts short: a password prompt,
//! the lock screen, a screen that is unplugged, an app that closes out of order.
use smithay::backend::input::ButtonState;
use smithay::input::pointer::{ButtonEvent, GrabStartData, MotionEvent};
use smithay::output::{Output, Scale};
use smithay::reexports::rustix::fs::{memfd_create, MemfdFlags};
use smithay::reexports::wayland_protocols::xdg::shell::client::{
    xdg_popup::{self, XdgPopup},
    xdg_positioner::{self, XdgPositioner},
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::XdgWmBase,
};
use smithay::reexports::wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1},
    zwlr_layer_surface_v1::{self, KeyboardInteractivity, ZwlrLayerSurfaceV1},
};
use smithay::reexports::wayland_server::{Display, Resource};
use smithay::utils::{IsAlive, Logical, Point, Rectangle, Transform, SERIAL_COUNTER};
use smithay::wayland::compositor::{
    add_blocker, add_pre_commit_hook, remove_pre_commit_hook, Barrier, CompositorHandler,
};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_callback::{self, WlCallback},
    wl_compositor::WlCompositor,
    wl_region::WlRegion,
    wl_registry, wl_shm,
    wl_shm_pool::WlShmPool,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

use crate::layout::{window_state, LayoutArea, LayoutKind, PointerAction};
use crate::rio::{RioAction, RioPhase, SweepPurpose};
use crate::screenfit::desk::{plug, DP1_ID, DP2_ID};
use crate::snap::SnapZone;
use crate::state::{ClientState, WorkspaceCore};
use crate::workspace::WorkspacePolicy;

mod active;
mod bars;
mod belongs;
mod dialogs;
mod group;
mod keyboard;
mod pictures;
mod places;
mod restore;
mod screens;
mod stories;
mod strip;

const LEFT: u32 = 0x110;

#[derive(Default)]
struct App {
    compositor: Option<WlCompositor>,
    parts: Option<WlSubcompositor>,
    shell: Option<XdgWmBase>,
    layers: Option<ZwlrLayerShellV1>,
    shm: Option<wl_shm::WlShm>,
    /// The last size each window was asked for.
    sizes: std::collections::HashMap<usize, (i32, i32)>,
    /// What the test answers itself. None: the app takes note of everything at once.
    late: Option<Vec<u32>>,
    /// Where in its window the last menu was put.
    menu: Option<Rectangle<i32, Logical>>,
    /// How many frame callbacks came back.
    frames: usize,
    /// How many times a buffer came back.
    buffers: usize,
}

impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(
        app: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => app.compositor = Some(reg.bind(name, 4, q, ())),
                "wl_subcompositor" => app.parts = Some(reg.bind(name, 1, q, ())),
                "xdg_wm_base" => app.shell = Some(reg.bind(name, 2, q, ())),
                "zwlr_layer_shell_v1" => app.layers = Some(reg.bind(name, 4, q, ())),
                "wl_shm" => app.shm = Some(reg.bind(name, 1, q, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<XdgSurface, ()> for App {
    fn event(
        app: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            match &mut app.late {
                Some(late) => late.push(serial),
                None => surface.ack_configure(serial),
            }
        }
    }
}

impl Dispatch<XdgToplevel, usize> for App {
    fn event(
        app: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        slot: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            app.sizes.insert(*slot, (width, height));
        }
    }
}

impl Dispatch<XdgPopup, ()> for App {
    fn event(
        app: &mut Self,
        _: &XdgPopup,
        event: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_popup::Event::Configure {
            x,
            y,
            width,
            height,
        } = event
        {
            app.menu = Some(Rectangle::new((x, y).into(), (width, height).into()));
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for App {
    fn event(
        _: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = event {
            layer.ack_configure(serial);
        }
    }
}

impl Dispatch<WlCallback, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event {
            app.frames += 1;
        }
    }
}

impl Dispatch<WlBuffer, ()> for App {
    fn event(
        app: &mut Self,
        _: &WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            app.buffers += 1;
        }
    }
}

wayland_client::delegate_noop!(App: ignore ZwlrLayerShellV1);
wayland_client::delegate_noop!(App: ignore XdgPositioner);
wayland_client::delegate_noop!(App: ignore WlCompositor);
wayland_client::delegate_noop!(App: ignore WlSubcompositor);
wayland_client::delegate_noop!(App: ignore WlSubsurface);
wayland_client::delegate_noop!(App: ignore WlSurface);
wayland_client::delegate_noop!(App: ignore WlRegion);
wayland_client::delegate_noop!(App: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(App: ignore WlShmPool);
wayland_client::delegate_noop!(App: ignore XdgWmBase);

type Window = smithay::desktop::Window;

/// Two screens of 1280 by 800 next to each other, and one app.
struct Desk {
    events: calloop::EventLoop<'static, crate::CalloopData>,
    data: crate::CalloopData,
    conn: Connection,
    queue: EventQueue<App>,
    app: App,
    pool: WlShmPool,
    side: Output,
    windows: Vec<(WlSurface, XdgSurface, XdgToplevel)>,
}

impl Desk {
    fn new(mode: &str) -> Self {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = Display::new().unwrap();
        let mut display_handle = display.handle();
        let mut state = WorkspaceCore::new(&mut events, display);
        // Off by itself on a computer with a virtual graphics card, as GitHub's machines are.
        state.reduced_animations = false;
        state.shared.set_reduced_animations(false);
        let mut screen = |name, id, x| {
            plug(
                &mut state,
                name,
                id,
                (1280, 800),
                Transform::Normal,
                Scale::Integer(1),
                (x, 0),
            )
        };
        screen("DP-1", DP1_ID, 0);
        let side = screen("DP-2", DP2_ID, 1280);
        state.displays.primary = Some("DP-1".into());
        state.set_workspace_layout(0, LayoutKind::from_mode(mode).unwrap());
        let (server, client) = UnixStream::pair().unwrap();
        // It plays the launcher too.
        let client_state = ClientState {
            layer_shell_allowed: true,
            ..Default::default()
        };
        display_handle
            .insert_client(server, Arc::new(client_state))
            .unwrap();
        let mut data = crate::CalloopData {
            state,
            display_handle,
        };
        let conn = Connection::from_socket(client).unwrap();
        let mut queue = conn.new_event_queue();
        let _registry = conn.display().get_registry(&queue.handle(), ());
        let mut app = App::default();
        for _ in 0..3 {
            pump(&mut events, &mut data, &conn, &mut queue, &mut app);
        }
        let pixels = std::fs::File::from(memfd_create(c"pixels", MemfdFlags::CLOEXEC).unwrap());
        let len = 4000 * 800 * 4;
        pixels.set_len(len as u64).unwrap();
        let shm = app.shm.as_ref().unwrap();
        let pool = shm.create_pool(pixels.as_fd(), len, &queue.handle(), ());
        Self {
            events,
            data,
            conn,
            queue,
            app,
            pool,
            side,
            windows: Vec::new(),
        }
    }

    fn state(&mut self) -> &mut WorkspaceCore {
        &mut self.data.state
    }

    fn pump(&mut self) {
        for _ in 0..3 {
            pump(
                &mut self.events,
                &mut self.data,
                &self.conn,
                &mut self.queue,
                &mut self.app,
            );
        }
    }

    /// Open a window. It takes the size it is asked for, else 300 by 200.
    fn open(&mut self) -> (usize, Window) {
        let (slot, window) = self.create();
        self.draw(slot);
        (slot, window)
    }

    /// A window that has not drawn anything yet.
    fn create(&mut self) -> (usize, Window) {
        self.create_over(None)
    }

    /// The same, as a dialog of the window in slot `parent`.
    fn create_over(&mut self, parent: Option<usize>) -> (usize, Window) {
        let slot = self.windows.len();
        let q = self.queue.handle();
        let surface = self.app.compositor.as_ref().unwrap().create_surface(&q, ());
        let shell = self.app.shell.as_ref().unwrap();
        let xdg = shell.get_xdg_surface(&surface, &q, ());
        let top = xdg.get_toplevel(&q, slot);
        top.set_parent(parent.map(|slot| &self.windows[slot].2));
        surface.commit();
        self.windows.push((surface, xdg, top));
        let known: Vec<_> = self.data.state.space.elements().cloned().collect();
        self.pump();
        let window = self
            .data
            .state
            .space
            .elements()
            .find(|w| !known.contains(w))
            .unwrap()
            .clone();
        (slot, window)
    }

    /// The app draws `slot` at the size it was last asked for.
    fn draw(&mut self, slot: usize) {
        let size = self.app.sizes.get(&slot).copied();
        let size = size.filter(|s| s.0 > 0 && s.1 > 0);
        self.draw_as(slot, size.unwrap_or((300, 200)));
    }

    /// The app draws `slot` at a size of its own.
    fn draw_as(&mut self, slot: usize, size: (i32, i32)) {
        self.draw_saying(slot, size, true);
    }

    /// [`Self::draw_as`]. The app can leave out what is new in its picture.
    fn draw_saying(&mut self, slot: usize, (w, h): (i32, i32), damage: bool) {
        let q = self.queue.handle();
        let format = wl_shm::Format::Xrgb8888;
        let buffer = self.pool.create_buffer(0, w, h, 4 * w, format, &q, ());
        let surface = &self.windows[slot].0;
        surface.attach(Some(&buffer), 0, 0);
        if damage {
            surface.damage_buffer(0, 0, w, h);
        }
        surface.commit();
        self.pump();
    }

    /// Opens the launcher, which has the keyboard as long as it is there.
    fn launcher(&mut self) -> (WlSurface, ZwlrLayerSurfaceV1) {
        let q = self.queue.handle();
        let surface = self.app.compositor.as_ref().unwrap().create_surface(&q, ());
        let shell = self.app.layers.as_ref().unwrap();
        let name = "workspace-launcher".into();
        let layer = shell.get_layer_surface(&surface, None, Layer::Overlay, name, &q, ());
        layer.set_size(400, 300);
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        surface.commit();
        self.pump();
        let format = wl_shm::Format::Xrgb8888;
        let buffer = self.pool.create_buffer(0, 400, 300, 1600, format, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        self.pump();
        assert!(self.data.state.focused_layer.is_some());
        (surface, layer)
    }

    /// A bar at the top of the main screen, which no window goes under.
    fn bar(&mut self, height: u32) -> (WlSurface, ZwlrLayerSurfaceV1) {
        use zwlr_layer_surface_v1::Anchor;
        let q = self.queue.handle();
        let surface = self.app.compositor.as_ref().unwrap().create_surface(&q, ());
        let shell = self.app.layers.as_ref().unwrap();
        let name = "workspace-bar:top".into();
        let bar = shell.get_layer_surface(&surface, None, Layer::Top, name, &q, ());
        bar.set_anchor(Anchor::Top | Anchor::Left | Anchor::Right);
        bar.set_size(0, height);
        bar.set_exclusive_zone(height as i32);
        surface.commit();
        self.pump();
        let format = wl_shm::Format::Xrgb8888;
        let buffer = self
            .pool
            .create_buffer(0, 1280, height as i32, 5120, format, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        self.pump();
        self.state().arrange_all();
        (surface, bar)
    }

    /// Opens a menu of 200 by 100 at `at` in the window of `slot`. Returns where it was put.
    fn menu(&mut self, slot: usize, at: Point<i32, Logical>) -> Rectangle<i32, Logical> {
        self.new_menu(slot, at).commit();
        self.pump();
        self.app.menu.take().unwrap()
    }

    /// The surface of a menu, before its first commit. An app can only grab the pointer for it
    /// until then.
    fn new_menu(&mut self, slot: usize, at: Point<i32, Logical>) -> WlSurface {
        let q = self.queue.handle();
        let shell = self.app.shell.as_ref().unwrap();
        let place = shell.create_positioner(&q, ());
        place.set_size(200, 100);
        place.set_anchor_rect(at.x, at.y, 1, 1);
        place.set_gravity(xdg_positioner::Gravity::BottomRight);
        use xdg_positioner::ConstraintAdjustment as Adjust;
        place.set_constraint_adjustment(Adjust::SlideX | Adjust::SlideY);
        let surface = self.app.compositor.as_ref().unwrap().create_surface(&q, ());
        let xdg = shell.get_xdg_surface(&surface, &q, ());
        xdg.get_popup(Some(&self.windows[slot].1), &place, &q, ());
        self.pump();
        surface
    }

    /// Asks the app for a size. It has that after the next [`Self::draw`].
    fn ask(&mut self, window: &Window, size: (i32, i32)) {
        let top = window.toplevel().unwrap();
        top.with_pending_state(|state| state.size = Some(size.into()));
        top.send_pending_configure();
        self.pump();
    }

    /// Waits until a strip has stopped.
    fn glide(&mut self) {
        while self.state().layout_anim_active() {
            self.state().arrange_all();
            std::thread::sleep(Duration::from_millis(10));
        }
        self.state().arrange_all();
    }

    fn at(&self, window: &Window) -> Option<Point<i32, Logical>> {
        self.data.state.space.element_location(window)
    }

    /// Where the drop of `window` would put it, by the screen under its middle.
    fn screen(&self, window: &Window) -> Option<String> {
        self.data.state.output_under_window(window)
    }

    fn focused(&self) -> Option<crate::layout::WinId> {
        self.data.state.focused_window_id()
    }

    fn focus(&mut self, window: &Window) {
        let surface = window.toplevel().unwrap().wl_surface().clone();
        let keyboard = self.data.state.seat.get_keyboard().unwrap();
        let serial = SERIAL_COUNTER.next_serial();
        keyboard.set_focus(&mut self.data.state, Some(surface), serial);
    }

    fn point(&mut self, to: (f64, f64)) {
        let pointer = self.data.state.seat.get_pointer().unwrap();
        let event = MotionEvent {
            location: to.into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: 0,
        };
        pointer.motion(&mut self.data.state, None, &event);
    }

    fn button(&mut self, state: ButtonState) {
        let pointer = self.data.state.seat.get_pointer().unwrap();
        let event = ButtonEvent {
            serial: SERIAL_COUNTER.next_serial(),
            time: 0,
            button: LEFT,
            state,
        };
        pointer.button(&mut self.data.state, &event);
    }

    fn press(&mut self, at: (f64, f64)) -> GrabStartData<WorkspaceCore> {
        self.point(at);
        self.button(ButtonState::Pressed);
        GrabStartData {
            focus: None,
            button: LEFT,
            location: at.into(),
        }
    }

    /// Pick up `window` where the pointer is and carry it to `to`.
    fn drag(&mut self, window: &Window, to: (f64, f64)) {
        let from = self.at(window).unwrap() + Point::from((40, 40));
        let start = self.press((from.x.into(), from.y.into()));
        let serial = SERIAL_COUNTER.next_serial();
        let state = self.state();
        assert!(state.start_window_move(window.clone(), start, serial));
        self.point(to);
    }

    /// What the hotplug code does when the side screen goes.
    fn unplug(&mut self) {
        let side = self.side.clone();
        let state = self.state();
        let gone = state.space.output_geometry(&side).unwrap();
        let left = Rectangle::new((0, 0).into(), gone.size);
        crate::udev::rehome_stranded(&mut state.space, &state.reconcile_exempt, gone, left);
        state.space.unmap_output(&side);
        crate::udev::end_grabs_of_lost_screen(state);
        state.arrange_all();
        crate::udev::keep_pointer_on_a_screen(state);
        self.pump();
    }

    /// What the hotplug code does with the windows of a screen that goes. `next`: the
    /// main screen in the arrangement the user saved for the monitors left.
    fn screen_goes(&mut self, name: &str, next: Option<&str>) -> Output {
        let gone = unplug(self.state(), name, next);
        self.state().arrange_all();
        self.pump();
        gone
    }

    fn screen_returns(&mut self, output: &Output) {
        let state = self.state();
        state.displays.primary = Some(output.name());
        state.space.map_output(output, output.current_location());
        state.return_away();
        state.arrange_all();
        self.pump();
    }
}

fn unplug(state: &mut WorkspaceCore, name: &str, next: Option<&str>) -> Output {
    let all = crate::udev::screens(&state.space);
    let gone = state.space.outputs().find(|o| o.name() == name).cloned();
    let gone = gone.unwrap();
    let dead = state.space.output_geometry(&gone).unwrap();
    state.displays.primary = next.map(str::to_string);
    let dying = std::collections::HashSet::from([name.to_string()]);
    let was_main = name == state.main_screen;
    let left = crate::udev::rehome_target(&state.space, &state.displays, &dying, was_main);
    let left = left.unwrap();
    let (all_ws, open) = (&mut state.workspaces, state.active_workspace);
    crate::layout::unscroll_from(all_ws, &mut state.space, open, name, dead);
    crate::screenreturn::remember_away(
        &mut state.away,
        &state.reconcile_exempt,
        &state.space,
        &state.workspaces,
        state.active_workspace,
        &crate::screenreturn::output_identity(&gone, &state.displays),
        &gone,
    );
    crate::udev::rehome_stranded(&mut state.space, &state.reconcile_exempt, dead, left);
    let held = &mut state.reconcile_exempt;
    crate::udev::rehome_stashed(&mut state.workspaces, held, &all, dead, left);
    state.space.unmap_output(&gone);
    gone
}

fn pump(
    events: &mut calloop::EventLoop<'static, crate::CalloopData>,
    data: &mut crate::CalloopData,
    conn: &Connection,
    queue: &mut EventQueue<App>,
    app: &mut App,
) {
    conn.flush().unwrap();
    events.dispatch(Duration::ZERO, data).unwrap();
    data.display_handle.flush_clients().unwrap();
    if let Some(read) = conn.prepare_read() {
        let _ = read.read();
    }
    queue.dispatch_pending(app).unwrap();
}

/// A window in fullscreen has a workspace of its own. The one it came from is not
/// left empty in the middle of the row, and is back at its place after that.
#[test]
fn an_emptied_workspace_waits_outside_the_row() {
    let mut desk = Desk::new("chill");
    let mut slots = Vec::new();
    for i in 0..3 {
        desk.state().activate_workspace(i);
        slots.push(desk.open().0);
    }
    let row = |desk: &Desk| -> Vec<u64> {
        let all = desk.data.state.workspaces.iter();
        all.map(|w| w.stable_id).collect()
    };
    let before = row(&desk);
    assert_eq!(before.len(), 4, "three with windows and the spare one");
    let top = |desk: &Desk, slot: usize| desk.windows[slot].2.clone();
    desk.state().activate_workspace(1);
    desk.state().set_workspace_layout(1, LayoutKind::Floating);
    for closes in [false, true] {
        top(&desk, slots[1]).set_fullscreen(None);
        desk.pump();
        desk.draw(slots[1]);
        let now = row(&desk);
        assert_eq!(now.len(), 4, "no empty one between the others");
        assert_eq!((now[0], &now[2..]), (before[0], &before[2..]));
        assert_eq!(desk.state().active_workspace, 1);
        // It stays away while others show, and with one more change of the row.
        desk.state().activate_workspace(0);
        desk.state().activate_workspace(2);
        assert_eq!(row(&desk), now);
        desk.state().activate_workspace(1);
        if closes {
            let (surface, xdg, top) = desk.windows[slots[1]].clone();
            top.destroy();
            xdg.destroy();
            surface.destroy();
            desk.pump();
        } else {
            top(&desk, slots[1]).unset_fullscreen();
            desk.pump();
            desk.draw(slots[1]);
        }
        // Empty and shown, it is the spare one itself.
        assert_eq!(row(&desk), before[..if closes { 3 } else { 4 }]);
        assert_eq!(desk.state().active_workspace, 1);
        assert_eq!(desk.state().workspaces[1].kind, LayoutKind::Floating);
        assert!(desk.state().parked_origins.is_empty());
    }
    // It collapses like any other once it is left.
    desk.state().activate_workspace(0);
    assert_eq!(row(&desk)[..2], [before[0], before[2]]);
    assert_eq!(row(&desk).len(), 3);
}

/// A fixed number counts the workspace that waits outside, so nothing has to go
/// when its window comes back.
#[test]
fn a_fixed_number_counts_the_workspace_outside_the_row() {
    for count in [1, 2] {
        let mut desk = Desk::new("chill");
        let (first, _) = desk.open();
        desk.state().activate_workspace(1);
        desk.open();
        desk.state().activate_workspace(0);
        let ordinary = |desk: &Desk| -> Vec<u64> {
            let all = desk.data.state.workspaces.iter();
            let row = all.filter(|w| !w.fullscreen_home);
            row.map(|w| w.stable_id).collect()
        };
        let before = ordinary(&desk);
        desk.windows[first].2.set_fullscreen(None);
        desk.pump();
        desk.draw(first);
        assert_eq!(desk.state().parked_origins.len(), 1);
        let shown = |desk: &Desk| {
            let state = &desk.data.state;
            state.workspaces[state.active_workspace].stable_id
        };
        let home = shown(&desk);
        desk.state()
            .set_workspace_policy(WorkspacePolicy::Fixed { count });
        assert_eq!(ordinary(&desk), before[..count]);
        assert!(desk.state().parked_origins.is_empty());
        assert_eq!(shown(&desk), home);
        desk.windows[first].2.unset_fullscreen();
        desk.pump();
        desk.draw(first);
        assert_eq!(ordinary(&desk), before[..count]);
        assert_eq!(desk.state().workspaces.len(), count);
        assert_eq!(desk.state().active_workspace, 0);
    }
}

/// The workspace that waits outside can go for good when the number is fixed. The
/// row is then the same as before, and so is what the bar hears.
#[test]
fn the_bar_does_not_count_a_workspace_that_goes_with_a_fixed_number() {
    let mut desk = Desk::new("chill");
    let (stays, _) = desk.open();
    desk.state().activate_workspace(1);
    let (away, _) = desk.open();
    desk.windows[away].2.set_fullscreen(None);
    desk.pump();
    desk.draw(away);
    desk.state().activate_workspace(0);
    let (surface, xdg, top) = desk.windows[stays].clone();
    top.destroy();
    xdg.destroy();
    surface.destroy();
    desk.pump();
    assert_eq!(desk.state().parked_origins.len(), 1);
    let (tx, rx) = crate::bus::signal_queue();
    desk.state().bus_signal_tx = Some(tx);
    desk.state()
        .set_workspace_policy(WorkspacePolicy::Fixed { count: 1 });
    let state = desk.state();
    assert!(state.parked_origins.is_empty());
    let count = state.workspaces.len() as u32;
    assert_eq!(count, 2);
    assert_eq!(state.shared.workspace_count(), count);
    assert_eq!(state.shared.active(), state.active_workspace as u32);
    state.bus_signal_tx = None;
    while let Some(signal) = rx.recv() {
        if let crate::bus::BusSignal::WorkspacesChanged(heard) = signal {
            assert_eq!(heard, count);
        }
    }
}

/// The bar hears of the workspace that comes back, also when the one beside it
/// stays because another window opened there.
#[test]
fn the_bar_hears_of_a_workspace_that_comes_back() {
    let mut desk = Desk::new("chill");
    let (tx, rx) = crate::bus::signal_queue();
    let (first, _) = desk.open();
    desk.windows[first].2.set_fullscreen(None);
    desk.pump();
    desk.draw(first);
    desk.open();
    desk.state().bus_signal_tx = Some(tx);
    let before = desk.state().workspaces.len();
    desk.windows[first].2.unset_fullscreen();
    desk.pump();
    desk.draw(first);
    let state = desk.state();
    assert_eq!(state.workspaces.len(), before + 1);
    assert_eq!(state.shared.workspace_count(), before as u32 + 1);
    assert_eq!(state.shared.active(), state.active_workspace as u32);
    state.bus_signal_tx = None;
    let mut heard = None;
    while let Some(signal) = rx.recv() {
        if let crate::bus::BusSignal::WorkspacesChanged(count) = signal {
            heard = Some(count);
        }
    }
    assert_eq!(heard, Some(before as u32 + 1));
}

/// A minimised window comes back to the workspace of its own, not over the window
/// on the one beside it.
#[test]
fn a_minimised_fullscreen_window_comes_back_to_its_own_workspace() {
    let mut desk = Desk::new("chill");
    let (first, window) = desk.open();
    desk.state().activate_workspace(1);
    let (_, other) = desk.open();
    desk.state().activate_workspace(0);
    desk.windows[first].2.set_fullscreen(None);
    desk.pump();
    desk.draw(first);
    let row = |desk: &Desk| -> Vec<u64> {
        let all = desk.data.state.workspaces.iter();
        all.map(|w| w.stable_id).collect()
    };
    let before = row(&desk);
    let id = crate::layout::window_state(&window).unwrap().id as u32;
    assert!(desk.state().minimize_window(&window));
    desk.state().activate_workspace(1);
    assert!(desk.at(&other).is_some());
    assert!(desk.state().restore_window_by_id(id));
    assert_eq!(row(&desk), before);
    assert_eq!(desk.state().active_workspace, 0);
    assert!(desk.at(&window).is_some());
    assert!(desk.at(&other).is_none());
}

/// The workspace a minimised window came from leaves the row like any other once
/// its last window closes.
#[test]
fn the_origin_of_a_minimised_window_does_not_stay_empty_in_the_row() {
    let mut desk = Desk::new("chill");
    let (stays, _) = desk.open();
    let (away, window) = desk.open();
    let origin = desk.state().workspaces[0].stable_id;
    desk.windows[away].2.set_fullscreen(None);
    desk.pump();
    desk.draw(away);
    assert!(desk.state().minimize_window(&window));
    desk.state().activate_workspace(2);
    let (surface, xdg, top) = desk.windows[stays].clone();
    top.destroy();
    xdg.destroy();
    surface.destroy();
    desk.pump();
    let in_row = |desk: &Desk| {
        let mut all = desk.data.state.workspaces.iter();
        all.position(|w| w.stable_id == origin)
    };
    assert_eq!(in_row(&desk), None);
    let id = crate::layout::window_state(&window).unwrap().id as u32;
    assert!(desk.state().restore_window_by_id(id));
    assert_eq!(in_row(&desk), None);
    desk.windows[away].2.unset_fullscreen();
    desk.pump();
    desk.draw(away);
    assert_eq!(in_row(&desk), Some(0));
    assert_eq!(desk.state().active_workspace, 0);
    assert!(desk.at(&window).is_some());
}

/// A second window keeps the workspace in the row.
#[test]
fn a_workspace_with_another_window_stays_in_the_row() {
    let mut desk = Desk::new("chill");
    desk.open();
    let (slot, _) = desk.open();
    let origin = desk.state().workspaces[0].stable_id;
    desk.windows[slot].2.set_fullscreen(None);
    desk.pump();
    assert_eq!(desk.state().workspaces[0].stable_id, origin);
    assert_eq!(desk.state().active_workspace, 1);
    assert!(desk.state().parked_origins.is_empty());
}

#[test]
fn a_prompt_puts_a_dragged_tile_back() {
    let mut desk = Desk::new("tiled");
    let (_, a) = desk.open();
    let (_, b) = desk.open();
    let before = (desk.at(&a), desk.at(&b));
    // Over the other screen it keeps its place here until the drop.
    desk.drag(&a, (1900.0, 400.0));
    desk.state().arrange_all();
    desk.state().cancel_pointer_grab();
    desk.button(ButtonState::Released);
    assert_eq!((desk.at(&a), desk.at(&b)), before);
    let over = before.1.unwrap() + Point::from((60, 60));
    desk.drag(&a, (over.x.into(), over.y.into()));
    assert_ne!(desk.at(&a), before.0);
    let prompt = b.toplevel().unwrap().wl_surface().clone();
    desk.state().apply_modal(Some(prompt));
    desk.pump();
    assert_eq!((desk.at(&a), desk.at(&b)), before);
    // The same move with a real release swaps them.
    desk.state().apply_modal(None);
    desk.button(ButtonState::Released);
    desk.drag(&a, (over.x.into(), over.y.into()));
    desk.button(ButtonState::Released);
    desk.pump();
    assert_ne!((desk.at(&a), desk.at(&b)), before);
}

/// A screen becomes a copy of another one while its strip glides. Nothing arranges that
/// strip any more, and the frame loop does not wait for it.
#[test]
fn a_strip_that_is_not_shown_does_not_keep_the_frames_coming() {
    let mut desk = Desk::new("smeary");
    let side = desk.side.clone();
    desk.state().space.map_output(&side, (0, 800));
    desk.point((600.0, 1200.0));
    let windows = [(); 3].map(|_| desk.open().1);
    while desk.state().layout_anim_active() {
        desk.state().arrange_all();
    }
    desk.focus(&windows[0]);
    assert!(desk.state().layout_anim_active());
    let mirrors = &mut desk.state().displays.mirrors;
    mirrors.insert("DP-2".into(), "DP-1".into());
    desk.state().arrange_all();
    assert!(!desk.state().layout_anim_active());
}

#[test]
fn a_window_held_on_an_unplugged_screen_stays_in_reach() {
    // A tile in the hand.
    let mut desk = Desk::new("tiled");
    let (slot, w) = desk.open();
    desk.state().hand_window_to_output(&w, "DP-2");
    desk.state().arrange_all();
    desk.pump();
    desk.draw(slot);
    assert_eq!(desk.screen(&w).as_deref(), Some("DP-2"));
    desk.drag(&w, (1700.0, 300.0));
    desk.unplug();
    assert_eq!(desk.screen(&w).as_deref(), Some("DP-1"));
    let pointer = desk.state().seat.get_pointer().unwrap();
    assert!(pointer.current_location().x < 1280.0);

    // A tile carried down until most of it is below the screen.
    let mut desk = Desk::new("tiled");
    let (slot, w) = desk.open();
    desk.state().hand_window_to_output(&w, "DP-2");
    desk.state().arrange_all();
    desk.pump();
    desk.draw(slot);
    let tile = desk.app.sizes[&slot];
    desk.drag(&w, (1700.0, 790.0));
    assert_eq!(desk.screen(&w), None);
    desk.unplug();
    assert_eq!(desk.screen(&w).as_deref(), Some("DP-1"));
    assert!(!desk.state().window_floats(&w));
    assert_eq!(desk.app.sizes[&slot], tile);

    // A float left like that is noted, so it goes back when the screen returns.
    let mut desk = Desk::new("floating");
    let (_, w) = desk.open();
    let state = desk.state();
    state.space.map_element(w.clone(), (1500, 750), false);
    let side = state.space.outputs().find(|o| o.name() == "DP-2").unwrap();
    let mut book = Default::default();
    let (held, space, all) = (&state.reconcile_exempt, &state.space, &state.workspaces);
    crate::screenreturn::remember_away(&mut book, held, space, all, 0, "side", side);
    assert_eq!(book.len(), 1);

    // A float being resized from its top left corner. Its app answers later.
    let mut desk = Desk::new("floating");
    let (slot, w) = desk.open();
    let state = desk.state();
    state.space.map_element(w.clone(), (1500, 200), false);
    let start = desk.press((1505.0, 205.0));
    let serial = SERIAL_COUNTER.next_serial();
    let state = desk.state();
    assert!(state.start_window_resize(w.clone(), start, serial, (1505.0, 205.0).into()));
    desk.point((1455.0, 155.0));
    desk.unplug();
    desk.draw(slot);
    assert_eq!(desk.app.sizes[&slot], (350, 250));
    assert_eq!(desk.screen(&w).as_deref(), Some("DP-1"));

    // Let go just before the screen goes.
    let mut desk = Desk::new("floating");
    let (slot, w) = desk.open();
    let state = desk.state();
    state.space.map_element(w.clone(), (1500, 200), false);
    let start = desk.press((1505.0, 205.0));
    let serial = SERIAL_COUNTER.next_serial();
    let state = desk.state();
    assert!(state.start_window_resize(w.clone(), start, serial, (1505.0, 205.0).into()));
    desk.point((1455.0, 155.0));
    desk.button(ButtonState::Released);
    let side = desk.data.state.space.output_geometry(&desk.side).unwrap();
    let left = Rectangle::new((0, 0).into(), side.size);
    let state = desk.state();
    crate::udev::rehome_stranded(&mut state.space, &state.reconcile_exempt, side, left);
    desk.pump();
    desk.draw(slot);
    assert_eq!(desk.screen(&w).as_deref(), Some("DP-1"));
}

/// A picture from the drag is not finished when the button goes up, and the app
/// has acked the final size before it is.
#[test]
fn a_resize_waits_for_the_picture_of_its_final_size() {
    let mut desk = Desk::new("floating");
    let (slot, w) = desk.open();
    let state = desk.state();
    state.space.map_element(w.clone(), (500, 300), false);
    let start = desk.press((505.0, 305.0));
    let serial = SERIAL_COUNTER.next_serial();
    let state = desk.state();
    assert!(state.start_window_resize(w.clone(), start, serial, (505.0, 305.0).into()));
    desk.point((455.0, 255.0));
    desk.pump();
    let surface = w.toplevel().unwrap().wl_surface().clone();
    let picture = Barrier::new(false);
    let waits = picture.clone();
    let hook = add_pre_commit_hook::<WorkspaceCore, _>(&surface, move |_, _, surface| {
        add_blocker(surface, waits.clone());
    });
    desk.draw(slot);
    remove_pre_commit_hook(&surface, hook);
    desk.point((405.0, 205.0));
    desk.button(ButtonState::Released);
    desk.pump();
    assert_eq!(desk.app.sizes[&slot], (400, 300));
    assert_eq!(desk.at(&w), Some((500, 300).into()));
    // The picture is finished. The bottom right corner stays, now and with the next.
    picture.signal();
    let client = surface.client().unwrap();
    let dh = desk.data.display_handle.clone();
    let state = desk.state();
    let waiting = state.client_compositor_state(&client);
    waiting.blocker_cleared(state, &dh);
    assert_eq!(w.geometry().size, (350, 250).into());
    assert_eq!(desk.at(&w), Some((450, 250).into()));
    desk.draw(slot);
    assert_eq!(w.geometry().size, (400, 300).into());
    assert_eq!(desk.at(&w), Some((400, 200).into()));
    // That was the last one. A later size leaves the window where it is.
    desk.app.sizes.insert(slot, (300, 200));
    desk.draw(slot);
    assert_eq!(desk.at(&w), Some((400, 200).into()));
}

#[test]
fn fewer_workspaces_wait_for_a_prompt() {
    let mut desk = Desk::new("floating");
    let state = desk.state();
    state.set_workspace_policy(WorkspacePolicy::Fixed { count: 4 });
    let mut windows = Vec::new();
    for i in [0, 1, 3] {
        desk.state().activate_workspace(i);
        windows.push(desk.open().1);
    }
    let shown = |s: &WorkspaceCore| s.space.elements().count();
    let kept = |s: &WorkspaceCore| s.workspaces.iter().map(|w| w.stashed.len()).sum::<usize>();
    let prompt = windows[2].toplevel().unwrap().wl_surface().clone();
    let state = desk.state();
    state.apply_modal(Some(prompt));
    state.set_workspace_policy(WorkspacePolicy::Fixed { count: 2 });
    assert_eq!((state.workspaces.len(), state.active_workspace), (4, 3));
    state.apply_modal(None);
    assert_eq!((state.workspaces.len(), state.active_workspace), (2, 1));
    assert_eq!((shown(state), kept(state)), (2, 1));
    state.activate_workspace(0);
    assert_eq!((shown(state), kept(state)), (1, 2));
}

#[test]
fn an_app_cannot_change_the_workspace_behind_the_lock_screen() {
    let mut desk = Desk::new("floating");
    let (_, a) = desk.open();
    let (other, b) = desk.open();
    let (a_id, b_id) = (window_state(&a).unwrap().id, window_state(&b).unwrap().id);
    let lock = |desk: &mut Desk, w: &Window| {
        desk.focus(w);
        let surface = w.toplevel().unwrap().wl_surface().clone();
        let state = desk.state();
        state.lock.active = Some(1);
        state.lock.restore = Some(surface);
    };
    lock(&mut desk, &a);
    desk.windows[other].2.set_fullscreen(None);
    desk.pump();
    assert_eq!(desk.state().active_workspace, 0);
    assert!(desk.at(&a).is_some());
    desk.state().end_lock();
    assert_eq!(desk.focused(), Some(a_id));
    assert_eq!(desk.state().active_workspace, 0);

    // The window that had the keyboard minimises itself. The next one gets it.
    let mut desk = Desk::new("floating");
    let (first, a) = desk.open();
    let (_, b) = desk.open();
    assert_eq!(window_state(&b).unwrap().id, b_id);
    lock(&mut desk, &a);
    desk.windows[first].2.set_minimized();
    desk.pump();
    assert!(desk.at(&a).is_none());
    // It stays minimised until the user is back: no workspace switches now.
    let id = window_state(&a).unwrap().id as u32;
    assert!(!desk.state().restore_window_by_id(id));
    assert!(desk.at(&a).is_none());
    desk.focus(&a);
    desk.state().end_lock();
    assert_eq!(desk.focused(), Some(b_id));
    assert!(desk.state().restore_window_by_id(id));
    assert!(desk.at(&a).is_some());

    // Its window closes, and its surface stays.
    let mut desk = Desk::new("floating");
    let (first, a) = desk.open();
    let (_, b) = desk.open();
    assert_eq!(window_state(&b).unwrap().id, b_id);
    lock(&mut desk, &a);
    let (_surface, xdg, top) = desk.windows.remove(first);
    top.destroy();
    xdg.destroy();
    desk.pump();
    let state = desk.state();
    assert!(state.lock.restore.as_ref().is_some_and(|s| s.alive()));
    state.end_lock();
    assert_eq!(desk.focused(), Some(b_id));
}

#[test]
fn an_app_that_closes_its_surface_first_leaves_nothing_behind() {
    let mut desk = Desk::new("floating");
    let (slot, w) = desk.open();
    let id = window_state(&w).unwrap().id;
    desk.windows[slot].2.set_fullscreen(None);
    desk.pump();
    assert!(desk.state().fullscreen_origins.contains_key(&id));
    let (surface, xdg, top) = desk.windows.remove(slot);
    surface.destroy();
    desk.pump();
    desk.state().space.refresh();
    top.destroy();
    xdg.destroy();
    desk.pump();
    let state = desk.state();
    assert!(state.fullscreen_origins.is_empty());
    assert!(state.maximize_homes.is_empty());
    assert!(!state.mru_windows.contains(&id));
}

#[test]
fn a_new_screen_mode_waits_for_the_end_of_a_callback() {
    // The settings changed and nobody noticed before the drag did.
    let stale = |desk: &mut Desk| {
        let kinds = &mut desk.state().workspaces[0].kinds;
        assert_eq!(
            kinds.insert("DP-1".into(), LayoutKind::Rows).unwrap(),
            LayoutKind::Tiled
        );
    };
    let kind = |desk: &mut Desk| desk.state().workspaces[0].kinds["DP-1"];

    let mut desk = Desk::new("tiled");
    let (_, a) = desk.open();
    let (_, b) = desk.open();
    let over = desk.at(&b).unwrap() + Point::from((60, 60));
    desk.drag(&a, (over.x.into(), over.y.into()));
    stale(&mut desk);
    desk.button(ButtonState::Released);
    assert_eq!(kind(&mut desk), LayoutKind::Rows);
    desk.pump();
    assert_eq!(kind(&mut desk), LayoutKind::Tiled);

    // The gap between the two, moved to and fro.
    let edge = desk.at(&a).unwrap().x.max(desk.at(&b).unwrap().x);
    let at = (f64::from(edge) - 4.0, 400.0);
    let action = desk.state().with_layout_on("DP-1", |layout, space, area| {
        layout.pointer_action(space, area, at.into())
    });
    let crate::layout::PointerAction::ResizeGutter { gutter } = action else {
        panic!("no gap at {at:?}");
    };
    let start = desk.press(at);
    let grab = crate::grabs::GutterResizeGrab::new(start, gutter, "DP-1".into(), at.into());
    let pointer = desk.state().seat.get_pointer().unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    let focus = smithay::input::pointer::Focus::Clear;
    pointer.set_grab(desk.state(), grab, serial, focus);
    stale(&mut desk);
    desk.point((at.0 + 50.0, at.1));
    desk.point((at.0 + 20.0, at.1));
    assert_eq!(kind(&mut desk), LayoutKind::Rows);
    desk.pump();
    assert_eq!(kind(&mut desk), LayoutKind::Tiled);
}

/// The user drags the border between two tiles to the right, which makes the left one wider. In
/// the mixed layout there is a floating window too, which stays in front where it is.
#[test]
fn the_border_between_two_tiles_can_be_dragged() {
    for mode in ["tiled", "mixed", "smeary"] {
        let mut desk = Desk::new(mode);
        let windows = [desk.open(), desk.open()];
        let float = (mode == "mixed").then(|| {
            let (slot, window) = desk.open();
            desk.focus(&window);
            desk.state().toggle_focused_window_float();
            desk.ask(&window, (200, 100));
            desk.draw(slot);
            desk.glide();
            (desk.at(&window), window)
        });
        let edge = windows.iter().map(|(_, w)| desk.at(w).unwrap().x).max();
        let (left, _) = windows
            .iter()
            .find(|(_, w)| desk.at(w).unwrap().x < edge.unwrap())
            .unwrap();
        let before = desk.app.sizes[left].0;
        let at = (f64::from(edge.unwrap()) - 4.0, 400.0);
        let action = desk.state().with_layout_on("DP-1", |layout, space, area| {
            layout.pointer_action(space, area, at.into())
        });
        let PointerAction::ResizeGutter { gutter } = action else {
            panic!("{mode}: no border at {at:?}");
        };
        let start = desk.press(at);
        let grab = crate::grabs::GutterResizeGrab::new(start, gutter, "DP-1".into(), at.into());
        let pointer = desk.state().seat.get_pointer().unwrap();
        let serial = SERIAL_COUNTER.next_serial();
        let focus = smithay::input::pointer::Focus::Clear;
        pointer.set_grab(desk.state(), grab, serial, focus);
        desk.point((at.0 + 100.0, at.1));
        desk.button(ButtonState::Released);
        assert!(!desk.state().seat.get_pointer().unwrap().is_grabbed());
        assert!(desk.state().gutter_pending.is_none(), "{mode}");
        desk.glide();
        desk.pump();
        if let Some((place, window)) = float {
            assert_eq!(desk.at(&window), place);
            assert_eq!(desk.state().space.elements().last(), Some(&window));
        }
        let now = desk.app.sizes[left].0;
        assert!((now - before - 100).abs() < 4, "{mode}: {before} {now}");
    }
}

#[test]
fn a_window_maximised_as_a_float_becomes_a_tile_afterwards() {
    let mut desk = Desk::new("tiled");
    let (slot, w) = desk.open();
    let tile = (desk.at(&w), desk.app.sizes[&slot]);
    let state = desk.state();
    state.set_workspace_layout(0, LayoutKind::Floating);
    desk.app.sizes.insert(slot, (300, 200));
    desk.draw(slot);
    desk.state().space.map_element(w.clone(), (200, 200), false);
    desk.windows[slot].2.set_maximized();
    desk.pump();
    desk.draw(slot);
    desk.state().set_workspace_layout(0, LayoutKind::Tiled);
    desk.pump();
    desk.state().arrange_all();
    desk.windows[slot].2.unset_maximized();
    desk.pump();
    assert_eq!((desk.at(&w), desk.app.sizes[&slot]), tile);
}

#[test]
fn a_tile_maximised_before_it_took_its_size_gets_it_afterwards() {
    let mut desk = Desk::new("tiled");
    let (slot, w) = desk.open();
    let tile = (desk.at(&w), desk.app.sizes[&slot]);
    let (other, _) = desk.open();
    desk.draw(slot);
    assert_ne!(desk.app.sizes[&slot], tile.1);
    // Its neighbour closes. It is asked to fill the screen, and maximises itself first.
    let (surface, xdg, top) = desk.windows.remove(other);
    top.destroy();
    xdg.destroy();
    surface.destroy();
    desk.pump();
    assert_eq!(desk.app.sizes[&slot], tile.1);
    desk.windows[slot].2.set_maximized();
    desk.pump();
    desk.draw(slot);
    desk.state().arrange_all();
    desk.windows[slot].2.unset_maximized();
    desk.pump();
    assert_eq!((desk.at(&w), desk.app.sizes[&slot]), tile);
}

/// A maximised window gets company, and later the user maximises it beside the other one. It
/// is one of the tiles each time, in the scrolling layout as in a tree.
#[test]
fn a_maximised_window_with_company_is_a_tile() {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
    let in_place = serde_json::json!({ "maximize": "inPlace" });
    crate::state::with_test_layout(in_place, || {
        for mode in ["tiled", "smeary"] {
            let mut desk = Desk::new(mode);
            let maximised = |w: &Window| {
                let top = w.toplevel().unwrap();
                top.with_pending_state(|s| s.states.contains(State::Maximized))
            };
            let (slot, window) = desk.open();
            desk.windows[slot].2.set_maximized();
            desk.pump();
            desk.draw(slot);
            assert!(maximised(&window), "{mode}");
            let alone = desk.app.sizes[&slot];
            desk.open();
            for case in ["company", "maximised beside it"] {
                desk.draw(slot);
                desk.state().arrange_all();
                desk.pump();
                assert!(!maximised(&window), "{mode}, {case}");
                assert!(desk.app.sizes[&slot].0 <= alone.0 / 2, "{mode}, {case}");
                assert_eq!(desk.at(&window), Some((8, 8).into()), "{mode}, {case}");
                desk.windows[slot].2.set_maximized();
                desk.pump();
            }
        }
    });
}

#[test]
fn rio_leaves_fullscreen_alone_and_the_release_to_nobody() {
    let mut desk = Desk::new("rio");
    let (slot, w) = desk.open();
    let on = |desk: &Desk, w: &Window| {
        let at = desk.at(w).unwrap() + Point::from((20, 20));
        Point::<f64, Logical>::from((at.x.into(), at.y.into()))
    };
    let held = ("mouse".to_string(), LEFT);
    let pick = |desk: &mut Desk, action, at| {
        let state = desk.state();
        state.rio.phase = Some(RioPhase::Pick(action));
        state.rio.held.push(held.clone());
        state.rio_button(true, true, at, true);
    };
    // The press that hides or closes a window is still down.
    let at = on(&desk, &w);
    pick(&mut desk, RioAction::Hide, at);
    assert!(desk.state().rio.phase.is_none());
    assert!(desk.state().swallowed_buttons.contains(&held));
    desk.pump();
    assert!(desk.at(&w).is_none());
    let id = window_state(&w).unwrap().id as u32;
    assert!(desk.state().restore_window_by_id(id));

    desk.windows[slot].2.set_fullscreen(None);
    desk.pump();
    desk.draw(slot);
    let place = (desk.at(&w), desk.app.sizes[&slot]);
    for action in [RioAction::Move, RioAction::Resize] {
        let at = on(&desk, &w);
        pick(&mut desk, action, at);
        assert!(desk.state().rio.phase.is_none());
    }
    desk.pump();
    assert_eq!((desk.at(&w), desk.app.sizes[&slot]), place);
}

#[test]
fn a_tile_swept_with_rio_floats_and_leaves_no_hole() {
    let rect = Rectangle::new((300, 200).into(), (400, 300).into());
    let sweep = |desk: &mut Desk, w: &Window| {
        let state = desk.state();
        state.rio.phase = Some(RioPhase::Sweep {
            purpose: SweepPurpose::Resize(w.clone()),
            anchor: Some((300.0, 200.0).into()),
            current: (700.0, 500.0).into(),
        });
        state.rio_button(false, false, (700.0, 500.0).into(), true);
        desk.pump();
    };
    // A mode with nothing but tiles keeps them.
    let mut desk = Desk::new("tiled");
    let (_, w) = desk.open();
    let before = (desk.at(&w), desk.app.sizes[&0]);
    sweep(&mut desk, &w);
    assert_eq!((desk.at(&w), desk.app.sizes[&0]), before);

    let mut desk = Desk::new("mixed");
    let (_, a) = desk.open();
    let (_, b) = desk.open();
    sweep(&mut desk, &a);
    assert!(desk.state().window_floats(&a));
    assert_eq!(desk.at(&a), Some(rect.loc));
    assert_eq!(desk.app.sizes[&0], (400, 300));
    // The other one has the screen for itself.
    assert!(desk.app.sizes[&1].0 > 1200, "{:?}", desk.app.sizes);
    assert!(!desk.state().window_floats(&b));

    // On to a screen with nothing but tiles. It becomes one of them.
    let mut desk = Desk::new("mixed");
    let (_, w) = desk.open();
    let state = desk.state();
    let area = state.work_area_for("DP-2");
    let nothing = crate::layout::LayoutSnapshot { items: vec![] };
    let tiled = crate::layout::build(LayoutKind::Tiled, nothing, area);
    let ws = &mut state.workspaces[0];
    ws.layouts.insert("DP-2".into(), tiled);
    ws.kinds.insert("DP-2".into(), ws.kind);
    desk.state().rio.phase = Some(RioPhase::Sweep {
        purpose: SweepPurpose::Resize(w.clone()),
        anchor: Some((1580.0, 200.0).into()),
        current: (1980.0, 500.0).into(),
    });
    let state = desk.state();
    state.rio_button(false, false, (1980.0, 500.0).into(), true);
    desk.pump();
    assert_eq!(desk.screen(&w).as_deref(), Some("DP-2"));
    assert!(!desk.state().window_floats(&w));
    assert!(desk.app.sizes[&0].0 > 1200, "{:?}", desk.app.sizes);

    // The window went fullscreen during the sweep.
    let mut desk = Desk::new("mixed");
    let (slot, w) = desk.open();
    desk.windows[slot].2.set_fullscreen(None);
    desk.pump();
    desk.draw(slot);
    let before = (desk.at(&w), desk.app.sizes[&slot]);
    sweep(&mut desk, &w);
    assert_eq!((desk.at(&w), desk.app.sizes[&slot]), before);

    // Without a layout yet, the mode decides, on every screen.
    let mut desk = Desk::new("mixed");
    let (_, b) = desk.open();
    let ws = &mut desk.state().workspaces[0];
    ws.clear_layouts();
    ws.kind = LayoutKind::Rio;
    assert!(desk.state().window_floats(&b));
}

#[test]
fn a_new_floating_window_opens_in_the_middle() {
    use smithay::wayland::shell::xdg::XdgShellHandler;
    let mut desk = Desk::new("floating");
    let area = desk.state().work_area_for("DP-1").rect;
    let middle = area.loc + Point::from(((area.size.w - 300) / 2, (area.size.h - 200) / 2));
    let (slot, w) = desk.open();
    assert_eq!(desk.at(&w), Some(middle));
    // From then on it stays where the user puts it.
    let put = Point::from((40, 60));
    desk.state().space.map_element(w.clone(), put, false);
    desk.draw(slot);
    desk.state().arrange_all();
    desk.draw(slot);
    assert_eq!(desk.at(&w), Some(put));

    // The app names the parent after it drew the dialog.
    let (dialog, d) = desk.open();
    assert_eq!(desk.at(&d), Some(middle));
    let parent = desk.windows[slot].2.clone();
    desk.windows[dialog].2.set_parent(Some(&parent));
    desk.draw(dialog);
    assert_eq!(desk.at(&d), Some(put));

    // The user goes to another workspace before the window has drawn.
    let (slot, w) = desk.create();
    desk.state().activate_workspace(1);
    desk.draw(slot);
    assert_eq!(desk.at(&w), None);
    desk.state().activate_workspace(0);
    assert_eq!(desk.at(&w), Some(middle));

    // The parent of a dialog is on a hidden workspace: the dialog stays in the
    // middle, also when the parent comes later.
    desk.state().space.map_element(w.clone(), put, false);
    desk.state().set_workspace_layout(1, LayoutKind::Floating);
    desk.state().activate_workspace(1);
    let (dialog, d) = desk.open();
    let parent = desk.windows[slot].2.clone();
    desk.windows[dialog].2.set_parent(Some(&parent));
    desk.draw(dialog);
    assert_eq!(desk.at(&d), Some(middle));
    desk.state().move_window_to_workspace(&w, 1);
    assert!(desk.at(&w).is_some());
    desk.draw(dialog);
    desk.state().arrange_all();
    assert_eq!(desk.at(&d), Some(middle));
    desk.state().activate_workspace(0);

    // It opens maximised and goes to the other screen, where it stays.
    let (slot, w) = desk.create();
    desk.windows[slot].2.set_maximized();
    desk.pump();
    desk.draw(slot);
    let top = w.toplevel().unwrap().clone();
    let there = Point::from((1280 + 90, 120));
    desk.state().unmaximize_request(top.clone());
    desk.state().space.map_element(w.clone(), there, true);
    desk.state().end_floating_move(&w, Some("DP-1"), false);
    desk.state().maximize_request(top);
    desk.pump();
    desk.draw(slot);
    assert_eq!(desk.screen(&w).as_deref(), Some("DP-2"));
    desk.windows[slot].2.unset_maximized();
    desk.pump();
    desk.app.sizes.insert(slot, (300, 200));
    desk.draw(slot);
    assert_eq!(desk.at(&w), Some(there));

    // It opens maximised, and gets its place when it no longer is.
    let (slot, w) = desk.create();
    desk.windows[slot].2.set_maximized();
    desk.pump();
    desk.draw(slot);
    assert_eq!(desk.at(&w), Some(area.loc));
    desk.windows[slot].2.unset_maximized();
    desk.pump();
    desk.app.sizes.insert(slot, (300, 200));
    desk.draw(slot);
    assert_eq!(desk.at(&w), Some(middle));
}

/// Where everything floats, a window that is open already stays where the user had it.
#[test]
fn an_open_window_keeps_its_place_in_a_floating_layout() {
    for mode in ["floating", "rio"] {
        let mut desk = Desk::new(mode);
        let (_, window) = desk.open();
        let id = crate::layout::window_state(&window).unwrap().id as u32;
        // On its screen, over the edge of it, and on the other one.
        for at in [(200, 150), (1100, 650), (1500, 90)] {
            let state = desk.state();
            state.space.map_element(window.clone(), at, false);
            assert!(state.minimize_window(&window));
            assert!(state.restore_window_by_id(id));
            assert_eq!(desk.at(&window), Some(at.into()), "{mode}, minimised");
            let state = desk.state();
            state.move_window_to_workspace(&window, 1);
            state.move_window_to_workspace(&window, 0);
            assert_eq!(desk.at(&window), Some(at.into()), "{mode}, moved back");
        }
        // The other screen takes it over: it lies inside that one.
        assert!(desk.state().hand_window_to_output(&window, "DP-1"));
        assert_eq!(desk.at(&window), Some((980, 90).into()), "{mode}");
        // It was fullscreen, or on a screen without a bar.
        let state = desk.state();
        state.space.map_element(window.clone(), (1100, 0), false);
        let below = LayoutArea::new(Rectangle::new((0, 42).into(), (1280, 758).into()));
        state.with_layout_in("DP-1", below, |layout, space, area| {
            layout.adopt(space, area, window.clone(), true)
        });
        assert_eq!(desk.at(&window), Some((1100, 42).into()), "{mode}, a bar");
    }
}

/// The layout changes after a window opened and before it draws, as when Settings asks
/// whether to keep a profile.
#[test]
fn a_window_that_opens_while_the_layout_changes_gets_its_place() {
    let middle = |r: Rectangle<i32, Logical>| (r.loc.x + r.size.w / 2, r.loc.y + r.size.h / 2);
    let near = |a: (i32, i32), b: (i32, i32)| (a.0 - b.0).abs() <= 1 && (a.1 - b.1).abs() <= 1;
    let rect = |desk: &Desk, w: &Window| Rectangle::new(desk.at(w).unwrap(), w.geometry().size);
    let free = ["floating", "rio", "chill"];
    let all = ["floating", "rio", "chill", "mixed", "smeary"];
    for (old, new) in all.iter().flat_map(|o| all.iter().map(move |n| (o, n))) {
        let kind = LayoutKind::from_mode(new).unwrap();
        for hidden in [false, true] {
            let change = |desk: &mut Desk, slot| {
                if hidden {
                    desk.state().activate_workspace(1);
                    desk.state().set_workspace_layout(0, kind);
                    desk.draw(slot);
                    desk.state().activate_workspace(0);
                } else {
                    desk.state().set_workspace_layout(0, kind);
                }
            };
            let mut desk = Desk::new(old);
            let (parent, p) = desk.open();
            let (dialog, d) = desk.create_over(Some(parent));
            change(&mut desk, dialog);
            desk.draw(parent);
            desk.draw(dialog);
            let (p, d) = (rect(&desk, &p), rect(&desk, &d));
            assert!(
                near(middle(p), middle(d)),
                "{old} to {new}, {hidden}: {d:?} over {p:?}"
            );
            if !free.contains(old) || !free.contains(new) {
                continue;
            }
            for others in [false, true] {
                let mut desk = Desk::new(old);
                let other = others.then(|| desk.open().1);
                let (slot, w) = desk.create();
                change(&mut desk, slot);
                desk.draw(slot);
                let area = desk.state().work_area_for("DP-1").rect;
                let mut all = rect(&desk, &w);
                // Chill puts it beside the other one, with both in the middle.
                if let Some(other) = other.filter(|_| *new == "chill") {
                    let other = rect(&desk, &other);
                    assert!(
                        !other.overlaps(all),
                        "{old}, {hidden}: {all:?} on {other:?}"
                    );
                    all = all.merge(other);
                }
                assert!(
                    near(middle(area), middle(all)),
                    "{old} to {new}, {hidden}: {all:?}"
                );
            }
        }
    }
}

/// Workspaces on the main screen only, and a maximised window gets its own.
fn main_screen_only<R>(f: impl FnOnce() -> R) -> R {
    let layout = serde_json::json!({
        "workspacesOnlyOnPrimary": true,
        "maximize": "ownWorkspace",
    });
    crate::state::with_test_layout(layout, f)
}

fn row(desk: &Desk) -> Vec<u64> {
    let all = desk.data.state.workspaces.iter();
    all.map(|w| w.stable_id).collect()
}

/// The empty workspace after the last window is the end of the row, however often
/// the user goes on from there.
fn the_row_ends(desk: &mut Desk) {
    let last = row(desk).len() as u32 - 1;
    desk.state().activate_workspace(last);
    let end = row(desk);
    let state = desk.state();
    assert_eq!(state.active_workspace, end.len() - 1);
    assert!(!state.workspace_occupied_as(state.active_workspace, true));
    for _ in 0..3 {
        desk.state().activate_workspace(end.len() as u32);
        assert_eq!(row(desk), end);
    }
}

#[test]
fn a_maximised_window_on_a_side_screen_leaves_no_workspace_behind() {
    main_screen_only(|| {
        let mut desk = Desk::new("chill");
        desk.open();
        desk.state().activate_workspace(1);
        let (slot, w) = desk.open();
        let maximise = |desk: &mut Desk| {
            desk.windows[slot].2.set_maximized();
            desk.pump();
            desk.draw(slot);
        };
        maximise(&mut desk);
        assert_eq!(desk.state().fullscreen_origins.len(), 1);
        // Dragged to the other screen in the overview.
        assert!(desk.state().hand_window_to_output(&w, "DP-2"));
        desk.state().arrange_all();
        desk.pump();
        desk.draw(slot);
        assert_eq!(desk.screen(&w).as_deref(), Some("DP-2"));
        the_row_ends(&mut desk);
        assert_eq!(row(&desk).len(), 2, "the other window and the spare one");
        // It stays there when it is no longer maximised, and so does the row.
        desk.windows[slot].2.unset_maximized();
        desk.pump();
        desk.draw(slot);
        assert_eq!(desk.screen(&w).as_deref(), Some("DP-2"));
        the_row_ends(&mut desk);

        // A window with its own workspace that draws itself far wider than its screen
        // keeps it.
        let mut desk = Desk::new("chill");
        desk.open();
        let (slot, w) = desk.open();
        maximise(&mut desk);
        desk.app.sizes.insert(slot, (3000, 300));
        desk.draw(slot);
        assert_ne!(desk.screen(&w).as_deref(), Some("DP-1"));
        desk.state().arrange_all();
        assert_eq!(desk.state().fullscreen_origins.len(), 1);

        // The screen it has its own workspace on is no longer the main one.
        let mut desk = Desk::new("chill");
        for _ in 0..2 {
            desk.open();
        }
        maximise(&mut desk);
        assert_eq!(desk.state().fullscreen_origins.len(), 1);
        desk.state().displays.primary = Some("DP-2".into());
        desk.state().arrange_all();
        the_row_ends(&mut desk);
    });
}

/// The main monitor goes to sleep while a window there has a workspace for itself. The other
/// screen is the main one meanwhile, and has its old layout once that monitor is back.
#[test]
fn a_side_screen_that_was_the_main_one_gets_its_layout_back() {
    main_screen_only(|| {
        for mode in ["chill", "mixed", "tiled", "smeary"] {
            let kind = LayoutKind::from_mode(mode).unwrap();
            let mut desk = Desk::new(mode);
            let (slot, _) = desk.open();
            desk.point((1500.0, 400.0));
            let (beside, w) = desk.open();
            desk.draw(beside);
            desk.windows[slot].2.set_fullscreen(None);
            desk.pump();
            desk.draw(slot);
            assert_eq!(desk.state().fullscreen_origins.len(), 1);
            let id = window_state(&w).unwrap().id;
            let seen = |desk: &Desk| {
                let state = &desk.data.state;
                let ws = &state.workspaces[state.active_workspace];
                let layout = ws.layout("DP-2").unwrap();
                let held = layout.tracks(id).then(|| layout.floats(id));
                (ws.kinds["DP-2"], held, desk.at(&w), desk.app.sizes[&beside])
            };
            let before = seen(&desk);
            assert_eq!(before.0, kind);

            let main = desk.screen_goes("DP-1", None);
            for slot in [slot, beside] {
                desk.draw(slot);
            }
            assert_eq!(seen(&desk).0, LayoutKind::Floating);
            desk.screen_returns(&main);
            for slot in [slot, beside] {
                desk.draw(slot);
            }
            assert_eq!(seen(&desk), before, "{mode}");

            // The window beside it goes fullscreen while its screen is the main one, and
            // stays there.
            desk.windows[slot].2.unset_fullscreen();
            desk.pump();
            desk.screen_goes("DP-1", None);
            desk.windows[beside].2.set_fullscreen(None);
            desk.pump();
            desk.draw(beside);
            assert_eq!(seen(&desk).0, LayoutKind::Floating);
            desk.screen_returns(&main);
            assert_eq!(seen(&desk).0, kind);
        }
    });
}

/// The other screen keeps the mode of the ordinary workspace that was open last, also
/// when the window with a workspace for itself came from another one.
#[test]
fn a_side_screen_keeps_the_mode_of_the_last_ordinary_workspace() {
    main_screen_only(|| {
        for mode in ["floating", "tiled"] {
            let kind = LayoutKind::from_mode(mode).unwrap();
            let mut desk = Desk::new(mode);
            desk.open();
            desk.point((1500.0, 400.0));
            let (beside, w) = desk.open();
            desk.draw(beside);
            // The next workspace groups its windows. One of them goes fullscreen.
            desk.state().activate_workspace(1);
            desk.point((600.0, 400.0));
            desk.open();
            let (slot, _) = desk.open();
            desk.draw(slot);
            assert_eq!(desk.state().workspaces[1].kinds["DP-2"], LayoutKind::Chill);
            desk.windows[slot].2.set_fullscreen(None);
            desk.pump();
            desk.draw(slot);
            let home = desk.state().active_workspace;
            assert_eq!(home, 2);

            desk.state().activate_workspace(0);
            if mode == "floating" {
                desk.state().snap_to_zone(&w, crate::snap::SnapZone::Left);
            }
            desk.pump();
            desk.draw(beside);
            let seen = |desk: &Desk| {
                let state = &desk.data.state;
                let ws = &state.workspaces[state.active_workspace];
                let snap = crate::snap::record(&w).map(|r| r.placed);
                (ws.kinds["DP-2"], snap, desk.at(&w), desk.app.sizes[&beside])
            };
            let before = seen(&desk);
            assert_eq!((before.0, before.1.is_some()), (kind, mode == "floating"));

            desk.state().activate_workspace(home as u32);
            desk.pump();
            assert_eq!(seen(&desk), before, "{mode}");
            // Also when the window's own workspace or its old one gets another mode.
            desk.state().set_workspace_layout_by_user(home, kind);
            desk.state()
                .set_workspace_layout_by_user(1, LayoutKind::Rows);
            desk.pump();
            assert_eq!(seen(&desk), before, "{mode}");
            let main = desk.screen_goes("DP-1", None);
            desk.screen_returns(&main);
            desk.draw(beside);
            assert_eq!(seen(&desk), before, "{mode}");
        }
    });
}

/// A monitor that sleeps can drop off its port for a moment. The windows wait on the
/// screen that is the main one meanwhile, each on its workspace, and go back.
#[test]
fn the_main_screen_can_go_and_come_back() {
    main_screen_only(|| {
        let mut desk = Desk::new("chill");
        let small = smithay::output::Mode {
            size: (500, 800).into(),
            refresh: 60_000,
        };
        desk.side
            .change_current_state(Some(small), None, None, None);
        let id = ("ACM", "Big", "SERIAL");
        let (scale, at) = (Scale::Integer(1), (1780, 0));
        let size = (1280, 1000);
        plug(desk.state(), "DP-4", id, size, Transform::Normal, scale, at);
        // Two workspaces with a float, and two windows with one of their own.
        let mut windows = Vec::new();
        for i in 0..2 {
            desk.state().activate_workspace(2 * i);
            desk.open();
            let (slot, w) = desk.open();
            desk.windows[slot].2.set_maximized();
            desk.pump();
            desk.draw(slot);
            windows.push(w);
        }
        let homes = |desk: &Desk| -> Vec<Vec<crate::layout::WinId>> {
            let state = &desk.data.state;
            let mut all: Vec<Vec<_>> = Vec::new();
            for (i, ws) in state.workspaces.iter().enumerate() {
                let shown: Vec<_> = state.space.elements().cloned().collect();
                let there = ws.stashed.iter().map(|(w, _)| w.clone());
                let there: Vec<_> = if i == state.active_workspace {
                    shown
                } else {
                    there.collect()
                };
                let mut ids: Vec<_> = there.iter().map(|w| window_state(w).unwrap().id).collect();
                ids.sort();
                all.push(ids);
            }
            all
        };
        let before = (row(&desk), homes(&desk), desk.state().active_workspace);
        assert_eq!(before.0.len(), 5);
        assert_eq!(desk.state().fullscreen_origins.len(), 2);

        // DP-2 is the first one left and DP-4 the biggest.
        for (next, there) in [
            (None, "DP-2"),
            (Some("DP-4"), "DP-4"),
            (Some("DP-2"), "DP-2"),
        ] {
            let main = desk.screen_goes("DP-1", next);
            assert_eq!(desk.state().layout_output_name(), there);
            assert_eq!(
                (row(&desk), homes(&desk)),
                (before.0.clone(), before.1.clone()),
                "{there}"
            );
            // Nobody has drawn the new size yet, so on DP-2 only the corner of a
            // window is on the screen. It still leaves with its workspace.
            for idx in [1, 0, before.2 as u32] {
                desk.state().activate_workspace(idx);
                assert_eq!(
                    (row(&desk), homes(&desk)),
                    (before.0.clone(), before.1.clone())
                );
            }
            desk.screen_returns(&main);
            let state = desk.state();
            assert_eq!(state.layout_output_name(), "DP-1");
            assert_eq!(state.fullscreen_origins.len(), 2);
            let after = state.active_workspace;
            assert_eq!(
                (row(&desk), homes(&desk), after),
                before,
                "back from {there}"
            );
            assert_eq!(desk.screen(&windows[1]).as_deref(), Some("DP-1"));
        }
        the_row_ends(&mut desk);
    });
}

/// While the main screen is off, the user looks at every workspace on the other one.
/// Their windows are the tiles and floats they were once it is back, also the ones that
/// are hidden by then. So is the window the other screen has of its own.
#[test]
fn hidden_windows_are_as_they_were_when_the_main_screen_is_back() {
    let play = |mode: &str, stand_in: (i32, i32), left: bool| {
        let main_only = crate::state::layout_config().workspaces_only_on_primary;
        let case = format!("{mode} {stand_in:?} {left} {main_only}");
        let mut desk = Desk::new(mode);
        let small = smithay::output::Mode {
            size: stand_in.into(),
            refresh: 60_000,
        };
        let side = desk.side.clone();
        side.change_current_state(Some(small), None, None, None);
        if left {
            let at = (-stand_in.0, 0);
            side.change_current_state(None, None, None, Some(at.into()));
            desk.state().space.map_output(&side, at);
        }
        smithay::desktop::layer_map_for_output(&side).arrange();
        // On the narrow screen to the left the float is made smaller, and its middle is
        // over that screen then.
        let (float, hangs) = if left {
            ((1000, 300), (-450, 250))
        } else {
            ((400, 300), (-60, 250))
        };
        let mut windows = Vec::new();
        for i in 0..2 {
            desk.state().activate_workspace(i);
            let kind = LayoutKind::from_mode(mode).unwrap();
            desk.state().set_workspace_layout(i as usize, kind);
            windows.push(desk.open());
            desk.draw(windows[i as usize].0);
        }
        windows.push(desk.open());
        desk.point((side.current_location().x as f64 + 100.0, 400.0));
        let own = desk.open();
        let own_id = window_state(&own.1).unwrap().id;
        windows.push(own);
        desk.point((100.0, 400.0));
        let (tile_slot, tile) = windows[1].clone();
        // Next to the tiles: two floats that hang over the left edge, and one in the right half.
        // The first is a dialog. The second opened as one and is none any more, so only its
        // layout knows that it floats.
        for (dialog, snapped) in [(true, false), (false, false), (false, true)] {
            if mode == "tiled" {
                break;
            }
            let (slot, w) = desk.create_over((!snapped).then_some(tile_slot));
            desk.draw(slot);
            if snapped {
                desk.focus(&w);
                desk.state().toggle_focused_window_float();
            } else if !dialog {
                desk.windows[slot].2.set_parent(None);
            }
            desk.ask(&w, float);
            desk.draw(slot);
            desk.state().space.map_element(w.clone(), hangs, false);
            desk.state().arrange_all();
            if snapped {
                desk.state().snap_to_zone(&w, SnapZone::Right);
                desk.pump();
                desk.draw(slot);
            }
            windows.push((slot, w));
        }
        for (slot, _) in &windows[1..] {
            desk.draw(*slot);
        }
        // The user goes on with the first tile.
        desk.state().space.raise_element(&tile, true);
        desk.glide();
        let seen = |desk: &Desk| {
            let state = &desk.data.state;
            let one = |(slot, w): &(usize, Window)| {
                let id = window_state(w).unwrap().id;
                let held = state.workspaces[1].layouts.iter();
                let held = held.filter(|(_, l)| l.tracks(id));
                let held: Vec<_> = held.map(|(on, l)| (on.clone(), l.floats(id))).collect();
                (desk.at(w), desk.app.sizes[slot], held)
            };
            let order: Vec<_> = state.space.elements().filter_map(window_state).collect();
            let order: Vec<_> = order
                .iter()
                .map(|s| s.id)
                .filter(|id| *id != own_id)
                .collect();
            (windows[1..].iter().map(one).collect::<Vec<_>>(), order)
        };
        let visit = |desk: &mut Desk, i: usize| {
            desk.state().activate_workspace(i as u32);
            desk.pump();
            for (slot, w) in &windows {
                if desk.at(w).is_some() {
                    desk.draw(*slot);
                }
            }
        };
        let before = seen(&desk);
        for (i, (_, _, held)) in before.0.iter().enumerate() {
            assert!(held.len() <= 1, "{case}: window {i} is held by {held:?}");
        }

        let main = desk.screen_goes("DP-1", None);
        for i in [0, 1, 0] {
            visit(&mut desk, i);
        }
        desk.screen_returns(&main);
        // The user looks at the workspace for a moment. The apps take note of the size they
        // are asked for, but have no picture of it yet.
        for shown in [1, 0] {
            for (surface, ..) in &desk.windows {
                surface.commit();
            }
            desk.pump();
            desk.state().arrange_all();
            desk.state().activate_workspace(shown);
            for (i, (_, w)) in windows.iter().enumerate() {
                if window_state(w).unwrap().id != own_id {
                    let open = shown == u32::from(i > 0);
                    assert_eq!(desk.at(w).is_some(), open, "{case}: window {i} on {shown}");
                }
            }
        }
        visit(&mut desk, 1);
        desk.glide();
        assert_eq!(seen(&desk), before, "{case}");
        desk.state().arrange_all();
        desk.pump();
        assert_eq!(seen(&desk), before, "{case}, later");
    };
    for main_only in [false, true] {
        let config = serde_json::json!({ "workspacesOnlyOnPrimary": main_only });
        crate::state::with_test_layout(config, || {
            for mode in ["mixed", "tiled", "smeary"] {
                for stand_in in [(1000, 700), (800, 1200), (4000, 800)] {
                    play(mode, stand_in, false);
                }
                play(mode, (800, 1200), true);
            }
        });
    }
}

/// The same for the centred group, which no layout holds: it is what lies on the screen. The
/// windows lie where they were, none joins the group again like a new one.
#[test]
fn a_hidden_group_is_as_it_was_when_the_main_screen_is_back() {
    for main_only in [false, true] {
        let config = serde_json::json!({ "workspacesOnlyOnPrimary": main_only });
        crate::state::with_test_layout(config, || {
            let mut desk = Desk::new("chill");
            // Two rows, the third window is below the others.
            let windows = [(); 3].map(|_| {
                let (slot, w) = desk.open();
                desk.draw_as(slot, (600, 300));
                w
            });
            let seen = |desk: &Desk| {
                let space = &desk.data.state.space;
                windows.clone().map(|w| space.element_geometry(&w))
            };
            let before = seen(&desk);
            let main = desk.screen_goes("DP-1", None);
            assert_ne!(seen(&desk), before);
            desk.state().activate_workspace(1);
            desk.screen_returns(&main);
            desk.state().activate_workspace(0);
            desk.pump();
            assert_eq!(seen(&desk), before, "main only {main_only}");
        });
    }
}

/// The group on the other screen takes in the windows of a monitor that sleeps, and closes the
/// gap once they are back. On a hidden workspace it does so when that opens.
#[test]
fn the_group_on_the_other_screen_closes_the_gap() {
    let play = |hidden: bool| {
        let mut desk = Desk::new("chill");
        let guest = desk.open().1;
        desk.point((1500.0, 400.0));
        let own = desk.open().1;
        let main = desk.screen_goes("DP-1", None);
        // One more, and all of them move aside.
        let newest = desk.open().1;
        let seen = |desk: &Desk| [&own, &newest].map(|w| desk.at(w).unwrap());
        let crowded = seen(&desk);
        if hidden {
            desk.state().activate_workspace(1);
        }
        desk.screen_returns(&main);
        if hidden {
            desk.state().activate_workspace(0);
            desk.pump();
        }
        assert_eq!(desk.screen(&guest).as_deref(), Some("DP-1"));
        assert_ne!(seen(&desk), crowded, "hidden {hidden}");
        seen(&desk)
    };
    assert_eq!(play(true), play(false));
}

/// A window that the user dropped beside the middle in Chill, on a workspace that nobody opens
/// while the monitor sleeps: it stays there. `sent`: the user sends it to another hidden
/// workspace before that or afterwards, and it joins the group there like any other window.
#[test]
fn a_hidden_window_in_chill_stays_where_it_was_dropped() {
    let play = |main_only: bool, sent: Option<&str>| {
        let mut desk = Desk::new("chill");
        let (slot, w) = desk.open();
        desk.draw(slot);
        let other = sent.map(|_| {
            desk.state().activate_workspace(1);
            let (slot, w) = desk.open();
            desk.draw(slot);
            desk.state().activate_workspace(0);
            w
        });
        let dropped = Point::from((400, 250));
        assert_ne!(desk.at(&w), Some(dropped));
        desk.state().space.map_element(w.clone(), dropped, false);
        desk.state().arrange_all();
        assert_eq!(desk.at(&w), Some(dropped));

        let on = |desk: &mut Desk, w: &Window| desk.state().workspace_of(w).unwrap();
        let send = |desk: &mut Desk, to: &Window| {
            let there = on(desk, to);
            assert_ne!(there, on(desk, &w));
            desk.state().move_window_to_workspace(&w, there);
        };
        if let Some(other) = other.as_ref().filter(|_| sent == Some("before")) {
            send(&mut desk, other);
        } else {
            let last = desk.state().workspaces.len() as u32 - 1;
            desk.state().activate_workspace(last);
        }
        assert_eq!(desk.at(&w), None);
        let main = desk.screen_goes("DP-1", None);
        desk.screen_returns(&main);
        if let Some(other) = other.as_ref().filter(|_| sent == Some("after")) {
            send(&mut desk, other);
        }
        let there = on(&mut desk, &w);
        desk.state().activate_workspace(there as u32);
        desk.pump();
        let space = &desk.state().space;
        match &other {
            None => assert_eq!(space.element_location(&w), Some(dropped), "{main_only}"),
            Some(other) => {
                let place = |w: &Window| space.element_geometry(w).unwrap();
                assert!(!place(&w).overlaps(place(other)), "{main_only} {sent:?}");
            }
        }
    };
    for main_only in [false, true] {
        let config = serde_json::json!({ "workspacesOnlyOnPrimary": main_only });
        crate::state::with_test_layout(config, || {
            for sent in [None, Some("before"), Some("after")] {
                play(main_only, sent);
            }
        });
    }
}

/// The user gives the other screen, where every window floats, a layout that tiles. A workspace
/// is hidden at that time, and the monitor sleeps before it opens: its window is a tile then.
#[test]
fn a_hidden_window_follows_the_mode_its_screen_got_meanwhile() {
    let mode = |mode: &str| serde_json::json!({ "outputs": { "DP-2": mode } });
    let (mut desk, w) = crate::state::with_test_layout(mode("floating"), || {
        let mut desk = Desk::new("mixed");
        desk.point((1500.0, 400.0));
        let (slot, w) = desk.open();
        desk.draw(slot);
        assert_eq!(desk.screen(&w).as_deref(), Some("DP-2"));
        desk.state().activate_workspace(1);
        (desk, w)
    });
    crate::state::with_test_layout(mode("mixed"), || {
        let side = desk.screen_goes("DP-2", Some("DP-1"));
        desk.state().space.map_output(&side, (1280, 0));
        desk.state().return_away();
        desk.state().arrange_all();
        desk.state().activate_workspace(0);
        let id = window_state(&w).unwrap().id;
        let there = desk.state().workspaces[0].layout("DP-2").unwrap();
        assert!(there.tracks(id) && !there.floats(id));
    });
}

/// The windows of a monitor that sleeps go to one where every window floats. The tiles the
/// user saw there are tiles again once their monitor is back, also on a hidden workspace, and
/// when the monitor sleeps again before that workspace opens. `sent`: another window is sent
/// there before that.
#[test]
fn hidden_tiles_come_back_from_a_screen_that_floats() {
    let play = |times: usize, sent: bool| {
        let mut desk = Desk::new("mixed");
        let id = ("ACM", "Third", "SERIAL");
        let (size, scale, at) = ((2600, 1000), Scale::Integer(1), (2560, 0));
        plug(desk.state(), "DP-4", id, size, Transform::Normal, scale, at);
        desk.state().arrange_all();
        let windows = [desk.open(), desk.open()];
        for (slot, _) in &windows {
            desk.draw(*slot);
        }
        let seen = |desk: &Desk| {
            let layouts = &desk.data.state.workspaces[0].layouts;
            windows.clone().map(|(slot, w)| {
                let id = window_state(&w).unwrap().id;
                let held = layouts.iter().filter(|(_, l)| l.tracks(id));
                let held: Vec<_> = held.map(|(on, l)| (on.clone(), l.floats(id))).collect();
                (desk.at(&w), desk.app.sizes[&slot], held)
            })
        };
        let before = seen(&desk);
        assert_eq!(before[1].2, [("DP-1".to_string(), false)]);

        let main = desk.screen_goes("DP-1", Some("DP-2"));
        for (i, (_, w)) in windows.iter().enumerate() {
            assert_eq!(desk.screen(w).as_deref(), Some("DP-4"));
            assert_eq!(seen(&desk)[i].2, []);
        }
        desk.state().activate_workspace(1);
        desk.screen_returns(&main);
        for _ in 1..times {
            desk.screen_goes("DP-1", Some("DP-2"));
            desk.screen_returns(&main);
        }
        if sent {
            desk.point((600.0, 400.0));
            let (slot, w) = desk.open();
            desk.draw(slot);
            desk.state().move_window_to_workspace(&w, 0);
        }
        desk.state().activate_workspace(0);
        desk.pump();
        let after = seen(&desk);
        if sent {
            let held = |all: [(_, _, Vec<(String, bool)>); 2]| all.map(|(.., held)| held);
            assert_eq!(held(after), held(before), "slept {times} times");
        } else {
            assert_eq!(after, before, "slept {times} times");
        }
    };
    let config = serde_json::json!({ "outputs": { "DP-4": "floating" } });
    crate::state::with_test_layout(config, || {
        for times in [1, 2] {
            play(times, false);
            play(times, true);
        }
    });
}

/// The main monitor sleeps twice. The user looks at a workspace on the screen that stands in,
/// which is half as wide and has a third one on its right, and hides it again. In between, the
/// tiles got the size of the main monitor back, and their apps have not drawn it.
/// `opens`: the user looks at them the second time too. `sent`: how often the monitor went
/// when another window is sent to their workspace.
#[test]
fn hidden_tiles_come_back_from_a_monitor_that_slept_twice() {
    let play = |mode: &str, opens: bool, sent: Option<usize>| {
        let main_only = crate::state::layout_config().workspaces_only_on_primary;
        let case = format!("{mode}, main only {main_only}, opens {opens}, sent {sent:?}");
        let mut desk = Desk::new(mode);
        let narrow = smithay::output::Mode {
            size: (640, 800).into(),
            refresh: 60_000,
        };
        let side = desk.side.clone();
        side.change_current_state(Some(narrow), None, None, None);
        smithay::desktop::layer_map_for_output(&side).arrange();
        let id = ("ACM", "Third", "SERIAL");
        let (size, scale, at) = ((640, 700), Scale::Integer(1), (1920, 0));
        plug(desk.state(), "DP-4", id, size, Transform::Normal, scale, at);
        desk.state().arrange_all();
        let windows = [desk.open(), desk.open()];
        let seen = |desk: &Desk| {
            let layouts = &desk.data.state.workspaces[0].layouts;
            windows.clone().map(|(slot, w)| {
                let id = window_state(&w).unwrap().id;
                let held = layouts.iter().filter(|(_, l)| l.tracks(id));
                let held: Vec<_> = held.map(|(on, l)| (on.clone(), l.floats(id))).collect();
                (desk.at(&w), desk.app.sizes[&slot], held)
            })
        };
        let draw = |desk: &mut Desk| {
            for (slot, _) in &windows {
                desk.draw(*slot);
            }
        };
        let send = |desk: &mut Desk, on: (f64, f64)| {
            desk.point(on);
            let (slot, w) = desk.open();
            desk.draw(slot);
            desk.state().move_window_to_workspace(&w, 0);
        };
        let held = |all: &[(_, _, Vec<(String, bool)>); 2]| all.clone().map(|(.., held)| held);
        draw(&mut desk);
        let before = seen(&desk);
        let main = desk.screen_goes("DP-1", Some("DP-2"));
        draw(&mut desk);
        let first = seen(&desk);
        assert_eq!(held(&first), [(); 2].map(|_| [("DP-2".to_string(), false)]));
        desk.state().activate_workspace(1);
        desk.screen_returns(&main);
        if sent == Some(1) {
            send(&mut desk, (600.0, 400.0));
        }

        desk.screen_goes("DP-1", Some("DP-2"));
        if sent == Some(2) {
            send(&mut desk, (1600.0, 400.0));
        }
        if opens {
            desk.state().activate_workspace(0);
            desk.pump();
            if sent.is_some() {
                assert_eq!(held(&seen(&desk)), held(&first), "{case}");
            } else {
                assert_eq!(seen(&desk), first, "{case}");
            }
            draw(&mut desk);
            desk.state().activate_workspace(1);
        }
        desk.screen_returns(&main);
        desk.state().activate_workspace(0);
        desk.pump();
        if sent.is_some() {
            assert_eq!(held(&seen(&desk)), held(&before), "{case}, back");
        } else {
            assert_eq!(seen(&desk), before, "{case}, back");
        }
    };
    for main_only in [false, true] {
        let config = serde_json::json!({ "workspacesOnlyOnPrimary": main_only });
        crate::state::with_test_layout(config, || {
            for mode in ["mixed", "tiled"] {
                for sent in [None, Some(1), Some(2)] {
                    play(mode, true, sent);
                    play(mode, false, sent);
                }
            }
        });
    }
}

/// While the main monitor sleeps, a window of the other screen hangs far over the edge where
/// that monitor was. The layout there keeps it when the hidden windows go back, so it is never
/// in two layouts.
#[test]
fn a_hidden_window_is_in_one_layout() {
    let mut desk = Desk::new("mixed");
    let (slot, _) = desk.open();
    desk.draw(slot);
    desk.point((1500.0, 400.0));
    let (slot, own) = desk.open();
    desk.draw(slot);
    desk.focus(&own);
    desk.state().toggle_focused_window_float();
    desk.ask(&own, (400, 300));
    desk.draw(slot);

    let main = desk.screen_goes("DP-1", None);
    desk.state()
        .space
        .map_element(own.clone(), (900, 200), false);
    desk.state().activate_workspace(1);
    desk.screen_returns(&main);
    let id = window_state(&own).unwrap().id;
    let layouts = &desk.state().workspaces[0].layouts;
    let held = layouts.iter().filter(|(_, l)| l.tracks(id));
    assert_eq!(
        held.map(|(on, _)| on.as_str()).collect::<Vec<_>>(),
        ["DP-2"]
    );
}

/// Only the main screen has workspaces. Windows are back on it, hidden, and the user makes the
/// other screen the main one: they stay on theirs and come into view, each as the tile or
/// float it is.
#[test]
fn hidden_windows_of_a_screen_that_is_no_main_one_any_more_are_what_they_were() {
    main_screen_only(|| {
        let mut desk = Desk::new("mixed");
        let windows = [desk.open(), desk.open()];
        for (slot, _) in &windows {
            desk.draw(*slot);
        }
        desk.focus(&windows[1].1);
        desk.state().toggle_focused_window_float();
        let main = desk.screen_goes("DP-1", Some("DP-2"));
        desk.state().activate_workspace(1);
        let kind = LayoutKind::from_mode("mixed").unwrap();
        desk.state().set_workspace_layout(1, kind);
        desk.screen_returns(&main);
        assert!(windows.iter().all(|(_, w)| desk.at(w).is_none()));

        desk.state().displays.primary = Some("DP-2".into());
        desk.state().arrange_all();
        for (i, (_, w)) in windows.iter().enumerate() {
            let id = window_state(w).unwrap().id;
            let state = desk.state();
            let layouts = &state.workspaces[state.active_workspace].layouts;
            let held = layouts.iter().filter(|(_, l)| l.tracks(id));
            let held: Vec<_> = held.map(|(on, l)| (on.as_str(), l.floats(id))).collect();
            assert_eq!(held, [("DP-1", i == 1)], "window {i}");
        }
    });
}

/// Only the main screen has workspaces. A window of a hidden one leaves fullscreen in place, on
/// the right of its screen, and its app has not drawn the old size yet. The user makes the
/// other screen the main one, fetches the window, or minimises it and brings it back: it comes
/// into view, in the layout of the screen it is on.
#[test]
fn a_hidden_window_joins_the_layout_of_its_own_screen() {
    for way in ["the other screen is the main one", "fetched", "minimised"] {
        a_hidden_window_comes_into_view(way);
    }
}

fn a_hidden_window_comes_into_view(way: &str) {
    let config = serde_json::json!({
        "workspacesOnlyOnPrimary": true,
        "fullscreenToNewWorkspace": false,
    });
    crate::state::with_test_layout(config, || {
        let mut desk = Desk::new("mixed");
        let kind = LayoutKind::from_mode("mixed").unwrap();
        let (slot, w) = desk.open();
        desk.draw(slot);
        desk.focus(&w);
        desk.state().toggle_focused_window_float();
        desk.ask(&w, (400, 300));
        desk.draw(slot);
        desk.state().space.map_element(w.clone(), (700, 250), false);
        desk.state().arrange_all();
        desk.windows[slot].2.set_fullscreen(None);
        desk.pump();
        desk.draw(slot);
        desk.state().activate_workspace(1);
        desk.state().set_workspace_layout(1, kind);
        desk.windows[slot].2.unset_fullscreen();
        desk.pump();
        assert!(desk.at(&w).is_none());

        let id = window_state(&w).unwrap().id;
        let state = desk.state();
        match way {
            "fetched" => state.move_window_to_workspace(&w, 1),
            "minimised" => {
                state.set_window_state_by_id(id as u32, "minimized", true);
                assert_eq!(state.minimized.len(), 1);
                assert!(state.restore_window_by_id(id as u32));
            }
            _ => state.displays.primary = Some("DP-2".into()),
        }
        state.arrange_all();
        assert!(desk.at(&w).is_some(), "{way}");
        let state = desk.state();
        let layouts = &state.workspaces[state.active_workspace].layouts;
        let held = layouts.iter().filter(|(_, l)| l.tracks(id));
        let held: Vec<_> = held.map(|(on, l)| (on.as_str(), l.floats(id))).collect();
        // The window rules place a window that is fetched, so it is a tile there.
        assert_eq!(held, [("DP-1", way != "fetched")], "{way}");
    });
}

/// Only the main screen has workspaces. The user sends a window of the other screen to a
/// hidden one, which opens right after. That screen keeps the window, and its layout has it.
/// `was_away`: it was a tile there once, on a monitor that slept, and does not become one again.
#[test]
fn a_window_sent_from_the_other_screen_stays_in_its_layout() {
    for (floats, was_away) in [(false, false), (true, false), (true, true)] {
        main_screen_only(|| {
            let mut desk = Desk::new("mixed");
            for i in [0, 1] {
                desk.state().activate_workspace(i);
                let kind = LayoutKind::from_mode("mixed").unwrap();
                desk.state().set_workspace_layout(i as usize, kind);
                desk.open();
            }
            if !was_away {
                desk.state().activate_workspace(0);
                desk.point((1500.0, 400.0));
                desk.open();
            }
            let (slot, w) = desk.open();
            desk.draw(slot);
            if was_away {
                desk.state().activate_workspace(0);
                let main = desk.screen_goes("DP-1", None);
                desk.screen_returns(&main);
                desk.state().move_window_to_workspace(&w, 0);
                desk.state().end_drag_tile(&w, (1500.0, 400.0).into());
                desk.state().arrange_all();
                desk.draw(slot);
                assert_eq!(desk.screen(&w).as_deref(), Some("DP-2"));
            }
            if was_away {
                desk.focus(&w);
                desk.state().toggle_focused_window_float();
                desk.draw(slot);
            } else if floats {
                // The user dropped it there from a screen where every window floats.
                desk.state().forget_window_everywhere(&w);
                desk.state()
                    .hand_window_to_output_as(&w, "DP-2", Some(true));
                desk.state().arrange_all();
            }
            let id = window_state(&w).unwrap().id;
            desk.state().move_window_to_workspace(&w, 1);
            desk.state().activate_workspace(1);
            assert_eq!(desk.state().active_workspace, 1);
            let layouts = &desk.state().workspaces[1].layouts;
            let held = layouts.iter().filter(|(_, l)| l.tracks(id));
            let held: Vec<_> = held.map(|(on, l)| (on.as_str(), l.floats(id))).collect();
            assert_eq!(held, [("DP-2", floats)]);
            assert_eq!(desk.screen(&w).as_deref(), Some("DP-2"));
        });
    }
}

/// Only the main screen has workspaces. A wide tile goes to a narrow screen beside it, and the
/// user switches before its app has drawn: it stays on that screen.
#[test]
fn a_wide_tile_stays_on_the_narrow_screen_it_was_sent_to() {
    for mode in ["mixed", "smeary"] {
        let config = serde_json::json!({
            "workspacesOnlyOnPrimary": true,
            "outputs": { "DP-2": mode },
        });
        crate::state::with_test_layout(config, || {
            let mut desk = Desk::new("mixed");
            let narrow = smithay::output::Mode {
                size: (600, 1200).into(),
                refresh: 60_000,
            };
            let side = desk.side.clone();
            side.change_current_state(Some(narrow), None, None, None);
            smithay::desktop::layer_map_for_output(&side).arrange();
            let (slot, w) = desk.open();
            desk.draw(slot);
            desk.state().end_drag_tile(&w, (1500.0, 400.0).into());
            desk.state().arrange_all();
            desk.pump();
            assert!(desk.app.sizes[&slot].0 < 600, "{mode}");
            let there = desk.at(&w);
            desk.state().activate_workspace(1);
            assert_eq!(desk.at(&w), there, "{mode}");
        });
    }
}

/// A window leaves fullscreen, and its app takes note of the old size without drawing it yet.
/// The window goes to a larger screen and is maximised there: it still gets that size back.
#[test]
fn a_window_on_its_way_to_another_screen_keeps_the_size_it_was_given() {
    let mut desk = Desk::new("mixed");
    let wide = smithay::output::Mode {
        size: (2600, 1000).into(),
        refresh: 60_000,
    };
    let side = desk.side.clone();
    side.change_current_state(Some(wide), None, None, None);
    smithay::desktop::layer_map_for_output(&side).arrange();
    let (slot, w) = desk.open();
    desk.draw(slot);
    desk.focus(&w);
    desk.state().toggle_focused_window_float();
    desk.ask(&w, (500, 400));
    desk.draw(slot);
    desk.windows[slot].2.set_fullscreen(None);
    desk.pump();
    desk.draw(slot);
    desk.windows[slot].2.unset_fullscreen();
    desk.pump();
    desk.windows[slot].0.commit();
    desk.pump();
    assert_eq!(w.geometry().size, (1280, 800).into());
    assert_eq!(desk.app.sizes[&slot], (500, 400));

    assert!(desk.state().hand_window_to_output(&w, "DP-2"));
    desk.state().arrange_all();
    desk.windows[slot].2.set_maximized();
    desk.pump();
    desk.draw(slot);
    assert_eq!(desk.screen(&w).as_deref(), Some("DP-2"));
    desk.windows[slot].2.unset_maximized();
    desk.pump();
    assert_eq!(desk.app.sizes[&slot], (500, 400));
}

/// A window in the right half goes fullscreen, or is maximised, on a workspace of its own
/// and comes back. Until its app has drawn, it is still as large as the screen, and its
/// middle lies over the next one. `there`: the user already looks at its old workspace, and
/// the app of the window drew before that or after.
#[test]
fn a_window_on_the_right_comes_back_from_fullscreen_as_it_was() {
    let play = |mode: &str, floats: bool, there: Option<&str>, maximised: bool| {
        let case = format!("{mode}, floats {floats}, there {there:?}, maximised {maximised}");
        let mut desk = Desk::new(mode);
        let (_, other) = desk.open();
        let (slot, w) = desk.open();
        desk.draw(0);
        desk.draw(slot);
        let id = window_state(&w).unwrap().id;
        if floats {
            desk.focus(&w);
            desk.state().toggle_focused_window_float();
            desk.ask(&w, (400, 300));
            desk.draw(slot);
            desk.state().space.map_element(w.clone(), (700, 100), false);
            desk.state().arrange_all();
        }
        let seen = |desk: &Desk| {
            let state = &desk.data.state;
            let layouts = &state.workspaces[state.active_workspace].layouts;
            let held = layouts.iter().filter(|(_, l)| l.tracks(id));
            let held: Vec<_> = held.map(|(on, l)| (on.clone(), l.floats(id))).collect();
            (desk.at(&w), desk.app.sizes[&slot], held)
        };
        let before = seen(&desk);
        assert!(before.0.unwrap().x >= 640, "{case}: {before:?}");
        if !matches!(mode, "floating" | "chill") {
            assert_eq!(before.2, [("DP-1".to_string(), floats)], "{case}");
        }

        let top = desk.windows[slot].2.clone();
        if maximised {
            top.set_maximized();
        } else {
            top.set_fullscreen(None);
        }
        desk.pump();
        if there != Some("drew after") {
            desk.draw(slot);
            assert!(w.geometry().size.w > 1200, "{case}");
        }
        // A window that floats is maximised in place, unless the user wants it otherwise.
        let own =
            crate::state::layout_config().maximize == crate::state::MaximizeMode::OwnWorkspace;
        let away = desk.state().fullscreen_origins.len();
        assert_eq!(away, usize::from(!(maximised && floats) || own), "{case}");
        if there.is_some() {
            desk.state().activate_workspace(0);
            desk.pump();
            desk.draw(slot);
        }
        if maximised {
            top.unset_maximized();
        } else {
            top.unset_fullscreen();
        }
        desk.pump();
        // Chill gives it a place in the group like a new window then.
        let placed_again = mode == "chill" && there.is_some() && away == 1;
        if !placed_again {
            assert_eq!(seen(&desk), before, "{case}, right away");
        }
        desk.draw(slot);
        desk.state().arrange_all();
        desk.pump();
        if placed_again {
            assert_eq!(desk.screen(&w).as_deref(), Some("DP-1"), "{case}");
            assert_eq!(desk.app.sizes[&slot], before.1, "{case}");
            let space = &desk.state().space;
            let [a, b] = [&other, &w].map(|w| space.element_geometry(w).unwrap());
            assert!(!a.overlaps(b), "{case}: {a:?} {b:?}");
        } else {
            assert_eq!(seen(&desk), before, "{case}");
        }
    };
    for (mode, floats) in [
        ("mixed", false),
        ("mixed", true),
        ("smeary", false),
        ("smeary", true),
        ("tiled", false),
        ("floating", true),
        ("chill", true),
    ] {
        for there in [None, Some("drew before"), Some("drew after")] {
            play(mode, floats, there, false);
            play(mode, floats, there, true);
            main_screen_only(|| {
                play(mode, floats, there, false);
                play(mode, floats, there, true);
            });
        }
    }
}

/// A tile whose workspace got a floating layout while it was fullscreen floats there, at
/// its old place.
#[test]
fn a_tile_comes_back_from_fullscreen_to_a_workspace_that_floats_now() {
    let mut desk = Desk::new("mixed");
    desk.open();
    let (slot, w) = desk.open();
    desk.draw(0);
    desk.draw(slot);
    let before = (desk.at(&w), desk.app.sizes[&slot]);

    desk.windows[slot].2.set_fullscreen(None);
    desk.pump();
    desk.draw(slot);
    desk.state().activate_workspace(0);
    desk.state().set_workspace_layout(0, LayoutKind::Floating);
    desk.windows[slot].2.unset_fullscreen();
    desk.pump();
    desk.draw(slot);
    desk.state().arrange_all();
    assert_eq!((desk.at(&w), desk.app.sizes[&slot]), before);
    let mark = window_state(&w).unwrap().placement;
    assert!(matches!(mark, crate::layout::Placement::Floating));
}

/// The app of a window has not drawn the size it was asked for last when the monitor sleeps,
/// or a smaller one, as a terminal does. Or it was fullscreen, and the app has no picture of
/// its old size yet. Nobody opens its workspace meanwhile. It is still asked for that size
/// afterwards, also when the user made one tile wider than the other.
#[test]
fn a_hidden_window_keeps_the_size_it_was_asked_for() {
    let play = |mode: &str, app: &str| {
        let case = format!("{mode}, {app}");
        let mut desk = Desk::new(mode);
        let (first, w) = desk.open();
        desk.draw(first);
        let (second, _) = desk.open();
        desk.draw(second);
        if mode == "floating" {
            desk.ask(&w, (500, 400));
        } else {
            let state = desk.state();
            let action = state.with_layout_on("DP-1", |layout, space, area| {
                layout.pointer_action(space, area, (640.0, 400.0).into())
            });
            let PointerAction::ResizeGutter { gutter } = action else {
                panic!("{case}: nothing between the tiles");
            };
            state.resize_active_gutter(&gutter, "DP-1", 0.2);
            state.flush_gutter_resize();
            desk.pump();
        }
        let asked = desk.app.sizes[&first];
        if app == "drew a smaller one" {
            desk.draw_as(first, (asked.0 - 5, asked.1 - 9));
        }
        let drawn = w.geometry().size;
        assert_ne!(asked, (drawn.w, drawn.h), "{case}");
        desk.state().activate_workspace(1);
        if app == "was fullscreen" {
            let (surface, _, top) = desk.windows[first].clone();
            top.set_fullscreen(None);
            desk.pump();
            desk.draw(first);
            top.unset_fullscreen();
            desk.pump();
            surface.commit();
            desk.pump();
        }
        let main = desk.screen_goes("DP-1", Some("DP-2"));
        desk.screen_returns(&main);
        desk.state().activate_workspace(0);
        desk.pump();
        assert_eq!(desk.app.sizes[&first], asked, "{case}");
    };
    for app in ["has not drawn it", "drew a smaller one", "was fullscreen"] {
        play("mixed", app);
        play("tiled", app);
        // A window that floats keeps the size its app chose.
        if app != "drew a smaller one" {
            play("floating", app);
        }
    }
}

/// An app gives its window another size than the one it was asked for last. The window goes
/// to the other screen, which asks for none. It has the size its app chose after it was
/// fullscreen there, and after that screen slept.
#[test]
fn a_window_on_another_screen_keeps_the_size_its_app_chose() {
    for sleeps in [false, true] {
        let mut desk = Desk::new("mixed");
        let (slot, w) = desk.open();
        desk.draw(slot);
        desk.focus(&w);
        desk.state().toggle_focused_window_float();
        desk.ask(&w, (500, 400));
        desk.draw(slot);
        desk.draw_as(slot, (500, 600));
        let place = Point::from((1400, 100));
        desk.state().space.map_element(w.clone(), place, false);
        desk.state().arrange_all();
        let id = window_state(&w).unwrap().id;
        let there = desk.state().workspaces[0].layout("DP-2").unwrap();
        assert!(there.tracks(id) && there.floats(id));
        assert_eq!(desk.app.sizes[&slot], (500, 400));
        if sleeps {
            let side = desk.screen_goes("DP-2", Some("DP-1"));
            assert_eq!(desk.screen(&w).as_deref(), Some("DP-1"));
            desk.state().space.map_output(&side, (1280, 0));
            desk.state().return_away();
            desk.state().arrange_all();
        } else {
            desk.windows[slot].2.set_fullscreen(None);
            desk.pump();
            desk.draw(slot);
            desk.windows[slot].2.unset_fullscreen();
        }
        desk.pump();
        assert_eq!(desk.at(&w), Some(place), "sleeps {sleeps}");
        assert_eq!(desk.app.sizes[&slot], (500, 600), "sleeps {sleeps}");
    }
}

/// A tile is hidden again when it leaves a screen more than twice as wide. Until its app has
/// drawn, its middle lies over that screen. It is on its own screen all the same, and stays
/// hidden.
#[test]
fn a_hidden_tile_is_on_the_screen_it_came_back_to() {
    for draws in [false, true] {
        main_screen_only(|| {
            let mut desk = Desk::new("mixed");
            let wide = smithay::output::Mode {
                size: (2600, 800).into(),
                refresh: 60_000,
            };
            let side = desk.side.clone();
            side.change_current_state(Some(wide), None, None, None);
            smithay::desktop::layer_map_for_output(&side).arrange();
            let (slot, w) = desk.open();
            desk.draw(slot);
            let main = desk.screen_goes("DP-1", None);
            desk.draw(slot);
            assert!(w.geometry().size.w > 2560);
            desk.state().activate_workspace(1);
            desk.screen_returns(&main);
            if draws {
                desk.draw(slot);
            }
            desk.state().arrange_all();
            assert_eq!(desk.at(&w), None, "draws {draws}");
            assert_eq!(desk.state().reconcile_exempt.is_empty(), draws);
            desk.windows[slot].2.set_fullscreen(None);
            desk.pump();
            assert_eq!(desk.app.sizes[&slot], (1280, 800), "draws {draws}");
        });
    }
}

/// The app of a hidden window wants to fill the screen, and maybe does not any more before
/// the user is back. It gets the size of the screen it is on, stays hidden until its
/// workspace is shown, and has its old place afterwards, and the size it was asked for last.
/// One window lies in the right half, the other hangs over the edge to the screen on its left.
#[test]
fn a_hidden_window_fills_the_screen_it_is_on() {
    let play = |main: &str, at: (i32, i32), maximised: bool, back: &str| {
        let case = format!("{main}, maximised {maximised}, {back}");
        let mut desk = Desk::new("floating");
        desk.state().displays.primary = Some(main.to_string());
        desk.state().arrange_all();
        desk.point((at.0 as f64 + 100.0, 400.0));
        let (slot, w) = desk.open();
        desk.draw(slot);
        desk.ask(&w, (400, 300));
        desk.state().space.map_element(w.clone(), at, false);
        assert_eq!(desk.screen(&w).as_deref(), Some(main), "{case}");
        desk.state().activate_workspace(1);
        let screen = desk.state().space.outputs().find(|o| o.name() == main);
        let screen = screen.cloned().unwrap();
        let mut fills = desk.state().space.output_geometry(&screen).unwrap();
        let top = desk.windows[slot].2.clone();
        if maximised {
            top.set_maximized();
            fills = desk.state().maximize_area_for(main);
        } else {
            top.set_fullscreen(None);
        }
        desk.pump();
        assert_eq!(
            desk.app.sizes[&slot],
            (fills.size.w, fills.size.h),
            "{case}"
        );
        desk.state().arrange_all();
        assert_eq!(desk.at(&w), None, "{case}");
        let there = if back == "stays" {
            fills
        } else {
            if back == "back after a look" {
                desk.state().activate_workspace(0);
                desk.pump();
            }
            desk.draw(slot);
            desk.state().activate_workspace(1);
            // The second time before the app has drawn, which has taken note of the size.
            for twice in [false, true] {
                match (twice, maximised) {
                    (false, _) => {}
                    (true, true) => top.set_maximized(),
                    (true, false) => top.set_fullscreen(None),
                }
                desk.pump();
                if maximised {
                    top.unset_maximized();
                } else {
                    top.unset_fullscreen();
                }
                desk.pump();
                desk.windows[slot].0.commit();
                desk.pump();
                desk.state().arrange_all();
                assert_eq!(desk.at(&w), None, "{case}, twice {twice}");
            }
            Rectangle::new(at.into(), (400, 300).into())
        };
        desk.state().activate_workspace(0);
        desk.pump();
        desk.draw(slot);
        desk.state().arrange_all();
        let found = desk.data.state.space.element_geometry(&w);
        assert_eq!(found, Some(there), "{case}");
    };
    for (main, at) in [("DP-1", (800, 100)), ("DP-2", (1200, 100))] {
        for back in ["stays", "back while hidden", "back after a look"] {
            for maximised in [false, true] {
                play(main, at, maximised, back);
                main_screen_only(|| play(main, at, maximised, back));
            }
        }
    }
}

/// A window is both fullscreen and maximised for a while. In whichever order its app asked
/// for that and ends it, it is back at its place afterwards, also on a hidden workspace.
#[test]
fn a_window_that_fills_the_screen_in_two_ways_has_its_old_place() {
    let play = |mode: &str, hidden: bool, begin: [bool; 2], end: [bool; 2]| {
        let case = format!("{mode}, hidden {hidden}, maximised {begin:?}, {end:?}");
        let mut desk = Desk::new(mode);
        desk.open();
        let (slot, w) = desk.open();
        desk.draw(0);
        if mode == "floating" {
            desk.ask(&w, (400, 300));
            desk.state().space.map_element(w.clone(), (800, 100), false);
        }
        desk.draw(slot);
        let before = (desk.at(&w), desk.app.sizes[&slot]);
        if hidden {
            desk.state().activate_workspace(1);
        }
        let top = desk.windows[slot].2.clone();
        for maximised in begin {
            if maximised {
                top.set_maximized();
            } else {
                top.set_fullscreen(None);
            }
            desk.pump();
        }
        for (i, maximised) in end.into_iter().enumerate() {
            if maximised {
                top.unset_maximized();
            } else {
                top.unset_fullscreen();
            }
            desk.pump();
            // It still is the other one. A tile that others are beside is not maximised, and
            // a hidden window is asked for the whole screen again when it is shown.
            if i == 0 && mode == "floating" && !(hidden && maximised) {
                let area = desk.state().maximize_area_for("DP-1").size;
                let size = if maximised {
                    (1280, 800)
                } else {
                    (area.w, area.h)
                };
                assert_eq!(desk.app.sizes[&slot], size, "{case}");
            }
        }
        if hidden {
            desk.state().activate_workspace(0);
            desk.pump();
        }
        desk.draw(slot);
        desk.state().arrange_all();
        assert_eq!((desk.at(&w), desk.app.sizes[&slot]), before, "{case}");
    };
    let gap = serde_json::json!({ "maximizeGap": true });
    crate::state::with_test_layout(gap, || {
        for mode in ["floating", "mixed"] {
            for hidden in [false, true] {
                for begin in [[false, true], [true, false]] {
                    for end in [[false, true], [true, false]] {
                        play(mode, hidden, begin, end);
                    }
                }
            }
        }
    });
}

/// An app leaves fullscreen while its window is minimised. The place from before that means
/// nothing any more once the user has moved the window: it is maximised and back twice.
#[test]
fn a_window_that_left_fullscreen_while_minimised_forgets_its_old_place() {
    for own_workspace in [false, true] {
        let config = serde_json::json!({ "fullscreenToNewWorkspace": own_workspace });
        crate::state::with_test_layout(config, || {
            let mut desk = Desk::new("floating");
            let (slot, w) = desk.open();
            desk.draw(slot);
            let top = desk.windows[slot].2.clone();
            top.set_fullscreen(None);
            desk.pump();
            desk.draw(slot);
            assert!(desk.state().minimize_window(&w));
            top.unset_fullscreen();
            desk.pump();
            let id = window_state(&w).unwrap().id as u32;
            assert!(desk.state().restore_window_by_id(id));
            desk.pump();

            desk.ask(&w, (400, 300));
            desk.draw(slot);
            let place = Point::from((100, 200));
            desk.state().space.map_element(w.clone(), place, false);
            desk.state().arrange_all();
            for time in 1..=2 {
                top.set_maximized();
                desk.pump();
                desk.draw(slot);
                top.unset_maximized();
                desk.pump();
                desk.draw(slot);
                let back = (desk.at(&w), desk.app.sizes[&slot]);
                let case = format!("own workspace {own_workspace}, time {time}");
                assert_eq!(back, (Some(place), (400, 300)), "{case}");
            }
        });
    }
}

/// The main monitor goes to sleep, and a hidden workspace has a maximised window. That is
/// still as large as this monitor, so on a smaller screen its middle lies over the next one.
/// It stays hidden all the same, and fills the screen it is on when it asks for that.
/// `ends`: its app gives that up before the monitor sleeps, and does not draw the old size yet.
#[test]
fn a_hidden_maximised_window_stays_hidden_on_a_smaller_screen() {
    let play = |ends: bool| {
        // From left to right: DP-1, DP-4 and the wide DP-2, which is the main screen.
        let mut desk = Desk::new("floating");
        let side = desk.side.clone();
        let wide = smithay::output::Mode {
            size: (2600, 800).into(),
            refresh: 60_000,
        };
        side.change_current_state(Some(wide), None, None, Some((2560, 0).into()));
        desk.state().space.map_output(&side, (2560, 0));
        smithay::desktop::layer_map_for_output(&side).arrange();
        let id = ("ACM", "Third", "SERIAL");
        let (scale, at) = (Scale::Integer(1), (1280, 0));
        let size = (1280, 700);
        plug(desk.state(), "DP-4", id, size, Transform::Normal, scale, at);
        desk.state().displays.primary = Some("DP-2".into());
        desk.state().arrange_all();
        desk.point((3800.0, 400.0));
        let (slot, w) = desk.open();
        desk.draw(slot);
        let plain = (desk.at(&w), (300, 200));
        desk.windows[slot].2.set_maximized();
        desk.pump();
        desk.draw(slot);
        let maximised = (desk.at(&w), desk.app.sizes[&slot]);
        assert_eq!(maximised, (Some((2560, 0).into()), (2600, 800)));

        desk.state().activate_workspace(1);
        if ends {
            desk.windows[slot].2.unset_maximized();
            desk.pump();
        }
        let before = if ends { plain } else { maximised };
        let main = desk.screen_goes("DP-2", Some("DP-1"));
        desk.state().arrange_all();
        assert_eq!(desk.at(&w), None);
        desk.windows[slot].2.set_fullscreen(None);
        desk.pump();
        assert_eq!((desk.at(&w), desk.app.sizes[&slot]), (None, (1280, 800)));
        desk.windows[slot].2.unset_fullscreen();
        desk.pump();
        desk.screen_returns(&main);
        desk.state().activate_workspace(0);
        desk.draw(slot);
        assert_eq!((desk.at(&w), desk.app.sizes[&slot]), before);
    };
    let main_only = serde_json::json!({ "workspacesOnlyOnPrimary": true });
    crate::state::with_test_layout(main_only, || {
        play(false);
        play(true);
    });
}

/// A window is maximised when its workspace gets the scrolling layout, and is a tile there. It
/// still is one when its monitor slept meanwhile and came back while the workspace was hidden.
#[test]
fn a_maximised_window_is_still_a_tile_after_its_monitor_slept() {
    let mut desk = Desk::new("floating");
    let (slot, w) = desk.open();
    desk.draw(slot);
    desk.windows[slot].2.set_maximized();
    desk.pump();
    desk.draw(slot);
    let kind = LayoutKind::from_mode("smeary").unwrap();
    desk.state().set_workspace_layout(0, kind);
    let id = window_state(&w).unwrap().id;
    let tile = |desk: &mut Desk| {
        let layouts = &desk.state().workspaces[0].layouts;
        layouts.get("DP-1").map(|l| (l.tracks(id), l.floats(id)))
    };
    assert_eq!(tile(&mut desk), Some((true, false)));

    let main = desk.screen_goes("DP-1", None);
    desk.state().activate_workspace(1);
    desk.screen_returns(&main);
    desk.state().activate_workspace(0);
    assert_eq!(tile(&mut desk), Some((true, false)));
}

/// A maximised window of a monitor that sleeps is a tile beside the window of the next one.
/// It is maximised again when its monitor is back, also when its workspace is hidden then, and
/// goes to its tile when the user ends that.
#[test]
fn a_maximised_window_that_had_company_meanwhile_is_maximised_again() {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
    for (mode, hidden) in [
        ("tiled", false),
        ("tiled", true),
        ("mixed", false),
        ("mixed", true),
        ("smeary", false),
        ("smeary", true),
    ] {
        let case = format!("{mode}, hidden: {hidden}");
        let mut desk = Desk::new(mode);
        let (slot, w) = desk.open();
        desk.draw(slot);
        let tile = desk.app.sizes[&slot];
        desk.windows[slot].2.set_maximized();
        desk.pump();
        desk.draw(slot);
        desk.point((1900.0, 400.0));
        let (beside, _) = desk.open();
        desk.draw(beside);
        let look = |desk: &mut Desk| {
            while desk.state().layout_anim_active() {
                desk.state().arrange_all();
                std::thread::sleep(Duration::from_millis(10));
            }
            desk.state().arrange_all();
            desk.pump();
            let top = w.toplevel().unwrap();
            let max = top.with_pending_state(|s| s.states.contains(State::Maximized));
            (desk.screen(&w), max, desk.app.sizes[&slot], desk.at(&w))
        };
        let full = desk.state().maximize_area_for("DP-1");
        let on = |name: &str| Some(name.to_string());
        let size = (full.size.w, full.size.h);
        let maximised = (on("DP-1"), true, size, Some(full.loc));
        assert_eq!(look(&mut desk), maximised, "{case}");

        let main = desk.screen_goes("DP-1", None);
        desk.draw(slot);
        let (screen, max, size, at) = look(&mut desk);
        assert_eq!((screen, max), (on("DP-2"), false), "{case}: {at:?}");
        assert!(size.0 < full.size.w, "{case}: {size:?}");
        if hidden {
            desk.state().activate_workspace(1);
        }
        desk.screen_returns(&main);
        if hidden {
            desk.state().activate_workspace(0);
        }
        desk.draw(slot);
        assert_eq!(look(&mut desk), maximised, "{case}");

        desk.windows[slot].2.unset_maximized();
        desk.pump();
        let there = (on("DP-1"), false, tile, Some((8, 8).into()));
        assert_eq!(look(&mut desk), there, "{case}");
    }
}

/// Two windows are maximised on a monitor that sleeps, and their workspace gets a tiling
/// layout meanwhile. They come back as two tiles.
#[test]
fn two_maximised_windows_come_back_as_tiles() {
    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
    for (mode, (hidden, draws)) in ["tiled", "mixed", "smeary"]
        .into_iter()
        .flat_map(|mode| [(false, false), (true, false), (true, true)].map(|how| (mode, how)))
    {
        let case = format!("{mode}, hidden: {hidden}, draws there: {draws}");
        let kind = crate::layout::LayoutKind::from_mode(mode).unwrap();
        // Where the two are after `play`, once their layout is at rest.
        let tiles = |play: &dyn Fn(&mut Desk, &[usize])| {
            let mut desk = Desk::new("floating");
            let windows = [desk.open(), desk.open()];
            let slots = windows.each_ref().map(|(slot, _)| *slot);
            play(&mut desk, &slots);
            for _ in 0..2 {
                slots.iter().for_each(|slot| desk.draw(*slot));
                while desk.state().layout_anim_active() {
                    desk.state().arrange_all();
                    std::thread::sleep(Duration::from_millis(10));
                }
                desk.state().arrange_all();
                desk.pump();
            }
            windows.map(|(slot, w)| {
                let top = w.toplevel().unwrap();
                let max = top.with_pending_state(|s| s.states.contains(State::Maximized));
                (desk.screen(&w), max, desk.app.sizes[&slot], desk.at(&w))
            })
        };
        let back = tiles(&|desk, slots| {
            for slot in slots {
                desk.draw(*slot);
                desk.windows[*slot].2.set_maximized();
                desk.pump();
                desk.draw(*slot);
            }
            let main = desk.screen_goes("DP-1", None);
            slots.iter().for_each(|slot| desk.draw(*slot));
            desk.state().set_workspace_layout(0, kind);
            if hidden {
                desk.state().activate_workspace(1);
            }
            desk.screen_returns(&main);
            if draws {
                slots.iter().for_each(|slot| desk.draw(*slot));
            }
            if hidden {
                desk.state().activate_workspace(0);
            }
        });
        let plain = tiles(&|desk, slots| {
            slots.iter().for_each(|slot| desk.draw(*slot));
            desk.state().set_workspace_layout(0, kind);
        });
        assert_eq!(back, plain, "{case}");
        assert_eq!(back[0].0.as_deref(), Some("DP-1"), "{case}");
    }
}

/// A tile's monitor is back before its app has drawn the size for the wider one beside it. It
/// is a tile of its own monitor again.
#[test]
fn a_tile_goes_back_before_its_app_has_drawn() {
    let wide = |output: &Output| {
        let size = (2600, 800).into();
        let mode = smithay::output::Mode {
            size,
            refresh: 60_000,
        };
        output.change_current_state(Some(mode), None, None, None);
        smithay::desktop::layer_map_for_output(output).arrange();
    };
    for (mode, sleeps) in ["tiled", "mixed", "smeary"]
        .into_iter()
        .flat_map(|mode| [(mode, "DP-1"), (mode, "DP-2")])
    {
        let mut desk = Desk::new(mode);
        let side = desk.side.clone();
        if sleeps == "DP-1" {
            wide(&side);
        } else {
            let state = desk.state();
            let main = state.space.outputs().find(|o| o.name() == "DP-1").cloned();
            wide(&main.unwrap());
            side.change_current_state(None, None, None, Some((2600, 0).into()));
            state.space.map_output(&side, (2600, 0));
            desk.point((3000.0, 400.0));
        }
        let (slot, w) = desk.open();
        desk.draw(slot);
        let before = (desk.app.sizes[&slot], desk.at(&w));
        assert_eq!(desk.screen(&w).as_deref(), Some(sleeps), "{mode}");
        let gone = desk.screen_goes(sleeps, None);
        assert_ne!(desk.app.sizes[&slot], before.0, "{mode}, {sleeps}");
        let state = desk.state();
        state.space.map_output(&gone, gone.current_location());
        state.return_away();
        state.arrange_all();
        desk.pump();
        let back = (desk.app.sizes[&slot], desk.at(&w));
        assert_eq!(back, before, "{mode}, {sleeps}");
    }
}

/// A floating window goes to the next screen when its app makes it so wide that its middle
/// lies there.
#[test]
fn a_float_that_grows_over_the_edge_goes_to_the_next_screen() {
    let mut desk = Desk::new("mixed");
    let (slot, w) = desk.open();
    desk.focus(&w);
    desk.state().toggle_focused_window_float();
    desk.ask(&w, (300, 200));
    let state = desk.state();
    state.space.map_element(w.clone(), (1000, 100), false);
    state.arrange_all();
    let id = window_state(&w).unwrap().id;
    let holds = |desk: &mut Desk, name| {
        let layout = desk.state().workspaces[0].layout(name);
        layout.is_some_and(|l| l.tracks(id))
    };
    assert!(holds(&mut desk, "DP-1") && !holds(&mut desk, "DP-2"));
    desk.draw_as(slot, (900, 200));
    desk.state().arrange_all();
    assert!(!holds(&mut desk, "DP-1") && holds(&mut desk, "DP-2"));
}

/// A window that was maximised when its monitor went to sleep, and that the user no longer
/// has maximised since, stays where it is, also when it was fullscreen in between. One that
/// was an ordinary window goes back, also when it was maximised in between.
#[test]
fn a_window_the_user_unmaximised_meanwhile_stays() {
    let in_place = serde_json::json!({ "fullscreenToNewWorkspace": false });
    crate::state::with_test_layout(in_place, || {
        for (mode, (before, covers)) in ["tiled", "smeary", "floating"]
            .into_iter()
            .flat_map(|mode| [(true, false), (true, true), (false, false)].map(|how| (mode, how)))
        {
            let mut desk = Desk::new(mode);
            let (slot, w) = desk.open();
            desk.draw(slot);
            if before {
                desk.windows[slot].2.set_maximized();
                desk.pump();
                desk.draw(slot);
            }
            let main = desk.screen_goes("DP-1", None);
            desk.draw(slot);
            if !before {
                desk.windows[slot].2.set_maximized();
                desk.pump();
                desk.draw(slot);
            }
            if covers {
                desk.windows[slot].2.set_fullscreen(None);
                desk.pump();
                desk.draw(slot);
            }
            desk.windows[slot].2.unset_maximized();
            desk.windows[slot].2.unset_fullscreen();
            desk.pump();
            desk.draw(slot);
            desk.screen_returns(&main);
            let stays = if before { "DP-2" } else { "DP-1" };
            let screen = desk.screen(&w);
            assert_eq!(screen.as_deref(), Some(stays), "{mode}, {before}, {covers}");
        }
    });
}

/// An app ends the maximise of its fullscreen window while the monitor sleeps. The window
/// still covers that monitor afterwards.
#[test]
fn a_fullscreen_window_goes_back_when_its_app_no_longer_has_it_maximised() {
    let in_place = serde_json::json!({ "fullscreenToNewWorkspace": false });
    crate::state::with_test_layout(in_place, || {
        let mut desk = Desk::new("tiled");
        let (slot, w) = desk.open();
        desk.draw(slot);
        desk.windows[slot].2.set_maximized();
        desk.windows[slot].2.set_fullscreen(None);
        desk.pump();
        desk.draw(slot);
        let main = desk.screen_goes("DP-1", None);
        desk.draw(slot);
        desk.windows[slot].2.unset_maximized();
        desk.pump();
        desk.draw(slot);
        assert_eq!(desk.at(&w), Some((1280, 0).into()));
        desk.screen_returns(&main);
        assert_eq!(desk.at(&w), Some((0, 0).into()));
        assert!(crate::layout::is_fullscreen(&w));
    });
}

/// While the main monitor sleeps, the user makes a tile float on the other screen and goes to
/// another workspace. The window still floats once the monitor is back.
#[test]
fn a_tile_that_floats_since_its_monitor_sleeps_still_floats_afterwards() {
    let mut desk = Desk::new("mixed");
    let (slot, w) = desk.open();
    desk.draw(slot);
    let main = desk.screen_goes("DP-1", None);
    desk.focus(&w);
    desk.state().toggle_focused_window_float();
    desk.state().activate_workspace(1);
    desk.screen_returns(&main);
    desk.state().activate_workspace(0);
    let id = window_state(&w).unwrap().id;
    let there = desk.state().workspaces[0].layout("DP-1").unwrap();
    assert!(there.tracks(id) && there.floats(id));
}

/// The user makes a window wider and switches to another workspace before the app has drawn
/// that. It goes by what is on the screen, so it is hidden like the others and stays so.
#[test]
fn a_window_that_gets_wider_stays_on_its_workspace() {
    main_screen_only(|| {
        let mut desk = Desk::new("floating");
        let (slot, w) = desk.open();
        desk.draw(slot);
        desk.state().space.map_element(w.clone(), (900, 100), false);
        desk.ask(&w, (800, 200));
        desk.state().activate_workspace(1);
        assert_eq!(desk.at(&w), None);
        desk.state().arrange_all();
        assert_eq!(desk.at(&w), None);
        desk.state().activate_workspace(0);
        assert_eq!(desk.at(&w), Some((900, 100).into()));
    });
}
