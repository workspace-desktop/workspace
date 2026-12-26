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
        desk.state().pending_map_focus = None;
        desk.draw(slot);
        opens(&mut desk, 0);
        works_in(&mut desk, &new, &case);
        assert_eq!(desk.state().space.elements().last(), Some(&new), "{case}");
    }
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
