use std::fs::File;
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::net::UnixStream;
use std::time::Instant;

use serde_json::Value;
use smithay::reexports::calloop::EventLoop;
use smithay::reexports::rustix::fs::{memfd_create, MemfdFlags};
use smithay::reexports::wayland_protocols::wp::keyboard_shortcuts_inhibit::zv1::client::{
    zwp_keyboard_shortcuts_inhibit_manager_v1::ZwpKeyboardShortcutsInhibitManagerV1 as InhibitManager,
    zwp_keyboard_shortcuts_inhibitor_v1::ZwpKeyboardShortcutsInhibitorV1 as Inhibitor,
};
use smithay::reexports::wayland_protocols::wp::pointer_constraints::zv1::client::{
    zwp_locked_pointer_v1::ZwpLockedPointerV1,
    zwp_pointer_constraints_v1::{Lifetime, ZwpPointerConstraintsV1},
};
use smithay::reexports::wayland_protocols::xdg::shell::client::{
    xdg_surface, xdg_toplevel::XdgToplevel, xdg_wm_base::XdgWmBase,
};
use smithay::reexports::wayland_server::Display;
use smithay::utils::Transform;
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_keyboard, wl_pointer, wl_registry,
    wl_seat::WlSeat, wl_shm, wl_shm_pool::WlShmPool, wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};

use super::*;
use crate::shellcfg::ConfigDoc;
use crate::CalloopData;

const ENTER: u16 = 0x130;
const EAST: u16 = 0x131;
const BUMPER: u16 = 0x137;
const STEAM: u16 = 0x13c;
const TRIGGER: u16 = 0x14;
const UPPER_LEFT_BACK: u16 = 0x224;

/// A pipe of evdev records in place of a controller, and a file in place of
/// the device node other apps would open.
pub(crate) struct FakePad {
    dir: PathBuf,
    pipe: File,
}

impl FakePad {
    pub(crate) fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("gamepad-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = std::ffi::CString::new(dir.join("pad").to_str().unwrap()).unwrap();
        // SAFETY: `path` is a valid C string.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        std::fs::write(dir.join("node"), b"").unwrap();
        let pipe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(dir.join("pad"))
            .unwrap();
        Self { dir, pipe }
    }

    /// Connect it, switch the feature on and wait until it is read.
    pub(crate) fn plug(
        &mut self,
        events: &mut EventLoop<'static, CalloopData>,
        data: &mut CalloopData,
        cfg: Value,
    ) {
        configure(&mut data.state, true, cfg);
        data.state
            .fake_gamepad(self.dir.join("pad"), Some(self.dir.join("node")));
        wait(events, data, Status::Ready);
    }

    fn send(&mut self, changes: &[(u16, u16, i32)]) {
        // SAFETY: input_event is plain integers, for which zero is a value.
        let mut event: libc::input_event = unsafe { std::mem::zeroed() };
        for &(kind, code, value) in changes.iter().chain([&(map::EV_SYN, 0, 0)]) {
            (event.type_, event.code, event.value) = (kind, code, value);
            let size = std::mem::size_of_val(&event);
            // SAFETY: an initialised input_event read as bytes.
            let bytes = unsafe { std::slice::from_raw_parts((&raw const event).cast(), size) };
            self.pipe.write_all(bytes).unwrap();
        }
    }

    pub(crate) fn key(&mut self, code: u16, down: bool) {
        self.send(&[(map::EV_KEY, code, i32::from(down))]);
    }

    fn axis(&mut self, code: u16, value: i32) {
        self.send(&[(map::EV_ABS, code, value)]);
    }

    /// Put a thumb on the right pad and move it 10 mm right, as a hand would.
    fn swipe(&mut self, events: &mut EventLoop<'static, CalloopData>, data: &mut CalloopData) {
        for i in 0..=10 {
            self.send(&[(map::EV_ABS, 0x12, i * 1638), (map::EV_ABS, 0x13, 1)]);
            std::thread::sleep(Duration::from_millis(2));
            self.pump(events, data);
        }
        self.send(&[(map::EV_ABS, 0x12, 0), (map::EV_ABS, 0x13, 0)]);
        self.pump(events, data);
    }

    pub(crate) fn pump(
        &self,
        events: &mut EventLoop<'static, CalloopData>,
        data: &mut CalloopData,
    ) {
        for _ in 0..3 {
            events.dispatch(Duration::ZERO, data).unwrap();
        }
    }
}

impl Drop for FakePad {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn configure(core: &mut WorkspaceCore, enabled: bool, mut cfg: Value) {
    cfg["enabled"] = enabled.into();
    core.reload_gamepad(&ConfigDoc::Parsed(json!({ "gamepad": cfg })));
}

fn status(core: &WorkspaceCore) -> Status {
    core.gamepads.pads[0].status
}

fn wait(events: &mut EventLoop<'static, CalloopData>, data: &mut CalloopData, wanted: Status) {
    let end = Instant::now() + Duration::from_secs(5);
    while status(&data.state) != wanted {
        assert!(Instant::now() < end, "still {:?}", status(&data.state));
        events
            .dispatch(Some(Duration::from_millis(10)), data)
            .unwrap();
    }
}

/// One app with one window, and what its keyboard and mouse told it.
#[derive(Default)]
struct App {
    comp: Option<WlCompositor>,
    shell: Option<XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    seat: Option<WlSeat>,
    pointer: Option<wl_pointer::WlPointer>,
    inhibit: Option<InhibitManager>,
    constraints: Option<ZwpPointerConstraintsV1>,
    surface: Option<WlSurface>,
    /// How often its keyboard focus was taken away.
    left: usize,
    keys: Vec<(u32, bool)>,
    buttons: Vec<(u32, bool)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for App {
    fn event(
        a: &mut Self,
        r: &wl_registry::WlRegistry,
        e: wl_registry::Event,
        _: &(),
        _: &Connection,
        q: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name, interface, ..
        } = e
        else {
            return;
        };
        match interface.as_str() {
            "wl_compositor" => a.comp = Some(r.bind(name, 4, q, ())),
            "xdg_wm_base" => a.shell = Some(r.bind(name, 2, q, ())),
            "wl_shm" => a.shm = Some(r.bind(name, 1, q, ())),
            "wl_seat" => {
                let seat: WlSeat = r.bind(name, 5, q, ());
                seat.get_keyboard(q, ());
                a.pointer = Some(seat.get_pointer(q, ()));
                a.seat = Some(seat);
            }
            "zwp_keyboard_shortcuts_inhibit_manager_v1" => {
                a.inhibit = Some(r.bind(name, 1, q, ()));
            }
            "zwp_pointer_constraints_v1" => a.constraints = Some(r.bind(name, 1, q, ())),
            _ => {}
        }
    }
}
impl Dispatch<xdg_surface::XdgSurface, ()> for App {
    fn event(
        _: &mut Self,
        s: &xdg_surface::XdgSurface,
        e: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = e {
            s.ack_configure(serial);
        }
    }
}
impl Dispatch<wl_keyboard::WlKeyboard, ()> for App {
    fn event(
        a: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        e: wl_keyboard::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match e {
            wl_keyboard::Event::Key { key, state, .. } => {
                let down = state == WEnum::Value(wl_keyboard::KeyState::Pressed);
                a.keys.push((key, down));
            }
            wl_keyboard::Event::Leave { .. } => a.left += 1,
            _ => {}
        }
    }
}
impl Dispatch<wl_pointer::WlPointer, ()> for App {
    fn event(
        a: &mut Self,
        _: &wl_pointer::WlPointer,
        e: wl_pointer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_pointer::Event::Button { button, state, .. } = e {
            let down = state == WEnum::Value(wl_pointer::ButtonState::Pressed);
            a.buttons.push((button, down));
        }
    }
}
wayland_client::delegate_noop!(App: ignore WlCompositor);
wayland_client::delegate_noop!(App: ignore WlSurface);
wayland_client::delegate_noop!(App: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(App: ignore WlShmPool);
wayland_client::delegate_noop!(App: ignore WlBuffer);
wayland_client::delegate_noop!(App: ignore XdgWmBase);
wayland_client::delegate_noop!(App: ignore XdgToplevel);
wayland_client::delegate_noop!(App: ignore WlSeat);
wayland_client::delegate_noop!(App: ignore InhibitManager);
wayland_client::delegate_noop!(App: ignore Inhibitor);
wayland_client::delegate_noop!(App: ignore ZwpPointerConstraintsV1);
wayland_client::delegate_noop!(App: ignore ZwpLockedPointerV1);

struct World {
    events: EventLoop<'static, CalloopData>,
    data: CalloopData,
    pad: FakePad,
    conn: Connection,
    queue: EventQueue<App>,
    app: App,
}

impl World {
    /// Wait until Core could read that a node was opened or closed. A program
    /// that another test starts can hold a copy of a closed file for a moment.
    fn wait_unread(&mut self) {
        let opens = self.core().gamepads.opens.as_ref().unwrap();
        let queue = opens.try_clone().unwrap();
        let mut poll = libc::pollfd {
            fd: queue.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `poll` is one valid pollfd, and `queue` is open.
        assert_eq!(unsafe { libc::poll(&mut poll, 1, 5000) }, 1);
    }

    /// A desktop with one window of `app_id` in front and the controller ready.
    fn new(name: &str, app_id: &str) -> (Self, XdgToplevel) {
        let mut events = EventLoop::try_new().unwrap();
        let display = Display::new().unwrap();
        let display_handle = display.handle();
        let mut state = WorkspaceCore::new(&mut events, display);
        crate::screenfit::desk::plug(
            &mut state,
            "DP-1",
            crate::screenfit::desk::DP1_ID,
            (1600, 1000),
            Transform::Normal,
            smithay::output::Scale::Integer(1),
            (0, 0),
        );
        state.intro.lift(Instant::now());
        let mut data = CalloopData {
            state,
            display_handle,
        };
        let (server, client) = UnixStream::pair().unwrap();
        data.display_handle
            .insert_client(server, Arc::new(crate::state::ClientState::default()))
            .unwrap();
        let conn = Connection::from_socket(client).unwrap();
        let queue = conn.new_event_queue();
        conn.display().get_registry(&queue.handle(), ());
        let mut pad = FakePad::new(name);
        pad.plug(&mut events, &mut data, json!({}));
        let mut world = Self {
            events,
            data,
            pad,
            conn,
            queue,
            app: App::default(),
        };
        world.pump();
        let top = world.window(app_id);
        (world, top)
    }

    fn pump(&mut self) {
        for _ in 0..6 {
            self.conn.flush().unwrap();
            self.events
                .dispatch(Duration::ZERO, &mut self.data)
                .unwrap();
            self.data.state.check_gamepads();
            self.data.display_handle.flush_clients().unwrap();
            if let Some(r) = self.conn.prepare_read() {
                let _ = r.read();
            }
            self.queue.dispatch_pending(&mut self.app).unwrap();
        }
    }

    fn window(&mut self, app_id: &str) -> XdgToplevel {
        let q = self.queue.handle();
        let surface = self.app.comp.as_ref().unwrap().create_surface(&q, ());
        let shell = self.app.shell.as_ref().unwrap();
        let xdg = shell.get_xdg_surface(&surface, &q, ());
        let top = xdg.get_toplevel(&q, ());
        top.set_app_id(app_id.into());
        surface.commit();
        self.pump();
        let (w, h) = (500, 400);
        let mut f = File::from(memfd_create(c"px", MemfdFlags::CLOEXEC).unwrap());
        f.write_all(&vec![0x80; (w * h * 4) as usize]).unwrap();
        let shm = self.app.shm.as_ref().unwrap();
        let pool = shm.create_pool(f.as_fd(), w * h * 4, &q, ());
        let buffer = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.damage(0, 0, w, h);
        surface.commit();
        self.pump();
        assert!(self.core().focused_window().is_some());
        self.app.surface = Some(surface);
        top
    }

    /// The app asks for all shortcuts, as a remote desktop or a game does.
    fn inhibit(&mut self) -> Inhibitor {
        let (app, q) = (&self.app, self.queue.handle());
        let (surface, seat) = (app.surface.as_ref().unwrap(), app.seat.as_ref().unwrap());
        let manager = app.inhibit.as_ref().unwrap();
        let inhibitor = manager.inhibit_shortcuts(surface, seat, &q, ());
        self.pump();
        inhibitor
    }

    /// Whether the keys go to the app before any shortcut.
    fn app_has_shortcuts(&mut self) -> bool {
        use smithay::wayland::keyboard_shortcuts_inhibit::KeyboardShortcutsInhibitorSeat;
        let core = self.core();
        let focus = core.seat.get_keyboard().unwrap().current_focus().unwrap();
        core.seat
            .keyboard_shortcuts_inhibitor_for_surface(&focus)
            .is_some_and(|i| i.is_active() && core.inhibitor_allowed(&i))
    }

    fn core(&mut self) -> &mut WorkspaceCore {
        &mut self.data.state
    }

    fn pointer(&self) -> (f64, f64) {
        let pointer = self.data.state.seat.get_pointer().unwrap();
        let at = pointer.current_location();
        (at.x, at.y)
    }

    fn tap(&mut self, code: u16) {
        self.pad.key(code, true);
        self.pump();
        self.pad.key(code, false);
        self.pump();
    }

    /// Whether an Enter from the controller reaches the app.
    fn types(&mut self) -> bool {
        self.app.keys.clear();
        self.tap(ENTER);
        assert!(self.app.keys.is_empty() || self.app.keys == [(28, true), (28, false)]);
        !self.app.keys.is_empty()
    }
}

#[test]
fn it_is_off_until_the_user_turns_it_on_and_then_reads_nothing() {
    let mut events = EventLoop::try_new().unwrap();
    let display = Display::new().unwrap();
    let display_handle = display.handle();
    let mut state = WorkspaceCore::new(&mut events, display);
    let pad = FakePad::new("off");
    // The marker keeps the test from waiting to show the offer.
    state.gamepads.offered = true;
    state.fake_gamepad(pad.dir.join("pad"), Some(pad.dir.join("node")));
    let mut data = CalloopData {
        state,
        display_handle,
    };
    for _ in 0..5 {
        events
            .dispatch(Some(Duration::from_millis(100)), &mut data)
            .unwrap();
    }
    let pads = &data.state.gamepads;
    assert_eq!(pads.pads[0].status, Status::Off);
    assert!(pads.opens.is_none() && pads.check.is_none() && pads.tick.is_none());
    assert!(pads.pads[0].source.is_none());
    let shown: Value = serde_json::from_str(&data.state.shared.gamepads_json()).unwrap();
    assert_eq!(shown["pads"][0]["status"], "off");
    assert_eq!(shown["pads"][0]["kind"], "steam");
}

#[test]
fn it_moves_clicks_types_and_runs_shell_actions() {
    let (mut w, _top) = World::new("acts", "org.example.App");
    assert!(w.types());

    let before = w.pointer();
    let (events, data) = (&mut w.events, &mut w.data);
    w.pad.swipe(events, data);
    let after = w.pointer();
    assert!(after.0 > before.0 + 80.0, "{before:?} {after:?}");
    assert!((after.1 - before.1).abs() < 2.0);

    // Put the pointer on the window and pull the trigger.
    let window = w.core().focused_window().unwrap();
    let at = w.core().space.element_location(&window).unwrap().to_f64();
    let here = w.pointer();
    let id = w.core().gamepads.pads[0].id.clone();
    let go = Out::Motion(at.x + 200.0 - here.0, at.y + 200.0 - here.1);
    w.core().gamepad_do(&id, &[go], now_usec());
    w.pad.axis(TRIGGER, 30000);
    w.pump();
    assert_eq!(w.app.buttons, [(0x110, true)]);
    w.pad.axis(TRIGGER, 0);
    w.pump();
    assert_eq!(w.app.buttons, [(0x110, true), (0x110, false)]);

    w.core()
        .set_workspace_policy(crate::workspace::WorkspacePolicy::Fixed { count: 3 });
    w.tap(BUMPER);
    assert_eq!(w.core().active_workspace, 1);
    assert!(!w.core().overview_showing());
    w.tap(STEAM);
    assert!(w.core().overview_showing());
}

#[test]
fn the_d_pad_picks_a_window_in_the_overview() {
    const RIGHT: u16 = 0x223;
    const LEFT: u16 = 0x222;
    let (mut w, _first) = World::new("pick", "org.example.First");
    let first = w.core().focused_window().unwrap();
    let _second = w.window("org.example.Second");
    let second = w.core().focused_window().unwrap();
    assert!(first != second);
    w.tap(STEAM);
    assert!(
        w.core().overview_match_windows().is_empty(),
        "nothing is selected at first"
    );
    w.tap(RIGHT);
    let order = w.core().overview_match_windows();
    assert_eq!((order.len(), w.core().overview.search_sel), (2, 0));
    w.tap(RIGHT);
    assert_eq!(w.core().overview.search_sel, 1);
    w.tap(LEFT);
    assert_eq!(w.core().overview.search_sel, 0);
    w.tap(ENTER);
    assert!(!w.core().overview_showing() && !w.core().overview.browsing);
    assert!(w.core().focused_window() == Some(order[0].clone()));

    // From the other end, and typing ends it.
    w.tap(STEAM);
    w.tap(LEFT);
    assert_eq!(w.core().overview.search_sel, 1);
    w.core().overview.search.push('f');
    w.core().overview_search_changed();
    assert_eq!(w.core().overview_match_windows(), [first]);
}

#[test]
fn an_app_with_all_shortcuts_does_not_get_the_keys_of_the_shell() {
    const RIGHT: u16 = 0x223;
    let (mut w, _top) = World::new("inhibit", "org.example.App");
    let cfg = json!({ "buttons": { "b": "key:Super+Escape", "rb": "key:Alt+Tab" } });
    configure(w.core(), true, cfg);

    // It asks while the window switcher is open, which stays.
    w.pad.key(BUMPER, true);
    w.pump();
    assert!(w.core().switcher.is_open());
    let first = w.inhibit();
    assert!(w.core().switcher.is_open());
    w.pad.key(BUMPER, false);
    w.pump();
    assert!(!w.core().switcher.is_open());
    w.app.keys.clear();
    w.tap(BUMPER);
    assert!(w.app.keys.contains(&(15, true)), "from then on it has them");
    assert!(w.app_has_shortcuts() && !w.core().switcher.is_open());

    // Not in the overview, which leaves the focus with the window.
    w.tap(STEAM);
    assert!(w.core().overview_showing() && !w.app_has_shortcuts());
    w.app.keys.clear();
    w.tap(RIGHT);
    assert_eq!(w.core().overview_match_windows().len(), 1);
    w.tap(ENTER);
    assert!(!w.core().overview_showing());
    assert_eq!(w.app.keys, []);
    assert!(w.app_has_shortcuts());
    // Until it has closed, no window is where it seems to be.
    w.core().overview.anim = crate::overview::StageAnim::settled(crate::overview::HIDDEN);
    w.pump();

    // The user takes them back. That the overview ends the app's pointer lock,
    // and tells it so with a short loss of focus, does not give them away again.
    let window = w.core().focused_window().unwrap();
    let at = w.core().space.element_location(&window).unwrap().to_f64();
    let here = w.pointer();
    let id = w.core().gamepads.pads[0].id.clone();
    let go = Out::Motion(at.x + 200.0 - here.0, at.y + 200.0 - here.1);
    w.core().gamepad_do(&id, &[go], now_usec());
    let q = w.queue.handle();
    let (surface, pointer) = (w.app.surface.clone().unwrap(), w.app.pointer.clone());
    let constraints = w.app.constraints.clone().unwrap();
    constraints.lock_pointer(
        &surface,
        &pointer.unwrap(),
        None,
        Lifetime::Persistent,
        &q,
        (),
    );
    w.pump();
    let surface = window.toplevel().unwrap().wl_surface().clone();
    assert!(w.core().constraint_lock_holds(Some(&surface)));
    w.tap(EAST);
    assert!(!w.app_has_shortcuts());
    let left = w.app.left;
    w.tap(STEAM);
    assert!(!w.core().constraint_lock_holds(Some(&surface)));
    assert!(w.app.left > left);
    first.destroy();
    let _second = w.inhibit();
    w.tap(STEAM);
    assert!(!w.core().overview_showing() && !w.app_has_shortcuts());
}

#[test]
fn a_back_button_is_the_super_key() {
    let (mut w, _top) = World::new("super", "org.example.App");
    assert!(w.types());
    // One press opens the overview when it comes up, two open all apps.
    w.pad.key(UPPER_LEFT_BACK, true);
    w.pump();
    assert!(!w.core().overview_showing(), "holding it does nothing yet");
    w.pad.key(UPPER_LEFT_BACK, false);
    w.pump();
    assert!(w.core().overview_showing());
    w.tap(UPPER_LEFT_BACK);
    assert_eq!(w.core().overview_stage(), 2);
    w.core().last_super_tap = None;
    w.tap(STEAM);
    assert!(!w.core().overview_showing());
    // Until it has closed, no window is where it seems to be.
    w.core().overview.anim = crate::overview::StageAnim::settled(crate::overview::HIDDEN);
    w.pump();

    // Held with the trigger it moves the window, and is no press of its own.
    let window = w.core().focused_window().unwrap();
    let at = w.core().space.element_location(&window).unwrap();
    let here = w.pointer();
    let id = w.core().gamepads.pads[0].id.clone();
    let go = Out::Motion(
        f64::from(at.x) + 200.0 - here.0,
        f64::from(at.y) + 200.0 - here.1,
    );
    w.core().gamepad_do(&id, &[go], now_usec());
    w.app.buttons.clear();
    w.pad.key(UPPER_LEFT_BACK, true);
    w.pad.axis(TRIGGER, 30000);
    w.pump();
    assert!(w.core().seat.get_pointer().unwrap().is_grabbed());
    let (events, data) = (&mut w.events, &mut w.data);
    w.pad.swipe(events, data);
    let moved = w.core().space.element_location(&window).unwrap();
    assert!(moved.x > at.x + 60, "{at:?} {moved:?}");
    w.pad.axis(TRIGGER, 0);
    w.pad.key(UPPER_LEFT_BACK, false);
    w.pump();
    assert_eq!(w.app.buttons, [], "the app saw no click");
    assert!(!w.core().overview_showing());
    let mods = w.core().seat.get_keyboard().unwrap().modifier_state();
    assert!(!mods.logo, "nothing stays held");
}

#[test]
fn a_recorded_shortcut_is_pressed_like_on_a_keyboard() {
    let (mut w, _top) = World::new("chord", "org.example.App");
    assert!(w.types());
    let cfg = json!({ "buttons": {
        "a": "key:Ctrl+Shift+C", "b": "key:Ctrl+Shift+V", "rb": "key:Super+Ctrl+F", "steam": "key:Super+Right",
    }});
    configure(w.core(), true, cfg);
    let quiet = |w: &mut World| {
        let keyboard = w.core().seat.get_keyboard().unwrap();
        let mods = keyboard.modifier_state();
        !(mods.logo || mods.ctrl || mods.alt || mods.shift)
            && keyboard.pressed_keys().is_empty()
            && w.core().gamepads.pads[0].chords.is_empty()
    };

    // An app gets it, and it stays down as long as the button.
    w.app.keys.clear();
    w.pad.key(ENTER, true);
    w.pump();
    assert_eq!(w.app.keys, [(29, true), (42, true), (46, true)]);
    w.app.keys.clear();
    w.pad.key(ENTER, false);
    w.pump();
    assert_eq!(w.app.keys, [(46, false), (42, false), (29, false)]);
    assert!(quiet(&mut w));

    // Another button that is still held keeps the modifiers it needs.
    w.app.keys.clear();
    w.pad.key(ENTER, true);
    w.pump();
    w.pad.key(EAST, true);
    w.pump();
    w.pad.key(ENTER, false);
    w.pump();
    assert_eq!(w.app.keys.last(), Some(&(46, false)));
    let mods = w.core().seat.get_keyboard().unwrap().modifier_state();
    assert!(mods.ctrl && mods.shift);
    w.pad.key(EAST, false);
    w.pump();
    assert_eq!(w.app.keys[5..], [(47, false), (42, false), (29, false)]);
    assert!(quiet(&mut w));

    // Workspace's own shortcuts work, and Super is no press of its own.
    let full = |w: &mut World| {
        let window = w.core().focused_window().unwrap();
        crate::compositor_fullscreen::is_on(&window)
    };
    assert!(!full(&mut w));
    w.app.keys.clear();
    w.tap(BUMPER);
    assert!(full(&mut w));
    assert!(quiet(&mut w) && !w.core().overview_showing());
    assert!(
        !w.app.keys.iter().any(|(key, _)| *key == 33),
        "the app sees no F"
    );

    // A Super that a hand holds down stays down.
    w.pad.key(UPPER_LEFT_BACK, true);
    w.pump();
    w.tap(STEAM);
    let mods = w.core().seat.get_keyboard().unwrap().modifier_state();
    assert!(mods.logo);
    w.pad.key(UPPER_LEFT_BACK, false);
    w.pump();
    assert!(quiet(&mut w) && !w.core().overview_showing());

    // Locking lets go of it.
    w.pad.key(ENTER, true);
    w.pump();
    assert!(!quiet(&mut w));
    w.core().gamepads_let_go();
    assert!(quiet(&mut w));
}

#[test]
fn a_stick_moves_the_pointer_by_a_timer_that_stops_with_it() {
    let (mut w, _top) = World::new("stick", "org.example.App");
    let before = w.pointer();
    assert!(w.core().gamepads.tick.is_none());
    w.pad.axis(3, 32767);
    for _ in 0..10 {
        w.pump();
        std::thread::sleep(Duration::from_millis(8));
    }
    assert!(w.core().gamepads.tick.is_some());
    w.pad.axis(3, 0);
    std::thread::sleep(TICK);
    w.pump();
    std::thread::sleep(TICK);
    w.pump();
    assert!(w.pointer().0 > before.0 + 20.0);
    assert!(w.core().gamepads.tick.is_none());
}

#[test]
fn the_lock_screen_gets_nothing() {
    let (mut w, _top) = World::new("lock", "org.example.App");
    w.pad.key(ENTER, true);
    w.pad.axis(TRIGGER, 30000);
    w.pump();
    w.core().cover_session();
    assert!(w.core().locked());
    let pad = &mut w.core().gamepads.pads[0];
    let mut held = Vec::new();
    pad.mapper.as_mut().unwrap().let_go(&mut held);
    assert!(held.is_empty(), "locking released everything: {held:?}");

    w.app.keys.clear();
    w.pad.key(ENTER, false);
    w.pad.axis(TRIGGER, 0);
    let before = w.pointer();
    let idle = w.core().idle_since();
    std::thread::sleep(Duration::from_millis(5));
    assert!(!w.types());
    assert!(w.core().idle_since() > idle, "a button wakes the screen");
    let (events, data) = (&mut w.events, &mut w.data);
    w.pad.swipe(events, data);
    w.pad.axis(3, 32767);
    w.pump();
    w.tap(STEAM);
    w.tap(BUMPER);
    assert_eq!(w.pointer(), before);
    assert!(w.core().gamepads.tick.is_none());
    assert!(!w.core().overview_showing());
    let keyboard = w.core().seat.get_keyboard().unwrap();
    assert!(keyboard.pressed_keys().is_empty());
}

#[test]
fn a_lock_in_the_middle_of_one_report_stops_the_rest_of_it() {
    let (mut w, _top) = World::new("midlock", "org.example.App");
    let id = w.core().gamepads.pads[0].id.clone();
    let before = w.pointer();
    w.core().cover_session();
    let all = [
        Out::Motion(50.0, 50.0),
        Out::Key(28, true),
        Out::Button(0x110, true),
        Out::Shell(ShellAction::Overview),
        Out::Voice(true),
    ];
    w.core().gamepad_do(&id, &all, now_usec());
    assert_eq!(w.pointer(), before);
    let keyboard = w.core().seat.get_keyboard().unwrap();
    assert!(keyboard.pressed_keys().is_empty());
    assert!(!w.core().overview_showing());
}

#[test]
fn an_app_that_opens_the_controller_gets_it_at_once() {
    let (mut w, _top) = World::new("taken", "org.example.App");
    let node = w.pad.dir.join("node");
    w.pad.key(ENTER, true);
    w.pump();
    assert_eq!(w.app.keys, [(28, true)]);

    let mut game = std::process::Command::new("sleep")
        .arg("60")
        .stdin(File::open(&node).unwrap())
        .spawn()
        .unwrap();
    w.pump();
    // Before anyone has looked who it was.
    assert_eq!(w.app.keys, [(28, true), (28, false)]);
    assert!(!w.types());
    let (events, data) = (&mut w.events, &mut w.data);
    wait(events, data, Status::Taken);
    assert!(data.state.gamepads.pads[0].source.is_none());
    assert_eq!(data.state.gamepads.pads[0].by, ["sleep"]);
    assert!(data.state.shared.gamepads_json().contains("sleep"));

    let _ = game.kill();
    let _ = game.wait();
    wait(events, data, Status::Ready);
    // What was sent meanwhile went to the pipe, not to a closed device.
    w.pump();
    assert!(w.types());

    // An app that only takes a look.
    let source = w.core().gamepads.pads[0].source;
    drop(File::open(&node).unwrap());
    w.pump();
    assert!(!w.types());
    let (events, data) = (&mut w.events, &mut w.data);
    wait(events, data, Status::Ready);
    assert_eq!(data.state.gamepads.pads[0].source, source, "never closed");
    assert!(w.types());

    // An app that closes it just before the look, and nobody read that yet.
    let look = File::open(&node).unwrap();
    w.pump();
    assert_eq!(status(w.core()), Status::Checking);
    drop(look);
    w.wait_unread();
    let pad = &w.core().gamepads.pads[0];
    let nobody = Msg::Holders(vec![(pad.id.clone(), pad.change, Vec::new())]);
    w.core().gamepad_message(nobody);
    assert_eq!(status(w.core()), Status::Checking, "it looks again");
    let (events, data) = (&mut w.events, &mut w.data);
    wait(events, data, Status::Ready);
    assert_eq!(data.state.gamepads.pads[0].source, source, "never closed");

    // A tilted stick stops for it as well, and goes on once it is gone.
    w.pad.axis(3, 32767);
    turn(&mut w, 50);
    let look = File::open(&node).unwrap();
    w.pump();
    let at = w.pointer();
    turn(&mut w, 100);
    assert_eq!(status(w.core()), Status::Checking);
    assert_eq!(w.pointer(), at);
    drop(look);
    let (events, data) = (&mut w.events, &mut w.data);
    wait(events, data, Status::Ready);
    turn(&mut w, 100);
    assert!(w.pointer().0 > at.0);
    w.pad.axis(3, 0);
    w.pump();

    // Its close came together with ours, which hid it.
    let mut game = std::process::Command::new("sleep")
        .arg("60")
        .stdin(File::open(&node).unwrap())
        .spawn()
        .unwrap();
    let (events, data) = (&mut w.events, &mut w.data);
    wait(events, data, Status::Taken);
    data.state.gamepads.pads[0].own.1 = 1;
    let _ = game.kill();
    let _ = game.wait();
    wait(events, data, Status::Ready);
    assert!(w.types());

    // One that nobody can name comes right after it. The test itself is one.
    let mut game = std::process::Command::new("sleep")
        .arg("60")
        .stdin(File::open(&node).unwrap())
        .spawn()
        .unwrap();
    wait(&mut w.events, &mut w.data, Status::Taken);
    turn(&mut w, 600);
    let _ = game.kill();
    let _ = game.wait();
    let hidden = File::open(&node).unwrap();
    turn(&mut w, 600);
    // On a busy computer it takes longer to see that the last one is gone.
    for _ in 0..40 {
        let pad = &w.core().gamepads.pads[0];
        if pad.status == Status::Taken && pad.by.is_empty() {
            break;
        }
        turn(&mut w, 100);
    }
    let pad = &w.core().gamepads.pads[0];
    assert!(pad.status == Status::Taken && pad.by.is_empty());
    drop(hidden);
    wait(&mut w.events, &mut w.data, Status::Ready);
    assert!(w.types());
}

#[test]
fn an_app_that_had_it_open_before_keeps_it() {
    let pad = FakePad::new("before");
    let mut game = std::process::Command::new("sleep")
        .arg("60")
        .stdin(File::open(pad.dir.join("node")).unwrap())
        .spawn()
        .unwrap();
    let mut events = EventLoop::try_new().unwrap();
    let display = Display::new().unwrap();
    let display_handle = display.handle();
    let mut state = WorkspaceCore::new(&mut events, display);
    configure(&mut state, true, json!({}));
    state.fake_gamepad(pad.dir.join("pad"), Some(pad.dir.join("node")));
    let mut data = CalloopData {
        state,
        display_handle,
    };
    wait(&mut events, &mut data, Status::Taken);
    // Its close is one this Core never saw the open of.
    let _ = game.kill();
    let _ = game.wait();
    wait(&mut events, &mut data, Status::Ready);
    assert_eq!(data.state.gamepads.pads[0].opens, 0);
}

#[test]
fn games_in_front_keep_the_controller_to_themselves() {
    let (mut w, top) = World::new("games", "org.example.App");
    assert!(w.types());

    // A button held while the game comes to the front is let go, without
    // another word from the controller.
    w.app.keys.clear();
    w.pad.key(ENTER, true);
    w.pump();
    assert_eq!(w.app.keys, [(28, true)]);
    top.set_fullscreen(None);
    w.pump();
    assert_eq!(w.app.keys, [(28, true), (28, false)]);
    w.pad.key(ENTER, false);
    w.pump();
    assert_eq!(w.app.keys.len(), 2);
    assert!(crate::layout::is_fullscreen(
        &w.core().focused_window().unwrap()
    ));
    assert!(!w.types());
    let before = w.pointer();
    let (events, data) = (&mut w.events, &mut w.data);
    w.pad.swipe(events, data);
    w.pad.axis(3, 32767);
    w.pump();
    assert_eq!(w.pointer(), before);
    assert!(w.core().gamepads.tick.is_none());
    w.pad.axis(3, 0);
    w.tap(STEAM);
    assert!(!w.core().overview_showing());

    configure(w.core(), true, json!({ "fullScreen": true }));
    assert!(w.types(), "the user asked for it");
    configure(w.core(), true, json!({}));
    assert!(!w.types());
    top.unset_fullscreen();
    w.pump();
    assert!(w.types());

    // Steam's window is another one that takes the focus.
    w.pad.key(ENTER, true);
    w.pump();
    let held = |w: &mut World| {
        !w.core()
            .seat
            .get_keyboard()
            .unwrap()
            .pressed_keys()
            .is_empty()
    };
    assert!(held(&mut w));
    let steam = w.window("steam");
    assert!(!held(&mut w));
    w.pad.key(ENTER, false);
    steam.destroy();
    w.pump();

    // The Core's own full screen, for a browser or a film, is no game.
    w.core().toggle_focused_compositor_fullscreen();
    w.pump();
    assert!(crate::layout::is_fullscreen(
        &w.core().focused_window().unwrap()
    ));
    assert!(w.types());
}

#[test]
fn a_steam_window_is_a_game_at_any_size() {
    for app_id in ["steam_app_620", "steam", "gamescope"] {
        let (mut w, _top) = World::new("steam", app_id);
        assert!(!w.types(), "{app_id}");
        configure(w.core(), true, json!({ "fullScreen": true }));
        assert!(!w.types(), "{app_id}");
    }
    assert!(!steam_window("org.example.steam_app_1") && !steam_window("steamlink-notes"));
}

#[test]
fn another_vt_and_the_switch_take_it_away_and_give_it_back() {
    let (mut w, _top) = World::new("vt", "org.example.App");
    w.pad.axis(TRIGGER, 30000);
    w.pump();
    w.core().gamepad_session(false);
    assert_eq!(status(w.core()), Status::Off);
    let pads = &w.core().gamepads;
    assert!(pads.pads[0].source.is_none() && pads.pads[0].wds.is_empty());
    assert!(pads.check.is_none() && pads.tick.is_none());
    // Back and away again before the look is done: the late answer is ignored.
    w.core().gamepad_session(true);
    w.core().gamepad_check();
    w.core().gamepad_session(false);
    std::thread::sleep(Duration::from_millis(400));
    w.pump();
    assert_eq!(status(w.core()), Status::Off);

    w.core().gamepad_session(true);
    let (events, data) = (&mut w.events, &mut w.data);
    wait(events, data, Status::Ready);
    configure(&mut data.state, false, json!({}));
    assert_eq!(status(&data.state), Status::Off);
    assert!(!w.types());
}

#[test]
fn unplugging_lets_go_and_steam_taking_over_is_not_unplugging() {
    let (mut w, _top) = World::new("unplug", "org.example.App");
    w.pad.key(ENTER, true);
    w.pump();
    let (node, hid) = (PathBuf::from("/sys/pad/event9"), PathBuf::from("/sys/pad"));
    let pad = &mut w.core().gamepads.pads[0];
    (pad.found.syspath, pad.found.hid) = (node.clone(), Some(hid.clone()));
    w.core().gamepad_removed(&node);
    w.pump();
    assert_eq!(w.app.keys, [(28, true), (28, false)]);
    assert_eq!(status(w.core()), Status::Taken);
    assert!(w.core().shared.gamepads_json().contains("\"hid\":null"));

    // Steam quits: a new node of the same controller.
    let pad = &w.core().gamepads.pads[0];
    let mut back = pad.found.clone();
    let stream = pad.stream.clone();
    back.syspath = "/sys/pad/event12".into();
    w.core().gamepad_found(back, stream);
    assert_eq!(w.core().gamepads.pads.len(), 1);
    let (events, data) = (&mut w.events, &mut w.data);
    wait(events, data, Status::Ready);

    // An adapter with two controllers.
    let pad = &w.core().gamepads.pads[0];
    let (mut two, stream) = (pad.found.clone(), pad.stream.clone());
    (two.syspath, two.node) = ("/sys/pad/event13".into(), "/dev/input/event13".into());
    w.core().gamepad_found(two, stream);
    assert_eq!(w.core().gamepads.pads.len(), 2);
    w.core().gamepad_removed(&hid);
    assert!(w.core().gamepads.pads.is_empty());
    assert_eq!(w.core().shared.gamepads_json(), r#"{"pads":[]}"#);
}

/// An app that opens the HID node of an adapter reads all of its controllers.
#[test]
fn controllers_on_one_adapter_are_let_go_together() {
    let (mut w, _top) = World::new("adapter", "org.example.App");
    let hid = PathBuf::from("/sys/pad");
    let first = &mut w.core().gamepads.pads[0];
    (first.found.syspath, first.found.hid) = ("/sys/pad/event9".into(), Some(hid));
    let mut two = first.found.clone();
    (two.syspath, two.node) = ("/sys/pad/event13".into(), "/dev/input/event13".into());
    let mut second = FakePad::new("adapter-second");
    w.core().gamepad_found(two, Some(second.dir.join("pad")));
    let states = |w: &mut World| -> Vec<Status> {
        w.pump();
        w.core().gamepads.pads.iter().map(|p| p.status).collect()
    };
    let ready = |w: &mut World| {
        let end = Instant::now() + Duration::from_secs(5);
        while states(w) != [Status::Ready, Status::Ready] {
            assert!(Instant::now() < end, "still {:?}", states(w));
            turn(w, 20);
        }
    };
    ready(&mut w);
    w.app.keys.clear();
    w.pad.key(ENTER, true);
    w.pump();
    second.key(EAST, true);
    w.pump();
    assert_eq!(w.app.keys, [(28, true), (1, true)]);
    let node = w.pad.dir.join("node");
    let app = File::open(&node).unwrap();
    assert_eq!(states(&mut w), [Status::Checking, Status::Checking]);
    assert_eq!(
        w.app.keys[2..],
        [(28, false), (1, false)],
        "both are let go"
    );
    drop(app);
    ready(&mut w);

    // One of them leaves. The other is still let go when an app comes.
    w.core().gamepad_removed(Path::new("/sys/pad/event13"));
    assert_eq!(states(&mut w), [Status::Ready, Status::Taken]);
    let _app = File::open(&node).unwrap();
    assert_eq!(states(&mut w), [Status::Checking, Status::Taken]);
}

/// The kernel reports two closes nobody read yet as one.
#[test]
fn an_app_that_had_it_open_twice_gives_it_back() {
    let (mut w, _top) = World::new("twice", "org.example.App");
    let mut game = std::process::Command::new("bash")
        .args([
            "-c",
            "exec 3<>\"$1\"; sleep 0.1; exec 4<>\"$1\"; exec sleep 60",
            "x",
        ])
        .arg(w.pad.dir.join("node"))
        .spawn()
        .unwrap();
    wait(&mut w.events, &mut w.data, Status::Taken);
    turn(&mut w, 500);
    assert_eq!(status(w.core()), Status::Taken);
    game.kill().unwrap();
    game.wait().unwrap();
    wait(&mut w.events, &mut w.data, Status::Ready);
}

#[test]
fn it_is_not_read_when_other_apps_cannot_be_seen() {
    let pad = FakePad::new("nowatch");
    let mut events = EventLoop::try_new().unwrap();
    let display = Display::new().unwrap();
    let display_handle = display.handle();
    let mut state = WorkspaceCore::new(&mut events, display);
    configure(&mut state, true, json!({}));
    state.fake_gamepad(pad.dir.join("pad"), Some(pad.dir.join("missing")));
    let mut data = CalloopData {
        state,
        display_handle,
    };
    wait(&mut events, &mut data, Status::Failed);
    assert!(data.state.gamepads.pads[0].source.is_none());
}

#[test]
fn a_press_that_comes_when_the_lock_is_due_only_locks() {
    let (mut w, _top) = World::new("due", "org.example.App");
    w.core().reload_idle(&ConfigDoc::Parsed(json!({})));
    w.core().idle_for(Duration::from_secs(24 * 3600));
    assert!(w.core().idle_lock_due());
    for down in [true, false] {
        w.pad.key(ENTER, down);
        w.pad.pump(&mut w.events, &mut w.data);
    }
    assert!(w.core().locked());
    let keys = w.core().seat.get_keyboard().unwrap().pressed_keys();
    assert!(keys.is_empty(), "{keys:?}");
}

#[test]
fn a_controller_lying_on_its_stick_lets_the_screen_sleep() {
    let (mut w, _top) = World::new("resting", "org.example.App");
    w.pad.axis(3, 32767);
    turn(&mut w, 100);
    assert!(w.core().gamepads.tick.is_some());
    w.core().gamepads.pads[0].heard = now_usec() - RESTING - 1;
    turn(&mut w, 100);
    assert!(w.core().gamepads.tick.is_none());
    let idle = w.core().idle_since();
    turn(&mut w, 100);
    assert_eq!(w.core().idle_since(), idle);
    // The hand is back.
    w.pad.axis(3, 32000);
    turn(&mut w, 100);
    assert!(w.core().gamepads.tick.is_some());
}

fn turn(w: &mut World, ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        w.events
            .dispatch(Some(Duration::from_millis(5)), &mut w.data)
            .unwrap();
        w.core().check_gamepads();
    }
}
