//! A window of a Chill group fills the screen, on a workspace of its own or in place, and ends
//! that.
use super::*;
use crate::state::with_test_layout;

type Rect = Rectangle<i32, Logical>;

fn bottom(rect: Rect) -> i32 {
    rect.loc.y + rect.size.h
}

/// The middles of the two screens.
const MAIN: (f64, f64) = (640.0, 400.0);
const SIDE: (f64, f64) = (1920.0, 400.0);

/// Three windows that fit beside each other and are all different.
const THREE: [(i32, i32); 3] = [(300, 200), (200, 300), (250, 100)];

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum How {
    Fullscreen,
    Maximised,
    /// Fullscreen, but the app does not know.
    Compositor,
}
use How::*;

/// The window gets a workspace of its own.
fn on_its_own<R>(f: impl FnOnce() -> R) -> R {
    with_test_layout(serde_json::json!({"maximize": "ownWorkspace"}), f)
}

/// It stays between the others: on the side screen because that has no workspaces, on the main
/// one by the settings. `f` gets the middle of the screen.
fn in_place(f: impl Fn((f64, f64))) {
    let config = serde_json::json!({"maximize": "inPlace", "fullscreenToNewWorkspace": false});
    with_test_layout(config, || f(MAIN));
    let config = serde_json::json!({"maximize": "ownWorkspace", "workspacesOnlyOnPrimary": true});
    with_test_layout(config, || f(SIDE));
}

/// The windows of a group, in the order in which they opened.
struct Group {
    desk: Desk,
    windows: Vec<Window>,
}

impl Group {
    /// The group on the screen with the middle `screen`.
    fn new(screen: (f64, f64), sizes: &[(i32, i32)]) -> Self {
        let mut desk = Desk::new("chill");
        desk.point(screen);
        let windows = Vec::new();
        let mut group = Self { desk, windows };
        for size in sizes {
            group.opens(*size);
        }
        group
    }

    fn opens(&mut self, size: (i32, i32)) {
        let (slot, window) = self.desk.create();
        self.windows.push(window);
        self.desk.draw_as(slot, size);
        self.settle();
    }

    fn closes(&mut self, i: usize) {
        self.desk.windows[i].2.destroy();
        self.desk.windows[i].1.destroy();
        self.desk.pump();
        self.settle();
    }

    /// The arrange that the event loop runs after a dispatch.
    fn settle(&mut self) {
        self.desk.state().arrange_all();
        self.desk.pump();
    }

    fn fills(&mut self, i: usize, how: How) {
        let top = &self.desk.windows[i].2;
        match how {
            Fullscreen => top.set_fullscreen(None),
            Maximised => top.set_maximized(),
            Compositor => self.compositor_fullscreen(i, true),
        }
        self.desk.pump();
        self.desk.draw(i);
    }

    fn ends(&mut self, i: usize, how: How) {
        let top = &self.desk.windows[i].2;
        match how {
            Fullscreen => top.unset_fullscreen(),
            Maximised => top.unset_maximized(),
            Compositor => self.compositor_fullscreen(i, false),
        }
        self.desk.pump();
        let places = |group: &Self| -> Vec<_> {
            let windows = group.windows.iter();
            windows.map(|w| group.desk.at(w)).collect()
        };
        let at = places(self);
        self.desk.draw(i);
        self.settle();
        assert_eq!(places(self), at, "nobody waits until the app has drawn");
    }

    fn compositor_fullscreen(&mut self, i: usize, on: bool) {
        let window = self.windows[i].clone();
        self.desk.state().set_compositor_fullscreen(&window, on);
    }

    /// The user looks at workspace `i`.
    fn looks_at(&mut self, i: u32) {
        self.desk.state().activate_workspace(i);
        self.desk.pump();
    }

    fn rect(&self, i: usize) -> Option<Rect> {
        self.desk
            .data
            .state
            .space
            .element_geometry(&self.windows[i])
    }

    fn rects(&self) -> Vec<Option<Rect>> {
        (0..self.windows.len()).map(|i| self.rect(i)).collect()
    }

    /// The user drags it to the top edge of the screen with the middle `screen`.
    fn dragged_to_the_top(&mut self, i: usize, screen: (f64, f64)) {
        let window = self.windows[i].clone();
        self.desk.drag(&window, (screen.0, 300.0));
        self.desk.point((screen.0, 0.0));
        self.desk.button(ButtonState::Released);
        self.desk.pump();
        self.desk.draw(i);
        assert!(self.rect(i).unwrap().size.w > 1200);
    }

    /// The first three stand somewhere on the screen, as after a switch from another layout. Two
    /// of them lie on each other.
    fn stands_apart(&mut self, screen: (f64, f64)) {
        let state = self.desk.state();
        state.set_workspace_layout(0, LayoutKind::Floating);
        for (window, x, y) in [(0, 40, 60), (1, 700, 420), (2, 600, 380)] {
            let at = (x + screen.0 as i32 - 640, y);
            state
                .space
                .map_element(self.windows[window].clone(), at, false);
        }
        state.set_workspace_layout(0, LayoutKind::Chill);
        self.settle();
        assert_eq!(self.rect(0).unwrap().loc.y, 60);
    }

    /// The windows from left to right: one row in the middle of the screen, without gaps.
    fn row(&self) -> Vec<usize> {
        self.row_on(None)
    }

    /// [`Self::row`] of the windows on the screen with the middle `screen`.
    fn row_on(&self, screen: Option<(f64, f64)>) -> Vec<usize> {
        let on = |rect: &Rect| screen.is_none_or(|s| s.0 as i32 / 1280 == rect.loc.x / 1280);
        let rects = self.rects().into_iter().enumerate();
        let mut row: Vec<_> = rects
            .filter_map(|(i, rect)| Some((i, rect.filter(on)?)))
            .collect();
        row.sort_by_key(|(_, rect)| rect.loc.x);
        for pair in row.windows(2) {
            let gap = pair[1].1.loc.x - pair[0].1.loc.x - pair[0].1.size.w;
            assert_eq!(gap, 8, "{row:?}");
        }
        for (_, rect) in &row {
            assert_eq!(rect.loc.y + rect.size.h / 2, 400, "{row:?}");
        }
        let (first, last) = (row[0].1, row[row.len() - 1].1);
        let middle = (first.loc.x + last.loc.x + last.size.w) / 2;
        assert_eq!(middle % 1280, 640, "{row:?}");
        row.into_iter().map(|(i, _)| i).collect()
    }
}

/// An app takes note of the size of its window before it draws that, and something arranges
/// meanwhile. The user can be dragging a window on the other screen until then.
#[test]
fn an_app_can_take_note_of_the_size_long_before_it_draws() {
    in_place(|screen| {
        for (how, drag) in [Fullscreen, Maximised]
            .map(|h| [(h, false), (h, true)])
            .concat()
        {
            let case = format!("{how:?}, in a drag: {drag}");
            let mut group = Group::new(screen, &THREE);
            group.fills(1, how);
            group.opens((100, 200));
            if drag {
                let other = if screen == MAIN { SIDE } else { MAIN };
                group.desk.point(other);
                let (_, window) = group.desk.open();
                group.desk.drag(&window, (other.0, 300.0));
            }
            let top = &group.desk.windows[1].2;
            match how {
                Fullscreen => top.unset_fullscreen(),
                _ => top.unset_maximized(),
            }
            group.desk.pump();
            group.desk.windows[1].0.commit();
            group.desk.pump();
            group.settle();
            if drag {
                group.desk.button(ButtonState::Released);
                group.desk.pump();
                group.settle();
            }
            let at = group.desk.at(&group.windows[1]);
            group.desk.draw(1);
            group.settle();
            assert_eq!(group.desk.at(&group.windows[1]), at, "{case}");
            let row = group.row();
            let place = |i| row.iter().position(|j| *j == i);
            assert!(
                place(0) < place(1) && place(1) < place(2),
                "{case}: {row:?}"
            );
        }
    });
}

/// Every window has its old place in the end, whether or not the user has been at the old
/// workspace meanwhile. The others close the gap there.
#[test]
fn a_window_comes_back_to_its_place_in_the_group() {
    let two_rows = [(500, 200), (500, 300), (500, 200), (400, 200)];
    on_its_own(|| {
        for sizes in [&THREE[..], &two_rows] {
            for (i, how) in (0..sizes.len()).flat_map(|i| [(i, Fullscreen), (i, Maximised)]) {
                for looks in ["at it", "at the others in between", "at the others"] {
                    let case = format!("{sizes:?}, window {i}, {how:?}, looks {looks}");
                    let mut group = Group::new(MAIN, sizes);
                    let before = group.rects();
                    group.fills(i, how);
                    assert!(group.desk.state().workspaces[1].fullscreen_home, "{case}");
                    if looks != "at it" {
                        group.looks_at(0);
                        let mut others = before.clone();
                        others[i] = None;
                        assert_ne!(group.rects(), others, "{case}");
                    }
                    if looks == "at the others in between" {
                        group.looks_at(1);
                    }
                    group.ends(i, how);
                    assert_eq!(group.rects(), before, "{case}");
                }
            }
        }
    });
}

/// Two windows leave the group one after the other and come back in any order.
#[test]
fn two_windows_come_back_to_their_places_in_the_group() {
    let sizes = [(300, 200), (200, 300), (250, 100), (100, 200)];
    let pairs = (0..4).flat_map(|a| (0..4).map(move |b| (a, b)));
    let pairs: Vec<_> = pairs.filter(|(a, b)| a != b).collect();
    on_its_own(|| {
        for (a, b) in &pairs {
            for back in [[*a, *b], [*b, *a]] {
                let mut group = Group::new(MAIN, &sizes);
                let before = group.rects();
                for i in [*a, *b] {
                    group.fills(i, Fullscreen);
                    group.looks_at(0);
                }
                for i in back {
                    group.ends(i, Fullscreen);
                }
                assert_eq!(group.rects(), before, "{a} and {b} leave, back {back:?}");
            }
        }
    });
    in_place(|screen| {
        for (a, b) in &pairs {
            for back in [[*a, *b], [*b, *a]] {
                let mut group = Group::new(screen, &sizes);
                for i in [*a, *b] {
                    group.fills(i, Maximised);
                }
                group.opens((80, 100));
                for i in back {
                    group.ends(i, Maximised);
                }
                let mut row = group.row();
                row.retain(|i| *i != 4);
                assert_eq!(row, [0, 1, 2, 3], "{a} and {b} leave, back {back:?}");
            }
        }
        // The first one closes in between, so the others move over the place of the second.
        for back in [[1, 2], [2, 1]] {
            let sizes = [(400, 200), (200, 300), (200, 100), (200, 200)];
            let mut group = Group::new(screen, &sizes);
            group.fills(1, Maximised);
            group.closes(0);
            group.fills(2, Maximised);
            for i in back {
                group.ends(i, Maximised);
            }
            assert_eq!(group.row(), [1, 2, 3], "{screen:?}, back {back:?}");
        }
    });
}

/// The second one has only the first beside it when it fills the screen. Then a third one opens
/// and the first fills the screen too.
#[test]
fn a_window_comes_back_beside_one_that_is_away_itself() {
    in_place(|screen| {
        for back in [&[0, 1][..], &[1, 0], &[0], &[1]] {
            let mut group = Group::new(screen, &THREE[..2]);
            group.fills(1, Maximised);
            group.opens(THREE[2]);
            group.fills(0, Maximised);
            for i in back {
                group.ends(*i, Maximised);
            }
            let places = group.rects().into_iter().enumerate();
            let places = places.filter_map(|(i, rect)| Some((rect?, i)));
            let mut row: Vec<_> = places.filter(|(rect, _)| rect.size.w < 1000).collect();
            row.sort_by_key(|(rect, _)| rect.loc.x);
            let row: Vec<_> = row.into_iter().map(|(_, i)| i).collect();
            let mut there: Vec<usize> = back.iter().copied().chain([2]).collect();
            there.sort();
            assert_eq!(row, there, "{screen:?}, back {back:?}");
        }
    });
}

/// Windows have opened meanwhile, so the others stand elsewhere now. Yet another one is sent
/// there just before it comes back.
#[test]
fn a_window_comes_back_together_with_another_one() {
    on_its_own(|| {
        let mut group = Group::new(MAIN, &[(150, 200); 3]);
        group.looks_at(1);
        group.opens((150, 200));
        group.looks_at(0);
        group.fills(0, Fullscreen);
        group.looks_at(0);
        for _ in 0..2 {
            group.opens((150, 200));
        }
        group.looks_at(1);
        let sent = group.windows[3].clone();
        group.desk.state().move_window_to_workspace(&sent, 0);
        group.ends(0, Fullscreen);
        assert_eq!(group.row(), [0, 1, 2, 4, 5, 3]);
    });
}

/// Another window opens, closes, or is sent there meanwhile, before or after the others have
/// closed the gap.
#[test]
fn the_group_changes_while_a_window_fills_the_screen() {
    let closed = |i: usize| (0..3).filter(|k| *k != (i + 1) % 3).collect::<Vec<_>>();
    on_its_own(|| {
        for (i, how) in (0..3).flat_map(|i| [Fullscreen, Maximised, Compositor].map(|h| (i, h))) {
            for what in ["opens", "closes", "is sent there", "is sent there later"] {
                let case = format!("window {i}, {how:?}, another one {what}");
                let mut group = Group::new(MAIN, &THREE);
                let sent = what.starts_with("is sent there");
                if sent {
                    group.looks_at(1);
                    group.opens((100, 200));
                    group.looks_at(0);
                }
                group.fills(i, how);
                match what {
                    _ if sent => {
                        if what == "is sent there later" {
                            group.looks_at(0);
                            group.looks_at(1);
                        }
                        let sent = group.windows[3].clone();
                        group.desk.state().move_window_to_workspace(&sent, 0);
                    }
                    "opens" => {
                        group.looks_at(0);
                        group.opens((100, 200));
                    }
                    _ => group.closes((i + 1) % 3),
                }
                group.ends(i, how);
                let mut row = group.row();
                match what {
                    "closes" => assert_eq!(row, closed(i), "{case}"),
                    "is sent there later" => {
                        // It joins on the side with more room.
                        row.retain(|k| *k != 3);
                        assert_eq!(row, [0, 1, 2], "{case}");
                    }
                    _ => assert_eq!(row, [0, 1, 2, 3], "{case}"),
                }
            }
        }
    });
    in_place(|screen| {
        for (i, how) in (0..3).flat_map(|i| [Fullscreen, Maximised, Compositor].map(|h| (i, h))) {
            for opens in [true, false] {
                let case = format!("{screen:?}, window {i}, {how:?}, another one opens {opens}");
                let mut group = Group::new(screen, &THREE);
                group.fills(i, how);
                let fills = group.rect(i);
                assert!(fills.unwrap().size.w > 1200, "{case}");
                if opens {
                    group.opens((100, 200));
                } else {
                    group.closes((i + 1) % 3);
                }
                assert_eq!(group.rect(i), fills, "{case}");
                group.ends(i, how);
                match (opens, i) {
                    // It opens on the side with more room.
                    (true, 0) => assert_eq!(group.row(), [3, 0, 1, 2], "{case}"),
                    (true, _) => assert_eq!(group.row(), [0, 1, 2, 3], "{case}"),
                    _ => assert_eq!(group.row(), closed(i), "{case}"),
                }
            }
        }
    });
}

/// Nobody moves when nothing else has changed, also in a group that is not in the middle.
#[test]
fn a_group_that_did_not_change_stays_where_it_is() {
    let play = |screen: (f64, f64)| {
        for (i, how) in (0..3).flat_map(|i| [Fullscreen, Maximised, Compositor].map(|h| (i, h))) {
            let mut group = Group::new(screen, &THREE);
            group.stands_apart(screen);
            let before = group.rects();
            group.fills(i, how);
            group.settle();
            group.ends(i, how);
            assert_eq!(group.rects(), before, "{screen:?}, window {i}, {how:?}");
        }
    };
    on_its_own(|| play(MAIN));
    in_place(play);
}

/// The same with two windows that fill the screen in place at the same time.
#[test]
fn two_windows_leave_a_group_as_it_is() {
    in_place(|screen| {
        for (a, b) in (0..3).flat_map(|a| (0..3).map(move |b| (a, b))) {
            for back in [[a, b], [b, a]] {
                if a == b {
                    continue;
                }
                let mut group = Group::new(screen, &THREE);
                group.stands_apart(screen);
                let before = group.rects();
                for i in [a, b] {
                    group.fills(i, Maximised);
                }
                group.ends(back[0], Maximised);
                assert_eq!(group.rect(back[0]), before[back[0]], "{screen:?}, {back:?}");
                group.ends(back[1], Maximised);
                assert_eq!(group.rects(), before, "{screen:?}, {back:?}");
            }
        }
    });
}

/// An app changes the size of its window, which moves nobody. So it is when another one is back
/// and then does not lie on it.
#[test]
fn an_app_changes_the_size_of_its_window() {
    let itself = |screen: (f64, f64)| {
        for (i, how) in (0..3).flat_map(|i| [(i, Fullscreen), (i, Maximised)]) {
            let mut group = Group::new(screen, &THREE);
            group.stands_apart(screen);
            group.desk.draw_as(i, (THREE[i].0 + 10, THREE[i].1 + 10));
            let before = group.rects();
            group.fills(i, how);
            group.ends(i, how);
            assert_eq!(group.rects(), before, "{screen:?}, window {i}, {how:?}");
        }
    };
    on_its_own(|| itself(MAIN));
    in_place(itself);
    in_place(|screen| {
        for (width, moves) in [(304, false), (400, true)] {
            let case = format!("{screen:?}, {width} wide");
            let mut group = Group::new(screen, &THREE);
            group.fills(1, Fullscreen);
            group.desk.draw_as(0, (width, 200));
            let before = group.rects();
            group.ends(1, Fullscreen);
            if moves {
                assert_eq!(group.row(), [0, 1, 2], "{case}");
            } else {
                assert_eq!(
                    [group.rect(0), group.rect(2)],
                    [before[0], before[2]],
                    "{case}"
                );
            }
            // It is an ordinary window again: nobody moves when the other one grows over it now.
            let before = group.rects();
            group.desk.draw_as(0, (450, 200));
            group.settle();
            assert_eq!(group.rects()[1..], before[1..], "{case}");
        }
        // It is larger than the screen, so there is no room for a group.
        let mut group = Group::new(screen, &[(1300, 900), (300, 200)]);
        let before = group.rect(1);
        group.fills(1, Fullscreen);
        group.desk.draw_as(0, (1290, 890));
        group.ends(1, Fullscreen);
        assert_eq!(group.rect(1), before, "{screen:?}");
    });
}

/// It grows over another one, and that gets a workspace of its own before anything else happens.
#[test]
fn an_app_makes_its_window_larger_before_another_one_leaves() {
    on_its_own(|| {
        for how in [Fullscreen, Maximised, Compositor] {
            let mut group = Group::new(MAIN, &THREE);
            group.stands_apart(MAIN);
            group.desk.draw_as(0, (800, 500));
            let before = group.rects();
            group.fills(1, how);
            group.ends(1, how);
            assert_eq!(group.rects(), before, "{how:?}");
        }
    });
}

/// An app has not drawn with the size it was asked for, and it need not ever do that.
#[test]
fn a_new_window_does_not_lie_on_one_that_was_asked_to_shrink() {
    let mut group = Group::new(MAIN, &[(600, 200)]);
    let first = group.windows[0].clone();
    group.desk.ask(&first, (200, 200));
    group.opens((300, 200));
    assert_eq!(group.row(), [0, 1]);
}

/// The same after the first one has drawn the same size as a fullscreen window and since then,
/// also when the app does not say that the last picture is a new one, or draws it while the user
/// looks at another workspace.
#[test]
fn a_window_that_kept_its_size_in_fullscreen_is_asked_to_shrink() {
    let play = |screen, says_so: bool, hidden: bool| {
        let mut group = Group::new(screen, &[(600, 200)]);
        let first = group.windows[0].clone();
        group.desk.windows[0].2.set_fullscreen(None);
        group.desk.pump();
        group.desk.draw_as(0, (600, 200));
        group.desk.windows[0].2.unset_fullscreen();
        group.desk.pump();
        if hidden {
            group.looks_at(1);
        }
        group.desk.draw_saying(0, (600, 200), says_so);
        if hidden {
            group.looks_at(0);
        }
        group.settle();
        group.desk.ask(&first, (200, 200));
        group.opens((300, 200));
        assert_eq!(group.row(), [0, 1], "{screen:?}, {says_so}, {hidden}");
    };
    in_place(|screen| {
        play(screen, true, false);
        play(screen, false, false);
        play(screen, true, true);
    });
}

/// A dialog is not part of the group, also when it fills the screen.
#[test]
fn a_dialog_fills_the_screen_too() {
    in_place(|screen| {
        let mut group = Group::new(screen, &THREE);
        group.stands_apart(screen);
        let before = group.rects();
        let (slot, window) = group.desk.create_over(Some(0));
        group.desk.draw_as(slot, (100, 80));
        group.windows.push(window);
        for i in [1, slot] {
            group.fills(i, Maximised);
        }
        group.ends(1, Maximised);
        assert_eq!(group.rects()[..3], before, "{screen:?}");
    });
}

/// A window that is alone stays where the user drops it, until the other one is back.
#[test]
fn a_window_comes_back_to_one_that_was_moved() {
    in_place(|screen| {
        let mut group = Group::new(screen, &THREE[..2]);
        group.fills(1, Fullscreen);
        let window = group.windows[0].clone();
        group.desk.drag(&window, (screen.0 - 500.0, 640.0));
        group.desk.button(ButtonState::Released);
        group.settle();
        assert_eq!(group.rect(0).unwrap().loc.y, 600, "{screen:?}");
        group.ends(1, Fullscreen);
        assert_eq!(group.row(), [0, 1], "{screen:?}");
    });
}

/// The user maximises it with a drag to the top edge. Its place is the one from before that.
#[test]
fn a_window_dragged_to_the_top_edge_comes_back_to_its_place() {
    in_place(|screen| {
        for (i, apart) in (0..3).flat_map(|i| [(i, false), (i, true)]) {
            let case = format!("{screen:?}, window {i}, apart {apart}");
            let mut group = Group::new(screen, &THREE);
            if apart {
                group.stands_apart(screen);
            }
            let before = group.rects();
            group.dragged_to_the_top(i, screen);
            group.ends(i, Maximised);
            assert_eq!(group.rects(), before, "{case}");
        }
        let mut group = Group::new(screen, &THREE);
        group.dragged_to_the_top(1, screen);
        group.closes(0);
        group.ends(1, Maximised);
        assert_eq!(group.row(), [1, 2], "{screen:?}");
    });
}

/// The same while the one at the end of the row fills the screen too, or ends that during the
/// drag.
#[test]
fn a_window_is_dragged_to_the_top_edge_while_another_one_is_missing() {
    in_place(|screen| {
        for during in [false, true] {
            let mut group = Group::new(screen, &THREE);
            let before = group.rects();
            group.fills(2, Fullscreen);
            let window = group.windows[1].clone();
            group.desk.drag(&window, (screen.0, 300.0));
            if during {
                group.ends(2, Fullscreen);
            }
            group.desk.point((screen.0, 0.0));
            group.desk.button(ButtonState::Released);
            group.desk.pump();
            group.desk.draw(1);
            assert!(group.rect(1).unwrap().size.w > 1200);
            group.settle();
            group.ends(1, Maximised);
            if !during {
                group.ends(2, Fullscreen);
            }
            assert_eq!(
                group.rects(),
                before,
                "{screen:?}, during the drag: {during}"
            );
        }
    });
}

/// It is dropped at the top edge there. It joins the group on that screen when it ends the
/// maximise, and the others close the gap when it closes.
#[test]
fn a_window_from_another_screen_joins_the_group() {
    in_place(|screen| {
        let mut group = Group::new(screen, &THREE[..2]);
        let other = if screen == MAIN { SIDE } else { MAIN };
        group.desk.point(other);
        group.opens(THREE[2]);
        group.dragged_to_the_top(2, screen);
        group.ends(2, Maximised);
        assert_eq!(group.rect(2).unwrap().loc.x / 1280, screen.0 as i32 / 1280);
        assert_eq!(group.row().len(), 3, "{screen:?}");
        group.closes(2);
        assert_eq!(group.row(), [0, 1], "{screen:?}");
    });
}

/// The others close the gap when it closes, afterwards or while it fills the screen.
#[test]
fn the_group_closes_the_gap_of_a_window_that_filled_the_screen() {
    let play = |screen| {
        for (i, how) in (0..3).flat_map(|i| [Fullscreen, Maximised].map(|h| (i, h))) {
            for back in [true, false] {
                let mut group = Group::new(screen, &THREE);
                group.fills(i, how);
                if back {
                    group.ends(i, how);
                }
                group.closes(i);
                let left: Vec<_> = (0..3).filter(|k| *k != i).collect();
                assert_eq!(group.row(), left, "{screen:?}, window {i}, {how:?}, {back}");
            }
        }
    };
    on_its_own(|| play(MAIN));
    in_place(play);
}

/// So they do when the user drags it out of its maximise to the other screen.
#[test]
fn the_group_closes_the_gap_of_a_maximised_window_that_is_dragged_away() {
    in_place(|screen| {
        let other = if screen == MAIN { SIDE } else { MAIN };
        for i in 0..3 {
            let mut group = Group::new(screen, &THREE);
            group.fills(i, Maximised);
            let window = group.windows[i].clone();
            group.desk.drag(&window, (other.0, 500.0));
            group.desk.pump();
            group.desk.draw(i);
            group.desk.button(ButtonState::Released);
            group.desk.pump();
            group.settle();
            let left: Vec<_> = (0..3).filter(|k| *k != i).collect();
            assert_eq!(group.row_on(Some(screen)), left, "{screen:?}, window {i}");
        }
    });
}

/// It is maximised in place first, and then fullscreen on a workspace of its own.
#[test]
fn a_maximised_window_that_goes_fullscreen_keeps_its_place_in_the_group() {
    with_test_layout(serde_json::json!({"maximize": "inPlace"}), || {
        for (i, looks) in (0..3).flat_map(|i| [(i, true), (i, false)]) {
            let mut group = Group::new(MAIN, &THREE);
            if !looks {
                group.stands_apart(MAIN);
            }
            let before = group.rects();
            group.fills(i, Maximised);
            group.fills(i, Fullscreen);
            if looks {
                // The others close the gap.
                group.looks_at(0);
                assert_eq!(group.row().len(), 2);
            }
            group.ends(i, Fullscreen);
            assert!(group.rect(i).unwrap().size.w > 1200);
            group.ends(i, Maximised);
            assert_eq!(group.rects(), before, "window {i}, looks {looks}");
        }
        // Another one closes before it goes fullscreen.
        for i in 0..3 {
            let mut group = Group::new(MAIN, &THREE);
            group.fills(i, Maximised);
            group.closes((i + 1) % 3);
            group.fills(i, Fullscreen);
            group.ends(i, Fullscreen);
            group.ends(i, Maximised);
            let left: Vec<_> = (0..3).filter(|k| *k != (i + 1) % 3).collect();
            assert_eq!(group.row(), left, "window {i}");
        }
    });
}

/// None of the windows it stood beside is there any more. One that came later still shows its
/// place, but not one that came when nobody was there.
#[test]
fn a_window_whose_neighbours_are_gone_has_a_place_in_the_group() {
    on_its_own(|| {
        let mut group = Group::new(MAIN, &THREE[..2]);
        group.fills(0, Fullscreen);
        group.looks_at(0);
        group.opens((250, 100));
        group.closes(1);
        group.ends(0, Fullscreen);
        assert_eq!(group.row(), [0, 2]);
    });
    in_place(|screen| {
        let mut group = Group::new(screen, &THREE[..1]);
        group.fills(0, Fullscreen);
        group.opens((250, 100));
        group.ends(0, Fullscreen);
        assert_eq!(group.row(), [1, 0], "{screen:?}");
    });
}

/// The first one leaves, another one opens, and the second one leaves too.
#[test]
fn windows_that_did_not_see_each_other_leave_come_back_in_order() {
    on_its_own(|| {
        for (leave, back) in [
            ([0, 1], [0, 1]),
            ([0, 1], [1, 0]),
            ([1, 0], [0, 1]),
            ([1, 0], [1, 0]),
        ] {
            let mut group = Group::new(MAIN, &THREE[..2]);
            group.fills(leave[0], Fullscreen);
            group.looks_at(0);
            group.opens((250, 100));
            group.fills(leave[1], Fullscreen);
            group.looks_at(0);
            for i in back {
                group.ends(i, Fullscreen);
            }
            assert_eq!(group.row(), [0, 1, 2], "{leave:?}, back {back:?}");
        }
    });
    in_place(|screen| {
        // One is dropped beside the place of the first, and fills the screen too.
        for back in [[1, 3], [3, 1]] {
            let mut group = Group::new(screen, &[(200, 200); 3]);
            group.fills(1, Maximised);
            group.opens((200, 200));
            let window = group.windows[3].clone();
            group.desk.drag(&window, (screen.0 - 160.0, 340.0));
            group.desk.button(ButtonState::Released);
            group.settle();
            let mut row = group.rects().into_iter().enumerate().collect::<Vec<_>>();
            row.remove(1);
            row.sort_by_key(|(_, rect)| rect.unwrap().loc.x);
            let row: Vec<_> = row.into_iter().map(|(i, _)| i).collect();
            assert_eq!(row, [0, 3, 2], "{screen:?}");
            group.fills(3, Maximised);
            group.closes(0);
            for i in back {
                group.ends(i, Maximised);
            }
            assert_eq!(group.row(), [1, 3, 2], "{screen:?}, back {back:?}");
        }
    });
}

/// The user sends it to another workspace while it fills the screen, and back later.
#[test]
fn a_window_that_was_sent_away_joins_like_a_new_one() {
    let config = serde_json::json!({"maximize": "inPlace"});
    with_test_layout(config, || {
        let mut group = Group::new(MAIN, &THREE);
        let window = group.windows[0].clone();
        group.fills(0, Maximised);
        group.desk.state().move_window_to_workspace(&window, 1);
        group.settle();
        assert_eq!(group.row(), [1, 2]);
        group.looks_at(1);
        group.desk.windows[0].2.unset_maximized();
        group.desk.pump();
        group.desk.draw(0);
        group.settle();
        assert_eq!(group.row(), [0]);
        group.desk.state().move_window_to_workspace(&window, 0);
        group.looks_at(0);
        assert_eq!(group.row(), [1, 2, 0]);
    });
}

/// Where the user drops it counts, not where it was before.
#[test]
fn a_window_dragged_out_of_its_maximise_stays_where_it_is_dropped() {
    in_place(|screen| {
        let mut group = Group::new(screen, &THREE);
        group.fills(0, Maximised);
        group.opens((100, 200));
        let window = group.windows[0].clone();
        group.desk.drag(&window, (screen.0 + 250.0, 330.0));
        group.settle();
        group.desk.draw(0);
        group.desk.button(ButtonState::Released);
        group.settle();
        assert_eq!(group.row(), [3, 1, 2, 0], "{screen:?}");
    });
}

/// The user is dragging another window when it ends. The group waits for the drop, and that
/// says on which side of it the other one goes.
#[test]
fn a_window_gets_its_place_after_a_drag() {
    in_place(|screen| {
        for (x, row, again) in [(40.0, [0, 2], -400.0), (-400.0, [2, 0], 300.0)] {
            let mut group = Group::new(screen, &THREE);
            group.fills(0, Fullscreen);
            group.closes(1);
            let window = group.windows[2].clone();
            group.desk.drag(&window, (screen.0 + x, 420.0));
            let dragged = group.desk.at(&window);
            group.ends(0, Fullscreen);
            assert_eq!(group.desk.at(&window), dragged, "{screen:?}, {x}");
            group.desk.button(ButtonState::Released);
            group.desk.pump();
            assert_eq!(group.row(), row, "{screen:?}, {x}, dropped");
            // The event loop runs the recentre that waited.
            assert!(crate::layout::chill::take_waiting_recentre());
            group.settle();
            assert_eq!(group.row(), row, "{screen:?}, {x}");
            // It is an ordinary window again, so the next drop beside it counts too.
            group.desk.drag(&window, (screen.0 + again, 420.0));
            group.desk.button(ButtonState::Released);
            group.settle();
            assert_eq!(group.row(), [row[1], row[0]], "{screen:?}, {x}, again");
        }
    });
}

/// Dropped lower, but with its middle still beside the other one. The two are of different
/// heights, so by their edges they would be two rows.
#[test]
fn a_window_is_dropped_low_beside_another() {
    in_place(|screen| {
        let mut group = Group::new(screen, &[(300, 200), (200, 100), (250, 100)]);
        group.fills(1, Fullscreen);
        let window = group.windows[2].clone();
        let top = group.rect(0).unwrap().loc.y;
        group
            .desk
            .drag(&window, (screen.0 - 500.0, f64::from(top) + 170.0));
        group.ends(1, Fullscreen);
        group.desk.button(ButtonState::Released);
        group.desk.pump();
        group.settle();
        assert_eq!(group.row(), [2, 0, 1], "{screen:?}");
    });
}

/// The middle of the window that is dropped can be past the edge of the screen. Another one
/// waits for its place, or it ends its fullscreen during the drag.
#[test]
fn a_window_is_dropped_past_an_edge_while_another_one_waits() {
    in_place(|screen| {
        // A drop past the edge of the second screen goes to the main one.
        if screen == SIDE {
            return;
        }
        let mut group = Group::new(screen, &THREE);
        group.fills(0, Fullscreen);
        group.closes(1);
        let window = group.windows[2].clone();
        group.desk.drag(&window, (screen.0 - 100.0, 420.0));
        group.ends(0, Fullscreen);
        // Not at the edge, where it would snap.
        group.desk.point((screen.0 - 540.0, 420.0));
        let state = group.desk.state();
        let past = screen.0 as i32 - 860 - 125;
        state.space.map_element(window, (past, 380), false);
        group.desk.button(ButtonState::Released);
        group.desk.pump();
        crate::layout::chill::take_waiting_recentre();
        group.settle();
        assert_eq!(group.row(), [2, 0]);
    });
}

/// The neighbour of a window with a workspace of its own goes to the other end of the row, or
/// into a row of its own. That window comes back to the ones that did not move. Something can
/// arrange the screen during the drag.
#[test]
fn the_neighbour_of_a_window_that_is_away_is_moved() {
    on_its_own(|| {
        for (below, meanwhile) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut group = Group::new(MAIN, &[(200, 200); 3]);
            group.fills(2, Fullscreen);
            group.looks_at(0);
            group.settle();
            group.opens((200, 200));
            let window = group.windows[1].clone();
            let to = if below {
                (640.0, 650.0)
            } else {
                (150.0, 400.0)
            };
            group.desk.drag(&window, to);
            if meanwhile {
                group.settle();
            }
            group.desk.button(ButtonState::Released);
            group.desk.pump();
            group.settle();
            group.ends(2, Fullscreen);
            if below {
                let row = |i: usize| group.rect(i).unwrap();
                let y = |i: usize| row(i).loc.y;
                assert_eq!([y(2), y(3)], [y(0); 2], "{:?}", group.rects());
                assert!(y(1) > y(0), "{:?}", group.rects());
                assert!(row(0).loc.x < row(2).loc.x && row(2).loc.x < row(3).loc.x);
            } else {
                assert_eq!(group.row(), [1, 0, 2, 3]);
            }
        }
    });
}

/// The neighbour is dragged a little, or the drag is cancelled. Everybody is in the same order as
/// before, so the one that is away comes back to its side.
#[test]
fn a_neighbour_that_is_dropped_where_it_was_changes_nothing() {
    let play = |i: usize, own: bool, cancelled: bool| {
        let mut group = Group::new(MAIN, &THREE);
        group.fills(i, Fullscreen);
        if own {
            group.looks_at(0);
        }
        group.settle();
        let window = group.windows[1].clone();
        let at = group.desk.at(&window).unwrap();
        let to = (f64::from(at.x + 60), f64::from(at.y + 50));
        group.desk.drag(&window, to);
        if cancelled {
            group.desk.state().cancel_pointer_grab();
        } else {
            group.desk.button(ButtonState::Released);
        }
        group.desk.pump();
        group.settle();
        group.ends(i, Fullscreen);
        assert_eq!(group.row(), [0, 1, 2], "{i}, {own}, {cancelled}");
    };
    for (i, cancelled) in [(0, false), (2, false), (0, true), (2, true)] {
        on_its_own(|| play(i, true, cancelled));
        in_place(|screen| {
            if screen == MAIN {
                play(i, false, cancelled);
            }
        });
    }
}

/// It moves a little in the row that it shares with one that fills the screen.
#[test]
fn a_window_moves_in_the_row_of_one_that_fills_the_screen() {
    in_place(|screen| {
        let mut group = Group::new(screen, &[(500, 200); 4]);
        let rows = |group: &Group| -> Vec<Vec<usize>> {
            let rects = group.rects().into_iter().map(Option::unwrap);
            crate::layout::chill::rows_of(&rects.collect::<Vec<_>>())
        };
        let before = rows(&group);
        assert_eq!(before.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2]);
        let [i, mate] = before[0][..] else {
            unreachable!()
        };
        group.fills(i, Maximised);
        let window = group.windows[mate].clone();
        let at = group.desk.at(&window).unwrap();
        let to = (f64::from(at.x + 70), f64::from(at.y + 45));
        group.desk.drag(&window, to);
        group.desk.button(ButtonState::Released);
        group.desk.pump();
        group.settle();
        group.ends(i, Maximised);
        assert_eq!(rows(&group), before, "{screen:?}");
    });
}

/// One fills the screen while its workspace is hidden, and another one closes there.
#[test]
fn a_window_fills_the_screen_of_a_hidden_workspace() {
    in_place(|screen| {
        if screen != MAIN {
            return;
        }
        let mut group = Group::new(screen, &THREE);
        group.looks_at(1);
        group.fills(1, Maximised);
        group.closes(2);
        group.looks_at(0);
        group.settle();
        group.ends(1, Maximised);
        group.windows.pop();
        assert_eq!(group.row(), [0, 1]);
    });
}

/// The drag is on the other screen, or it moves a dialog. That says nothing about the place.
#[test]
fn a_window_gets_its_old_place_after_another_drag() {
    in_place(|screen| {
        for dialog in [false, true] {
            let case = format!("{screen:?}, dialog {dialog}");
            let mut group = Group::new(screen, &THREE);
            let other = if screen == MAIN { SIDE } else { MAIN };
            let (dragged, at) = if dialog {
                let (slot, window) = group.desk.create_over(Some(0));
                group.desk.draw_as(slot, (100, 80));
                group.windows.push(window);
                (3, screen)
            } else {
                group.desk.point(other);
                group.opens((300, 200));
                (3, other)
            };
            group.desk.point(screen);
            group.fills(2, Fullscreen);
            group.opens((100, 200));
            group.opens((100, 200));
            let window = group.windows[dragged].clone();
            group.desk.drag(&window, (at.0 + 60.0, 330.0));
            group.ends(2, Fullscreen);
            group.desk.button(ButtonState::Released);
            group.desk.pump();
            assert!(crate::layout::chill::take_waiting_recentre(), "{case}");
            group.settle();
            let mut row: Vec<_> = [0, 1, 2, 4, 5].map(|i| (group.rect(i).unwrap(), i)).into();
            row.sort_by_key(|(rect, _)| rect.loc.x);
            let row: Vec<_> = row.into_iter().map(|(_, i)| i).collect();
            assert_eq!(row, [0, 1, 2, 4, 5], "{case}");
        }
    });
}

/// The user drops a window there meanwhile. The place of the one that fills the screen stays.
#[test]
fn a_window_is_dropped_into_the_group_meanwhile() {
    in_place(|screen| {
        let mut group = Group::new(screen, &THREE);
        let other = if screen == MAIN { SIDE } else { MAIN };
        group.desk.point(other);
        group.opens((100, 200));
        group.desk.point(screen);
        group.fills(0, Fullscreen);
        let window = group.windows[3].clone();
        group.desk.drag(&window, (screen.0 - 300.0, 340.0));
        group.desk.button(ButtonState::Released);
        group.desk.pump();
        group.settle();
        group.ends(0, Fullscreen);
        assert_eq!(group.row(), [3, 0, 1, 2], "{screen:?}");
    });
}

/// It arrives while another one fills the screen: back from being minimised, or dropped from the
/// other screen above two rows. The group gives it a place of its own choice.
#[test]
fn a_window_arrives_in_the_group_meanwhile() {
    in_place(|screen| {
        let mut group = Group::new(screen, &[(300, 200); 3]);
        group.fills(0, Maximised);
        let window = group.windows[1].clone();
        let id = u32::try_from(window_state(&window).unwrap().id).unwrap();
        group.desk.state().minimize_window(&window);
        group.settle();
        assert!(group.desk.state().restore_window_by_id(id));
        group.desk.pump();
        group.settle();
        group.ends(0, Maximised);
        assert_eq!(group.row(), [0, 2, 1], "{screen:?}");

        let other = if screen == MAIN { SIDE } else { MAIN };
        let mut group = Group::new(screen, &[(900, 200), (500, 200)]);
        let top = |group: &Group, i: usize| group.rect(i).unwrap().loc.y;
        assert!(top(&group, 0) < top(&group, 1));
        group.desk.point(other);
        group.opens((100, 200));
        group.fills(0, Maximised);
        let window = group.windows[2].clone();
        group.desk.drag(&window, (screen.0, 100.0));
        group.desk.button(ButtonState::Released);
        group.desk.pump();
        group.settle();
        group.ends(0, Maximised);
        assert!(top(&group, 0) < top(&group, 1), "{:?}", group.rects());
    });
}

/// It is dropped with its middle below the screen, into a row of its own, just after another
/// one has ended its fullscreen.
#[test]
fn a_window_stays_where_it_is_dropped_past_the_edge() {
    let config = serde_json::json!({"fullscreenToNewWorkspace": false});
    with_test_layout(config, || {
        let mut group = Group::new(MAIN, &THREE);
        group.fills(2, Fullscreen);
        group.opens((100, 200));
        let window = group.windows[1].clone();
        group.desk.drag(&window, (MAIN.0, 795.0));
        group.ends(2, Fullscreen);
        group.desk.button(ButtonState::Released);
        group.desk.pump();
        let dropped = group.rects();
        let low = dropped[1].unwrap().loc.y;
        for i in [0, 2, 3] {
            assert!(bottom(dropped[i].unwrap()) < low, "{dropped:?}");
        }
        crate::layout::chill::take_waiting_recentre();
        group.settle();
        assert_eq!(group.rects(), dropped);
    });
}

/// A window goes while it fills the screen, and its app takes the surface away first. Or it
/// becomes a dialog. Another one that fills the screen comes back to the ones that are left.
#[test]
fn a_window_that_filled_the_screen_leaves_nothing_behind() {
    in_place(|screen| {
        for dialog in [false, true] {
            let mut group = Group::new(screen, &THREE);
            group.fills(0, Maximised);
            group.fills(2, Maximised);
            if dialog {
                let parent = group.desk.windows[1].2.clone();
                group.desk.windows[2].2.set_parent(Some(&parent));
                group.desk.draw(2);
                group.ends(2, Maximised);
            } else {
                group.desk.windows[2].0.destroy();
                group.desk.pump();
                group.desk.state().space.refresh();
                group.settle();
            }
            group.windows.pop();
            group.ends(0, Maximised);
            assert_eq!(group.row(), [0, 1], "{screen:?}, dialog {dialog}");
        }
    });
}

/// One closes while the user drags a window on the other screen, which puts off the others.
/// Another one gets a workspace of its own then.
#[test]
fn a_gap_from_before_is_closed_when_a_window_comes_back() {
    on_its_own(|| {
        let mut group = Group::new(MAIN, &THREE);
        group.desk.point(SIDE);
        group.opens((300, 200));
        let window = group.windows[3].clone();
        group.desk.drag(&window, (SIDE.0 + 60.0, 330.0));
        group.closes(1);
        group.fills(0, Fullscreen);
        group.ends(0, Fullscreen);
        group.windows.pop();
        assert_eq!(group.row(), [0, 2]);
    });
}

/// The same while yet another one is away for longer.
#[test]
fn a_gap_from_before_is_closed_while_another_window_is_away() {
    on_its_own(|| {
        let mut group = Group::new(MAIN, &[(200, 200); 4]);
        group.fills(3, Fullscreen);
        group.looks_at(0);
        group.settle();
        group.desk.point(SIDE);
        group.opens((300, 200));
        let window = group.windows[4].clone();
        group.desk.drag(&window, (SIDE.0 + 60.0, 330.0));
        group.closes(1);
        group.fills(0, Fullscreen);
        group.ends(0, Fullscreen);
        group.windows.pop();
        assert_eq!(group.row(), [0, 2]);
        group.ends(3, Fullscreen);
        assert_eq!(group.row(), [0, 2, 3]);
    });
}

/// Its app takes the surface away first, so it is gone before anything says so.
#[test]
fn a_window_that_is_gone_leaves_no_gap() {
    in_place(|screen| {
        for fills in [true, false] {
            let mut group = Group::new(screen, &THREE);
            if fills {
                group.fills(1, Maximised);
            }
            group.desk.windows[1].0.destroy();
            group.desk.pump();
            group.desk.state().space.refresh();
            group.desk.windows[1].2.destroy();
            group.desk.windows[1].1.destroy();
            group.desk.pump();
            assert!(crate::layout::chill::take_waiting_recentre());
            group.settle();
            assert_eq!(group.row(), [0, 2], "{screen:?}, fills {fills}");
        }
    });
}

/// It has its place, so the group is an ordinary one again: a neighbour that grows moves
/// nobody.
#[test]
fn a_window_that_is_back_has_nothing_more_to_wait_for() {
    in_place(|screen| {
        for how in [Fullscreen, Maximised, Compositor] {
            let mut group = Group::new(screen, &THREE);
            let before = group.rects();
            group.fills(1, how);
            let top = &group.desk.windows[1].2;
            match how {
                Fullscreen => top.unset_fullscreen(),
                Maximised => top.unset_maximized(),
                Compositor => group.compositor_fullscreen(1, false),
            }
            group.desk.pump();
            group.desk.draw(1);
            assert_eq!(group.rects(), before, "{screen:?}, {how:?}");
            group.desk.draw_as(0, (400, 200));
            group.settle();
            assert_eq!(group.rects()[1..], before[1..], "{screen:?}, {how:?}");
        }
    });
}

/// One comes back while the user drags another one, which says nothing about the others.
#[test]
fn a_window_keeps_its_place_among_the_others_after_a_drag() {
    in_place(|screen| {
        for (x, cancel, there) in [
            (430.0, true, [0, 1, 2, 3, 4]),
            (430.0, false, [0, 1, 2, 3, 4]),
            (-430.0, false, [4, 0, 1, 2, 3]),
        ] {
            let mut group = Group::new(screen, &[(120, 100); 3]);
            group.fills(1, Fullscreen);
            for _ in 0..2 {
                group.opens((120, 100));
            }
            let window = group.windows[4].clone();
            group.desk.drag(&window, (screen.0 + x, 390.0));
            group.ends(1, Fullscreen);
            if cancel {
                group.desk.state().cancel_pointer_grab();
            } else {
                group.desk.button(ButtonState::Released);
            }
            group.desk.pump();
            crate::layout::chill::take_waiting_recentre();
            group.settle();
            assert_eq!(group.row(), there, "{screen:?}, {x}, cancelled {cancel}");
        }
    });
}

/// So many others that not all of them may move at once.
#[test]
fn a_window_that_comes_back_to_a_large_group_does_not_cover_it() {
    in_place(|screen| {
        let mut sizes = [(40, 20); 128];
        sizes[0].1 = 100;
        let mut group = Group::new(screen, &sizes);
        let window = group.windows[0].clone();
        group.desk.drag(&window, (screen.0, 100.0));
        group.desk.button(ButtonState::Released);
        group.desk.pump();
        group.settle();
        group.fills(0, Fullscreen);
        group.opens((40, 20));
        group.ends(0, Fullscreen);
        let rects = group.rects();
        let first = rects[0].unwrap();
        for other in &rects[1..] {
            assert!(!first.overlaps(other.unwrap()), "{first:?} {other:?}");
        }
    });
}

/// The others move, and the window that the user has in front stays there.
#[test]
fn a_window_that_comes_back_stays_in_front_of_the_group() {
    in_place(|screen| {
        for how in [Fullscreen, Maximised, Compositor] {
            let mut group = Group::new(screen, &THREE);
            group.fills(2, how);
            group.closes(0);
            let last = group.windows[2].clone();
            assert_eq!(group.desk.focused(), Some(window_state(&last).unwrap().id));
            let top = &group.desk.windows[2].2;
            match how {
                Fullscreen => top.unset_fullscreen(),
                Maximised => top.unset_maximized(),
                Compositor => group.compositor_fullscreen(2, false),
            }
            group.desk.pump();
            let front = group.desk.state().space.elements().last().cloned();
            assert_eq!(front, Some(last), "{screen:?}, {how:?}");
        }
    });
}

/// A window is larger than the screen, so there is no room for a group. One that comes back
/// stays where it was, but not on top of another one that has opened there.
#[test]
fn a_window_that_comes_back_does_not_cover_a_new_one() {
    in_place(|screen| {
        for how in [Fullscreen, Maximised, Compositor] {
            for (i, sizes) in [
                (0, [(300, 200), (1300, 900)]),
                (1, [(1300, 900), (300, 200)]),
            ] {
                let mut group = Group::new(screen, &sizes);
                let before = group.rects();
                group.fills(i, how);
                group.opens((300, 200));
                let opened = group.rect(2);
                group.ends(i, how);
                assert_eq!(group.rect(2), opened);
                let (back, opened) = (group.rect(i).unwrap(), opened.unwrap());
                assert!(
                    !back.overlaps(opened),
                    "{screen:?}, {how:?}, {back:?}, {opened:?}"
                );
                assert_eq!(group.rect(i) == before[i], i == 0, "{screen:?}, {how:?}");
            }
        }
        // Two fill it at the same time.
        let mut group = Group::new(screen, &[(1300, 900), (300, 200), (300, 200)]);
        for i in [1, 2] {
            group.fills(i, Fullscreen);
        }
        for _ in 0..2 {
            group.opens((300, 200));
        }
        for i in [1, 2] {
            group.ends(i, Fullscreen);
        }
        let small = &group.rects()[1..];
        for (i, rect) in small.iter().enumerate() {
            let covered = small[..i]
                .iter()
                .find(|r| r.unwrap().overlaps(rect.unwrap()));
            assert_eq!(covered, None, "{screen:?}, {small:?}");
        }
    });
}

/// The only other window of the group is dragged a little meanwhile.
#[test]
fn a_window_comes_back_on_its_side_of_one_that_was_moved() {
    in_place(|screen| {
        for i in 0..2 {
            let mut group = Group::new(screen, &THREE[..2]);
            group.fills(i, Fullscreen);
            let other = group.windows[1 - i].clone();
            let at = group.desk.at(&other).unwrap();
            // The window in fullscreen is above it, so the app starts the drag.
            group
                .desk
                .drag(&other, (f64::from(at.x + 60), f64::from(at.y + 60)));
            group.desk.button(ButtonState::Released);
            group.desk.pump();
            group.settle();
            group.ends(i, Fullscreen);
            let (left, right) = (group.rect(0).unwrap(), group.rect(1).unwrap());
            assert!(left.loc.x + left.size.w <= right.loc.x, "{screen:?}, {i}");
        }
    });
}

/// An app that has started in fullscreen draws only one size, there and afterwards. Its window
/// is one of the group too, and leaves no gap.
#[test]
fn a_window_of_one_size_that_opened_in_fullscreen_is_in_the_group() {
    in_place(|screen| {
        let mut group = Group::new(screen, &THREE[..2]);
        let (slot, window) = group.desk.create();
        group.windows.push(window);
        group.desk.windows[slot].2.set_fullscreen(None);
        group.desk.pump();
        group.desk.draw_as(slot, THREE[2]);
        group.settle();
        group.desk.windows[slot].2.unset_fullscreen();
        group.desk.pump();
        group.desk.draw_as(slot, THREE[2]);
        group.settle();
        assert_eq!(group.row(), [0, 1, 2], "{screen:?}");
        group.closes(slot);
        assert_eq!(group.row(), [0, 1], "{screen:?}");
    });
}

/// An app that has started in fullscreen has not drawn another size yet. A window that opens
/// just then is not in its way.
#[test]
fn a_window_that_opened_in_fullscreen_joins_when_it_has_a_size() {
    in_place(|screen| {
        let mut group = Group::new(screen, &THREE[..2]);
        let (slot, window) = group.desk.create();
        group.windows.push(window);
        group.desk.windows[slot].2.set_fullscreen(None);
        group.desk.pump();
        group.desk.draw(slot);
        group.settle();
        assert!(group.rect(slot).unwrap().size.w > 1200, "{screen:?}");
        group.desk.windows[slot].2.unset_fullscreen();
        group.desk.pump();
        group.opens((100, 200));
        group.desk.draw_as(slot, THREE[2]);
        group.settle();
        assert_eq!(group.row(), [0, 1, 3, 2], "{screen:?}");
    });
}
