//! An app, a real worker and a whole desktop: the user takes windows out,
//! works in them, puts them back, and works inside the hidden screen.
use super::*;
use crate::agent::user::{Act, Keys};
use smithay::{
    backend::input::KeyState::{Pressed, Released},
    desktop::Window,
    input::pointer::{ButtonEvent, MotionEvent},
    reexports::wayland_server::{backend::DisconnectReason, Resource},
    utils::{IsAlive, SERIAL_COUNTER},
    wayland::selection::data_device::request_data_device_client_selection,
};

struct Desktop {
    events: calloop::EventLoop<'static, crate::CalloopData>,
    data: crate::CalloopData,
    manager: Arc<Manager>,
}

impl Desktop {
    fn new() -> Self {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = Display::new().unwrap();
        let display_handle = display.handle();
        let mut state = WorkspaceCore::new(&mut events, display);
        state.intro = crate::intro::IntroClock::new(Default::default(), true, Instant::now());
        crate::screenfit::desk::plug_dp3(&mut state, "DP-3");
        plug(
            &mut state,
            "DP-1",
            DP1_ID,
            (1920, 1080),
            Transform::_90,
            Scale::Integer(1),
            (0, 800),
        );
        let manager = state.shared.agents.clone();
        Self {
            events,
            data: crate::CalloopData {
                state,
                display_handle,
            },
            manager,
        }
    }

    /// One frame of the desktop and of the app.
    fn turn(&mut self, client: &mut Client) {
        self.events
            .dispatch(Duration::from_millis(2), &mut self.data)
            .unwrap();
        let state = &mut self.data.state;
        state.space.refresh();
        let output = state.space.outputs().next().unwrap().clone();
        for window in state.space.elements() {
            window.send_frame(&output, state.start_time.elapsed(), None, |_, _| {
                Some(output.clone())
            });
        }
        self.data.display_handle.flush_clients().unwrap();
        client.turn();
    }

    fn until(&mut self, client: &mut Client, what: &str, done: impl Fn(&Self, &Client) -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !done(self, client) {
            assert!(
                Instant::now() < end,
                "waited for {what}: {:?} {:?} {:?}",
                client.app.at,
                client.app.keys,
                client.app.buttons
            );
            self.turn(client);
        }
    }

    fn settle(&mut self, client: &mut Client) {
        let end = Instant::now() + Duration::from_millis(250);
        while Instant::now() < end {
            self.turn(client);
        }
    }

    fn windows(&self) -> Vec<Window> {
        let mut all: Vec<_> = self.data.state.space.elements().cloned().collect();
        for workspace in &self.data.state.workspaces {
            all.extend(workspace.stashed.iter().map(|(w, _)| w.clone()));
        }
        all.retain(|w| w.alive() && w.geometry().size.w > 0);
        all
    }

    fn size(&self) -> Option<(i32, i32)> {
        let size = self.windows().first()?.geometry().size;
        Some((size.w, size.h))
    }

    fn take(&mut self, client: &mut Client, id: &str, output: &str, workspace: usize) -> Window {
        let before = self.windows().len();
        let state = &mut self.data.state;
        assert!(state.take_agent_window(id, None, output.into(), workspace));
        self.until(client, "the window on the desktop", |d, _| {
            d.windows().len() > before && !d.data.state.has_pending_taken()
        });
        self.windows().pop().unwrap()
    }

    fn seen(&mut self, client: &mut Client, id: &str) -> usize {
        self.manager.look(id);
        self.until(client, "the list of windows", |d, _| {
            d.manager.seen(id).is_some()
        });
        self.manager.seen(id).unwrap().len()
    }

    fn pointer(&mut self, at: (f64, f64)) {
        let state = &mut self.data.state;
        let pointer = state.seat.get_pointer().unwrap();
        let under = state.pointer_surface_under(at.into());
        let event = MotionEvent {
            location: at.into(),
            serial: SERIAL_COUNTER.next_serial(),
            time: 1,
        };
        pointer.motion(state, under, &event);
        pointer.frame(state);
    }

    fn button(&mut self, down: bool) {
        use smithay::backend::input::ButtonState;
        let state = &mut self.data.state;
        let pointer = state.seat.get_pointer().unwrap();
        let event = ButtonEvent {
            button: 0x110,
            state: if down {
                ButtonState::Pressed
            } else {
                ButtonState::Released
            },
            serial: SERIAL_COUNTER.next_serial(),
            time: 1,
        };
        pointer.button(state, &event);
        pointer.frame(state);
        // A menu may only open in answer to input the desktop delivered.
        state.note_input_delivered(event.serial, pointer.current_focus());
    }

    fn key(&mut self, code: u32) {
        for state in [Pressed, Released] {
            let key = ("kbd".to_string(), code);
            self.data.state.route_keyboard_key(key, state, 0);
        }
    }
}

struct Client {
    conn: Connection,
    queue: wayland_client::EventQueue<App>,
    app: App,
    surface: WlSurface,
    xdg: xdg_surface::XdgSurface,
    top: XdgToplevel,
}

impl Client {
    fn map(path: &str, size: (i32, i32), color: u32) -> Self {
        let (conn, mut queue, mut app) = shm_client(path);
        let q = queue.handle();
        let seat = app.seat.clone().unwrap();
        seat.get_keyboard(&q, ());
        seat.get_pointer(&q, ());
        app.devices.as_ref().unwrap().get_data_device(&seat, &q, ());
        let (surface, xdg, top) = app.create(&q, false);
        top.set_app_id("org.example.Editor".into());
        top.set_title("Notes".into());
        queue.roundtrip(&mut app).unwrap();
        app.paint(&q, &surface, size.0, size.1, color);
        queue.roundtrip(&mut app).unwrap();
        queue.roundtrip(&mut app).unwrap();
        Self {
            conn,
            queue,
            app,
            surface,
            xdg,
            top,
        }
    }

    /// Never waits for the worker, which may wait for the desktop in turn.
    fn turn(&mut self) {
        self.queue.dispatch_pending(&mut self.app).unwrap();
        self.queue.flush().unwrap();
        if let Some(guard) = self.queue.prepare_read() {
            let mut fds = [PollFd::new(&self.conn, PollFlags::IN)];
            let wait = Timespec {
                tv_sec: 0,
                tv_nsec: 1_000_000,
            };
            if poll(&mut fds, Some(&wait)).unwrap() > 0 {
                guard.read().unwrap();
            }
        }
        self.queue.dispatch_pending(&mut self.app).unwrap();
    }

    fn paint(&self, size: (i32, i32), color: u32) {
        let q = self.queue.handle();
        self.app.paint(&q, &self.surface, size.0, size.1, color);
    }

    fn positioner(&self) -> xdg_positioner::XdgPositioner {
        let q = self.queue.handle();
        let pos = self.app.shell.as_ref().unwrap().create_positioner(&q, ());
        pos.set_size(64, 48);
        pos.set_anchor_rect(10, 20, 1, 1);
        pos.set_anchor(xdg_positioner::Anchor::TopLeft);
        pos.set_gravity(xdg_positioner::Gravity::BottomRight);
        pos
    }

    /// A menu that asks for the keyboard, as toolkits open them.
    fn menu(&self) -> (WlSurface, xdg_surface::XdgSurface, xdg_popup::XdgPopup) {
        let q = self.queue.handle();
        let surface = self.app.compositor.as_ref().unwrap().create_surface(&q, ());
        let shell = self.app.shell.as_ref().unwrap();
        let xdg = shell.get_xdg_surface(&surface, &q, ());
        let popup = xdg.get_popup(Some(&self.xdg), &self.positioner(), &q, ());
        popup.grab(self.app.seat.as_ref().unwrap(), 1);
        surface.commit();
        (surface, xdg, popup)
    }
}

/// A desktop with one app in one hidden screen.
fn scene() -> (Desktop, String, Client) {
    let desktop = Desktop::new();
    let (id, path) = start(&desktop.manager);
    let client = Client::map(&path, (400, 300), 0xff3366ff);
    (desktop, id, client)
}

fn list(manager: &Arc<Manager>, id: &str) -> serde_json::Value {
    serde_json::from_slice(&call(manager, "windows", id, "").unwrap()).unwrap()
}

fn typed(manager: &Arc<Manager>, id: &str, window: &serde_json::Value) -> Result<(), &'static str> {
    let (_caller, job) = input_request(
        manager,
        id,
        window["handle"].as_str().unwrap(),
        window["revision"].as_u64().unwrap_or(1),
        input::Gesture::Key("Enter".into()),
        false,
    )
    .unwrap();
    deliver(manager, id, job).map(|_| ())
}

#[test]
fn round_trip() {
    if !isolated("taken::round_trip") {
        return;
    }
    let (mut desk, id, mut client) = scene();
    let manager = desk.manager.clone();
    assert_eq!(desk.seen(&mut client, &id), 1);
    let window = desk.take(&mut client, &id, "DP-3", 0);
    assert_eq!(desk.size(), Some((400, 300)));
    let state = &desk.data.state;
    assert_eq!(
        crate::overview::window_metadata(&window),
        ("Notes".into(), "org.example.Editor".into())
    );
    assert_eq!(state.output_name_for_window(&window), "DP-3");
    // Force close and the memory page must find the app, never the worker.
    assert_eq!(state.client_pid_of(&window), std::process::id());
    assert_eq!(desk.seen(&mut client, &id), 0);

    // The agent can see that it is gone, and nothing more.
    let windows = list(&manager, &id);
    assert_eq!(windows[0]["taken"], true);
    let handle = windows[0]["handle"].as_str().unwrap().to_owned();
    assert_eq!(
        call(&manager, "screenshot", &id, &handle),
        Err("InvalidWindow")
    );

    // The new window has the keyboard. Its keys arrive once each.
    desk.settle(&mut client);
    client.app.keys.clear();
    desk.key(38);
    desk.until(&mut client, "the key", |_, c| c.app.keys.len() >= 2);
    assert_eq!(client.app.keys, [(30, true), (30, false)]);
    assert_eq!(typed(&manager, &id, &windows[0]), Err("UserInControl"));

    let at = desk.data.state.space.element_location(&window).unwrap();
    desk.pointer((f64::from(at.x) + 50.0, f64::from(at.y) + 40.0));
    desk.pointer((f64::from(at.x) + 60.0, f64::from(at.y) + 45.0));
    desk.button(true);
    desk.button(false);
    desk.until(&mut client, "the click", |_, c| c.app.buttons.len() >= 2);
    assert_eq!(client.app.buttons, [(0x110, true), (0x110, false)]);
    assert_eq!(client.app.at, Some((60.0, 45.0)));

    // The desktop takes over a drag, so the app never hears the release. The
    // next click must work all the same.
    client.app.buttons.clear();
    desk.button(true);
    desk.until(&mut client, "the press", |_, c| !c.app.buttons.is_empty());
    let pointer = desk.data.state.seat.get_pointer().unwrap();
    pointer.unset_grab(&mut desk.data.state, SERIAL_COUNTER.next_serial(), 1);
    desk.pointer((f64::from(at.x) - 60.0, f64::from(at.y) - 45.0));
    desk.button(false);
    desk.settle(&mut client);
    assert_eq!(client.app.buttons, [(0x110, true)]);
    desk.pointer((f64::from(at.x) + 50.0, f64::from(at.y) + 40.0));
    desk.button(true);
    desk.button(false);
    desk.until(&mut client, "the next click", |_, c| {
        c.app.buttons.len() >= 3
    });
    assert_eq!(
        client.app.buttons,
        [(0x110, true), (0x110, true), (0x110, false)]
    );

    // A size the desktop picks reaches the app, and its new picture comes back.
    let top = window.toplevel().unwrap().clone();
    top.with_pending_state(|s| s.size = Some((520, 410).into()));
    top.send_configure();
    desk.until(&mut client, "the size", |_, c| {
        c.app.size == Some((520, 410).into())
    });
    client.paint((520, 410), 0xff00ff00);
    desk.until(&mut client, "the new picture", |d, _| {
        d.size() == Some((520, 410))
    });

    // The lock stops agents, not the user's window.
    manager.set_lock(true);
    desk.settle(&mut client);
    client.paint((300, 200), 0xffff0000);
    desk.until(&mut client, "a picture while locked", |d, _| {
        d.size() == Some((300, 200))
    });
    assert_eq!(call(&manager, "windows", &id, ""), Err("Locked"));
    manager.set_lock(false);

    // Close asks the app.
    top.send_close();
    desk.until(&mut client, "the request to close", |_, c| {
        c.app.closes == 1
    });

    manager.put_back(&id, 1);
    desk.until(&mut client, "the window to leave", |d, _| {
        d.windows().is_empty()
    });
    assert_eq!(desk.seen(&mut client, &id), 1);
    let windows = list(&manager, &id);
    assert!(windows[0]["taken"].is_null());
    let end = Instant::now() + Duration::from_secs(5);
    while typed(&manager, &id, &list(&manager, &id)[0]).is_err() {
        assert!(Instant::now() < end, "the agent never got the window back");
        desk.turn(&mut client);
    }
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn placement() {
    if !isolated("taken::placement") {
        return;
    }
    let (mut desk, id, mut client) = scene();
    let q = client.queue.handle();
    let (second, _xdg, _top) = client.app.create(&q, false);
    desk.settle(&mut client);
    client.app.paint(&q, &second, 200, 100, 0xff00ff00);
    desk.settle(&mut client);
    let window = desk.take(&mut client, &id, "DP-1", 0);
    assert_eq!(desk.size(), Some((200, 100)));
    assert_eq!(desk.data.state.output_name_for_window(&window), "DP-1");
    let target = desk.data.state.workspaces.len() - 1;
    let stable = desk.data.state.workspaces[target].stable_id;
    assert_ne!(target, desk.data.state.active_workspace);
    let window = desk.take(&mut client, &id, "DP-3", target);
    let state = &desk.data.state;
    let at = state.workspace_of(&window).unwrap();
    assert_eq!(state.workspaces[at].stable_id, stable);
    call(&desk.manager, "stop", &id, "").unwrap();
}

/// A window on the desktop takes the keyboard, so only the user may open one.
#[test]
fn follows() {
    if !isolated("taken::follows") {
        return;
    }
    let mut desk = Desktop::new();
    let manager = desk.manager.clone();
    let (id, path) = start(&manager);
    // Core sees the test's process behind both, as if one had started the other.
    let mut hidden = Client::map(&path, (300, 200), 0xff00ff00);
    let mut client = Client::map(&path, (400, 300), 0xff3366ff);
    let window = desk.take(&mut client, &id, "DP-3", 0);
    let focus = |desk: &mut Desktop, client: &mut Client, on: bool| {
        let state = &mut desk.data.state;
        let target = on.then(|| window.toplevel().unwrap().wl_surface().clone());
        let keyboard = state.seat.get_keyboard().unwrap();
        keyboard.set_focus(state, target, SERIAL_COUNTER.next_serial());
        desk.settle(client);
    };
    // One of them opens another window. How many are on the desktop then?
    let open = |desk: &mut Desktop, client: &mut Client| {
        let q = client.queue.handle();
        let (surface, xdg, top) = client.app.create(&q, false);
        desk.settle(client);
        client.app.paint(&q, &surface, 200, 100, 0xffff0000);
        desk.settle(client);
        let count = desk.windows().len();
        top.destroy();
        xdg.destroy();
        surface.destroy();
        desk.until(client, "the window to close", |d, _| d.windows().len() == 1);
        count
    };
    focus(&mut desk, &mut client, true);
    for c in [&mut client, &mut hidden] {
        assert_eq!(open(&mut desk, c), 2, "the user just came here");
    }

    // The user works elsewhere, and the agent does something in a hidden app.
    focus(&mut desk, &mut client, false);
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        let all = list(&manager, &id);
        let mut all = all.as_array().unwrap().iter();
        let other = all.find(|w| w["taken"].is_null()).unwrap();
        if typed(&manager, &id, other).is_ok() {
            break;
        }
        assert!(Instant::now() < end, "the agent could not type");
        desk.turn(&mut client);
    }
    for c in [&mut client, &mut hidden] {
        assert_eq!(open(&mut desk, c), 1, "the agent typed");
    }

    focus(&mut desk, &mut client, true);
    desk.key(38);
    for c in [&mut client, &mut hidden] {
        assert_eq!(open(&mut desk, c), 2, "the user pressed a key");
    }

    // The window keeps the keyboard while the user works in Watch.
    desk.data.state.agent_open(&id, "DP-3").unwrap();
    desk.data.state.agent_take();
    desk.key(38);
    for c in [&mut client, &mut hidden] {
        assert_eq!(open(&mut desk, c), 1, "the user works in the hidden screen");
    }
    desk.data.state.agent_cancel();
    for c in [&mut client, &mut hidden] {
        assert_eq!(open(&mut desk, c), 1, "the user only closed Watch");
    }

    // A worker that was busy hears of the focus only after the user went to Watch.
    manager.take(&id, Keys::default()).unwrap();
    focus(&mut desk, &mut client, false);
    focus(&mut desk, &mut client, true);
    for c in [&mut client, &mut hidden] {
        assert_eq!(open(&mut desk, c), 1, "the focus came late");
    }
    manager.give();
    desk.settle(&mut client);
    client.app.keys.clear();
    desk.key(38);
    desk.settle(&mut client);
    assert_eq!(client.app.keys, [(30, true), (30, false)]);
    for c in [&mut client, &mut hidden] {
        assert_eq!(open(&mut desk, c), 2, "the user is back in the window");
    }

    // An app that runs already opens a window for what the agent starts.
    Manager::act(&mut manager.slot.lock().unwrap(), &id, &Act::Launch).unwrap();
    desk.key(38);
    for c in [&mut client, &mut hidden] {
        assert_eq!(open(&mut desk, c), 1, "the agent started an app");
    }
    call(&manager, "stop", &id, "").unwrap();
}

/// What the user copied elsewhere is for the app with the keyboard, and only
/// as long as it has it.
#[test]
fn clipboard() {
    if !isolated("taken::clipboard") {
        return;
    }
    let mut desk = Desktop::new();
    let manager = desk.manager.clone();
    let (id, path) = start(&manager);
    let mut hidden = Client::map(&path, (200, 100), 0xffff0000);
    let mut first = Client::map(&path, (400, 300), 0xff3366ff);
    let one = desk.take(&mut first, &id, "DP-3", 0);
    // It opens here because the user just did something in the other one.
    let mut second = Client::map(&path, (300, 200), 0xff00ff00);
    desk.until(&mut second, "the second window", |d, _| {
        d.windows().len() == 2
    });
    let two = desk.windows().into_iter().find(|w| *w != one).unwrap();
    let focus = |desk: &mut Desktop, client: &mut Client, window: Option<&Window>| {
        let state = &mut desk.data.state;
        let target = window.map(|w| w.toplevel().unwrap().wl_surface().clone());
        let keyboard = state.seat.get_keyboard().unwrap();
        keyboard.set_focus(state, target, SERIAL_COUNTER.next_serial());
        desk.settle(client);
        client.app.offers.last().cloned()
    };
    let read = |desk: &mut Desktop, client: &mut Client, offer: &WlDataOffer| {
        let (mut from, to) = UnixStream::pair().unwrap();
        from.set_nonblocking(true).unwrap();
        offer.receive("text/plain".into(), to.as_fd());
        client.queue.flush().unwrap();
        drop(to);
        let mut text = String::new();
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            let mut bytes = [0; 64];
            match from.read(&mut bytes) {
                Ok(0) => return text,
                Ok(n) => text.push_str(std::str::from_utf8(&bytes[..n]).unwrap()),
                Err(_) => {
                    assert!(Instant::now() < end, "the offer never ended");
                    desk.turn(client);
                }
            }
        }
    };
    focus(&mut desk, &mut first, None);
    desk.data
        .state
        .set_clipboard(crate::search_panel::Clipboard {
            text: "secret".into(),
            png: vec![],
        });
    let offer = focus(&mut desk, &mut first, Some(&one)).unwrap();
    assert_eq!(read(&mut desk, &mut first, &offer), "secret");
    // The other app may read it now, and the one before no longer.
    let other = focus(&mut desk, &mut second, Some(&two)).unwrap();
    assert_eq!(read(&mut desk, &mut second, &other), "secret");
    assert_eq!(read(&mut desk, &mut first, &offer), "");
    let offers = (first.app.offers.len(), second.app.offers.len());

    // Another window leaves, and the keyboard stays.
    manager.put_back(&id, 2);
    desk.settle(&mut first);
    second.app.keys.clear();
    desk.key(38);
    desk.settle(&mut second);
    assert_eq!(second.app.keys, [(30, true), (30, false)]);
    assert_eq!(read(&mut desk, &mut second, &other), "secret");

    // Then the window with the keyboard. None of them can read any more.
    manager.put_back(&id, 3);
    desk.settle(&mut second);
    assert_eq!(read(&mut desk, &mut second, &other), "");
    desk.settle(&mut first);
    desk.settle(&mut hidden);
    assert_eq!(second.app.selections.last(), Some(&false));
    assert_eq!((first.app.offers.len(), second.app.offers.len()), offers);
    assert!(hidden.app.offers.is_empty());
    call(&manager, "stop", &id, "").unwrap();
}

/// What the user copies in a window on the desktop is for the desktop. What the
/// agent copies is not.
#[test]
fn copies() {
    if !isolated("taken::copies") {
        return;
    }
    let mut desk = Desktop::new();
    let manager = desk.manager.clone();
    let (id, path) = start(&manager);
    let mut hidden = Client::map(&path, (200, 100), 0xffff0000);
    let mut client = Client::map(&path, (400, 300), 0xff3366ff);
    let window = desk.take(&mut client, &id, "DP-3", 0);
    let focus = |desk: &mut Desktop, client: &mut Client, on: bool| {
        let state = &mut desk.data.state;
        let target = on.then(|| window.toplevel().unwrap().wl_surface().clone());
        let keyboard = state.seat.get_keyboard().unwrap();
        keyboard.set_focus(state, target, SERIAL_COUNTER.next_serial());
        desk.settle(client);
    };
    let copy = |desk: &mut Desktop, client: &mut Client, text: &str| {
        let q = client.queue.handle();
        let (devices, seat) = (&client.app.devices, &client.app.seat);
        let devices = devices.as_ref().unwrap();
        let device = devices.get_data_device(seat.as_ref().unwrap(), &q, ());
        let source = devices.create_data_source(&q, text.to_owned());
        source.offer("text/plain".into());
        device.set_selection(Some(&source), client.app.enter.unwrap());
        desk.settle(client);
    };
    // Another app on the desktop pastes.
    let paste = |desk: &mut Desktop, client: &mut Client| {
        let (mut from, to) = UnixStream::pair().unwrap();
        from.set_nonblocking(true).unwrap();
        let seat = &desk.data.state.seat;
        let _ = request_data_device_client_selection(seat, "text/plain".into(), to.into());
        let mut text = String::new();
        let end = Instant::now() + Duration::from_secs(5);
        loop {
            match from.read_to_string(&mut text) {
                Ok(_) => return text,
                Err(_) => assert!(Instant::now() < end, "the paste never ended"),
            }
            desk.turn(client);
        }
    };
    focus(&mut desk, &mut client, true);
    copy(&mut desk, &mut client, "mine");
    assert_eq!(paste(&mut desk, &mut client), "mine");
    focus(&mut desk, &mut client, false);
    assert_eq!(paste(&mut desk, &mut client), "mine");
    desk.settle(&mut hidden);
    copy(&mut desk, &mut hidden, "the agent's");
    assert_eq!(paste(&mut desk, &mut hidden), "");
    // The next copy works again.
    focus(&mut desk, &mut client, true);
    copy(&mut desk, &mut client, "more");
    assert_eq!(paste(&mut desk, &mut client), "more");
    call(&manager, "stop", &id, "").unwrap();
}

/// The user and the agent share one pointer.
#[test]
fn points() {
    if !isolated("taken::points") {
        return;
    }
    let mut desk = Desktop::new();
    let manager = desk.manager.clone();
    let (id, path) = start(&manager);
    let mut hidden = Client::map(&path, (300, 200), 0xff00ff00);
    let mut client = Client::map(&path, (400, 300), 0xff3366ff);
    let window = desk.take(&mut client, &id, "DP-3", 0);
    let state = &mut desk.data.state;
    let keyboard = state.seat.get_keyboard().unwrap();
    keyboard.set_focus(state, None, SERIAL_COUNTER.next_serial());
    desk.settle(&mut client);
    // The newest window of the hidden screen, as the agent sees it now.
    let input = |action| {
        let all = list(&manager, &id);
        let mut all = all.as_array().unwrap().iter();
        let other = all.rfind(|w| w["taken"].is_null()).unwrap();
        input::Input {
            control_frame: None,
            window: other["handle"].as_str().unwrap().into(),
            revision: other["revision"].as_u64().unwrap(),
            action,
            picture: false,
        }
    };
    let click = || {
        let click = input(input::Gesture::Click {
            x: 20,
            y: 20,
            button: input::Button::Left,
        });
        let (window, revision) = (click.window, click.revision);
        let (_caller, job) =
            input_request(&manager, &id, &window, revision, click.action, false).unwrap();
        deliver(&manager, &id, job).map(|_| ())
    };
    assert_eq!(click(), Ok(()));
    desk.settle(&mut hidden);
    hidden.app.buttons.clear();
    // Only Voice holds something down.
    manager.live_watch(&id, Some((640, 1)));
    let hold = || {
        input(input::Gesture::Live(voice_protocol::live::Step::Hold {
            keys: vec!["w".into()],
            buttons: vec![voice_protocol::live::Button::Left],
            look: None,
            ms: 2000,
        }))
    };
    // It refuses while the worker of the hidden screen holds the lock.
    let end = Instant::now() + Duration::from_secs(5);
    let (reply, _cancel) = loop {
        match manager.live_input(&id, hold()) {
            Err("Busy") if Instant::now() < end => std::thread::yield_now(),
            asked => break asked.unwrap(),
        }
    };
    assert!(reply.recv_blocking().unwrap().is_ok());
    desk.until(&mut hidden, "the held button", |_, c| {
        !c.app.buttons.is_empty()
    });
    assert_eq!(hidden.app.keys, [(17, true)]);

    // The user's click comes in the same moment as the pointer.
    let at = desk.data.state.space.element_location(&window).unwrap();
    desk.pointer((f64::from(at.x) + 50.0, f64::from(at.y) + 40.0));
    desk.button(true);
    desk.button(false);
    desk.until(&mut client, "the click", |_, c| c.app.buttons.len() >= 2);
    desk.settle(&mut hidden);
    assert_eq!(client.app.buttons, [(0x110, true), (0x110, false)]);
    assert_eq!(hidden.app.buttons, [(0x110, true), (0x110, false)]);
    assert_eq!(hidden.app.keys, [(17, true), (17, false)]);
    assert_eq!(click(), Err("UserInControl"));
    desk.pointer((f64::from(at.x) - 60.0, f64::from(at.y) - 45.0));
    desk.settle(&mut client);
    assert_eq!(click(), Ok(()));

    // The desktop goes away while the user holds a button in the window.
    desk.pointer((f64::from(at.x) + 50.0, f64::from(at.y) + 40.0));
    desk.button(true);
    desk.until(&mut client, "the press", |_, c| c.app.buttons.len() >= 3);
    assert_eq!(click(), Err("UserInControl"));
    let worker = window.toplevel().unwrap().wl_surface().client().unwrap();
    let backend = desk.data.display_handle.backend_handle();
    backend.kill_client(worker.id(), DisconnectReason::ConnectionClosed);
    // The library clears a killed client away with the next event of any client,
    // and an idle desktop has none: another one comes and goes.
    let (ours, theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let other = std::sync::Arc::new(crate::state::ClientState::default());
    desk.data.display_handle.insert_client(ours, other).unwrap();
    drop(theirs);
    desk.until(&mut client, "the window to leave", |d, _| {
        d.windows().is_empty()
    });
    desk.settle(&mut client);
    assert_eq!(click(), Ok(()));
    call(&manager, "stop", &id, "").unwrap();
}

/// A window on the desktop keeps the keyboard while Watch is open. What the user
/// types there is for the hidden screen, and after it for the window again.
#[test]
fn watch_and_a_window() {
    if !isolated("taken::watch_and_a_window") {
        return;
    }
    let mut desk = Desktop::new();
    let manager = desk.manager.clone();
    let (id, path) = start(&manager);
    let mut hidden = Client::map(&path, (300, 200), 0xff00ff00);
    let mut client = Client::map(&path, (400, 300), 0xff3366ff);
    desk.take(&mut client, &id, "DP-3", 0);
    desk.settle(&mut client);
    desk.settle(&mut hidden);
    client.app.keys.clear();
    hidden.app.keys.clear();
    // Shift is down when Watch opens.
    let shift = |desk: &mut Desktop, state| {
        let key = ("kbd".to_string(), 50);
        desk.data.state.route_keyboard_key(key, state, 0);
    };
    shift(&mut desk, Pressed);
    desk.until(&mut client, "Shift", |_, c| !c.app.keys.is_empty());
    desk.data.state.agent_open(&id, "DP-3").unwrap();
    desk.data.state.agent_take();
    desk.key(38);
    desk.until(&mut hidden, "the key", |_, c| c.app.keys.len() >= 2);
    desk.settle(&mut client);
    assert_eq!(client.app.keys, [(42, true), (42, false)]);
    assert_eq!(hidden.app.keys, [(30, true), (30, false)]);

    shift(&mut desk, Released);
    // Super gives it back, and then Watch closes.
    desk.key(133);
    assert!(!desk.data.state.agent_controlled());
    desk.data.state.agent_cancel();
    desk.settle(&mut client);
    client.app.keys.clear();
    desk.key(38);
    desk.until(&mut client, "the next key", |_, c| c.app.keys.len() >= 2);
    desk.settle(&mut hidden);
    assert_eq!(client.app.keys, [(30, true), (30, false)]);
    assert_eq!(hidden.app.keys.len(), 2);
    let all = list(&manager, &id);
    let mut all = all.as_array().unwrap().iter();
    let other = all.find(|w| w["taken"].is_null()).unwrap();
    assert_eq!(typed(&manager, &id, other), Err("UserInControl"));
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn outlives() {
    if !isolated("taken::outlives") {
        return;
    }
    let (mut desk, id, mut client) = scene();
    let manager = desk.manager.clone();
    let (sub, _xdg, sub_top) = client.app.create(&client.queue.handle(), false);
    let window = desk.take(&mut client, &id, "DP-3", 0);
    call(&manager, "stop", &id, "").unwrap();
    // The agent has no run any more. The user still has the window.
    assert_eq!(call(&manager, "windows", &id, ""), Err("UnknownRun"));
    assert!(manager.screens().is_empty());
    assert_eq!(call(&manager, "list", "", "").unwrap(), b"");
    client.paint((350, 250), 0xff00ff00);
    desk.until(&mut client, "a picture after the stop", |d, _| {
        d.size() == Some((350, 250))
    });
    assert!(window.alive());
    // Its place is free for the next agent at once.
    let (next, _) = start(&manager);
    call(&manager, "stop", &next, "").unwrap();

    sub_top.destroy();
    sub.destroy();
    client.top.destroy();
    client.xdg.destroy();
    client.surface.destroy();
    desk.until(&mut client, "the window to close", |d, _| {
        d.windows().is_empty()
    });
    drop(client);
    let end = Instant::now() + Duration::from_secs(10);
    while !manager.slot.lock().unwrap().runs.is_empty() {
        assert!(Instant::now() < end, "the run stayed behind");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn menus() {
    if !isolated("taken::menus") {
        return;
    }
    let (mut desk, id, mut client) = scene();
    // On the hidden screen a menu stays open, so that an agent can use it.
    let (surface, xdg, popup) = client.menu();
    desk.until(&mut client, "the menu's place", |_, c| c.app.menu.is_some());
    assert_eq!(client.app.menu.take(), Some((10, 20, 64, 48)));
    let q = client.queue.handle();
    client.app.paint(&q, &surface, 64, 48, 0xffffffff);
    desk.settle(&mut client);
    assert_eq!(client.app.dismissed, 0);
    popup.destroy();
    xdg.destroy();
    surface.destroy();

    let window = desk.take(&mut client, &id, "DP-3", 0);
    desk.settle(&mut client);
    let at = desk.data.state.space.element_location(&window).unwrap();
    desk.pointer((f64::from(at.x) + 50.0, f64::from(at.y) + 100.0));
    desk.button(true);
    desk.button(false);
    desk.until(&mut client, "the click", |_, c| c.app.buttons.len() >= 2);
    let (surface, _xdg, _popup) = client.menu();
    desk.until(&mut client, "the menu's place", |_, c| c.app.menu.is_some());
    assert_eq!(client.app.menu.take(), Some((10, 20, 64, 48)));
    client.app.paint(&q, &surface, 64, 48, 0xffffffff);
    desk.until(&mut client, "the menu on the desktop", |_, _| {
        smithay::desktop::PopupManager::popups_for_surface(window.toplevel().unwrap().wl_surface())
            .any(|(p, _)| p.geometry().size == (64, 48).into())
    });
    // Clicks inside it count from its own corner.
    desk.pointer((f64::from(at.x) + 12.0, f64::from(at.y) + 23.0));
    desk.pointer((f64::from(at.x) + 15.0, f64::from(at.y) + 27.0));
    desk.until(&mut client, "motion in the menu", |_, c| {
        c.app.at == Some((5.0, 7.0))
    });
    assert_eq!(client.app.dismissed, 0);
    desk.data.state.dismiss_popup_grab();
    desk.until(&mut client, "the menu to close", |_, c| {
        c.app.dismissed == 1
    });
    call(&desk.manager, "stop", &id, "").unwrap();
}

#[test]
fn inside() {
    if !isolated("taken::inside") {
        return;
    }
    let (mut desk, id, mut client) = scene();
    let manager = desk.manager.clone();
    let windows = list(&manager, &id);
    let keys = || Keys {
        repeat: (30, 400),
        ..Default::default()
    };
    manager.take(&id, keys()).unwrap();
    assert_eq!(manager.take(&id, keys()), Err("Busy"));
    assert_eq!(typed(&manager, &id, &windows[0]), Err("UserInControl"));
    assert_eq!(call(&manager, "screenshot", &id, ""), Err("UserInControl"));
    let corner = ((1920 - 400) / 2, (1080 - 300) / 2);
    for (x, y) in [(30.0, 40.0), (70.0, 80.0)] {
        assert!(manager.user_act(&Act::Move {
            x: f64::from(corner.0) + x,
            y: f64::from(corner.1) + y,
            dx: 1.0,
            dy: 1.0,
        }));
    }
    for down in [true, false] {
        manager.user_act(&Act::Press {
            button: 0x111,
            down,
        });
        manager.user_act(&Act::Key { code: 38, down });
    }
    // Held when control ends, so the app must still see the release.
    manager.user_act(&Act::Key {
        code: 39,
        down: true,
    });
    desk.until(&mut client, "the keys", |_, c| c.app.keys.len() >= 3);
    assert_eq!(client.app.at, Some((70.0, 80.0)));
    assert_eq!(client.app.buttons, [(0x111, true), (0x111, false)]);
    manager.give();
    desk.until(&mut client, "the release", |_, c| c.app.keys.len() >= 4);
    assert_eq!(
        client.app.keys,
        [(30, true), (30, false), (31, true), (31, false)]
    );
    assert!(!manager.user_act(&Act::Look));
    let revision = list(&manager, &id);
    typed(&manager, &id, &revision[0]).unwrap();

    // The run's thread sends a `Give` that had no room before.
    manager.take(&id, keys()).unwrap();
    {
        let mut slot = manager.slot.lock().unwrap();
        slot.user = None;
        slot.runs.get_mut(&id).unwrap().desk.owed = vec![Act::Give];
        Manager::wake_all(&mut slot);
    }
    desk.until(&mut client, "the agent to go on", |_, _| {
        manager.slot.lock().unwrap().runs[&id].desk.owed.is_empty()
    });
    let revision = list(&manager, &id);
    typed(&manager, &id, &revision[0]).unwrap();

    // The user takes control while a picture is on its way to the agent.
    let taken = |_| {
        manager.take(&id, keys()).unwrap();
        Ok(())
    };
    let ask = |action, window: &str, input| {
        let reply = zbus::block_on(manager.request_inner(action, &id, window, input, taken));
        assert_eq!(manager.taken(), Some(id.clone()));
        manager.give();
        reply
    };
    assert_eq!(ask("screenshot", "", None), Err("UserInControl"));
    assert_eq!(ask("windows", "", None), Ok(()));
    let press = |picture| {
        let window = &list(&manager, &id)[0];
        let (handle, revision) = (&window["handle"], &window["revision"]);
        let (_caller, job) = input_request(
            &manager,
            &id,
            handle.as_str().unwrap(),
            revision.as_u64().unwrap(),
            input::Gesture::Key("Enter".into()),
            picture,
        )
        .unwrap();
        ask("input", "", Some(job))
    };
    assert_eq!(press(true), Err("InputSentButUserInControl"));
    assert_eq!(press(false), Ok(()));

    // The lock takes it away from the user as well, and so does a locked session.
    manager.take(&id, keys()).unwrap();
    manager.set_lock(true);
    assert_eq!(manager.taken(), None);
    assert_eq!(manager.take(&id, keys()), Err("Locked"));
    manager.set_lock(false);
    manager.take(&id, keys()).unwrap();
    manager.suspend(Suspension::LOCK, true);
    assert_eq!(manager.taken(), None);
    manager.suspend(Suspension::LOCK, false);
    call(&manager, "stop", &id, "").unwrap();
}

#[test]
fn a_slow_worker_still_hears_that_the_user_left() {
    let manager = Manager::default();
    manager.test_live_run("one", 1);
    let (ours, worker) = UnixDatagram::pair().unwrap();
    ours.set_nonblocking(true).unwrap();
    worker.set_nonblocking(true).unwrap();
    // Room for about ten messages.
    smithay::reexports::rustix::net::sockopt::set_socket_send_buffer_size(&ours, 4096).unwrap();
    let mut slot = manager.slot.lock().unwrap();
    slot.runs.get_mut("one").unwrap().desk.socket = Some(ours);
    drop(slot);
    manager.take("one", Keys::default()).unwrap();
    let motion = Act::Move {
        x: 1.0,
        y: 1.0,
        dx: 1.0,
        dy: 1.0,
    };
    let sent = (0..1000).take_while(|_| manager.user_act(&motion)).count();
    assert!((1..1000).contains(&sent), "{sent}");
    let key = |down| Act::Key { code: 38, down };
    assert!(manager.user_act(&key(true)));
    assert!(manager.user_act(&key(false)));
    manager.give();
    let mut buffer = vec![];
    let mut hear = || -> Vec<Act> {
        std::iter::from_fn(|| user::receive(&worker, &mut buffer).unwrap()).collect()
    };
    let heard = hear();
    assert_eq!(heard[heard.len() - 3..], [key(true), key(false), Act::Give]);

    // Keys can fill the queue as well. Then `Give` waits until it has room.
    manager.take("one", Keys::default()).unwrap();
    while manager.user_act(&key(true)) {}
    manager.give();
    assert_eq!(manager.taken(), None);
    assert_eq!(manager.take("one", Keys::default()), Err("Busy"));
    assert!(!hear().contains(&Act::Give));
    manager.take("one", Keys::default()).unwrap();
    assert_eq!(hear(), [Act::Give, Act::Take(Keys::default())]);
    manager.give();
    assert_eq!(hear(), [Act::Give]);
    assert!(!Manager::owes(&mut manager.slot.lock().unwrap(), "one"));
    assert!(hear().is_empty());

    // Stop never ends a run with a window on the desktop because its queue is
    // full. The agent's part of it ends as soon as there is room.
    let mut slot = manager.slot.lock().unwrap();
    let run = slot.runs.get_mut("one").unwrap();
    run.desk.out = 1;
    while user::send(run.desk.socket.as_ref().unwrap(), &motion).is_ok() {}
    assert!(run.keep());
    assert!(run.desk.kept);
    assert!(Manager::owes(&mut slot, "one"));
    assert!(!hear().contains(&Act::Keep));
    assert!(!Manager::owes(&mut slot, "one"));
    assert_eq!(hear(), [Act::Keep]);
    let run = slot.runs.get_mut("one").unwrap();
    assert!(run.keep());
    assert!(hear().is_empty());
    // A worker that is gone keeps nothing.
    run.desk.kept = false;
    // A program that another test starts right now can hold a copy of the socket.
    worker.shutdown(std::net::Shutdown::Both).unwrap();
    drop(worker);
    assert!(!run.keep());
}

#[test]
fn from_watch() {
    if !isolated("taken::from_watch") {
        return;
    }
    let (mut desk, id, mut client) = scene();
    let manager = desk.manager.clone();
    desk.data.state.agent_open(&id, "DP-3").unwrap();
    // Watching alone sends nothing.
    desk.key(39);
    desk.settle(&mut client);
    assert!(client.app.keys.is_empty());
    desk.data.state.agent_take();
    assert!(desk.data.state.agent_controlled());
    assert_eq!(manager.taken(), Some(id.clone()));
    // An agent asks to show a run and does not throw the user out.
    assert_eq!(desk.data.state.agent_open(&id, "DP-3"), Err("Busy"));
    assert!(desk.data.state.agent_controlled());
    // Escape belongs to the app now. Super is the way back.
    desk.key(9);
    desk.key(38);
    desk.until(&mut client, "the keys", |_, c| c.app.keys.len() >= 4);
    assert_eq!(
        client.app.keys,
        [(1, true), (1, false), (30, true), (30, false)]
    );
    assert!(desk.data.state.agent_watch.is_some());
    desk.key(133);
    assert!(!desk.data.state.agent_controlled());
    assert_eq!(manager.taken(), None);
    assert!(desk.data.state.agent_watch.is_some());
    desk.data.state.agent_open(&id, "DP-3").unwrap();
    desk.key(38);
    desk.settle(&mut client);
    assert_eq!(client.app.keys.len(), 4);

    // The button that brings the window out closes Watch.
    desk.data.state.agent_bring();
    desk.until(&mut client, "the window", |d, _| {
        !d.windows().is_empty() && d.data.state.agent_watch.is_none()
    });
    call(&manager, "stop", &id, "").unwrap();
}
