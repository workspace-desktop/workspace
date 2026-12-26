//! An app changes its window while the user works in another one.
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;

use super::*;
use crate::state::with_test_layout;

/// The middle of the main screen.
const MIDDLE: (f64, f64) = (640.0, 400.0);

/// Puts the keyboard into `window`, as a click does.
fn work_in(desk: &mut Desk, window: &Window) {
    let id = window_state(window).unwrap().id;
    desk.state().focus_window_by_id(id as u32);
    desk.pump();
    works_in(desk, window, "after the click");
}

/// Only `window` looks active, and it has the keyboard.
fn works_in(desk: &mut Desk, window: &Window, case: &str) {
    let looks_active = |w: &&Window| {
        let top = w.toplevel().unwrap();
        top.with_pending_state(|state| state.states.contains(State::Activated))
    };
    let active: Vec<_> = desk.state().space.elements().filter(looks_active).collect();
    assert_eq!(active, [window], "{case}");
    assert_eq!(
        desk.focused(),
        Some(window_state(window).unwrap().id),
        "{case}"
    );
}

/// The window in front in the middle of the main screen.
fn front(desk: &mut Desk) -> Window {
    desk.state().window_under(MIDDLE.into()).unwrap().0.clone()
}

/// An app fills the screen with its window and ends that, on the same screen or on the other
/// one. What the user works in stays active, and is in front again.
#[test]
fn the_window_in_use_stays_active_while_another_one_fills_its_screen() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false, "maximize": "inPlace"});
    with_test_layout(config, || {
        for mode in ["chill", "floating", "tiled", "stack", "mixed", "smeary"] {
            for x in [640.0, 1920.0] {
                let mut desk = Desk::new(mode);
                desk.point(MIDDLE);
                let (_, used) = desk.open();
                desk.point((x, 400.0));
                let (slot, _) = desk.open();
                desk.glide();
                work_in(&mut desk, &used);
                let covers = x < 1280.0 && matches!(mode, "floating" | "stack");
                for (what, on, off) in [
                    (
                        "fullscreen",
                        (|top| top.set_fullscreen(None)) as fn(&XdgToplevel),
                        (|top| top.unset_fullscreen()) as fn(&XdgToplevel),
                    ),
                    (
                        "maximised",
                        |top| top.set_maximized(),
                        |top| top.unset_maximized(),
                    ),
                ] {
                    let case = format!("{mode}, at {x}, {what}");
                    on(&desk.windows[slot].2);
                    desk.pump();
                    desk.draw(slot);
                    works_in(&mut desk, &used, &case);
                    off(&desk.windows[slot].2);
                    desk.pump();
                    desk.draw(slot);
                    works_in(&mut desk, &used, &format!("{case}, over"));
                    if covers {
                        assert_eq!(front(&mut desk), used, "{case}, over");
                    }
                }
            }
        }
    });
}

/// A window leaves fullscreen, or is no longer maximised, and is back on the open workspace.
#[test]
fn a_window_that_comes_back_does_not_take_over() {
    let play = |mode: &str, maximised: bool| {
        let case = format!("{mode}, maximised {maximised}");
        let mut desk = Desk::new(mode);
        desk.point(MIDDLE);
        let (_, used) = desk.open();
        let (slot, _) = desk.open();
        desk.glide();
        let top = &desk.windows[slot].2;
        if maximised {
            top.set_maximized();
        } else {
            top.set_fullscreen(None);
        }
        desk.pump();
        desk.draw(slot);
        assert!(desk.state().workspaces[1].fullscreen_home, "{case}");
        desk.state().activate_workspace(0);
        work_in(&mut desk, &used);
        let top = &desk.windows[slot].2;
        if maximised {
            top.unset_maximized();
        } else {
            top.unset_fullscreen();
        }
        desk.pump();
        desk.draw(slot);
        assert_eq!(desk.state().active_workspace, 0, "{case}");
        works_in(&mut desk, &used, &case);
        if matches!(mode, "floating" | "stack") {
            assert_eq!(front(&mut desk), used, "{case}");
        }
    };
    with_test_layout(serde_json::json!({"maximize": "ownWorkspace"}), || {
        for mode in ["chill", "floating", "tiled", "stack", "mixed", "smeary"] {
            play(mode, false);
            play(mode, true);
        }
    });
}

/// A window that floats over the tiles comes back in front of them, also of the one in use.
#[test]
fn a_float_comes_back_in_front_of_the_tile_in_use() {
    let mut desk = Desk::new("mixed");
    desk.point(MIDDLE);
    let (_, used) = desk.open();
    let (slot, float) = desk.open();
    work_in(&mut desk, &float);
    desk.state().toggle_focused_window_float();
    desk.pump();
    desk.windows[slot].2.set_fullscreen(None);
    desk.pump();
    desk.draw(slot);
    desk.state().activate_workspace(0);
    work_in(&mut desk, &used);
    desk.windows[slot].2.unset_fullscreen();
    desk.pump();
    desk.draw(slot);
    works_in(&mut desk, &used, "the tile");
    assert_eq!(desk.state().space.elements().last(), Some(&float));
}

/// A layout takes a window in that does not get the keyboard: it has no picture yet, it is sent
/// to the open workspace, or its own screen sleeps and is back later.
#[test]
fn a_window_that_a_layout_takes_in_does_not_take_over() {
    for mode in ["chill", "tiled", "stack", "mixed", "smeary"] {
        let mut desk = Desk::new(mode);
        desk.point(MIDDLE);
        let (_, used) = desk.open();
        let (slot, new) = desk.create();
        works_in(
            &mut desk,
            &used,
            &format!("{mode}, another one is starting"),
        );
        desk.draw(slot);
        works_in(&mut desk, &new, &format!("{mode}, it is there"));

        desk.state().activate_workspace(1);
        let (_, sent) = desk.open();
        desk.state().activate_workspace(0);
        work_in(&mut desk, &used);
        desk.state().move_window_to_workspace(&sent, 0);
        desk.pump();
        works_in(&mut desk, &used, &format!("{mode}, one is sent here"));

        desk.point((1920.0, 400.0));
        desk.open();
        work_in(&mut desk, &used);
        let screen = desk.screen_goes("DP-2", Some("DP-1"));
        works_in(
            &mut desk,
            &used,
            &format!("{mode}, the other screen sleeps"),
        );
        let state = desk.state();
        state.space.map_output(&screen, screen.current_location());
        state.return_away();
        state.arrange_all();
        desk.pump();
        works_in(&mut desk, &used, &format!("{mode}, it is back"));
    }
}

/// From now on the other screen has the same windows on every workspace: the ones it had on a
/// hidden workspace come back.
#[test]
fn a_window_from_a_hidden_workspace_does_not_take_over() {
    for mode in ["tiled", "mixed", "smeary"] {
        let all = serde_json::json!({"workspacesOnlyOnPrimary": false});
        let (mut desk, used, other) = with_test_layout(all, || {
            let mut desk = Desk::new(mode);
            desk.point(MIDDLE);
            let (_, used) = desk.open();
            desk.state().activate_workspace(1);
            desk.point((1920.0, 400.0));
            let (_, other) = desk.open();
            desk.state().activate_workspace(0);
            work_in(&mut desk, &used);
            assert_eq!(desk.at(&other), None);
            (desk, used, other)
        });
        let main = serde_json::json!({"workspacesOnlyOnPrimary": true});
        with_test_layout(main, || {
            desk.state().arrange_all();
            desk.pump();
            assert!(desk.at(&other).is_some(), "{mode}");
            works_in(&mut desk, &used, mode);
        });
    }
}
