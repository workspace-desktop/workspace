//! A screen gets another scale, mode or place while it stays. Its windows follow it.
use super::*;
use crate::grabs::{GutterResizeGrab, RioGrab};
use crate::layout::PointerAction;
use crate::snap::SnapZone;
use smithay::input::pointer::{Focus, PointerGrab};

pub(super) fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle<i32, Logical> {
    Rectangle::new((x, y).into(), (w, h).into())
}

/// The slot of a window's app side, and the window.
pub(super) type Opened = (usize, Window);

/// Screens get this scale and place.
fn set(state: &mut WorkspaceCore, screens: &[(&str, f64, (i32, i32))]) {
    for (name, scale, at) in screens {
        let output = state.space.outputs().find(|o| o.name() == *name);
        let output = output.unwrap().clone();
        let scale = Scale::Fractional(*scale);
        output.change_current_state(None, None, Some(scale), Some((*at).into()));
        state.space.map_output(&output, *at);
    }
}

/// A mouse button, as the input devices send it.
fn click(state: &mut WorkspaceCore, pressed: bool) {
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

impl Desk {
    /// As after a change in Settings.
    pub(super) fn change(&mut self, screens: &[(&str, f64, (i32, i32))]) {
        crate::udev::with_windows(self.state(), |state| set(state, screens));
        self.state().arrange_all();
        self.pump();
    }

    /// One change that turns the first screen on at this scale or off, too.
    pub(super) fn apply(&mut self, first: &Output, on: Option<f64>, second: (f64, (i32, i32))) {
        crate::udev::with_windows(self.state(), |state| {
            let was_on = state.space.outputs().any(|o| o == first);
            set(state, &[("DP-2", second.0, second.1)]);
            if let Some(scale) = on {
                state.displays.primary = Some("DP-1".into());
                state.space.map_output(first, (0, 0));
                set(state, &[("DP-1", scale, (0, 0))]);
            } else if was_on {
                unplug(state, "DP-1", Some("DP-2"));
            }
        });
        self.state().return_away();
        self.state().arrange_all();
        self.pump();
    }

    pub(super) fn tile(&mut self) -> Opened {
        let it = self.open();
        self.draw(it.0);
        it
    }

    /// A window of this size at `at`. In a layout with tiles it floats.
    pub(super) fn float(&mut self, size: (i32, i32), at: (i32, i32)) -> Opened {
        let (slot, window) = self.open();
        self.focus(&window);
        if !self.state().window_floats(&window) {
            self.state().toggle_focused_window_float();
        }
        let top = window.toplevel().unwrap();
        top.with_pending_state(|state| state.size = Some(size.into()));
        top.send_pending_configure();
        self.pump();
        self.draw(slot);
        self.state().space.map_element(window.clone(), at, false);
        (slot, window)
    }

    fn grab(&mut self, grab: impl PointerGrab<WorkspaceCore> + 'static) {
        let pointer = self.state().seat.get_pointer().unwrap();
        let serial = SERIAL_COUNTER.next_serial();
        pointer.set_grab(self.state(), grab, serial, Focus::Clear);
        assert!(pointer.is_grabbed());
    }

    /// Where it is, and its size once the app has drawn what it was last asked for.
    pub(super) fn rect(&self, (slot, window): &Opened) -> Rectangle<i32, Logical> {
        let asked = self.app.sizes[slot];
        let own = asked == (0, 0);
        let size = if own {
            window.geometry().size
        } else {
            asked.into()
        };
        Rectangle::new(self.at(window).unwrap(), size)
    }

    pub(super) fn id(&self, (_, window): &Opened) -> crate::layout::WinId {
        window_state(window).unwrap().id
    }
}

/// The room on a screen of 1280 by 800 is what is left inside a margin of 8 pixels.
#[test]
fn floats_keep_their_share_of_the_room() {
    let mut desk = Desk::new("floating");
    let middle = desk.float((400, 300), (440, 250));
    let corner = desk.float((400, 300), (872, 492));
    let over = desk.float((400, 300), (-100, 250));
    let large = desk.float((1200, 760), (40, 20));
    let other = desk.float((1200, 760), (1320, 20));
    // The other screen moves up against the smaller one.
    desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
    assert_eq!(desk.rect(&middle), rect(120, 50, 400, 300));
    assert_eq!(desk.rect(&corner), rect(232, 92, 400, 300));
    assert_eq!(desk.rect(&over), rect(-100, 50, 400, 300));
    assert_eq!(desk.rect(&large), rect(8, 8, 624, 384));
    assert_eq!(desk.rect(&other), rect(680, 20, 1200, 760));
    // Nobody grows again. A window that filled the room is in the middle then.
    desk.draw(large.0);
    desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
    assert_eq!(desk.rect(&middle), rect(440, 250, 400, 300));
    assert_eq!(desk.rect(&corner), rect(872, 492, 400, 300));
    assert_eq!(desk.rect(&over), rect(-100, 250, 400, 300));
    assert_eq!(desk.rect(&large), rect(328, 208, 624, 384));
    assert_eq!(desk.rect(&other), rect(1320, 20, 1200, 760));
}

/// Hidden windows wait at a place on the main screen. When that place is not on it any
/// more, the open workspace gets them.
#[test]
fn hidden_windows_stay_on_their_workspace() {
    main_screen_only(|| {
        for mode in ["chill", "floating", "tiled", "mixed", "smeary"] {
            let mut desk = Desk::new(mode);
            let windows = [desk.open(), desk.open()];
            for (slot, _) in &windows {
                desk.draw(*slot);
            }
            desk.state().arrange_all();
            let before = windows.each_ref().map(|w| desk.rect(w));
            desk.state().activate_workspace(1);
            desk.pump();
            desk.change(&[("DP-1", 3.0, (0, 900)), ("DP-2", 1.0, (427, 900))]);
            assert_eq!(desk.state().space.elements().count(), 0, "{mode}");
            desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
            assert_eq!(desk.state().space.elements().count(), 0, "{mode}");
            desk.state().activate_workspace(0);
            desk.pump();
            for (window, before) in windows.iter().zip(before) {
                let now = desk.rect(window);
                let off = now.loc - before.loc;
                // A pixel of the small room is nine of the large one.
                let floats = desk.data.state.window_floats(&window.1);
                let near = if floats { 9 } else { 0 };
                assert!(off.x.abs() <= near && off.y.abs() <= near, "{mode} {now:?}");
                assert_eq!(now.size, before.size, "{mode}");
            }
        }
    });
}

/// A hidden app draws nothing, so its window keeps the old size, which reaches onto the
/// next screen.
#[test]
fn a_large_hidden_window_stays_on_its_workspace() {
    main_screen_only(|| {
        let mut desk = Desk::new("floating");
        let it = desk.float((1200, 700), (40, 50));
        desk.state().activate_workspace(1);
        desk.pump();
        for _ in 0..2 {
            desk.change(&[("DP-1", 3.0, (0, 0)), ("DP-2", 1.0, (427, 0))]);
            assert_eq!(desk.state().space.elements().count(), 0);
        }
        desk.state().activate_workspace(0);
        desk.pump();
        desk.draw(it.0);
        assert_eq!(desk.rect(&it), rect(8, 8, 411, 251));
    });
}

/// A resize or a tile in the hand goes by places from before the change, so it ends. A
/// window that is being moved stays at the pointer.
#[test]
fn the_change_ends_what_goes_by_the_old_places() {
    let smaller = [("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))];
    let held = |desk: &mut Desk| desk.state().seat.get_pointer().unwrap().is_grabbed();
    // From its top left corner. Its next picture would put the window back there.
    let mut desk = Desk::new("floating");
    let it = desk.float((400, 300), (440, 250));
    let start = desk.press((445.0, 255.0));
    let serial = SERIAL_COUNTER.next_serial();
    let state = desk.state();
    assert!(state.start_window_resize(it.1.clone(), start, serial, (445.0, 255.0).into()));
    desk.change(&smaller);
    assert!(!held(&mut desk));
    desk.draw(it.0);
    assert_eq!(desk.rect(&it), rect(120, 50, 400, 300));

    let tiles = |hold: fn(&mut Desk, &Window)| {
        let mut desk = Desk::new("tiled");
        let tiles = [desk.tile(), desk.tile()];
        hold(&mut desk, &tiles[1].1);
        desk.change(&smaller);
        assert!(!held(&mut desk));
        desk.point((500.0, 100.0));
        desk.button(ButtonState::Released);
        desk.pump();
        tiles.each_ref().map(|w| desk.rect(w))
    };
    let there = tiles(|_, _| {});
    assert_eq!(there[1].loc.x, 324);
    assert_eq!(there, tiles(|desk, tile| desk.drag(tile, (200.0, 300.0))));
    let gap = tiles(|desk, _| {
        let start = desk.press((640.0, 400.0));
        let (state, at) = (desk.state(), start.location);
        let gap = state.with_layout_on("DP-1", |layout, space, area| {
            layout.pointer_action(space, area, at)
        });
        let PointerAction::ResizeGutter { gutter } = gap else {
            panic!("no gap there");
        };
        desk.grab(GutterResizeGrab::new(start, gutter, "DP-1".into(), at));
    });
    assert_eq!(there, gap);
    let rio = tiles(|desk, _| {
        let start = desk.press((640.0, 400.0));
        desk.grab(RioGrab::new(start));
    });
    assert_eq!(there, rio);

    let mut desk = Desk::new("floating");
    let it = desk.float((400, 300), (440, 250));
    desk.drag(&it.1, (500.0, 300.0));
    desk.change(&smaller);
    assert!(held(&mut desk));
    desk.point((260.0, 160.0));
    assert_eq!(desk.at(&it.1), Some((220, 120).into()));
}

/// Chill centres its windows again, for the sizes they are about to have and in the
/// order they had.
#[test]
fn chill_keeps_the_order_of_its_windows() {
    let mut desk = Desk::new("chill");
    let large = desk.float((900, 700), (40, 50));
    let small = desk.float((300, 200), (948, 300));
    desk.change(&[("DP-1", 3.0, (0, 0)), ("DP-2", 1.0, (427, 0))]);
    for w in [&large, &small] {
        desk.draw(w.0);
    }
    assert_eq!(desk.rect(&large), rect(8, 8, 411, 251));
    assert_eq!(desk.rect(&small), rect(116, 34, 300, 200));
}

/// An app needs a moment for its new size. Until then the middle of its window can be
/// on the next screen.
#[test]
fn a_window_that_is_still_large_stays_on_its_screen() {
    for mode in ["tiled", "mixed", "smeary", "chill"] {
        let mut desk = Desk::new(mode);
        let windows = [desk.open(), desk.open()];
        for (slot, _) in &windows {
            desk.draw(*slot);
        }
        let side = desk.state().hand_window_to_output(&windows[0].1, "DP-2");
        assert!(side);
        desk.state().arrange_all();
        desk.pump();
        for (slot, _) in &windows {
            desk.draw(*slot);
        }
        for (one, two, next) in [(3.0, 1.0, 427), (1.0, 3.0, 1280), (3.0, 3.0, 427)] {
            desk.change(&[("DP-1", one, (0, 0)), ("DP-2", two, (next, 0))]);
            // This time only their places change.
            desk.change(&[("DP-1", one, (100, 0)), ("DP-2", two, (next + 100, 0))]);
            for _ in 0..2 {
                desk.state().arrange_all();
            }
        }
        desk.pump();
        for ((slot, window), on) in windows.iter().zip(["DP-2", "DP-1"]) {
            desk.draw(*slot);
            assert_eq!(desk.screen(window).as_deref(), Some(on), "{mode}");
            let id = window_state(window).unwrap().id;
            let ws = &desk.data.state.workspaces[0];
            let holds = |name| ws.layout(name).is_some_and(|l| l.tracks(id));
            let other = if on == "DP-1" { "DP-2" } else { "DP-1" };
            assert_eq!(
                (holds(on), holds(other)),
                (mode != "chill", false),
                "{mode}"
            );
        }
    }
}

#[test]
fn a_window_that_fills_its_screen_still_does() {
    for mode in ["floating", "chill", "tiled", "smeary"] {
        for (full, hidden) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut desk = Desk::new(mode);
            let it = match mode {
                "floating" | "chill" => desk.float((400, 300), (700, 400)),
                _ => desk.open(),
            };
            desk.draw(it.0);
            let before = desk.rect(&it);
            if full {
                desk.windows[it.0].2.set_fullscreen(None);
            } else {
                desk.windows[it.0].2.set_maximized();
            }
            desk.pump();
            desk.draw(it.0);
            let home = desk.state().active_workspace as u32;
            for (scale, at) in [(3.0, (0, 700)), (1.0, (0, 0))] {
                if hidden {
                    desk.state().activate_workspace(home + 1);
                }
                desk.change(&[("DP-1", scale, at)]);
                desk.state().activate_workspace(home);
                desk.pump();
                let state = desk.state();
                let screen = state.space.outputs().find(|o| o.name() == "DP-1").unwrap();
                let screen = state.space.output_geometry(screen).unwrap();
                let area = state.maximize_area_for("DP-1");
                let want = if full { screen } else { area };
                assert_eq!(desk.rect(&it), want, "{mode} {full} {hidden}");
                desk.draw(it.0);
            }
            let top = &desk.windows[it.0].2;
            if full {
                top.unset_fullscreen();
            } else {
                top.unset_maximized();
            }
            desk.pump();
            desk.draw(it.0);
            assert_eq!(desk.rect(&it), before, "{mode} {full} {hidden}");
        }
    }
}

#[test]
fn a_snapped_window_has_its_half_again() {
    let kinds = ["floating", "chill"].map(|mode| [(mode, false), (mode, true)]);
    for (mode, hidden) in kinds.concat() {
        let mut desk = Desk::new(mode);
        let (slot, w) = desk.open();
        assert!(desk.state().snap_to_zone(&w, SnapZone::Right));
        desk.pump();
        desk.draw(slot);
        if hidden {
            desk.state().activate_workspace(1);
        }
        desk.change(&[("DP-1", 2.0, (0, 700))]);
        desk.state().activate_workspace(0);
        desk.pump();
        let snap = crate::snap::record(&w).unwrap();
        assert_eq!(snap.rect, rect(320, 700, 320, 400));
        assert_eq!(desk.rect(&(slot, w)), snap.placed);
    }
}

#[test]
fn a_minimised_window_comes_back_on_its_screen() {
    let mut desk = Desk::new("mixed");
    let tile = desk.open();
    let float = desk.float((400, 300), (872, 492));
    for w in [&tile, &float] {
        assert!(desk.state().minimize_window(&w.1));
    }
    desk.change(&[("DP-1", 2.0, (0, 700)), ("DP-2", 1.0, (640, 0))]);
    for w in [&tile, &float] {
        let id = desk.id(w) as u32;
        assert!(desk.state().restore_window_by_id(id));
        desk.pump();
        desk.draw(w.0);
        assert_eq!(desk.screen(&w.1).as_deref(), Some("DP-1"));
    }
    assert_eq!(desk.rect(&float), rect(232, 792, 400, 300));
}

/// The app of a minimised window draws nothing. The window is still as large as its screen
/// was, and its middle lies on the other one.
#[test]
fn a_minimised_window_that_is_still_large_comes_back_on_its_screen() {
    for mode in ["floating", "chill", "mixed", "tiled", "smeary"] {
        let mut desk = Desk::new(mode);
        let own = serde_json::json!({ "maximize": "inPlace", "fullscreenToNewWorkspace": false });
        crate::state::with_test_layout(own, || {
            let (max, full, plain) = (desk.tile(), desk.tile(), desk.tile());
            desk.windows[max.0].2.set_maximized();
            desk.windows[full.0].2.set_fullscreen(None);
            desk.pump();
            for w in [&max, &full, &plain] {
                desk.draw(w.0);
                assert!(desk.state().minimize_window(&w.1), "{mode}");
            }
            desk.change(&[("DP-1", 4.0, (0, 0)), ("DP-2", 1.0, (320, 0))]);
            for (w, name) in [
                (&max, "maximised"),
                (&full, "fullscreen"),
                (&plain, "plain"),
            ] {
                let id = desk.id(w) as u32;
                assert!(desk.state().restore_window_by_id(id), "{mode} {name}");
                desk.pump();
                let state = &desk.data.state;
                let layouts = &state.workspaces[state.active_workspace].layouts;
                let held = layouts.iter().filter(|(_, l)| l.tracks(id as _));
                let held: Vec<_> = held.map(|(on, _)| on.as_str()).collect();
                assert!(
                    held.iter().all(|on| *on == "DP-1"),
                    "{mode} {name}: {held:?}"
                );
                desk.draw(w.0);
                desk.glide();
                let screen = rect(0, 0, 320, 200);
                assert!(
                    screen.contains_rect(desk.rect(w)),
                    "{mode} {name}: {:?}",
                    desk.rect(w)
                );
                assert_eq!(desk.screen(&w.1).as_deref(), Some("DP-1"), "{mode} {name}");
            }
        });
    }
}

/// Nobody says yes to the new arrangement, so the old one is back.
#[test]
fn an_unconfirmed_change_leaves_no_trace() {
    for mode in ["floating", "chill", "mixed"] {
        let mut desk = Desk::new(mode);
        let minimized = desk.float((1000, 700), (100, 30));
        assert!(desk.state().minimize_window(&minimized.1));
        // The only one on its screen, so Chill leaves it where the user put it.
        let large = desk.float((1200, 700), (9, 60));
        let other = desk.float((500, 300), (1400, 90));
        let moved = desk.float((1100, 500), (1500, 200));
        let before = [&large, &other].map(|w| desk.rect(w));

        desk.state().note_before();
        desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.5, (640, 0))]);
        for (slot, _) in [&large, &other, &moved] {
            desk.draw(*slot);
        }
        // Another try before the answer.
        desk.state().note_before();
        desk.change(&[("DP-1", 4.0, (0, 0)), ("DP-2", 1.0, (320, 0))]);
        for (slot, _) in [&large, &other, &moved] {
            desk.draw(*slot);
        }
        assert_ne!(desk.rect(&large), before[0]);
        // The user moves one of them to the first screen meanwhile.
        desk.drag(&moved.1, (60.0, 60.0));
        desk.button(ButtonState::Released);
        desk.pump();
        let id = desk.id(&moved);
        assert!(!desk
            .state()
            .unconfirmed
            .as_ref()
            .unwrap()
            .places
            .contains_key(&id));

        desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
        desk.state().undo_unconfirmed();
        desk.pump();
        assert!(desk.state().unconfirmed.is_none());
        assert_ne!(desk.rect(&moved).loc, (1500, 200).into(), "{mode}");
        if mode != "chill" {
            assert_eq!([&large, &other].map(|w| desk.rect(w)), before, "{mode}");
        }
        let id = desk.id(&minimized) as u32;
        assert!(desk.state().restore_window_by_id(id));
        desk.pump();
        assert_eq!(desk.rect(&minimized).size, (1000, 700).into(), "{mode}");
        if mode != "chill" {
            assert_eq!(desk.at(&minimized.1), Some((100, 30).into()), "{mode}");
        }
    }
}

/// The arrangement nobody confirms has the first screen off or on. A monitor can wake up
/// during the countdown, too. The windows end up on the screen they had, also the ones of
/// a hidden workspace, and wait for the first one if it was off.
#[test]
fn going_back_leaves_windows_on_the_screen_that_is_on_again() {
    const FULL: (f64, (i32, i32)) = (1.0, (1280, 0));
    const LARGE: (f64, (i32, i32)) = (1.5, (0, 0));
    // The second screen while the first one is off from the start.
    const ALONE: (f64, (i32, i32)) = (1.25, (1280, 0));
    type Story = fn(&mut Desk, &Output);
    let stories: [(&str, bool, Story); 8] = [
        ("off", true, |desk, first| desk.apply(first, None, LARGE)),
        ("off, then on", true, |desk, first| {
            desk.apply(first, None, LARGE);
            desk.apply(first, Some(1.0), (1.5, (1280, 0)));
        }),
        ("off, then on at another scale", true, |desk, first| {
            desk.apply(first, None, LARGE);
            desk.apply(first, Some(3.0), (1.5, (427, 0)));
        }),
        ("smaller, off, then on", true, |desk, first| {
            desk.apply(first, Some(3.0), (1.0, (427, 0)));
            desk.apply(first, None, LARGE);
            desk.apply(first, Some(1.0), (1.5, (1280, 0)));
        }),
        ("on", false, |desk, first| {
            desk.apply(first, Some(1.0), (1.5, (1280, 0)))
        }),
        ("on at another scale", false, |desk, first| {
            desk.apply(first, Some(3.0), (1.5, (427, 0)))
        }),
        ("on, and nothing else", false, |desk, first| {
            desk.apply(first, Some(3.0), ALONE)
        }),
        ("asleep, then awake", true, |desk, first| {
            desk.state().unconfirmed = None;
            desk.screen_goes("DP-1", Some("DP-2"));
            desk.state().note_before();
            desk.apply(first, None, LARGE);
        }),
    ];
    main_screen_only(|| {
        for (story, on, trial) in stories {
            for mode in ["floating", "mixed", "tiled"] {
                let what = format!("{story} {mode}");
                let mut desk = Desk::new(mode);
                let first = desk.state().space.outputs().next().unwrap().clone();
                assert_eq!(first.name(), "DP-1");
                let open = |desk: &mut Desk, size, at| match mode {
                    "tiled" => desk.tile(),
                    _ => desk.float(size, at),
                };
                let shown = open(&mut desk, (500, 400), (30, 350));
                desk.state().activate_workspace(1);
                let kind = LayoutKind::from_mode(mode).unwrap();
                desk.state().set_workspace_layout(1, kind);
                let hidden = open(&mut desk, (400, 300), (700, 90));
                // The hidden one first: the workspace of the other one is open in between.
                let look = |desk: &mut Desk| {
                    [(1, &hidden), (0, &shown)].map(|(workspace, window)| {
                        desk.state().activate_workspace(workspace);
                        desk.pump();
                        assert_eq!(desk.state().space.elements().count(), 1);
                        desk.rect(window)
                    })
                };
                let both = look(&mut desk);
                let rest = if on { FULL } else { ALONE };
                if !on {
                    desk.apply(&first, None, rest);
                }
                let before = look(&mut desk);
                desk.state().note_before();
                trial(&mut desk, &first);

                desk.apply(&first, on.then_some(1.0), rest);
                desk.state().undo_unconfirmed();
                desk.pump();
                assert_eq!(look(&mut desk), before, "{what}");
                desk.apply(&first, Some(1.0), FULL);
                let after = look(&mut desk);
                assert_eq!(after[1], both[1], "{what}");
                if mode != "tiled" {
                    // No layout takes a tile of a hidden workspace back yet.
                    assert_eq!(after[0], both[0], "{what}");
                }
            }
        }
    });
}

/// Its own monitor sleeps, so this window waits on the first screen. That one goes off
/// and on again: the window is there again, and it still waits for its monitor.
#[test]
fn a_window_that_waits_for_another_screen_goes_back_too() {
    let mut desk = Desk::new("floating");
    let first = desk.state().space.outputs().next().unwrap().clone();
    let it = desk.float((500, 400), (30, 350));
    let before = desk.rect(&it);
    let id = desk.id(&it);
    desk.state().note_before();
    let mut waits = desk.state().unconfirmed.take().unwrap().places;
    waits.get_mut(&id).unwrap().identity = "DP-3".into();
    desk.state().away = waits;
    desk.state().note_before();
    desk.apply(&first, None, (1.5, (0, 0)));
    desk.apply(&first, Some(1.0), (1.0, (1280, 0)));
    assert_ne!(desk.rect(&it), before);
    desk.state().undo_unconfirmed();
    desk.pump();
    assert_eq!(desk.rect(&it), before);
    assert_eq!(desk.state().away[&id].identity, "DP-3");
    // It does not wait any more once the user has moved it.
    desk.state().note_before();
    desk.drag(&it.1, (60.0, 60.0));
    desk.button(ButtonState::Released);
    desk.state().undo_unconfirmed();
    assert!(desk.state().away.is_empty());
}

/// The first screen cannot show the new mode and goes dark. The countdown is over before
/// it is back, and then its windows are as they were before the change.
#[test]
fn a_screen_that_is_back_after_the_countdown_has_its_windows_as_before() {
    for mode in ["floating", "mixed", "tiled"] {
        let mut desk = Desk::new(mode);
        let it = match mode {
            "tiled" => desk.tile(),
            _ => desk.float((1000, 600), (100, 90)),
        };
        let before = desk.rect(&it);
        desk.state().note_before();
        desk.change(&[("DP-1", 3.0, (0, 0)), ("DP-2", 1.0, (427, 0))]);
        desk.draw(it.0);
        let first = desk.screen_goes("DP-1", Some("DP-2"));
        desk.draw(it.0);
        desk.apply(&first, None, (1.0, (1280, 0)));
        desk.state().undo_unconfirmed();
        desk.pump();
        assert_eq!(desk.screen(&it.1).as_deref(), Some("DP-2"), "{mode}");
        desk.apply(&first, Some(1.0), (1.0, (1280, 0)));
        assert_eq!(desk.rect(&it), before, "{mode}");
        assert!(desk.state().away.is_empty(), "{mode}");
    }
}

/// The user maximises a window while the change waits for a yes. Then its monitor goes dark,
/// and the countdown ends. The window waits for that monitor as the user left it.
#[test]
fn a_window_maximised_during_the_countdown_waits_for_its_monitor() {
    let config = serde_json::json!({ "maximize": "inPlace" });
    crate::state::with_test_layout(config, || {
        let mut desk = Desk::new("floating");
        let it = desk.float((500, 400), (100, 90));
        desk.state().note_before();
        desk.change(&[("DP-1", 1.25, (0, 0)), ("DP-2", 1.0, (1024, 0))]);
        desk.windows[it.0].2.set_maximized();
        desk.pump();
        desk.draw(it.0);
        let first = desk.screen_goes("DP-1", Some("DP-2"));
        desk.draw(it.0);
        desk.apply(&first, None, (1.0, (1280, 0)));
        desk.state().undo_unconfirmed();
        desk.pump();
        assert_eq!(desk.screen(&it.1).as_deref(), Some("DP-2"));
        desk.apply(&first, Some(1.0), (1.0, (1280, 0)));
        desk.draw(it.0);
        assert_eq!(desk.rect(&it), desk.state().maximize_area_for("DP-1"));
        assert!(desk.state().away.is_empty());
    });
}

/// The user ends a maximise while the change waits for a yes. Going back does not maximise
/// the window again, and it is where it was before that.
#[test]
fn a_maximise_that_ended_during_the_countdown_stays_ended() {
    for (mode, how) in ["floating", "chill", "mixed"]
        .map(|mode| [(mode, "inPlace"), (mode, "ownWorkspace")])
        .concat()
    {
        crate::state::with_test_layout(serde_json::json!({ "maximize": how }), || {
            let case = format!("{mode}, {how}");
            let mut desk = Desk::new(mode);
            // One that is alone keeps its workspace.
            let _other = desk.float((300, 200), (20, 20));
            let it = desk.float((500, 400), (390, 200));
            let before = desk.rect(&it);
            desk.windows[it.0].2.set_maximized();
            desk.pump();
            desk.draw(it.0);
            let own = desk.state().active_workspace;
            assert_eq!(own != 0, how == "ownWorkspace", "{case}");
            if own != 0 {
                // That workspace is still there when the window has left it.
                desk.float((300, 200), (20, 20));
            }
            desk.state().note_before();
            desk.change(&[("DP-1", 1.25, (0, 0)), ("DP-2", 1.0, (1024, 0))]);
            desk.draw(it.0);
            desk.windows[it.0].2.unset_maximized();
            desk.pump();
            desk.draw(it.0);
            assert_eq!(desk.state().active_workspace, 0, "{case}");
            desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
            desk.state().undo_unconfirmed();
            desk.pump();
            desk.draw(it.0);
            assert!(crate::screenfit::fill_of(&it.1).is_none(), "{case}");
            assert_eq!(desk.state().workspace_of(&it.1), Some(0), "{case}");
            assert_eq!(desk.rect(&it), before, "{case}");
        });
    }
}

/// The user ends a fullscreen while the change waits for a yes. The place from before it is on
/// the next screen meanwhile. Going back puts the window there again, on its own screen.
#[test]
fn a_fullscreen_that_ended_during_the_countdown_stays_ended() {
    for (mode, own) in LAYOUTS.map(|mode| [(mode, false), (mode, true)]).concat() {
        for compositor in [false, true] {
            let config = serde_json::json!({
                "fullscreenToNewWorkspace": own,
                "maximize": "inPlace",
            });
            crate::state::with_test_layout(config, || {
                let case = format!("{mode}, own workspace {own}, by the compositor {compositor}");
                let mut desk = Desk::new(mode);
                let other = desk.tile();
                let it = desk.tile();
                desk.draw(other.0);
                if mode == "floating" {
                    desk.state()
                        .space
                        .map_element(it.1.clone(), (800, 200), false);
                }
                desk.glide();
                let before = desk.rect(&it);
                let fullscreen = |desk: &mut Desk, on: bool| {
                    let top = &desk.windows[it.0].2;
                    match (compositor, on) {
                        (true, _) => desk.state().set_compositor_fullscreen(&it.1, on),
                        (false, true) => top.set_fullscreen(None),
                        (false, false) => top.unset_fullscreen(),
                    }
                    desk.pump();
                    desk.draw(it.0);
                    desk.draw(other.0);
                };
                fullscreen(&mut desk, true);
                desk.state().note_before();
                desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
                desk.draw(it.0);
                fullscreen(&mut desk, false);
                desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
                desk.state().undo_unconfirmed();
                desk.pump();
                desk.draw(it.0);
                desk.draw(other.0);
                desk.glide();
                assert!(crate::screenfit::fill_of(&it.1).is_none(), "{case}");
                assert_eq!(desk.state().workspace_of(&it.1), Some(0), "{case}");
                assert_eq!(desk.rect(&it), before, "{case}");
            });
        }
    }
}

/// The window was maximised on a monitor that has gone since. Going back to the arrangement
/// before puts it on the screen it is on.
#[test]
fn a_window_from_a_monitor_that_is_gone_ends_its_maximise_during_the_countdown() {
    let config = serde_json::json!({ "maximize": "inPlace" });
    crate::state::with_test_layout(config, || {
        for mode in ["floating", "chill", "mixed"] {
            let mut desk = Desk::new(mode);
            let it = desk.float((500, 400), (1900, 200));
            desk.windows[it.0].2.set_maximized();
            desk.pump();
            desk.draw(it.0);
            desk.screen_goes("DP-2", Some("DP-1"));
            desk.state().arrange_all();
            desk.pump();
            desk.draw(it.0);
            desk.state().note_before();
            desk.change(&[("DP-1", 1.25, (0, 0))]);
            desk.draw(it.0);
            desk.windows[it.0].2.unset_maximized();
            desk.pump();
            desk.draw(it.0);
            desk.change(&[("DP-1", 1.0, (0, 0))]);
            desk.state().undo_unconfirmed();
            desk.pump();
            desk.draw(it.0);
            assert!(crate::screenfit::fill_of(&it.1).is_none(), "{mode}");
            let (now, screen) = (desk.rect(&it), Rectangle::from_size((1280, 800).into()));
            assert!(screen.contains_rect(now), "{mode}: {now:?}");
            assert_eq!(now.size, (500, 400).into(), "{mode}");
        }
    });
}

/// The window ends its maximise, and its old place is on the next screen during the change.
/// That one goes before the app has drawn the small size, and is back after the countdown. It
/// does not take the window when the app draws.
#[test]
fn a_maximise_that_ended_during_the_countdown_does_not_end_on_the_next_screen() {
    let config = serde_json::json!({ "maximize": "inPlace" });
    crate::state::with_test_layout(config, || {
        for mode in ["floating", "chill", "mixed"] {
            let mut desk = Desk::new(mode);
            let first = desk.state().space.outputs().next().unwrap().clone();
            let it = desk.float((500, 400), (1800, 20));
            let before = desk.rect(&it);
            desk.windows[it.0].2.set_maximized();
            desk.pump();
            desk.draw(it.0);
            desk.state().note_before();
            desk.change(&[("DP-2", 2.5, (1280, 0)), ("DP-1", 1.0, (1792, 0))]);
            desk.windows[it.0].2.unset_maximized();
            desk.pump();
            assert_eq!(desk.screen(&it.1).as_deref(), Some("DP-1"), "{mode}");
            desk.apply(&first, None, (2.5, (1280, 0)));
            desk.apply(&first, Some(1.0), (1.0, (1280, 0)));
            desk.state().undo_unconfirmed();
            desk.pump();
            desk.draw(it.0);
            assert_eq!(desk.rect(&it), before, "{mode}");
        }
    });
}

const LAYOUTS: [&str; 5] = ["floating", "chill", "mixed", "tiled", "smeary"];

/// What a window does before a change, for the tests in which the user lays out anew meanwhile.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Start {
    Plain,
    InAHalf,
    Maximised,
}

/// Three windows on a workspace with the layout `from`. `acts` runs while the change waits for
/// a yes. Returns each window's place at the end, and whether it is a tile there.
fn laid_out_anew(
    from: &str,
    start: Start,
    tried: bool,
    acts: &dyn Fn(&mut Desk, &[Opened]),
) -> Option<Vec<Ended>> {
    laid_out_on("DP-1", from, start, tried, acts)
}

/// [`laid_out_anew`] for the windows of the screen `on`.
fn laid_out_on(
    on: &str,
    from: &str,
    start: Start,
    tried: bool,
    acts: &dyn Fn(&mut Desk, &[Opened]),
) -> Option<Vec<Ended>> {
    let mut desk = Desk::new(from);
    desk.point((if on == "DP-1" { 640.0 } else { 1920.0 }, 400.0));
    let windows = [(); 3].map(|_| desk.tile());
    for (slot, _) in &windows {
        desk.draw(*slot);
    }
    let (slot, window) = windows[2].clone();
    match start {
        Start::Plain => {}
        Start::InAHalf => {
            if !desk.state().window_floats(&window) {
                desk.focus(&window);
                desk.state().toggle_focused_window_float();
                desk.pump();
            }
            if !desk.state().snap_to_zone(&window, SnapZone::Left) {
                return None;
            }
        }
        Start::Maximised => desk.windows[slot].2.set_maximized(),
    }
    let draw = |desk: &mut Desk| {
        for _ in 0..2 {
            desk.pump();
            for (slot, _) in &windows {
                desk.draw(*slot);
            }
            desk.state().arrange_all();
        }
        desk.glide();
        desk.pump();
    };
    draw(&mut desk);
    if tried {
        desk.state().note_before();
        desk.change(&[("DP-1", 1.25, (0, 0)), ("DP-2", 1.0, (1024, 0))]);
        draw(&mut desk);
    }
    acts(&mut desk, &windows);
    draw(&mut desk);
    if tried {
        desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
        desk.state().undo_unconfirmed();
        draw(&mut desk);
    }
    let end = windows.iter().map(|it| {
        let layouts = desk.data.state.workspaces[0].layouts.values();
        let floats = crate::layout::tracked_floats(layouts.map(|l| &**l), desk.id(it));
        (desk.rect(it), floats == Some(false))
    });
    Some(end.collect())
}

/// Tiles end where they do without the change. The other windows are on their screen.
/// Returns whether the windows can start like that there.
fn same_as_without(
    case: &str,
    from: &str,
    start: Start,
    acts: &dyn Fn(&mut Desk, &[Opened]),
) -> bool {
    let play = |tried| laid_out_anew(from, start, tried, acts);
    let (Some(with), Some(without)) = (play(true), play(false)) else {
        return false;
    };
    compare(case, &with, &without, 0);
    true
}

type Ended = (Rectangle<i32, Logical>, bool);

/// For [`same_as_without`], on the screen that starts at `x`.
fn compare(case: &str, with: &[Ended], without: &[Ended], x: i32) {
    for (n, (with, without)) in with.iter().zip(without).enumerate() {
        assert_eq!(with.1, without.1, "{case}, window {n}: a tile or not");
        if with.1 {
            assert_eq!(with.0, without.0, "{case}, window {n}");
        } else {
            let screen = rect(x, 0, 1280, 800);
            assert!(screen.contains_rect(with.0), "{case}, window {n}: {with:?}");
        }
    }
}

/// The user picks another layout while the change waits for a yes.
#[test]
fn a_layout_picked_during_the_countdown_keeps_its_windows() {
    crate::state::with_test_layout(serde_json::json!({ "maximize": "inPlace" }), || {
        for from in LAYOUTS {
            for to in LAYOUTS.into_iter().filter(|to| *to != from) {
                for start in [Start::Plain, Start::InAHalf, Start::Maximised] {
                    let kind = LayoutKind::from_mode(to).unwrap();
                    let case = format!("{from} to {to}, {start:?}");
                    same_as_without(&case, from, start, &|desk, _| {
                        desk.state().set_workspace_layout_by_user(0, kind);
                    });
                }
            }
        }
    });
}

/// The same with a layout that Voice picks, or one for this screen in the settings.
#[test]
fn a_layout_picked_another_way_during_the_countdown_keeps_its_windows() {
    use crate::voice::tools::{dispatch_snapshot, Snapshot};
    use voice_protocol::{Layout, Tool};
    let config = |mode: Option<&str>| match mode {
        Some(mode) => serde_json::json!({ "maximize": "inPlace", "outputs": { "DP-2": mode } }),
        None => serde_json::json!({ "maximize": "inPlace" }),
    };
    crate::state::with_test_layout(config(None), || {
        for (from, to, mode) in [
            ("floating", "tiled", Layout::Tiled),
            ("chill", "tiled", Layout::Tiled),
            ("floating", "mixed", Layout::Mixed),
            ("tiled", "floating", Layout::Floating),
        ] {
            for start in [Start::Plain, Start::InAHalf, Start::Maximised] {
                let case = format!("{from} to {to}, {start:?}");
                let ran = same_as_without(&format!("{case}, Voice"), from, start, &|desk, _| {
                    let state = desk.state();
                    let now = Snapshot::capture(state);
                    dispatch_snapshot(state, &now, Tool::SetLayout { mode }).unwrap();
                });
                // A layout without floats has no snaps.
                let runs = from != "tiled" || !matches!(start, Start::InAHalf);
                assert_eq!(ran, runs, "{case}, Voice");
                // The other screen has a layout of its own.
                let play = |tried| {
                    crate::state::change_test_layout(config(Some(from)));
                    laid_out_on("DP-2", from, start, tried, &|desk, _| {
                        crate::state::change_test_layout(config(Some(to)));
                        desk.state().arrange_all();
                    })
                };
                let (with, without) = (play(true), play(false));
                assert_eq!(with.is_some(), runs, "{case}, settings");
                if let (Some(with), Some(without)) = (with, without) {
                    compare(&format!("{case}, settings"), &with, &without, 1280);
                }
                crate::state::change_test_layout(config(None));
            }
        }
    });
}

/// The user lets a window float, or makes it a tile, while the change waits for a yes.
#[test]
fn a_window_that_floats_or_not_since_the_countdown_began_stays_so() {
    crate::state::with_test_layout(serde_json::json!({ "maximize": "inPlace" }), || {
        for from in ["mixed", "smeary"] {
            for start in [Start::Plain, Start::InAHalf] {
                for n in 0..3 {
                    let case = format!("{from}, {start:?}, window {n}");
                    same_as_without(&case, from, start, &|desk, windows| {
                        desk.focus(&windows[n].1);
                        desk.state().toggle_focused_window_float();
                    });
                    same_as_without(
                        &format!("{case}, its app"),
                        from,
                        start,
                        &|desk, windows| {
                            desk.focus(&windows[n].1);
                            desk.windows[windows[n].0].2.set_app_id("test".into());
                            desk.pump();
                            desk.state().toggle_focused_app_always_float();
                            if matches!(start, Start::InAHalf) {
                                // It floats already. Now it is a tile.
                                desk.state().toggle_focused_app_always_float();
                            }
                        },
                    );
                }
            }
        }
    });
}

/// A lane is out of view when its monitor goes to sleep during the countdown. The user picks
/// another layout before the monitor is back.
#[test]
fn a_lane_out_of_view_is_on_its_screen_again_in_another_layout() {
    for to in ["floating", "chill", "mixed", "tiled"] {
        let mut desk = Desk::new("smeary");
        let first = desk.state().space.outputs().next().unwrap().clone();
        let windows = [(); 3].map(|_| desk.tile());
        desk.state().note_before();
        desk.change(&[("DP-1", 1.25, (0, 0)), ("DP-2", 1.0, (1024, 0))]);
        desk.apply(&first, None, (1.0, (1280, 0)));
        desk.state().undo_unconfirmed();
        desk.pump();
        // Not the user's own choice of a layout: that one renews what is noted.
        let kind = LayoutKind::from_mode(to).unwrap();
        desk.state().set_workspace_layout(0, kind);
        desk.pump();
        desk.apply(&first, Some(1.0), (1.0, (1280, 0)));
        for (slot, _) in &windows {
            desk.draw(*slot);
        }
        desk.state().arrange_all();
        desk.glide();
        for it in &windows {
            let now = desk.rect(it);
            assert!(rect(0, 0, 1280, 800).contains_rect(now), "{to}: {now:?}");
        }
    }
}

/// Only the main screen is another one during the countdown, and nothing moves. The user
/// opens another workspace. Each window is on its own workspace again after that.
#[test]
fn another_main_screen_leaves_each_window_on_its_workspace() {
    let config = serde_json::json!({ "workspacesOnlyOnPrimary": true });
    crate::state::with_test_layout(config, || {
        for mode in LAYOUTS {
            let mut desk = Desk::new(mode);
            let main = |desk: &mut Desk, name: &str| {
                crate::udev::with_windows(desk.state(), |state| {
                    state.displays.primary = Some(name.into());
                });
                desk.state().arrange_all();
                desk.pump();
            };
            main(&mut desk, "DP-1");
            let first = desk.tile();
            // It keeps the first workspace alive.
            desk.point((1900.0, 400.0));
            let side = desk.tile();
            desk.point((600.0, 400.0));
            desk.state().activate_workspace(1);
            desk.pump();
            desk.state()
                .set_workspace_layout(1, LayoutKind::from_mode(mode).unwrap());
            let second = desk.tile();
            desk.state().activate_workspace(0);
            desk.pump();
            desk.state().note_before();
            main(&mut desk, "DP-2");
            desk.state().activate_workspace(1);
            desk.pump();
            main(&mut desk, "DP-1");
            desk.state().undo_unconfirmed();
            desk.pump();
            let on = [&first, &second, &side].map(|it| desk.data.state.workspace_of(&it.1));
            // The other screen shows its window on every workspace.
            assert_eq!(on, [Some(0), Some(1), Some(1)], "{mode}");
        }
    });
}

/// The user holds a wide window near its right edge when its screen gets smaller. It is still
/// at the pointer once its app has drawn the smaller size.
#[test]
fn a_dragged_window_that_gets_smaller_stays_at_the_pointer() {
    for (size, from, to) in [
        ((1200, 500), (1200.0, 60.0), (400.0, 60.0)),
        ((500, 700), (60.0, 700.0), (60.0, 250.0)),
    ] {
        let mut desk = Desk::new("floating");
        let it = desk.float(size, (40, 40));
        let start = desk.press(from);
        let serial = SERIAL_COUNTER.next_serial();
        assert!(desk.state().start_window_move(it.1.clone(), start, serial));
        desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
        desk.draw(it.0);
        desk.point(to);
        desk.button(ButtonState::Released);
        desk.pump();
        let now = desk.rect(&it);
        assert!(now.size.w <= 624 && now.size.h <= 384, "{now:?}");
        let end = now.loc + now.size;
        assert!(end.x >= to.0 as i32 && end.y >= to.1 as i32, "{now:?}");
    }
}

/// The window had a half of its screen, or was maximised, before its fullscreen. That is what
/// it goes back to when the fullscreen ends while the change waits for a yes.
#[test]
fn a_fullscreen_that_ends_during_the_countdown_gives_back_what_was_before() {
    for (mode, own) in ["floating", "chill", "mixed"]
        .map(|mode| [(mode, false), (mode, true)])
        .concat()
    {
        // `off`: the change turns the screen of the window off.
        for (start, compositor, off) in [Start::InAHalf, Start::Maximised]
            .map(|start| {
                [(false, false), (false, true), (true, false), (true, true)]
                    .map(|(c, off)| (start, c, off))
            })
            .concat()
        {
            let config = serde_json::json!({
                "fullscreenToNewWorkspace": own,
                "maximize": "inPlace",
            });
            crate::state::with_test_layout(config, || {
                let case =
                    format!("{mode}, own {own}, {start:?}, compositor {compositor}, off {off}");
                let mut desk = Desk::new(mode);
                let first = desk.state().space.outputs().next().unwrap().clone();
                let it = desk.float((500, 400), (300, 200));
                match start {
                    Start::InAHalf => {
                        assert!(desk.state().snap_to_zone(&it.1, SnapZone::Left), "{case}");
                    }
                    _ => desk.windows[it.0].2.set_maximized(),
                }
                let draw = |desk: &mut Desk| {
                    desk.pump();
                    desk.draw(it.0);
                    desk.pump();
                };
                draw(&mut desk);
                let looks = |desk: &Desk| {
                    let fill = crate::screenfit::fill_of(&it.1).map(|(fill, _)| fill);
                    let half = crate::snap::record(&it.1).is_some();
                    (desk.rect(&it), fill, half)
                };
                let before = looks(&desk);
                let fullscreen = |desk: &mut Desk, on: bool| {
                    let top = &desk.windows[it.0].2;
                    match (compositor, on) {
                        (true, _) => desk.state().set_compositor_fullscreen(&it.1, on),
                        (false, true) => top.set_fullscreen(None),
                        (false, false) => top.unset_fullscreen(),
                    }
                };
                fullscreen(&mut desk, true);
                draw(&mut desk);
                desk.state().note_before();
                if off {
                    desk.apply(&first, None, (1.0, (1280, 0)));
                } else {
                    desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
                }
                draw(&mut desk);
                fullscreen(&mut desk, false);
                draw(&mut desk);
                if off {
                    desk.apply(&first, Some(1.0), (1.0, (1280, 0)));
                } else {
                    desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
                }
                desk.state().undo_unconfirmed();
                draw(&mut desk);
                assert_eq!(looks(&desk), before, "{case}");
            });
        }
    }
}

/// The user picks another layout that lets windows float, on a screen that is too small for one
/// of them for the moment. It has its old size again after that.
#[test]
fn a_float_has_its_size_again_in_a_layout_picked_during_the_countdown() {
    for (from, to) in [("floating", "chill"), ("chill", "floating")] {
        let mut desk = Desk::new(from);
        let it = desk.float((900, 600), (100, 50));
        let draw = |desk: &mut Desk| {
            desk.pump();
            desk.draw(it.0);
            desk.state().arrange_all();
            desk.glide();
            desk.pump();
        };
        desk.state().note_before();
        desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
        draw(&mut desk);
        assert!(desk.rect(&it).size.w < 700, "{from} to {to}");
        let kind = LayoutKind::from_mode(to).unwrap();
        desk.state().set_workspace_layout_by_user(0, kind);
        draw(&mut desk);
        desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
        desk.state().undo_unconfirmed();
        draw(&mut desk);
        assert_eq!(desk.rect(&it).size, (900, 600).into(), "{from} to {to}");
    }
}

/// A monitor sleeps, with a maximised window and one in a half. The user picks a layout with
/// tiles, also while a change waits for a yes. Both are tiles on the monitor when it is back.
#[test]
fn a_layout_picked_while_a_monitor_sleeps_is_there_when_it_is_back() {
    crate::state::with_test_layout(serde_json::json!({ "maximize": "inPlace" }), || {
        // From Chill to Mixed every window goes on floating.
        for (from, to) in [
            ("floating", "mixed"),
            ("floating", "tiled"),
            ("chill", "tiled"),
        ] {
            for tries in [false, true] {
                let case = format!("{from} to {to}, tries {tries}");
                let mut desk = Desk::new(from);
                let other = desk.float((300, 200), (100, 100));
                let half = desk.float((300, 200), (1400, 100));
                let full = desk.float((300, 200), (1500, 300));
                assert!(desk.state().snap_to_zone(&half.1, SnapZone::Left), "{case}");
                desk.windows[full.0].2.set_maximized();
                let draw = |desk: &mut Desk| {
                    for (slot, _) in [&other, &half, &full] {
                        desk.pump();
                        desk.draw(*slot);
                    }
                    desk.state().arrange_all();
                    desk.glide();
                    desk.pump();
                };
                draw(&mut desk);
                let side = desk.side.clone();
                desk.screen_goes("DP-2", Some("DP-1"));
                draw(&mut desk);
                if tries {
                    desk.state().note_before();
                    desk.change(&[("DP-1", 1.25, (0, 0))]);
                    draw(&mut desk);
                }
                let kind = LayoutKind::from_mode(to).unwrap();
                desk.state().set_workspace_layout_by_user(0, kind);
                draw(&mut desk);
                if tries {
                    desk.change(&[("DP-1", 1.0, (0, 0))]);
                    desk.state().undo_unconfirmed();
                    draw(&mut desk);
                }
                desk.screen_returns(&side);
                draw(&mut desk);
                for it in [&half, &full] {
                    let layouts = &desk.data.state.workspaces[0].layouts;
                    let tile = layouts["DP-2"].tracks(desk.id(it));
                    assert!(tile && !layouts["DP-2"].floats(desk.id(it)), "{case}");
                    assert!(crate::snap::record(&it.1).is_none(), "{case}");
                    let now = desk.rect(it);
                    assert!(
                        rect(1280, 0, 1280, 800).contains_rect(now),
                        "{case}: {now:?}"
                    );
                    assert!(now.size.w < 700, "{case}: {now:?}");
                }
                assert!(!desk.rect(&half).overlaps(desk.rect(&full)), "{case}");
            }
        }
    });
}

/// With workspaces only on the main screen, the other one shows the same windows on all of
/// them. The user opens another workspace while the change waits for a yes.
#[test]
fn a_side_screen_is_left_alone_when_another_workspace_opens_during_the_countdown() {
    let config = serde_json::json!({ "workspacesOnlyOnPrimary": true });
    crate::state::with_test_layout(config, || {
        for mode in ["mixed", "tiled", "smeary", "chill", "floating"] {
            let mut desk = Desk::new(mode);
            desk.state().displays.primary = Some("DP-1".into());
            let _main = desk.tile();
            desk.point((1900.0, 400.0));
            let side = [desk.tile(), desk.tile()];
            for (slot, _) in &side {
                desk.draw(*slot);
            }
            if matches!(mode, "mixed" | "tiled") {
                desk.state().with_layout_on("DP-2", |layout, space, area| {
                    let gap = layout.pointer_action(space, area, (1920.0, 400.0).into());
                    let PointerAction::ResizeGutter { gutter } = gap else {
                        panic!("{mode}: no gap there");
                    };
                    layout.resize_gutter(&gutter, 0.2);
                });
                desk.state().arrange_all();
                desk.pump();
            }
            for (slot, _) in &side {
                desk.draw(*slot);
            }
            let before = [0, 1].map(|i| desk.rect(&side[i]));
            desk.state().note_before();
            desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
            desk.state().activate_workspace(1);
            desk.pump();
            desk.focus(&side[1].1);
            desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
            desk.state().undo_unconfirmed();
            desk.pump();
            for (slot, _) in &side {
                desk.draw(*slot);
            }
            assert_eq!([0, 1].map(|i| desk.rect(&side[i])), before, "{mode}");
            assert_eq!(desk.focused(), Some(desk.id(&side[1])), "{mode}");
            assert_eq!(desk.state().active_workspace, 1, "{mode}");
        }
    });
}

/// A fullscreen window has a workspace to itself, with workspaces only on the main screen. The
/// user tries another main screen and does not keep it. The window still goes back to its
/// first workspace when it ends that.
#[test]
fn a_fullscreen_window_keeps_its_way_back_while_another_main_screen_is_tried() {
    let config = serde_json::json!({ "workspacesOnlyOnPrimary": true });
    crate::state::with_test_layout(config, || {
        let mut desk = Desk::new("floating");
        desk.state().displays.primary = Some("DP-1".into());
        let _other = desk.float((300, 200), (50, 50));
        let it = desk.float((500, 400), (400, 300));
        let before = desk.rect(&it);
        desk.windows[it.0].2.set_fullscreen(None);
        desk.pump();
        desk.draw(it.0);
        assert_eq!(desk.state().active_workspace, 1);
        desk.state().note_before();
        for main in ["DP-2", "DP-1"] {
            crate::udev::with_windows(desk.state(), |state| {
                state.displays.primary = Some(main.into());
            });
            desk.state().arrange_all();
            desk.pump();
            desk.draw(it.0);
        }
        desk.state().undo_unconfirmed();
        desk.pump();
        desk.windows[it.0].2.unset_fullscreen();
        desk.pump();
        desk.draw(it.0);
        assert_eq!(desk.state().active_workspace, 0);
        assert_eq!(desk.rect(&it), before);
    });
}

/// An app that cannot get as narrow as its tile lies half on the next screen, and that
/// one takes its window. Nobody says yes, so it comes back, also from a screen where
/// every window floats. (A strip keeps such a window.)
#[test]
fn a_wide_window_comes_back_from_the_next_screen() {
    for mode in ["tiled", "mixed"] {
        wide_window(mode, serde_json::json!({}));
        wide_window(
            mode,
            serde_json::json!({ "outputs": { "DP-2": "floating" } }),
        );
    }
}

fn wide_window(mode: &str, layout: serde_json::Value) {
    let what = format!("{mode} {layout}");
    crate::state::with_test_layout(layout, || {
        let mut desk = Desk::new(mode);
        let tiles = [desk.tile(), desk.tile()];
        let before = tiles.each_ref().map(|w| desk.rect(w));
        desk.state().note_before();
        desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
        desk.draw_as(tiles[1].0, (700, 384));
        desk.state().arrange_all();
        desk.pump();
        let id = desk.id(&tiles[1]);
        let holds = |desk: &Desk, name: &str| {
            let layout = desk.data.state.workspaces[0].layout(name);
            layout.is_some_and(|l| l.tracks(id))
        };
        assert!(!holds(&desk, "DP-1"), "{what}");
        assert_eq!(desk.screen(&tiles[1].1).as_deref(), Some("DP-2"), "{what}");
        desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
        desk.state().undo_unconfirmed();
        desk.pump();
        assert!(holds(&desk, "DP-1") && !holds(&desk, "DP-2"), "{what}");
        assert_eq!(tiles.each_ref().map(|w| desk.rect(w)), before, "{what}");
    });
}

/// The same, and the next screen goes dark during the countdown. The window is at home
/// again, so it does not go there when that screen is back.
#[test]
fn a_wide_window_does_not_wait_for_the_next_screen() {
    let mut desk = Desk::new("tiled");
    let it = desk.tile();
    let before = desk.rect(&it);
    desk.state().note_before();
    desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
    desk.draw_as(it.0, (1300, 384));
    desk.state().arrange_all();
    desk.pump();
    assert_eq!(desk.screen(&it.1).as_deref(), Some("DP-2"));
    let second = desk.screen_goes("DP-2", Some("DP-1"));
    desk.change(&[("DP-1", 1.0, (0, 0))]);
    desk.state().undo_unconfirmed();
    desk.pump();
    assert_eq!(desk.rect(&it), before);
    desk.state().space.map_output(&second, (1280, 0));
    desk.state().return_away();
    desk.state().arrange_all();
    desk.pump();
    assert_eq!(desk.rect(&it), before);
}

/// Nobody says yes to a change of the first screen. What happened on the other one in
/// the meantime has nothing to do with it.
#[test]
fn going_back_leaves_the_other_screen_alone() {
    let mut desk = Desk::new("chill");
    let one = desk.float((500, 400), (1500, 200));
    desk.state().note_before();
    desk.change(&[("DP-1", 2.0, (0, 0))]);
    desk.point((1900.0, 700.0));
    let two = desk.tile();
    assert_eq!(desk.screen(&two.1).as_deref(), Some("DP-2"));
    let beside = desk.rect(&one);
    assert_ne!(beside.loc, (1500, 200).into());
    desk.change(&[("DP-1", 1.0, (0, 0))]);
    desk.state().undo_unconfirmed();
    desk.pump();
    assert_eq!(desk.rect(&one), beside);
}

/// Nobody says yes, but the user put this window on the other screen meanwhile.
#[test]
fn a_window_the_user_sent_to_another_screen_stays_there() {
    let in_overview = |desk: &mut Desk| {
        desk.state().set_overview(true, false);
        desk.point((512.0, 340.0));
        click(desk.state(), true);
        for to in [(600.0, 400.0), (1664.0, 400.0)] {
            desk.state().update_overview_drag(to.into());
            desk.point(to);
        }
        click(desk.state(), false);
        desk.state().set_overview(false, false);
    };
    let with_voice = |desk: &mut Desk| {
        use crate::voice::tools::{dispatch_snapshot, Snapshot};
        let target = voice_protocol::Screen::Right;
        let tool = voice_protocol::Tool::MoveToScreen { target };
        let now = Snapshot::capture(desk.state());
        dispatch_snapshot(desk.state(), &now, tool).unwrap();
    };
    for send in [in_overview as fn(&mut Desk), with_voice] {
        let mut desk = Desk::new("floating");
        let it = desk.float((900, 600), (190, 100));
        desk.state().note_before();
        desk.change(&[("DP-1", 1.25, (0, 0)), ("DP-2", 1.0, (1024, 0))]);
        let id = desk.id(&it);
        let noted = |desk: &mut Desk| {
            desk.state()
                .unconfirmed
                .as_ref()
                .unwrap()
                .places
                .contains_key(&id)
        };
        assert!(noted(&mut desk));
        send(&mut desk);
        assert!(!noted(&mut desk));
        desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
        desk.state().undo_unconfirmed();
        assert_eq!(desk.screen(&it.1).as_deref(), Some("DP-2"));
    }
}

/// The tile beside it closed during the countdown, so it has more room when it goes back.
#[test]
fn a_tile_goes_back_to_the_room_it_has_by_now() {
    let mut desk = Desk::new("tiled");
    let [closes, stays] = [desk.open(), desk.open()];
    desk.draw(closes.0);
    desk.draw(stays.0);
    desk.state().note_before();
    desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
    let (_, xdg, top) = &desk.windows[closes.0];
    top.destroy();
    xdg.destroy();
    desk.pump();
    desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
    desk.state().undo_unconfirmed();
    desk.pump();
    assert_eq!(desk.rect(&stays), rect(8, 8, 1264, 784));
}

/// A copy shows the windows of another screen. They stay there when it ends.
#[test]
fn a_copy_takes_no_windows_along() {
    let mut desk = Desk::new("floating");
    let it = desk.float((400, 300), (1700, 250));
    let state = desk.state();
    state.displays.primary = Some("DP-2".into());
    let copy = ("DP-1".to_string(), "DP-2".to_string());
    state.displays.mirrors.insert(copy.0, copy.1);
    crate::udev::sync_mirror_positions(state);
    let first = state.space.outputs().next().unwrap();
    assert_eq!(first.name(), "DP-1");
    assert_eq!(state.space.output_geometry(first).unwrap().loc.x, 1280);
    state.displays.mirrors.clear();
    desk.change(&[("DP-1", 1.0, (0, 0))]);
    assert_eq!(desk.rect(&it), rect(1700, 250, 400, 300));
}

/// One of two screens goes, and the user saved another place for the one that is left.
#[test]
fn windows_go_with_the_screen_that_is_left() {
    let mut desk = Desk::new("floating");
    let it = desk.float((400, 300), (440, 250));
    let main = desk.screen_goes("DP-1", Some("DP-2"));
    let there = desk.rect(&it);
    assert_eq!(desk.screen(&it.1).as_deref(), Some("DP-2"));
    desk.change(&[("DP-2", 1.0, (0, 0))]);
    assert_eq!(desk.rect(&it).loc, there.loc - Point::from((1280, 0)));
    desk.change(&[("DP-2", 1.0, (1280, 0))]);
    desk.screen_returns(&main);
    assert_eq!(desk.rect(&it), rect(440, 250, 400, 300));
}

/// The next change comes before the app has drawn the size of the first one.
#[test]
fn a_large_float_stays_on_its_screen() {
    for mode in ["floating", "chill", "mixed", "tiled"] {
        let mut desk = Desk::new(mode);
        let it = desk.float((1200, 700), (40, 50));
        desk.change(&[("DP-1", 3.0, (0, 0)), ("DP-2", 1.0, (427, 0))]);
        desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
        desk.draw(it.0);
        desk.state().arrange_all();
        assert_eq!(desk.screen(&it.1).as_deref(), Some("DP-1"), "{mode}");
        let at = desk.rect(&it);
        assert!(rect(0, 0, 640, 400).contains_rect(at), "{mode} {at:?}");
    }
}

#[test]
fn the_pointer_stays_at_its_spot_on_the_screen() {
    let mut desk = Desk::new("floating");
    let it = desk.float((400, 300), (872, 492));
    let place = |desk: &mut Desk| {
        let pointer = desk.state().seat.get_pointer().unwrap();
        pointer.current_location()
    };
    desk.point((960.0, 600.0));
    desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
    assert_eq!(place(&mut desk), (480.0, 300.0).into());
    let focus = desk.state().seat.get_pointer().unwrap().current_focus();
    assert_eq!(focus.as_ref(), it.1.toplevel().map(|t| t.wl_surface()));
    // The second screen only gets another place.
    desk.point((1000.0, 300.0));
    desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (1280, 0))]);
    assert_eq!(place(&mut desk), (1640.0, 300.0).into());
    // A new screen has its place already, and the one that was there moves away.
    desk.point((100.0, 200.0));
    let (id, scale) = (("ACM", "New", "SERIAL"), Scale::Integer(1));
    let size = (1280, 800);
    plug(
        desk.state(),
        "DP-4",
        id,
        size,
        Transform::Normal,
        scale,
        (0, 0),
    );
    desk.change(&[("DP-1", 1.0, (2560, 0))]);
    assert_eq!(place(&mut desk), (2660.0, 200.0).into());
}

/// An app that is hidden can draw all the same.
#[test]
fn a_hidden_window_has_the_size_it_has_drawn() {
    let mut desk = Desk::new("floating");
    let hidden = desk.float((1200, 700), (40, 50));
    let minimized = desk.float((1200, 700), (40, 50));
    assert!(desk.state().minimize_window(&minimized.1));
    desk.state().activate_workspace(1);
    desk.change(&[("DP-1", 2.0, (0, 0)), ("DP-2", 1.0, (640, 0))]);
    for (slot, window) in [&hidden, &minimized] {
        desk.draw(*slot);
        assert_eq!(window.geometry().size, (624, 384).into());
    }
}

/// The main monitor goes to sleep, and the next one is much smaller. The middle of a window that
/// fills its screen is on the third one until its app has drawn the new size.
#[test]
fn a_window_that_fills_its_screen_goes_to_the_layout_of_a_small_one() {
    let config = serde_json::json!({
        "workspacesOnlyOnPrimary": true, "fullscreenToNewWorkspace": false, "maximize": "inPlace"
    });
    crate::state::with_test_layout(config, || {
        for maximised in [false, true] {
            let mut desk = Desk::new("mixed");
            desk.change(&[("DP-1", 1.0, (0, 0)), ("DP-2", 2.0, (1280, 0))]);
            plug(
                desk.state(),
                "DP-4",
                ("ACM", "Third", "SERIAL"),
                (1280, 800),
                Transform::Normal,
                Scale::Integer(1),
                (1920, 0),
            );
            desk.state().arrange_all();
            let it = desk.float((500, 400), (300, 200));
            let top = &desk.windows[it.0].2;
            if maximised {
                top.set_maximized();
            } else {
                top.set_fullscreen(None);
            }
            desk.pump();
            desk.draw(it.0);
            desk.screen_goes("DP-1", Some("DP-2"));
            let id = desk.id(&it);
            let layouts = &desk.data.state.workspaces[0].layouts;
            let has = layouts.iter().filter(|(_, l)| l.tracks(id));
            let has: Vec<_> = has.map(|(name, l)| (name.as_str(), l.floats(id))).collect();
            assert_eq!(has, [("DP-2", true)], "{maximised}");
        }
    });
}

/// One of three monitors goes off while a change waits for a yes. Then another one gets a layout
/// of its own. The windows of the first go back to where they were.
#[test]
fn a_new_layout_on_one_screen_leaves_the_notes_of_another() {
    use crate::screenfit::desk::{plug, DP3_ID};
    use smithay::utils::Transform;
    let config = |mode: &str| serde_json::json!({ "outputs": { "DP-2": mode, "DP-3": "floating" }});
    crate::state::with_test_layout(config("floating"), || {
        let mut desk = Desk::new("floating");
        let (size, scale) = ((1280, 800), Scale::Integer(1));
        let at = (2560, 0);
        plug(
            desk.state(),
            "DP-3",
            DP3_ID,
            size,
            Transform::Normal,
            scale,
            at,
        );
        desk.state().arrange_all();
        let it = desk.float((500, 400), (2700, 150));
        let before = desk.rect(&it);
        desk.state().note_before();
        let gone =
            crate::udev::with_windows(desk.state(), |state| unplug(state, "DP-3", Some("DP-1")));
        let settle = |desk: &mut Desk| {
            for _ in 0..2 {
                desk.state().arrange_all();
                desk.pump();
                desk.draw(it.0);
            }
        };
        settle(&mut desk);
        assert_eq!(desk.screen(&it.1).as_deref(), Some("DP-2"));
        crate::state::change_test_layout(config("tiled"));
        settle(&mut desk);
        crate::udev::with_windows(desk.state(), |state| state.space.map_output(&gone, at));
        desk.state().return_away();
        desk.state().undo_unconfirmed();
        settle(&mut desk);
        assert_eq!(desk.rect(&it), before);
    });
}

/// An app often picks its first size without a look at the screen. On a small one the
/// lower end of its window, or the buttons of its dialog, would be out of reach.
#[test]
fn a_window_that_opens_too_large_is_asked_to_fit() {
    // Chill keeps a margin of 8 all round.
    for (mode, room) in [
        ("chill", rect(8, 48, 1264, 744)),
        ("floating", rect(0, 40, 1280, 760)),
    ] {
        let mut desk = Desk::new(mode);
        desk.bar(40);
        let screen = rect(0, 40, 1280, 760);
        let inside = |desk: &Desk, window: &Window, room: Rectangle<i32, Logical>| {
            let now = desk.data.state.space.element_geometry(window).unwrap();
            assert!(room.contains_rect(now), "{mode}: {now:?}");
        };
        let (main, window) = desk.create();
        desk.draw_as(main, (1200, 900));
        assert_eq!(desk.app.sizes[&main], (1200, room.size.h), "{mode}");
        desk.draw(main);
        desk.glide();
        inside(&desk, &window, room);

        let (slot, dialog) = desk.create_over(Some(main));
        desk.draw_as(slot, (500, 900));
        assert_eq!(desk.app.sizes[&slot], (500, 760), "{mode}");
        desk.draw(slot);
        desk.glide();
        inside(&desk, &dialog, screen);

        // One that fits, and one that cannot be any smaller, keep their size.
        let (slot, window) = desk.create();
        desk.draw_as(slot, (400, 300));
        let (fixed, large) = desk.create();
        desk.windows[fixed].2.set_min_size(1000, 900);
        desk.draw_as(fixed, (1000, 900));
        for (slot, window, size) in [(slot, window, (400, 300)), (fixed, large, (1000, 900))] {
            let asked = desk.app.sizes.get(&slot).copied().unwrap_or_default();
            assert_eq!(asked, (0, 0), "{mode}");
            assert_eq!(window.geometry().size, size.into(), "{mode}");
        }
    }
}

/// It is drawn for the first time while the user drags another window, or while its workspace
/// is hidden, and is placed after that.
#[test]
fn a_window_that_opens_out_of_turn_is_asked_to_fit() {
    for mode in ["chill", "floating"] {
        for hidden in [true, false] {
            let mut desk = Desk::new(mode);
            let (_, other) = desk.open();
            let (slot, window) = desk.create();
            if hidden {
                desk.state().activate_workspace(1);
                desk.draw_as(slot, (1200, 900));
                desk.state().activate_workspace(0);
            } else {
                desk.drag(&other, (300.0, 300.0));
                desk.draw_as(slot, (1200, 900));
                desk.button(ButtonState::Released);
            }
            desk.pump();
            desk.glide();
            desk.pump();
            desk.draw(slot);
            desk.glide();
            let now = desk.data.state.space.element_geometry(&window).unwrap();
            assert_eq!(now.size.w, 1200, "{mode}, hidden: {hidden}");
            let screen = rect(0, 0, 1280, 800);
            assert!(
                screen.contains_rect(now),
                "{mode}, hidden: {hidden}: {now:?}"
            );
        }
    }
}

/// Its app draws it as large as the screen once more after the user has ended that.
#[test]
fn a_window_that_opens_maximised_gets_the_size_of_its_app_after_that() {
    for mode in ["chill", "floating"] {
        let mut desk = Desk::new(mode);
        let (slot, window) = desk.create();
        desk.windows[slot].2.set_maximized();
        desk.pump();
        desk.draw(slot);
        let full = desk.app.sizes[&slot];
        assert_eq!(full, (1280, 800), "{mode}");
        desk.windows[slot].2.unset_maximized();
        desk.pump();
        desk.draw_as(slot, full);
        desk.glide();
        desk.pump();
        assert_eq!(desk.app.sizes[&slot], (0, 0), "{mode}");
        desk.draw(slot);
        assert_eq!(window.geometry().size, (300, 200).into(), "{mode}");
    }
}

/// The user has made it higher than the screen. It is no new window when it comes back.
#[test]
fn a_window_that_comes_back_keeps_a_size_larger_than_the_screen() {
    for mode in ["chill", "floating"] {
        let mut desk = Desk::new(mode);
        let (slot, window) = desk.open();
        desk.ask(&window, (400, 900));
        desk.draw(slot);
        desk.glide();
        desk.windows[slot].2.set_maximized();
        desk.pump();
        desk.draw(slot);
        let id = u32::try_from(window_state(&window).unwrap().id).unwrap();
        assert!(desk.state().minimize_window(&window), "{mode}");
        assert!(desk.state().restore_window_by_id(id), "{mode}");
        desk.pump();
        desk.windows[slot].2.unset_maximized();
        for _ in 0..2 {
            desk.pump();
            desk.draw(slot);
            desk.glide();
        }
        assert_eq!(window.geometry().size, (400, 900).into(), "{mode}");
    }
}

/// The size it was asked for is for its first picture. What its app makes of the window after
/// that stays when the keyboard goes to another one.
#[test]
fn a_window_that_was_asked_to_fit_can_take_another_size() {
    for mode in ["chill", "floating"] {
        let mut desk = Desk::new(mode);
        let (_, other) = desk.open();
        let (slot, window) = desk.create();
        desk.draw_as(slot, (1200, 900));
        let fitted = desk.app.sizes[&slot];
        assert!(fitted.1 <= 800, "{mode}: {fitted:?}");
        desk.draw(slot);
        let focus = |desk: &mut Desk, window: &Window| {
            let id = window_state(window).unwrap().id;
            desk.state().focus_window_by_id(id as u32);
            desk.pump();
        };
        focus(&mut desk, &other);
        assert_eq!(desk.app.sizes[&slot], fitted, "{mode}");
        focus(&mut desk, &window);
        desk.draw_as(slot, (600, 500));
        focus(&mut desk, &other);
        desk.draw(slot);
        assert_ne!(desk.app.sizes[&slot], fitted, "{mode}");
    }
}

/// A dialog gets its place over its window, and its size, like one that opens in sight.
#[test]
fn a_dialog_that_opens_out_of_turn_is_asked_to_fit() {
    for mode in ["chill", "floating"] {
        for hidden in [true, false] {
            let mut desk = Desk::new(mode);
            let (main, other) = desk.open();
            let (slot, dialog) = desk.create_over(Some(main));
            if hidden {
                desk.state().activate_workspace(1);
                desk.draw_as(slot, (500, 900));
                desk.state().activate_workspace(0);
            } else {
                desk.drag(&other, (300.0, 300.0));
                desk.draw_as(slot, (500, 900));
                desk.button(ButtonState::Released);
            }
            for _ in 0..2 {
                desk.pump();
                desk.glide();
            }
            assert_eq!(
                desk.app.sizes[&slot],
                (500, 800),
                "{mode}, hidden: {hidden}"
            );
            desk.draw(slot);
            desk.glide();
            let now = desk.data.state.space.element_geometry(&dialog).unwrap();
            let screen = rect(0, 0, 1280, 800);
            assert!(
                screen.contains_rect(now) && now.loc.x > 0,
                "{mode}, hidden: {hidden}: {now:?}"
            );
        }
    }
}

/// The same while nobody sees it.
#[test]
fn a_hidden_window_that_was_asked_to_fit_can_take_another_size() {
    for mode in ["chill", "floating"] {
        for minimised in [true, false] {
            let mut desk = Desk::new(mode);
            let (slot, window) = desk.create();
            desk.draw_as(slot, (1200, 900));
            let fitted = desk.app.sizes[&slot];
            desk.draw(slot);
            desk.glide();
            let id = u32::try_from(window_state(&window).unwrap().id).unwrap();
            if minimised {
                assert!(desk.state().minimize_window(&window));
            } else {
                desk.state().activate_workspace(1);
            }
            desk.pump();
            desk.draw_as(slot, (600, 500));
            if minimised {
                assert!(desk.state().restore_window_by_id(id));
            } else {
                desk.state().activate_workspace(0);
            }
            desk.pump();
            let asked = desk.app.sizes[&slot];
            assert_ne!(asked, fitted, "{mode}, minimised: {minimised}");
        }
    }
}

/// Alone on the screen a tile is as large as the room that Chill has. A terminal keeps to whole
/// rows and never draws that very size.
#[test]
fn a_tile_as_large_as_the_first_size_keeps_it() {
    let mut desk = Desk::new("chill");
    let (slot, _) = desk.create();
    desk.draw_as(slot, (1400, 900));
    let fitted = desk.app.sizes[&slot];
    desk.draw(slot);
    let tiling = LayoutKind::from_mode("tiled").unwrap();
    desk.state().set_workspace_layout(0, tiling);
    desk.pump();
    assert_eq!(desk.app.sizes[&slot], fitted, "the tile has another size");
    desk.draw_as(slot, (fitted.0 - 4, fitted.1 - 4));
    desk.state().activate_workspace(1);
    desk.state().activate_workspace(0);
    desk.pump();
    assert_eq!(desk.app.sizes[&slot], fitted);
}

/// Another window is sent to the hidden workspace where it waits for its first picture.
#[test]
fn a_window_that_opens_out_of_sight_beside_a_new_one_is_asked_to_fit() {
    let mut desk = Desk::new("chill");
    let (slot, window) = desk.create();
    let (fixed, large) = desk.create();
    let (over, dialog) = desk.create_over(Some(slot));
    desk.windows[fixed].2.set_min_size(1000, 900);
    desk.state().activate_workspace(1);
    let (_, other) = desk.open();
    desk.state().move_window_to_workspace(&other, 0);
    desk.draw_as(slot, (2600, 900));
    desk.draw_as(fixed, (1000, 900));
    desk.draw_as(over, (500, 900));
    desk.state().activate_workspace(0);
    for _ in 0..2 {
        desk.pump();
        desk.glide();
    }
    assert_eq!(desk.app.sizes[&slot], (1264, 784));
    let asked = desk.app.sizes.get(&fixed).copied().unwrap_or_default();
    assert_eq!(asked, (0, 0));
    assert_eq!(large.geometry().size, (1000, 900).into());
    assert_eq!(desk.app.sizes[&over], (500, 800));
    desk.draw(slot);
    desk.draw(over);
    desk.glide();
    for window in [&window, &dialog] {
        let now = desk.data.state.space.element_geometry(window).unwrap();
        assert!(rect(0, 0, 1280, 800).contains_rect(now), "{now:?}");
    }
}

/// Its app draws it twice while nobody sees it. Only the last size counts.
#[test]
fn a_window_that_opens_out_of_sight_gets_a_place_for_its_last_size() {
    for mode in ["chill", "floating"] {
        let mut desk = Desk::new(mode);
        let (slot, window) = desk.create();
        desk.state().activate_workspace(1);
        desk.draw_as(slot, (1200, 900));
        desk.draw_as(slot, (600, 500));
        desk.state().activate_workspace(0);
        desk.pump();
        desk.glide();
        let asked = desk.app.sizes.get(&slot).copied().unwrap_or_default();
        assert_eq!(asked, (0, 0), "{mode}");
        let now = desk.data.state.space.element_geometry(&window).unwrap();
        assert_eq!(now, rect(340, 150, 600, 500), "{mode}");
    }
}

/// It is so wide that its middle is on the next screen. Only the one where it opens asks.
#[test]
fn a_very_wide_window_that_opens_on_another_workspace_fits_its_own_screen() {
    for least in [(0, 0), (1270, 100)] {
        let mut desk = Desk::new("chill");
        let (slot, window) = desk.create();
        desk.windows[slot].2.set_min_size(least.0, least.1);
        desk.state().move_window_to_workspace(&window, 1);
        desk.draw_as(slot, (2600, 900));
        desk.state().activate_workspace(1);
        desk.pump();
        desk.glide();
        assert_eq!(desk.app.sizes[&slot], (least.0.max(1264), 784));
        desk.draw(slot);
        desk.glide();
        let now = desk.data.state.space.element_geometry(&window).unwrap();
        assert!(rect(0, 0, 1280, 800).contains_rect(now), "{now:?}");
    }
}

/// The screen it opens on goes before anybody sees it. The one that is left places it.
#[test]
fn a_window_that_opens_out_of_sight_gets_a_place_when_its_screen_goes() {
    for moved in [false, true] {
        let mut desk = Desk::new("chill");
        desk.point((1920.0, 400.0));
        let (slot, window) = desk.create();
        if moved {
            desk.state().move_window_to_workspace(&window, 1);
        } else {
            desk.state().activate_workspace(1);
        }
        desk.draw_as(slot, (1200, 900));
        desk.screen_goes("DP-2", Some("DP-1"));
        desk.state().activate_workspace(u32::from(moved));
        desk.pump();
        desk.draw(slot);
        desk.glide();
        let now = desk.data.state.space.element_geometry(&window).unwrap();
        // In the middle, and as tall as the screen.
        assert_eq!(now.loc.x, 40, "moved {moved}");
        assert_eq!(now.size, (1200, 800).into(), "moved {moved}");
    }
}
