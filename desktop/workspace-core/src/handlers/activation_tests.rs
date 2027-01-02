//! Apps that ask to bring a window forward or to float above another app, over a real
//! socket pair.
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use smithay::output::Scale;
use smithay::reexports::rustix::fs::{memfd_create, MemfdFlags};
use smithay::reexports::wayland_protocols::ext::session_lock::v1::client::{
    ext_session_lock_manager_v1::ExtSessionLockManagerV1,
    ext_session_lock_v1::{self, ExtSessionLockV1},
};
use smithay::reexports::wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::{self, XdgActivationTokenV1},
    xdg_activation_v1::XdgActivationV1,
};
use smithay::reexports::wayland_protocols::xdg::dialog::v1::client::{
    xdg_dialog_v1::XdgDialogV1, xdg_wm_dialog_v1::XdgWmDialogV1,
};
use smithay::reexports::wayland_protocols::xdg::foreign::zv2::client::{
    zxdg_exported_v2::{self, ZxdgExportedV2},
    zxdg_exporter_v2::ZxdgExporterV2,
    zxdg_imported_v2::ZxdgImportedV2,
    zxdg_importer_v2::ZxdgImporterV2,
};
use smithay::reexports::wayland_protocols::xdg::shell::client::{
    xdg_popup::XdgPopup,
    xdg_positioner::XdgPositioner,
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::XdgWmBase,
};
use smithay::reexports::wayland_server::{Display, Resource};
use smithay::utils::Transform;
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_region::WlRegion, wl_registry, wl_shm,
    wl_shm_pool::WlShmPool, wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

use crate::screenfit::desk::{plug, DP1_ID};
use crate::state::{ClientState, WorkspaceCore};

mod waiting;

#[derive(Default)]
struct App {
    compositor: Option<WlCompositor>,
    shell: Option<XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    activation: Option<XdgActivationV1>,
    token: Option<String>,
    latest: Option<XdgSurface>,
    toplevel: Option<XdgToplevel>,
    exporter: Option<ZxdgExporterV2>,
    importer: Option<ZxdgImporterV2>,
    dialogs: Option<XdgWmDialogV1>,
    locker: Option<ExtSessionLockManagerV1>,
    locked: bool,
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
                "xdg_wm_base" => app.shell = Some(reg.bind(name, 2, q, ())),
                "wl_shm" => app.shm = Some(reg.bind(name, 1, q, ())),
                "xdg_activation_v1" => app.activation = Some(reg.bind(name, 1, q, ())),
                "zxdg_exporter_v2" => app.exporter = Some(reg.bind(name, 1, q, ())),
                "zxdg_importer_v2" => app.importer = Some(reg.bind(name, 1, q, ())),
                "xdg_wm_dialog_v1" => app.dialogs = Some(reg.bind(name, 1, q, ())),
                "ext_session_lock_manager_v1" => app.locker = Some(reg.bind(name, 1, q, ())),
                _ => {}
            }
        }
    }
}
impl Dispatch<ZxdgExportedV2, ()> for App {
    fn event(
        app: &mut Self,
        _: &ZxdgExportedV2,
        event: zxdg_exported_v2::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_exported_v2::Event::Handle { handle } = event {
            app.token = Some(handle);
        }
    }
}
impl Dispatch<ExtSessionLockV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &ExtSessionLockV1,
        event: ext_session_lock_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        app.locked = matches!(event, ext_session_lock_v1::Event::Locked);
    }
}
impl Dispatch<XdgSurface, ()> for App {
    fn event(
        _: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}
impl Dispatch<XdgActivationTokenV1, ()> for App {
    fn event(
        app: &mut Self,
        _: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            app.token = Some(token);
        }
    }
}
macro_rules! noop { ($($t:ty),*) => { $(wayland_client::delegate_noop!(App: ignore $t);)* } }
noop!(
    WlCompositor,
    WlRegion,
    WlSurface,
    wl_shm::WlShm,
    WlShmPool,
    WlBuffer,
    XdgWmBase,
    XdgToplevel,
    XdgPositioner,
    XdgPopup,
    XdgActivationV1,
    ZxdgExporterV2,
    ZxdgImporterV2,
    ZxdgImportedV2,
    XdgWmDialogV1,
    XdgDialogV1,
    ExtSessionLockManagerV1
);

struct Peer {
    conn: Connection,
    queue: EventQueue<App>,
    app: App,
}

struct Desk {
    events: calloop::EventLoop<'static, crate::CalloopData>,
    data: crate::CalloopData,
}

impl Desk {
    fn new() -> Self {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = Display::new().unwrap();
        let display_handle = display.handle();
        let mut state = WorkspaceCore::new(&mut events, display);
        plug(
            &mut state,
            "DP-1",
            DP1_ID,
            (1600, 1000),
            Transform::Normal,
            Scale::Integer(1),
            (0, 0),
        );
        state.intro.lift(Instant::now());
        Self {
            events,
            data: crate::CalloopData {
                state,
                display_handle,
            },
        }
    }

    /// A program that runs outside of a sandbox.
    fn app(&mut self) -> Peer {
        self.connect(ClientState {
            layer_shell_allowed: true,
            ..Default::default()
        })
    }

    fn connect(&mut self, state: ClientState) -> Peer {
        let (server, client) = UnixStream::pair().unwrap();
        self.data
            .display_handle
            .insert_client(server, Arc::new(state))
            .unwrap();
        self.peer(client)
    }

    /// The lock screen.
    fn locker(&mut self) -> Peer {
        let (server, client) = UnixStream::pair().unwrap();
        self.data.state.register_locker(server).unwrap();
        self.peer(client)
    }

    fn peer(&mut self, client: UnixStream) -> Peer {
        let conn = Connection::from_socket(client).unwrap();
        let queue = conn.new_event_queue();
        conn.display().get_registry(&queue.handle(), ());
        let mut peer = Peer {
            conn,
            queue,
            app: App::default(),
        };
        self.pump(&mut peer);
        peer
    }

    fn pump(&mut self, p: &mut Peer) {
        for _ in 0..6 {
            p.conn.flush().unwrap();
            self.events
                .dispatch(Duration::ZERO, &mut self.data)
                .unwrap();
            self.data.display_handle.flush_clients().unwrap();
            if let Some(read) = p.conn.prepare_read() {
                let _ = read.read();
            }
            p.queue.dispatch_pending(&mut p.app).unwrap();
        }
    }

    /// A window, and its id in the shell.
    fn window(&mut self, p: &mut Peer) -> (WlSurface, u32) {
        let surface = self.quiet_window(p, |_, _| {});
        (surface, self.front().expect("a new window gets the focus"))
    }

    /// A window that may not get the focus. The app does `first` before it draws.
    fn quiet_window(&mut self, p: &mut Peer, first: impl FnOnce(&App, &XdgToplevel)) -> WlSurface {
        let q = p.queue.handle();
        let surface = p.app.compositor.as_ref().unwrap().create_surface(&q, ());
        let xdg = p
            .app
            .shell
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &q, ());
        p.app.toplevel = Some(xdg.get_toplevel(&q, ()));
        p.app.latest = Some(xdg);
        first(&p.app, p.app.toplevel.as_ref().unwrap());
        surface.commit();
        self.pump(p);
        waiting::draw(self, p, &surface);
        surface
    }

    /// Opens a menu in the latest window of `p`. It gets the keyboard.
    fn menu(&mut self, p: &mut Peer) {
        let q = p.queue.handle();
        let shell = p.app.shell.as_ref().unwrap();
        let place = shell.create_positioner(&q, ());
        place.set_size(120, 80);
        place.set_anchor_rect(0, 0, 40, 24);
        let surface = p.app.compositor.as_ref().unwrap().create_surface(&q, ());
        shell
            .get_xdg_surface(&surface, &q, ())
            .get_popup(p.app.latest.as_ref(), &place, &q, ());
        surface.commit();
        self.pump(p);
        let window = self.data.state.focused_window().unwrap();
        let window = window.toplevel().unwrap().wl_surface().clone();
        let (menu, _) = smithay::desktop::PopupManager::popups_for_surface(&window)
            .next()
            .unwrap();
        let keyboard = self.data.state.seat.get_keyboard().unwrap();
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        keyboard.set_focus(
            &mut self.data.state,
            Some(menu.wl_surface().clone()),
            serial,
        );
        assert_eq!(self.front(), None);
    }

    /// The id of the window that has the keyboard.
    fn front(&self) -> Option<u32> {
        let window = self.data.state.focused_window()?;
        Some(crate::layout::window_state(&window)?.id as u32)
    }

    /// The user clicks or types in window `id`, `ago` before now.
    fn press(&mut self, id: u32, ago: Duration) {
        self.data.state.focus_window_by_id(id);
        let surface = self.data.state.focused_window().unwrap();
        let client = surface.toplevel().unwrap().wl_surface().client().unwrap();
        self.data
            .state
            .recent_inputs
            .record(1, client.id(), Instant::now() - ago);
    }

    /// A real click, on the way every button event takes.
    fn click(&mut self, id: u32) {
        self.press(id, NOW);
        let state = &mut self.data.state;
        let focus = state.focused_window().unwrap();
        let focus = focus.toplevel().unwrap().wl_surface().clone();
        state.recent_inputs.begin_event(true);
        state.note_button_delivered(2.into(), crate::inputserial::ButtonGrab::None, Some(focus));
        state.recent_inputs.end_event();
    }

    /// A mouse button, as the input devices send it.
    fn button(state: &mut WorkspaceCore, pressed: bool) {
        use crate::gamepad::backend::{Button, PadBackend, PadDevice, PadEvent};
        state.process_input_event::<PadBackend>(
            smithay::backend::input::InputEvent::PointerButton {
                event: PadEvent {
                    device: PadDevice("mouse".into()),
                    usec: 0,
                    what: Button {
                        code: 0x110,
                        pressed,
                    },
                },
            },
        );
    }

    fn token(&mut self, p: &mut Peer) -> String {
        let q = p.queue.handle();
        let token = p
            .app
            .activation
            .as_ref()
            .unwrap()
            .get_activation_token(&q, ());
        token.commit();
        self.pump(p);
        p.app.token.take().unwrap()
    }

    fn activate(&mut self, p: &mut Peer, token: String, surface: &WlSurface) {
        p.app.activation.as_ref().unwrap().activate(token, surface);
        self.pump(p);
    }
}

const NOW: Duration = Duration::ZERO;

#[test]
fn an_app_shows_the_window_it_already_has() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let (settings, settings_id) = desk.window(&mut app);
    let (_main, main_id) = desk.window(&mut app);
    desk.press(main_id, NOW);
    let token = desk.token(&mut app);
    desk.activate(&mut app, token, &settings);
    assert_eq!(desk.front(), Some(settings_id));
}

#[test]
fn a_minimised_window_and_one_on_another_workspace_come_too() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let (settings, settings_id) = desk.window(&mut app);
    let window = desk.data.state.focused_window().unwrap();
    let (_main, main_id) = desk.window(&mut app);
    assert!(desk.data.state.minimize_window(&window));
    desk.press(main_id, NOW);
    let token = desk.token(&mut app);
    desk.activate(&mut app, token, &settings);
    assert_eq!(desk.front(), Some(settings_id));

    let home = desk.data.state.active_workspace;
    desk.data.state.activate_workspace(home as u32 + 1);
    let (_other, other_id) = desk.window(&mut app);
    assert_ne!(desk.data.state.active_workspace, home);
    desk.press(other_id, NOW);
    let token = desk.token(&mut app);
    desk.activate(&mut app, token, &settings);
    assert_eq!(desk.front(), Some(settings_id));
    assert_eq!(desk.data.state.active_workspace, home);
}

#[test]
fn an_app_hands_over_to_another_one() {
    let mut desk = Desk::new();
    let mut browser = desk.app();
    let (page, page_id) = desk.window(&mut browser);
    let mut chat = desk.app();
    let (_chat, chat_id) = desk.window(&mut chat);
    desk.press(chat_id, NOW);
    let token = desk.token(&mut chat);
    desk.activate(&mut browser, token, &page);
    assert_eq!(desk.front(), Some(page_id));
}

#[test]
fn a_settings_row_from_the_search_brings_the_open_window() {
    let mut desk = Desk::new();
    let mut settings = desk.app();
    let (window, settings_id) = desk.window(&mut settings);
    let mut editor = desk.app();
    let (_editor, editor_id) = desk.window(&mut editor);
    desk.press(editor_id, NOW);
    // The overview keeps the Enter that picks the row, so no app receives it.
    desk.data.state.recent_inputs.begin_event(true);
    desk.data.state.recent_inputs.end_event();
    desk.data.state.pick_settings("sound", None);
    let token = desk.token(&mut settings);
    desk.activate(&mut settings, token, &window);
    assert_eq!(desk.front(), Some(settings_id));
}

#[test]
fn no_window_comes_in_front_of_what_the_user_does() {
    let mut desk = Desk::new();
    let mut pushy = desk.app();
    let (popup, popup_id) = desk.window(&mut pushy);
    let mut editor = desk.app();
    let (_editor, editor_id) = desk.window(&mut editor);

    // The user never touched the pushy app.
    desk.press(editor_id, NOW);
    let token = desk.token(&mut pushy);
    desk.activate(&mut pushy, token, &popup);
    assert_eq!(desk.front(), Some(editor_id));

    // They did, and then went on in the editor. The token is from before.
    desk.press(popup_id, NOW);
    let token = desk.token(&mut pushy);
    desk.press(editor_id, NOW);
    desk.activate(&mut pushy, token, &popup);
    assert_eq!(desk.front(), Some(editor_id));

    // A press from long ago, with the keyboard elsewhere by now.
    desk.press(popup_id, Duration::from_secs(11));
    desk.data.state.focus_window_by_id(editor_id);
    let token = desk.token(&mut pushy);
    desk.activate(&mut pushy, token, &popup);
    assert_eq!(desk.front(), Some(editor_id));
}

#[test]
fn a_token_works_once_and_not_on_a_locked_screen() {
    let mut desk = Desk::new();
    let mut app = desk.app();
    let (settings, settings_id) = desk.window(&mut app);
    let (_main, main_id) = desk.window(&mut app);
    desk.press(main_id, NOW);
    let token = desk.token(&mut app);
    desk.activate(&mut app, token.clone(), &settings);
    assert_eq!(desk.front(), Some(settings_id));
    desk.press(main_id, NOW);
    desk.activate(&mut app, token, &settings);
    assert_eq!(desk.front(), Some(main_id));

    let token = desk.token(&mut app);
    desk.data.state.lock.active = Some(1);
    desk.activate(&mut app, token, &settings);
    assert_eq!(desk.front(), Some(main_id));
}

#[test]
fn another_app_answers_a_click() {
    let mut desk = Desk::new();
    let mut editor = desk.app();
    let (log, log_id) = desk.window(&mut editor);
    let minimised = desk.data.state.focused_window().unwrap();
    let mut game = desk.app();
    let (_tool, tool_id) = desk.window(&mut game);
    assert!(desk.data.state.minimize_window(&minimised));

    // The tool opened a file in the editor, which asks with a token of its own.
    desk.click(tool_id);
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    assert_eq!(desk.front(), Some(log_id));

    // One click has one answer.
    desk.click(tool_id);
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    desk.data.state.focus_window_by_id(tool_id);
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    assert_eq!(desk.front(), Some(tool_id));

    // Not once the user types on in the tool.
    desk.click(tool_id);
    desk.data.state.recent_inputs.begin_event(true);
    desk.data.state.recent_inputs.end_event();
    desk.press(tool_id, NOW);
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    assert_eq!(desk.front(), Some(tool_id));

    // Nor over a fullscreen game, which is clicked all the time.
    let window = desk.data.state.focused_window().unwrap();
    window.toplevel().unwrap().with_pending_state(|s| {
        s.states.set(
            smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Fullscreen,
        );
    });
    desk.click(tool_id);
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    assert_eq!(desk.front(), Some(tool_id));

    // Also while a menu of that game is open.
    desk.click(tool_id);
    desk.menu(&mut game);
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    assert_ne!(desk.front(), Some(log_id));
}

#[test]
fn a_window_waits_until_the_launcher_or_the_overview_has_closed() {
    let mut desk = Desk::new();
    let mut editor = desk.app();
    let (log, log_id) = desk.window(&mut editor);
    let mut launcher = desk.app();
    let (_launcher, launcher_id) = desk.window(&mut launcher);

    // Enter in the launcher started an app that already runs.
    desk.click(launcher_id);
    let window = desk.data.state.focused_window().unwrap();
    let layer = window.toplevel().unwrap().wl_surface().clone();
    desk.data.state.focused_layer = Some(layer.clone());
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    assert_eq!(desk.front(), Some(launcher_id));
    desk.data.state.refresh_layer_keyboard_focus();
    desk.pump(&mut editor);
    assert_eq!(desk.front(), Some(log_id));

    // One that asked long before the launcher closes stays where it is.
    desk.click(launcher_id);
    desk.data.state.focused_layer = Some(layer);
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    let waiting = desk.data.state.pending_forward.as_mut().unwrap();
    waiting.1 -= Duration::from_secs(4);
    desk.data.state.refresh_layer_keyboard_focus();
    desk.pump(&mut editor);
    assert_ne!(desk.front(), Some(log_id));

    desk.click(launcher_id);
    desk.data.state.set_overview(true, true);
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    assert!(desk.data.state.overview_showing());
    desk.data.state.set_overview(false, true);
    desk.pump(&mut editor);
    assert_eq!(desk.front(), Some(log_id));

    // The user chose another workspace in the overview meanwhile.
    let (_other, other_id) = desk.window(&mut launcher);
    desk.click(other_id);
    desk.data.state.set_overview(true, true);
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    assert!(desk.data.state.pending_forward.is_some());
    let next = desk.data.state.active_workspace as u32 + 1;
    desk.data.state.activate_workspace(next);
    desk.data.state.set_overview(false, true);
    desk.pump(&mut editor);
    assert_eq!(desk.data.state.active_workspace as u32, next);
    assert_ne!(desk.front(), Some(log_id));

    // A request that waits ends with the next press, not with a release.
    desk.data.state.pending_forward = Some((log_id, Instant::now()));
    Desk::button(&mut desk.data.state, false);
    assert!(desk.data.state.pending_forward.is_some());
    Desk::button(&mut desk.data.state, true);
    assert!(desk.data.state.pending_forward.is_none());
}

#[test]
fn a_click_that_the_app_answered_itself_is_used_up() {
    let mut desk = Desk::new();
    let mut editor = desk.app();
    let (log, _) = desk.window(&mut editor);
    let mut tool = desk.app();
    let (second, second_id) = desk.window(&mut tool);
    let (_tool, tool_id) = desk.window(&mut tool);
    desk.click(tool_id);
    let token = desk.token(&mut tool);
    desk.activate(&mut tool, token, &second);
    assert_eq!(desk.front(), Some(second_id));
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    assert_eq!(desk.front(), Some(second_id));
}

#[test]
fn a_press_right_after_the_request_drops_it() {
    let mut desk = Desk::new();
    let mut editor = desk.app();
    let (log, log_id) = desk.window(&mut editor);
    let minimised = desk.data.state.focused_window().unwrap();
    let mut tool = desk.app();
    let (_tool, tool_id) = desk.window(&mut tool);
    assert!(desk.data.state.minimize_window(&minimised));
    for overview in [false, true] {
        desk.click(tool_id);
        desk.data.state.set_overview(overview, true);
        let token = desk.token(&mut editor);
        // Runs after the request arrived and before the window would come.
        desk.data
            .state
            .loop_handle
            .insert_idle(|data| Desk::button(&mut data.state, true));
        desk.activate(&mut editor, token, &log);
        assert!(desk.data.state.pending_forward.is_none());
        desk.data.state.set_overview(false, true);
        desk.pump(&mut editor);
        assert_ne!(desk.front(), Some(log_id));
    }
}

#[test]
fn waiting_does_not_add_time() {
    let mut desk = Desk::new();
    let mut editor = desk.app();
    let (log, _) = desk.window(&mut editor);
    let mut tool = desk.app();
    let (_tool, tool_id) = desk.window(&mut tool);
    desk.click(tool_id);
    let click = Instant::now() - Duration::from_secs(2);
    desk.data.state.recent_inputs.expect_answer(click);
    desk.data.state.set_overview(true, true);
    let token = desk.token(&mut editor);
    desk.activate(&mut editor, token, &log);
    let (_, until) = desk.data.state.pending_forward.unwrap();
    assert_eq!(until, click + crate::inputserial::CLICK_ANSWER);
}

#[test]
fn a_portal_puts_its_window_above_the_app_that_called() {
    let mut desk = Desk::new();
    let tiled = crate::layout::LayoutKind::from_mode("mixed").unwrap();
    desk.data.state.set_workspace_layout(0, tiled);
    let mut app = desk.app();
    let (called, _) = desk.window(&mut app);
    let q = app.queue.handle();
    let exporter = app.app.exporter.as_ref().unwrap();
    exporter.export_toplevel(&called, &q, ());
    desk.pump(&mut app);
    let handle = app.app.token.take().unwrap();
    let under = desk.data.state.focused_window().unwrap();

    let mut portal = desk.app();
    let (dialog, _) = desk.window(&mut portal);
    let above = desk.data.state.focused_window().unwrap();
    assert!(!desk.data.state.window_floats(&above));
    let importer = portal.app.importer.clone().unwrap();
    // A made up name changes nothing.
    importer
        .import_toplevel("made up".into(), &portal.queue.handle(), ())
        .set_parent_of(&dialog);
    desk.pump(&mut portal);
    assert_eq!(above.toplevel().unwrap().parent(), None);
    let named = importer.import_toplevel(handle, &portal.queue.handle(), ());
    named.set_parent_of(&dialog);
    dialog.commit();
    desk.pump(&mut portal);
    let parent = above.toplevel().unwrap().parent();
    assert_eq!(
        parent.as_ref(),
        Some(under.toplevel().unwrap().wl_surface())
    );
    assert!(desk.data.state.window_floats(&above));
}

/// Fails if `test` stands still after it has called what it is given. Before that it may take
/// long, because a new desktop reads files. The thread of one that waits for itself can't be
/// ended, so it stays until the program ends.
fn in_time(test: fn(&dyn Fn())) {
    use std::sync::mpsc::{channel, RecvTimeoutError::Timeout};
    let (tell, wait) = channel();
    let thread = std::thread::spawn(move || {
        test(&|| tell.send(()).unwrap());
    });
    if wait.recv().is_ok() && wait.recv_timeout(Duration::from_secs(30)) == Err(Timeout) {
        panic!("the desktop stands still");
    }
    thread.join().unwrap();
}

#[test]
fn a_window_that_names_itself_as_its_parent_gets_none() {
    in_time(|from_here| {
        let mut desk = Desk::new();
        let mut app = desk.app();
        let (surface, id) = desk.window(&mut app);
        let q = app.queue.handle();
        let exporter = app.app.exporter.clone().unwrap();
        exporter.export_toplevel(&surface, &q, ());
        desk.pump(&mut app);
        let handle = app.app.token.take().unwrap();
        let importer = app.app.importer.clone().unwrap();
        from_here();
        importer
            .import_toplevel(handle, &q, ())
            .set_parent_of(&surface);
        surface.commit();
        desk.pump(&mut app);
        let window = desk.data.state.focused_window().unwrap();
        assert_eq!(window.toplevel().unwrap().parent(), None);
        // The desktop goes on.
        let (_, other) = desk.window(&mut app);
        assert_ne!(id, other);
    });
}

#[test]
fn only_a_window_can_be_exported() {
    for popup in [false, true] {
        let mut desk = Desk::new();
        let mut app = desk.app();
        desk.window(&mut app);
        let q = app.queue.handle();
        let surface = app.app.compositor.as_ref().unwrap().create_surface(&q, ());
        if popup {
            let shell = app.app.shell.as_ref().unwrap();
            let place = shell.create_positioner(&q, ());
            place.set_size(120, 80);
            place.set_anchor_rect(0, 0, 40, 24);
            shell.get_xdg_surface(&surface, &q, ()).get_popup(
                app.app.latest.as_ref(),
                &place,
                &q,
                (),
            );
        }
        app.app
            .exporter
            .as_ref()
            .unwrap()
            .export_toplevel(&surface, &q, ());
        app.conn.flush().unwrap();
        for _ in 0..3 {
            desk.events
                .dispatch(Duration::ZERO, &mut desk.data)
                .unwrap();
            desk.data.display_handle.flush_clients().unwrap();
        }
        for _ in 0..3 {
            if let Some(read) = app.conn.prepare_read() {
                let _ = read.read();
            }
            let _ = app.queue.dispatch_pending(&mut app.app);
        }
        let error = app.conn.protocol_error().expect("an error");
        assert_eq!(
            (error.object_interface.as_str(), error.code),
            ("zxdg_exporter_v2", 0),
            "popup: {popup}"
        );
        assert_eq!(app.app.token, None);
        // The others go on.
        let mut next = desk.app();
        desk.window(&mut next);
    }
}

#[test]
fn a_sandboxed_app_can_be_a_parent_but_not_name_one() {
    let mut desk = Desk::new();
    let app = desk.connect(ClientState::default());
    assert!(app.app.exporter.is_some());
    assert!(app.app.importer.is_none());
    let native = desk.app();
    assert!(native.app.exporter.is_some() && native.app.importer.is_some());
}

#[test]
fn the_file_picker_floats_without_a_parent() {
    let mut desk = Desk::new();
    let tiled = crate::layout::LayoutKind::from_mode("mixed").unwrap();
    desk.data.state.set_workspace_layout(0, tiled);
    let mut picker = desk.app();
    let (surface, _) = desk.window(&mut picker);
    let window = desk.data.state.focused_window().unwrap();
    let toplevel = picker.app.toplevel.clone().unwrap();
    toplevel.set_app_id("org.example.App".into());
    surface.commit();
    desk.pump(&mut picker);
    assert!(!desk.data.state.window_floats(&window));
    toplevel.set_app_id("org.workspacedesktop.Picker".into());
    surface.commit();
    desk.pump(&mut picker);
    assert!(desk.data.state.window_floats(&window));
}
