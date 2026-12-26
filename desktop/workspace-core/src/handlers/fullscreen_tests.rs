//! Exercise the real workspace switch and the client's configure over a socket pair.
use smithay::reexports::rustix::fs::{memfd_create, MemfdFlags};
use smithay::reexports::rustix::process::{pidfd_open, Pid, PidfdFlags};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::time::Duration;

use smithay::output::Scale;
use smithay::reexports::wayland_protocols::xdg::shell::client::{
    xdg_surface,
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::XdgWmBase,
};
use smithay::reexports::wayland_server::Display;
use smithay::utils::{IsAlive, Point, Rectangle, SealedFile, Transform};
use wayland_client::protocol::{
    wl_buffer::WlBuffer, wl_compositor::WlCompositor, wl_registry, wl_shm, wl_shm_pool::WlShmPool,
    wl_surface::WlSurface,
};
use wayland_client::{Connection, Dispatch, QueueHandle};

use crate::layout::LayoutKind;
use crate::screenfit::desk::{plug, DP1_ID};
use crate::state::{ClientState, WorkspaceCore};
use crate::workspace::WorkspacePolicy;

#[derive(Default)]
struct App {
    compositor: Option<WlCompositor>,
    shell: Option<XdgWmBase>,
    shm: Option<wl_shm::WlShm>,
    size: Option<smithay::utils::Size<i32, smithay::utils::Logical>>,
    configures: usize,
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
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for App {
    fn event(
        app: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            app.configures += 1;
            surface.ack_configure(serial);
        }
    }
}

wayland_client::delegate_noop!(App: ignore WlCompositor);
wayland_client::delegate_noop!(App: ignore WlSurface);
wayland_client::delegate_noop!(App: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(App: ignore WlShmPool);
wayland_client::delegate_noop!(App: ignore WlBuffer);
wayland_client::delegate_noop!(App: ignore XdgWmBase);
impl Dispatch<XdgToplevel, ()> for App {
    fn event(
        app: &mut Self,
        _: &XdgToplevel,
        event: xdg_toplevel::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event {
            app.size = (width > 0 && height > 0).then(|| (width, height).into());
        }
    }
}

fn round_trip(mode: &str, start: &str, policy: WorkspacePolicy, pixels: &std::fs::File) {
    eprintln!("{mode} {start} {policy:?}");
    let mut events = calloop::EventLoop::try_new().unwrap();
    let display = Display::new().unwrap();
    let mut display_handle = display.handle();
    let mut state = WorkspaceCore::new(&mut events, display);
    let output = plug(
        &mut state,
        "DP-1",
        DP1_ID,
        (1600, 1000),
        Transform::_90,
        Scale::Fractional(1.25),
        (320, 80),
    );
    let screen = state.space.output_geometry(&output).unwrap();
    state.workspace_policy = policy;
    state.set_workspace_layout(0, LayoutKind::from_mode(mode).unwrap());
    let (server, client) = UnixStream::pair().unwrap();
    // An old kernel does not say who connected.
    let known = start != "force close, unknown";
    let peer = ClientState {
        wayland_peer: known.then(|| crate::live::controls::PeerSocket::new(&server)),
        ..ClientState::default()
    };
    display_handle
        .insert_client(server, Arc::new(peer))
        .unwrap();
    let mut data = crate::CalloopData {
        state,
        display_handle,
    };
    let conn = Connection::from_socket(client).unwrap();
    let mut queue = conn.new_event_queue();
    let q = queue.handle();
    let mut pump = |data: &mut crate::CalloopData, app: &mut App| {
        conn.flush().unwrap();
        events.dispatch(Duration::ZERO, data).unwrap();
        data.display_handle.flush_clients().unwrap();
        if let Some(read) = conn.prepare_read() {
            let _ = read.read();
        }
        queue.dispatch_pending(app).unwrap();
    };
    let mut app = App::default();
    let _registry = conn.display().get_registry(&q, ());
    pump(&mut data, &mut app);
    let surface = app.compositor.as_ref().unwrap().create_surface(&q, ());
    let xdg = app
        .shell
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &q, ());
    let top = xdg.get_toplevel(&q, ());
    let pool = app
        .shm
        .as_ref()
        .unwrap()
        .create_pool(pixels.as_fd(), 800 * 1280 * 4, &q, ());
    surface.commit();
    pump(&mut data, &mut app);
    let window = data.state.space.elements().next().unwrap().clone();
    let draw = |w, h| {
        let buffer = pool.create_buffer(0, w, h, 4 * w, wl_shm::Format::Xrgb8888, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
    };
    let first = app.size.unwrap_or((480, 360).into());
    draw(first.w, first.h);
    pump(&mut data, &mut app);
    match start {
        "maximised" => top.set_maximized(),
        "half" => {
            if !data.state.window_floats(&window) {
                data.state.toggle_focused_window_float();
            }
            let mut half = screen;
            half.size.w /= 2;
            data.state
                .snap_window(&window, half, screen, Some(window.geometry().size));
        }
        _ => {}
    }
    pump(&mut data, &mut app);
    let size = app.size.unwrap_or(window.geometry().size);
    draw(size.w, size.h);
    pump(&mut data, &mut app);
    if start == "spare" {
        // A second window, for the side screen. It stays there on every switch.
        let side = plug(
            &mut data.state,
            "DP-2",
            crate::screenfit::desk::DP2_ID,
            (1920, 1080),
            Transform::Normal,
            Scale::Integer(1),
            (2000, 0),
        );
        data.state.displays.primary = Some(output.name());
        let at = data.state.space.output_geometry(&side).unwrap().loc + Point::from((100, 100));
        let surface = app.compositor.as_ref().unwrap().create_surface(&q, ());
        let xdg = app
            .shell
            .as_ref()
            .unwrap()
            .get_xdg_surface(&surface, &q, ());
        let _top = xdg.get_toplevel(&q, ());
        surface.commit();
        pump(&mut data, &mut app);
        let buffer = pool.create_buffer(0, 480, 360, 4 * 480, wl_shm::Format::Xrgb8888, &q, ());
        surface.attach(Some(&buffer), 0, 0);
        surface.commit();
        pump(&mut data, &mut app);
        let state = &mut data.state;
        let other = state
            .space
            .elements()
            .find(|w| **w != window)
            .unwrap()
            .clone();
        state.space.map_element(other.clone(), at, false);
        state.hand_window_to_output_as(&other, "DP-2", Some(true));
        state.space.map_element(other.clone(), at, false);
        state.refresh_windows_snapshot();
        assert_eq!(state.output_name_for_window(&other), "DP-2");
        assert_eq!(state.output_name_for_window(&window), "DP-1");
        let row =
            |s: &WorkspaceCore| -> Vec<u64> { s.workspaces.iter().map(|w| w.stable_id).collect() };
        let two = row(state);
        assert_eq!(two.len(), 2, "the window and the spare");
        // Going to the spare adds nothing, and coming back removes nothing.
        for target in [1, 0, 1] {
            state.activate_workspace(target);
            assert_eq!(state.active_workspace, target as usize);
            assert_eq!(row(state), two);
            assert!(state.space.element_location(&other).is_some());
        }
        // A window on the spare brings the next one. The emptied one goes.
        state.move_window_to_workspace(&window, 1);
        state.ensure_workspace_invariant();
        let now = row(state);
        assert_eq!(now.len(), 2);
        assert_eq!(now[0], two[1]);
        assert_eq!(state.active_workspace, 0);
        assert!(state.workspace_occupied_as(0, true));
        // Without the option the side window counts too.
        state.space.unmap_elem(&window);
        assert!(!state.workspace_occupied_as(0, true));
        assert!(state.workspace_occupied_as(0, false));
        return;
    }
    if start == "overhang" {
        // A float partly off its screen snaps by key on the screen that owns it.
        let state = &mut data.state;
        let at = screen.loc - Point::from((20, 0));
        state.space.map_element(window.clone(), at, false);
        assert!(!screen.contains_rect(state.space.element_geometry(&window).unwrap()));
        // It came from a screen that is gone. After the snap it stays here.
        let id = crate::layout::window_state(&window).unwrap().id;
        let away = crate::screenreturn::entry(
            window.clone(),
            "gone",
            state.workspaces[0].stable_id,
            screen,
            at,
            screen.size,
            None,
            false,
            None,
        );
        state.away.insert(id, away);
        assert!(state.snap_to_zone(&window, crate::snap::SnapZone::Right));
        assert!(!state.away.contains_key(&id));
        let now = state.space.element_location(&window).unwrap();
        assert!(now.x >= screen.loc.x + screen.size.w / 2, "{now:?}");
        // Widened by hand, then another gap: it keeps its width and stays resized.
        let mut rec = crate::snap::record(&window).unwrap();
        rec.rect.loc.x -= 50;
        rec.rect.size.w += 50;
        rec.placed.loc.x = rec.rect.loc.x + 3;
        rec.resized = true;
        let (cell, at) = (rec.rect, rec.placed.loc);
        crate::snap::set_snap_record(&window, Some(rec));
        state.space.map_element(window.clone(), at, false);
        assert!(state.snap_refit_all());
        let now = crate::snap::record(&window).unwrap();
        assert_eq!((now.rect, now.resized), (cell, true));
        return;
    }
    if start.starts_with("force close") {
        // A window whose process cannot end goes away, a minimised one too.
        let pin = |pid| pidfd_open(Pid::from_raw(pid).unwrap(), PidfdFlags::empty()).unwrap();
        let me = std::process::id();
        let mut child = std::process::Command::new("sleep")
            .arg("60")
            .spawn()
            .unwrap();
        let ended = Arc::new(pin(child.id() as i32));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(data.state.minimize_window(&window));
        data.state.force_close_drop(vec![(me, ended)]);
        pump(&mut data, &mut app);
        assert!(window.alive());
        data.state
            .force_close_drop(vec![(me, Arc::new(pin(me as i32)))]);
        // The next message of any client clears away the one that was cut off.
        surface.commit();
        conn.flush().unwrap();
        events.dispatch(Duration::ZERO, &mut data).unwrap();
        assert_eq!(window.alive(), !known);
        return;
    }
    if start == "snap returns" {
        // It had the right half of a bigger screen. That one comes back smaller,
        // and the window gets the right half again.
        let state = &mut data.state;
        let side = plug(
            state,
            "DP-2",
            crate::screenfit::desk::DP2_ID,
            (1920, 1080),
            Transform::Normal,
            Scale::Integer(1),
            (screen.loc.x + screen.size.w, screen.loc.y),
        );
        let there = state.space.output_geometry(&side).unwrap().loc + Point::from((50, 50));
        assert!(state.snap_to_zone(&window, crate::snap::SnapZone::Right));
        let small = crate::snap::record(&window).unwrap();
        // It is still as large as on the other screen when it returns.
        draw(500, 700);
        pump(&mut data, &mut app);
        let state = &mut data.state;
        // The right half of the second one starts on what is left of the screen.
        for (w, h) in [(2560, 1440), (1000, 1280)] {
            let big = Rectangle::new(screen.loc, (w, h).into());
            let mut old = small.clone();
            old.rect = Rectangle::new(big.loc + Point::from((w / 2, 0)), (w / 2, h).into());
            old.placed = old.rect;
            let id = crate::layout::window_state(&window).unwrap().id;
            let away = crate::screenreturn::entry(
                window.clone(),
                &crate::screenreturn::output_identity(&output, &state.displays),
                state.workspaces[0].stable_id,
                big,
                old.placed.loc,
                old.placed.size,
                None,
                false,
                Some(&old),
            );
            state.away.insert(id, away);
            crate::snap::set_snap_record(&window, None);
            state.space.map_element(window.clone(), there, false);
            // The other screen has a layout that holds the window.
            let kind = LayoutKind::from_mode("mixed").unwrap();
            let empty = crate::layout::LayoutSnapshot { items: Vec::new() };
            let side = crate::layout::build(kind, empty, crate::layout::LayoutArea::new(big));
            state.workspaces[0].install_layout("DP-2", kind, side);
            state.hand_window_to_output(&window, "DP-2");
            state.space.map_element(window.clone(), there, false);
            assert!(state.held_elsewhere(&window, "DP-1"));
            assert!(state.return_away());
            for _ in 0..2 {
                state.arrange_all();
                assert_eq!(
                    crate::snap::record(&window),
                    Some(small.clone()),
                    "{mode} {w}"
                );
                let now = state.space.element_location(&window);
                assert_eq!(now, Some(small.placed.loc), "{mode} {w}");
            }
        }
        return;
    }
    if start == "snap shrinks" {
        // Its screen gets smaller while the window is fullscreen. Back from
        // there it has the right half of what is left.
        let state = &mut data.state;
        assert!(state.snap_to_zone(&window, crate::snap::SnapZone::Right));
        top.set_fullscreen(None);
        pump(&mut data, &mut app);
        let state = &mut data.state;
        let mode = smithay::output::Mode {
            size: (1600, 480).into(),
            refresh: 60_000,
        };
        output.change_current_state(Some(mode), None, None, None);
        state.arrange_all();
        let half = state.space.output_geometry(&output).unwrap().size.w / 2;
        assert!(half < screen.size.w / 2);
        top.unset_fullscreen();
        pump(&mut data, &mut app);
        let state = &mut data.state;
        state.arrange_all();
        let rec = crate::snap::record(&window).unwrap();
        assert_eq!(
            (rec.rect.loc.x, rec.rect.size.w),
            (screen.loc.x + half, half)
        );
        let now = state.space.element_location(&window);
        assert_eq!(now, Some(rec.placed.loc));
        return;
    }
    if let "float returns" | "tile returns" = start {
        // The screen of `window` comes back while it is as wide as the bigger one.
        let float = start == "float returns";
        let state = &mut data.state;
        if float && !state.window_floats(&window) {
            state.toggle_focused_window_float();
        }
        assert_eq!(state.window_floats(&window), float);
        let side = plug(
            state,
            "DP-2",
            crate::screenfit::desk::DP2_ID,
            (1920, 1080),
            Transform::Normal,
            Scale::Integer(1),
            (screen.loc.x + screen.size.w, screen.loc.y),
        );
        let there = state.space.output_geometry(&side).unwrap().loc + Point::from((50, 50));
        draw(1700, 300);
        pump(&mut data, &mut app);
        let state = &mut data.state;
        state.space.map_element(window.clone(), there, false);
        state.hand_window_to_output(&window, "DP-2");
        state.space.map_element(window.clone(), there, false);
        assert_eq!(state.output_name_for_window(&window), "DP-2");
        let id = crate::layout::window_state(&window).unwrap().id;
        let old = Rectangle::new(screen.loc + Point::from((40, 60)), (700, 600).into());
        let away = crate::screenreturn::entry(
            window.clone(),
            &crate::screenreturn::output_identity(&output, &state.displays),
            state.workspaces[0].stable_id,
            screen,
            old.loc,
            old.size,
            None,
            false,
            None,
        );
        state.away.insert(id, away);
        assert!(state.return_away());
        for _ in 0..2 {
            state.arrange_all();
            let now = state.space.element_location(&window).unwrap();
            assert!(screen.contains(now), "{now:?}");
            assert!(!float || now == old.loc, "{now:?}");
            assert!(!state.held_elsewhere(&window, "DP-1"));
        }
        pump(&mut data, &mut app);
        let size = app.size.unwrap();
        assert!(!float || size == old.size, "{size:?}");
        draw(size.w, size.h);
        pump(&mut data, &mut app);
        data.state.arrange_all();
        assert_eq!(data.state.output_name_for_window(&window), "DP-1");
        return;
    }
    if let "screen gone" | "floating between" | "wide" = start {
        let state = &mut data.state;
        if start != "floating between" && !state.window_floats(&window) {
            state.toggle_focused_window_float();
        }
        let float = state.window_floats(&window);
        let side = plug(
            state,
            "DP-2",
            crate::screenfit::desk::DP2_ID,
            (1920, 1080),
            Transform::Normal,
            Scale::Integer(1),
            (screen.loc.x + screen.size.w, screen.loc.y),
        );
        let there = state.space.output_geometry(&side).unwrap();
        let id = crate::layout::window_state(&window).unwrap().id;
        if start == "wide" {
            // Dragged to the top edge while it is more than twice as wide as its
            // screen: from there on its centre is on the next one.
            draw(1700, 300);
            pump(&mut data, &mut app);
            let state = &mut data.state;
            let at = screen.loc - Point::from((100, 0));
            state.space.map_element(window.clone(), at, false);
            state.arrange_all();
            assert_eq!(state.output_name_for_window(&window), "DP-1");
            assert!(state.snap_to_zone(&window, crate::snap::SnapZone::Maximize));
            assert!(state.workspaces[0].layout("DP-1").unwrap().tracks(id));
            assert!(!state.held_elsewhere(&window, "DP-1"));
            pump(&mut data, &mut app);
            assert_eq!(app.size.unwrap(), data.state.maximize_area_for("DP-1").size);
            return;
        }
        if start == "screen gone" {
            draw(480, 360);
        }
        pump(&mut data, &mut app);
        let state = &mut data.state;
        let old = state.space.element_geometry(&window).unwrap();
        if start == "screen gone" {
            top.set_fullscreen(None);
            pump(&mut data, &mut app);
            let state = &mut data.state;
            state.space.map_element(window.clone(), there.loc, false);
            state.space.unmap_output(&output);
            state.arrange_all();
            top.unset_fullscreen();
            pump(&mut data, &mut app);
            let state = &mut data.state;
            assert_eq!(app.size, Some(old.size));
            let now = state.space.element_location(&window).unwrap();
            assert!(
                there.contains_rect(Rectangle::new(now, old.size)),
                "{now:?}"
            );
            assert_eq!(state.output_name_for_window(&window), "DP-2");
            return;
        }
        // The screen goes away, one that floats every window has it for a while,
        // and the screen comes back.
        let snap = crate::snap::record(&window);
        crate::screenreturn::remember_away(
            &mut state.away,
            &state.reconcile_exempt,
            &state.space,
            &state.workspaces,
            0,
            &crate::screenreturn::output_identity(&output, &state.displays),
            &output,
        );
        state.forget_window_everywhere(&window);
        crate::layout::set_placement(&window, crate::layout::Placement::Floating);
        state.workspaces[0].retain_outputs(&["DP-2".to_string()].into());
        let at = there.loc + Point::from((50, 50));
        state.space.map_element(window.clone(), at, false);
        assert!(state.return_away());
        for _ in 0..2 {
            state.arrange_all();
            let layout = state.workspaces[0].layout("DP-1").unwrap();
            assert!(layout.tracks(id));
            assert_eq!(layout.floats(id), float);
            assert_eq!(state.space.element_location(&window), Some(old.loc));
            assert_eq!(crate::snap::record(&window), snap);
        }
        return;
    }
    let before = data.state.space.element_geometry(&window).unwrap();
    let snap = crate::snap::record(&window);
    assert_eq!(snap.is_some(), start == "half");
    let requested = |state: &WorkspaceCore, app: &App| {
        Rectangle::new(
            state.space.element_location(&window).unwrap(),
            app.size.unwrap(),
        )
    };
    if start == "motion" {
        let id = crate::layout::window_state(&window).unwrap().id;
        let area = data.state.maximize_area_for("DP-1");
        let home = |state: &WorkspaceCore| {
            let h = state.ws_slide.as_ref().unwrap().home.as_ref().unwrap();
            assert_eq!(h.id, id);
            assert_eq!(h.output, "DP-1");
            (h.from, h.to)
        };
        let configs = app.configures;
        let row =
            |s: &WorkspaceCore| -> Vec<u64> { s.workspaces.iter().map(|w| w.stable_id).collect() };
        let origin = row(&data.state)[0];
        let dynamic = matches!(policy, WorkspacePolicy::Dynamic);
        // Its own workspace, and another one to look at.
        let (own, other) = if dynamic { (0, 1) } else { (1, 0) };
        top.set_maximized();
        pump(&mut data, &mut app);
        // A workspace it leaves empty is not in the row until it comes back.
        assert_eq!(data.state.active_workspace, own);
        assert_eq!(row(&data.state).len(), 2);
        assert_eq!(row(&data.state).contains(&origin), !dynamic);
        assert_eq!(app.configures, configs + 1);
        assert_eq!(home(&data.state), (before, area));
        assert_eq!(requested(&data.state, &app), area);
        assert_eq!(data.state.polish.home_resize, Some((id, area)));
        assert!(!data.state.polish.anim_active(std::time::Instant::now()));

        // Reverse before the client commits its maximised buffer.
        top.unset_maximized();
        pump(&mut data, &mut app);
        assert_eq!(data.state.active_workspace, 0);
        assert_eq!(row(&data.state)[0], origin);
        assert!(data.state.parked_origins.is_empty());
        assert_eq!(requested(&data.state, &app), before);
        let (from, to) = home(&data.state);
        assert_eq!(to, before);
        assert!((before.size.w..=area.size.w).contains(&from.size.w));
        draw(before.size.w, before.size.h);
        pump(&mut data, &mut app);
        data.state.ws_slide = None;

        top.set_maximized();
        pump(&mut data, &mut app);
        draw(area.size.w, area.size.h);
        pump(&mut data, &mut app);
        data.state.ws_slide = None;
        top.unset_maximized();
        pump(&mut data, &mut app);
        assert_eq!(home(&data.state), (area, before));
        assert_eq!(requested(&data.state, &app), before);
        assert_eq!(data.state.polish.home_resize, Some((id, before)));
        draw(before.size.w, before.size.h);
        pump(&mut data, &mut app);

        top.set_maximized();
        pump(&mut data, &mut app);
        // A switch on the way: it leaves with its workspace, sideways
        // under a top strip, and comes back to its place.
        data.state.activate_workspace(other as u32);
        let side = if dynamic {
            -screen.size.w
        } else {
            screen.size.w
        };
        assert_eq!(
            home(&data.state).1,
            Rectangle::new(area.loc + Point::from((side, 0)), area.size)
        );
        assert!(data.state.polish.home_resize.is_none());
        assert!(data.state.space.element_location(&window).is_none());
        data.state.activate_workspace(own as u32);
        assert_eq!(home(&data.state).1, area);
        assert!(data.state.space.element_location(&window).is_some());
        data.state.ws_slide = None;
        top.unset_maximized();
        pump(&mut data, &mut app);
        top.set_maximized();
        pump(&mut data, &mut app);
        top.destroy();
        xdg.destroy();
        surface.destroy();
        pump(&mut data, &mut app);
        assert!(data.state.space.elements().next().is_none());
        // It closed in its own workspace: the one it came from shows again.
        assert_eq!(row(&data.state), [origin]);
        assert!(data.state.parked_origins.is_empty());
        assert!(data.state.polish.home_resize.is_none());
        assert!(data.state.polish.closing.is_empty());
        assert!(data
            .state
            .ws_slide
            .as_ref()
            .is_none_or(|s| s.home.is_none()));
        return;
    }
    if start == "maximised" && matches!(mode, "chill" | "floating" | "rio") {
        assert_eq!(before, data.state.maximize_area_for("DP-1"));
        assert_ne!(before.loc, screen.loc);
    }
    let _ = data.state.take_dirty_outputs();
    let cfg_before = app.configures;
    let ep_before = data.state.layout_epoch;
    top.set_fullscreen(None);
    pump(&mut data, &mut app);
    assert_eq!(
        app.configures - cfg_before,
        1,
        "enter configure count: {mode} {start} {policy:?}"
    );
    assert_eq!(
        data.state.layout_epoch.wrapping_sub(ep_before),
        1,
        "enter relayout count: {mode} {start} {policy:?}"
    );
    assert_eq!(requested(&data.state, &app), screen, "{mode} {start}");
    draw(screen.size.w, screen.size.h);
    pump(&mut data, &mut app);
    assert_eq!(data.state.space.element_geometry(&window), Some(screen));
    data.state.ws_slide = None;
    if matches!(policy, WorkspacePolicy::Fixed { count: 1 }) {
        assert_eq!(data.state.workspaces.len(), 2, "a home on top of the one");
        assert!(data.state.workspaces[data.state.active_workspace].fullscreen_home);
    }
    assert_eq!(crate::barhide::hidden(&data.state, &output), 1.0);
    if mode == "floating" && start == "normal" {
        // Keep keyboard focus here and invoke Magic Cursor on the other screen.
        let other = plug(
            &mut data.state,
            "DP-2",
            crate::screenfit::desk::DP2_ID,
            (320, 720),
            Transform::Normal,
            Scale::Integer(1),
            (0, 0),
        );
        assert_eq!(data.state.focused_window().as_ref(), Some(&window));
        data.state.intro.lift(std::time::Instant::now());
        data.state.reload_magic(Some(
            &serde_json::json!({"agent":{"default":"local","magicCursor":{"enabled":true}}}),
        ));
        data.state.magic_shortcut();
        assert!(data.state.magic.armed());
        data.state.reset_magic();
        data.state.space.unmap_output(&other);
    }
    // Steady-state fullscreen frames stay scoped to the window's output.
    crate::barhide::note_change(&mut data.state);
    data.state.refresh_windows_snapshot();
    let _ = data.state.take_dirty_outputs();
    draw(screen.size.w, screen.size.h);
    pump(&mut data, &mut app);
    let (steady_all, steady_outs) = data.state.take_dirty_outputs();
    assert!(
        !steady_all && steady_outs.contains("DP-1") && steady_outs.len() == 1,
        "steady fullscreen frame should only dirty DP-1: {mode} {start} {policy:?} (all={steady_all}, outs={steady_outs:?})"
    );
    if start == "half" {
        let _ = data.state.take_dirty_outputs();
        let cfg_rep = app.configures;
        let ep_rep = data.state.layout_epoch;
        top.set_fullscreen(None);
        pump(&mut data, &mut app);
        let (rep_all, rep_outs) = data.state.take_dirty_outputs();
        assert_eq!(
            app.configures - cfg_rep,
            1,
            "repeat fullscreen configure count: {mode} {start} {policy:?}"
        );
        assert_eq!(
            data.state.layout_epoch.wrapping_sub(ep_rep),
            0,
            "repeat fullscreen relayout count: {mode} {start} {policy:?}"
        );
        assert!(
            !rep_all && rep_outs.is_empty(),
            "repeat fullscreen should not dirty outputs: {mode} {start} {policy:?}"
        );
    }
    let _ = data.state.take_dirty_outputs();
    let cfg_before = app.configures;
    let ep_before = data.state.layout_epoch;
    top.unset_fullscreen();
    pump(&mut data, &mut app);
    assert_eq!(
        app.configures - cfg_before,
        1,
        "exit configure count: {mode} {start} {policy:?}"
    );
    assert_eq!(
        data.state.layout_epoch.wrapping_sub(ep_before),
        1,
        "exit relayout count: {mode} {start} {policy:?}"
    );
    assert_eq!(requested(&data.state, &app), before, "{mode} {start}");
    draw(before.size.w, before.size.h);
    pump(&mut data, &mut app);
    assert_eq!(
        data.state.space.element_geometry(&window),
        Some(before),
        "{mode} {start}"
    );
    assert_eq!(crate::snap::record(&window), snap);
    data.state.ws_slide = None;
    assert_eq!(crate::barhide::hidden(&data.state, &output), 0.0);
    if matches!(policy, WorkspacePolicy::Fixed { count: 1 }) {
        assert_eq!(data.state.workspaces.len(), 1, "the home is gone");
    }

    // Compositor fullscreen round-trip: one configure and one relayout per transition.
    let cfg_before = app.configures;
    let ep_before = data.state.layout_epoch;
    data.state.set_compositor_fullscreen(&window, true);
    pump(&mut data, &mut app);
    assert_eq!(
        app.configures - cfg_before,
        1,
        "compositor enter configure count: {mode} {start} {policy:?}"
    );
    assert_eq!(
        data.state.layout_epoch.wrapping_sub(ep_before),
        1,
        "compositor enter relayout count: {mode} {start} {policy:?}"
    );
    assert_eq!(
        requested(&data.state, &app),
        screen,
        "compositor {mode} {start}"
    );
    draw(screen.size.w, screen.size.h);
    pump(&mut data, &mut app);
    let cfg_before = app.configures;
    let ep_before = data.state.layout_epoch;
    data.state.set_compositor_fullscreen(&window, false);
    pump(&mut data, &mut app);
    assert_eq!(
        app.configures - cfg_before,
        1,
        "compositor exit configure count: {mode} {start} {policy:?}"
    );
    assert_eq!(
        data.state.layout_epoch.wrapping_sub(ep_before),
        1,
        "compositor exit relayout count: {mode} {start} {policy:?}"
    );
    assert_eq!(
        requested(&data.state, &app),
        before,
        "compositor {mode} {start}"
    );
    draw(before.size.w, before.size.h);
    pump(&mut data, &mut app);
    assert_eq!(
        data.state.space.element_geometry(&window),
        Some(before),
        "compositor {mode} {start}"
    );
    assert_eq!(crate::snap::record(&window), snap);
}

#[test]
fn client_fullscreen_geometry() {
    // Config is cached process-wide. Give this test its own config without
    // changing the environment of the other tests.
    if std::env::var_os("WORKSPACE_FULLSCREEN_TEST").is_none() {
        let config = SealedFile::with_data(
            c"layout",
            br#"{"layout":{"maximizeGap":true,"snapGap":true,"edgeMargin":18}}"#,
        )
        .unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(module_path!(), "::client_fullscreen_geometry")
                    .split_once("::")
                    .unwrap()
                    .1,
            ])
            .env("WORKSPACE_FULLSCREEN_TEST", "1")
            .env("WORKSPACE_CONFIG", "/dev/stdin")
            .stdin(config.as_fd().try_clone_to_owned().unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    // Smithay maps client buffers writable. A sealed file rejects that mapping.
    let pixels = std::fs::File::from(memfd_create(c"pixels", MemfdFlags::CLOEXEC).unwrap());
    pixels.set_len(800 * 1280 * 4).unwrap();
    for policy in [
        WorkspacePolicy::Dynamic,
        WorkspacePolicy::Fixed { count: 1 },
    ] {
        for mode in [
            "chill",
            "floating",
            "rio",
            "mixed",
            "mixed-rows",
            "tiled",
            "rows",
            "monocle",
            "spiral",
            "dwindle",
            "smeary",
            "smeary-vertical",
        ] {
            round_trip(mode, "normal", policy, &pixels);
            round_trip(mode, "maximised", policy, &pixels);
            if crate::snap::snaps_in(LayoutKind::from_mode(mode).unwrap()) {
                round_trip(mode, "half", policy, &pixels);
            }
        }
    }
}

#[test]
fn maximise_motion_and_interruptions() {
    if std::env::var_os("WORKSPACE_MOTION_TEST").is_none() {
        let config = SealedFile::with_data(
            c"layout",
            br#"{"layout":{"maximize":"ownWorkspace","workspacesOnlyOnPrimary":true,"maximizeGap":true,"edgeMargin":18}}"#,
        ).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                concat!(module_path!(), "::maximise_motion_and_interruptions")
                    .split_once("::")
                    .unwrap()
                    .1,
            ])
            .env("WORKSPACE_MOTION_TEST", "1")
            .env("WORKSPACE_CONFIG", "/dev/stdin")
            .env("WORKSPACE_REDUCED_ANIMATIONS", "0")
            .stdin(config.as_fd().try_clone_to_owned().unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let pixels = std::fs::File::from(memfd_create(c"pixels", MemfdFlags::CLOEXEC).unwrap());
    pixels.set_len(800 * 1280 * 4).unwrap();
    round_trip("chill", "motion", WorkspacePolicy::Dynamic, &pixels);
    round_trip("chill", "spare", WorkspacePolicy::Dynamic, &pixels);
    round_trip(
        "chill",
        "motion",
        WorkspacePolicy::Fixed { count: 1 },
        &pixels,
    );
}

#[test]
fn a_float_over_the_edge_snaps_by_key() {
    let pixels = std::fs::File::from(memfd_create(c"pixels", MemfdFlags::CLOEXEC).unwrap());
    pixels.set_len(800 * 1280 * 4).unwrap();
    for mode in ["floating", "chill"] {
        round_trip(mode, "overhang", WorkspacePolicy::Dynamic, &pixels);
    }
}

#[test]
fn a_snap_fits_a_smaller_screen_that_comes_back() {
    let pixels = std::fs::File::from(memfd_create(c"pixels", MemfdFlags::CLOEXEC).unwrap());
    pixels.set_len(800 * 1280 * 4).unwrap();
    for mode in ["floating", "chill", "mixed"] {
        round_trip(mode, "snap returns", WorkspacePolicy::Dynamic, &pixels);
    }
}

#[test]
fn a_snap_fits_a_screen_that_shrank_behind_fullscreen() {
    let pixels = std::fs::File::from(memfd_create(c"pixels", MemfdFlags::CLOEXEC).unwrap());
    pixels.set_len(800 * 1280 * 4).unwrap();
    for mode in ["floating", "chill"] {
        round_trip(mode, "snap shrinks", WorkspacePolicy::Dynamic, &pixels);
    }
}

#[test]
fn a_force_close_drops_minimised_windows() {
    let pixels = std::fs::File::from(memfd_create(c"pixels", MemfdFlags::CLOEXEC).unwrap());
    pixels.set_len(800 * 1280 * 4).unwrap();
    for start in ["force close", "force close, unknown"] {
        round_trip("chill", start, WorkspacePolicy::Dynamic, &pixels);
    }
}

#[test]
fn a_window_goes_back_to_a_smaller_screen() {
    let pixels = std::fs::File::from(memfd_create(c"pixels", MemfdFlags::CLOEXEC).unwrap());
    pixels.set_len(800 * 1280 * 4).unwrap();
    for (mode, start) in [
        ("floating", "float returns"),
        ("mixed", "float returns"),
        ("mixed", "tile returns"),
    ] {
        round_trip(mode, start, WorkspacePolicy::Dynamic, &pixels);
    }
}

#[test]
fn a_window_stays_in_view_when_screens_change() {
    let pixels = std::fs::File::from(memfd_create(c"pixels", MemfdFlags::CLOEXEC).unwrap());
    pixels.set_len(800 * 1280 * 4).unwrap();
    for (mode, start) in [
        ("floating", "screen gone"),
        ("mixed", "screen gone"),
        ("mixed", "floating between"),
        ("tiled", "floating between"),
        ("smeary", "floating between"),
        ("mixed", "wide"),
    ] {
        round_trip(mode, start, WorkspacePolicy::Dynamic, &pixels);
    }
}

#[test]
fn a_fixed_number_leaves_room_for_homes() {
    let mut events = calloop::EventLoop::try_new().unwrap();
    let mut state = WorkspaceCore::new(&mut events, Display::new().unwrap());
    let row = |s: &WorkspaceCore| -> Vec<bool> {
        s.workspaces.iter().map(|w| w.fullscreen_home).collect()
    };
    let home = || {
        let mut w = crate::layout::Workspace::new_floating();
        w.fullscreen_home = true;
        w
    };
    state.workspace_policy = WorkspacePolicy::Fixed { count: 3 };
    state.ensure_workspace_invariant();
    assert_eq!(row(&state), [false; 3]);
    // The user is on the last one. An empty home in front of it goes away.
    state.activate_workspace(2);
    let here = state.workspaces[2].stable_id;
    state.workspaces.insert(1, home());
    state.active_workspace = 3;
    state.ensure_workspace_invariant();
    assert_eq!(row(&state), [false; 3]);
    assert_eq!(state.workspaces[state.active_workspace].stable_id, here);
    // One that a window came from stays, and is not one of the two.
    let kept = home();
    let id = crate::layout::WinId::default();
    state.fullscreen_origins.insert(id, kept.stable_id);
    state.workspaces.insert(1, kept);
    state.active_workspace = 3;
    state.set_workspace_policy(WorkspacePolicy::Fixed { count: 2 });
    assert_eq!(row(&state), [false, true, false]);
    assert_eq!(state.active_workspace, 2);
    // A window whose workspace is folded goes back to the last one that is kept.
    state
        .fullscreen_origins
        .insert(id, state.workspaces[2].stable_id);
    state.set_workspace_policy(WorkspacePolicy::Fixed { count: 1 });
    assert_eq!(row(&state), [false]);
    assert_eq!(state.fullscreen_origins[&id], state.workspaces[0].stable_id);
    state.set_workspace_policy(WorkspacePolicy::Fixed { count: 4 });
    assert_eq!(row(&state), [false; 4]);
}
