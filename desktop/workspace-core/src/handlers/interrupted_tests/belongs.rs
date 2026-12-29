//! Which screen a window belongs to when its middle does not say so.
use super::restore::drops_on;
use super::screens::{rect, Opened};
use super::*;
use crate::layout::Settled;
use crate::snap::SnapZone;
use crate::state::{change_test_layout, with_test_layout};

const FULL: (f64, (i32, i32)) = (1.0, (1280, 0));

fn settle(desk: &mut Desk) {
    desk.state().arrange_all();
    desk.pump();
}

/// The screens whose layout on workspace `ws` has `it`, and whether it floats there.
fn held_by(desk: &Desk, ws: usize, it: &Opened) -> Vec<(String, bool)> {
    let id = desk.id(it);
    let layouts = desk.data.state.workspaces[ws].layouts.iter();
    let has = layouts.filter(|(_, l)| l.tracks(id));
    has.map(|(name, l)| (name.clone(), l.floats(id))).collect()
}

fn names(held: Vec<(String, bool)>) -> Vec<String> {
    held.into_iter().map(|(name, _)| name).collect()
}

/// A window on the second screen that is so tall that its middle is below all screens.
fn tall(desk: &mut Desk) -> Opened {
    desk.point((1900.0, 400.0));
    let it = desk.float((700, 1700), (1400, 100));
    assert_eq!(desk.data.state.output_under_window(&it.1), None);
    it
}

/// Its screen gets another layout, in Settings or while its workspace is hidden.
#[test]
fn a_tall_window_is_in_the_new_layout_of_its_screen() {
    let floats = serde_json::json!({"outputs": {"DP-2": "floating"}});
    with_test_layout(floats, || {
        let mut desk = Desk::new("mixed");
        let it = tall(&mut desk);
        change_test_layout(serde_json::json!({"outputs": {"DP-2": "mixed"}}));
        settle(&mut desk);
        assert_eq!(names(held_by(&desk, 0, &it)), ["DP-2"], "in Settings");
    });
    let mut desk = Desk::new("floating");
    let it = tall(&mut desk);
    desk.state().activate_workspace(1);
    desk.state()
        .set_workspace_layout(0, LayoutKind::from_mode("mixed").unwrap());
    assert_eq!(names(held_by(&desk, 0, &it)), ["DP-2"], "hidden");
    desk.state().activate_workspace(0);
    desk.pump();
    assert_eq!(names(held_by(&desk, 0, &it)), ["DP-2"], "open again");
}

#[test]
fn a_tall_window_comes_back_on_its_screen() {
    for (mode, hidden) in [("floating", false), ("mixed", false), ("mixed", true)] {
        let case = format!("{mode}, hidden {hidden}");
        let mut desk = Desk::new(mode);
        let it = tall(&mut desk);
        if hidden {
            desk.state().activate_workspace(1);
            assert!(desk.state().minimize_stashed(&it.1), "{case}");
        } else {
            assert!(desk.state().minimize_window(&it.1), "{case}");
        }
        let id = desk.id(&it) as u32;
        assert!(desk.state().restore_window_by_id(id), "{case}");
        settle(&mut desk);
        let at = desk.at(&it.1).unwrap();
        assert!(rect(1280, 0, 1280, 800).contains(at), "{case}: {at:?}");
    }
}

/// The user drops it there. The group on the other screen has nothing to do with it.
#[test]
fn a_tall_window_makes_room_on_its_own_screen() {
    let mut desk = Desk::new("chill");
    let left = desk.tile();
    let before = desk.rect(&left);
    let it = tall(&mut desk);
    desk.state().make_room_around(&it.1, Settled::Dropped);
    settle(&mut desk);
    let at = desk.at(&it.1).unwrap();
    assert!(rect(1280, 0, 1280, 800).contains(at), "{at:?}");
    assert_eq!(desk.rect(&left), before);
}

/// Two wide windows get a layout with tiles while their workspace is hidden. Their apps have
/// not drawn the new size when it opens, and the picture of the second one reaches far over
/// the next screen.
#[test]
fn a_tile_stays_on_its_screen_when_its_workspace_opens() {
    for mode in ["tiled", "mixed"] {
        let mut desk = Desk::new("floating");
        let wide = [0, 1].map(|_| desk.float((1200, 700), (8, 50)));
        for it in &wide {
            desk.draw_as(it.0, (1400, 700));
            assert_eq!(desk.screen(&it.1).as_deref(), Some("DP-1"), "{mode}");
        }
        desk.state().activate_workspace(1);
        let kind = LayoutKind::from_mode(mode).unwrap();
        desk.state().set_workspace_layout(0, kind);
        desk.state().activate_workspace(0);
        desk.pump();
        // The apps take note of the size.
        for it in &wide {
            desk.windows[it.0].0.commit();
        }
        desk.pump();
        for drawn in [false, true] {
            settle(&mut desk);
            settle(&mut desk);
            for it in &wide {
                let held = held_by(&desk, 0, it);
                assert_eq!(names(held), ["DP-1"], "{mode}, drawn {drawn}");
                desk.draw(it.0);
            }
        }
    }
}

/// It was sent to a smaller screen and minimised before its app drew the lower height. The app
/// then makes it wider, and its middle goes over the next screen.
#[test]
fn a_minimised_window_that_gets_wider_comes_back_on_its_screen() {
    for mode in ["floating", "chill", "mixed"] {
        let mut desk = Desk::new(mode);
        desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
        let it = desk.float((300, 700), (1080, 50));
        drops_on(&mut desk, &it.1, 1, "DP-1");
        let id = desk.id(&it) as u32;
        assert!(desk.state().minimize_stashed(&it.1), "{mode}");
        desk.pump();
        desk.draw_as(it.0, (900, 380));
        assert!(desk.state().restore_window_by_id(id), "{mode}");
        settle(&mut desk);
        desk.draw(it.0);
        settle(&mut desk);
        assert_eq!(desk.screen(&it.1).as_deref(), Some("DP-1"), "{mode}");
    }
}

/// Everything floats when it is minimised. By the time it comes back, its screen has tiles.
#[test]
fn a_minimised_window_becomes_a_tile_in_a_new_layout() {
    for chosen in [false, true] {
        let mut desk = Desk::new("floating");
        let it = desk.tile();
        if chosen {
            crate::layout::set_user_float(&it.1, Some(true));
        }
        assert!(desk.state().minimize_window(&it.1));
        desk.state()
            .set_workspace_layout(0, LayoutKind::from_mode("mixed").unwrap());
        let id = desk.id(&it) as u32;
        assert!(desk.state().restore_window_by_id(id));
        settle(&mut desk);
        assert_eq!(held_by(&desk, 0, &it), [("DP-1".to_string(), chosen)]);
    }
}

/// Every window of the second screen floats. While that sleeps, it gets a layout with tiles.
#[test]
fn a_hidden_window_is_a_tile_when_its_monitor_is_back_with_tiles() {
    with_test_layout(serde_json::json!({}), || {
        let mut desk = Desk::new("floating");
        let it = desk.float((400, 300), (1500, 200));
        desk.state().activate_workspace(1);
        desk.pump();
        let side = desk.screen_goes("DP-2", Some("DP-1"));
        for ws in [0, 1] {
            desk.state().activate_workspace(ws);
            settle(&mut desk);
        }
        change_test_layout(serde_json::json!({"outputs": {"DP-2": "mixed"}}));
        settle(&mut desk);
        let state = desk.state();
        state.space.map_output(&side, (1280, 0));
        state.return_away();
        settle(&mut desk);
        desk.state().activate_workspace(0);
        settle(&mut desk);
        assert_eq!(held_by(&desk, 0, &it), [("DP-2".to_string(), false)]);
    });
}

/// The main monitor is off, and the user looks at a workspace with a tile of it meanwhile.
#[test]
fn a_tile_that_was_seen_meanwhile_has_a_layout_when_its_monitor_is_back() {
    let config = serde_json::json!({"workspacesOnlyOnPrimary": true});
    for mode in ["tiled", "mixed", "smeary"] {
        with_test_layout(config.clone(), || {
            let mut desk = Desk::new(mode);
            let it = desk.tile();
            let before = desk.rect(&it);
            desk.state().activate_workspace(1);
            desk.pump();
            let main = desk.screen_goes("DP-1", Some("DP-2"));
            for ws in [0, 1] {
                desk.state().activate_workspace(ws);
                settle(&mut desk);
            }
            desk.screen_returns(&main);
            let held = held_by(&desk, 0, &it);
            assert_eq!(held, [("DP-1".to_string(), false)], "{mode}, hidden");
            desk.state().activate_workspace(0);
            settle(&mut desk);
            assert_eq!(desk.rect(&it), before, "{mode}");
        });
    }
}

/// The picture of an app can be larger than its window, because of a shadow. The window goes to
/// the same place on the next screen all the same.
#[test]
fn a_shadow_does_not_move_a_window_whose_monitor_goes() {
    for hidden in [false, true] {
        let mut desk = Desk::new("floating");
        let it = desk.float((300, 200), (1280 + 970, 590));
        let (_, xdg, _) = &desk.windows[it.0];
        xdg.set_window_geometry(50, 50, 300, 200);
        desk.draw_as(it.0, (400, 300));
        assert_eq!(it.1.geometry().size, (300, 200).into());
        if hidden {
            desk.state().activate_workspace(1);
        }
        desk.screen_goes("DP-2", Some("DP-1"));
        desk.state().activate_workspace(0);
        desk.pump();
        assert_eq!(desk.at(&it.1), Some((970, 590).into()), "hidden {hidden}");
    }
}

/// Something else than the user ended the resize of a window in a half of the screen. Its app
/// draws another size much later, which has nothing to do with that.
#[test]
fn a_resize_that_was_ended_does_not_go_on() {
    let mut desk = Desk::new("chill");
    let it = desk.tile();
    assert!(desk.state().snap_to_zone(&it.1, SnapZone::Left));
    desk.pump();
    desk.draw(it.0);
    let before = crate::snap::record(&it.1).unwrap().placed;
    let right = crate::snap::Edges {
        right: true,
        ..Default::default()
    };
    desk.state().snap_resize_start(&it.1, right);
    crate::grabs::resize_grab::cancel(&it.1);
    desk.draw_as(it.0, (before.size.w - 40, before.size.h));
    let after = crate::snap::record(&it.1).map(|r| r.placed);
    assert_eq!(after, Some(before));
}

/// The app draws a smaller size after the last movement of the pointer. Then the user lets go.
#[test]
fn a_dropped_window_is_at_the_pointer() {
    let mut desk = Desk::new("floating");
    let it = desk.float((900, 600), (100, 100));
    let start = desk.press((900.0, 600.0));
    let serial = SERIAL_COUNTER.next_serial();
    assert!(desk.state().start_window_move(it.1.clone(), start, serial));
    desk.point((950.0, 650.0));
    desk.draw_as(it.0, (300, 200));
    desk.state().dirty_all = false;
    desk.button(ButtonState::Released);
    assert!(desk.state().dirty_all, "nothing draws it at its new place");
    assert!(desk.state().needs_pointer_refresh);
    desk.pump();
    let at = Rectangle::new(desk.at(&it.1).unwrap(), it.1.geometry().size);
    let mut under = at;
    under.size += (1, 1).into();
    assert!(under.contains((950, 650)), "{at:?}");
}

/// A window is maximised and then goes fullscreen before its app has drawn that. The app has
/// only taken note of the size.
#[test]
fn a_window_goes_back_to_a_maximise_its_app_did_not_draw() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false, "maximize": "inPlace"});
    for mode in ["floating", "chill", "mixed"] {
        with_test_layout(config.clone(), || {
            let mut desk = Desk::new(mode);
            let it = desk.float((400, 300), (300, 200));
            let top = desk.windows[it.0].2.clone();
            top.set_maximized();
            desk.pump();
            desk.windows[it.0].0.commit();
            desk.pump();
            let area = desk.state().maximize_area_for("DP-1");
            top.set_fullscreen(None);
            desk.pump();
            desk.draw(it.0);
            top.unset_fullscreen();
            desk.pump();
            desk.draw(it.0);
            settle(&mut desk);
            assert_eq!(desk.rect(&it), area, "{mode}");
        });
    }
}

/// In one change the first screen goes off, and the second one stops being a copy of it.
#[test]
fn windows_go_to_the_copy_of_their_screen() {
    let mut desk = Desk::new("floating");
    let it = desk.float((400, 300), (440, 250));
    let state = desk.state();
    let copy = ("DP-2".to_string(), "DP-1".to_string());
    state.displays.mirrors.insert(copy.0, copy.1);
    crate::udev::sync_mirror_positions(state);
    settle(&mut desk);
    let mut first = None;
    crate::udev::with_windows(desk.state(), |state| {
        state.displays.mirrors.clear();
        first = Some(unplug(state, "DP-1", Some("DP-2")));
        crate::udev::sync_mirror_positions(state);
    });
    settle(&mut desk);
    assert_eq!(desk.rect(&it), rect(440, 250, 400, 300));
    assert_eq!(desk.screen(&it.1).as_deref(), Some("DP-2"));
    desk.change(&[("DP-2", 1.0, (1280, 0))]);
    desk.screen_returns(&first.unwrap());
    assert_eq!(desk.rect(&it), rect(440, 250, 400, 300));
}

/// The second screen takes the place of the first one in the change that turns that off.
#[test]
fn windows_find_their_screens_after_one_takes_the_place_of_the_other() {
    let mut desk = Desk::new("floating");
    let first = desk.data.state.space.outputs().next().unwrap().clone();
    let one = desk.float((400, 300), (440, 250));
    let two = desk.float((400, 300), (1300, 40));
    let before = [&one, &two].map(|it| desk.rect(it));
    desk.apply(&first, None, (1.0, (0, 0)));
    assert_eq!(desk.rect(&two), rect(20, 40, 400, 300));
    desk.apply(&first, Some(1.0), FULL);
    assert_eq!([&one, &two].map(|it| desk.rect(it)), before);
}
