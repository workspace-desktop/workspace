//! A tile goes fullscreen, or is maximised, on a workspace of its own and comes back.
use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
use smithay::wayland::shell::xdg::ToplevelState;

use super::*;
use crate::layout::WinId;

/// The layouts with tiles.
const TILING: [&str; 9] = [
    "tiled",
    "rows",
    "spiral",
    "dwindle",
    "stack",
    "mixed",
    "mixed-rows",
    "smeary",
    "smeary-vertical",
];

/// Where a window is, and the size its app was asked for.
type Seen = (Option<Point<i32, Logical>>, (i32, i32));

/// The windows in the order of the layout, its tiles, and what each window is like.
#[derive(Debug, PartialEq)]
struct Places {
    order: Vec<WinId>,
    tiles: Vec<(WinId, Rectangle<i32, Logical>)>,
    windows: Vec<Seen>,
}

impl Places {
    /// A strip that has scrolled is still the same.
    fn unscrolled(mut self) -> Self {
        let start = self.tiles[0].1.loc;
        for (_, rect) in &mut self.tiles {
            rect.loc -= start;
        }
        for (at, _) in &mut self.windows {
            *at = None;
        }
        self
    }
}

/// The middle of the main screen.
const MIDDLE: (f64, f64) = (640.0, 400.0);

/// Windows on one screen, which is the main one unless a test says otherwise.
struct Tiles {
    desk: Desk,
    windows: Vec<Window>,
    screen: &'static str,
}

impl Tiles {
    fn new(mode: &str, n: usize) -> Self {
        Self::on("DP-1", MIDDLE, mode, n)
    }

    fn on(screen: &'static str, middle: (f64, f64), mode: &str, n: usize) -> Self {
        let mut desk = Desk::new(mode);
        desk.point(middle);
        let windows = (0..n).map(|_| desk.open().1).collect();
        // To the first lane, without the way there.
        desk.state().layout_scroll_at(middle.into(), -5000.0);
        let mut tiles = Self {
            desk,
            windows,
            screen,
        };
        tiles.settle();
        tiles
    }

    /// A strip has stopped, and the app has drawn every window at the size it was asked for.
    fn settle(&mut self) {
        self.desk.glide();
        for slot in 0..self.windows.len() {
            if self.windows[slot].alive() {
                self.desk.draw(slot);
            }
        }
        self.desk.glide();
        self.desk.pump();
    }

    fn id(&self, i: usize) -> WinId {
        window_state(&self.windows[i]).unwrap().id
    }

    /// Moves what is between two tiles, if there is something at `at`.
    fn widen(&mut self, at: (f64, f64)) {
        let screen = self.screen;
        let state = self.desk.state();
        let action = state.with_layout_on(screen, |layout, space, area| {
            layout.pointer_action(space, area, at.into())
        });
        if let PointerAction::ResizeGutter { gutter } = action {
            state.resize_active_gutter(&gutter, self.screen, 0.2);
            state.flush_gutter_resize();
        }
        self.settle();
    }

    /// Scrolls a strip to window `i`.
    fn show(&mut self, i: usize) {
        let id = self.id(i);
        let state = self.desk.state();
        state.with_layout_on(self.screen, |layout, _, _| layout.focus(id));
        self.settle();
    }

    fn places(&mut self) -> Places {
        let state = self.desk.state();
        let (order, tiles) = state.with_layout_on(self.screen, |layout, space, _| {
            let items = layout.snapshot(space).items;
            let mut tiles = layout.tiles();
            tiles.sort_by_key(|(id, _)| *id);
            (items.iter().map(|(id, ..)| *id).collect(), tiles)
        });
        let sizes = &self.desk.app.sizes;
        let seen = |(i, w): (usize, &Window)| (self.desk.at(w), sizes[&i]);
        let windows = self.windows.iter().enumerate().map(seen).collect();
        Places {
            order,
            tiles,
            windows,
        }
    }

    fn leaves(&mut self, i: usize, maximised: bool) {
        let top = &self.desk.windows[i].2;
        if maximised {
            top.set_maximized();
        } else {
            top.set_fullscreen(None);
        }
        self.desk.pump();
        self.desk.draw(i);
        let state = self.desk.state();
        assert!(state.workspaces[state.active_workspace].fullscreen_home);
        assert_eq!(self.windows[i].geometry().size.w, 1280);
    }

    fn comes_back(&mut self, i: usize, maximised: bool) {
        let top = &self.desk.windows[i].2;
        if maximised {
            top.unset_maximized();
        } else {
            top.unset_fullscreen();
        }
        self.desk.pump();
        let id = self.id(i);
        let state = self.desk.state();
        assert_eq!(state.active_workspace, 0);
        assert!(!state.home_spots.contains_key(&id));
    }

    fn opens(&mut self) -> WinId {
        self.desk.point(MIDDLE);
        let window = self.desk.open().1;
        self.windows.push(window);
        self.settle();
        self.id(self.windows.len() - 1)
    }

    fn closes(&mut self, i: usize) {
        self.desk.windows[i].2.destroy();
        self.desk.windows[i].1.destroy();
        self.desk.pump();
        self.desk.state().arrange_all();
    }
}

/// Also when the user made another tile wider, and in both kinds of workspaces. `there`: the
/// user already looks at the old workspace. If not, nothing on it has moved.
#[test]
fn a_tile_has_its_old_place_after_fullscreen() {
    let play = |screen, middle: (f64, f64), mode: &str, i: usize, there: bool, maximised: bool| {
        let case = format!("{screen}, {mode}, window {i}, there {there}, maximised {maximised}");
        let mut tiles = Tiles::on(screen, middle, mode, 4);
        tiles.widen(middle);
        tiles.show(i);
        let before = tiles.places();
        tiles.leaves(i, maximised);
        if there {
            tiles.desk.state().activate_workspace(0);
            tiles.settle();
        }
        tiles.comes_back(i, maximised);
        if there {
            tiles.settle();
            assert_eq!(tiles.places().unscrolled(), before.unscrolled(), "{case}");
            return;
        }
        assert_eq!(tiles.places(), before, "{case}, right away");
        assert_eq!(tiles.desk.focused(), Some(tiles.id(i)), "{case}");
        tiles.settle();
        assert_eq!(tiles.places(), before, "{case}");
    };
    // Every pair of these comes up, not every combination: a strip takes its time.
    for (i, there) in (0..4).flat_map(|i| [(i, false), (i, true)]) {
        let config = serde_json::json!({
            "maximize": "ownWorkspace",
            "workspacesOnlyOnPrimary": (i / 2 == 1) != there,
        });
        crate::state::with_test_layout(config, || {
            for mode in TILING {
                play("DP-1", MIDDLE, mode, i, there, (i % 2 == 1) != there);
            }
        });
    }
    // The next screen has the same workspaces.
    crate::state::with_test_layout(serde_json::json!({}), || {
        for (mode, there) in [("tiled", false), ("mixed", true), ("smeary", false)] {
            play("DP-2", (1920.0, 400.0), mode, 1, there, false);
        }
    });
}

/// Two windows share a tile, one as a tab behind the other, or a lane of a strip, where the
/// user made the upper one higher.
#[test]
fn a_window_goes_back_to_the_ones_it_shared_a_tile_with() {
    for (mode, drop) in [
        ("tiled", 400.0),
        ("mixed", 400.0),
        ("smeary", 600.0),
        ("smeary", 200.0),
    ] {
        for i in 0..3 {
            for there in [false, true] {
                let case = format!("{mode}, drop at {drop}, window {i}, there {there}");
                let mut tiles = Tiles::new(mode, 3);
                tiles.show(0);
                let [first, second] = [0, 1].map(|i| tiles.windows[i].clone());
                let on = tiles.desk.state().space.element_geometry(&first).unwrap();
                let to = (f64::from(on.loc.x + on.size.w / 2), drop);
                tiles.desk.drag(&second, to);
                tiles.desk.button(ButtonState::Released);
                tiles.settle();
                let tabs = |tiles: &mut Tiles| {
                    let state = tiles.desk.state();
                    state.with_layout_on("DP-1", |layout, _, _| {
                        let tabs = layout.tab_bars().iter().flat_map(|bar| &bar.tabs);
                        tabs.map(|tab| (tab.win, tab.active)).collect::<Vec<_>>()
                    })
                };
                if mode == "smeary" {
                    let (heights, middle) = (tiles.places(), (to.0, 400.0));
                    tiles.widen(middle);
                    assert_ne!(tiles.places(), heights, "{case}");
                }
                tiles.show(i);
                let (before, tabs_before) = (tiles.places(), tabs(&mut tiles));
                assert_eq!(tabs_before.is_empty(), mode == "smeary", "{case}");
                let left = |i: usize| before.windows[i].0.unwrap().x;
                assert_eq!(left(0), left(1), "{case}");
                tiles.leaves(i, false);
                if there {
                    tiles.desk.state().activate_workspace(0);
                    tiles.settle();
                }
                tiles.comes_back(i, false);
                tiles.settle();
                let after = tiles.places();
                if !there {
                    assert_eq!(after, before, "{case}");
                    assert_eq!(tabs(&mut tiles), tabs_before, "{case}");
                    continue;
                }
                if mode == "smeary" {
                    assert_eq!(after.unscrolled(), before.unscrolled(), "{case}");
                    continue;
                }
                assert_eq!(after.windows, before.windows, "{case}");
                // The user looks at the other tab, and it stays in front.
                let mut expected = tabs_before;
                if i < 2 {
                    let id = tiles.id(i);
                    expected.iter_mut().for_each(|tab| tab.1 = tab.0 != id);
                }
                assert_eq!(tabs(&mut tiles), expected, "{case}");
                let front = expected.iter().find(|tab| tab.1).unwrap().0;
                let (found, _) = tiles.desk.state().window_under(to.into()).unwrap();
                assert_eq!(window_state(found).unwrap().id, front, "{case}");
            }
        }
    }
}

/// A window that floats over the tiles comes back from fullscreen. They keep the sizes the
/// user gave them.
#[test]
fn the_tiles_stay_as_they_are_while_a_float_is_fullscreen() {
    for mode in ["mixed", "smeary"] {
        let mut tiles = Tiles::new(mode, 4);
        let float = tiles.windows[3].clone();
        tiles.desk.focus(&float);
        tiles.desk.state().toggle_focused_window_float();
        tiles.settle();
        tiles.show(0);
        tiles.widen((640.0, 400.0));
        let before = tiles.places();
        tiles.leaves(3, false);
        tiles.comes_back(3, false);
        assert_eq!(tiles.places(), before, "{mode}, right away");
        tiles.settle();
        assert_eq!(tiles.places(), before, "{mode}");
        let id = tiles.id(3);
        let state = tiles.desk.state();
        assert!(state.with_layout_on("DP-1", |layout, _, _| layout.floats(id)));
    }
}

/// The next window opens beside the same one as without that: the one that got its tile last.
#[test]
fn the_next_window_opens_where_it_would_have() {
    for (mode, i) in ["tiled", "mixed", "smeary"]
        .into_iter()
        .flat_map(|mode| (0..3).map(move |i| (mode, i)))
    {
        let [stayed, left] = [false, true].map(|leaves| {
            let mut tiles = Tiles::new(mode, 3);
            // The second one goes below the first.
            let second = tiles.windows[1].clone();
            tiles.desk.drag(&second, (200.0, 700.0));
            tiles.desk.button(ButtonState::Released);
            tiles.settle();
            tiles.show(i);
            if leaves {
                tiles.leaves(i, false);
                tiles.comes_back(i, false);
            }
            tiles.opens();
            tiles.places()
        });
        assert_eq!(left, stayed, "{mode}, window {i}");
    }
}

/// The user looks at the old workspace meanwhile. Windows open and close there, or another
/// one is fullscreen too.
#[test]
fn a_tile_comes_back_among_the_windows_that_are_there() {
    for mode in TILING {
        let start = |n: usize, away: &[usize]| {
            let mut tiles = Tiles::new(mode, n);
            for i in away {
                tiles.leaves(*i, false);
                tiles.desk.state().activate_workspace(0);
            }
            let ids: Vec<_> = (0..n).map(|i| tiles.id(i)).collect();
            (tiles, ids)
        };
        let (mut tiles, ids) = start(3, &[1]);
        let new = tiles.opens();
        tiles.comes_back(1, false);
        let mut order = tiles.places().order;
        order.retain(|id| *id != new);
        assert_eq!(order, ids, "{mode}, one opened");

        let (mut tiles, ids) = start(4, &[1]);
        tiles.closes(0);
        tiles.closes(2);
        tiles.comes_back(1, false);
        assert_eq!(tiles.places().order, [ids[1], ids[3]], "{mode}, two closed");

        for [i, j] in [[0, 1], [1, 0], [1, 2], [2, 1]] {
            for back in [[i, j], [j, i]] {
                let (mut tiles, ids) = start(3, &[i, j]);
                for i in back {
                    tiles.comes_back(i, false);
                }
                let case = format!("{mode}, {i} and {j} leave, {back:?} is the way back");
                assert_eq!(tiles.places().order, ids, "{case}");
            }
        }

        let (mut tiles, _) = start(3, &[1]);
        tiles.closes(1);
        assert!(
            tiles.desk.state().home_spots.is_empty(),
            "{mode}, it closed"
        );
    }
}

/// The user has scrolled the strip to its other end when the window of the first lane is back.
/// What they look at stays where it is.
#[test]
fn a_strip_does_not_move_when_a_window_comes_back_out_of_view() {
    let mut tiles = Tiles::new("smeary", 4);
    tiles.show(0);
    tiles.leaves(0, false);
    let state = tiles.desk.state();
    state.activate_workspace(0);
    state.layout_scroll_at((640.0, 400.0).into(), 5000.0);
    tiles.settle();
    let seen = |tiles: &Tiles| [2, 3].map(|i| tiles.desk.at(&tiles.windows[i]));
    let before = seen(&tiles);
    assert_eq!(before.map(|at| at.unwrap().x), [8, 644]);
    tiles.comes_back(0, false);
    assert_eq!(seen(&tiles), before, "right away");
    tiles.settle();
    assert_eq!(seen(&tiles), before);
    assert_eq!(tiles.places().order, [0, 1, 2, 3].map(|i| tiles.id(i)));
}

/// The only window of a strip has a lane as wide as the user made it when there were two.
#[test]
fn a_lane_of_its_own_width_keeps_that_without_company() {
    let mut tiles = Tiles::new("smeary", 2);
    tiles.widen((640.0, 400.0));
    tiles.closes(1);
    let before = tiles.places();
    assert_ne!(before.windows[0].1 .0, 628);
    tiles.leaves(0, false);
    tiles.comes_back(0, false);
    assert_eq!(tiles.places().tiles, before.tiles);
}

/// A dialog floats, unless the user has made it a tile. It still is one afterwards.
#[test]
fn a_dialog_that_is_a_tile_stays_one() {
    for (mode, there) in [
        ("mixed", false),
        ("mixed", true),
        ("smeary", false),
        ("smeary", true),
    ] {
        let mut tiles = Tiles::new(mode, 2);
        let (slot, dialog) = tiles.desk.create_over(Some(0));
        tiles.desk.draw(slot);
        tiles.windows.push(dialog.clone());
        tiles.settle();
        let id = tiles.id(slot);
        let floats = |tiles: &mut Tiles| {
            let state = tiles.desk.state();
            state.with_layout_on("DP-1", |layout, _, _| layout.floats(id))
        };
        assert!(floats(&mut tiles), "{mode}");
        tiles.desk.focus(&dialog);
        tiles.desk.state().toggle_focused_window_float();
        tiles.settle();
        assert!(!floats(&mut tiles), "{mode}");
        tiles.leaves(slot, false);
        if there {
            tiles.desk.state().activate_workspace(0);
            tiles.settle();
        }
        tiles.comes_back(slot, false);
        tiles.settle();
        assert!(!floats(&mut tiles), "{mode}, there {there}");
    }
}

/// The user goes to the other end of a strip, and the window there is fullscreen before the
/// strip has arrived. It is where it was going afterwards.
#[test]
fn a_strip_has_arrived_when_its_window_is_back() {
    for (from, to) in [(0, 3), (3, 0)] {
        let mut tiles = Tiles::new("smeary", 4);
        tiles.show(from);
        let id = tiles.id(to);
        let state = tiles.desk.state();
        state.with_layout_on("DP-1", |layout, _, _| layout.focus(id));
        assert!(state.layout_anim_active());
        tiles.leaves(to, false);
        tiles.comes_back(to, false);
        assert!(!tiles.desk.state().layout_anim_active());
        assert_eq!(tiles.desk.focused(), Some(id), "to {to}");
        let after = tiles.places();
        let mut stayed = Tiles::new("smeary", 4);
        stayed.show(from);
        stayed.show(to);
        assert_eq!(after, stayed.places(), "to {to}");
    }
}

/// An app goes fullscreen by itself while the user is at other lanes. When its window is back
/// the strip has scrolled to it, as if the user had gone there.
#[test]
fn a_strip_scrolls_to_a_window_that_was_out_of_view() {
    let mut tiles = Tiles::new("smeary", 4);
    tiles.show(0);
    tiles.leaves(2, false);
    tiles.comes_back(2, false);
    tiles.settle();
    let after = tiles.places();
    let mut scrolled = Tiles::new("smeary", 4);
    scrolled.show(0);
    scrolled.show(2);
    assert_eq!(after, scrolled.places());
}

/// Another window closes meanwhile or is sent there, so all of them get a new place. The one
/// that comes back is in front of them and has the keyboard.
#[test]
fn a_window_that_is_back_has_the_keyboard() {
    for (mode, sent) in TILING.into_iter().flat_map(|m| [(m, false), (m, true)]) {
        let case = format!("{mode}, one is sent {sent}");
        let mut tiles = Tiles::new(mode, 4);
        tiles.show(1);
        tiles.leaves(1, false);
        if sent {
            let state = tiles.desk.state();
            let (home, last) = (state.active_workspace, state.workspaces.len() - 1);
            state.activate_workspace(last as u32);
            tiles.opens();
            let window = tiles.windows[4].clone();
            let state = tiles.desk.state();
            state.move_window_to_workspace(&window, 0);
            state.activate_workspace(home as u32);
        } else {
            tiles.closes(0);
        }
        tiles.comes_back(1, false);
        let id = tiles.id(1);
        assert_eq!(tiles.desk.focused(), Some(id), "{case}");
        tiles.settle();
        let state = tiles.desk.state();
        let rect = state.space.element_geometry(&tiles.windows[1]).unwrap();
        let middle = (rect.loc.x + rect.size.w / 2, rect.loc.y + rect.size.h / 2);
        let (front, _) = tiles
            .desk
            .state()
            .window_under(Point::from(middle).to_f64())
            .unwrap();
        assert_eq!(window_state(front).unwrap().id, id, "{case}");
    }
}

/// A window that floats over the tiles is still in front of them when one of them is back.
#[test]
fn a_float_stays_in_front_of_a_tile_that_is_back() {
    for mode in ["mixed", "smeary"] {
        let mut tiles = Tiles::new(mode, 4);
        let float = tiles.windows[3].clone();
        tiles.desk.focus(&float);
        tiles.desk.state().toggle_focused_window_float();
        tiles.settle();
        tiles.show(1);
        tiles.leaves(1, false);
        tiles.closes(0);
        tiles.comes_back(1, false);
        let state = tiles.desk.state();
        assert_eq!(state.space.elements().last(), Some(&float), "{mode}");
        assert_eq!(tiles.desk.focused(), Some(tiles.id(1)), "{mode}");
    }
}

/// The app ends its fullscreen while the lock screen or a system prompt is up. The window is
/// at its old place when that is over.
#[test]
fn a_window_that_comes_back_behind_the_lock_screen_has_its_old_place() {
    let ways = [(false, false), (true, false), (false, true), (true, true)];
    for mode in TILING.into_iter().chain(["chill", "floating"]) {
        let floating = !TILING.contains(&mode);
        // The others of a floating group come together when the user sees them without it.
        for (there, prompt) in ways.into_iter().filter(|(there, _)| !(floating && *there)) {
            let case = format!("{mode}, there {there}, prompt {prompt}");
            let mut tiles = Tiles::new(mode, 4);
            tiles.show(1);
            let before = tiles.places();
            tiles.leaves(1, false);
            if there {
                tiles.desk.state().activate_workspace(0);
                tiles.settle();
            }
            let surface = tiles.windows[0].toplevel().unwrap().wl_surface().clone();
            let state = tiles.desk.state();
            if prompt {
                state.apply_modal(Some(surface));
            } else {
                state.lock.active = Some(1);
                state.lock.restore = Some(surface);
            }
            tiles.desk.windows[1].2.unset_fullscreen();
            tiles.desk.pump();
            if !there {
                let active = |s: &mut ToplevelState| s.states.contains(State::Activated);
                let top = tiles.windows[1].toplevel().unwrap();
                assert!(!top.with_pending_state(active), "{case}, it is hidden");
            }
            let id = tiles.id(1);
            let state = tiles.desk.state();
            let listed = state.shared.windows_snapshot();
            let listed = listed.iter().find(|w| w.id == id as u32).unwrap();
            assert_eq!(listed.workspace, 0, "{case}");
            if prompt {
                state.apply_modal(None);
            } else {
                state.end_lock();
            }
            assert_eq!(state.active_workspace, 0, "{case}");
            if !there {
                assert_eq!(tiles.desk.focused(), Some(tiles.id(1)), "{case}");
            }
            tiles.settle();
            let after = tiles.places();
            if there && mode.starts_with("smeary") {
                assert_eq!(after.unscrolled(), before.unscrolled(), "{case}");
            } else if floating {
                let at = |all: &Places| all.windows.iter().map(|w| w.0).collect::<Vec<_>>();
                assert_eq!(at(&after), at(&before), "{case}");
            } else {
                assert_eq!(after, before, "{case}");
            }
        }
    }
}

/// The window left while every window floated there. The user has switched to tiles since then,
/// and it is one of them.
#[test]
fn a_window_that_only_floated_with_the_others_is_a_tile() {
    for (mode, there) in [
        ("mixed", false),
        ("mixed", true),
        ("smeary", false),
        ("smeary", true),
    ] {
        let mut tiles = Tiles::new("floating", 2);
        tiles.leaves(1, false);
        let state = tiles.desk.state();
        state.set_workspace_layout(0, LayoutKind::from_mode(mode).unwrap());
        if there {
            state.activate_workspace(0);
            tiles.settle();
        }
        tiles.comes_back(1, false);
        tiles.settle();
        let ids = [0, 1].map(|i| tiles.id(i));
        let tiled = tiles.places().tiles.into_iter().map(|(id, _)| id);
        assert_eq!(tiled.collect::<Vec<_>>(), ids, "{mode}, there {there}");
    }
}

/// A group of floating windows that the user has pulled apart stays like that.
#[test]
fn a_floating_group_stays_as_the_user_left_it() {
    let mut tiles = Tiles::new("chill", 3);
    let first = tiles.windows[0].clone();
    tiles.desk.drag(&first, (60.0, 120.0));
    tiles.desk.button(ButtonState::Released);
    tiles.settle();
    let at = |tiles: &Tiles| [0, 1, 2].map(|i| tiles.desk.at(&tiles.windows[i]));
    let before = at(&tiles);
    tiles.leaves(1, false);
    tiles.comes_back(1, false);
    tiles.settle();
    assert_eq!(at(&tiles), before);
}

/// A monitor sleeps and is back. The tiles on it have the sizes and the order that the user gave
/// them, and so do those on the other one. `hidden`: the user looks at them meanwhile, and at
/// another workspace when the monitor is back.
#[test]
fn tiles_have_their_places_when_their_monitor_is_back() {
    let screens = [("DP-1", 0.0), ("DP-2", 1280.0)];
    let play = |mode: &str, at: usize, hidden: bool, main_only: bool| {
        let case = format!("{mode}, {}, hidden {hidden}, {main_only}", screens[at].0);
        let ((name, x), (other, next)) = (screens[at], screens[1 - at]);
        let mut tiles = Tiles::on(name, (x + 640.0, 400.0), mode, 4);
        for _ in 0..2 {
            tiles.desk.point((next + 640.0, 400.0));
            let window = tiles.desk.open().1;
            tiles.windows.push(window);
        }
        // The other workspace has the same layout. The windows of the screen that stays go
        // through it when that has workspaces for a while.
        let kind = LayoutKind::from_mode(mode).unwrap();
        tiles.desk.state().set_workspace_layout(1, kind);
        tiles.settle();
        // The second one goes below the first, which gets wider.
        let second = tiles.windows[1].clone();
        tiles.desk.drag(&second, (x + 200.0, 700.0));
        tiles.desk.button(ButtonState::Released);
        tiles.settle();
        tiles.widen((x + 640.0, 400.0));
        tiles.screen = other;
        tiles.widen((next + 640.0, 400.0));
        let beside = tiles.places();
        tiles.screen = name;
        tiles.show(0);
        let before = tiles.places();
        for round in 0..2 {
            let gone = tiles.desk.screen_goes(name, Some(other));
            tiles.settle();
            if hidden {
                tiles.desk.state().activate_workspace(1);
                tiles.settle();
            }
            let state = tiles.desk.state();
            state.displays.primary = Some("DP-1".into());
            state.space.map_output(&gone, gone.current_location());
            state.return_away();
            state.arrange_all();
            tiles.desk.pump();
            tiles.desk.state().activate_workspace(0);
            tiles.settle();
            let after = tiles.places();
            let case = format!("{case}, round {round}");
            assert_eq!(after.order, before.order, "{case}");
            // A strip can have scrolled to a window that came back.
            assert_eq!(beside_tiles(&after), beside_tiles(&before), "{case}");
            tiles.screen = other;
            let now = tiles.places();
            assert_eq!(now.order, beside.order, "{case}");
            // A strip there has scrolled to the windows that came.
            assert_eq!(beside_tiles(&now), beside_tiles(&beside), "{case}");
            tiles.screen = name;
        }
    };
    for main_only in [false, true] {
        let config = serde_json::json!({ "workspacesOnlyOnPrimary": main_only });
        crate::state::with_test_layout(config, || {
            for mode in TILING {
                for (at, hidden) in [(0, false), (0, true), (1, false), (1, true)] {
                    play(mode, at, hidden, main_only);
                }
            }
        });
    }
}

fn beside_tiles(places: &Places) -> Vec<(WinId, Rectangle<i32, Logical>)> {
    let start = places.tiles[0].1.loc;
    let tiles = places.tiles.iter();
    tiles
        .map(|(id, rect)| (*id, Rectangle::new(rect.loc - start, rect.size)))
        .collect()
}

/// The same for windows that float, in the group of Chill too: they are where they were.
#[test]
fn a_group_has_its_places_when_its_monitor_is_back() {
    for (mode, full) in [("chill", false), ("chill", true), ("floating", false)] {
        for (name, other, x) in [("DP-1", "DP-2", 0.0), ("DP-2", "DP-1", 1280.0)] {
            for hidden in [false, true] {
                let case = format!("{mode}, full {full}, {name}, hidden {hidden}");
                let mut tiles = Tiles::on(name, (x + 640.0, 400.0), mode, 4);
                let sizes = [(300, 200), (400, 300), (250, 350), (350, 250)];
                for (slot, size) in sizes.into_iter().enumerate() {
                    let grow = if full { 300 } else { 0 };
                    let window = tiles.windows[slot].clone();
                    tiles.desk.ask(&window, (size.0 + grow, size.1 + grow));
                    tiles.desk.draw(slot);
                }
                tiles.desk.state().arrange_all();
                let last = tiles.windows[3].clone();
                tiles.desk.drag(&last, (x + 100.0, 200.0));
                tiles.desk.button(ButtonState::Released);
                tiles.settle();
                let before = tiles.places().windows;
                let gone = tiles.desk.screen_goes(name, Some(other));
                tiles.settle();
                if hidden {
                    tiles.desk.state().activate_workspace(1);
                }
                let state = tiles.desk.state();
                state.displays.primary = Some("DP-1".into());
                state.space.map_output(&gone, gone.current_location());
                state.return_away();
                state.arrange_all();
                tiles.desk.pump();
                tiles.desk.state().activate_workspace(0);
                tiles.settle();
                assert_eq!(tiles.places().windows, before, "{case}");
            }
        }
    }
}

/// The bar starts again, so it is gone for a moment. Windows that do not fit on the screen
/// together are where they were before that, also where the user has put them. One that the
/// user `moves` meanwhile stays there.
#[test]
fn a_full_group_stays_when_the_bar_starts_again() {
    type Case = ([(i32, i32); 3], (usize, (f64, f64)));
    let cases: [Case; 2] = [
        ([(860, 500), (800, 480), (660, 280)], (1, (463.0, 319.0))),
        ([(800, 500), (560, 360), (460, 260)], (1, (328.0, 398.0))),
    ];
    for ((sizes, drag), moves) in cases.map(|c| [(c, false), (c, true)]).concat() {
        let case = format!("{sizes:?}, moves {moves}");
        let mut tiles = Tiles::new("chill", 3);
        let (surface, bar) = tiles.desk.bar(40);
        for (slot, size) in sizes.into_iter().enumerate() {
            let window = tiles.windows[slot].clone();
            tiles.desk.ask(&window, size);
            tiles.desk.draw(slot);
        }
        tiles.settle();
        let drop = |tiles: &mut Tiles, i: usize, to| {
            let window = tiles.windows[i].clone();
            tiles.desk.drag(&window, to);
            tiles.desk.button(ButtonState::Released);
            tiles.settle();
        };
        drop(&mut tiles, drag.0, drag.1);
        let at = |tiles: &Tiles| [0, 1, 2].map(|i| tiles.desk.at(&tiles.windows[i]));
        let before = at(&tiles);
        bar.destroy();
        surface.destroy();
        tiles.desk.pump();
        tiles.desk.state().arrange_all();
        tiles.settle();
        let without = at(&tiles);
        assert_ne!(without, before, "{case}: the bar makes no difference");
        if moves {
            // Chill can put it back to where it was.
            let places = [(700.0, 300.0), (1100.0, 700.0), (200.0, 100.0)];
            for (i, to) in [2, 1, 0].into_iter().flat_map(|i| places.map(|to| (i, to))) {
                if at(&tiles) == without {
                    drop(&mut tiles, i, to);
                }
            }
            assert_ne!(at(&tiles), without, "{case}: nothing moved");
        }
        tiles.desk.bar(40);
        tiles.settle();
        assert_eq!(at(&tiles) == before, !moves, "{case}");
    }
}

impl Tiles {
    /// Windows below a bar that do not fit there together, where the user has put them.
    fn full_group() -> (Self, (WlSurface, ZwlrLayerSurfaceV1)) {
        let mut tiles = Self::new("chill", 3);
        let bar = tiles.desk.bar(40);
        for (slot, size) in [(860, 500), (800, 480), (660, 280)].into_iter().enumerate() {
            let window = tiles.windows[slot].clone();
            tiles.desk.ask(&window, size);
            tiles.desk.draw(slot);
        }
        tiles.settle();
        let window = tiles.windows[1].clone();
        tiles.desk.drag(&window, (463.0, 319.0));
        tiles.desk.button(ButtonState::Released);
        tiles.settle();
        (tiles, bar)
    }

    fn bar_goes(&mut self, (surface, bar): (WlSurface, ZwlrLayerSurfaceV1)) {
        bar.destroy();
        surface.destroy();
        self.desk.pump();
        self.desk.state().arrange_all();
    }

    fn group_at(&self) -> [Point<i32, Logical>; 3] {
        [0, 1, 2].map(|i| self.desk.at(&self.windows[i]).unwrap())
    }
}

/// The bar starts again while an app opens so many windows that the group has to wait before it
/// moves. It is where it was all the same.
#[test]
fn a_full_group_that_had_to_wait_stays_when_the_bar_starts_again() {
    // What is left can be enough to look at the group, and not to move it, or to move it, and not
    // to look at it once more.
    for left in [0, 1, 9, 10, 11, 20, 50, 100, 1000] {
        let (mut tiles, bar) = Tiles::full_group();
        let before = tiles.group_at();
        crate::layout::chill::spend_burst(Some(left));
        tiles.bar_goes(bar);
        assert_eq!(tiles.group_at() == before, left < 10, "{left}: it waits");
        crate::layout::chill::spend_burst(None);
        tiles.settle();
        assert_ne!(tiles.group_at(), before, "{left}: the bar is no difference");
        tiles.desk.bar(40);
        tiles.settle();
        assert_eq!(tiles.group_at(), before, "{left}");
    }
}

/// The bar starts again while the user has a window in hand. They drop it where the bar was. It
/// is not below the bar when that is back.
#[test]
fn a_window_that_was_dropped_without_the_bar_is_not_below_it() {
    for x in [60.0, 380.0, 700.0] {
        for i in 0..3 {
            let (mut tiles, bar) = Tiles::full_group();
            let window = tiles.windows[i].clone();
            tiles.desk.drag(&window, (700.0, 300.0));
            tiles.bar_goes(bar);
            tiles.desk.point((x, 48.0));
            tiles.desk.button(ButtonState::Released);
            tiles.settle();
            tiles.desk.bar(40);
            tiles.settle();
            let at = tiles.group_at();
            let clear = at.iter().all(|at| at.y >= 40);
            assert!(clear, "window {i} at {x}: {at:?}");
        }
    }
}

/// A monitor sleeps while the user looks at another workspace. They have let one of its tiles
/// float before that. The others have the sizes that the user gave them.
#[test]
fn tiles_keep_their_sizes_when_one_floats_meanwhile() {
    let play = |hidden: bool| {
        let mut tiles = Tiles::on("DP-2", (1920.0, 400.0), "mixed", 4);
        tiles.widen((1920.0, 400.0));
        let gone = tiles.desk.screen_goes("DP-2", Some("DP-1"));
        tiles.settle();
        let last = tiles.windows[3].clone();
        tiles.desk.focus(&last);
        tiles.desk.state().toggle_focused_window_float();
        tiles.settle();
        tiles.back(&gone, hidden);
        tiles.places().tiles
    };
    let tiles = play(false);
    assert_eq!(tiles.len(), 3);
    assert_ne!(tiles[0].1.size.w, tiles[1].1.size.w, "{tiles:?}");
    let sizes = |tiles: Vec<(_, Rectangle<i32, Logical>)>| tiles.into_iter().map(|t| t.1);
    assert!(sizes(play(true)).eq(sizes(tiles)));
}

impl Tiles {
    /// Four windows in two tiles, each with two tabs.
    fn tabs(name: &'static str, x: f64, mode: &str) -> Self {
        let mut tiles = Self::on(name, (x + 640.0, 400.0), mode, 4);
        for (dragged, onto) in [(1, 0), (3, 2)] {
            let (id, window) = (tiles.id(onto), tiles.windows[dragged].clone());
            let state = tiles.desk.state();
            let tile = state.with_layout_on(name, |layout, _, _| layout.tile_of(id));
            let tile = tile.unwrap().to_f64();
            tiles.desk.drag(&window, tile.loc.into());
            let middle = tile.loc + Point::from((tile.size.w / 2.0, tile.size.h / 2.0));
            tiles.desk.point((middle.x, middle.y));
            tiles.desk.button(ButtonState::Released);
            tiles.settle();
        }
        assert_eq!(tiles.fronts().len(), 2, "{mode}");
        tiles
    }

    /// The window in front in each tile with tabs, which lies over the others.
    fn fronts(&mut self) -> Vec<usize> {
        let screen = self.screen;
        let number = |id| (0..self.windows.len()).find(|i| self.id(*i) == id).unwrap();
        let layout = self.desk.data.state.workspaces[0].layout(screen).unwrap();
        let stacks = layout.tab_bars().iter().map(|bar| {
            let front = bar.tabs.iter().find(|tab| tab.active).unwrap().win;
            let order = self.desk.data.state.space.elements();
            let order: Vec<_> = order.map(|w| window_state(w).unwrap().id).collect();
            let height = |id| order.iter().position(|o| *o == id);
            let mut tabs = bar.tabs.iter();
            assert!(
                tabs.all(|tab| height(tab.win) <= height(front)),
                "{order:?}"
            );
            number(front)
        });
        let mut stacks: Vec<_> = stacks.collect();
        stacks.sort_unstable();
        stacks
    }

    /// The user goes to window `i`, which comes to the front.
    fn to_front(&mut self, i: usize) {
        let window = self.windows[i].clone();
        self.desk.focus(&window);
        self.desk.state().space.raise_element(&window, true);
        self.settle();
    }

    /// The window that a click at `at` goes to.
    fn under(&self, at: (f64, f64)) -> Option<WinId> {
        let (window, _) = self.desk.data.state.window_under(at.into())?;
        window_state(window).map(|s| s.id)
    }

    /// The monitor that went is back. `hidden`: the user looks at another workspace meanwhile.
    fn back(&mut self, gone: &Output, hidden: bool) {
        if hidden {
            self.desk.state().activate_workspace(1);
            self.settle();
        }
        let state = self.desk.state();
        state.displays.primary = Some("DP-1".into());
        state.space.map_output(gone, gone.current_location());
        state.return_away();
        state.arrange_all();
        self.desk.pump();
        self.desk.state().activate_workspace(0);
        self.settle();
    }
}

/// A monitor sleeps and is back. In each tile the tab is in front that was in front before, or
/// the one with the keyboard: the last that the user has `gone_to` meanwhile.
#[test]
fn the_tab_in_front_is_there_again_when_its_monitor_is_back() {
    for mode in ["tiled", "mixed"] {
        for (name, other, x) in [("DP-1", "DP-2", 0.0), ("DP-2", "DP-1", 1280.0)] {
            for (front, gone_to) in [
                ([0, 2], &[][..]),
                ([0, 3], &[]),
                ([1, 2], &[]),
                ([1, 3], &[]),
                ([1, 3], &[0]),
                ([0, 3], &[1]),
                ([0, 2], &[3]),
                // The tab behind the one in front was on top of it meanwhile.
                ([0, 2], &[1, 2]),
                ([1, 3], &[2, 0, 3]),
            ] {
                for hidden in [false, true] {
                    let case = format!("{mode}, {name}, {front:?}, {gone_to:?}, hidden {hidden}");
                    let mut tiles = Tiles::tabs(name, x, mode);
                    for i in front {
                        let window = tiles.windows[i].clone();
                        tiles.desk.focus(&window);
                        tiles.desk.state().space.raise_element(&window, true);
                        tiles.settle();
                    }
                    assert_eq!(tiles.fronts(), front, "{case}");
                    let gone = tiles.desk.screen_goes(name, Some(other));
                    tiles.settle();
                    let mut after = front;
                    for i in gone_to {
                        let window = tiles.windows[*i].clone();
                        tiles.desk.focus(&window);
                        tiles.desk.state().space.raise_element(&window, true);
                    }
                    if let Some(i) = gone_to.last() {
                        after[i / 2] = *i;
                    }
                    let typed_in = tiles.desk.focused();
                    tiles.back(&gone, hidden);
                    assert_eq!(tiles.fronts(), after, "{case}");
                    assert_eq!(tiles.desk.focused(), typed_in, "{case}");
                }
            }
        }
    }
}

/// Every window fills the screen, and an older one is in front. It has the keyboard and is under
/// the pointer when its monitor is back, when a bar comes or goes, and when the layout changes.
#[test]
fn the_window_in_front_of_a_full_screen_stays_there() {
    let on = |name: &'static str, x: f64, mode: &str, front: usize| {
        let mut tiles = Tiles::on(name, (x + 640.0, 400.0), mode, 3);
        tiles.to_front(front);
        tiles
    };
    let stack = LayoutKind::from_mode("stack").unwrap();
    let mut wrong = Vec::new();
    let mut look = |tiles: &Tiles, x: f64, front: usize, case: String| {
        let seen = tiles.under((x + 640.0, 400.0));
        if [seen, tiles.desk.focused()] != [Some(tiles.id(front)); 2] {
            wrong.push(case);
        }
    };
    for (name, other, x) in [("DP-1", "DP-2", 0.0), ("DP-2", "DP-1", 1280.0)] {
        for (front, gone_to) in [(0, None), (1, None), (2, None), (2, Some(0)), (0, Some(1))] {
            for hidden in [false, true] {
                let mut tiles = on(name, x, "stack", front);
                let gone = tiles.desk.screen_goes(name, Some(other));
                tiles.settle();
                if let Some(i) = gone_to {
                    tiles.to_front(i);
                }
                tiles.back(&gone, hidden);
                let case = format!("{name}, {front}, {gone_to:?}, hidden {hidden}");
                look(&tiles, x, gone_to.unwrap_or(front), case);
            }
        }
    }
    for front in 0..3 {
        let mut tiles = on("DP-1", 0.0, "stack", front);
        let bar = tiles.desk.bar(40);
        tiles.settle();
        look(&tiles, 0.0, front, format!("a bar comes, {front}"));
        tiles.to_front(front);
        tiles.bar_goes(bar);
        tiles.settle();
        look(&tiles, 0.0, front, format!("a bar goes, {front}"));

        let mut tiles = on("DP-1", 0.0, "rows", front);
        tiles.desk.state().set_workspace_layout(0, stack);
        tiles.desk.pump();
        tiles.settle();
        look(&tiles, 0.0, front, format!("another layout, {front}"));

        // Only the main screen has workspaces from now on, so the windows of the other
        // workspace on the second one come to this one.
        crate::state::with_test_layout(serde_json::json!({}), || {
            let mut tiles = on("DP-2", 1280.0, "stack", front);
            tiles.desk.state().set_workspace_layout(1, stack);
            tiles.desk.state().activate_workspace(1);
            tiles.settle();
            let config = serde_json::json!({ "workspacesOnlyOnPrimary": true });
            crate::state::change_test_layout(config);
            tiles.desk.state().arrange_all();
            tiles.settle();
            // The user was in no window.
            let window = tiles.windows[front].clone();
            tiles.desk.focus(&window);
            look(&tiles, 1280.0, front, format!("reclaimed, {front}"));
        });
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A tile is fullscreen while its monitor comes back, so there are no tab bars. The tab in front
/// lies over the others all the same when that ends.
#[test]
fn the_tab_in_front_is_there_when_a_tile_ends_its_fullscreen() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false, "maximize": "inPlace"});
    crate::state::with_test_layout(config, || {
        for mode in ["tiled", "mixed"] {
            for (full, hidden) in [(1, false), (1, true), (3, false), (3, true)] {
                let case = format!("{mode}, {full} is fullscreen, hidden {hidden}");
                let mut tiles = Tiles::tabs("DP-1", 0.0, mode);
                tiles.to_front(1);
                tiles.to_front(3);
                tiles.desk.windows[full].2.set_fullscreen(None);
                tiles.settle();
                let gone = tiles.desk.screen_goes("DP-1", Some("DP-2"));
                tiles.settle();
                for i in [0, 2, full] {
                    tiles.to_front(i);
                }
                tiles.back(&gone, hidden);
                assert!(crate::layout::is_fullscreen(&tiles.windows[full]), "{case}");
                let middle = (640.0, 400.0);
                assert_eq!(tiles.under(middle), Some(tiles.id(full)), "{case}");
                tiles.desk.windows[full].2.unset_fullscreen();
                tiles.settle();
                assert_eq!(tiles.fronts(), [1, 3], "{case}");
            }
        }
    });
}

/// The user goes to another lane while the monitor of the strip sleeps. That one is in view.
#[test]
fn the_lane_with_the_keyboard_is_in_view_when_its_monitor_is_back() {
    for mode in ["smeary", "smeary-vertical"] {
        for (name, other, x) in [("DP-1", "DP-2", 0.0), ("DP-2", "DP-1", 1280.0)] {
            for (from, to) in [(0, 3), (3, 0), (1, 1), (0, 1)] {
                for hidden in [false, true] {
                    let case = format!("{mode}, {name}, {from} to {to}, hidden {hidden}");
                    let mut tiles = Tiles::on(name, (x + 640.0, 400.0), mode, 4);
                    let first = tiles.windows[from].clone();
                    tiles.desk.focus(&first);
                    tiles.settle();
                    let gone = tiles.desk.screen_goes(name, Some(other));
                    tiles.settle();
                    let window = tiles.windows[to].clone();
                    tiles.desk.focus(&window);
                    tiles.back(&gone, hidden);
                    assert_eq!(tiles.desk.focused(), Some(tiles.id(to)), "{case}");
                    let screen = Rectangle::new((x as i32, 0).into(), (1280, 800).into());
                    let tile = tiles.places().tiles[to].1;
                    assert!(screen.contains_rect(tile), "{case}: {tile:?}");
                }
            }
        }
    }
}

/// The windows were tabs, and the layout has no tabs any more: each has a tile of its own, in
/// the same order.
#[test]
fn tabs_are_tiles_in_a_layout_without_tabs() {
    let play = |kind: &str, hidden: bool, reclaimed: bool| {
        let case = format!("{kind}, hidden {hidden}, reclaimed {reclaimed}");
        let mut tiles = Tiles::tabs("DP-2", 1280.0, "tiled");
        let to = LayoutKind::from_mode(kind).unwrap();
        if reclaimed {
            // The other workspace has this layout, and only the main screen has workspaces now.
            tiles.desk.state().set_workspace_layout(1, to);
            tiles.desk.state().activate_workspace(1);
            tiles.settle();
            let config = serde_json::json!({ "workspacesOnlyOnPrimary": true });
            crate::state::change_test_layout(config);
            tiles.desk.state().arrange_all();
            tiles.desk.pump();
        } else {
            let gone = tiles.desk.screen_goes("DP-2", Some("DP-1"));
            tiles.settle();
            tiles.desk.state().set_workspace_layout(0, to);
            tiles.settle();
            tiles.back(&gone, hidden);
        }
        tiles.settle();
        let ids = [0, 1, 2, 3].map(|i| tiles.id(i));
        let state = tiles.desk.state();
        let order = state.with_layout_on("DP-2", |layout, space, _| {
            assert_eq!(layout.tiles().len(), 4, "{case}");
            let items = layout.snapshot(space).items;
            items.iter().map(|(id, ..)| *id).collect::<Vec<_>>()
        });
        assert_eq!(order, ids, "{case}");
        let on: Vec<_> = {
            let space = &tiles.desk.data.state.space;
            let rects = tiles
                .windows
                .iter()
                .map(|w| space.element_geometry(w).unwrap());
            rects.collect()
        };
        for (i, one) in on.iter().enumerate() {
            assert!(one.loc.x >= 1280, "{case}, window {i}: {one:?}");
            let mut others = on[..i].iter();
            let apart = others.all(|other| !other.overlaps(*one));
            assert!(kind == "stack" || apart, "{case}, window {i}: {on:?}");
        }
    };
    for kind in ["rows", "spiral", "dwindle", "stack", "mixed-rows"] {
        for (hidden, reclaimed) in [(false, false), (true, false), (false, true)] {
            crate::state::with_test_layout(serde_json::json!({}), || {
                play(kind, hidden, reclaimed);
            });
        }
    }
}
