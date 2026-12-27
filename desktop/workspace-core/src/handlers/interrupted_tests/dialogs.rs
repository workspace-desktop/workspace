//! The dialogs of a window stay in front of it.
use super::*;
use crate::snap::SnapZone;
use crate::state::with_test_layout;

/// The middle of the main screen.
const MIDDLE: (f64, f64) = (640.0, 400.0);

/// A window stays in its workspace when it fills the screen.
fn in_place() -> serde_json::Value {
    serde_json::json!({"fullscreenToNewWorkspace": false, "maximize": "inPlace"})
}

/// The windows from the lowest to the one in front, as the next frame draws them.
fn stack(desk: &mut Desk) -> Vec<Window> {
    desk.state().keep_dialogs_in_front(None);
    desk.state().space.elements().cloned().collect()
}

fn click(desk: &mut Desk, window: &Window) {
    let id = window_state(window).unwrap().id;
    desk.state().focus_window_by_id(id as u32);
    desk.pump();
}

/// `below` is behind `above` in the next frame.
fn below(desk: &mut Desk, below: &Window, above: &Window, case: &str) {
    let stack = stack(desk);
    let number = |w: &Window| stack.iter().position(|other| other == w).unwrap();
    assert!(number(below) < number(above), "{case}");
}

/// The user clicks the window, drags it, snaps it, and its app makes it fullscreen. Its dialog
/// and the one of that stay in front, and the next click goes there.
#[test]
fn a_dialog_stays_in_front_of_its_window() {
    with_test_layout(in_place(), || {
        for mode in ["chill", "floating", "mixed", "smeary"] {
            let mut desk = Desk::new(mode);
            desk.point(MIDDLE);
            let (slot, window) = desk.open();
            let (first, dialog) = desk.create_over(Some(slot));
            desk.draw(first);
            let (second, last) = desk.create_over(Some(first));
            desk.draw(second);
            let check = |desk: &mut Desk, what: &str| {
                let case = format!("{mode}, {what}");
                below(desk, &window, &dialog, &case);
                below(desk, &dialog, &last, &case);
            };
            check(&mut desk, "open");
            click(&mut desk, &window);
            check(&mut desk, "after a click");
            if mode != "smeary" {
                desk.drag(&window, (500.0, 300.0));
                check(&mut desk, "in a drag");
                desk.button(ButtonState::Released);
                desk.pump();
                check(&mut desk, "after a drag");
                desk.state().snap_to_zone(&window, SnapZone::Left);
                check(&mut desk, "snapped");
            }
            for on in [true, false] {
                desk.state().set_compositor_fullscreen(&window, on);
                desk.draw(slot);
                check(&mut desk, "fullscreen");
            }
            let at = desk.state().space.element_geometry(&last).unwrap();
            let middle = (at.loc + at.size.downscale(2).to_point()).to_f64();
            desk.point((middle.x, middle.y));
            click(&mut desk, &window);
            stack(&mut desk);
            let pointer = desk.state().seat.get_pointer().unwrap();
            let surface = last.toplevel().unwrap().wl_surface();
            assert_eq!(pointer.current_focus().as_ref(), Some(surface), "{mode}");
        }
    });
}

/// Another window that was in front of the dialog stays there, and one behind the window stays
/// behind.
#[test]
fn other_windows_keep_their_place() {
    let mut desk = Desk::new("floating");
    let (_, behind) = desk.open();
    let (slot, window) = desk.open();
    let (over, dialog) = desk.create_over(Some(slot));
    desk.draw(over);
    let (_, other) = desk.open();
    let all = [&behind, &window, &dialog, &other].map(|w| w.clone());
    assert_eq!(stack(&mut desk), all);
    click(&mut desk, &window);
    let all = [&behind, &other, &window, &dialog].map(|w| w.clone());
    assert_eq!(stack(&mut desk), all);
    click(&mut desk, &behind);
    let all = [&other, &window, &dialog, &behind].map(|w| w.clone());
    assert_eq!(stack(&mut desk), all);
}

/// Only one tile can be seen in "stack", so a window can come in front of a dialog that is a
/// tile, and so it can when the dialog is maximised.
#[test]
fn a_window_comes_in_front_of_a_dialog_that_hides_it() {
    with_test_layout(in_place(), || {
        for mode in ["stack", "floating"] {
            let mut desk = Desk::new(mode);
            let (slot, window) = desk.open();
            let (over, dialog) = desk.open();
            let top = &desk.windows[over].2;
            if mode == "floating" {
                top.set_maximized();
                desk.pump();
                desk.draw(over);
            }
            let parent = desk.windows[slot].2.clone();
            desk.windows[over].2.set_parent(Some(&parent));
            desk.windows[over].0.commit();
            desk.pump();
            if mode == "stack" && desk.state().window_floats(&dialog) {
                desk.focus(&dialog);
                desk.state().toggle_focused_window_float();
            }
            click(&mut desk, &window);
            below(&mut desk, &dialog, &window, mode);
            if mode == "stack" {
                desk.state().set_compositor_fullscreen(&window, true);
                below(&mut desk, &window, &dialog, "fullscreen");
                click(&mut desk, &window);
                below(&mut desk, &dialog, &window, "chosen while fullscreen");
            }
        }
    });
}

/// An app changes its window, whose dialog has one of its own. All three go behind the window
/// the user works in.
#[test]
fn the_dialogs_of_dialogs_go_behind_the_window_in_use() {
    with_test_layout(in_place(), || {
        let mut desk = Desk::new("floating");
        let (slot, window) = desk.open();
        let (first, dialog) = desk.create_over(Some(slot));
        desk.draw(first);
        let (second, last) = desk.create_over(Some(first));
        desk.draw(second);
        let (_, used) = desk.open();
        for on in [true, false] {
            click(&mut desk, &used);
            match on {
                true => desk.windows[slot].2.set_maximized(),
                false => desk.windows[slot].2.unset_maximized(),
            }
            desk.pump();
            desk.draw(slot);
            let all = [&window, &dialog, &last, &used].map(|w| w.clone());
            assert_eq!(stack(&mut desk), all, "maximised {on}");
        }
        // The user works in the last dialog: the others stay behind that.
        click(&mut desk, &last);
        desk.windows[slot].2.set_maximized();
        desk.pump();
        desk.draw(slot);
        let front = stack(&mut desk).pop();
        assert_eq!(front.as_ref(), Some(&last));
    });
}

/// Too many windows are in front of a window whose dialog is behind it. The dialog stays there,
/// and the frames do not ask for one more each time. Other dialogs come in front as always.
#[test]
fn a_window_under_too_many_others_does_not_hold_up_the_rest() {
    let mut desk = Desk::new("floating");
    let (slot, window) = desk.open();
    let (over, dialog) = desk.create_over(Some(slot));
    desk.draw(over);
    desk.state().space.raise_element(&window, false);
    for _ in 2..crate::layout::RESTACK_CAP {
        desk.open();
    }
    let (slot, other) = desk.open();
    let (over, its) = desk.create_over(Some(slot));
    desk.draw(over);
    let before: Vec<Window> = desk.state().space.elements().cloned().collect();
    assert_eq!(before[..2], [dialog.clone(), window.clone()]);
    desk.state().dirty_all = false;
    assert_eq!(stack(&mut desk), before);
    assert!(!desk.state().dirty_all);
    desk.state().space.raise_element(&other, false);
    below(&mut desk, &other, &its, "another window");
    below(&mut desk, &dialog, &window, "too many");
    // One less, and it can.
    desk.state().minimize_window(&before[2]);
    desk.pump();
    below(&mut desk, &window, &dialog, "enough room");
    // A click on it brings it over all the others, so it can as well.
    for _ in 0..2 {
        desk.open();
    }
    click(&mut desk, &window);
    below(&mut desk, &window, &dialog, "clicked");
}

/// The window floats and its dialog is the only tile, so the window lies over the tile. When it
/// goes fullscreen the dialog comes in front, and it hides all of the window. So the user can
/// choose the window again.
#[test]
fn a_tile_stays_behind_its_floating_window() {
    with_test_layout(in_place(), || {
        let mut desk = Desk::new("mixed");
        let (slot, window) = desk.open();
        let (_, dialog) = desk.open();
        let parent = desk.windows[slot].2.clone();
        desk.windows[1].2.set_parent(Some(&parent));
        desk.windows[1].0.commit();
        desk.pump();
        for (w, float) in [(&window, true), (&dialog, false)] {
            desk.focus(w);
            if desk.state().window_floats(w) != float {
                desk.state().toggle_focused_window_float();
            }
            assert_eq!(desk.state().window_floats(w), float);
        }
        click(&mut desk, &window);
        below(&mut desk, &dialog, &window, "clicked");
        desk.draw(1);
        desk.state().set_compositor_fullscreen(&window, true);
        below(&mut desk, &window, &dialog, "fullscreen");
        click(&mut desk, &window);
        below(&mut desk, &dialog, &window, "chosen while fullscreen");
    });
}

/// A window and its dialog, tabs of one tile that is as large as the screen. The app of the
/// window says that it is `opaque` or does not. The dialog is in front.
fn tabs(opaque: bool) -> (Desk, [(usize, Window); 2]) {
    let mut desk = Desk::new("tiled");
    desk.point(MIDDLE);
    let (slot, window) = desk.open();
    let (over, dialog) = desk.open();
    for slot in [slot, over] {
        desk.draw(slot);
    }
    let area = desk.state().space.element_geometry(&window).unwrap();
    let middle = area.loc + Point::from((area.size.w / 2, area.size.h / 2));
    desk.state().end_drag_tile(&dialog, middle.to_f64());
    desk.pump();
    if opaque {
        let (compositor, q) = (desk.app.compositor.clone().unwrap(), desk.queue.handle());
        let region = compositor.create_region(&q, ());
        region.add(0, 0, 2000, 2000);
        desk.windows[slot].0.set_opaque_region(Some(&region));
    }
    for slot in [slot, over] {
        desk.draw(slot);
    }
    assert_eq!(desk.at(&window), desk.at(&dialog), "tabs");
    let parent = desk.windows[slot].2.clone();
    desk.windows[over].2.set_parent(Some(&parent));
    desk.windows[over].0.commit();
    desk.pump();
    (desk, [(slot, window), (over, dialog)])
}

/// The apps do not say that they are opaque.
#[test]
fn the_user_can_choose_between_a_fullscreen_window_and_a_tab() {
    with_test_layout(in_place(), || {
        let (mut desk, [(_, window), (_, dialog)]) = tabs(false);
        desk.state().set_compositor_fullscreen(&window, true);
        below(&mut desk, &window, &dialog, "fullscreen");
        assert!(!crate::layout::is_covered(&dialog));
        click(&mut desk, &window);
        below(&mut desk, &dialog, &window, "chosen while fullscreen");
        click(&mut desk, &dialog);
        below(&mut desk, &window, &dialog, "the dialog is chosen");
    });
}

/// The user has chosen the tab of the window, which hides that of the dialog.
#[test]
fn a_covered_tab_does_not_come_in_front_of_a_fullscreen_window() {
    with_test_layout(in_place(), || {
        let (mut desk, [(slot, window), (_, dialog)]) = tabs(true);
        desk.focus(&window);
        desk.state().arrange_all();
        desk.pump();
        desk.draw(slot);
        desk.state().arrange_all();
        assert!(crate::layout::is_covered(&dialog));
        desk.state().set_compositor_fullscreen(&window, true);
        below(&mut desk, &dialog, &window, "fullscreen");
    });
}

/// Three tiles side by side, the dialog of a dialog among them. Both come in front of the
/// window that goes fullscreen, whichever of them the user chose last.
#[test]
fn the_tile_of_a_dialogs_dialog_comes_in_front_too() {
    with_test_layout(in_place(), || {
        for chosen in [2, 1] {
            let mut desk = Desk::new("tiled");
            let opened = [0; 3].map(|_| desk.open());
            for i in [1, 2] {
                let parent = desk.windows[opened[i - 1].0].2.clone();
                desk.windows[opened[i].0].2.set_parent(Some(&parent));
                desk.windows[opened[i].0].0.commit();
            }
            desk.pump();
            let [window, dialog, last] = opened.map(|(_, w)| w);
            click(&mut desk, [&window, &dialog, &last][chosen]);
            desk.state().set_compositor_fullscreen(&window, true);
            below(&mut desk, &window, &dialog, "the dialog");
            below(&mut desk, &window, &last, "its dialog");
        }
    });
}

/// A floating window, its floating dialog, and the only tile, a dialog of that one.
fn over_a_dialog(desk: &mut Desk) -> [Opened; 3] {
    let opened = [0; 3].map(|_| desk.open());
    for i in [1, 2] {
        let parent = desk.windows[opened[i - 1].0].2.clone();
        desk.windows[opened[i].0].2.set_parent(Some(&parent));
        desk.windows[opened[i].0].0.commit();
    }
    desk.pump();
    for (i, (_, w)) in opened.iter().enumerate() {
        desk.focus(w);
        if desk.state().window_floats(w) != (i < 2) {
            desk.state().toggle_focused_window_float();
        }
        assert_eq!(desk.state().window_floats(w), i < 2);
    }
    opened
}

type Opened = (usize, Window);

/// The user chooses the fullscreen window: its dialog comes in front, but not a dialog of that
/// one that hides the window, a tile or one that fills the screen.
#[test]
fn what_hides_the_window_does_not_go_along_with_a_dialog() {
    with_test_layout(in_place(), || {
        for tile in [true, false] {
            let case = format!("tile {tile}");
            let mut desk = Desk::new("mixed");
            let [(_, window), (_, dialog), (slot, last)] = over_a_dialog(&mut desk);
            if !tile {
                desk.focus(&last);
                desk.state().toggle_focused_window_float();
                desk.windows[slot].2.set_maximized();
                desk.pump();
                desk.draw(slot);
            }
            desk.state().set_compositor_fullscreen(&window, true);
            for _ in 0..2 {
                click(&mut desk, &dialog);
                click(&mut desk, &last);
                click(&mut desk, &window);
                below(&mut desk, &window, &dialog, &case);
                below(&mut desk, &last, &window, &case);
            }
        }
    });
}

/// The dialog of the window that goes fullscreen is maximised, so it stays behind. Its own
/// dialog, a tile, stays there too, whichever of them the user chose last.
#[test]
fn a_tile_stays_with_a_dialog_that_stays() {
    with_test_layout(in_place(), || {
        for chosen in [1, 2] {
            let mut desk = Desk::new("mixed");
            let opened = over_a_dialog(&mut desk);
            let (slot, dialog) = &opened[1];
            desk.windows[*slot].2.set_maximized();
            desk.pump();
            desk.draw(*slot);
            click(&mut desk, &opened[chosen].1);
            let [(_, window), _, (_, tile)] = &opened;
            let (back, front) = [(tile, dialog), (dialog, tile)][chosen - 1];
            below(&mut desk, back, front, "before");
            desk.state().set_compositor_fullscreen(window, true);
            below(&mut desk, back, front, "fullscreen");
            below(&mut desk, front, window, "fullscreen");
        }
    });
}

/// Two tiles that lie side by side: the dialog comes in front of its window when that goes
/// fullscreen, and the user can choose the window.
#[test]
fn a_tile_comes_in_front_of_its_window_that_goes_fullscreen() {
    with_test_layout(in_place(), || {
        let mut desk = Desk::new("tiled");
        let (slot, window) = desk.open();
        let (_, dialog) = desk.create_over(Some(slot));
        desk.pump();
        if desk.state().window_floats(&dialog) {
            desk.focus(&dialog);
            desk.state().toggle_focused_window_float();
        }
        assert!(!desk.state().window_floats(&dialog));
        desk.state().set_compositor_fullscreen(&window, true);
        below(&mut desk, &window, &dialog, "fullscreen");
        click(&mut desk, &window);
        below(&mut desk, &dialog, &window, "chosen while fullscreen");
    });
}

/// The user chooses the window with a button that is still held when the dialog comes back. The
/// click after that goes to the dialog, also when the pointer has not moved.
#[test]
fn a_click_goes_to_the_dialog_once_the_button_is_released() {
    let mut desk = Desk::new("floating");
    let (slot, window) = desk.open();
    let (over, dialog) = desk.create_over(Some(slot));
    desk.draw(over);
    let at = desk.state().space.element_geometry(&dialog).unwrap();
    let middle = (at.loc + at.size.downscale(2).to_point()).to_f64();
    desk.state().space.raise_element(&window, false);
    desk.point((middle.x, middle.y));
    desk.state().refresh_pointer_focus();
    desk.button(ButtonState::Pressed);
    let pointer = desk.state().seat.get_pointer().unwrap();
    let surface = |w: &Window| Some(w.toplevel().unwrap().wl_surface().clone());
    assert_eq!(pointer.current_focus(), surface(&window));
    below(&mut desk, &window, &dialog, "the button is held");
    desk.state().refresh_pointer_after_button();
    assert_eq!(pointer.current_focus(), surface(&window));
    desk.button(ButtonState::Released);
    desk.state().refresh_pointer_after_button();
    assert_eq!(pointer.current_focus(), surface(&dialog));
}

/// A window with more dialogs than may move in one frame goes fullscreen. That many of them
/// come in front of it.
#[test]
fn a_fullscreen_window_with_many_dialogs_does_not_hide_them_all() {
    with_test_layout(in_place(), || {
        let mut desk = Desk::new("floating");
        let (slot, window) = desk.open();
        for _ in 0..crate::layout::RESTACK_CAP + 3 {
            let (over, _) = desk.create_over(Some(slot));
            desk.draw(over);
        }
        desk.state().set_compositor_fullscreen(&window, true);
        let stack = stack(&mut desk);
        let at = stack.iter().position(|w| *w == window).unwrap();
        assert_eq!(stack.len() - at - 1, crate::layout::RESTACK_CAP);
    });
}

/// The app changes its window, which covers nothing of the one in use, but its dialog does.
/// Both go behind.
#[test]
fn a_window_goes_behind_with_a_dialog_that_was_there_already() {
    let mut desk = Desk::new("floating");
    let (slot, window) = desk.open();
    let (over, dialog) = desk.create_over(Some(slot));
    desk.draw(over);
    let (_, used) = desk.open();
    let state = desk.state();
    for (w, x) in [(&window, 0), (&dialog, 250), (&used, 500)] {
        state.space.map_element(w.clone(), (x, 100), false);
    }
    click(&mut desk, &used);
    desk.state().space.raise_element(&window, false);
    desk.state().keep_behind_focused(&window);
    let all = [&window, &dialog, &used].map(|w| w.clone());
    assert_eq!(stack(&mut desk), all);
}
