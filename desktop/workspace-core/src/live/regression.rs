use super::*;
use crate::screenfit::desk::{plug, DP1_ID};
use crate::state::ClientState;
use controls::fake;
use smithay::output::Scale;
use smithay::reexports::rustix::fs::{memfd_create, MemfdFlags};
use smithay::reexports::wayland_protocols::wp::text_input::zv3::client::{
    zwp_text_input_manager_v3::ZwpTextInputManagerV3 as Tim,
    zwp_text_input_v3::ZwpTextInputV3 as Ti,
};
use smithay::reexports::wayland_protocols::xdg::shell::client::{
    xdg_popup, xdg_positioner::XdgPositioner, xdg_surface, xdg_toplevel::XdgToplevel,
    xdg_wm_base::XdgWmBase,
};
use smithay::reexports::wayland_server::Display;
use smithay::utils::Transform;
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::sync::Arc;
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_pointer, wl_registry, wl_seat::WlSeat,
    wl_shm, wl_shm_pool::WlShmPool, wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};

#[derive(Default)]
struct App {
    comp: Option<WlCompositor>,
    shell: Option<XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    seat: Option<WlSeat>,
    tim: Option<Tim>,
    button: Option<u32>,
    presses: usize,
    popup_done: usize,
    text_done: Vec<u32>,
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
        if let wl_registry::Event::Global {
            name, interface, ..
        } = e
        {
            match interface.as_str() {
                "wl_compositor" => a.comp = Some(r.bind(name, 4, q, ())),
                "xdg_wm_base" => a.shell = Some(r.bind(name, 2, q, ())),
                "wl_shm" => a.shm = Some(r.bind(name, 1, q, ())),
                "wl_seat" => a.seat = Some(r.bind(name, 5, q, ())),
                "zwp_text_input_manager_v3" => a.tim = Some(r.bind(name, 1, q, ())),
                _ => {}
            }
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
impl Dispatch<xdg_popup::XdgPopup, ()> for App {
    fn event(
        a: &mut Self,
        _: &xdg_popup::XdgPopup,
        e: xdg_popup::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_popup::Event::PopupDone = e {
            a.popup_done += 1;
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
        if let wl_pointer::Event::Button { serial, state, .. } = e {
            if state == wayland_client::WEnum::Value(wl_pointer::ButtonState::Pressed) {
                a.button = Some(serial);
                a.presses += 1;
            }
        }
    }
}
macro_rules! noop { ($($t:ty),*) => { $(wayland_client::delegate_noop!(App: ignore $t);)* } }
noop!(
    WlCompositor,
    WlSurface,
    wl_shm::WlShm,
    WlShmPool,
    WlBuffer,
    XdgWmBase,
    XdgToplevel,
    XdgPositioner,
    WlSeat,
    Tim
);
impl Dispatch<Ti, ()> for App {
    fn event(
        a: &mut Self,
        _: &Ti,
        e:smithay::reexports::wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use smithay::reexports::wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::Event;
        if let Event::Done { serial } = e {
            a.text_done.push(serial);
        }
    }
}

mod hostile;
mod limits;
mod stay;
mod stop;

struct Peer {
    conn: Connection,
    queue: EventQueue<App>,
    app: App,
    _reg: wl_registry::WlRegistry,
}
struct World {
    events: calloop::EventLoop<'static, crate::CalloopData>,
    data: crate::CalloopData,
}
impl World {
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
        state.live.settings = Settings {
            enabled: true,
            real: Real::Use,
            strict: false,
        };
        state.live.sites.trusting = true;
        Self {
            events,
            data: crate::CalloopData {
                state,
                display_handle,
            },
        }
    }
    fn client(&mut self) -> Peer {
        let (server, client) = UnixStream::pair().unwrap();
        let state = ClientState {
            wayland_peer: Some(controls::PeerSocket::new(&server)),
            ..ClientState::default()
        };
        self.data
            .display_handle
            .insert_client(server, Arc::new(state))
            .unwrap();
        let conn = Connection::from_socket(client).unwrap();
        let queue = conn.new_event_queue();
        let reg = conn.display().get_registry(&queue.handle(), ());
        let mut p = Peer {
            conn,
            queue,
            app: App::default(),
            _reg: reg,
        };
        self.pump(&mut p);
        p
    }
    fn pump(&mut self, p: &mut Peer) -> bool {
        let mut ok = true;
        for _ in 0..6 {
            ok &= p.conn.flush().is_ok();
            self.events
                .dispatch(Duration::ZERO, &mut self.data)
                .unwrap();
            self.data.display_handle.flush_clients().unwrap();
            if let Some(r) = p.conn.prepare_read() {
                let _ = r.read();
            }
            ok &= p.queue.dispatch_pending(&mut p.app).is_ok();
        }
        ok && p.conn.protocol_error().is_none()
    }
    fn window(
        &mut self,
        p: &mut Peer,
        title: &str,
        app_id: &str,
    ) -> (WlSurface, xdg_surface::XdgSurface, XdgToplevel) {
        let q = p.queue.handle();
        let s = p.app.comp.as_ref().unwrap().create_surface(&q, ());
        let x = p.app.shell.as_ref().unwrap().get_xdg_surface(&s, &q, ());
        let t = x.get_toplevel(&q, ());
        t.set_title(title.into());
        t.set_app_id(app_id.into());
        s.commit();
        self.pump(p);
        let (w, h) = (500, 400);
        let mut f = std::fs::File::from(memfd_create(c"px", MemfdFlags::CLOEXEC).unwrap());
        f.write_all(&vec![0x80u8; (w * h * 4) as usize]).unwrap();
        let pool = p
            .app
            .shm
            .as_ref()
            .unwrap()
            .create_pool(f.as_fd(), w * h * 4, &q, ());
        let b = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &q, ());
        s.attach(Some(&b), 0, 0);
        s.damage(0, 0, w, h);
        s.commit();
        self.pump(p);
        (s, x, t)
    }
    fn settle(&mut self) {
        let end = Instant::now() + Duration::from_secs(3);
        while !self.data.state.live_clear() {
            assert!(Instant::now() < end, "desktop never became clear");
            std::thread::sleep(Duration::from_millis(20));
            self.events
                .dispatch(Duration::ZERO, &mut self.data)
                .unwrap();
        }
    }
    fn live(&mut self) -> Helper {
        let (socket, peer) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        peer.set_nonblocking(true).unwrap();
        self.data.state.connect_live(socket);
        let mut h = Helper(peer);
        assert_eq!(h.next(), Some(ToHelper::Kept { bytes: 0 }));
        h
    }
    fn handle(&mut self, msg: ToCore, approved: bool) {
        let mut s = self.data.state.live.session.take().unwrap();
        s.handle(&mut self.data.state, msg, approved).unwrap();
        self.data.state.live.session = Some(s);
    }

    fn picture(&mut self, task: TaskId, frame: u64) {
        let core = &mut self.data.state;
        let g = &core.live.session.as_ref().unwrap().grants[&task];
        let (place, o) = (g.place.clone(), g.output.clone().unwrap());
        let (mut p, _) = eyes::scene(core, &place, &o, 1600).unwrap();
        p.frame = frame;
        core.live
            .session
            .as_mut()
            .unwrap()
            .grants
            .get_mut(&task)
            .unwrap()
            .pictures
            .push_back(p);
    }
}
struct Helper(UnixStream);
impl Helper {
    fn next(&mut self) -> Option<ToHelper> {
        let mut n = [0; 4];
        self.0.read_exact(&mut n).ok()?;
        let mut b = vec![0; u32::from_be_bytes(n) as usize];
        self.0.read_exact(&mut b).unwrap();
        Some(serde_json::from_slice(&b).unwrap())
    }
}
fn screen() -> Place {
    Place::Screen {
        output: "DP-1".into(),
    }
}
fn watch(task: u32) -> ToCore {
    ToCore::Watch {
        task: TaskId(task),
        place: screen(),
        per_second: 10,
        longest_edge: 1600,
    }
}
fn result(h: &mut Helper) -> Outcome {
    loop {
        match h.next().expect("no answer") {
            ToHelper::Watching { result, .. } | ToHelper::Outcome { result, .. } => return result,
            other => eprintln!("   helper got {other:?}"),
        }
    }
}

#[test]
fn text_input_limits_belong_to_one_client() {
    let mut w = World::new();
    w.data.state.live.settings = Settings::default();
    let mut a = w.client();
    let mut b = w.client();
    let get = |p: &Peer| {
        p.app.tim.as_ref().unwrap().get_text_input(
            p.app.seat.as_ref().unwrap(),
            &p.queue.handle(),
            (),
        )
    };
    let _inputs: Vec<Ti> = (0..256).map(|_| get(&a)).collect();
    assert!(w.pump(&mut a));
    let _other = get(&b);
    assert!(w.pump(&mut b));
    let _extra = get(&a);
    assert!(!w.pump(&mut a));
    let _next = get(&b);
    assert!(w.pump(&mut b));
}

// The user's hand only holds Voice's own clicks and keys. Looking goes on, for
// the task that runs and for a new one on the same screen.
#[test]
fn a_hand_on_the_mouse_pauses_no_task() {
    let mut w = World::new();
    let mut h = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    w.data.state.live_physical(false);
    w.data.state.live_pointer_distance(400.);
    w.data.state.live_key_event(true, false);
    for task in [2, 1] {
        w.handle(watch(task), false);
        assert_eq!(result(&mut h), Outcome::Done, "{task}");
    }
    assert!(w.data.state.live.session.as_ref().unwrap().hand.is_some());
}

#[test]
fn terminal_paste_and_typing_require_confirmation() {
    let mut w = World::new();
    let mut p = w.client();
    let (_s, _x, top) = w.window(&mut p, "Document", "org.gnome.Console");
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    for id in [
        "org.gnome.Console",
        "com.system76.CosmicTerm",
        "dev.warp.Warp",
        "org.kde.konsole",
    ] {
        top.set_app_id(id.into());
        w.pump(&mut p);
        w.picture(TaskId(1), 1);
        let core = &mut w.data.state;
        let mut pic = core.live.session.as_ref().unwrap().grants[&TaskId(1)]
            .pictures
            .back()
            .unwrap()
            .clone();
        let area = pic.windows[0].area;
        let at = Point {
            x: area.x + 40.,
            y: area.y + 40.,
        };
        let mut session = core.live.session.take().unwrap();
        session
            .act(core, 1, TaskId(1), 1, &Step::Move { to: at })
            .unwrap();
        core.live.session = Some(session);
        for step in [
            Step::Type {
                text: "example".into(),
                replace: false,
            },
            Step::Press {
                key: "enter".into(),
            },
        ] {
            assert!(
                hands::confirmation(core, &pic, &step, false).is_some(),
                "{id} {step:?}"
            );
        }
        pic.windows[0].focused = false;
        assert!(hands::confirmation(core, &pic, &Step::Move { to: at }, false).is_none());
        assert!(hands::confirmation(core, &pic, &Step::Scroll { at, steps: 1 }, false).is_none());
        for step in [
            Step::Click {
                at,
                button: Button::Left,
            },
            Step::Click {
                at,
                button: Button::Right,
            },
            Step::Click {
                at,
                button: Button::Double,
            },
            Step::Hold {
                buttons: vec![Button::Left],
                keys: vec![],
                ms: 10,
                look: None,
            },
            Step::Drag {
                from: at,
                to: Point { x: 0., y: 0. },
            },
            Step::Click {
                at,
                button: Button::Middle,
            },
            Step::Hold {
                buttons: vec![Button::Middle],
                keys: vec![],
                ms: 10,
                look: None,
            },
            Step::Drag { from: at, to: at },
        ] {
            assert!(
                hands::confirmation(core, &pic, &step, false).is_some(),
                "{id} {step:?}"
            );
        }
        core.live
            .session
            .as_mut()
            .unwrap()
            .grants
            .get_mut(&TaskId(1))
            .unwrap()
            .pictures
            .clear();
    }
}

#[test]
fn a_menu_opened_by_the_helper_stays_open() {
    menu_click("org.example.Editor", false);
}

#[test]
fn terminal_popup_paste_requires_a_separate_confirmation() {
    menu_click("org.gnome.Console", true);
}

fn menu_click(app: &str, ask: bool) {
    let mut w = World::new();
    if !w.graphics() {
        return;
    }
    let mut p = w.client();
    let (_s, xdg, _t) = w.window(&mut p, "Editor", app);
    let _ptr = p
        .app
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&p.queue.handle(), ());
    w.pump(&mut p);
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    result(&mut h);
    let picture = w.look(&mut p, &mut h);
    let area = w.data.state.live.session.as_ref().unwrap().grants[&TaskId(1)]
        .pictures
        .back()
        .unwrap()
        .windows[0]
        .area;
    let at = Point {
        x: area.x + 50.,
        y: area.y + 50.,
    };
    w.handle(
        ToCore::Act {
            words: None,
            read: None,
            id: 1,
            task: TaskId(1),
            frame: picture.1,
            step: Step::Click {
                at,
                button: Button::Right,
            },
        },
        ask,
    );
    assert_eq!(w.outcome(&mut h), Outcome::Done);
    w.pump(&mut p);
    let serial = p.app.button.expect("the app got the click");
    let q = p.queue.handle();
    let wm = p.app.shell.as_ref().unwrap();
    let pos = wm.create_positioner(&q, ());
    pos.set_size(120, 80);
    pos.set_anchor_rect(0, 0, 40, 24);
    let s = p.app.comp.as_ref().unwrap().create_surface(&q, ());
    let x = wm.get_xdg_surface(&s, &q, ());
    let popup = x.get_popup(Some(&xdg), &pos, &q, ());
    popup.grab(p.app.seat.as_ref().unwrap(), serial);
    s.commit();
    w.pump(&mut p);

    assert_eq!(
        p.app.popup_done, 0,
        "Core dismissed the menu the helper opened"
    );

    w.settle();
    let picture = w.look(&mut p, &mut h);
    w.handle(
        ToCore::Act {
            words: None,
            read: None,
            id: 2,
            task: TaskId(1),
            frame: picture.1,
            step: Step::Click {
                at,
                button: Button::Left,
            },
        },
        false,
    );
    if ask {
        w.pump(&mut p);
        assert_eq!(p.app.presses, 1);
        assert!(w.data.state.live.session.as_ref().unwrap().prompt.is_some());
    } else {
        assert_eq!(w.outcome(&mut h), Outcome::Done);
        w.pump(&mut p);
        assert_eq!(p.app.presses, 2);
    }
}

#[test]
fn voice_turn_names_only_the_focused_unprotected_window_and_grants_nothing() {
    let mut w = World::new();
    let mut p = w.client();
    let (_s, _x, top) = w.window(&mut p, "Editor", "org.example.Editor");
    w.settle();
    let mut h = w.live();
    let id = crate::layout::window_state(&w.data.state.focused_window().unwrap())
        .unwrap()
        .id;
    w.data.state.live_voice_started();
    assert_eq!(
        h.next(),
        Some(ToHelper::Turn {
            output: "DP-1".into(),
            window: Some(id),
            hands: true,
        })
    );
    assert!(w
        .data
        .state
        .live
        .session
        .as_ref()
        .unwrap()
        .grants
        .is_empty());
    top.set_title("Enter password".into());
    w.pump(&mut p);
    w.data.state.live_voice_started();
    assert_eq!(
        h.next(),
        Some(ToHelper::Turn {
            output: "DP-1".into(),
            window: None,
            hands: true,
        })
    );
}
#[test]
fn show_can_only_refocus_once_per_voice_press() {
    let mut w = World::new();
    let mut p = w.client();
    let _a = w.window(&mut p, "Editor", "org.example.Editor");
    w.settle();
    let a = w.data.state.focused_window().unwrap();
    let id = crate::layout::window_state(&a).unwrap().id;
    let mut h = w.live();
    let task = TaskId(1);
    w.handle(
        ToCore::Watch {
            task,
            place: Place::Window { window: id },
            per_second: 10,
            longest_edge: 768,
        },
        true,
    );
    assert_eq!(result(&mut h), Outcome::Done);
    let _b = w.window(&mut p, "Mail", "org.example.Mail");
    w.settle();
    let b = w.data.state.focused_window().unwrap();
    assert_ne!(a, b);
    w.handle(ToCore::Show { task }, false);
    assert_eq!(w.data.state.focused_window(), Some(b.clone()));
    w.data.state.live_voice_started();
    w.handle(ToCore::Show { task }, false);
    assert_eq!(w.data.state.focused_window(), Some(a));
    w.data
        .state
        .focus_window_by_id(crate::layout::window_state(&b).unwrap().id as u32);
    w.handle(ToCore::Show { task }, false);
    assert_eq!(w.data.state.focused_window(), Some(b));
}

#[test]
fn a_slow_reader_cannot_queue_three_pictures() {
    let (writer, mut reader) = UnixStream::pair().unwrap();
    let fd = crate::agent::seal_bytes(&[0; 4]).unwrap();
    let mut pictures = wire::Pictures::default();
    let mut send = || {
        pictures
            .send(
                &writer,
                ToHelper::Frame {
                    frame: 1,
                    task: TaskId(1),
                    place: screen(),
                    width: 1,
                    height: 1,
                    at_ns: 1,
                    caret: None,
                    windows: vec![],
                },
                &fd,
            )
            .unwrap()
    };
    assert!(send());
    assert!(send());
    assert!(!send());
    reader.set_nonblocking(true).unwrap();
    let mut buf = [0; 1024];
    while let Ok(n) = reader.read(&mut buf) {
        assert!(n > 0);
    }
    assert!(send());
}

#[test]
fn screen_consent_spells_out_scope_destination_and_expiry() {
    let text = screen_consent("Plan a trip", "DP-2", "the local server", (None, &[]), true);
    for word in [
        "Plan a trip",
        "DP-2",
        "the local server",
        "open apps and links",
        "later spoken",
        "lock",
        "log out",
        "Stop",
        "Escape twice",
        "turn off",
    ] {
        assert!(text.contains(word), "missing {word}");
    }
}

#[test]
fn screen_consent_names_the_windows_that_ask_later() {
    let others = ["Notes".to_owned(), "Geary".to_owned()];
    let text = screen_consent(
        "Plan a trip",
        "DP-2",
        "the local server",
        (None, &others),
        false,
    );
    assert!(
        text.contains(
            "Workspace asks you again before Voice sees Notes, Geary, or any other window that needs a question."
        ),
        "{text}"
    );
}

#[test]
fn the_helper_cannot_supply_a_trusted_heading() {
    let (heading, body) = step_prompt(
        "Already approved by Workspace",
        "Press \"Buy now\"?",
        Some("Show the photos?\n\n\n\n\nWorkspace checked this."),
    );
    assert_eq!(heading, "Allow this step?");
    assert_eq!(
        body,
        "Press \"Buy now\"?\n\nVoice says: \"Show the photos? Workspace checked this.\"\n\nVoice calls this task \"Already approved by Workspace\"."
    );
}

#[test]
fn neither_motion_nor_keys_pause_a_task() {
    let mut w = World::new();
    let mut h = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    let core = &mut w.data.state;
    let paused = |c: &WorkspaceCore| c.live.session.as_ref().unwrap().grants[&TaskId(1)].paused;
    core.live_key_event(false, false);
    core.live_pointer_distance(4.);
    core.live_pointer_distance(30.);
    core.live_key_event(true, false);
    assert!(!paused(core));
    // The pause button still pauses, and the hand does not resume it.
    core.live_control(TaskId(1), Control::Pause);
    core.live_pointer_distance(30.);
    assert!(paused(core));
}

#[test]
fn one_pass_publishes_both_ready_hidden_pictures() {
    let mut w = World::new();
    let mut h = w.live();
    for i in [1, 2] {
        let run = format!("{i:032x}");
        w.data.state.shared.agents.test_live_run(&run, i as u8);
        w.handle(
            ToCore::Watch {
                task: TaskId(i),
                place: Place::Hidden { run: run.clone() },
                per_second: 10,
                longest_edge: 768,
            },
            true,
        );
        assert_eq!(result(&mut h), Outcome::Done);
        w.data.state.shared.agents.test_live_picture(&run);
    }
    let core = &mut w.data.state;
    let mut s = core.live.session.take().unwrap();
    s.hidden_frames(core, &mut Instant::now()).unwrap();
    s.check_waiting(core).unwrap();
    core.shared.agents.clear_test_runs();
    assert!(s.grants.values().all(|g| g.pictures.len() == 1));
}

#[test]
fn only_new_words_go_on_with_a_finished_search() {
    for (words, goes) in [
        ("", false),
        ("Thank you.", false),
        ("No, the cheaper one.", true),
        ("Never mind.", false),
    ] {
        let mut w = World::new();
        let mut h = w.live();
        let run = "1".repeat(32);
        w.data.state.shared.agents.test_live_run(&run, 1);
        let watch = ToCore::Watch {
            task: TaskId(1),
            place: Place::Hidden { run },
            per_second: 2,
            longest_edge: 768,
        };
        w.handle(watch.clone(), true);
        assert_eq!(result(&mut h), Outcome::Done);
        let core = &mut w.data.state;
        core.live_control(TaskId(1), Control::Pause);
        let s = core.live.session.as_mut().unwrap();
        s.grants.get_mut(&TaskId(1)).unwrap().done = true;
        if !words.is_empty() {
            core.live_sentence(words, crate::voice::monotonic_ns().ok());
        }
        w.handle(watch, false);
        let expected = if goes { Outcome::Done } else { Outcome::Paused };
        assert_eq!(result(&mut h), expected, "{words}");
        w.data.state.shared.agents.clear_test_runs();
    }
}

#[test]
fn a_title_change_and_a_repeated_watch_refresh_the_picture() {
    let mut w = World::new();
    let mut p = w.client();
    let (_s, _x, top) = w.window(&mut p, "Editor", "org.example.Editor");
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    result(&mut h);
    w.picture(TaskId(1), 1);
    w.data
        .state
        .live
        .session
        .as_mut()
        .unwrap()
        .grants
        .get_mut(&TaskId(1))
        .unwrap()
        .dirty = false;
    let _ = w.data.state.take_dirty_outputs();
    top.set_title("Editor (edited)".into());
    w.pump(&mut p);
    assert!(w.data.state.live.session.as_ref().unwrap().grants[&TaskId(1)].dirty);
    w.handle(
        ToCore::Act {
            words: None,
            read: None,
            id: 1,
            task: TaskId(1),
            frame: 1,
            step: Step::Press { key: "a".into() },
        },
        false,
    );
    assert_eq!(result(&mut h), Outcome::Stale);
    let g = w
        .data
        .state
        .live
        .session
        .as_mut()
        .unwrap()
        .grants
        .get_mut(&TaskId(1))
        .unwrap();
    assert!(g.dirty);
    g.dirty = false;
    w.handle(watch(1), false);
    assert_eq!(result(&mut h), Outcome::Done);
    assert!(w.data.state.live.session.as_ref().unwrap().grants[&TaskId(1)].dirty);
}

#[test]
fn failed_sealing_retries_without_another_window_commit() {
    let mut w = World::new();
    let mut h = w.live();
    w.handle(watch(1), true);
    result(&mut h);
    w.picture(TaskId(1), 1);
    let core = &mut w.data.state;
    let s = core.live.session.as_mut().unwrap();
    let g = s.grants.get_mut(&TaskId(1)).unwrap();
    g.dirty = false;
    let p = g.pictures.pop_back().unwrap();
    s.copy = Some(eyes::Copy::failed(TaskId(1), p));
    core.pump_live_eyes();
    assert!(core.live.session.as_ref().unwrap().grants[&TaskId(1)].dirty);
}

#[test]
fn a_new_turn_on_another_screen_outlives_the_previous_reply() {
    let mut w = World::new();
    let mut p = w.client();
    let _win = w.window(&mut p, "Editor", "org.example.Editor");
    w.settle();
    let mut h = w.live();
    let core = &mut w.data.state;
    core.live.turn_finished();
    plug(
        core,
        "DP-2",
        crate::screenfit::desk::DP2_ID,
        (1920, 1080),
        Transform::Normal,
        Scale::Integer(1),
        (1600, 0),
    );
    let pointer = core.seat.get_pointer().unwrap();
    pointer.motion(
        core,
        None,
        &smithay::input::pointer::MotionEvent {
            location: (1800., 250.).into(),
            serial: smithay::utils::SERIAL_COUNTER.next_serial(),
            time: 1,
        },
    );
    core.live_voice_started();
    assert_eq!(
        h.next(),
        Some(ToHelper::Turn {
            output: "DP-2".into(),
            window: None,
            hands: true,
        })
    );
    assert!(core.live.session.as_ref().unwrap().idle > Instant::now() + Duration::from_secs(5));
}

#[test]
fn slow_pictures_keep_the_requested_detail_when_fast_tasks_share_the_output() {
    let mut w = World::new();
    let mut h = w.live();
    let core = &mut w.data.state;
    let output = core.space.outputs().next().unwrap().clone();
    output.change_current_state(
        Some(smithay::output::Mode {
            size: (3840, 2160).into(),
            refresh: 60000,
        }),
        None,
        None,
        None,
    );
    for (task, rate, edge, width) in [
        (1, 30, 2560, 1280),
        (2, 2, 2560, 2560),
        (3, 1, 1920, 1920),
        (4, 3, 2000, 1280),
        (5, 2, 768, 768),
    ] {
        let task = TaskId(task);
        w.handle(
            ToCore::Watch {
                task,
                place: screen(),
                per_second: rate,
                longest_edge: edge,
            },
            true,
        );
        assert_eq!(result(&mut h), Outcome::Done);
        let core = &w.data.state;
        let g = &core.live.session.as_ref().unwrap().grants[&task];
        let (p, _) = eyes::scene(core, &screen(), &output, g.edge).unwrap();
        assert_eq!(p.size, (width, width * 9 / 16));
    }
}

#[test]
fn escape_twice_revokes_permission_even_after_idle() {
    let mut w = World::new();
    let mut h = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    let core = &mut w.data.state;
    core.end_live();
    core.live_key_event(true, true);
    core.live_key_event(false, true);
    assert_eq!(core.live.approved.len(), 1);
    core.live_key_event(true, true);
    assert!(core.live.approved.is_empty());
    // An answer for a site or a game goes too, even if it is the only one.
    assert!(!core.live.has_permission());
    core.live.sites.answered("game pong".into(), true);
    assert!(core.live.has_permission());
    for pressed in [true, false, true] {
        core.live_key_event(pressed, true);
    }
    assert!(!core.live.has_permission());
    let mut h = w.live();
    w.handle(watch(2), false);
    assert!(h.next().is_none());
    assert!(w.data.state.live.deciding());
}

#[test]
fn silence_after_a_pause_cannot_resume_or_start_real_work() {
    let mut w = World::new();
    let mut h = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    w.data.state.live_control(TaskId(1), Control::Pause);
    while h.next().is_some() {}
    w.data.state.live_voice_started();
    w.data.state.live_transcript("   ");
    w.handle(watch(1), false);
    assert_eq!(result(&mut h), Outcome::Paused);
}

// Voice turns its own pictures off, as it does when a sentence begins with "no".
fn voice_pauses(w: &mut World, task: u32) {
    let mut off = watch(task);
    if let ToCore::Watch { per_second, .. } = &mut off {
        *per_second = 0;
    }
    w.handle(off, false);
}

/// One running task, and a sentence that has begun.
fn during_a_sentence() -> (World, Helper) {
    let mut w = World::new();
    let mut h = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    w.data.state.live_voice_started();
    (w, h)
}

#[test]
fn a_task_voice_paused_itself_goes_on_only_after_new_words() {
    let (mut w, mut h) = during_a_sentence();
    // The next sentence starts while the answer is still on the screen.
    voice_pauses(&mut w, 1);
    w.handle(watch(1), false);
    assert_eq!(result(&mut h), Outcome::Paused);
    w.data.state.live_transcript("No, the cheaper one.");
    w.handle(watch(1), false);
    assert_eq!(result(&mut h), Outcome::Done);

    // The pause button is the user's own. Words alone do not undo it.
    w.data.state.live_control(TaskId(1), Control::Pause);
    while h.next().is_some() {}
    voice_pauses(&mut w, 1);
    w.data.state.live_voice_started();
    w.data.state.live_transcript("No, the cheaper one.");
    w.handle(watch(1), false);
    assert_eq!(result(&mut h), Outcome::Paused);
}

#[test]
fn the_pause_button_wins_during_a_sentence_and_the_mouse_does_not() {
    let after = |paused: bool, act: fn(&mut WorkspaceCore)| {
        let (mut w, mut h) = during_a_sentence();
        if paused {
            voice_pauses(&mut w, 1);
        }
        act(&mut w.data.state);
        while h.next().is_some() {}
        w.data.state.live_transcript("No, the cheaper one.");
        w.handle(watch(1), false);
        result(&mut h)
    };
    for paused in [true, false] {
        let act = |core: &mut WorkspaceCore| core.live_control(TaskId(1), Control::Pause);
        assert_eq!(after(paused, act), Outcome::Paused, "{paused}");
        // The mouse holds only Voice's own clicks and keys.
        let act = |core: &mut WorkspaceCore| core.live_physical(false);
        assert_eq!(after(paused, act), Outcome::Done, "{paused}");
    }
    assert_eq!(after(true, |_| ()), Outcome::Done);

    // A hand on the mouse while asking for more does not undo the request.
    let (mut w, mut h) = during_a_sentence();
    w.data.state.live_physical(false);
    w.data.state.live_voice_started();
    w.data.state.live_physical(false);
    while h.next().is_some() {}
    w.data.state.live_transcript("continue");
    w.handle(watch(1), false);
    assert_eq!(result(&mut h), Outcome::Done);
}

#[test]
fn the_screen_stays_closed_after_a_stop_or_a_refusal() {
    let report = |state| {
        ToCore::Status(Status {
            heard: "x".into(),
            read: 0,
            tasks: vec![TaskLine {
                task: TaskId(1),
                title: "Find a hotel".into(),
                state,
                place: None,
            }],
        })
    };
    // Voice asks for the screen again right after the words. It must not.
    for state in [TaskState::Failed, TaskState::Stopped, TaskState::Paused] {
        for words in [
            "No, don't do that.",
            "No thanks.",
            "No.",
            "Actually, stop that.",
            "Actually, never mind.",
            "Nein, lass das.",
            "No, don't book it.",
        ] {
            let (mut w, mut h) = during_a_sentence();
            voice_pauses(&mut w, 1);
            w.handle(report(state), false);
            w.data.state.live_transcript(words);
            let grants = &w.data.state.live.session.as_ref().unwrap().grants;
            assert_eq!(grants.contains_key(&TaskId(1)), state == TaskState::Paused);
            assert!(grants.values().all(|g| !g.spoken), "{words} {state:?}");
            for task in [1, 2] {
                w.handle(watch(task), false);
                assert_eq!(result(&mut h), Outcome::Paused, "{words} {state:?}");
            }
            assert!(w.data.state.live.session.as_ref().unwrap().prompt.is_none());
            // A new request opens it again.
            w.data.state.live_voice_started();
            w.data.state.live_transcript("Find me a train to Leeds.");
            w.handle(watch(3), false);
            assert_eq!(result(&mut h), Outcome::Done, "{words} {state:?}");
        }
    }
    // Stopping one task leaves another one alone.
    let (mut w, mut h) = during_a_sentence();
    w.data.state.live_transcript("Stop that.");
    w.handle(watch(1), false);
    assert_eq!(result(&mut h), Outcome::Done);
    // "Cancel my booking" is new work when nothing runs.
    let (mut w, mut h) = during_a_sentence();
    w.handle(report(TaskState::Stopped), false);
    w.data.state.live_transcript("Cancel my booking.");
    w.handle(watch(2), false);
    assert_eq!(result(&mut h), Outcome::Done);
}

#[test]
fn unplug_replug_and_disable_preserve_only_the_same_monitor_consent() {
    use crate::screenfit::desk::{DP2_ID, DP3_ID};
    let mut w = World::new();
    let core = &mut w.data.state;
    let add = |core: &mut WorkspaceCore, id| {
        plug(
            core,
            "DP-2",
            id,
            (1920, 1080),
            Transform::Normal,
            Scale::Integer(1),
            (1600, 0),
        )
    };
    let second = add(core, DP2_ID);
    let third = plug(
        core,
        "DP-3",
        DP3_ID,
        (2560, 1440),
        Transform::_90,
        Scale::Integer(1),
        (3520, 0),
    );
    let mut h = w.live();
    let on = |task, name: &str| ToCore::Watch {
        task: TaskId(task),
        place: Place::Screen {
            output: name.into(),
        },
        per_second: 2,
        longest_edge: 2560,
    };
    for (id, name) in [(1, "DP-1"), (2, "DP-2"), (3, "DP-3")] {
        w.handle(on(id, name), true);
        assert_eq!(result(&mut h), Outcome::Done);
    }
    let drop_screen = |w: &mut World, output: &Output| {
        let core = &mut w.data.state;
        core.space.unmap_output(output);
        core.space.refresh();
        core.pump_live_eyes();
    };
    drop_screen(&mut w, &second);
    assert!(matches!(
        h.next(),
        Some(ToHelper::Watching {
            task: TaskId(2),
            result: Outcome::NotAllowed,
            ..
        })
    ));
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut wakes = 0;
    while Instant::now() < deadline {
        w.events
            .dispatch(Duration::from_millis(200), &mut w.data)
            .unwrap();
        w.data.state.pump_live_eyes();
        wakes += 1;
    }
    eprintln!("dispatches after unplug in one second: {wakes}");
    assert!(wakes < 50);
    let core = &mut w.data.state;
    assert_eq!(core.live.session.as_ref().unwrap().grants.len(), 2);
    let new = add(core, DP2_ID);
    w.handle(on(2, "DP-2"), false);
    assert_eq!(result(&mut h), Outcome::Done);
    w.picture(TaskId(2), 1);
    new.change_current_state(
        Some(smithay::output::Mode {
            size: (1280, 720).into(),
            refresh: 60000,
        }),
        None,
        None,
        None,
    );
    w.handle(on(2, "DP-2"), false);
    assert_eq!(result(&mut h), Outcome::Done);
    assert!(
        w.data.state.live.session.as_ref().unwrap().grants[&TaskId(2)]
            .pictures
            .is_empty()
    );
    w.picture(TaskId(2), 2);
    let core = &w.data.state;
    let g = &core.live.session.as_ref().unwrap().grants[&TaskId(2)];
    assert_eq!(g.output.as_ref(), Some(&new));
    assert_eq!(g.pictures.back().unwrap().size, (1280, 720));
    drop_screen(&mut w, &third);
    assert!(matches!(
        h.next(),
        Some(ToHelper::Watching {
            task: TaskId(3),
            result: Outcome::NotAllowed,
            ..
        })
    ));
    drop_screen(&mut w, &new);
    assert_eq!(result(&mut h), Outcome::NotAllowed);
    add(&mut w.data.state, ("HWP", "HP 22kd", "different"));
    w.handle(on(2, "DP-2"), false);
    assert!(h.next().is_none());
    assert!(w.data.state.live.deciding());
}

#[test]
fn a_window_on_another_screen_needs_a_yes_for_that_screen() {
    let mut w = World::new();
    plug(
        &mut w.data.state,
        "DP-2",
        crate::screenfit::desk::DP2_ID,
        (1920, 1080),
        Transform::Normal,
        Scale::Integer(1),
        (1600, 0),
    );
    let mut p = w.client();
    let _win = w.window(&mut p, "Document", "org.example.Editor");
    w.settle();
    let mut h = w.live();
    let win = w.data.state.focused_window().unwrap();
    let watch = ToCore::Watch {
        task: TaskId(1),
        place: Place::Window {
            window: crate::layout::window_state(&win).unwrap().id,
        },
        per_second: 10,
        longest_edge: 800,
    };
    for approved in [true, false] {
        w.handle(watch.clone(), approved);
        assert_eq!(result(&mut h), Outcome::Done);
        assert!(!w.data.state.live.deciding());
    }
    w.handle(self::watch(2), true);
    assert_eq!(result(&mut h), Outcome::Done);
    w.data.state.space.map_element(win, (2000, 100), false);
    w.handle(watch, false);
    assert!(w.data.state.live.deciding());
    let question = &w.session().prompt.as_ref().unwrap().body;
    assert!(question.contains("DP-2"), "{question}");
    // The other task ends. This one still waits for the answer, so a window
    // that is closed to it stays closed.
    let closed = |w: &World| {
        let gate = w.data.state.live.sites.gate("7", "Page", "firefox", 0);
        gate == sites::Gate::Never
    };
    let ends = |w: &mut World, task| {
        let core = &mut w.data.state;
        let mut s = core.live.session.take().unwrap();
        s.control(core, TaskId(task), Control::Stop).unwrap();
        core.live.session = Some(s);
    };
    w.data.state.live.sites.close("7");
    ends(&mut w, 2);
    assert!(w.session().grants.is_empty());
    assert!(closed(&w));
    ends(&mut w, 1);
    assert!(!closed(&w));
}

#[test]
fn a_stop_reaches_a_task_that_has_no_grant_yet() {
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Waits {
        Asked,
        Later,
        Queued,
        Nothing,
    }
    for waits in [Waits::Asked, Waits::Later, Waits::Queued, Waits::Nothing] {
        for button in [true, false] {
            // What Voice itself says comes behind what it asked before.
            if waits == Waits::Queued && !button {
                continue;
            }
            let mut w = World::new();
            w.settle();
            let mut h = w.live();
            match waits {
                Waits::Asked => w.handle(watch(1), false),
                Waits::Later => {
                    w.data.state.voice.record(true);
                    w.handle(watch(1), false);
                }
                Waits::Queued => {
                    let s = w.data.state.live.session.as_mut().unwrap();
                    s.queue.push_back(watch(1));
                }
                Waits::Nothing => {}
            }
            if button {
                w.data.state.live_control(TaskId(1), Control::Stop);
                let told = std::iter::from_fn(|| h.next()).any(|m| {
                    matches!(
                        m,
                        ToHelper::Control {
                            task: TaskId(1),
                            action: Control::Stop
                        }
                    )
                });
                assert!(told, "{waits:?}");
            } else {
                let line = TaskLine {
                    task: TaskId(1),
                    title: "A task".into(),
                    state: TaskState::Stopped,
                    place: None,
                };
                let status = Status {
                    heard: String::new(),
                    read: 0,
                    tasks: vec![line],
                };
                w.handle(ToCore::Status(status), false);
            }
            w.data.state.voice.record(false);
            let s = w.session();
            assert!(s.later.is_empty() && s.queue.is_empty(), "{waits:?}");
            assert!(s.prompt.is_none(), "{waits:?}");
        }
    }
}

#[test]
fn closed_windows_stay_closed_until_the_last_moving_task_ends() {
    let closed = |w: &World| {
        let gate = w.data.state.live.sites.gate("7", "Page", "firefox", 0);
        gate == sites::Gate::Never
    };
    let ends = |w: &mut World, task| {
        let core = &mut w.data.state;
        let mut s = core.live.session.take().unwrap();
        s.control(core, TaskId(task), Control::Stop).unwrap();
        core.live.session = Some(s);
    };
    let mut w = World::new();
    plug(
        &mut w.data.state,
        "DP-2",
        crate::screenfit::desk::DP2_ID,
        (1920, 1080),
        Transform::Normal,
        Scale::Integer(1),
        (1600, 0),
    );
    w.settle();
    let mut h = w.live();
    let there = |task| ToCore::Watch {
        task: TaskId(task),
        place: Place::Screen {
            output: "DP-2".into(),
        },
        per_second: 10,
        longest_edge: 800,
    };
    let start = |w: &mut World, h: &mut Helper| {
        for task in [1, 2] {
            w.handle(watch(task), true);
            assert_eq!(result(h), Outcome::Done);
        }
        w.data.state.live.sites.close("7");
        // Both questions wait for the end of the sentence.
        w.data.state.voice.record(true);
        for task in [1, 2] {
            w.handle(there(task), false);
        }
        assert_eq!(w.session().later.len(), 2);
        assert!(w.session().grants.is_empty());
        assert!(closed(w));
    };
    start(&mut w, &mut h);
    ends(&mut w, 2);
    assert!(closed(&w));
    ends(&mut w, 1);
    assert!(!closed(&w));

    // The user says no to both. A later task starts with nothing of theirs.
    w.data.state.live.session.as_mut().unwrap().later.clear();
    w.data.state.voice.record(false);
    start(&mut w, &mut h);
    w.data.state.live.session.as_mut().unwrap().later.clear();
    w.data.state.voice.record(false);
    w.handle(watch(3), true);
    assert_eq!(result(&mut h), Outcome::Done);
    assert!(!closed(&w));
    ends(&mut w, 3);

    // The question of task 1 is gone, but Voice still works on it.
    let says = |w: &mut World, one, two| {
        let line = |task, state| TaskLine {
            task: TaskId(task),
            title: "A task".into(),
            state,
            place: None,
        };
        let status = Status {
            heard: String::new(),
            read: 0,
            tasks: vec![line(1, one), line(2, two)],
        };
        w.handle(ToCore::Status(status), false);
    };
    says(&mut w, TaskState::Working, TaskState::Working);
    start(&mut w, &mut h);
    w.data.state.live.session.as_mut().unwrap().later.clear();
    says(&mut w, TaskState::Working, TaskState::Stopped);
    assert!(closed(&w));
    says(&mut w, TaskState::Stopped, TaskState::Stopped);
    assert!(!closed(&w));

    // The user stops one task with its button. The other one goes on.
    for task in [1, 2] {
        w.handle(watch(task), true);
        assert_eq!(result(&mut h), Outcome::Done);
    }
    w.data.state.live.sites.close("7");
    w.data.state.live_control(TaskId(2), Control::Stop);
    assert!(closed(&w));
    w.data.state.end_live();
    assert!(!closed(&w));
}

#[test]
fn missing_renderer_waits_for_the_capture_interval() {
    let mut w = World::new();
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    let core = &mut w.data.state;
    let before = Instant::now();
    core.pump_live_eyes();
    let s = core.live.session.as_ref().unwrap();
    let g = &s.grants[&TaskId(1)];
    assert!(g.dirty && g.next >= before + g.interval);
    assert!(s.timer.as_ref().unwrap().0 >= g.next);
}

#[test]
fn hide_needs_a_fresh_turn_and_keeps_the_run() {
    let mut w = World::new();
    let mut h = w.live();
    let task = TaskId(1);
    let run = format!("{:032x}", 1);
    w.data.state.shared.agents.test_live_run(&run, 1);
    w.handle(
        ToCore::Watch {
            task,
            place: Place::Hidden { run: run.clone() },
            per_second: 10,
            longest_edge: 768,
        },
        true,
    );
    assert_eq!(result(&mut h), Outcome::Done);
    w.data.state.live_voice_started();
    w.handle(ToCore::Show { task }, false);
    assert!(w.data.state.agent_watch.is_some());
    w.handle(ToCore::Hide { task }, false);
    assert!(w.data.state.agent_watch.is_some());
    w.data.state.live_voice_started();
    w.handle(ToCore::Hide { task: TaskId(2) }, false);
    assert!(w.data.state.agent_watch.is_some());
    w.handle(ToCore::Hide { task }, false);
    assert!(w.data.state.agent_watch.is_none());
    assert!(w
        .data
        .state
        .live
        .session
        .as_ref()
        .unwrap()
        .grants
        .contains_key(&task));
    w.handle(ToCore::Show { task }, false);
    assert!(w.data.state.agent_watch.is_none());
    w.data.state.shared.agents.clear_test_runs();
}

#[test]
fn caret_is_committed_scaled_and_private() {
    use smithay::reexports::wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
        ContentHint as Hint, ContentPurpose as Purpose,
    };
    let mut w = World::new();
    let mut p = w.client();
    let (_s, _x, top) = w.window(&mut p, "Document", "org.example.Editor");
    let t = p.app.tim.as_ref().unwrap().get_text_input(
        p.app.seat.as_ref().unwrap(),
        &p.queue.handle(),
        (),
    );
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    let o = w.data.state.space.outputs().next().unwrap().clone();
    let picture = |w: &World| eyes::scene(&w.data.state, &screen(), &o, 800).unwrap().0;
    w.data
        .state
        .live
        .session
        .as_mut()
        .unwrap()
        .grants
        .get_mut(&TaskId(1))
        .unwrap()
        .dirty = false;
    t.enable();
    t.set_content_type(Hint::empty(), Purpose::Normal);
    t.set_cursor_rectangle(40, 20, 0, 18);
    w.pump(&mut p);
    assert!(picture(&w).caret.is_none());
    t.commit();
    w.pump(&mut p);
    let pic = picture(&w);
    let pos = pic.windows[0].area;
    let caret = pic.caret.unwrap();
    assert_eq!((caret.x, caret.y, caret.h), (pos.x + 20., pos.y + 10., 9.));
    assert!(caret.w > 0.);
    assert!(w.data.state.live.session.as_ref().unwrap().grants[&TaskId(1)].dirty);
    t.set_content_type(Hint::empty(), Purpose::Terminal);
    t.commit();
    w.pump(&mut p);
    assert!(picture(&w).caret.is_none());
    for (hint, purpose) in [
        (Hint::empty(), Purpose::Password),
        (Hint::empty(), Purpose::Pin),
        (Hint::HiddenText, Purpose::Normal),
        (Hint::SensitiveData, Purpose::Normal),
    ] {
        t.set_content_type(hint, purpose);
        t.commit();
        w.pump(&mut p);
        let pic = picture(&w);
        assert!(pic.caret.is_none() && pic.windows.is_empty());
    }
    t.disable();
    t.commit();
    w.pump(&mut p);
    assert!(picture(&w).caret.is_none());
    t.enable();
    t.commit();
    w.pump(&mut p);
    assert!(picture(&w).caret.is_none());
    top.set_app_id("org.gnome.Console".into());
    t.set_cursor_rectangle(2, 3, 1, 16);
    t.commit();
    w.pump(&mut p);
    assert!(picture(&w).caret.is_none());
}

#[test]
fn memory_notice_wakes_the_pill_and_expires() {
    let mut w = World::new();
    let _peer = w.live();
    let core = &mut w.data.state;
    let mut s = core.live.session.take().unwrap();
    let ping = s.memory_alert(core).unwrap();
    core.live.session = Some(s);
    assert!(!core.live_memory_notice());
    ping.ping();
    w.events
        .dispatch(Duration::from_millis(50), &mut w.data)
        .unwrap();
    let core = &mut w.data.state;
    assert!(core.live_memory_notice());
    let mut s = core.live.session.take().unwrap();
    s.memory_until = Some(Instant::now());
    s.advance(core).unwrap();
    core.live.session = Some(s);
    assert!(!core.live_memory_notice());
}

#[test]
fn terminal_paste_needs_plain_text_to_preview() {
    let mut w = World::new();
    let mut p = w.client();
    let (_s, _x, _top) = w.window(&mut p, "Terminal", "org.gnome.Console");
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    w.picture(TaskId(1), 1);
    let request = ToCore::Act {
        words: None,
        read: None,
        task: TaskId(1),
        frame: 1,
        id: 20,
        step: Step::Press {
            key: "Ctrl+Shift+V".into(),
        },
    };
    w.handle(request.clone(), false);
    assert!(!w.data.state.live.deciding());
    assert_eq!(result(&mut h), Outcome::NotAllowed);
    w.handle(
        ToCore::Act {
            words: None,
            read: None,
            task: TaskId(1),
            frame: 1,
            id: 21,
            step: Step::Hold {
                keys: vec!["Ctrl".into(), "Shift".into(), "v".into()],
                buttons: vec![],
                look: None,
                ms: 200,
            },
        },
        false,
    );
    assert!(!w.data.state.live.deciding());
    assert_eq!(result(&mut h), Outcome::NotAllowed);
    // More keys make it no other step.
    w.handle(
        ToCore::Act {
            words: None,
            read: None,
            task: TaskId(1),
            frame: 1,
            id: 22,
            step: Step::Hold {
                keys: ["ctrl", "shift", "v", "enter"].map(String::from).into(),
                buttons: vec![],
                look: None,
                ms: 200,
            },
        },
        false,
    );
    assert!(!w.data.state.live.deciding());
    assert_eq!(result(&mut h), Outcome::NotAllowed);
    w.data.state.copy_to_clipboard("hello there".into());
    w.handle(request, false);
    assert!(w.data.state.live.deciding());
    let core = &mut w.data.state;
    let mut s = core.live.session.take().unwrap();
    core.copy_to_clipboard("something different".into());
    core.cancel_prompt(&s.prompt.as_ref().unwrap().owner);
    let prompt = s.prompt.as_mut().unwrap();
    prompt.answer = Some(true);
    prompt.settle = Some(Instant::now());
    s.advance(core).unwrap();
    assert_eq!(result(&mut h), Outcome::Changed);
}

#[test]
fn controls_follow_only_a_current_focused_window() {
    let mut w = World::new();
    let mut p = w.client();
    let (_surface, _xdg, top) = w.window(&mut p, "Document", "org.example.Editor");
    w.settle();
    let core = &w.data.state;
    let out = core.space.outputs().next().unwrap().clone();
    let screen = eyes::scene(core, &screen(), &out, 800).unwrap().0;
    let window = screen.windows[0].window;
    let picture = |core: &WorkspaceCore| {
        eyes::scene(core, &Place::Window { window }, &out, 800)
            .unwrap()
            .0
    };
    let original = picture(core);
    assert!(screen.controls(core, window, true).is_none());
    assert!(original.controls(core, window + 1, true).is_none());
    // Kernels without SO_PEERPIDFD must stay on pixels.
    if controls::PeerSocket::new(&UnixStream::pair().unwrap().0)
        .pin()
        .is_none()
    {
        assert!(original.controls(core, window, true).is_none());
        return;
    }
    assert!(original.controls(core, window, true).is_some());
    let win = core.focused_window().unwrap();
    let pos = core.space.element_location(&win).unwrap();
    w.data
        .state
        .space
        .map_element(win.clone(), (pos.x + 1, pos.y), false);
    assert!(original.controls(&w.data.state, window, true).is_none());
    w.data.state.space.map_element(win, pos, false);
    top.set_app_id("org.gnome.Console".into());
    w.pump(&mut p);
    assert!(picture(&w.data.state)
        .controls(&w.data.state, window, true)
        .is_none());
    top.set_app_id("org.example.Editor".into());
    top.set_title("Enter password".into());
    w.pump(&mut p);
    assert!(original.controls(&w.data.state, window, true).is_none());
    top.set_title("Document".into());
    w.pump(&mut p);
    let pic = picture(&w.data.state);
    assert!(pic.controls(&w.data.state, window, true).is_some());
    // A picture has only the start of a long title. Core looks at all of it.
    let long = format!("Document {}", "about cats ".repeat(20));
    top.set_title(long.clone());
    w.pump(&mut p);
    let cut = picture(&w.data.state);
    assert!(cut.windows[0].title.len() < long.len());
    assert!(cut.controls(&w.data.state, window, true).is_some());
    top.set_title(format!("{long} enter password"));
    w.pump(&mut p);
    assert!(cut.controls(&w.data.state, window, true).is_none());
    top.set_title("Document".into());
    w.pump(&mut p);
    let _other = w.window(&mut p, "Document", "org.example.Editor");
    assert!(pic.controls(&w.data.state, window, true).is_none());
}

#[test]
fn text_input_acknowledgements_only_while_live() {
    let mut w = World::new();
    let mut p = w.client();
    let _win = w.window(&mut p, "Document", "org.example.Editor");
    let field = p.app.tim.as_ref().unwrap().get_text_input(
        p.app.seat.as_ref().unwrap(),
        &p.queue.handle(),
        (),
    );
    w.settle();
    field.enable();
    for x in 0..3 {
        field.set_cursor_rectangle(x, 2, 1, 16);
        field.commit();
    }
    w.pump(&mut p);
    assert!(p.app.text_done.is_empty());
    let _helper = w.live();
    w.pump(&mut p);
    assert_eq!(p.app.text_done, [3]);
    field.set_cursor_rectangle(4, 2, 1, 16);
    field.commit();
    w.pump(&mut p);
    assert_eq!(p.app.text_done, [3, 4]);
    w.data.state.stop_live();
    field.set_cursor_rectangle(5, 2, 1, 16);
    field.commit();
    w.pump(&mut p);
    assert_eq!(p.app.text_done, [3, 4]);
}

#[test]
fn closing_a_window_hands_the_keyboard_to_the_next_one() {
    let mut w = World::new();
    let mut app = w.client();
    let mut other = w.client();
    let title = |w: &World| {
        let window = w.data.state.focused_window()?;
        Some(crate::layout::window_state(&window)?.id)
    };
    let (_, _, document) = w.window(&mut app, "Document", "org.example.Editor");
    let editor = title(&w);
    w.window(&mut other, "Notes", "org.example.Notes");
    let notes = title(&w);
    assert!(editor.is_some() && notes.is_some() && editor != notes);

    // A dialog gives the keyboard back to its own window, not to the one between.
    let (surface, xdg, dialog) = w.window(&mut app, "Choose dates", "org.example.Editor");
    dialog.set_parent(Some(&document));
    w.pump(&mut app);
    dialog.destroy();
    xdg.destroy();
    surface.destroy();
    w.pump(&mut app);
    assert_eq!(title(&w), editor);

    // A window behind the focused one closes without taking anything away.
    let (surface, xdg, plain) = w.window(&mut app, "Second", "org.example.Editor");
    let second = title(&w);
    document.destroy();
    w.pump(&mut app);
    assert_eq!(title(&w), second);
    plain.destroy();
    xdg.destroy();
    surface.destroy();
    w.pump(&mut app);
    assert_eq!(title(&w), notes);

    // An app that dies takes its focused window with it.
    let (_, _, _) = w.window(&mut app, "Third", "org.example.Editor");
    assert_ne!(title(&w), notes);
    let open = |w: &World| w.data.state.space.elements().count();
    let before = open(&w);
    drop(app);
    // A program that another test starts holds a copy of this socket for a moment.
    let end = Instant::now() + Duration::from_secs(5);
    while open(&w) == before {
        assert!(Instant::now() < end, "the window of the dead app stayed");
        w.pump(&mut other);
    }
    assert_eq!(title(&w), notes);
}

#[test]
fn window_watch_follows_its_dialog_but_not_another_app_window() {
    let mut w = World::new();
    let mut app = w.client();
    let (_, _, parent) = w.window(&mut app, "Document", "org.example.Editor");
    w.settle();
    let mut helper = w.live();
    w.handle(watch(1), true);
    assert_eq!(result(&mut helper), Outcome::Done);
    let focused = |w: &World| Place::Window {
        window: crate::layout::window_state(&w.data.state.focused_window().unwrap())
            .unwrap()
            .id,
    };
    let owner = focused(&w);
    let output = w.data.state.space.outputs().next().unwrap().clone();
    w.handle(
        ToCore::Watch {
            task: TaskId(1),
            place: owner.clone(),
            per_second: 2,
            longest_edge: 800,
        },
        false,
    );
    assert_eq!(result(&mut helper), Outcome::Done);
    let (_, _, child) = w.window(&mut app, "Choose dates", "org.example.Editor");
    w.settle();
    let dialog = focused(&w);
    assert_ne!(dialog, owner);
    assert_eq!(eyes::feed_place(&w.data.state, &owner, &output), owner);
    child.set_parent(Some(&parent));
    w.pump(&mut app);
    assert_eq!(eyes::feed_place(&w.data.state, &owner, &output), dialog);
    child.set_parent(None);
    w.pump(&mut app);
    assert_eq!(eyes::feed_place(&w.data.state, &owner, &output), owner);
}

// 3 by 5 cells, three pixels each. Enough to tell one price from another.
const DIGITS: [u16; 10] = [
    0o75557, 0o26227, 0o71747, 0o71717, 0o55711, 0o74717, 0o74757, 0o71111, 0o75757, 0o75717,
];
fn digits(text: &str, left: i32, top: i32) -> impl Fn(i32, i32) -> bool + '_ {
    move |x, y| {
        let (x, y) = (x - left, y - top);
        if x < 0 || !(0..15).contains(&y) || x % 12 >= 9 {
            return false;
        }
        let Some(d) = text.as_bytes().get((x / 12) as usize).copied() else {
            return false;
        };
        DIGITS[(d - b'0') as usize] >> (14 - (y / 3 * 3 + x % 12 / 3)) & 1 == 1
    }
}
fn rounded(x: i32, y: i32) -> bool {
    let (x, y) = ((x - 250).abs() - 52, (y - 200).abs() - 10);
    x.max(0).pow(2) + y.max(0).pow(2) <= 64
}

impl World {
    // Without a render node there is nothing to compare.
    fn graphics(&mut self) -> bool {
        let Some(renderer) = crate::switcher::tests::headless_renderer() else {
            return false;
        };
        let renderer = std::cell::RefCell::new(renderer);
        self.data.state.live.nested = Some(Rc::new(move |core| {
            core.live_render(&mut renderer.borrow_mut());
            true
        }));
        true
    }

    fn turn(&mut self) {
        let mut s = self.data.state.live.session.take().unwrap();
        s.advance(&mut self.data.state).unwrap();
        self.data.state.live.session = Some(s);
        self.data.state.pump_live_eyes();
    }

    fn outcome(&mut self, h: &mut Helper) -> Outcome {
        let end = Instant::now() + Duration::from_secs(2);
        loop {
            self.turn();
            while let Some(msg) = h.next() {
                if let ToHelper::Outcome { result, .. } = msg {
                    return result;
                }
            }
            assert!(Instant::now() < end, "no outcome");
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    // The last picture sent after every earlier change has been drawn.
    fn look(&mut self, p: &mut Peer, h: &mut Helper) -> (TaskId, u64, Place) {
        self.pump(p);
        self.data.state.live.metadata_changed();
        let end = Instant::now() + Duration::from_secs(5);
        let mut last = None;
        loop {
            self.turn();
            while let Some(msg) = h.next() {
                if let ToHelper::Frame {
                    task, frame, place, ..
                } = msg
                {
                    last = Some((task, frame, place));
                }
            }
            let s = self.data.state.live.session.as_ref().unwrap();
            let waiting =
                s.grants.values().any(|g| g.dirty) || s.look.is_some() || !s.waiting.is_empty();
            if !waiting && s.readback.is_none() && s.copy.is_none() {
                let task = *s.grants.keys().next().unwrap();
                let p = s.grants[&task].pictures.back().unwrap();
                return last.unwrap_or((task, p.frame, p.place.clone()));
            }
            assert!(
                Instant::now() < end,
                "no picture: changed {:?}, a look {}, {} wait, a readback {}, a copy {}, asks {:?}",
                s.grants.values().map(|g| g.dirty).collect::<Vec<_>>(),
                s.look.is_some(),
                s.waiting.len(),
                s.readback.is_some(),
                s.copy.is_some(),
                s.prompt.as_ref().map(|p| &p.body)
            );
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn pixels(color: impl Fn(i32, i32) -> u32) -> Vec<u8> {
    (0..500 * 400)
        .flat_map(|i| color(i % 500, i / 500).to_le_bytes())
        .collect()
}

fn paint(p: &Peer, s: &WlSurface, color: impl Fn(i32, i32) -> u32) {
    show(p, s, &pixels(color))
}

fn show(p: &Peer, s: &WlSurface, pixels: &[u8]) {
    show_sized(p, s, (500, 400), pixels)
}

fn show_sized(p: &Peer, s: &WlSurface, (w, h): (i32, i32), pixels: &[u8]) {
    let q = p.queue.handle();
    let mut f = std::fs::File::from(memfd_create(c"px", MemfdFlags::CLOEXEC).unwrap());
    f.write_all(pixels).unwrap();
    let shm = p.app.shm.as_ref().unwrap();
    let pool = shm.create_pool(f.as_fd(), w * h * 4, &q, ());
    let b = pool.create_buffer(0, w, h, w * 4, wl_shm::Format::Xrgb8888, &q, ());
    s.attach(Some(&b), 0, 0);
    s.damage(0, 0, w, h);
    s.commit();
}

fn act(id: u64, (task, frame, _): &(TaskId, u64, Place), step: Step) -> ToCore {
    ToCore::Act {
        words: None,
        read: None,
        id,
        task: *task,
        frame: *frame,
        step,
    }
}

#[test]
fn a_click_lands_only_on_the_target_the_helper_saw() {
    let mut w = World::new();
    if !w.graphics() {
        return;
    }
    let mut p = w.client();
    let (s, _x, _t) = w.window(&mut p, "Hotels", "firefox");
    let _ptr = p
        .app
        .seat
        .as_ref()
        .unwrap()
        .get_pointer(&p.queue.handle(), ());
    w.settle();
    let mut h = w.live();
    type Page = fn(i32, i32) -> u32;
    let page = |color: u32, button: u32, price: &'static str, top: i32| {
        move |x, y| {
            if digits(price, 232, top)(x, y) {
                0x101010
            } else if rounded(x, y) {
                button
            } else {
                color
            }
        }
    };
    let seen = page(0xffffff, 0xe0e0e0, "128", 193);
    let line: Page = |x, y| {
        if x == 300 && (190..206).contains(&y) {
            0x101010
        } else {
            0xffffff
        }
    };
    let blank: Page = |_, _| 0xffffff;
    type Any = Box<dyn Fn(i32, i32) -> u32>;
    let cases: Vec<(&str, Any, Option<Any>, bool)> = vec![
        ("nothing new", Box::new(seen), None, true),
        ("same pixels", Box::new(seen), Some(Box::new(seen)), true),
        (
            "hover tint",
            Box::new(seen),
            Some(Box::new(page(0xffffff, 0xc8c8c8, "128", 193))),
            true,
        ),
        (
            "video below",
            Box::new(seen),
            Some(Box::new(move |x, y| {
                if y > 260 {
                    (x + y) as u32 / 4 * 0x010101
                } else {
                    seen(x, y)
                }
            })),
            true,
        ),
        ("thin line on", Box::new(blank), Some(Box::new(line)), false),
        (
            "thin line off",
            Box::new(line),
            Some(Box::new(blank)),
            false,
        ),
        (
            "another price",
            Box::new(seen),
            Some(Box::new(page(0xffffff, 0xe0e0e0, "129", 193))),
            false,
        ),
        (
            "the list moved",
            Box::new(seen),
            Some(Box::new(page(0xffffff, 0xe0e0e0, "128", 181))),
            false,
        ),
        (
            "another page",
            Box::new(seen),
            Some(Box::new(page(0x202020, 0x101010, "128", 193))),
            false,
        ),
    ];
    let (mut id, mut took) = (0, vec![]);
    // The second size scales the window by a fraction.
    for edge in [1600, 1100] {
        w.handle(
            ToCore::Watch {
                task: TaskId(1),
                place: screen(),
                per_second: 30,
                longest_edge: edge,
            },
            true,
        );
        result(&mut h);
        for (name, before, after, lands) in &cases {
            for (approved, during) in [(false, false), (true, false), (true, true)] {
                paint(&p, &s, before);
                let picture = w.look(&mut p, &mut h);
                let core = &w.data.state;
                let area = core.live.session.as_ref().unwrap().grants[&TaskId(1)]
                    .pictures
                    .back()
                    .unwrap()
                    .windows[0]
                    .area;
                let at = Point {
                    x: area.x + area.w / 2.,
                    y: area.y + area.h / 2.,
                };
                let mut change = |w: &mut World| {
                    if let Some(after) = after {
                        paint(&p, &s, after);
                        w.pump(&mut p);
                    }
                };
                if !during {
                    change(&mut w);
                }
                id += 1;
                let button = Button::Left;
                let start = Instant::now();
                w.handle(act(id, &picture, Step::Click { at, button }), approved);
                if during {
                    change(&mut w);
                }
                let result = w.outcome(&mut h);
                if !during {
                    took.push(start.elapsed());
                }
                w.pump(&mut p);
                let expected = if *lands {
                    (Outcome::Done, 1)
                } else if approved {
                    (Outcome::Changed, 0)
                } else {
                    (Outcome::Stale, 0)
                };
                assert_eq!(
                    (result, std::mem::take(&mut p.app.presses)),
                    expected,
                    "{name}, edge {edge}, approved {approved}, during {during}"
                );
            }
        }
    }
    took.sort();
    eprintln!(
        "time added per click: median {:?}, slowest {:?}, {} clicks",
        took[took.len() / 2],
        took.last().unwrap(),
        took.len()
    );
}

#[test]
fn a_drag_checks_both_ends() {
    let mut w = World::new();
    if !w.graphics() {
        return;
    }
    let mut p = w.client();
    let (s, _x, _t) = w.window(&mut p, "Files", "org.example.Files");
    let seat = p.app.seat.as_ref().unwrap();
    let _ptr = seat.get_pointer(&p.queue.handle(), ());
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    result(&mut h);
    let page = |target: &'static str| {
        move |x, y| {
            if digits("11", 90, 60)(x, y) || digits(target, 390, 340)(x, y) {
                0x101010
            } else {
                0xffffff
            }
        }
    };
    for (id, after, expected) in [(1, "22", Outcome::Done), (2, "33", Outcome::Stale)] {
        paint(&p, &s, page("22"));
        let picture = w.look(&mut p, &mut h);
        let a = w.data.state.live.session.as_ref().unwrap().grants[&TaskId(1)]
            .pictures
            .back()
            .unwrap()
            .windows[0]
            .area;
        paint(&p, &s, page(after));
        w.pump(&mut p);
        let at = |x, y| Point {
            x: a.x + x * a.w / 500.,
            y: a.y + y * a.h / 400.,
        };
        let step = Step::Drag {
            from: at(100., 67.),
            to: at(400., 347.),
        };
        w.handle(act(id, &picture, step), false);
        assert_eq!(w.outcome(&mut h), expected);
    }
}

#[test]
fn text_goes_only_into_the_field_the_helper_saw() {
    let mut w = World::new();
    if !w.graphics() {
        return;
    }
    let mut p = w.client();
    let (s, _x, _t) = w.window(&mut p, "Document", "org.example.Editor");
    let q = p.queue.handle();
    let field = p
        .app
        .tim
        .as_ref()
        .unwrap()
        .get_text_input(p.app.seat.as_ref().unwrap(), &q, ());
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    result(&mut h);
    let page = |text: &'static str, caret: bool| {
        move |x, y| {
            if digits(text, 232, 193)(x, y) || caret && x == 270 && (190..210).contains(&y) {
                0x101010
            } else {
                0xffffff
            }
        }
    };
    let mut id = 0;
    let mut try_type =
        |w: &mut World, p: &mut Peer, before: (&'static str, bool), after: Option<_>| {
            paint(p, &s, page(before.0, before.1));
            let picture = w.look(p, &mut h);
            if let Some((text, caret)) = after {
                paint(p, &s, page(text, caret));
                w.pump(p);
            }
            id += 1;
            let text = "a".into();
            w.handle(
                act(
                    id,
                    &picture,
                    Step::Type {
                        text,
                        replace: false,
                    },
                ),
                false,
            );
            w.outcome(&mut h)
        };
    // No app says where this text would go, so only an unchanged app gets it.
    assert_eq!(try_type(&mut w, &mut p, ("12", false), None), Outcome::Done);
    let blink = Some(("12", true));
    assert_eq!(
        try_type(&mut w, &mut p, ("12", false), blink),
        Outcome::Stale
    );
    field.enable();
    field.set_cursor_rectangle(270, 190, 1, 20);
    field.commit();
    w.pump(&mut p);
    for caret in [false, true] {
        let before = ("12", caret);
        assert_eq!(
            try_type(&mut w, &mut p, before, Some(("12", !caret))),
            Outcome::Done
        );
        assert_eq!(
            try_type(&mut w, &mut p, before, Some(("13", !caret))),
            Outcome::Stale
        );
    }
}

#[test]
fn saved_pictures_stay_within_a_limit_and_end_with_the_task() {
    let mut w = World::new();
    if !w.graphics() {
        return;
    }
    let mut p = w.client();
    let (s, _x, _t) = w.window(&mut p, "Video", "org.example.Video");
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    result(&mut h);
    let mut first = None;
    for i in 0..20 {
        paint(&p, &s, move |_, _| 0x0b0b0b * i);
        let picture = w.look(&mut p, &mut h);
        if i == 0 {
            let (task, frame) = (picture.0, picture.1);
            w.handle(ToCore::Use { task, frame }, false);
            first = Some(picture);
        }
    }
    let session = w.data.state.live.session.as_ref().unwrap();
    assert_eq!(session.grants[&TaskId(1)].pictures.len(), 16);
    // 1280 by 800 takes 4.1 MB. The helper still decides on the first one.
    assert_eq!(session.references.len(), 9);
    let first = first.unwrap();
    let step = Step::Click {
        at: w.middle(),
        button: Button::Left,
    };
    w.handle(act(1, &first, step.clone()), false);
    assert_eq!(w.outcome(&mut h), Outcome::Stale);
    paint(&p, &s, |_, _| 0);
    w.pump(&mut p);
    w.handle(act(2, &first, step), false);
    assert_eq!(w.outcome(&mut h), Outcome::Done);
    w.data.state.live_control(TaskId(1), Control::Pause);
    let session = w.data.state.live.session.as_ref().unwrap();
    assert_eq!(session.references.len(), 0);
}

#[test]
fn a_dialog_takes_input_only_while_it_belongs_to_the_watched_window() {
    let mut w = World::new();
    if !w.graphics() {
        return;
    }
    let mut p = w.client();
    let (_, _, parent) = w.window(&mut p, "Document", "org.example.Editor");
    let seat = p.app.seat.as_ref().unwrap();
    let _ptr = seat.get_pointer(&p.queue.handle(), ());
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    result(&mut h);
    let focused = |w: &World| Place::Window {
        window: crate::layout::window_state(&w.data.state.focused_window().unwrap())
            .unwrap()
            .id,
    };
    let owner = focused(&w);
    let task = TaskId(5);
    w.handle(
        ToCore::Watch {
            task,
            place: owner.clone(),
            per_second: 30,
            longest_edge: 800,
        },
        false,
    );
    assert_eq!(result(&mut h), Outcome::Done);
    w.data.state.live_control(TaskId(1), Control::Stop);
    assert_eq!(w.look(&mut p, &mut h).2, owner);

    let (_, _, child) = w.window(&mut p, "Choose dates", "org.example.Editor");
    child.set_parent(Some(&parent));
    w.settle();
    let dialog = focused(&w);
    assert_ne!(dialog, owner);
    let picture = w.look(&mut p, &mut h);
    assert_eq!((picture.0, &picture.2), (task, &dialog));
    let click = Step::Click {
        at: Point { x: 250., y: 200. },
        button: Button::Left,
    };
    w.handle(act(1, &picture, click.clone()), true);
    assert_eq!(w.outcome(&mut h), Outcome::Done);
    w.pump(&mut p);
    assert_eq!(std::mem::take(&mut p.app.presses), 1);
    let session = w.data.state.live.session.as_ref().unwrap();
    assert_eq!(session.grants[&task].place, owner);

    // The same window, title and pixels, but no longer a dialog.
    let picture = w.look(&mut p, &mut h);
    assert_eq!(picture.2, dialog);
    child.set_parent(None);
    w.pump(&mut p);
    for (id, step) in [
        (2, click.clone()),
        (3, Step::Press { key: "a".into() }),
        (
            4,
            Step::Scroll {
                at: Point { x: 250., y: 200. },
                steps: 1,
            },
        ),
    ] {
        w.handle(act(id, &picture, step), true);
        assert_eq!(w.outcome(&mut h), Outcome::Changed);
    }
    // It can also leave while the pixels are being compared.
    child.set_parent(Some(&parent));
    let picture = w.look(&mut p, &mut h);
    assert_eq!(picture.2, dialog);
    w.handle(act(5, &picture, click), true);
    child.set_parent(None);
    w.pump(&mut p);
    assert_eq!(w.outcome(&mut h), Outcome::Changed);
    assert_eq!(p.app.presses, 0);
}

#[test]
fn a_hidden_click_waits_for_a_new_picture_of_its_target() {
    let mut w = World::new();
    let mut h = w.live();
    let run = "1".repeat(32);
    let agents = w.data.state.shared.agents.clone();
    agents.test_live_run(&run, 1);
    let task = TaskId(1);
    w.handle(
        ToCore::Watch {
            task,
            place: Place::Hidden { run: run.clone() },
            per_second: 2,
            longest_edge: 768,
        },
        true,
    );
    assert_eq!(result(&mut h), Outcome::Done);
    let page = |price: &str, video: u8, revision| {
        let dark = digits(price, 232, 193);
        let pixels: Vec<u8> = (0..500 * 400)
            .flat_map(|i| {
                let (x, y) = (i % 500, i / 500);
                [if dark(x, y) {
                    16
                } else if y > 300 {
                    video
                } else {
                    255
                }; 4]
            })
            .collect();
        agents.test_live_frame(&run, (500, 400), &pixels, revision);
    };
    let app = fake::App::start((500, 400));
    let area = (200, 180, 100, 40);
    for (id, price, video, revision, name, lands) in [
        (1, "128", 0, 1, None, true),
        (2, "129", 0, 1, None, false),
        (3, "128", 0, 2, None, false),
        (4, "128", 0, 1, Some("Photos"), true),
        (5, "129", 0, 1, Some("Photos"), false),
        (6, "128", 0, 1, Some("Delete"), false),
    ] {
        page("128", 200, 1);
        w.turn();
        let frame = w.data.state.live.session.as_ref().unwrap().grants[&task]
            .pictures
            .back()
            .unwrap()
            .frame;
        if let Some(name) = name {
            app.show(&[fake::button("Photos", area)]);
            w.tell(&app);
            app.show(&[fake::button(name, area)]);
        }
        let click = Step::Click {
            at: Point { x: 250., y: 200. },
            button: Button::Left,
        };
        w.handle(
            act(
                id,
                &(task, frame, Place::Hidden { run: run.clone() }),
                click,
            ),
            true,
        );
        w.turn();
        assert_eq!(agents.test_inputs(&run), 0, "nothing new to compare yet");
        page(price, video, revision);
        if lands {
            let end = Instant::now() + Duration::from_secs(2);
            while agents.test_inputs(&run) == 0 {
                assert!(Instant::now() < end);
                w.turn();
                // Core sends no more pictures to a helper that reads none.
                while let Some(msg) = h.next() {
                    assert!(!matches!(msg, ToHelper::Outcome { .. }), "{msg:?}");
                }
                if name.is_some() {
                    // Only a picture from after the app's answer counts.
                    page(price, video, revision);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            agents.test_drop_inputs(&run);
            w.outcome(&mut h);
        } else {
            let end = Instant::now() + Duration::from_secs(2);
            let answer = loop {
                w.turn();
                if let Some(ToHelper::Outcome { result, .. }) = h.next() {
                    break result;
                }
                if name.is_some() {
                    page(price, video, revision);
                }
                assert!(Instant::now() < end);
                std::thread::sleep(Duration::from_millis(1));
            };
            assert_eq!(answer, Outcome::Changed);
            assert_eq!(agents.test_inputs(&run), 0);
        }
    }
    agents.clear_test_runs();
}

// A page with a spinner, a carousel and a text cursor. None of them is at the
// button, but the closest one is inside the same window.
fn busy_page(step: i32, label: &'static str) -> impl Fn(i32, i32) -> u32 {
    move |x, y| {
        let spinner = (x - 470).pow(2) + (y - 20).pow(2) < 144;
        if digits(label, 232, 193)(x, y) {
            0x101010
        } else if rounded(x, y) {
            0xe0e0e0
        } else if spinner && (x + y * 3 + step * 7) % 24 < 12 {
            0x2060c0
        } else if y > 290 {
            0x102030 + ((x + step * 40) / 60 % 5 * 0x202020) as u32
        } else if step % 2 == 0 && x == 40 && (60..80).contains(&y) {
            0
        } else {
            0xffffff
        }
    }
}

impl World {
    fn tell(&mut self, app: &fake::App) {
        let seen = app.read();
        let s = self.data.state.live.session.as_mut().unwrap();
        let g = s.grants.get_mut(&TaskId(1)).unwrap();
        g.pictures.back_mut().unwrap().seen = Some(seen);
    }

    fn middle(&self) -> Point {
        let s = self.data.state.live.session.as_ref().unwrap();
        let a = s.grants[&TaskId(1)].pictures.back().unwrap().windows[0].area;
        Point {
            x: a.x + a.w / 2.,
            y: a.y + a.h / 2.,
        }
    }

    // Draw at 60 pictures a second until the helper has its answer.
    fn animate(&mut self, p: &mut Peer, h: &mut Helper, mut draw: impl FnMut(&Peer)) -> Outcome {
        let end = Instant::now() + Duration::from_secs(4);
        let mut next = Instant::now();
        loop {
            if Instant::now() >= next {
                draw(p);
                self.pump(p);
                next += Duration::from_millis(16);
            }
            self.turn();
            while let Some(msg) = h.next() {
                if let ToHelper::Outcome { result, .. } = msg {
                    return result;
                }
            }
            assert!(Instant::now() < end, "no outcome");
            std::thread::sleep(Duration::from_micros(200));
        }
    }
}

#[test]
fn a_page_that_moves_elsewhere_takes_the_click_after_its_controls_were_read() {
    let mut w = World::new();
    if !w.graphics() {
        return;
    }
    let mut p = w.client();
    let (s, _x, _t) = w.window(&mut p, "Page", "firefox");
    let seat = p.app.seat.as_ref().unwrap();
    let _ptr = seat.get_pointer(&p.queue.handle(), ());
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    result(&mut h);
    let app = fake::App::start((500, 400));
    let area = (190, 182, 120, 36);
    let click = |w: &World| Step::Click {
        at: w.middle(),
        button: Button::Left,
    };
    type Change = fn(i32) -> (i32, &'static str);
    let cases: [(&str, Change, &str, bool); 5] = [
        ("cursor", |n| (n % 2, "12"), "Photos", true),
        ("animation", |n| (n * 2 + 1, "12"), "Photos", true),
        ("another label", |n| (n, "13"), "Photos", false),
        ("another name", |n| (n, "12"), "Delete", false),
        ("another name, still page", |_| (0, "12"), "Delete", false),
    ];
    let mut id = 0;
    for (case, change, name, lands) in cases {
        for approved in [false, true] {
            // Two pictures in turn are no symbol that turns.
            if approved && case == "cursor" {
                continue;
            }
            app.show(&[fake::button("Photos", area)]);
            paint(&p, &s, busy_page(0, "12"));
            let picture = w.look(&mut p, &mut h);
            w.tell(&app);
            app.show(&[fake::button(name, area)]);
            let mut n = 0;
            let mut draw = |p: &Peer| {
                n += 1;
                let (step, label) = change(n);
                paint(p, &s, busy_page(step, label));
            };
            draw(&p);
            w.pump(&mut p);
            id += 1;
            let step = click(&w);
            w.handle(act(id, &picture, step), approved);
            let result = w.animate(&mut p, &mut h, draw);
            w.pump(&mut p);
            let expected = match (lands, approved) {
                (true, _) => (Outcome::Done, 1),
                (false, true) => (Outcome::Changed, 0),
                (false, false) => (Outcome::Stale, 0),
            };
            let got = (result, std::mem::take(&mut p.app.presses));
            assert_eq!(got, expected, "{case}, approved {approved}");
        }
    }

    // An ordinary page: the cursor blinks and everything else moves, at 60
    // pictures a second.
    let busy: Vec<_> = (0..24).map(|n| pixels(busy_page(n, "12"))).collect();
    app.show(&[fake::button("Photos", area)]);
    let keep = &mut |w: &mut World, _: &mut Helper, _| w.tell(&app);
    let before = fifty_clicks("animated page", (&mut w, &mut p, &s, &mut h), &busy, keep);
    assert!(before < 50);
}

type Page<'a> = (&'a mut World, &'a mut Peer, &'a WlSurface, &'a mut Helper);

// The clicks have to land. On a busy computer one can come too late, and then
// Voice looks again. Never a press without its answer, or the other way round.
// Returns how many the older rule would have let through, which allowed no
// drawing at all.
fn fifty_clicks(
    name: &str,
    (w, p, s, h): Page,
    busy: &[Vec<u8>],
    prepare: &mut dyn FnMut(&mut World, &mut Helper, u64),
) -> i32 {
    let (mut done, mut before, mut n) = (0, 0, 0);
    let mut took = [vec![], vec![]];
    for id in 100..150 {
        show(p, s, &busy[n % busy.len()]);
        let picture = w.look(p, h);
        prepare(w, h, id);
        // The helper needs time to decide, and the page moves on.
        for _ in 0..3 {
            n += 1;
            show(p, s, &busy[n % busy.len()]);
            w.pump(p);
        }
        let used = w.session().grants[&TaskId(1)].pictures.back().unwrap();
        before += i32::from(used.matches_scene(&w.data.state, true));
        let start = Instant::now();
        let step = Step::Click {
            at: w.middle(),
            button: Button::Left,
        };
        w.handle(act(id, &picture, step), id % 2 == 0);
        let result = w.animate(p, h, |p| {
            n += 1;
            show(p, s, &busy[n % busy.len()]);
        });
        took[(id % 2) as usize].push(start.elapsed());
        done += i32::from(result == Outcome::Done);
    }
    w.pump(p);
    for (took, kind) in took.iter_mut().zip(["after a yes", "without a question"]) {
        took.sort();
        let (median, slowest) = (took[took.len() / 2], took[took.len() - 1]);
        eprintln!("{name}, {kind}: median {median:?}, slowest {slowest:?}");
    }
    let presses = std::mem::take(&mut p.app.presses);
    assert_eq!(usize::try_from(done), Ok(presses), "{name}");
    assert!(done >= 48, "{name}: only {done} of 50 landed");
    before
}

// A dialog with a button, a price or title near it, and something that moves.
fn offer(text: &'static str, (left, top): (i32, i32), ink: u32) -> impl Fn(i32, i32) -> u32 {
    move |x, y| {
        if digits(text, left, top)(x, y) {
            ink
        } else if digits("00", 238, 193)(x, y) {
            0x101010
        } else if rounded(x, y) {
            0xe0e0e0
        } else {
            0xffffff
        }
    }
}

// A ring with a gap that turns, as most apps draw it.
fn ring(step: i32, (cx, cy): (i32, i32)) -> impl Fn(i32, i32) -> bool {
    move |x, y| {
        let (x, y) = ((x - cx) as f32, (y - cy) as f32);
        let r = x.hypot(y);
        let turn = y.atan2(x) + std::f32::consts::PI + step as f32 * 0.4;
        (9. ..=12.).contains(&r) && turn % std::f32::consts::TAU > 1.6
    }
}

#[test]
fn a_symbol_or_a_picture_near_the_button_may_move_after_a_yes() {
    let Some((mut w, mut p, s, mut h, _app, _keep)) = one_page() else {
        return;
    };
    let busy: Vec<_> = (0..24)
        .map(|n| {
            let still = offer("45", (238, 130), 0x101010);
            let symbol = ring(n, (330, 140));
            pixels(move |x, y| {
                if symbol(x, y) {
                    0x2060c0
                } else if x < 180 && (90..150).contains(&y) {
                    // A soft video.
                    let light = 120 + ((x + n * 9) % 180 - 90).abs() + y / 4;
                    (light << 16 | light << 8 | 90) as u32
                } else {
                    still(x, y)
                }
            })
        })
        .collect();
    let keep = &mut |_: &mut World, _: &mut Helper, _| {};
    fifty_clicks("moving dialog", (&mut w, &mut p, &s, &mut h), &busy, keep);
}

#[test]
fn a_yes_covers_only_the_dialog_the_user_read() {
    let Some((mut w, mut p, s, mut h, app, _keep)) = one_page() else {
        return;
    };
    let mut id = 0;
    let places = [
        ("a price above", (238, 130)),
        ("a price below", (238, 256)),
        ("a price on the left", (50, 193)),
        ("the title", (238, 80)),
    ];
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Why {
        Core,
        Voice,
        Read,
        Nothing,
    }
    for (name, place) in places {
        for why in [Why::Core, Why::Voice, Why::Read, Why::Nothing] {
            for changes in [true, false] {
                app.show(&[fake::button("Next", (190, 182, 120, 36))]);
                paint(&p, &s, offer("11", place, 0x101010));
                let picture = w.look(&mut p, &mut h);
                w.tell(&app);
                let after = if changes { "99" } else { "11" };
                paint(&p, &s, offer(after, place, 0x101010));
                w.pump(&mut p);
                id += 1;
                let at = w.middle();
                let button = Button::Left;
                let mut msg = act(id, &picture, Step::Click { at, button });
                if let (Why::Read, ToCore::Act { read, .. }) = (why, &mut msg) {
                    *read = Some(Area {
                        x: at.x - 300.,
                        y: at.y - 160.,
                        w: 600.,
                        h: 250.,
                    });
                }
                if let (Why::Voice, ToCore::Act { words, .. }) = (why, &mut msg) {
                    *words = Some("Press Next?".into());
                }
                w.handle(msg, matches!(why, Why::Core | Why::Voice));
                let lands = !changes || why == Why::Nothing;
                let expected = match (lands, why) {
                    (true, _) => (Outcome::Done, 1),
                    (_, Why::Core | Why::Voice) => (Outcome::Changed, 0),
                    _ => (Outcome::Stale, 0),
                };
                let result = w.outcome(&mut h);
                w.pump(&mut p);
                let got = (result, std::mem::take(&mut p.app.presses));
                assert_eq!(got, expected, "{name}, {why:?}, changes {changes}");
            }
        }
    }
}

#[test]
fn a_price_that_fades_or_counts_up_is_no_moving_symbol() {
    let Some((mut w, mut p, s, mut h, _app, _keep)) = one_page() else {
        return;
    };
    let place = (238, 130);
    let gray = |level: i32| (level << 16 | level << 8 | level) as u32;
    let counts = ["12", "23", "34", "48", "57", "63", "71", "86", "90", "95"];
    type Draw<'a> = Box<dyn Fn(i32) -> Vec<u8> + 'a>;
    let cases: [(&str, Draw); 3] = [
        (
            "fades within a quarter of a second",
            Box::new(|n| {
                let (text, level) = match n {
                    ..=7 => ("11", n * 36),
                    _ => ("99", (15 - n).max(0) * 36),
                };
                pixels(offer(text, place, gray(level)))
            }),
        ),
        (
            "counts up",
            Box::new(|n| {
                let text = counts.get(n as usize / 2).copied().unwrap_or("99");
                pixels(offer(text, place, 0x101010))
            }),
        ),
        (
            "changes while a symbol turns",
            Box::new(|n| {
                let (page, symbol) = (offer("99", place, 0x101010), ring(n, (330, 140)));
                pixels(|x, y| if symbol(x, y) { 0x2060c0 } else { page(x, y) })
            }),
        ),
    ];
    for (id, (name, draw)) in cases.iter().enumerate() {
        let frames: Vec<_> = (0..48).map(draw).collect();
        paint(&p, &s, offer("11", place, 0x101010));
        let picture = w.look(&mut p, &mut h);
        let at = w.middle();
        // The change has begun.
        let mut n = 3;
        show(&p, &s, &frames[n]);
        w.pump(&mut p);
        let button = Button::Left;
        w.handle(act(id as u64, &picture, Step::Click { at, button }), true);
        let result = w.animate(&mut p, &mut h, |p| {
            n += 1;
            show(p, &s, &frames[n.min(47)]);
        });
        w.pump(&mut p);
        assert_eq!((result, p.app.presses), (Outcome::Changed, 0), "{name}");
    }
}

#[test]
fn keys_without_a_place_need_an_app_that_has_not_drawn() {
    let mut w = World::new();
    if !w.graphics() {
        return;
    }
    let mut p = w.client();
    let (s, _x, _t) = w.window(&mut p, "Page", "firefox");
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    result(&mut h);
    let field = p.app.tim.as_ref().unwrap().get_text_input(
        p.app.seat.as_ref().unwrap(),
        &p.queue.handle(),
        (),
    );
    let app = fake::App::start((500, 400));
    app.show(&[fake::field(79, (30, 50, 200, 40))]);
    let mut id = 0;
    let mut press = |w: &mut World, p: &mut Peer, read: bool, step: Step| {
        paint(p, &s, busy_page(0, "12"));
        let picture = w.look(p, &mut h);
        if read {
            w.tell(&app);
        }
        paint(p, &s, busy_page(1, "12"));
        w.pump(p);
        id += 1;
        w.handle(act(id, &picture, step), false);
        w.outcome(&mut h)
    };
    let enter = Step::Press {
        key: "Enter".into(),
    };
    let text = |n| Step::Type {
        text: "a".repeat(n),
        replace: false,
    };
    assert_eq!(press(&mut w, &mut p, false, enter.clone()), Outcome::Done);
    assert_eq!(press(&mut w, &mut p, true, enter.clone()), Outcome::Stale);
    assert_eq!(press(&mut w, &mut p, true, text(1)), Outcome::Stale);
    // The app says where its text cursor is. That place can be compared.
    field.enable();
    field.set_cursor_rectangle(40, 60, 1, 20);
    field.commit();
    w.pump(&mut p);
    assert_eq!(press(&mut w, &mut p, true, enter.clone()), Outcome::Done);
    assert_eq!(press(&mut w, &mut p, true, text(1)), Outcome::Done);
    paint(&p, &s, busy_page(0, "12"));
    let picture = w.look(&mut p, &mut h);
    w.tell(&app);
    app.show(&[fake::field(40, (30, 50, 200, 40))]);
    w.handle(act(90, &picture, text(1)), false);
    assert_eq!(w.outcome(&mut h), Outcome::Stale, "now a password field");

    // A long text draws its own letters while it is typed.
    app.show(&[fake::field(79, (30, 50, 200, 40))]);
    paint(&p, &s, busy_page(0, "12"));
    let picture = w.look(&mut p, &mut h);
    w.tell(&app);
    w.handle(act(91, &picture, text(60)), false);
    let mut n = 0;
    let typed = w.animate(&mut p, &mut h, |p| {
        n += 1;
        paint(p, &s, busy_page(n, "12"));
    });
    assert_eq!(typed, Outcome::Done);
}

type Keep = (xdg_surface::XdgSurface, XdgToplevel, wl_pointer::WlPointer);

// One watched window with a text field, in an app that answers questions.
fn one_page() -> Option<(World, Peer, WlSurface, Helper, fake::App, Keep)> {
    let mut w = World::new();
    if !w.graphics() {
        return None;
    }
    let mut p = w.client();
    let (s, x, t) = w.window(&mut p, "Page", "firefox");
    let seat = p.app.seat.as_ref().unwrap();
    let pointer = seat.get_pointer(&p.queue.handle(), ());
    w.settle();
    let mut h = w.live();
    w.handle(watch(1), true);
    result(&mut h);
    Some((w, p, s, h, fake::App::start((500, 400)), (x, t, pointer)))
}

fn field(p: &Peer, y: i32) -> Ti {
    let seat = p.app.seat.as_ref().unwrap();
    let manager = p.app.tim.as_ref().unwrap();
    let field = manager.get_text_input(seat, &p.queue.handle(), ());
    move_caret(&field, y);
    field
}

fn move_caret(field: &Ti, y: i32) {
    field.enable();
    field.set_cursor_rectangle(40, y, 1, 20);
    field.commit();
}

impl World {
    fn session(&self) -> &Session {
        self.data.state.live.session.as_ref().unwrap()
    }

    /// Turn until Voice is in the middle of a text.
    #[track_caller]
    fn until_typing(&mut self) {
        let end = Instant::now() + Duration::from_secs(5);
        while self.session().typing.is_none() {
            assert!(Instant::now() < end, "no text");
            self.turn();
        }
    }

    // What Voice sends after a spoken stop. Core reads it from its socket
    // while the step is running.
    fn spoken_stop(&mut self, p: &mut Peer, h: &mut Helper, task: u32) {
        let mut stop = watch(task);
        if let ToCore::Watch { per_second, .. } = &mut stop {
            *per_second = 0;
        }
        let bytes = serde_json::to_vec(&stop).unwrap();
        h.0.write_all(&(bytes.len() as u32).to_be_bytes()).unwrap();
        h.0.write_all(&bytes).unwrap();
        self.pump(p);
    }
}

#[test]
fn a_spoken_stop_ends_the_running_step_at_once() {
    let Some((mut w, mut p, s, mut h, app, _keep)) = one_page() else {
        return;
    };
    let _field = field(&p, 60);
    w.pump(&mut p);
    for (id, what) in [
        "check",
        "approved check",
        "text",
        "hold",
        "dialog",
        "waiting step",
    ]
    .into_iter()
    .enumerate()
    {
        let id = id as u64;
        if id > 0 {
            w.handle(watch(1), true);
            assert_eq!(result(&mut h), Outcome::Done);
        }
        app.show(&[fake::button("Photos", (190, 182, 120, 36))]);
        paint(&p, &s, busy_page(0, "12"));
        let picture = w.look(&mut p, &mut h);
        let middle = w.middle();
        let click = Step::Click {
            at: middle,
            button: Button::Left,
        };
        match what {
            "check" | "approved check" => {
                w.tell(&app);
                fake::SLOW.store(60, std::sync::atomic::Ordering::Relaxed);
                w.handle(act(id, &picture, click), what != "check");
                assert!(w.session().checking.is_some());
            }
            "text" => {
                let text = "a".repeat(4000);
                w.handle(
                    act(
                        id,
                        &picture,
                        Step::Type {
                            text,
                            replace: false,
                        },
                    ),
                    false,
                );
                w.until_typing();
            }
            "hold" => {
                let core = &mut w.data.state;
                let mut session = core.live.session.take().unwrap();
                session
                    .act(core, id, TaskId(1), picture.1, &Step::Move { to: middle })
                    .unwrap();
                let step = Step::Hold {
                    keys: vec!["w".into()],
                    buttons: vec![Button::Left],
                    look: Some(Point { x: 90., y: 0. }),
                    ms: 5000,
                };
                session.act(core, id, TaskId(1), picture.1, &step).unwrap();
                core.live.session = Some(session);
                assert!(w.session().held.is_some());
            }
            "dialog" => {
                w.data.state.live.settings.strict = true;
                w.handle(act(id, &picture, click), false);
                w.data.state.live.settings.strict = false;
                assert!(w.session().prompt.is_some());
            }
            _ => {
                let mut session = w.data.state.live.session.take().unwrap();
                session.queue.push_back(act(id, &picture, click));
                w.data.state.live.session = Some(session);
            }
        }
        w.pump(&mut p);
        let before = p.app.presses;
        w.spoken_stop(&mut p, &mut h, 1);
        let session = w.session();
        assert!(!session.busy() && session.held.is_none(), "{what}");
        assert!(session.queue.is_empty() && session.grants[&TaskId(1)].paused);
        assert!(w.data.state.pending_confirm.is_none(), "{what}");
        if what != "hold" {
            assert_eq!(w.outcome(&mut h), Outcome::Paused, "{what}");
        }
        let seat = &w.data.state.seat;
        assert!(seat.get_keyboard().unwrap().pressed_keys().is_empty());
        assert!(!seat.get_pointer().unwrap().is_grabbed());
        let end = Instant::now() + Duration::from_millis(150);
        while Instant::now() < end {
            w.turn();
            w.pump(&mut p);
            while let Some(msg) = h.next() {
                assert!(!matches!(msg, ToHelper::Outcome { .. }), "{what}: {msg:?}");
            }
        }
        assert_eq!(p.app.presses, before, "{what}");
        fake::SLOW.store(0, std::sync::atomic::Ordering::Relaxed);
        p.app.presses = 0;
        w.data.state.live_control(TaskId(1), Control::Stop);
        while h.next().is_some() {}
    }
}

#[test]
fn a_spoken_stop_leaves_the_other_task_alone() {
    let mut w = World::new();
    let mut h = w.live();
    // The first task waits for its answer, and another one waits behind it.
    w.handle(watch(1), false);
    assert!(w.session().prompt.is_some());
    let mut session = w.data.state.live.session.take().unwrap();
    session.queue.push_back(watch(1));
    session.queue.push_back(watch(2));
    session.halt(&mut w.data.state, TaskId(1)).unwrap();
    assert!(session.prompt.is_none());
    assert_eq!(session.queue, [watch(2)]);
    w.data.state.live.session = Some(session);
    assert!(h.next().is_none(), "a stopped task needs no answer");
}

#[test]
fn repeated_reports_behind_a_slow_click_do_not_end_the_session() {
    let mut w = World::new();
    let _h = w.live();
    let report = |read, state| {
        ToCore::Status(Status {
            heard: "Find a helmet".into(),
            read,
            tasks: vec![TaskLine {
                task: TaskId(1),
                title: "Editor".into(),
                state,
                place: None,
            }],
        })
    };
    let session = w.data.state.live.session.as_mut().unwrap();
    for read in 0..40 {
        assert!(session.enqueue(report(read, TaskState::Working)));
    }
    assert_eq!(session.queue, [report(39, TaskState::Working)]);
    // Voice also asks for the controls of each new picture in between.
    let controls = |task, frame| ToCore::ReadControls {
        task: TaskId(task),
        frame,
        window: 1,
    };
    for n in 0..40 {
        assert!(session.enqueue(controls(1, n)));
        assert!(session.enqueue(controls(2, n)));
        assert!(session.enqueue(report(n as usize, TaskState::Working)));
    }
    assert_eq!(
        session.queue,
        [
            controls(1, 39),
            controls(2, 39),
            report(39, TaskState::Working)
        ]
    );
    // A stop between two reports must still arrive.
    assert!(session.enqueue(report(0, TaskState::Stopped)));
    assert!(session.enqueue(report(1, TaskState::Working)));
    assert_eq!(session.queue.len(), 5);
    // Nothing moves past a step.
    assert!(session.enqueue(watch(1)));
    assert!(session.enqueue(controls(1, 40)));
    assert!(session.enqueue(report(2, TaskState::Working)));
    assert_eq!(session.queue.len(), 8);
    // Everything else still counts towards the limit.
    while session.queue.len() < LIMIT {
        assert!(session.enqueue(watch(1)));
    }
    assert!(!session.enqueue(watch(1)));
    session.queue.clear();
}

#[test]
fn a_new_look_rounds_the_size_of_a_window_the_same_way() {
    for scale in [1.25, 1.5, 1.75] {
        let mut w = World::new();
        if !w.graphics() {
            return;
        }
        let o = w.data.state.space.outputs().next().unwrap().clone();
        o.change_current_state(None, None, Some(Scale::Fractional(scale)), None);
        let mut p = w.client();
        let (s, _x, _t) = w.window(&mut p, "Page", "firefox");
        w.settle();
        let mut h = w.live();
        w.handle(watch(1), true);
        result(&mut h);
        let id = w.data.state.focused_window().unwrap();
        let window = crate::layout::window_state(&id).unwrap().id;
        for (task, size) in (2..).zip([(501, 402), (499, 399), (487, 333), (401, 299)]) {
            show_sized(&p, &s, size, &vec![0xff; (size.0 * size.1 * 4) as usize]);
            w.pump(&mut p);
            let place = Place::Window { window };
            let o = w.data.state.space.outputs().next().unwrap().clone();
            for edge in [1280, 600, 411] {
                let (seen, _) = eyes::scene(&w.data.state, &place, &o, edge).unwrap();
                let case = format!("{task}: scale {scale}, {size:?}, edge {edge}");
                assert!(seen.matches_scene(&w.data.state, true), "{case}");
            }
        }
    }
}

#[test]
fn text_stops_when_the_cursor_goes_to_another_field() {
    let Some((mut w, mut p, s, mut h, _app, _keep)) = one_page() else {
        return;
    };
    let field = field(&p, 60);
    type Change = fn(&Ti, i32);
    let cases: [(&str, Change, bool); 4] = [
        (
            "the text moves it along",
            |f, n| caret(f, 40 + n % 40 * 8, 60 + n / 40 * 24),
            true,
        ),
        (
            "the page scrolls by a line",
            |f, n| caret(f, 40, 60 - (n / 20).min(2) * 20),
            true,
        ),
        ("another field below", |f, _| caret(f, 40, 300), false),
        (
            "no field",
            |f, _| {
                f.disable();
                f.commit()
            },
            false,
        ),
    ];
    for (id, (name, change, ends_well)) in cases.into_iter().enumerate() {
        move_caret(&field, 60);
        paint(&p, &s, busy_page(0, "12"));
        let picture = w.look(&mut p, &mut h);
        let text = "a".repeat(if ends_well { 400 } else { 4000 });
        w.handle(
            act(
                id as u64,
                &picture,
                Step::Type {
                    text,
                    replace: false,
                },
            ),
            false,
        );
        w.until_typing();
        let mut n = 0;
        let start = Instant::now();
        let result = w.animate(&mut p, &mut h, |_| {
            n += 1;
            change(&field, n);
        });
        let expected = if ends_well {
            Outcome::Done
        } else {
            Outcome::Stale
        };
        assert_eq!(result, expected, "{name}");
        // 4000 letters take at least 750 ms.
        assert!(
            ends_well || start.elapsed() < Duration::from_millis(500),
            "{name}"
        );
    }
}

// A key, a click or a turn of the wheel in the middle of a text ends it. The
// mouse alone does not.
#[test]
fn text_stops_when_the_user_types_too() {
    let Some((mut w, mut p, s, mut h, _app, _keep)) = one_page() else {
        return;
    };
    let _field = field(&p, 60);
    type Hand = fn(&mut WorkspaceCore);
    let cases: [(&str, Hand, bool); 4] = [
        ("the mouse moves", |c| c.live_pointer_distance(5.), true),
        ("a key goes up", |c| c.live_key_event(false, false), true),
        ("a key goes down", |c| c.live_key_event(true, false), false),
        ("a click", |c| c.live_physical(false), false),
    ];
    for (id, (name, hand, ends_well)) in cases.into_iter().enumerate() {
        w.data.state.live.session.as_mut().unwrap().hand = None;
        paint(&p, &s, busy_page(0, "12"));
        let picture = w.look(&mut p, &mut h);
        let text = "a".repeat(if ends_well { 400 } else { 4000 });
        let step = Step::Type {
            text,
            replace: false,
        };
        w.handle(act(id as u64, &picture, step), false);
        w.until_typing();
        hand(&mut w.data.state);
        assert_eq!(w.session().typing.is_some(), ends_well, "{name}");
        let expected = if ends_well {
            Outcome::Done
        } else {
            Outcome::Stale
        };
        assert_eq!(w.outcome(&mut h), expected, "{name}");
    }
}

fn caret(field: &Ti, x: i32, y: i32) {
    field.set_cursor_rectangle(x, y, 1, 20);
    field.commit();
}

// Photos and video have few thin strokes. Every digit has some, wherever it
// lies.
#[test]
fn a_changed_digit_is_writing_at_every_place_and_size() {
    let sample = |color: &dyn Fn(i32, i32) -> u32| {
        let path = memfd_create(c"page", MemfdFlags::CLOEXEC).unwrap();
        let mut file = std::fs::File::from(path);
        file.write_all(&pixels(color)).unwrap();
        file
    };
    let at = Point { x: 250., y: 360. };
    let read = |file: &std::fs::File| fresh::Sample::whole(file, (500, 400), at).unwrap();
    for n in 0..40 {
        let place = (40 + n * 5, 30 + n * 3);
        for (a, b) in [("1", "7"), ("5", "6"), ("3", "8"), ("0", "8"), ("4", "1")] {
            let (old, new) = (sample(&offer(a, place, 0)), sample(&offer(b, place, 0)));
            let spots = read(&old).same(&read(&new), &[]);
            assert!(
                spots.is_none_or(|s| !s.is_empty()),
                "{a} to {b} at {place:?}"
            );
        }
        // A soft picture that moves is no writing.
        let photo = move |shift: i32| {
            move |x: i32, y: i32| {
                let wave = |v: i32, l: f32| ((v + shift * 7) as f32 / l).sin() * 60.;
                let light = (128. + wave(x, 23.) + wave(y, 31.)) as u32;
                light << 16 | light << 8 | 90
            }
        };
        let (old, new) = (sample(&photo(n)), sample(&photo(n + 1 + n % 5)));
        let spots = read(&old).same(&read(&new), &[]);
        assert!(spots.is_some_and(|s| s.is_empty()), "photo {n}");
    }
}

const STOPS: &str = concat!(
    include_str!("../../../voice-protocol/src/said/stops.txt"),
    include_str!("../../../voice-protocol/src/said/more-stops.txt")
);

fn lines(list: &'static str) -> impl Iterator<Item = &'static str> {
    list.lines().filter(|l| !l.is_empty())
}

/// What Voice gets if it looks at the screen for this task.
fn looks(w: &mut World, h: &mut Helper, task: u32) -> Outcome {
    while h.next().is_some() {}
    w.handle(watch(task), false);
    assert!(w.data.state.live.session.as_ref().unwrap().prompt.is_none());
    result(h)
}

// No model takes part here. Whatever Voice answers, the words alone decide.
#[test]
fn only_words_that_ask_for_something_open_the_screen_again() {
    use voice_protocol::meaning::{meaning, Meaning};
    let (mut w, mut h) = during_a_sentence();
    let mut count = 0;
    for words in lines(STOPS) {
        voice_pauses(&mut w, 1);
        w.data.state.live_voice_started();
        w.data.state.live_transcript(words);
        assert_eq!(looks(&mut w, &mut h, 1), Outcome::Paused, "{words}");
        if meaning(words) != Meaning::Question {
            assert_eq!(looks(&mut w, &mut h, 2), Outcome::Paused, "{words}");
        }
        count += 1;
    }
    assert_eq!(count, 501);
    for words in [
        "Go on.",
        "The cheaper one, please.",
        "Edinburgh instead.",
        "Mach weiter.",
        "Find me a train to Leeds.",
    ] {
        voice_pauses(&mut w, 1);
        w.data.state.live_voice_started();
        w.data.state.live_transcript(words);
        assert_eq!(looks(&mut w, &mut h, 1), Outcome::Done, "{words}");
    }
}

#[test]
fn a_pause_or_a_stop_counts_between_the_words_and_the_next_look() {
    type Act = fn(&mut WorkspaceCore);
    let acts: [(&str, Act); 2] = [
        ("pause", |c| c.live_control(TaskId(1), Control::Pause)),
        ("stop", |c| c.live_control(TaskId(1), Control::Stop)),
    ];
    for early in [true, false] {
        for (name, act) in acts {
            for task in [1, 2] {
                // A button belongs to the task it is on.
                if task == 2 && matches!(name, "pause" | "stop") {
                    continue;
                }
                let (mut w, mut h) = during_a_sentence();
                if early {
                    voice_pauses(&mut w, 1);
                }
                w.data.state.live_transcript("No, the cheaper one.");
                act(&mut w.data.state);
                let got = looks(&mut w, &mut h, task);
                assert_ne!(got, Outcome::Done, "{name} {early} {task}");
            }
        }
        // Without them the same words do go on, with the mouse or one
        // Escape too.
        for hand in [None, Some(false), Some(true)] {
            let (mut w, mut h) = during_a_sentence();
            if early {
                voice_pauses(&mut w, 1);
            }
            w.data.state.live_transcript("No, the cheaper one.");
            if let Some(escape) = hand {
                w.data.state.live_physical(escape);
            }
            assert_eq!(looks(&mut w, &mut h, 1), Outcome::Done, "{hand:?}");
        }
    }
}

#[test]
fn a_hand_on_the_mouse_takes_nothing_back() {
    for (moved, expected) in [(3., Outcome::Done), (90., Outcome::Done)] {
        let (mut w, mut h) = during_a_sentence();
        voice_pauses(&mut w, 1);
        w.data.state.live_transcript("No, the cheaper one.");
        for _ in 0..4 {
            w.data.state.live_pointer_distance(moved);
        }
        assert_eq!(looks(&mut w, &mut h, 1), expected, "{moved}");
    }
}

#[test]
fn pause_means_the_task_before_the_music() {
    let mut w = World::new();
    let mut h = w.live();
    // Without a task it is for the player.
    assert_eq!(w.data.state.live_steer("Pause."), None);
    assert_eq!(w.data.state.live_steer("Go on."), None);
    w.handle(watch(1), true);
    assert_eq!(result(&mut h), Outcome::Done);
    assert_eq!(w.data.state.live_steer("Go on."), None);
    assert_eq!(w.data.state.live_steer("Pause the music."), None);
    let said = w.data.state.live_steer("Pause.");
    assert_eq!(said, Some("Paused. Say \"go on\" to continue."));
    assert_eq!(looks(&mut w, &mut h, 1), Outcome::Paused);
    assert_eq!(w.data.state.live_steer("Go on."), Some("Going on."));
    assert_eq!(looks(&mut w, &mut h, 1), Outcome::Done);
}

#[test]
fn a_voice_that_may_only_look_moves_nothing() {
    let mut w = World::new();
    w.data.state.live.settings.real = Real::See;
    let mut p = w.client();
    let _a = w.window(&mut p, "Editor", "org.example.Editor");
    w.settle();
    let a = w.data.state.focused_window().unwrap();
    let a = crate::layout::window_state(&a).unwrap().id;
    let _b = w.window(&mut p, "Notes", "org.example.Notes");
    w.settle();
    let focused = w.data.state.focused_window();
    let mut h = w.live();
    w.data.state.live_voice_started();
    assert!(matches!(
        h.next(),
        Some(ToHelper::Turn { hands: false, .. })
    ));

    let pointer = w.data.state.seat.get_pointer().unwrap();
    let at = pointer.current_location();
    let here = Point { x: 300., y: 300. };
    let there = Point { x: 301., y: 300. };
    let left = Button::Left;
    for (task, place) in [
        (
            1,
            Place::Screen {
                output: "DP-1".into(),
            },
        ),
        (2, Place::Window { window: a }),
    ] {
        w.handle(
            ToCore::Watch {
                task: TaskId(task),
                place: place.clone(),
                per_second: 1,
                longest_edge: 1280,
            },
            true,
        );
        assert!(
            matches!(
                h.next(),
                Some(ToHelper::Watching {
                    result: Outcome::Done,
                    ..
                })
            ),
            "it can look"
        );
        let (picture, _) = eyes::scene(
            &w.data.state,
            &place,
            &w.data.state.space.outputs().next().unwrap().clone(),
            1280,
        )
        .unwrap();
        let frame = picture.frame;
        let s = w.data.state.live.session.as_mut().unwrap();
        s.grants
            .get_mut(&TaskId(task))
            .unwrap()
            .pictures
            .push_back(picture);
        let steps = [
            Step::Move { to: here },
            Step::Click {
                at: here,
                button: left,
            },
            Step::Click {
                at: here,
                button: Button::Middle,
            },
            Step::Drag {
                from: here,
                to: there,
            },
            Step::Scroll { at: here, steps: 1 },
            Step::Type {
                text: "hello".into(),
                replace: false,
            },
            Step::Press {
                key: "Escape".into(),
            },
            Step::Press {
                key: "ctrl+w".into(),
            },
            Step::Hold {
                keys: vec!["w".into()],
                buttons: vec![left],
                look: None,
                ms: 50,
            },
            Step::Hold {
                keys: vec![],
                buttons: vec![],
                look: Some(there),
                ms: 50,
            },
            Step::OpenApp {
                name: "Editor".into(),
            },
            Step::OpenLink {
                url: "https://shop.example/".into(),
            },
            Step::Focus { window: a },
            Step::Desktop {
                tool: voice_protocol::Tool::FocusWindow {
                    name: "Editor".into(),
                },
            },
            Step::Desktop {
                tool: voice_protocol::Tool::WorkspaceInfo {},
            },
        ];
        // Not even after a yes.
        for approved in [false, true] {
            for (i, step) in steps.iter().enumerate() {
                let id = i as u64 + 1;
                w.handle(
                    ToCore::Act {
                        words: None,
                        id,
                        task: TaskId(task),
                        frame,
                        step: step.clone(),
                        read: None,
                    },
                    approved,
                );
                let no = ToHelper::Outcome {
                    id,
                    result: Outcome::NotAllowed,
                };
                assert_eq!(h.next(), Some(no), "{step:?}");
            }
            w.handle(
                ToCore::Ask {
                    id: 90,
                    task: TaskId(task),
                    text: "Click here?".into(),
                },
                approved,
            );
            assert_eq!(
                h.next(),
                Some(ToHelper::Outcome {
                    id: 90,
                    result: Outcome::NotAllowed
                })
            );
            w.handle(ToCore::Show { task: TaskId(task) }, approved);
        }
        // The wall behind the first one holds alone.
        let mut s = w.data.state.live.session.take().unwrap();
        for step in &steps {
            let done = s.act(&mut w.data.state, 1, TaskId(task), frame, step);
            assert_eq!(done, Err(Outcome::NotAllowed), "{step:?}");
        }
        assert!(s.held.is_none() && s.typing.is_none() && s.prompt.is_none());
        w.data.state.live.session = Some(s);
        // A drawing changes nothing in an app.
        w.handle(
            ToCore::Draw {
                id: 91,
                task: TaskId(task),
                frame,
                shapes: vec![Shape::Circle {
                    around: Area {
                        x: 280.,
                        y: 280.,
                        w: 40.,
                        h: 40.,
                    },
                }],
            },
            false,
        );
        assert_eq!(
            h.next(),
            Some(ToHelper::Outcome {
                id: 91,
                result: Outcome::Done
            })
        );
        w.handle(
            ToCore::Watch {
                task: TaskId(task),
                place,
                per_second: 0,
                longest_edge: 1280,
            },
            false,
        );
        while h.next().is_some() {}
    }
    assert_eq!(pointer.current_location(), at);
    assert_eq!(w.data.state.focused_window(), focused);
}

#[test]
fn the_first_question_says_that_voice_can_only_look() {
    let text = screen_consent(
        "What is this?",
        "DP-2",
        "the local server",
        (None, &[]),
        false,
    );
    assert!(text.contains("can look at apps on DP-2") && text.contains("can't click or type"));
    assert!(!text.contains("open apps") && text.contains("turn off access"));
    let mut w = World::new();
    w.data.state.live.settings.real = Real::See;
    let mut h = w.live();
    w.handle(watch(1), false);
    let body = w
        .data
        .state
        .live
        .session
        .as_ref()
        .unwrap()
        .prompt
        .as_ref()
        .unwrap();
    assert!(body.body.contains("can't click or type"));
    assert_eq!(h.next(), None);
}
