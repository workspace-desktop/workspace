//! A window goes to another screen and fills it, or fills its screen and goes to another one.
use super::group::How::{self, *};
use super::*;
use crate::state::with_test_layout;
use crate::udev::rect_center;

type Rect = Rectangle<i32, Logical>;

/// The second screen is larger than the first one.
fn two_sizes(mode: &str) -> Desk {
    let mut desk = Desk::new(mode);
    let larger = smithay::output::Mode {
        size: (1600, 1000).into(),
        refresh: 60_000,
    };
    let side = desk.side.clone();
    side.change_current_state(Some(larger), None, None, None);
    smithay::desktop::layer_map_for_output(&side).arrange();
    settle(&mut desk);
    desk
}

/// The arrange that the event loop runs after a dispatch.
fn settle(desk: &mut Desk) {
    desk.state().arrange_all();
    desk.pump();
}

fn screen(desk: &Desk, name: &str) -> Rect {
    let space = &desk.data.state.space;
    let output = space.outputs().find(|o| o.name() == name).unwrap();
    space.output_geometry(output).unwrap()
}

fn rect(desk: &Desk, window: &Window) -> Rect {
    desk.data.state.space.element_geometry(window).unwrap()
}

fn opens(desk: &mut Desk, name: &str) -> (usize, Window) {
    let at = rect_center(screen(desk, name));
    desk.point((at.x.into(), at.y.into()));
    let opened = desk.open();
    desk.glide();
    opened
}

/// [`opens`] a window that floats.
fn floats(desk: &mut Desk, name: &str) -> (usize, Window) {
    let (slot, window) = opens(desk, name);
    if !desk.state().window_floats(&window) {
        desk.focus(&window);
        desk.state().toggle_focused_window_float();
        desk.ask(&window, (300, 200));
        desk.draw(slot);
    }
    (slot, window)
}

fn fills(desk: &mut Desk, slot: usize, window: &Window, how: How, on: bool) {
    let top = &desk.windows[slot].2;
    match (how, on) {
        (Fullscreen, true) => top.set_fullscreen(None),
        (Fullscreen, false) => top.unset_fullscreen(),
        (Maximised, true) => top.set_maximized(),
        (Maximised, false) => top.unset_maximized(),
        (Compositor, _) => desk.state().set_compositor_fullscreen(window, on),
    }
    desk.pump();
    desk.draw(slot);
    settle(desk);
}

/// The user drops the window on the picture of workspace `target`, on the screen `name`.
pub(super) fn drops_on(desk: &mut Desk, window: &Window, target: usize, name: &str) {
    use crate::overview::{Dragged, OverviewDrag, OverviewHit};
    let (on, hit) = (screen(desk, name), OverviewHit::Thumb(target));
    let drag = OverviewDrag {
        what: Dragged::Window(window.clone()),
        press: (10.0, 10.0).into(),
        pos: (400.0, 90.0).into(),
        origin: on.loc,
        out_size: on.size,
        output: name.into(),
        started: true,
        hit,
    };
    desk.state().drop_in_overview(&drag, window, hit, name);
    desk.pump();
}

/// The middle of the group that `windows` are, which do not lie on each other.
fn middle(desk: &Desk, windows: &[&Window]) -> Point<i32, Logical> {
    let rects: Vec<Rect> = windows.iter().map(|w| rect(desk, w)).collect();
    for (i, a) in rects.iter().enumerate() {
        assert!(rects[..i].iter().all(|b| !a.overlaps(*b)), "{rects:?}");
    }
    let all = rects.into_iter().reduce(|a, b| a.merge(b)).unwrap();
    rect_center(all)
}

/// It is dragged to the top edge there, also out of its maximise on the old screen. The
/// pointer can be over that screen while most of the window is still on the old one.
#[test]
fn a_window_maximised_on_another_screen_goes_back_there() {
    let ways = [
        ("DP-1", "DP-2", 2000),
        ("DP-2", "DP-1", 700),
        ("DP-2", "DP-1", 1270),
    ];
    for mode in ["chill", "floating", "mixed"] {
        for ((from, to, x), first) in ways.map(|w| [(w, false), (w, true)]).concat() {
            let case = format!("{mode}, to {to}, at {x}, maximised before: {first}");
            let mut desk = two_sizes(mode);
            let (_, there) = floats(&mut desk, to);
            let (_, left) = floats(&mut desk, from);
            let (slot, window) = floats(&mut desk, from);
            let size = rect(&desk, &window).size;
            if first {
                fills(&mut desk, slot, &window, Maximised, true);
            }
            let y = screen(&desk, to).loc.y as f64;
            desk.drag(&window, (x as f64, y + 300.0));
            desk.pump();
            desk.draw(slot);
            desk.point((x as f64, y));
            desk.button(ButtonState::Released);
            desk.pump();
            desk.draw(slot);
            settle(&mut desk);
            let area = desk.state().maximize_area_for(to);
            assert_eq!(rect(&desk, &window), area, "{case}");

            fills(&mut desk, slot, &window, Maximised, false);
            assert_eq!(rect(&desk, &window).size, size, "{case}");
            if mode == "chill" {
                for (name, group) in [(to, &[&there, &window][..]), (from, &[&left][..])] {
                    let on = rect_center(screen(&desk, name));
                    assert_eq!(middle(&desk, group), on, "{case}, {name}");
                }
            } else if first {
                let now = rect(&desk, &window);
                assert!(area.contains_rect(now), "{case}: {now:?}");
            } else {
                let last = area.loc.x + area.size.w - size.w;
                let at = (x - 40).clamp(area.loc.x, last);
                assert_eq!(desk.at(&window), Some((at, area.loc.y).into()), "{case}");
            }
        }
    }
}

/// It covers that one, which has another size, and goes back to the same place there.
#[test]
fn a_window_that_fills_its_screen_fills_the_one_it_is_dropped_on() {
    let config = serde_json::json!({"maximize": "inPlace", "fullscreenToNewWorkspace": false});
    for mode in ["chill", "floating", "mixed", "tiled", "smeary"] {
        for how in [Maximised, Fullscreen, Compositor] {
            for (from, to) in [("DP-1", "DP-2"), ("DP-2", "DP-1")] {
                with_test_layout(config.clone(), || {
                    let case = format!("{mode}, {how:?}, to {to}");
                    let mut desk = two_sizes(mode);
                    let (slot, window) = opens(&mut desk, from);
                    let before = rect(&desk, &window);
                    let old = screen(&desk, from);
                    fills(&mut desk, slot, &window, how, true);
                    assert!(desk.state().move_window_to_screen(&window, to), "{case}");
                    settle(&mut desk);
                    let target = match how {
                        Maximised => desk.state().maximize_area_for(to),
                        _ => screen(&desk, to),
                    };
                    for drawn in [false, true] {
                        assert_eq!(desk.at(&window), Some(target.loc), "{case}, {drawn}");
                        let asked = desk.app.sizes[&slot];
                        assert_eq!(asked, target.size.into(), "{case}, {drawn}");
                        desk.draw(slot);
                        settle(&mut desk);
                    }

                    fills(&mut desk, slot, &window, how, false);
                    desk.glide();
                    let (now, new) = (rect(&desk, &window), screen(&desk, to));
                    assert!(new.contains_rect(now), "{case}: {now:?}");
                    match mode {
                        "floating" => {
                            assert_eq!(now.loc - new.loc, before.loc - old.loc, "{case}");
                            assert_eq!(now.size, before.size, "{case}");
                        }
                        "chill" => {
                            let middle = middle(&desk, &[&window]);
                            assert_eq!(middle, rect_center(new), "{case}");
                        }
                        _ => {}
                    }
                });
            }
        }
    }
}

/// It is larger than the screen it goes to: dropped at the top edge there, or moved while it
/// is maximised.
#[test]
fn a_window_that_is_too_large_for_its_new_screen_gets_smaller() {
    let config = serde_json::json!({"maximize": "inPlace"});
    for (mode, drag) in [
        ("chill", true),
        ("floating", true),
        ("chill", false),
        ("floating", false),
    ] {
        with_test_layout(config.clone(), || {
            let case = format!("{mode}, dragged: {drag}");
            let mut desk = two_sizes(mode);
            let (slot, window) = opens(&mut desk, "DP-2");
            desk.ask(&window, (1500, 900));
            desk.draw(slot);
            settle(&mut desk);
            assert_eq!(rect(&desk, &window).size, (1500, 900).into(), "{case}");
            if drag {
                desk.drag(&window, (700.0, 300.0));
                desk.pump();
                desk.point((700.0, 0.0));
                desk.button(ButtonState::Released);
                desk.pump();
            } else {
                fills(&mut desk, slot, &window, Maximised, true);
                assert!(
                    desk.state().move_window_to_screen(&window, "DP-1"),
                    "{case}"
                );
                desk.pump();
            }
            desk.draw(slot);
            settle(&mut desk);
            let area = desk.state().maximize_area_for("DP-1");
            assert_eq!(rect(&desk, &window), area, "{case}");
            fills(&mut desk, slot, &window, Maximised, false);
            let now = rect(&desk, &window);
            // Chill gives a window this large its margin at the top and left.
            let size = Rectangle::new(area.loc, now.size);
            assert!(area.contains_rect(size), "{case}: {now:?}");
            assert!(
                mode == "chill" || area.contains_rect(now),
                "{case}: {now:?}"
            );
        });
    }
}

/// Its lane had scrolled off the screen in the hidden workspace.
#[test]
fn a_window_scrolled_off_a_hidden_strip_can_be_seen_on_the_new_screen() {
    let mut desk = two_sizes("smeary");
    let (slot, window) = opens(&mut desk, "DP-1");
    let others = [
        opens(&mut desk, "DP-1"),
        opens(&mut desk, "DP-1"),
        opens(&mut desk, "DP-1"),
    ];
    assert!(rect(&desk, &window).loc.y < 0, "{others:?}");
    let state = desk.state();
    state.activate_workspace(1);
    state.set_workspace_layout(1, LayoutKind::Floating);
    desk.pump();
    assert!(desk.state().move_window_to_screen(&window, "DP-2"));
    desk.ask(&window, (300, 200));
    desk.draw(slot);
    settle(&mut desk);
    let now = rect(&desk, &window);
    assert!(screen(&desk, "DP-2").contains_rect(now), "{now:?}");
}

/// Something arranges the screens while the window is in the user's hand over the other one.
/// The group it was taken from closes the gap after the drop.
#[test]
fn a_group_closes_the_gap_of_a_window_that_left_in_a_long_drag() {
    for (from, to, x) in [("DP-1", "DP-2", 2000.0), ("DP-2", "DP-1", 700.0)] {
        for first in [false, true] {
            let mut desk = two_sizes("chill");
            let windows = [0; 3].map(|_| opens(&mut desk, from));
            settle(&mut desk);
            let mut order = windows.clone();
            order.sort_by_key(|(_, w)| rect(&desk, w).loc.x);
            let [left, (slot, window), right] = order;
            if first {
                with_test_layout(serde_json::json!({"maximize": "inPlace"}), || {
                    fills(&mut desk, slot, &window, Maximised, true)
                });
            }
            desk.drag(&window, (x, 400.0));
            desk.pump();
            desk.draw(slot);
            settle(&mut desk);
            settle(&mut desk);
            desk.button(ButtonState::Released);
            desk.pump();
            desk.draw(slot);
            settle(&mut desk);
            settle(&mut desk);
            let on = rect_center(screen(&desk, from));
            let case = format!("from {from}, maximised before: {first}");
            assert_eq!(desk.screen(&window).as_deref(), Some(to), "{case}");
            assert_eq!(middle(&desk, &[&left.1, &right.1]), on, "{case}");
            let gap = rect(&desk, &right.1).loc.x - rect(&desk, &left.1).loc.x;
            assert!(gap < 300 + 100, "{case}: {gap}");
        }
    }
}

/// It is maximised, and then fullscreen. On the way back it is each of them on the new screen, and
/// when the user takes it back to the first one everything is as it was.
#[test]
fn a_window_goes_to_another_screen_and_back() {
    let config = serde_json::json!({"maximize": "inPlace", "fullscreenToNewWorkspace": false});
    for (mode, back) in ["chill", "floating", "mixed", "tiled", "smeary"]
        .map(|m| [(m, false), (m, true)])
        .concat()
    {
        with_test_layout(config.clone(), || {
            let mut desk = two_sizes(mode);
            let (slot, window) = opens(&mut desk, "DP-1");
            let before = rect(&desk, &window);
            fills(&mut desk, slot, &window, Maximised, true);
            fills(&mut desk, slot, &window, Fullscreen, true);
            let mut on = "DP-1";
            for to in ["DP-2", "DP-1"].into_iter().take(1 + usize::from(back)) {
                assert!(desk.state().move_window_to_screen(&window, to), "{mode}");
                settle(&mut desk);
                desk.draw(slot);
                settle(&mut desk);
                assert_eq!(rect(&desk, &window), screen(&desk, to), "{mode}");
                on = to;
            }
            fills(&mut desk, slot, &window, Fullscreen, false);
            let area = desk.state().maximize_area_for(on);
            assert_eq!(rect(&desk, &window), area, "{mode}, {on}");
            fills(&mut desk, slot, &window, Maximised, false);
            desk.glide();
            let now = rect(&desk, &window);
            assert!(
                screen(&desk, on).contains_rect(now),
                "{mode}, {on}: {now:?}"
            );
            if back {
                assert_eq!(now, before, "{mode}");
            }
        });
    }
}

/// The user dragged it so far down that its middle is on no screen, and drops it at the top edge
/// of the other one.
#[test]
fn a_window_that_was_half_below_its_screen_stays_on_the_other_one() {
    let mut desk = two_sizes("floating");
    let (slot, window) = opens(&mut desk, "DP-2");
    let state = desk.state();
    state.space.map_element(window.clone(), (1800, 905), false);
    desk.drag(&window, (700.0, 300.0));
    desk.pump();
    desk.point((700.0, 0.0));
    desk.button(ButtonState::Released);
    desk.pump();
    desk.draw(slot);
    settle(&mut desk);
    let area = desk.state().maximize_area_for("DP-1");
    assert_eq!(rect(&desk, &window), area);
    fills(&mut desk, slot, &window, Maximised, false);
    let now = rect(&desk, &window);
    assert!(area.contains_rect(now), "{now:?}");
}

/// The user drops it on the picture of a workspace, on the other screen. Its old workspace is
/// empty then and goes, so the one it is dropped on has another number afterwards.
#[test]
fn a_window_dropped_on_a_workspace_of_another_screen_goes_there() {
    for mode in ["chill", "floating", "mixed", "tiled", "smeary"] {
        let mut desk = two_sizes(mode);
        let (slot, window) = opens(&mut desk, "DP-1");
        desk.state().activate_workspace(1);
        desk.pump();
        let (_, there) = opens(&mut desk, "DP-1");
        drops_on(&mut desk, &window, 1, "DP-2");
        let state = desk.state();
        assert_eq!(state.active_workspace, 0, "{mode}: the first one has gone");
        assert_eq!(state.workspaces.len(), 2, "{mode}");
        desk.pump();
        desk.draw(slot);
        settle(&mut desk);
        assert!(desk.at(&there).is_some(), "{mode}");
        assert_eq!(desk.screen(&window).as_deref(), Some("DP-2"), "{mode}");
    }
}

/// Its workspace is open or hidden, and the screen it goes to has workspaces or none. It stays
/// there.
#[test]
fn a_window_leaves_the_workspace_it_has_to_itself_for_another_screen() {
    for (mode, only_main) in ["chill", "floating", "mixed", "tiled", "smeary"]
        .map(|m| [(m, true), (m, false)])
        .concat()
    {
        let config = serde_json::json!({
            "maximize": "ownWorkspace",
            "workspacesOnlyOnPrimary": only_main,
        });
        for (how, open) in [Maximised, Fullscreen, Compositor]
            .map(|h| [(h, true), (h, false)])
            .concat()
        {
            with_test_layout(config.clone(), || {
                let case = format!("{mode}, {how:?}, open {open}, only main {only_main}");
                let mut desk = two_sizes(mode);
                let (_, other) = opens(&mut desk, "DP-1");
                let (slot, window) = opens(&mut desk, "DP-1");
                fills(&mut desk, slot, &window, how, true);
                assert!(desk.state().workspaces[1].fullscreen_home, "{case}");
                if !open {
                    desk.state().activate_workspace(0);
                    desk.pump();
                }
                assert!(
                    desk.state().move_window_to_screen(&window, "DP-2"),
                    "{case}"
                );
                settle(&mut desk);
                desk.state().ensure_workspace_invariant();
                if !open {
                    // Nothing takes it back to where it was before.
                    assert!(desk.state().fullscreen_origins.is_empty(), "{case}");
                }
                desk.draw(slot);
                settle(&mut desk);
                let target = match how {
                    Maximised => desk.state().maximize_area_for("DP-2"),
                    _ => screen(&desk, "DP-2"),
                };
                assert_eq!(rect(&desk, &window), target, "{case}");

                fills(&mut desk, slot, &window, how, false);
                desk.glide();
                desk.state().activate_workspace(0);
                desk.pump();
                assert!(desk.at(&other).is_some(), "{case}");
                let now = rect(&desk, &window);
                assert!(screen(&desk, "DP-2").contains_rect(now), "{case}: {now:?}");
                assert!(now.size.w < target.size.w, "{case}: {now:?}");
                if mode == "chill" {
                    let on = rect_center(screen(&desk, "DP-2"));
                    assert_eq!(middle(&desk, &[&window]), on, "{case}");
                }
                let homes = desk
                    .state()
                    .workspaces
                    .iter()
                    .filter(|ws| ws.fullscreen_home);
                assert_eq!(homes.count(), 0, "{case}");
            });
        }
    }
}

/// Two windows have a workspace to themselves. One is dragged out of its hidden one to the other
/// screen, while the workspace of the other window is open. That one is still a workspace of
/// its own.
#[test]
fn a_window_that_leaves_its_workspace_does_not_take_that_of_another_one() {
    let config = serde_json::json!({"maximize": "ownWorkspace", "workspacesOnlyOnPrimary": true});
    for (mode, first) in ["chill", "floating", "mixed", "tiled", "smeary"]
        .map(|m| [(m, true), (m, false)])
        .concat()
    {
        with_test_layout(config.clone(), || {
            let case = format!("{mode}, the one maximised first goes: {first}");
            let mut desk = two_sizes(mode);
            let (_, other) = opens(&mut desk, "DP-1");
            let mut windows = [0; 2].map(|_| opens(&mut desk, "DP-1"));
            for (slot, window) in &windows {
                fills(&mut desk, *slot, window, Maximised, true);
                desk.state().activate_workspace(0);
                desk.pump();
            }
            if !first {
                windows.reverse();
            }
            let [(_, goes), (slot, stays)] = windows;
            let home = |desk: &Desk, window: &Window| {
                let state = &desk.data.state;
                state.workspaces.iter().position(|ws| {
                    ws.fullscreen_home && ws.stashed.iter().any(|(w, _)| w == window)
                })
            };
            let (from, open) = (home(&desk, &goes).unwrap(), home(&desk, &stays).unwrap());
            let from = desk.state().workspaces[from].stable_id;
            desk.state().activate_workspace(open as u32);
            desk.pump();
            assert!(desk.state().move_window_to_screen(&goes, "DP-2"), "{case}");
            assert!(desk.state().workspaces[open].fullscreen_home, "{case}");
            settle(&mut desk);
            desk.state().ensure_workspace_invariant();
            let all = &desk.state().workspaces;
            assert!(!all.iter().any(|ws| ws.stable_id == from), "{case}");

            // It goes fullscreen where it is, and back to the workspace that it came from.
            let count = desk.state().workspaces.len();
            fills(&mut desk, slot, &stays, Fullscreen, true);
            assert_eq!(desk.state().workspaces.len(), count, "{case}");
            fills(&mut desk, slot, &stays, Fullscreen, false);
            fills(&mut desk, slot, &stays, Maximised, false);
            assert_eq!(desk.state().active_workspace, 0, "{case}");
            assert!(desk.at(&other).is_some(), "{case}");
            assert!(desk.at(&stays).is_some(), "{case}");
            assert_eq!(desk.screen(&goes).as_deref(), Some("DP-2"), "{case}");
        });
    }
}

/// It closes or is minimised while the user drags its picture in the overview.
#[test]
fn a_window_that_has_gone_does_not_come_back_on_another_screen() {
    for mode in ["chill", "floating", "mixed", "tiled", "smeary"] {
        for minimised in [true, false] {
            let mut desk = two_sizes(mode);
            let (slot, window) = opens(&mut desk, "DP-1");
            if minimised {
                assert!(desk.state().minimize_window(&window), "{mode}");
            } else {
                desk.windows[slot].2.destroy();
                desk.windows[slot].1.destroy();
            }
            desk.pump();
            assert!(
                !desk.state().move_window_to_screen(&window, "DP-2"),
                "{mode}"
            );
            settle(&mut desk);
            assert_eq!(desk.at(&window), None, "{mode}, minimised: {minimised}");
        }
    }
}

/// It is taken out of its maximise and dropped on the same screen before its app has drawn the
/// small size.
#[test]
fn a_window_dragged_out_of_its_maximise_joins_the_group_when_it_has_its_size() {
    with_test_layout(serde_json::json!({"maximize": "inPlace"}), || {
        let mut desk = two_sizes("chill");
        let windows = [0; 3].map(|_| opens(&mut desk, "DP-1"));
        settle(&mut desk);
        let (slot, window) = &windows[1];
        fills(&mut desk, *slot, window, Maximised, true);
        desk.drag(window, (600.0, 400.0));
        desk.button(ButtonState::Released);
        desk.pump();
        desk.draw(*slot);
        settle(&mut desk);
        desk.glide();
        let on = rect_center(screen(&desk, "DP-1"));
        let group = windows.each_ref().map(|(_, w)| w);
        assert_eq!(middle(&desk, &group), on);
    });
}

/// It has a snap on its old screen, and may be fullscreen when the user moves it.
#[test]
fn a_snapped_window_joins_the_group_on_another_screen() {
    use crate::snap::SnapZone;
    let config = serde_json::json!({"fullscreenToNewWorkspace": false});
    for how in [None, Some(Fullscreen), Some(Compositor)] {
        with_test_layout(config.clone(), || {
            let mut desk = two_sizes("chill");
            let (_, there) = opens(&mut desk, "DP-2");
            let (slot, window) = opens(&mut desk, "DP-1");
            assert!(desk.state().snap_to_zone(&window, SnapZone::Left));
            desk.pump();
            desk.draw(slot);
            settle(&mut desk);
            assert!(rect(&desk, &window).size.h > 700, "snapped");
            if let Some(how) = how {
                fills(&mut desk, slot, &window, how, true);
            }
            assert!(desk.state().move_window_to_screen(&window, "DP-2"));
            settle(&mut desk);
            desk.draw(slot);
            if let Some(how) = how {
                fills(&mut desk, slot, &window, how, false);
            }
            settle(&mut desk);
            desk.glide();
            let on = rect_center(screen(&desk, "DP-2"));
            assert_eq!(middle(&desk, &[&there, &window]), on, "{how:?}");
        });
    }
}

/// The user drags it out of the picture of a hidden workspace.
#[test]
fn a_window_of_a_hidden_workspace_lives_where_it_is_dropped() {
    let modes = [
        "chill",
        "floating",
        "mixed",
        "mixed float",
        "tiled",
        "smeary",
    ];
    for (mode, only_main) in modes.map(|m| [(m, true), (m, false)]).concat() {
        with_test_layout(
            serde_json::json!({"workspacesOnlyOnPrimary": only_main}),
            || {
                let case = format!("{mode}, workspaces only on the main screen: {only_main}");
                let (mode, float) = match mode.strip_suffix(" float") {
                    Some(mode) => (mode, true),
                    None => (mode, false),
                };
                let mut desk = two_sizes(mode);
                let (_, stays) = opens(&mut desk, "DP-1");
                let alone = rect(&desk, &stays);
                let (slot, window) = match float {
                    true => floats(&mut desk, "DP-1"),
                    false => opens(&mut desk, "DP-1"),
                };
                let state = desk.state();
                state.activate_workspace(1);
                state.set_workspace_layout(1, LayoutKind::from_mode(mode).unwrap());
                desk.pump();
                let hidden = |desk: &Desk, window: &Window| {
                    let mut all = desk.data.state.workspaces.iter().flat_map(|ws| &ws.stashed);
                    all.any(|(w, _)| w == window)
                };
                assert!(hidden(&desk, &window), "{case}");
                assert!(
                    !desk.state().move_window_to_screen(&window, "DP-1"),
                    "{case}"
                );
                assert!(hidden(&desk, &window), "{case}");

                assert!(
                    desk.state().move_window_to_screen(&window, "DP-2"),
                    "{case}"
                );
                settle(&mut desk);
                desk.draw(slot);
                if mode == "mixed" && !only_main {
                    assert_eq!(desk.state().window_floats(&window), float, "{case}");
                }
                settle(&mut desk);
                desk.glide();
                let now = rect(&desk, &window);
                assert!(screen(&desk, "DP-2").contains_rect(now), "{case}: {now:?}");
                assert!(!hidden(&desk, &window), "{case}");
                assert_eq!(
                    desk.state().window_floats(&window),
                    float || mode == "chill" || mode == "floating",
                    "{case}"
                );

                // Its old workspace has nothing of it left.
                desk.state().activate_workspace(0);
                desk.pump();
                desk.draw(0);
                settle(&mut desk);
                desk.glide();
                assert_eq!(rect(&desk, &stays), alone, "{case}");
                assert_eq!(hidden(&desk, &window), !only_main, "{case}");
                desk.state().activate_workspace(1);
                desk.pump();
                settle(&mut desk);
                assert_eq!(rect(&desk, &window), now, "{case}");
            },
        );
    }
}

/// The monitor of a window sleeps, and the user drops it on a third one. It stays there when
/// its old one is back.
#[test]
fn a_window_stays_on_the_screen_that_the_user_chose() {
    use crate::screenfit::desk::{plug, DP3_ID};
    use smithay::utils::Transform;
    for mode in ["chill", "floating", "mixed", "tiled", "smeary"] {
        let mut desk = Desk::new(mode);
        let (size, scale) = ((1280, 800), smithay::output::Scale::Integer(1));
        plug(
            desk.state(),
            "DP-3",
            DP3_ID,
            size,
            Transform::Normal,
            scale,
            (2560, 0),
        );
        settle(&mut desk);
        let (slot, window) = opens(&mut desk, "DP-2");
        let gone = desk.screen_goes("DP-2", Some("DP-1"));
        let on = desk.screen(&window).unwrap();
        let other = if on == "DP-1" { "DP-3" } else { "DP-1" };
        assert!(desk.state().move_window_to_screen(&window, other), "{mode}");
        settle(&mut desk);
        desk.draw(slot);
        settle(&mut desk);
        let state = desk.state();
        state.space.map_output(&gone, gone.current_location());
        state.return_away();
        settle(&mut desk);
        assert_eq!(
            desk.screen(&window).as_deref(),
            Some(other),
            "{mode}, was on {on}"
        );
    }
}

/// Each screen has a group in Chill. A window goes from its own open workspace to the other
/// screen and ends filling it there: it joins the group on that one, whichever is larger.
#[test]
fn a_window_from_its_own_workspace_joins_the_group_on_either_screen() {
    let config = serde_json::json!({"maximize": "ownWorkspace", "workspacesOnlyOnPrimary": false});
    for how in [Maximised, Fullscreen, Compositor] {
        for ((from, to), same) in [("DP-1", "DP-2"), ("DP-2", "DP-1")]
            .map(|way| [(way, true), (way, false)])
            .concat()
        {
            with_test_layout(config.clone(), || {
                let case = format!("{how:?}, {from} to {to}, same size {same}");
                let mut desk = match same {
                    true => Desk::new("chill"),
                    false => two_sizes("chill"),
                };
                let (_, there) = opens(&mut desk, to);
                let (slot, window) = opens(&mut desk, from);
                fills(&mut desk, slot, &window, how, true);
                assert!(desk.state().workspaces[1].fullscreen_home, "{case}");
                assert!(desk.state().move_window_to_screen(&window, to), "{case}");
                settle(&mut desk);
                desk.draw(slot);
                settle(&mut desk);
                fills(&mut desk, slot, &window, how, false);
                desk.glide();
                assert_eq!(desk.state().active_workspace, 0, "{case}");
                let on = rect_center(screen(&desk, to));
                assert_eq!(middle(&desk, &[&there, &window]), on, "{case}");
            });
        }
    }
}

/// A window in a half of the screen is maximised, on a workspace of its own, and ends that. It
/// did not change its screen, so it goes back to its half.
#[test]
fn a_window_from_a_half_goes_back_to_it() {
    use crate::snap::SnapZone;
    let config = serde_json::json!({"maximize": "ownWorkspace"});
    for (mode, zone) in [("chill", SnapZone::Right), ("floating", SnapZone::Right)] {
        with_test_layout(config.clone(), || {
            let mut desk = Desk::new(mode);
            let _there = opens(&mut desk, "DP-2");
            let (slot, window) = opens(&mut desk, "DP-1");
            assert!(desk.state().snap_to_zone(&window, zone));
            desk.pump();
            desk.draw(slot);
            settle(&mut desk);
            let half = rect(&desk, &window);
            fills(&mut desk, slot, &window, Maximised, true);
            assert_ne!(rect(&desk, &window), half, "{mode}");
            fills(&mut desk, slot, &window, Maximised, false);
            desk.glide();
            assert_eq!(rect(&desk, &window), half, "{mode}");
        });
    }
}

/// The user drops a window that has a workspace to itself on another one, on the same or the
/// other screen. When it ends filling the screen it stays there.
#[test]
fn a_window_stays_on_the_workspace_that_the_user_chose() {
    let config = serde_json::json!({"maximize": "ownWorkspace", "workspacesOnlyOnPrimary": false});
    for mode in ["chill", "floating", "mixed", "tiled", "smeary"] {
        for (how, to) in [Maximised, Fullscreen, Compositor]
            .map(|how| [(how, "DP-1"), (how, "DP-2")])
            .concat()
        {
            with_test_layout(config.clone(), || {
                let case = format!("{mode}, {how:?}, to {to}");
                let mut desk = two_sizes(mode);
                let _first = opens(&mut desk, "DP-1");
                let (slot, window) = opens(&mut desk, "DP-1");
                desk.state().activate_workspace(1);
                desk.state()
                    .set_workspace_layout(1, LayoutKind::from_mode(mode).unwrap());
                let (_, there) = opens(&mut desk, to);
                desk.state().activate_workspace(0);
                desk.pump();
                fills(&mut desk, slot, &window, how, true);
                assert_eq!(desk.state().active_workspace, 1, "{case}");
                let chosen = desk.state().workspaces[2].stable_id;
                drops_on(&mut desk, &window, 2, to);
                // The one it had to itself is gone.
                let state = desk.state();
                assert!(
                    !state.workspaces.iter().any(|ws| ws.fullscreen_home),
                    "{case}"
                );
                assert!(state.fullscreen_origins.is_empty(), "{case}");
                assert!(state.home_spots.is_empty(), "{case}");
                let number = |desk: &mut Desk| {
                    let all = &desk.state().workspaces;
                    all.iter().position(|ws| ws.stable_id == chosen).unwrap()
                };
                let at = number(&mut desk) as u32;
                desk.state().activate_workspace(at);
                desk.pump();
                desk.draw(slot);
                settle(&mut desk);
                let full = match how {
                    Maximised => desk.state().maximize_area_for(to),
                    _ => screen(&desk, to),
                };
                // The other window is a tile, and a tile next to it is not maximised.
                let tile = how == Maximised && !matches!(mode, "chill" | "floating");
                assert_eq!(rect(&desk, &window) == full, !tile, "{case}");
                fills(&mut desk, slot, &window, how, false);
                desk.glide();
                let at = number(&mut desk);
                assert_eq!(desk.state().active_workspace, at, "{case}");
                assert!(desk.at(&there).is_some(), "{case}");
                assert_eq!(desk.screen(&window).as_deref(), Some(to), "{case}");
                assert_ne!(rect(&desk, &window), full, "{case}");
            });
        }
    }
}

/// A window goes to a hidden workspace on a smaller screen, and its app takes note of the size
/// for that long before it draws. It joins the group there. `how`: it filled its screen until
/// just before that, just after that, or until the workspace was open.
#[test]
fn an_app_draws_long_after_its_window_went_to_another_screen() {
    let config = serde_json::json!({"maximize": "inPlace", "fullscreenToNewWorkspace": false,
        "workspacesOnlyOnPrimary": false});
    let ways = [None, Some(Maximised), Some(Fullscreen), Some(Compositor)];
    let ends = ["before the drop", "after the drop", "open"];
    for (how, end) in ways.map(|how| ends.map(|end| (how, end))).concat() {
        with_test_layout(config.clone(), || {
            let case = format!("{how:?}, {end}");
            let mut desk = two_sizes("chill");
            let wide = smithay::output::Mode {
                size: (3400, 600).into(),
                refresh: 60_000,
            };
            desk.side.change_current_state(Some(wide), None, None, None);
            smithay::desktop::layer_map_for_output(&desk.side).arrange();
            settle(&mut desk);
            let (_, there) = opens(&mut desk, "DP-1");
            desk.state().activate_workspace(1);
            desk.pump();
            let row: Vec<_> = (0..3).map(|_| opens(&mut desk, "DP-2")).collect();
            let (slot, window) = row[2].clone();
            let own = rect(&desk, &window).size;
            match how {
                Some(how) => fills(&mut desk, slot, &window, how, true),
                None => {
                    desk.ask(&window, (3000, 500));
                    desk.draw(slot);
                    settle(&mut desk);
                }
            }
            if end != ends[0] {
                drops_on(&mut desk, &window, 0, "DP-1");
            }
            if end == ends[2] {
                desk.state().activate_workspace(0);
                settle(&mut desk);
            }
            let top = &desk.windows[slot].2;
            match how {
                Some(Fullscreen) => top.unset_fullscreen(),
                Some(Maximised) => top.unset_maximized(),
                Some(Compositor) => desk.state().set_compositor_fullscreen(&window, false),
                None => {}
            }
            desk.pump();
            desk.windows[slot].0.commit();
            desk.pump();
            if end == ends[0] {
                drops_on(&mut desk, &window, 0, "DP-1");
                desk.windows[slot].0.commit();
                desk.pump();
            }
            desk.state().activate_workspace(0);
            settle(&mut desk);
            desk.draw(slot);
            settle(&mut desk);
            desk.glide();
            assert_eq!(desk.screen(&window).as_deref(), Some("DP-1"), "{case}");
            if how.is_some() {
                assert_eq!(rect(&desk, &window).size, own, "{case}");
                let on = rect_center(screen(&desk, "DP-1"));
                assert_eq!(middle(&desk, &[&there, &window]), on, "{case}");
            } else {
                // As large as there is room.
                let size = rect(&desk, &window).size;
                assert_eq!(size, (1280, 500).into(), "{case}");
            }
        });
    }
}

/// An app draws a smaller window than it was asked for. The user drops that on a hidden
/// workspace on a smaller screen, where it fits as it is. The size from long ago does not count.
/// `hidden`: the app drew that while the window was hidden.
#[test]
fn an_app_that_chose_its_own_size_keeps_it_on_another_screen() {
    let config = serde_json::json!({"workspacesOnlyOnPrimary": false});
    // With the size it was asked for, its middle would be on the other screen, or it would be
    // too large for the new one.
    let sizes = [(2, (1000, 700)), (0, (1500, 900))];
    for (at, asked, hidden) in sizes
        .map(|(at, by)| [(at, by, false), (at, by, true)])
        .concat()
    {
        with_test_layout(config.clone(), || {
            let mut desk = two_sizes("chill");
            let (_, there) = opens(&mut desk, "DP-1");
            desk.state().activate_workspace(1);
            desk.pump();
            let mut row: Vec<_> = (0..3).map(|_| opens(&mut desk, "DP-2")).collect();
            row.sort_by_key(|(_, w)| rect(&desk, w).loc.x);
            let (slot, window) = row[at].clone();
            desk.ask(&window, asked);
            desk.draw_as(slot, (300, 200));
            settle(&mut desk);
            let mut size = (300, 200);
            if hidden {
                size = (320, 220);
                desk.state().activate_workspace(2);
                desk.pump();
                desk.draw_as(slot, size);
            }
            drops_on(&mut desk, &window, 0, "DP-1");
            desk.state().activate_workspace(0);
            settle(&mut desk);
            desk.glide();
            let case = format!("{asked:?}, hidden {hidden}");
            assert_eq!(desk.screen(&window).as_deref(), Some("DP-1"), "{case}");
            assert_eq!(rect(&desk, &window).size, size.into(), "{case}");
            assert_eq!(
                desk.app.sizes[&slot], asked,
                "it was asked for another size"
            );
            let on = rect_center(screen(&desk, "DP-1"));
            assert_eq!(middle(&desk, &[&there, &window]), on, "{case}");
        });
    }
}

/// A window has a workspace to itself, which is hidden. The user drops it on the picture of that
/// one on the other screen. When it ends filling the screen it goes back to its old workspace
/// and joins the group there.
#[test]
fn a_window_changes_the_screen_of_its_own_workspace() {
    let config = serde_json::json!({"maximize": "ownWorkspace", "workspacesOnlyOnPrimary": false,
        "outputs": {"DP-2": "floating"}});
    for how in [Maximised, Fullscreen, Compositor] {
        with_test_layout(config.clone(), || {
            let case = format!("{how:?}");
            let mut desk = two_sizes("chill");
            let (_, there) = opens(&mut desk, "DP-1");
            let (slot, window) = opens(&mut desk, "DP-2");
            fills(&mut desk, slot, &window, how, true);
            assert!(desk.state().workspaces[1].fullscreen_home, "{case}");
            desk.state().activate_workspace(2);
            desk.pump();
            drops_on(&mut desk, &window, 1, "DP-1");
            desk.state().activate_workspace(1);
            settle(&mut desk);
            desk.draw(slot);
            settle(&mut desk);
            fills(&mut desk, slot, &window, how, false);
            desk.glide();
            assert_eq!(desk.state().active_workspace, 0, "{case}");
            let on = rect_center(screen(&desk, "DP-1"));
            assert_eq!(middle(&desk, &[&there, &window]), on, "{case}");
        });
    }
}

/// Another program sends the window to a workspace that is not there, or to the one it is on
/// while it is minimised. It still goes back to the workspace from before it filled the screen.
#[test]
fn a_window_that_does_not_move_keeps_its_way_back() {
    for minimised in [false, true] {
        let mut desk = Desk::new("chill");
        let _there = opens(&mut desk, "DP-1");
        let (slot, window) = opens(&mut desk, "DP-1");
        fills(&mut desk, slot, &window, Fullscreen, true);
        let id = window_state(&window).unwrap().id;
        assert!(desk.state().workspaces[1].fullscreen_home);
        if minimised {
            assert!(desk.state().minimize_window(&window));
            desk.state().move_window_to_workspace(&window, 1);
        } else {
            desk.state().move_window_to_workspace(&window, 99);
        }
        let origins = &desk.state().fullscreen_origins;
        assert!(origins.contains_key(&id), "minimised {minimised}");
    }
}

/// A maximised window goes from one hidden workspace to another one and to the other screen.
/// The open workspace has tiles there, and nothing changes in it.
#[test]
fn a_window_does_not_pass_through_the_open_workspace() {
    let config = serde_json::json!({"maximize": "inPlace", "workspacesOnlyOnPrimary": false});
    with_test_layout(config, || {
        let mut desk = two_sizes("floating");
        let (slot, window) = opens(&mut desk, "DP-1");
        fills(&mut desk, slot, &window, Maximised, true);
        for (i, mode) in [(1, "floating"), (2, "tiled")] {
            desk.state().activate_workspace(i);
            let kind = LayoutKind::from_mode(mode).unwrap();
            desk.state().set_workspace_layout(i as usize, kind);
            desk.pump();
            let (other, open) = opens(&mut desk, "DP-2");
            fills(&mut desk, other, &open, Maximised, true);
        }
        let before: Vec<_> = desk.state().space.elements().cloned().collect();
        let before: Vec<_> = before.iter().map(|w| (w.clone(), rect(&desk, w))).collect();
        let full = desk.state().maximize_area_for("DP-2");
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].1, full);
        drops_on(&mut desk, &window, 1, "DP-2");
        settle(&mut desk);
        assert_eq!(rect(&desk, &before[0].0), full);
        assert!(crate::layout::premaximize_geometry(&before[0].0).is_some());
        let on = desk.state().workspace_of(&window).unwrap();
        desk.state().activate_workspace(on as u32);
        desk.pump();
        desk.draw(slot);
        settle(&mut desk);
        assert_eq!(rect(&desk, &window), full);
    });
}

/// The app maximises its window while the user drags it, and draws that before or after the
/// drop. When that ends the window goes back to its place in the group.
#[test]
fn a_window_maximised_during_a_drag_keeps_its_place_in_the_group() {
    with_test_layout(serde_json::json!({"maximize": "inPlace"}), || {
        for (i, early) in [0, 1, 2].map(|i| [(i, true), (i, false)]).concat() {
            let case = format!("window {i}, draws early {early}");
            let mut desk = Desk::new("chill");
            let all = [0; 3].map(|_| opens(&mut desk, "DP-1"));
            desk.glide();
            let places = |desk: &Desk| all.each_ref().map(|(_, w)| rect(desk, w));
            let before = places(&desk);
            let (slot, window) = &all[i];
            let at = before[i].loc + Point::from((40, 40));
            desk.drag(window, (at.x.into(), at.y.into()));
            desk.windows[*slot].2.set_maximized();
            desk.pump();
            if early {
                desk.draw(*slot);
            }
            desk.button(ButtonState::Released);
            desk.pump();
            desk.draw(*slot);
            settle(&mut desk);
            let full = desk.state().maximize_area_for("DP-1");
            assert_eq!(rect(&desk, window), full, "{case}");
            fills(&mut desk, *slot, window, Maximised, false);
            desk.glide();
            assert_eq!(places(&desk), before, "{case}");
        }
    });
}

/// A monitor goes, and the next screen is so much smaller that the middle of a tile lies
/// outside of it. The tiles still become tiles there.
#[test]
fn large_tiles_find_their_place_on_a_much_smaller_screen() {
    for (mode, side_kind) in ["mixed", "tiled", "smeary"]
        .into_iter()
        .flat_map(|mode| [mode, "floating", "chill"].map(|kind| (mode, kind)))
    {
        // The screen that stays has its own layout until it is the main one.
        with_test_layout(serde_json::json!({"outputs": {"DP-2": side_kind}}), || {
            let case = format!("{mode}, {side_kind} before");
            let mut desk = Desk::new(mode);
            let side = desk.side.clone();
            let scale = smithay::output::Scale::Integer(3);
            side.change_current_state(None, None, Some(scale), None);
            smithay::desktop::layer_map_for_output(&side).arrange();
            let windows = [desk.open(), desk.open()];
            for (slot, _) in &windows {
                desk.draw(*slot);
            }
            desk.screen_goes("DP-1", Some("DP-2"));
            settle(&mut desk);
            for (slot, _) in &windows {
                desk.draw(*slot);
            }
            for (_, window) in &windows {
                let id = window_state(window).unwrap().id;
                let layout = desk.state().workspaces[0].layout("DP-2").unwrap();
                assert!(layout.tracks(id) && !layout.floats(id), "{case}");
                let room = desk.state().space.output_geometry(&side).unwrap();
                assert!(window.geometry().size.h <= room.size.h, "{case}");
            }
        });
    }
}

/// A monitor goes, and one of its two windows is fullscreen. That one is still in front of the
/// other on the next screen, whether the middle of the windows lies on it or not.
#[test]
fn a_fullscreen_window_stays_in_front_when_its_monitor_goes() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false, "maximize": "inPlace"});
    crate::state::with_test_layout(config, || {
        for (mode, scale) in ["mixed", "tiled", "smeary", "chill", "floating"]
            .into_iter()
            .flat_map(|mode| [(mode, 1), (mode, 3)])
        {
            let mut desk = Desk::new(mode);
            let side = desk.side.clone();
            let scale_of = smithay::output::Scale::Integer(scale);
            side.change_current_state(None, None, Some(scale_of), None);
            smithay::desktop::layer_map_for_output(&side).arrange();
            let windows = [desk.open(), desk.open()];
            for (slot, _) in &windows {
                desk.draw(*slot);
            }
            desk.windows[windows[1].0].2.set_fullscreen(None);
            desk.pump();
            desk.draw(windows[1].0);
            desk.screen_goes("DP-1", Some("DP-2"));
            desk.state().arrange_all();
            for _ in 0..2 {
                let top = desk.state().space.elements().last().cloned();
                assert_eq!(top.as_ref(), Some(&windows[1].1), "{mode}, scale {scale}");
                desk.pump();
                for (slot, _) in &windows {
                    desk.draw(*slot);
                }
            }
        }
    });
}

/// A narrow monitor goes, and a maximised float on it fills the next screen, which is wider
/// and not as high.
#[test]
fn a_maximised_float_fills_the_next_screen_when_its_monitor_goes() {
    // The next screen can have a layout of its own until it is the main one.
    for config in [
        serde_json::json!({"maximize": "inPlace"}),
        serde_json::json!({
            "maximize": "inPlace", "maximizeGap": true, "outputs": {"DP-2": "floating"},
        }),
    ] {
        crate::state::with_test_layout(config, || {
            for (mode, scale) in ["mixed", "smeary", "chill", "floating"]
                .into_iter()
                .flat_map(|mode| [(mode, 1.5), (mode, 3.0)])
            {
                let mut desk = Desk::new(mode);
                let narrow = smithay::output::Mode {
                    size: (300, 800).into(),
                    refresh: 60_000,
                };
                let first = desk.state().space.outputs().next().unwrap().clone();
                first.change_current_state(Some(narrow), None, None, None);
                let side = desk.side.clone();
                let scale_of = smithay::output::Scale::Fractional(scale);
                side.change_current_state(None, None, Some(scale_of), None);
                for screen in [&first, &side] {
                    smithay::desktop::layer_map_for_output(screen).arrange();
                }
                let (slot, window) = desk.open();
                desk.draw(slot);
                desk.focus(&window);
                if !desk.state().window_floats(&window) {
                    desk.state().toggle_focused_window_float();
                }
                desk.windows[slot].2.set_maximized();
                desk.pump();
                desk.draw(slot);
                desk.screen_goes("DP-1", Some("DP-2"));
                desk.draw(slot);
                let room = desk.state().maximize_area_for("DP-2");
                assert_eq!(desk.at(&window), Some(room.loc), "{mode}, scale {scale}");
                assert_eq!(window.geometry().size, room.size, "{mode}, scale {scale}");
            }
        });
    }
}

/// The monitor that goes tiles its windows, and the next screen does not. A maximised window
/// fills that one too.
#[test]
fn a_maximised_window_fills_a_screen_with_another_layout() {
    for (mode, kind) in ["chill", "floating", "mixed", "smeary"]
        .into_iter()
        .flat_map(|mode| ["mixed", "tiled", "smeary"].map(|kind| (mode, kind)))
    {
        let config = serde_json::json!({"maximize": "inPlace", "outputs": {"DP-2": kind}});
        with_test_layout(config, || {
            let case = format!("{kind} to {mode}");
            let mut desk = Desk::new(mode);
            let turned = smithay::output::Mode {
                size: (700, 1900).into(),
                refresh: 60_000,
            };
            let side = desk.side.clone();
            side.change_current_state(Some(turned), None, None, None);
            smithay::desktop::layer_map_for_output(&side).arrange();
            settle(&mut desk);
            let (slot, window) = opens(&mut desk, "DP-2");
            desk.windows[slot].2.set_maximized();
            desk.pump();
            desk.draw(slot);
            settle(&mut desk);
            let layout = desk.state().workspaces[0].layout("DP-2").unwrap();
            assert!(layout.tracks(window_state(&window).unwrap().id), "{case}");
            desk.screen_goes("DP-2", Some("DP-1"));
            settle(&mut desk);
            desk.draw(slot);
            let room = desk.state().maximize_area_for("DP-1");
            assert_eq!(rect(&desk, &window), room, "{case}");
        });
    }
}

/// The user ends a maximise, and the monitor goes before the app has drawn that. The window has
/// its own size on the next screen, or as much of it as there is room for. `notes`: the app has
/// taken note of the size by then.
#[test]
fn a_float_that_just_ended_its_maximise_fits_the_next_screen() {
    for (mode, kind, notes) in ["mixed", "smeary"]
        .map(|mode| [(mode, mode), (mode, "floating"), (mode, "chill")])
        .concat()
        .into_iter()
        .flat_map(|(mode, kind)| [(mode, kind, false), (mode, kind, true)])
    {
        for (scale, own) in [(1.6, (1000, 700)), (1.6, (300, 200)), (3.0, (300, 200))] {
            let config = serde_json::json!({"maximize": "inPlace", "outputs": {"DP-1": mode}});
            with_test_layout(config, || {
                let case = format!("{mode} to {kind}, {own:?}, {scale}, takes note: {notes}");
                let mut desk = Desk::new(kind);
                desk.state().displays.primary = Some("DP-2".into());
                let side = desk.side.clone();
                let scale = smithay::output::Scale::Fractional(scale);
                side.change_current_state(None, None, Some(scale), None);
                smithay::desktop::layer_map_for_output(&side).arrange();
                settle(&mut desk);
                let (slot, window) = floats(&mut desk, "DP-1");
                desk.ask(&window, own);
                desk.draw(slot);
                fills(&mut desk, slot, &window, Maximised, true);
                desk.windows[slot].2.unset_maximized();
                desk.pump();
                if notes {
                    desk.windows[slot].0.commit();
                    desk.pump();
                }
                desk.screen_goes("DP-1", Some("DP-2"));
                settle(&mut desk);
                desk.draw(slot);
                settle(&mut desk);
                let room = desk.state().work_area_for("DP-2").rect.size;
                let size = crate::layout::fit_within(own.into(), room);
                assert_eq!(rect(&desk, &window).size, size, "{case}");
            });
        }
    }
}

/// The same, and the next screen gets another layout when it becomes the main one. The window
/// is a float there too, whatever that screen did with its windows before.
#[test]
fn a_float_that_just_ended_its_maximise_stays_a_float_on_the_next_main_screen() {
    for (mode, kind) in ["mixed", "smeary"]
        .into_iter()
        .flat_map(|mode| ["tiled", "floating", "chill"].map(|kind| (mode, kind)))
    {
        let config = serde_json::json!({"maximize": "inPlace", "outputs": {"DP-2": kind}});
        with_test_layout(config, || {
            let case = format!("{mode}, {kind} before");
            let mut desk = Desk::new(mode);
            let side = desk.side.clone();
            let scale = smithay::output::Scale::Integer(3);
            side.change_current_state(None, None, Some(scale), None);
            smithay::desktop::layer_map_for_output(&side).arrange();
            settle(&mut desk);
            let (slot, window) = floats(&mut desk, "DP-1");
            fills(&mut desk, slot, &window, Maximised, true);
            desk.windows[slot].2.unset_maximized();
            desk.pump();
            desk.screen_goes("DP-1", Some("DP-2"));
            settle(&mut desk);
            desk.draw(slot);
            settle(&mut desk);
            assert!(desk.state().window_floats(&window), "{case}");
            assert_eq!(rect(&desk, &window).size, (300, 200).into(), "{case}");
        });
    }
}

/// A tall screen goes, and its tile gets the right half of the main one. The pointer rests
/// there.
#[test]
fn a_click_goes_to_a_tile_that_came_from_a_tall_screen() {
    let mut desk = Desk::new("mixed");
    let turned = smithay::output::Mode {
        size: (700, 1900).into(),
        refresh: 60_000,
    };
    let side = desk.side.clone();
    side.change_current_state(Some(turned), None, None, None);
    smithay::desktop::layer_map_for_output(&side).arrange();
    settle(&mut desk);
    opens(&mut desk, "DP-1");
    let (_, came) = opens(&mut desk, "DP-2");
    desk.point((960.0, 400.0));
    desk.state().refresh_pointer_focus();
    desk.screen_goes("DP-2", Some("DP-1"));
    let pointer = desk.state().seat.get_pointer().unwrap();
    let surface = came.toplevel().unwrap().wl_surface().clone();
    assert_eq!(pointer.current_focus(), Some(surface));
}

/// The next screen gets another layout when it becomes the main one, while the pointer rests
/// there. The window that comes covers all of it at first, and has its own tile in the end.
#[test]
fn a_click_goes_to_the_window_under_the_pointer_when_a_monitor_goes() {
    for (kind, scale) in [("tiled", 1), ("floating", 3)] {
        with_test_layout(serde_json::json!({"outputs": {"DP-2": kind}}), || {
            let mut seen = [false; 2];
            for x in [0.1, 0.3, 0.7, 0.9] {
                let mut desk = Desk::new("mixed");
                let side = desk.side.clone();
                let scale_of = smithay::output::Scale::Integer(scale);
                side.change_current_state(None, None, Some(scale_of), None);
                smithay::desktop::layer_map_for_output(&side).arrange();
                let (_, moved) = opens(&mut desk, "DP-1");
                let (_, there) = opens(&mut desk, "DP-2");
                let screen = desk.state().space.output_geometry(&side).unwrap().to_f64();
                let at = (screen.loc.x + screen.size.w * x, screen.size.h / 2.0);
                desk.point(at);
                desk.state().refresh_pointer_focus();
                desk.screen_goes("DP-1", Some("DP-2"));
                settle(&mut desk);
                let pointer = desk.state().seat.get_pointer().unwrap();
                let at = pointer.current_location();
                let under = desk.state().pointer_surface_under(at).map(|(s, _)| s);
                assert!(under.is_some(), "{kind}, at {x}");
                assert_eq!(pointer.current_focus(), under, "{kind}, at {x}");
                for (seen, window) in seen.iter_mut().zip([&moved, &there]) {
                    let surface = window.toplevel().unwrap().wl_surface().clone();
                    *seen |= under == Some(surface);
                }
            }
            assert_eq!(seen, [true; 2], "{kind}");
        });
    }
}

/// The user drags a window out of its maximise to a smaller screen, and drops it there before
/// its app has drawn the small size. It has that size on the new screen, and is where the user
/// let go of it. `notes`: the app takes note of the size before the drop. `leaves`: the user
/// goes to another workspace before the app draws, and comes back.
#[test]
fn a_window_dropped_before_its_app_draws_has_its_own_size() {
    let kinds = ["chill", "floating"].map(|mode| [(mode, mode), (mode, "mixed")]);
    for (((mode, side), notes), leaves) in kinds
        .concat()
        .into_iter()
        .chain([("mixed", "mixed")])
        .flat_map(|kinds| [(kinds, false), (kinds, true)])
        .flat_map(|(kinds, notes)| [((kinds, notes), false), ((kinds, notes), true)])
    {
        let config = serde_json::json!({
            "maximize": "inPlace",
            "outputs": {"DP-2": side},
            "workspacesOnlyOnPrimary": leaves,
        });
        with_test_layout(config, || {
            let case = format!("{side} to {mode}, takes note: {notes}, leaves: {leaves}");
            let mut desk = two_sizes(mode);
            let (slot, window) = floats(&mut desk, "DP-2");
            let own = rect(&desk, &window).size;
            fills(&mut desk, slot, &window, Maximised, true);
            desk.drag(&window, (400.0, 300.0));
            desk.pump();
            if notes {
                desk.windows[slot].0.commit();
                desk.pump();
            }
            desk.button(ButtonState::Released);
            desk.pump();
            settle(&mut desk);
            if leaves {
                desk.state().activate_workspace(1);
                desk.pump();
                assert_eq!(desk.at(&window), None, "{case}");
                desk.state().activate_workspace(0);
                desk.pump();
                settle(&mut desk);
            }
            desk.draw(slot);
            settle(&mut desk);
            desk.glide();
            assert_eq!(desk.screen(&window).as_deref(), Some("DP-1"), "{case}");
            assert_eq!(rect(&desk, &window).size, own, "{case}");
            let now = rect(&desk, &window);
            if mode == "chill" {
                let on = rect_center(screen(&desk, "DP-1"));
                assert_eq!(rect_center(now), on, "{case}");
            } else {
                let at = desk.state().seat.get_pointer().unwrap().current_location();
                assert!(now.to_f64().contains(at), "{case}: {now:?}, pointer {at:?}");
            }
        });
    }
}

/// A maximised window goes to another screen, and its maximise ends while its workspace is
/// hidden. When the user comes back it joins the group there, at the same place when its app
/// has only taken note of its size by then.
#[test]
fn a_window_whose_maximise_ended_out_of_sight_joins_by_the_size_it_is_about_to_have() {
    let [drawn, noted] = [true, false].map(|drawn| {
        with_test_layout(serde_json::json!({"maximize": "inPlace"}), || {
            let mut desk = two_sizes("chill");
            let (_, other) = opens(&mut desk, "DP-1");
            let (slot, window) = floats(&mut desk, "DP-2");
            fills(&mut desk, slot, &window, Maximised, true);
            assert!(desk.state().move_window_to_screen(&window, "DP-1"));
            desk.pump();
            desk.draw(slot);
            settle(&mut desk);
            desk.state().activate_workspace(1);
            desk.pump();
            desk.windows[slot].2.unset_maximized();
            desk.pump();
            if drawn {
                desk.draw(slot);
            } else {
                desk.windows[slot].0.commit();
                desk.pump();
            }
            desk.state().activate_workspace(0);
            desk.pump();
            settle(&mut desk);
            desk.draw(slot);
            settle(&mut desk);
            desk.glide();
            [&window, &other].map(|w| rect(&desk, w))
        })
    });
    assert_eq!(noted, drawn);
    assert!(!noted[0].overlaps(noted[1]), "{noted:?}");
}

/// An app takes note of the end of a maximise during a drag, and draws the small size long after
/// the drop. The group is right by then, also when the user was on another workspace meanwhile.
#[test]
fn a_group_goes_by_the_size_a_dropped_window_is_about_to_have() {
    for away in [false, true] {
        with_test_layout(serde_json::json!({"maximize": "inPlace"}), || {
            let mut desk = two_sizes("chill");
            let windows = [0; 3].map(|_| opens(&mut desk, "DP-1"));
            let (slot, window) = &windows[1];
            fills(&mut desk, *slot, window, Maximised, true);
            desk.drag(window, (600.0, 400.0));
            desk.pump();
            desk.windows[*slot].0.commit();
            desk.pump();
            desk.button(ButtonState::Released);
            desk.pump();
            settle(&mut desk);
            if away {
                desk.state().activate_workspace(1);
                desk.pump();
                desk.state().activate_workspace(0);
                desk.pump();
                settle(&mut desk);
            }
            desk.draw(*slot);
            settle(&mut desk);
            desk.glide();
            let on = rect_center(screen(&desk, "DP-1"));
            let group = windows.each_ref().map(|(_, w)| w);
            assert_eq!(middle(&desk, &group), on, "away: {away}");
        });
    }
}

/// A window goes from its own workspace to another screen. The group it came from closes the gap.
#[test]
fn a_group_closes_the_gap_of_a_window_that_left_its_own_workspace() {
    for only_main in [true, false] {
        let config = serde_json::json!({
            "maximize": "ownWorkspace",
            "workspacesOnlyOnPrimary": only_main,
        });
        for (how, open) in [Maximised, Fullscreen, Compositor]
            .map(|h| [(h, true), (h, false)])
            .concat()
        {
            with_test_layout(config.clone(), || {
                let case = format!("{how:?}, open {open}, only main {only_main}");
                let mut desk = two_sizes("chill");
                let mut row = [0; 3].map(|_| opens(&mut desk, "DP-1"));
                row.sort_by_key(|(_, w)| rect(&desk, w).loc.x);
                let [(_, left), (slot, window), (_, right)] = row;
                fills(&mut desk, slot, &window, how, true);
                if !open {
                    desk.state().activate_workspace(0);
                    desk.pump();
                }
                assert!(desk.state().move_window_to_screen(&window, "DP-2"));
                desk.pump();
                desk.draw(slot);
                settle(&mut desk);
                desk.state().activate_workspace(0);
                desk.pump();
                settle(&mut desk);
                desk.glide();
                let on = rect_center(screen(&desk, "DP-1"));
                assert_eq!(middle(&desk, &[&left, &right]), on, "{case}");
                let (left, right) = (rect(&desk, &left), rect(&desk, &right));
                let gap = right.loc.x - left.loc.x - left.size.w;
                assert_eq!(gap, 8, "{case}");
            });
        }
    }
}

/// An app draws its maximised window again while that is hidden, for example because it is not
/// the active one any more. The size of that picture is an old one too once the maximise ends.
#[test]
fn a_window_that_drew_out_of_sight_has_its_own_size_when_it_is_dropped() {
    for (mode, minimises) in ["chill", "mixed"].map(|m| [(m, false), (m, true)]).concat() {
        with_test_layout(serde_json::json!({"maximize": "inPlace"}), || {
            let case = format!("{mode}, minimises: {minimises}");
            let mut desk = two_sizes(mode);
            let (slot, window) = floats(&mut desk, "DP-2");
            let id = crate::layout::window_state(&window).unwrap().id as u32;
            let own = rect(&desk, &window).size;
            fills(&mut desk, slot, &window, Maximised, true);
            let large = rect(&desk, &window).size;
            if minimises {
                assert!(desk.state().minimize_window(&window), "{case}");
            } else {
                desk.state().activate_workspace(1);
            }
            desk.pump();
            assert_eq!(desk.at(&window), None, "{case}");
            desk.draw_as(slot, (large.w, large.h));
            desk.pump();
            if minimises {
                assert!(desk.state().restore_window_by_id(id), "{case}");
            } else {
                desk.state().activate_workspace(0);
            }
            settle(&mut desk);
            assert_eq!(rect(&desk, &window).size, large, "{case}");
            desk.drag(&window, (400.0, 300.0));
            desk.pump();
            desk.windows[slot].0.commit();
            desk.pump();
            desk.button(ButtonState::Released);
            desk.pump();
            settle(&mut desk);
            desk.windows[slot].0.commit();
            settle(&mut desk);
            let state = desk.state();
            let held = crate::layout::held_size(&state.reconcile_exempt, &window);
            assert_eq!(held, Some(own), "{case}");
            desk.draw(slot);
            settle(&mut desk);
            assert_eq!(desk.screen(&window).as_deref(), Some("DP-1"), "{case}");
            assert_eq!(rect(&desk, &window).size, own, "{case}");
        });
    }
}

/// The app of a window on a hidden workspace draws a larger picture on its own. The middle of
/// that is over the next screen. The window stays hidden all the same, also when it was
/// maximised long before.
#[test]
fn a_window_that_grows_out_of_sight_stays_there() {
    let config = serde_json::json!({"maximize": "inPlace", "workspacesOnlyOnPrimary": true});
    let cases = ["floating", "chill", "mixed"].map(|m| [(m, false), (m, true)]);
    for (mode, maximised) in cases.concat() {
        with_test_layout(config.clone(), || {
            let case = format!("{mode}, maximised before: {maximised}");
            let mut desk = Desk::new(mode);
            let (slot, window) = floats(&mut desk, "DP-1");
            if maximised {
                fills(&mut desk, slot, &window, Maximised, true);
                fills(&mut desk, slot, &window, Maximised, false);
            }
            let state = desk.state();
            state.space.map_element(window.clone(), (950, 300), false);
            state.activate_workspace(1);
            desk.pump();
            assert_eq!(desk.at(&window), None, "{case}");
            desk.draw_as(slot, (800, 200));
            settle(&mut desk);
            assert_eq!(desk.at(&window), None, "{case}");
            desk.state().activate_workspace(0);
            settle(&mut desk);
            assert!(desk.at(&window).is_some(), "{case}");
        });
    }
}

/// The app of a minimised window draws a larger picture, on its own or because it asked for
/// fullscreen, which it can have left again by the time the user wants the window back. The
/// middle of the large picture is over the next screen. The window comes back on its own one,
/// also when it was `moved` there from the next screen before.
#[test]
fn a_window_that_grows_while_it_is_minimised_comes_back_on_its_screen() {
    let modes = ["floating", "chill", "mixed"];
    let what = ["grows", "fills", "filled"];
    let cases = modes.iter().flat_map(|m| what.map(|w| (*m, w)));
    for ((mode, what), moved) in cases.flat_map(|c| [(c, false), (c, true)]) {
        with_test_layout(
            serde_json::json!({"fullscreenToNewWorkspace": false}),
            || {
                let case = format!("{mode}, {what}, moved {moved}");
                let mut desk = Desk::new(mode);
                let (slot, window) = floats(&mut desk, if moved { "DP-2" } else { "DP-1" });
                if moved {
                    assert!(
                        desk.state().move_window_to_screen(&window, "DP-1"),
                        "{case}"
                    );
                    settle(&mut desk);
                }
                let id = crate::layout::window_state(&window).unwrap().id as u32;
                let own = rect(&desk, &window).size;
                let state = desk.state();
                state.space.map_element(window.clone(), (950, 300), false);
                assert!(state.minimize_window(&window), "{case}");
                desk.pump();
                if what == "grows" {
                    desk.draw_as(slot, (800, 200));
                } else {
                    fills(&mut desk, slot, &window, Fullscreen, true);
                }
                if what == "filled" {
                    desk.windows[slot].2.unset_fullscreen();
                    desk.pump();
                    desk.draw_as(slot, (own.w, own.h));
                }
                desk.pump();
                assert_eq!(desk.at(&window), None, "{case}");
                assert!(desk.state().restore_window_by_id(id), "{case}");
                settle(&mut desk);
                let now = rect(&desk, &window);
                match what {
                    "grows" => assert!(now.loc.x < 1280, "{case}: {now:?}"),
                    "fills" => assert_eq!(now, screen(&desk, "DP-1"), "{case}"),
                    _ => {
                        assert_eq!(now.size, own, "{case}");
                        assert_eq!(desk.screen(&window).as_deref(), Some("DP-1"), "{case}");
                    }
                }
            },
        );
    }
}

/// The app of a minimised window asks for fullscreen while the picture the Core goes by is an old
/// one, so the window takes the size of the new one. The middle of that is over the next screen,
/// its corner is not. `moved`: it was given a lower height on a hidden workspace and has not drawn
/// that. Otherwise it was maximised on a narrow screen.
#[test]
fn a_minimised_window_that_fills_its_screen_comes_back_there() {
    let modes = ["floating", "chill", "mixed"];
    for (mode, moved) in modes.map(|m| [(m, false), (m, true)]).concat() {
        let config = serde_json::json!({
            "fullscreenToNewWorkspace": false, "maximize": "inPlace",
        });
        with_test_layout(config, || {
            let case = format!("{mode}, moved {moved}");
            let mut desk = two_sizes(mode);
            let (slot, window, home) = if moved {
                let (slot, window) = floats(&mut desk, "DP-2");
                desk.ask(&window, (300, 900));
                desk.draw(slot);
                desk.state()
                    .space
                    .map_element(window.clone(), (2230, 0), false);
                drops_on(&mut desk, &window, 1, "DP-1");
                assert!(desk.state().minimize_stashed(&window), "{case}");
                (slot, window, "DP-1")
            } else {
                let narrow = smithay::output::Mode {
                    size: (600, 800).into(),
                    refresh: 60_000,
                };
                let side = desk.side.clone();
                side.change_current_state(Some(narrow), None, None, None);
                smithay::desktop::layer_map_for_output(&side).arrange();
                let id = ("ACM", "Third", "SERIAL");
                let (size, scale, at) = ((1280, 800), Scale::Integer(1), (1880, 0));
                plug(desk.state(), "DP-4", id, size, Transform::Normal, scale, at);
                settle(&mut desk);
                let (slot, window) = floats(&mut desk, "DP-2");
                fills(&mut desk, slot, &window, Maximised, true);
                assert!(desk.state().minimize_window(&window), "{case}");
                (slot, window, "DP-2")
            };
            desk.pump();
            let id = crate::layout::window_state(&window).unwrap().id as u32;
            fills(&mut desk, slot, &window, Fullscreen, true);
            assert_eq!(desk.at(&window), None, "{case}");
            assert!(desk.state().restore_window_by_id(id), "{case}");
            settle(&mut desk);
            desk.draw(slot);
            settle(&mut desk);
            assert_eq!(rect(&desk, &window), screen(&desk, home), "{case}");
        });
    }
}

/// The window of a slow app is maximised on a hidden workspace and gets its old size back at
/// once. The app then draws the large size first, whose middle is over the next screen, and its
/// own size after that. `notes`: it takes note of the maximise before that has ended.
#[test]
fn a_hidden_window_stays_hidden_when_its_app_draws_a_maximise_that_is_over() {
    let config = serde_json::json!({"workspacesOnlyOnPrimary": true});
    let cases = ["floating", "chill", "mixed"].map(|m| [(m, false), (m, true)]);
    for (mode, notes) in cases.concat() {
        with_test_layout(config.clone(), || {
            let case = format!("{mode}, takes note: {notes}");
            let mut desk = Desk::new(mode);
            let (slot, window) = floats(&mut desk, "DP-1");
            let own = rect(&desk, &window).size;
            let state = desk.state();
            state.space.map_element(window.clone(), (950, 300), false);
            state.activate_workspace(1);
            desk.pump();
            // The app gets both sizes, and answers the first one.
            desk.app.late = Some(vec![]);
            let (surface, xdg, top) = desk.windows[slot].clone();
            top.set_maximized();
            desk.pump();
            let first = *desk.app.late.as_ref().unwrap().last().unwrap();
            if notes {
                xdg.ack_configure(first);
                surface.commit();
                desk.pump();
            }
            top.unset_maximized();
            desk.pump();
            let second = *desk.app.late.as_ref().unwrap().last().unwrap();
            assert_ne!(first, second);
            if !notes {
                xdg.ack_configure(first);
            }
            desk.draw_as(slot, (1280, 800));
            settle(&mut desk);
            assert_eq!(desk.at(&window), None, "{case}, large");
            xdg.ack_configure(second);
            surface.commit();
            settle(&mut desk);
            assert_eq!(desk.at(&window), None, "{case}, takes note of its own size");
            desk.draw_as(slot, (own.w, own.h));
            settle(&mut desk);
            assert_eq!(desk.at(&window), None, "{case}, its own size");
            desk.app.late = None;
            desk.state().activate_workspace(0);
            settle(&mut desk);
            assert_eq!(rect(&desk, &window).size, own, "{case}");
            assert_eq!(desk.screen(&window).as_deref(), Some("DP-1"), "{case}");
        });
    }
}

/// A window with a large old picture is at the end of its group, so the middle of the picture
/// is over the next screen. It still goes along when the user opens another workspace.
#[test]
fn a_dropped_window_is_hidden_with_its_group_before_its_app_draws() {
    let config = serde_json::json!({"maximize": "inPlace", "workspacesOnlyOnPrimary": true});
    with_test_layout(config, || {
        let mut desk = two_sizes("chill");
        let mut row = [0; 3].map(|_| opens(&mut desk, "DP-1"));
        row.sort_by_key(|(_, w)| rect(&desk, w).loc.x);
        let (slot, window) = &row[2];
        fills(&mut desk, *slot, window, Maximised, true);
        desk.drag(window, (600.0, 400.0));
        desk.pump();
        desk.windows[*slot].0.commit();
        desk.pump();
        desk.button(ButtonState::Released);
        desk.pump();
        settle(&mut desk);
        assert_eq!(desk.screen(window).as_deref(), Some("DP-2"));
        desk.state().activate_workspace(1);
        desk.pump();
        for (_, window) in &row {
            assert_eq!(desk.at(window), None);
        }
    });
}

/// An app that was told a smaller size draws the old one again. That is its size from then on,
/// also when it is minimised by then. A tile stays where it was put, at whatever size.
#[test]
fn a_dropped_window_that_keeps_its_large_size_has_that_one() {
    for (mode, notes, hides) in ["chill", "mixed", "tiled"]
        .map(|m| [(m, false, false), (m, true, false), (m, false, true)])
        .concat()
    {
        with_test_layout(serde_json::json!({"maximize": "inPlace"}), || {
            let case = format!("{mode}, takes note: {notes}, minimised: {hides}");
            let mut desk = two_sizes(mode);
            let (slot, window) = match mode {
                "tiled" => opens(&mut desk, "DP-2"),
                _ => floats(&mut desk, "DP-2"),
            };
            fills(&mut desk, slot, &window, Maximised, true);
            let large = rect(&desk, &window).size;
            desk.drag(&window, (400.0, 300.0));
            desk.pump();
            if notes {
                desk.windows[slot].0.commit();
                desk.pump();
            }
            desk.button(ButtonState::Released);
            desk.pump();
            settle(&mut desk);
            if hides {
                assert!(desk.state().minimize_window(&window), "{case}");
            }
            desk.draw_as(slot, (large.w, large.h));
            settle(&mut desk);
            let state = desk.state();
            let held = crate::layout::held_size(&state.reconcile_exempt, &window);
            assert_eq!(held.is_some(), mode == "tiled", "{case}");
        });
    }
}

/// The left mouse button, as the input devices send it.
fn mouse_button(state: &mut WorkspaceCore, pressed: bool) {
    use crate::gamepad::backend::{Button, PadBackend, PadDevice, PadEvent};
    let event = PadEvent {
        device: PadDevice("mouse".into()),
        usec: 0,
        what: Button {
            code: LEFT,
            pressed,
        },
    };
    let event = smithay::backend::input::InputEvent::PointerButton { event };
    state.process_input_event::<PadBackend>(event);
}

/// The window under a resting pointer closes, or fills the screen no longer. The app of the tile
/// that gets the place, or gives it back, draws its new size a moment later. `names`: it says
/// what part of its picture the window is. `holds`: a mouse button is down meanwhile.
#[test]
fn a_click_goes_to_the_window_under_the_pointer_when_a_tile_gets_another_size() {
    with_test_layout(
        serde_json::json!({"fullscreenToNewWorkspace": false}),
        || {
            for n in 0..16 {
                let [ends_fullscreen, names] = [n & 1, n & 2].map(|bit| bit != 0);
                // The button is let go, or the user ends its grab with the keyboard.
                let [holds, cancels] = [n >= 4, n >= 8];
                // The next press comes in the same turn of the event loop.
                let presses = n >= 12;
                let case = format!("case {n}, fullscreen {ends_fullscreen}, names {names}");
                let mut desk = Desk::new("tiled");
                let (first, left) = opens(&mut desk, "DP-1");
                let (second, right) = opens(&mut desk, "DP-1");
                let draw = |desk: &mut Desk| {
                    desk.pump();
                    if names {
                        let (w, h) = desk.app.sizes[&first];
                        desk.windows[first].1.set_window_geometry(0, 0, w, h);
                    }
                    desk.draw(first);
                    desk.pump();
                };
                draw(&mut desk);
                if ends_fullscreen {
                    desk.windows[first].2.set_fullscreen(None);
                    draw(&mut desk);
                }
                desk.point((960.0, 400.0));
                desk.state().refresh_pointer_focus();
                let surface = |w: &Window| w.toplevel().map(|t| t.wl_surface().clone());
                let [left, right] = [surface(&left), surface(&right)];
                let (before, after) = match ends_fullscreen {
                    true => (left.clone(), right),
                    false => (right, left.clone()),
                };
                let pointer = desk.state().seat.get_pointer().unwrap();
                assert_eq!(pointer.current_focus(), before, "{case}");
                if holds {
                    mouse_button(desk.state(), true);
                }
                if ends_fullscreen {
                    desk.windows[first].2.unset_fullscreen();
                } else {
                    desk.windows[second].2.destroy();
                    desk.windows[second].1.destroy();
                }
                desk.pump();
                assert_ne!(
                    pointer.current_focus(),
                    after,
                    "{case}, before it has drawn"
                );
                draw(&mut desk);
                if cancels {
                    desk.state().cancel_pointer_grab();
                }
                if presses {
                    mouse_button(desk.state(), true);
                } else if cancels {
                    desk.pump();
                } else if holds {
                    mouse_button(desk.state(), false);
                    desk.pump();
                }
                assert_eq!(pointer.current_focus(), after, "{case}");
            }
        },
    );
}

/// The Core is about to look again under the pointer when a press comes.
#[test]
fn a_press_does_not_go_to_a_window_that_is_not_there_any_more() {
    let mut desk = Desk::new("floating");
    let (_, window) = opens(&mut desk, "DP-1");
    let at = rect_center(rect(&desk, &window)).to_f64();
    desk.point((at.x, at.y));
    desk.state().refresh_pointer_focus();
    let pointer = desk.state().seat.get_pointer().unwrap();
    assert!(pointer.current_focus().is_some());
    desk.state().space.unmap_elem(&window);
    desk.state().snap_refresh_pointer_soon();
    mouse_button(desk.state(), true);
    assert_eq!(pointer.current_focus(), None);
}

/// An app has a menu open in one tile. The other one, under the resting pointer, closes, and
/// the first gets its place. A press there is for the first tile, not for what was between.
#[test]
fn a_press_with_an_open_menu_goes_to_the_tile_that_grew() {
    use smithay::desktop::{PopupManager, PopupPointerGrab};
    use smithay::input::pointer::Focus;
    let mut desk = Desk::new("tiled");
    let (first, left) = opens(&mut desk, "DP-1");
    let (second, _) = opens(&mut desk, "DP-1");
    desk.draw(first);
    desk.glide();
    let surface = desk.new_menu(first, (100, 100).into());
    let left = left.toplevel().unwrap().wl_surface().clone();
    let (menu, _) = PopupManager::popups_for_surface(&left).next().unwrap();
    let serial = SERIAL_COUNTER.next_serial();
    let state = desk.state();
    let seat = state.seat.clone();
    let grab = state.popups.grab_popup(left.clone(), menu, &seat, serial);
    let grab = grab.ok().unwrap();
    let pointer = seat.get_pointer().unwrap();
    pointer.set_grab(state, PopupPointerGrab::new(&grab), serial, Focus::Keep);
    state.popup_grab = Some(grab);
    surface.commit();
    desk.pump();
    desk.point((960.0, 400.0));
    desk.state().refresh_pointer_focus();
    assert!(pointer.current_focus().is_some_and(|on| on != left));
    desk.windows[second].2.destroy();
    desk.windows[second].1.destroy();
    desk.pump();
    assert_eq!(pointer.current_focus(), None);
    desk.draw(first);
    desk.pump();
    mouse_button(desk.state(), true);
    assert_eq!(pointer.current_focus(), Some(left));
    // A press that goes nowhere ends the grab, and only then is there a look under the pointer.
    assert!(crate::popupfocus::menu_has(&pointer));
}

/// The app of a tile draws a smaller size while the window is hidden. The user has it back and
/// opens another tile beside it. When that closes, the first draws the size it had the last time
/// it was to be seen.
#[test]
fn a_click_goes_to_a_tile_that_drew_another_size_out_of_sight() {
    for minimises in [false, true] {
        let mut desk = Desk::new("tiled");
        let (first, tile) = opens(&mut desk, "DP-1");
        let id = crate::layout::window_state(&tile).unwrap().id as u32;
        if minimises {
            assert!(desk.state().minimize_window(&tile));
        } else {
            desk.state().activate_workspace(1);
        }
        desk.pump();
        desk.draw_as(first, (628, 784));
        desk.pump();
        if minimises {
            assert!(desk.state().restore_window_by_id(id));
        } else {
            desk.state().activate_workspace(0);
        }
        desk.pump();
        let (second, _) = opens(&mut desk, "DP-1");
        desk.glide();
        let on = |desk: &mut Desk| {
            let focus = desk.state().seat.get_pointer().unwrap().current_focus();
            focus == tile.toplevel().map(|t| t.wl_surface().clone())
        };
        desk.point((960.0, 400.0));
        desk.state().refresh_pointer_focus();
        desk.windows[second].2.destroy();
        desk.windows[second].1.destroy();
        desk.pump();
        assert!(!on(&mut desk), "minimises {minimises}, before it has drawn");
        desk.draw(first);
        desk.pump();
        assert!(on(&mut desk), "minimises {minimises}");
    }
}

/// A small screen goes, and its tile gets half of the main one. The pointer rests on the part
/// that the tile covers only once its app has drawn that size.
#[test]
fn a_click_goes_to_a_tile_that_grew_after_its_small_screen_went() {
    let mut desk = Desk::new("mixed");
    let side = desk.side.clone();
    let scale = smithay::output::Scale::Integer(3);
    side.change_current_state(None, None, Some(scale), None);
    smithay::desktop::layer_map_for_output(&side).arrange();
    settle(&mut desk);
    let (_, stays) = opens(&mut desk, "DP-1");
    let (slot, came) = opens(&mut desk, "DP-2");
    desk.point((1200.0, 700.0));
    desk.state().refresh_pointer_focus();
    desk.screen_goes("DP-2", Some("DP-1"));
    let pointer = desk.state().seat.get_pointer().unwrap();
    let surface = |w: &Window| w.toplevel().map(|t| t.wl_surface().clone());
    assert_eq!(pointer.current_focus(), surface(&stays));
    desk.draw(slot);
    desk.pump();
    assert_eq!(pointer.current_focus(), surface(&came));
}

/// The user picks another layout. A window whose middle is past the edge of its screen gets a
/// place in it too.
#[test]
fn another_layout_takes_the_windows_that_reach_past_the_screen() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Is {
        /// It is very large, and its corner is past the edge of the only screen as well.
        AllOver,
        /// It is very large and on the second screen.
        OnTheSide,
        /// It came from a larger screen, and its app has not drawn its new size yet.
        Moved,
    }
    use Is::*;
    let config = serde_json::json!({"maximize": "inPlace"});
    with_test_layout(config, || {
        for ((from, to), is) in ["floating", "chill", "mixed"]
            .into_iter()
            .flat_map(|from| [(from, "tiled"), (from, "smeary")])
            .flat_map(|kinds| [AllOver, OnTheSide, Moved].map(|is| (kinds, is)))
        {
            let case = format!("{from} to {to}, {is:?}");
            let mut desk = Desk::new(from);
            if is == Moved {
                let wide = smithay::output::Mode {
                    size: (2600, 1100).into(),
                    refresh: 60_000,
                };
                let side = desk.side.clone();
                side.change_current_state(Some(wide), None, None, None);
                smithay::desktop::layer_map_for_output(&side).arrange();
                settle(&mut desk);
            }
            let first = if is == AllOver { "DP-1" } else { "DP-2" };
            let name = if is == OnTheSide { "DP-2" } else { "DP-1" };
            let (slot, window) = floats(&mut desk, first);
            if is == Moved {
                fills(&mut desk, slot, &window, Maximised, true);
                assert!(desk.state().move_window_to_screen(&window, "DP-1"));
            } else {
                desk.draw_as(slot, (3000, 200));
            }
            settle(&mut desk);
            if is == AllOver {
                desk.screen_goes("DP-2", Some("DP-1"));
                let space = &mut desk.state().space;
                space.map_element(window.clone(), (-100, 300), false);
            }
            let now = rect(&desk, &window);
            let on = screen(&desk, name);
            assert!(!on.contains(rect_center(now)), "{case}: {now:?}");
            let kind = LayoutKind::from_mode(to).unwrap();
            desk.state().set_workspace_layout_by_user(0, kind);
            desk.pump();
            let id = window_state(&window).unwrap().id;
            let layout = desk.state().workspaces[0].layout(name).unwrap();
            assert!(layout.tracks(id), "{case}");
            desk.draw(slot);
            settle(&mut desk);
            desk.glide();
            assert_eq!(desk.screen(&window).as_deref(), Some(name), "{case}");
            assert!(rect(&desk, &window).size.w <= 1280, "{case}");
        }
    });
}

/// What the user does with a tile before they pick another layout.
#[derive(Clone, Copy, Debug, PartialEq)]
enum User {
    Stays,
    /// The tile floats from then on.
    FloatsIt,
    /// So do all windows of its app.
    FloatsTheApp,
    /// They go to another workspace, and this one is hidden.
    Leaves,
}

impl User {
    const ALL: [Self; 4] = [
        Self::Stays,
        Self::FloatsIt,
        Self::FloatsTheApp,
        Self::Leaves,
    ];
}

/// A narrow tile goes to the strip of a wider screen, which is scrolled so far that the tile
/// reaches past the edge. Its app has not drawn its new size yet when the user picks another
/// layout, and a second one after that: the tile stays on that screen. `notes`: the app has
/// taken note of the size.
#[test]
fn another_layout_leaves_a_tile_on_the_screen_of_its_strip() {
    let kinds = ["tiled", "mixed", "chill", "floating"].map(|k| LayoutKind::from_mode(k).unwrap());
    with_test_layout(serde_json::json!({}), || {
        for ((kind, notes), user) in kinds
            .into_iter()
            .flat_map(|k| [(k, false), (k, true)])
            .flat_map(|it| User::ALL.map(|user| (it, user)))
        {
            let case = format!("{kind:?}, {notes}, {user:?}");
            let mut desk = Desk::new("smeary");
            let narrow = smithay::output::Mode {
                size: (600, 800).into(),
                refresh: 60_000,
            };
            let side = desk.side.clone();
            side.change_current_state(Some(narrow), None, None, None);
            smithay::desktop::layer_map_for_output(&side).arrange();
            settle(&mut desk);
            for _ in 0..3 {
                opens(&mut desk, "DP-1");
            }
            let (slot, tile) = opens(&mut desk, "DP-2");
            desk.windows[slot].2.set_app_id("app".into());
            assert!(desk.state().move_window_to_screen(&tile, "DP-1"));
            settle(&mut desk);
            desk.glide();
            let drawn = tile.geometry().size.w;
            let asked = crate::layout::planned_size(&tile).w;
            assert!(asked > drawn + 200, "{asked} {drawn}");
            // Inside the screen at the size it has drawn, its middle is past the edge at the other.
            let reaches_past = |desk: &Desk| {
                let at = desk.at(&tile).unwrap().x;
                at < 1280 && at.min(1280 - drawn) + asked / 2 > 1280
            };
            desk.focus(&tile);
            desk.state().layout_scroll_at((640.0, 400.0).into(), 5000.0);
            let mut steps = 0;
            while !reaches_past(&desk) {
                steps += 1;
                assert!(steps < 200, "{:?}", desk.at(&tile));
                desk.state().layout_scroll_at((640.0, 400.0).into(), -20.0);
            }
            if notes {
                desk.windows[slot].0.commit();
                desk.pump();
            }
            match user {
                User::Stays => {}
                User::FloatsIt => desk.state().toggle_focused_window_float(),
                User::FloatsTheApp => desk.state().toggle_focused_app_always_float(),
                User::Leaves => desk.state().activate_workspace(1),
            }
            let id = window_state(&tile).unwrap().id;
            for kind in [kind, LayoutKind::Tiled] {
                desk.state().set_workspace_layout_by_user(0, kind);
                desk.pump();
                let other = desk.state().workspaces[0].layout("DP-2");
                assert!(other.is_none_or(|l| !l.tracks(id)), "{case}: {kind:?}");
                if user != User::Leaves {
                    assert_eq!(desk.screen(&tile).as_deref(), Some("DP-1"), "{case}");
                }
            }
            desk.state().activate_workspace(0);
            desk.draw(slot);
            settle(&mut desk);
            assert_eq!(desk.screen(&tile).as_deref(), Some("DP-1"), "{case}");
        }
    });
}

/// A very large window becomes a tile, and the user picks more layouts before its app has drawn
/// the size of the tile. It stays on its screen, also when the picture reaches over the next
/// one. `notes`: the app has taken note of the size. The middle of the smaller picture is just
/// on the screen, and past it with the gap at the edge.
#[test]
fn a_tile_with_an_old_picture_stays_when_the_layout_changes_again() {
    let kinds = ["tiled", "smeary", "mixed", "chill", "floating"];
    with_test_layout(serde_json::json!({}), || {
        for ((((first, kind), notes), user), wide) in ["tiled", "smeary", "mixed"]
            .into_iter()
            .flat_map(|first| kinds.map(|kind| (first, kind)))
            .flat_map(|it| [(it, false), (it, true)])
            .flat_map(|it| User::ALL.map(|user| (it, user)))
            .flat_map(|it| [2800, 2550].map(|wide| (it, wide)))
        {
            let case = format!("{first}, {kind}, {notes}, {user:?}, {wide}");
            if first == "tiled" && matches!(user, User::FloatsIt | User::FloatsTheApp) {
                continue; // nothing floats there
            }
            let mut desk = Desk::new("floating");
            let (slot, window) = floats(&mut desk, "DP-1");
            desk.windows[slot].2.set_app_id("app".into());
            desk.draw_as(slot, (wide, 1100));
            let space = &mut desk.state().space;
            space.map_element(window.clone(), (490, 300), false);
            settle(&mut desk);
            assert_eq!(desk.screen(&window), None, "{case}");
            let id = window_state(&window).unwrap().id;
            for (step, kind) in [first, kind, "tiled"].into_iter().enumerate() {
                if step == 1 && user == User::FloatsIt {
                    desk.focus(&window);
                    desk.state().toggle_focused_window_float();
                    desk.pump();
                } else if step == 1 && user == User::FloatsTheApp {
                    desk.focus(&window);
                    desk.state().toggle_focused_app_always_float();
                    desk.pump();
                } else if step == 1 && user == User::Leaves {
                    desk.state().activate_workspace(1);
                }
                let kind = LayoutKind::from_mode(kind).unwrap();
                desk.state().set_workspace_layout_by_user(0, kind);
                desk.pump();
                let other = desk.state().workspaces[0].layout("DP-2");
                assert!(other.is_none_or(|l| !l.tracks(id)), "{case}: {kind:?}");
                if notes {
                    desk.windows[slot].0.commit();
                    desk.pump();
                }
            }
            desk.state().activate_workspace(0);
            desk.pump();
            desk.draw(slot);
            settle(&mut desk);
            desk.glide();
            assert_eq!(desk.screen(&window).as_deref(), Some("DP-1"), "{case}");
            assert!(rect(&desk, &window).size.w <= 1280, "{case}");
        }
    });
}

/// The second lane of a strip has a picture much wider than the lane when the user makes it
/// float, and its app takes note of the size only after that: it stays on its screen.
#[test]
fn a_lane_with_an_old_picture_floats_on_its_screen() {
    with_test_layout(serde_json::json!({}), || {
        for (the_app, wide) in [(false, 1400), (true, 1400), (false, 1280), (true, 1280)] {
            let mut desk = Desk::new("floating");
            floats(&mut desk, "DP-1");
            let (slot, window) = floats(&mut desk, "DP-1");
            desk.windows[slot].2.set_app_id("app".into());
            desk.draw_as(slot, (wide, 600));
            let space = &mut desk.state().space;
            space.map_element(window.clone(), (-200, 100), false);
            settle(&mut desk);
            let kind = LayoutKind::from_mode("smeary").unwrap();
            desk.state().set_workspace_layout_by_user(0, kind);
            desk.pump();
            desk.focus(&window);
            desk.glide();
            let lane = rect(&desk, &window).loc.x;
            assert!((600..700).contains(&lane), "{lane}");
            if the_app {
                desk.state().toggle_focused_app_always_float();
            } else {
                desk.state().toggle_focused_window_float();
            }
            desk.pump();
            desk.windows[slot].0.commit();
            desk.pump();
            desk.state().arrange_all();
            let on = desk.state().layout_output_for_window(&window);
            assert_eq!(on, "DP-1", "{the_app}, {wide}");
        }
    });
}

/// A narrow and very tall window becomes a lane at the edge of the screen, and floats before
/// its app has drawn the size of the lane. Then its workspace is hidden and gets another
/// layout: the window is still on its screen.
#[test]
fn a_lane_that_is_about_to_grow_floats_inside_its_screen() {
    with_test_layout(serde_json::json!({}), || {
        for the_app in [false, true] {
            let mut desk = Desk::new("floating");
            for _ in 0..3 {
                floats(&mut desk, "DP-1");
            }
            let (slot, window) = floats(&mut desk, "DP-1");
            desk.windows[slot].2.set_app_id("app".into());
            desk.draw_as(slot, (280, 1590));
            settle(&mut desk);
            let kind = LayoutKind::from_mode("smeary").unwrap();
            desk.state().set_workspace_layout_by_user(0, kind);
            desk.pump();
            desk.focus(&window);
            desk.glide();
            desk.state().layout_scroll_at((640.0, 400.0).into(), 5000.0);
            let mut steps = 0;
            while !(990..1280).contains(&desk.at(&window).unwrap().x) {
                steps += 1;
                assert!(steps < 200, "{:?}", desk.at(&window));
                desk.state().layout_scroll_at((640.0, 400.0).into(), -20.0);
            }
            desk.windows[slot].0.commit();
            desk.pump();
            if the_app {
                desk.state().toggle_focused_app_always_float();
            } else {
                desk.state().toggle_focused_window_float();
            }
            desk.state().activate_workspace(1);
            let kind = LayoutKind::from_mode("tiled").unwrap();
            desk.state().set_workspace_layout_by_user(0, kind);
            let id = window_state(&window).unwrap().id;
            let here = desk.state().workspaces[0].layout("DP-1");
            assert!(here.is_some_and(|l| l.tracks(id)), "{the_app}");
        }
    });
}

/// Super+Shift+F twice, with a window whose middle is past the edge of its screen: only the
/// layout of that screen has it, before and after.
#[test]
fn an_app_floats_on_the_screen_that_has_its_window() {
    with_test_layout(serde_json::json!({}), || {
        let mut desk = Desk::new("chill");
        let (slot, window) = opens(&mut desk, "DP-2");
        desk.windows[slot].2.set_app_id("app".into());
        desk.draw_as(slot, (3000, 200));
        settle(&mut desk);
        assert_eq!(desk.screen(&window), None);
        let mixed = LayoutKind::from_mode("mixed").unwrap();
        desk.state().set_workspace_layout_by_user(0, mixed);
        desk.focus(&window);
        let id = window_state(&window).unwrap().id;
        for pressed in 0..3 {
            if pressed > 0 {
                desk.state().toggle_focused_app_always_float();
            }
            let layouts = &desk.data.state.workspaces[0].layouts;
            let has = layouts.iter().filter(|(_, l)| l.tracks(id));
            let has: Vec<_> = has.map(|(name, _)| name.as_str()).collect();
            assert_eq!(has, ["DP-2"], "pressed {pressed} times");
        }
    });
}
