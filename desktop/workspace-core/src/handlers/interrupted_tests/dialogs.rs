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
    desk.state().keep_dialogs_in_front();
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

/// Too many windows would have to move. The dialog stays where it is, and the frames do not ask
/// for one more each time.
#[test]
fn a_dialog_under_too_many_windows_does_not_keep_the_screen_busy() {
    let mut desk = Desk::new("floating");
    let (slot, window) = desk.open();
    let (over, dialog) = desk.create_over(Some(slot));
    desk.draw(over);
    // The window and its dialog have to move as well.
    for _ in 1..crate::layout::RESTACK_CAP {
        desk.open();
    }
    click(&mut desk, &window);
    let before: Vec<Window> = desk.state().space.elements().cloned().collect();
    desk.state().dirty_all = false;
    assert_eq!(stack(&mut desk), before);
    assert!(!desk.state().dirty_all);
    // One less, and it can.
    let other = before.iter().find(|w| **w != window && **w != dialog);
    desk.state().minimize_window(other.unwrap());
    desk.pump();
    below(&mut desk, &window, &dialog, "enough room");
}
