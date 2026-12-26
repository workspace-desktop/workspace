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

/// Opens a window at `at` that floats over the tiles, and works in it.
fn float(desk: &mut Desk, at: (f64, f64)) -> (usize, Window) {
    desk.point(at);
    let (slot, window) = desk.open();
    work_in(desk, &window);
    desk.state().toggle_focused_window_float();
    desk.pump();
    desk.draw(slot);
    (slot, window)
}

/// The windows from the lowest to the one in front.
fn stack(desk: &mut Desk) -> Vec<Window> {
    desk.state().space.elements().cloned().collect()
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

/// `window` is in front in the middle of the main screen, and the next click goes to it.
fn in_front(desk: &mut Desk, window: &Window, case: &str) {
    let (front, _) = desk.state().window_under(MIDDLE.into()).unwrap();
    assert_eq!(front, window, "{case}");
    let pointer = desk.state().seat.get_pointer().unwrap();
    assert_eq!(pointer.current_location(), MIDDLE.into(), "{case}");
    let surface = window.toplevel().unwrap().wl_surface();
    assert_eq!(pointer.current_focus().as_ref(), Some(surface), "{case}");
}

/// An app fills the screen with its window and ends that, on the same screen or on the other
/// one. What the user works in stays active, and is in front again where the two overlap.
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
                let (slot, other) = desk.open();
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
                    // The next click would go to the other one.
                    desk.state().space.raise_element(&other, false);
                    desk.state().refresh_pointer_focus();
                    on(&desk.windows[slot].2);
                    desk.pump();
                    desk.draw(slot);
                    works_in(&mut desk, &used, &case);
                    if covers && what == "maximised" {
                        in_front(&mut desk, &used, &case);
                    }
                    // The mouse moves a little.
                    desk.state().refresh_pointer_focus();
                    off(&desk.windows[slot].2);
                    desk.pump();
                    desk.draw(slot);
                    works_in(&mut desk, &used, &format!("{case}, over"));
                    if covers {
                        in_front(&mut desk, &used, &format!("{case}, over"));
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
            in_front(&mut desk, &used, &case);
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

/// The windows beside it stay in the order they had: another float on its screen, the tab that
/// it covers, or the floats in front of the tiles.
#[test]
fn a_window_that_comes_back_is_not_put_behind_others() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false});
    let full_and_back = |desk: &mut Desk, slot: usize| {
        desk.windows[slot].2.set_fullscreen(None);
        desk.pump();
        desk.draw(slot);
        desk.windows[slot].2.unset_fullscreen();
        desk.pump();
        desk.draw(slot);
        desk.state().arrange_all();
        let stack: Vec<_> = desk.state().space.elements().cloned().collect();
        move |w: &Window| stack.iter().position(|other| other == w).unwrap()
    };
    with_test_layout(config, || {
        // All of them float, the one in use on the other screen.
        let mut desk = Desk::new("mixed");
        let (_, used) = float(&mut desk, MIDDLE);
        let (_, below) = float(&mut desk, (1920.0, 400.0));
        let (_, above) = float(&mut desk, (1920.0, 400.0));
        work_in(&mut desk, &used);
        let at = full_and_back(&mut desk, 2);
        assert!(at(&above) > at(&below), "floats");
        works_in(&mut desk, &used, "floats");

        // A tile under two floats, one of them in use.
        let mut desk = Desk::new("mixed");
        desk.point(MIDDLE);
        let (slot, tile) = desk.open();
        let (_, other) = float(&mut desk, MIDDLE);
        let (_, used) = float(&mut desk, MIDDLE);
        let at = full_and_back(&mut desk, slot);
        assert_eq!([&tile, &other, &used].map(at), [0, 1, 2], "a tile");
        works_in(&mut desk, &used, "a tile");

        // A tile in use, and beside it one that covers the other tab of its stack.
        let mut desk = Desk::new("tiled");
        desk.point(MIDDLE);
        let (_, used) = desk.open();
        let (_, covered) = desk.open();
        let (slot, tab) = desk.open();
        for slot in 0..3 {
            desk.draw(slot);
        }
        let area = desk.state().space.element_geometry(&covered).unwrap();
        let middle = area.loc + Point::from((area.size.w / 2, area.size.h / 2));
        desk.state().end_drag_tile(&tab, middle.to_f64());
        desk.pump();
        assert_eq!(desk.at(&tab), desk.at(&covered));
        work_in(&mut desk, &used);
        for window in [&covered, &tab] {
            desk.state().space.raise_element(window, false);
        }
        let at = full_and_back(&mut desk, slot);
        assert!(at(&tab) > at(&covered), "tabs");
        works_in(&mut desk, &used, "tabs");
    });
}

/// A dialog that is no longer maximised stays in front of the window in use when it belongs to
/// that. The dialogs of a window that comes back stay with it, behind the one in use.
#[test]
fn dialogs_stay_in_front_of_their_own_window() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false, "maximize": "inPlace"});
    with_test_layout(config, || {
        for mode in ["chill", "floating", "mixed"] {
            let mut desk = Desk::new(mode);
            desk.point(MIDDLE);
            let (parent, used) = desk.open();
            let (slot, dialog) = desk.create_over(Some(parent));
            desk.draw(slot);
            desk.windows[slot].2.set_maximized();
            desk.pump();
            desk.draw(slot);
            work_in(&mut desk, &used);
            desk.state().space.raise_element(&dialog, false);
            desk.windows[slot].2.unset_maximized();
            desk.pump();
            let front = desk.state().space.elements().last().cloned();
            assert_eq!(front, Some(dialog), "{mode}");
        }
        for (mode, beside) in [
            ("floating", false),
            ("floating", true),
            ("stack", false),
            ("mixed", false),
            ("smeary", false),
        ] {
            let case = format!("{mode}, beside {beside}");
            let mut desk = Desk::new(mode);
            desk.point(MIDDLE);
            let (parent, back) = desk.open();
            let (slot, dialog) = desk.create_over(Some(parent));
            desk.draw(slot);
            let (_, used) = if matches!(mode, "mixed" | "smeary") {
                float(&mut desk, MIDDLE)
            } else {
                desk.open()
            };
            desk.glide();
            if mode != "stack" {
                // The dialog covers the window in use, its own window only without `beside`.
                let at = desk.at(&used).unwrap();
                desk.state().space.map_element(dialog.clone(), at, false);
                let to = at + Point::from(if beside { (300, 200) } else { (0, 0) });
                desk.state().space.map_element(back.clone(), to, false);
            }
            work_in(&mut desk, &used);
            desk.windows[parent].2.set_fullscreen(None);
            desk.pump();
            desk.draw(parent);
            assert_eq!(stack(&mut desk).last(), Some(&dialog), "{case}");
            desk.windows[parent].2.unset_fullscreen();
            desk.pump();
            assert_eq!(stack(&mut desk), [back, dialog, used], "{case}");
        }
        // A dialog floats over the tile in use.
        for mode in ["mixed", "smeary"] {
            let mut desk = Desk::new(mode);
            desk.point(MIDDLE);
            let (_, used) = desk.open();
            let (parent, _) = desk.open();
            let (slot, dialog) = desk.create_over(Some(parent));
            desk.draw(slot);
            desk.glide();
            work_in(&mut desk, &used);
            let at = desk.at(&used).unwrap();
            desk.state().space.map_element(dialog.clone(), at, false);
            desk.windows[parent].2.set_fullscreen(None);
            desk.pump();
            desk.draw(parent);
            desk.windows[parent].2.unset_fullscreen();
            desk.pump();
            assert_eq!(stack(&mut desk).last(), Some(&dialog), "{mode}");
        }
        // The window is on a hidden workspace, and its dialog is here.
        let mut desk = Desk::new("floating");
        desk.point(MIDDLE);
        let (_, used) = desk.open();
        let (parent, hidden) = desk.open();
        let (slot, dialog) = desk.create_over(Some(parent));
        desk.draw(slot);
        desk.windows[parent].2.set_maximized();
        desk.pump();
        desk.draw(parent);
        desk.state().move_window_to_workspace(&hidden, 1);
        work_in(&mut desk, &used);
        desk.state().space.raise_element(&dialog, false);
        desk.windows[parent].2.unset_maximized();
        desk.pump();
        assert_eq!(stack(&mut desk), [used, dialog], "hidden");
    });
}

/// The user works in a dialog, and the app maximises the window it belongs to. That one goes
/// behind the dialog, and everything else stays as it was.
#[test]
fn a_window_goes_behind_the_dialog_in_use() {
    let config = serde_json::json!({"maximize": "inPlace"});
    with_test_layout(config, || {
        let mut desk = Desk::new("floating");
        desk.point(MIDDLE);
        let (parent, window) = desk.open();
        let (slot, used) = desk.create_over(Some(parent));
        desk.draw(slot);
        let (_, other) = desk.open();
        let (slot, second) = desk.create_over(Some(parent));
        desk.draw(slot);
        work_in(&mut desk, &used);
        for window in [&other, &second] {
            desk.state().space.raise_element(window, false);
        }
        desk.windows[parent].2.set_maximized();
        desk.pump();
        assert_eq!(stack(&mut desk), [window, used, other, second]);
    });
}

/// The tile in use fills the screen. What floats over the tiles stays behind it when its app
/// changes it.
#[test]
fn a_float_stays_behind_the_fullscreen_tile_in_use() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false, "maximize": "inPlace"});
    with_test_layout(config, || {
        for mode in ["mixed", "smeary"] {
            let mut desk = Desk::new(mode);
            desk.point(MIDDLE);
            let (slot, used) = desk.open();
            let (behind, _) = float(&mut desk, MIDDLE);
            work_in(&mut desk, &used);
            desk.windows[slot].2.set_fullscreen(None);
            desk.pump();
            desk.draw(slot);
            for change in [(|top| top.set_maximized()) as fn(&XdgToplevel), |top| {
                top.unset_maximized()
            }] {
                change(&desk.windows[behind].2);
                desk.pump();
                desk.draw(behind);
                works_in(&mut desk, &used, mode);
                in_front(&mut desk, &used, mode);
            }
        }
    });
}

/// A tile turns into the dialog of another window while the user works elsewhere.
#[test]
fn a_tile_that_becomes_a_dialog_does_not_take_over() {
    let mut desk = Desk::new("mixed");
    desk.point(MIDDLE);
    let (_, used) = desk.open();
    let (parent, _) = desk.open();
    let (slot, dialog) = desk.open();
    work_in(&mut desk, &used);
    let floats = |desk: &mut Desk| {
        let id = window_state(&dialog).unwrap().id;
        desk.state()
            .with_layout_on("DP-1", |layout, _, _| layout.floats(id))
    };
    assert!(!floats(&mut desk));
    let top = &desk.windows[slot].2;
    top.set_parent(Some(&desk.windows[parent].2));
    desk.windows[slot].0.commit();
    desk.pump();
    assert!(floats(&mut desk));
    works_in(&mut desk, &used, "the other one floats now");
}

/// It is fullscreen in front of the window in use, and only no longer maximised below that.
#[test]
fn a_window_stays_in_front_while_it_is_fullscreen() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false, "maximize": "inPlace"});
    with_test_layout(config, || {
        for mode in ["chill", "floating", "tiled", "stack", "mixed", "smeary"] {
            let mut desk = Desk::new(mode);
            desk.point(MIDDLE);
            let (_, used) = desk.open();
            let (slot, window) = desk.open();
            desk.glide();
            work_in(&mut desk, &used);
            for change in [
                (|top| top.set_maximized()) as fn(&XdgToplevel),
                |top| top.set_fullscreen(None),
                |top| top.unset_maximized(),
            ] {
                change(&desk.windows[slot].2);
                desk.pump();
                desk.draw(slot);
            }
            let front = desk.state().space.elements().last().cloned();
            assert_eq!(front, Some(window), "{mode}");
        }
    });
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
