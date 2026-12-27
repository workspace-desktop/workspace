//! The user leaves a workspace and comes back. The keyboard is in the window they used last.
use super::*;

const MODES: [&str; 6] = ["chill", "floating", "tiled", "stack", "mixed", "smeary"];

/// Puts the keyboard into `window`, as a click does.
fn work_in(desk: &mut Desk, window: &Window) {
    let id = window_state(window).unwrap().id;
    desk.state().focus_window_by_id(id as u32);
    desk.pump();
    works_in(desk, window, "after the click");
}

fn works_in(desk: &mut Desk, window: &Window, case: &str) {
    let id = window_state(window).unwrap().id;
    assert_eq!(desk.focused(), Some(id), "{case}");
}

/// Shows workspace `i`.
fn opens(desk: &mut Desk, i: u32) {
    desk.state().activate_workspace(i);
    desk.pump();
    desk.glide();
}

fn closes(desk: &mut Desk, slot: usize) {
    desk.windows[slot].2.destroy();
    desk.windows[slot].1.destroy();
    desk.pump();
    desk.state().arrange_all();
    desk.pump();
}

/// Another window has closed before, so the layout has moved the others, which puts each of
/// them in front. The user leaves with a shortcut, or from the app grid, which has the keyboard.
#[test]
fn the_window_used_last_gets_the_keyboard_back() {
    for (mode, grid) in MODES.map(|m| [(m, false), (m, true)]).concat() {
        for used in 0..3 {
            let case = format!("{mode}, window {used}, from the app grid: {grid}");
            let mut desk = Desk::new(mode);
            let windows = [0; 4].map(|_| desk.open().1);
            work_in(&mut desk, &windows[used]);
            closes(&mut desk, 3);
            works_in(&mut desk, &windows[used], &case);
            if grid {
                let surface = windows[used].toplevel().unwrap().wl_surface().clone();
                let state = desk.state();
                state.focus_before_layer = Some(surface);
                let keyboard = state.seat.get_keyboard().unwrap();
                keyboard.set_focus(state, None, SERIAL_COUNTER.next_serial());
            }
            opens(&mut desk, 1);
            assert_eq!(desk.focused(), None, "{case}");
            desk.state().focus_before_layer = None;
            opens(&mut desk, 0);
            works_in(&mut desk, &windows[used], &case);
        }
    }
}

/// An app has not drawn its new window yet when the user leaves, or it has opened behind the
/// app grid.
#[test]
fn a_new_window_gets_the_keyboard_when_the_user_comes_back() {
    for (mode, grid) in MODES.map(|m| [(m, false), (m, true)]).concat() {
        let case = format!("{mode}, behind the app grid: {grid}");
        let mut desk = Desk::new(mode);
        let (_, used) = desk.open();
        work_in(&mut desk, &used);
        let (slot, new) = desk.create();
        if grid {
            desk.draw(slot);
            work_in(&mut desk, &used);
            desk.state().pending_map_focus = Some(new.clone());
        }
        opens(&mut desk, 1);
        assert!(desk.state().pending_map_focus.is_none(), "{case}");
        desk.draw(slot);
        opens(&mut desk, 0);
        works_in(&mut desk, &new, &case);
        assert_eq!(desk.state().space.elements().last(), Some(&new), "{case}");
    }
}

/// The launcher is open all the time, and closes on the workspace with the new window, or on
/// another one.
#[test]
fn a_new_window_gets_the_keyboard_when_the_launcher_closes() {
    for (mode, drawn, back) in MODES
        .map(|m| [(m, true, true), (m, false, true), (m, true, false)])
        .concat()
    {
        let case = format!("{mode}, drawn before: {drawn}, back: {back}");
        let mut desk = Desk::new(mode);
        let (_, used) = desk.open();
        opens(&mut desk, 1);
        let (_, there) = desk.open();
        work_in(&mut desk, &there);
        desk.open();
        work_in(&mut desk, &there);
        opens(&mut desk, 0);
        work_in(&mut desk, &used);
        let (surface, layer) = desk.launcher();
        let (slot, new) = desk.create();
        if drawn {
            desk.draw(slot);
            assert!(desk.state().pending_map_focus.is_some(), "{case}");
        }
        let holds = |desk: &mut Desk| {
            let state = desk.state();
            let holder = state.seat.get_keyboard().unwrap().current_focus();
            assert!(holder.is_some() && holder == state.focused_layer, "{case}");
        };
        opens(&mut desk, 1);
        holds(&mut desk);
        if !drawn {
            desk.draw(slot);
        }
        if back {
            opens(&mut desk, 0);
            holds(&mut desk);
        }
        layer.destroy();
        surface.destroy();
        desk.pump();
        assert!(desk.state().focused_layer.is_none(), "{case}");
        works_in(&mut desk, if back { &new } else { &there }, &case);
    }
}

/// The user picks a window in the taskbar while the launcher is open, on this workspace or on
/// another one. It is not the one they used last there.
#[test]
fn a_window_that_was_picked_behind_the_launcher_gets_the_keyboard() {
    for (mode, here) in MODES.map(|m| [(m, true), (m, false)]).concat() {
        let case = format!("{mode}, on this workspace: {here}");
        let mut desk = Desk::new(mode);
        desk.open();
        opens(&mut desk, 1);
        let (_, picked) = desk.open();
        let (_, used) = desk.open();
        work_in(&mut desk, &used);
        if !here {
            opens(&mut desk, 0);
        }
        let (surface, layer) = desk.launcher();
        let id = crate::layout::window_state(&picked).unwrap().id;
        desk.state().focus_window_by_id(id as u32);
        // The launcher draws itself again, and has the keyboard back with that.
        surface.commit();
        desk.pump();
        let state = desk.state();
        let holder = state.seat.get_keyboard().unwrap().current_focus();
        assert_eq!(holder, state.focused_layer, "{case}");
        layer.destroy();
        surface.destroy();
        desk.pump();
        works_in(&mut desk, &picked, &case);
    }
}

/// In the overview the user moves the window that has just opened to another workspace, then a
/// second one, and goes there.
#[test]
fn the_last_window_that_was_moved_gets_the_keyboard() {
    for mode in MODES {
        let mut desk = Desk::new(mode);
        desk.open();
        opens(&mut desk, 1);
        desk.open();
        opens(&mut desk, 0);
        let (_, second) = desk.open();
        desk.state().set_overview(true, true);
        let (_, new) = desk.open();
        assert_eq!(desk.state().pending_map_focus, Some(new.clone()), "{mode}");
        for window in [&new, &second] {
            desk.state().move_window_to_workspace(window, 1);
            desk.pump();
        }
        opens(&mut desk, 1);
        desk.state().set_overview(false, true);
        desk.pump();
        works_in(&mut desk, &second, mode);
    }
}

/// The app of the window used last takes its picture away while the workspace is hidden.
#[test]
fn a_window_without_a_picture_does_not_get_the_keyboard() {
    for mode in MODES {
        let mut desk = Desk::new(mode);
        let (_, other) = desk.open();
        let (slot, used) = desk.open();
        work_in(&mut desk, &used);
        opens(&mut desk, 1);
        desk.windows[slot].0.attach(None, 0, 0);
        desk.windows[slot].0.commit();
        desk.pump();
        opens(&mut desk, 0);
        works_in(&mut desk, &other, mode);
    }
}

/// The user goes to a workspace while the launcher is open, and another window there goes
/// fullscreen before it closes.
#[test]
fn a_window_that_went_fullscreen_behind_the_launcher_gets_the_keyboard() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false});
    crate::state::with_test_layout(config, || {
        for mode in MODES {
            let mut desk = Desk::new(mode);
            let (slot, video) = desk.open();
            let (_, used) = desk.open();
            work_in(&mut desk, &used);
            opens(&mut desk, 1);
            desk.open();
            let (surface, layer) = desk.launcher();
            opens(&mut desk, 0);
            desk.windows[slot].2.set_fullscreen(None);
            desk.pump();
            desk.draw(slot);
            layer.destroy();
            surface.destroy();
            desk.pump();
            works_in(&mut desk, &video, mode);
        }
    });
}

/// A float that a layout still has on its old screen goes by the place where it is.
#[test]
fn a_float_belongs_to_the_screen_it_is_on() {
    let mut desk = Desk::new("mixed");
    let (_, window) = desk.open();
    work_in(&mut desk, &window);
    desk.state().toggle_focused_window_float();
    assert!(desk.state().window_floats(&window));
    assert_eq!(desk.state().shown_screen(&window), "DP-1");
    let place = (1700, 200);
    desk.state().space.map_element(window.clone(), place, false);
    assert_eq!(desk.state().shown_screen(&window), "DP-2");
    // As a tile it is on the screen of its layout again, unless that shows a copy of the other.
    desk.state().toggle_focused_window_float();
    assert!(!desk.state().window_floats(&window));
    desk.state().space.map_element(window.clone(), place, false);
    let tiled = desk.state().shown_screen(&window);
    let other = if tiled == "DP-1" { "DP-2" } else { "DP-1" };
    let mirrors = &mut desk.state().displays.mirrors;
    mirrors.insert(tiled.clone(), other.into());
    assert_eq!(desk.state().shown_screen(&window), other);
}

/// The tile that the user types in is narrow, and its app still draws it as wide as before,
/// so most of it would be on the next screen. Another one is fullscreen in front of it.
#[test]
fn a_tile_that_is_drawn_too_wide_is_on_its_own_screen() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false});
    crate::state::with_test_layout(config, || {
        let mut desk = Desk::new("tiled");
        let [_, _, used] = [0; 3].map(|_| desk.open());
        for slot in 0..3 {
            desk.draw(slot);
        }
        work_in(&mut desk, &used.1);
        let at = |desk: &Desk| desk.data.state.space.element_geometry(&used.1).unwrap();
        let before = at(&desk);
        let edge = (f64::from(before.loc.x) - 4.0, 300.0);
        let state = desk.state();
        let action = state.with_layout_on("DP-1", |layout, space, area| {
            layout.pointer_action(space, area, edge.into())
        });
        let PointerAction::ResizeGutter { gutter } = action else {
            panic!("no border at {edge:?}, {before:?}");
        };
        state.resize_active_gutter(&gutter, "DP-1", 0.38);
        state.flush_gutter_resize();
        let now = at(&desk);
        assert!(now.loc.x + now.size.w / 2 > 1280, "{now:?}");
        desk.windows[0].2.set_fullscreen(None);
        desk.pump();
        desk.draw(0);
        let video = desk.data.state.space.elements().last().cloned().unwrap();
        assert!(crate::layout::is_fullscreen(&video));
        work_in(&mut desk, &used.1);
        desk.state().space.raise_element(&video, false);
        opens(&mut desk, 1);
        opens(&mut desk, 0);
        works_in(&mut desk, &video, "tiled");
    });
}

/// The screens change places while the workspace is hidden. The snapped window goes along with
/// its screen, and there is a fullscreen window there now.
#[test]
fn a_snapped_window_goes_along_with_its_screen() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false});
    crate::state::with_test_layout(config, || {
        let mut desk = Desk::new("floating");
        let (slot, used) = desk.open();
        desk.focus(&used);
        assert!(desk.state().snap_to_zone(&used, SnapZone::Left));
        desk.pump();
        desk.draw(slot);
        desk.point((1920.0, 400.0));
        let (slot, video) = desk.open();
        desk.windows[slot].2.set_fullscreen(None);
        desk.pump();
        desk.draw(slot);
        work_in(&mut desk, &used);
        desk.state().space.raise_element(&video, false);
        opens(&mut desk, 1);
        let state = desk.state();
        let screens: Vec<_> = state.space.outputs().cloned().collect();
        for screen in screens {
            let x = if screen.name() == "DP-1" { 1280 } else { 0 };
            state.space.map_output(&screen, (x, 0));
        }
        // The fullscreen one has not been told, and lies where the first screen is now.
        opens(&mut desk, 0);
        assert!(desk.at(&used).unwrap().x >= 1280);
        assert!(desk.at(&video).unwrap().x >= 1280);
        works_in(&mut desk, &video, "after the screens changed places");
    });
}

/// Another window has gone fullscreen in front of the one that the user types in, or on the
/// other screen.
#[test]
fn a_fullscreen_window_stays_in_front() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false});
    crate::state::with_test_layout(config, || {
        for (mode, beside) in MODES.map(|m| [(m, false), (m, true)]).concat() {
            let case = format!("{mode}, on the other screen: {beside}");
            let mut desk = Desk::new(mode);
            let (_, used) = desk.open();
            if beside {
                desk.point((1920.0, 400.0));
            }
            let (slot, video) = desk.open();
            work_in(&mut desk, &used);
            desk.windows[slot].2.set_fullscreen(None);
            desk.pump();
            desk.draw(slot);
            works_in(&mut desk, &used, &case);
            opens(&mut desk, 1);
            opens(&mut desk, 0);
            let front = if beside { &used } else { &video };
            works_in(&mut desk, front, &case);
            if !beside {
                assert_eq!(desk.state().space.elements().last(), Some(&video), "{case}");
            }
        }
    });
}

/// It goes fullscreen while the workspace is hidden, and its app draws that. It was small and
/// far from the one that the user types in.
#[test]
fn a_hidden_window_goes_fullscreen_in_front() {
    for mode in MODES {
        let mut desk = Desk::new(mode);
        let (_, used) = desk.open();
        let (slot, video) = desk.create();
        desk.draw_as(slot, (100, 80));
        work_in(&mut desk, &video);
        if !desk.state().window_floats(&video) {
            desk.state().toggle_focused_window_float();
        }
        work_in(&mut desk, &used);
        desk.state().space.raise_element(&video, false);
        opens(&mut desk, 1);
        desk.windows[slot].2.set_fullscreen(None);
        desk.pump();
        desk.draw(slot);
        opens(&mut desk, 0);
        works_in(&mut desk, &video, mode);
        assert_eq!(desk.state().space.elements().last(), Some(&video), "{mode}");
    }
}

/// The lane that the user types in is scrolled partly past the edge, where another screen
/// begins that has a fullscreen window. Or it is out of view, behind one on its own screen.
#[test]
fn a_scrolled_lane_goes_by_its_own_screen() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false});
    crate::state::with_test_layout(config, || {
        for (at, by) in [(1920.0, -300.0), (640.0, -5000.0)] {
            let mut desk = Desk::new("smeary");
            let [_, _, used] = [0; 3].map(|_| desk.open().1);
            desk.point((at, 400.0));
            let (slot, video) = desk.open();
            desk.windows[slot].2.set_fullscreen(None);
            desk.pump();
            desk.draw(slot);
            let keyboard = desk.state().seat.get_keyboard().unwrap();
            let surface = used.toplevel().unwrap().wl_surface().clone();
            keyboard.set_focus(desk.state(), Some(surface), SERIAL_COUNTER.next_serial());
            desk.glide();
            assert!(desk.state().layout_scroll_at((640.0, 400.0).into(), by));
            desk.glide();
            let rect = desk.data.state.space.element_geometry(&used).unwrap();
            let beside = at > 1280.0;
            let there = Rectangle::new((1280, 0).into(), (1280, 800).into());
            assert_eq!(rect.overlaps(there), beside, "{rect:?}");
            assert_eq!(rect.loc.y < -800, !beside, "{rect:?}");
            desk.state().space.raise_element(&video, false);
            opens(&mut desk, 1);
            opens(&mut desk, 0);
            let front = if beside { &used } else { &video };
            works_in(&mut desk, front, &format!("fullscreen at {at}"));
        }
    });
}

/// The user drops a hidden window on the workspace it is on.
#[test]
fn a_window_that_stays_does_not_get_the_keyboard() {
    for mode in MODES {
        let mut desk = Desk::new(mode);
        let (_, other) = desk.open();
        let (_, used) = desk.open();
        work_in(&mut desk, &used);
        opens(&mut desk, 1);
        desk.state().move_window_to_workspace(&other, 0);
        opens(&mut desk, 0);
        works_in(&mut desk, &used, mode);
    }
}

/// The user takes a maximised window off its own workspace, which goes then. They see the one
/// where it is now.
#[test]
fn a_window_moved_off_its_own_workspace_gets_the_keyboard() {
    let config = serde_json::json!({"maximize": "ownWorkspace"});
    crate::state::with_test_layout(config, || {
        for mode in MODES {
            let mut desk = Desk::new(mode);
            let (_, used) = desk.open();
            let (slot, window) = desk.open();
            work_in(&mut desk, &window);
            desk.windows[slot].2.set_maximized();
            desk.pump();
            desk.draw(slot);
            assert!(desk.state().workspaces[1].fullscreen_home, "{mode}");
            desk.state().workspaces[0].front = window_state(&used).map(|s| s.id);
            desk.state().move_window_to_workspace(&window, 0);
            desk.pump();
            assert_eq!(desk.state().active_workspace, 0, "{mode}");
            works_in(&mut desk, &window, mode);
        }
    });
}

/// The user takes the window that they used last along and puts it on the other screen.
#[test]
fn a_window_that_was_taken_along_does_not_get_the_keyboard() {
    let config = serde_json::json!({"workspacesOnlyOnPrimary": true});
    crate::state::with_test_layout(config, || {
        for mode in MODES {
            let mut desk = Desk::new(mode);
            let (_, stays) = desk.open();
            let (_, taken) = desk.open();
            work_in(&mut desk, &taken);
            opens(&mut desk, 1);
            desk.state().move_window_to_workspace(&taken, 1);
            desk.state().hand_window_to_output(&taken, "DP-2");
            desk.state().arrange_all();
            desk.pump();
            assert_eq!(desk.screen(&taken).as_deref(), Some("DP-2"), "{mode}");
            opens(&mut desk, 0);
            works_in(&mut desk, &stays, mode);
        }
    });
}

/// The window in front gets the keyboard when the one used last has closed meanwhile.
#[test]
fn the_window_used_last_can_be_gone() {
    for mode in MODES {
        let mut desk = Desk::new(mode);
        let windows = [0; 3].map(|_| desk.open().1);
        work_in(&mut desk, &windows[0]);
        opens(&mut desk, 1);
        closes(&mut desk, 0);
        opens(&mut desk, 0);
        let front = desk.state().space.elements().last().cloned().unwrap();
        works_in(&mut desk, &front, mode);
    }
}

/// The user sends a window there, also a tile below one that floats.
#[test]
fn a_window_sent_to_a_workspace_gets_the_keyboard_there() {
    for mode in MODES {
        let mut desk = Desk::new(mode);
        let (_, tile) = desk.open();
        let (_, float) = desk.open();
        work_in(&mut desk, &float);
        if !desk.state().window_floats(&float) {
            desk.state().toggle_focused_window_float();
        }
        work_in(&mut desk, &tile);
        opens(&mut desk, 1);
        let kind = LayoutKind::from_mode(mode).unwrap();
        desk.state().set_workspace_layout(1, kind);
        let (_, sent) = desk.open();
        desk.state().move_window_to_workspace(&sent, 0);
        desk.pump();
        opens(&mut desk, 0);
        works_in(&mut desk, &sent, mode);

        // Not when the Core puts it back there, because its own screen has returned.
        work_in(&mut desk, &tile);
        opens(&mut desk, 1);
        let (_, returned) = desk.open();
        desk.state().send_to_workspace(&returned, 0);
        desk.pump();
        opens(&mut desk, 0);
        works_in(&mut desk, &tile, mode);
    }
}

/// The window that had the keyboard closes or is minimised while the launcher is open, on this
/// workspace or on one that the user goes to meanwhile.
#[test]
fn another_window_gets_the_keyboard_when_the_one_behind_the_launcher_has_gone() {
    for (mode, switch, close) in MODES
        .map(|m| {
            [
                (m, false, true),
                (m, false, false),
                (m, true, true),
                (m, true, false),
            ]
        })
        .concat()
    {
        let case = format!("{mode}, another workspace: {switch}, closed: {close}");
        let mut desk = Desk::new(mode);
        desk.open();
        opens(&mut desk, 1);
        let kind = LayoutKind::from_mode(mode).unwrap();
        desk.state().set_workspace_layout(1, kind);
        let (_, other) = desk.open();
        let (slot, used) = desk.open();
        work_in(&mut desk, &used);
        if switch {
            opens(&mut desk, 0);
        }
        let (surface, layer) = desk.launcher();
        if switch {
            opens(&mut desk, 1);
        }
        if close {
            closes(&mut desk, slot);
            desk.windows[slot].0.destroy();
            desk.pump();
        } else {
            assert!(desk.state().minimize_window(&used), "{case}");
            desk.pump();
        }
        let state = desk.state();
        let holder = state.seat.get_keyboard().unwrap().current_focus();
        assert!(holder.is_some() && holder == state.focused_layer, "{case}");
        // An app that starts has not drawn anything yet.
        desk.create();
        layer.destroy();
        surface.destroy();
        desk.pump();
        works_in(&mut desk, &other, &case);
    }
}

/// No window had the keyboard when the launcher opened.
#[test]
fn nobody_gets_the_keyboard_when_nobody_had_it_before_the_launcher() {
    for mode in MODES {
        let mut desk = Desk::new(mode);
        desk.open();
        let state = desk.state();
        let keyboard = state.seat.get_keyboard().unwrap();
        keyboard.set_focus(state, None, SERIAL_COUNTER.next_serial());
        let (surface, layer) = desk.launcher();
        layer.destroy();
        surface.destroy();
        desk.pump();
        let keyboard = desk.state().seat.get_keyboard().unwrap();
        assert!(keyboard.current_focus().is_none(), "{mode}");
    }
}

/// A window goes fullscreen on a small screen, and its app still draws it as wide as before, so
/// its middle is on the next screen. The window behind it does not get the keyboard.
#[test]
fn the_fullscreen_window_gets_the_keyboard_when_the_one_behind_the_launcher_has_gone() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false});
    crate::state::with_test_layout(config, || {
        let mut desk = Desk::new("floating");
        desk.point((640.0, 400.0));
        let (_, behind) = desk.open();
        let (wide, front) = desk.open();
        desk.draw_as(wide, (2700, 700));
        desk.pump();
        let (slot, used) = desk.open();
        work_in(&mut desk, &used);
        let (surface, layer) = desk.launcher();
        // Its middle is still on the small screen.
        let state = desk.state();
        state.space.map_element(front.clone(), (-1000, 0), false);
        desk.windows[wide].2.set_fullscreen(None);
        desk.pump();
        let at = desk.at(&front).unwrap();
        assert_eq!((at.x, at.y), (0, 0));
        assert_eq!(front.geometry().size.w, 2700, "it has not drawn since");
        assert!(desk.at(&behind).is_some());
        closes(&mut desk, slot);
        layer.destroy();
        surface.destroy();
        desk.pump();
        works_in(&mut desk, &front, "fullscreen");
    });
}
