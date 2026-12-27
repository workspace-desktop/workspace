//! The scrolling layout next to another screen: its strip goes past the edge of its own.
use super::*;

/// Four windows in the strip of the screen under `on`, which shows two of them, and one on
/// the other screen under `beside`.
struct Strip {
    desk: Desk,
    lanes: Vec<Window>,
    beside: Window,
    /// The screen of the strip, and the other one.
    screens: [&'static str; 2],
}

impl Strip {
    fn new(mode: &str, side: (i32, i32), screens: [&'static str; 2]) -> Self {
        let mut desk = Desk::new(mode);
        let output = desk.side.clone();
        output.change_current_state(None, None, None, Some(side.into()));
        desk.state().space.map_output(&output, side);
        desk.state().arrange_all();
        let at = |name| if name == "DP-1" { (0, 0) } else { side };
        let mut open = |name| {
            let (x, y) = at(name);
            desk.point((x as f64 + 640.0, y as f64 + 400.0));
            let (slot, window) = desk.open();
            desk.draw(slot);
            window
        };
        let beside = open(screens[1]);
        let lanes: Vec<_> = (0..4).map(|_| open(screens[0])).collect();
        let mut strip = Self {
            desk,
            lanes,
            beside,
            screens,
        };
        strip.pan(-5000.0);
        strip
    }

    /// Scrolls the strip, without a glide.
    fn pan(&mut self, by: f64) {
        let state = self.desk.state();
        let on = |o: &&Output| o.name() == self.screens[0];
        let screen = state.space.outputs().find(on).unwrap();
        let screen = state.space.output_geometry(screen).unwrap().to_f64();
        let middle = screen.loc + screen.size.downscale(2.0).to_point();
        state.layout_scroll_at(middle, by);
        for slot in 0..self.desk.windows.len() {
            self.desk.draw(slot);
        }
        self.desk.state().arrange_all();
    }

    /// Every window is in a lane on its own screen, for the layouts and for the pointer.
    fn check(&self, case: &str) {
        let state = &self.desk.data.state;
        let [on, other] = self.screens;
        let held = |w: &Window| {
            let id = window_state(w).unwrap().id;
            let layouts = &state.workspaces[state.active_workspace].layouts;
            let held = layouts
                .iter()
                .filter(|(_, l)| l.tracks(id) && !l.floats(id));
            let held: Vec<_> = held.map(|(name, _)| name.as_str()).collect();
            (held, state.output_name_for_window(w))
        };
        let places: Vec<_> = self.lanes.iter().map(|w| self.desk.at(w)).collect();
        for w in &self.lanes {
            assert_eq!(held(w), (vec![on], on.to_string()), "{case}: {places:?}");
        }
        assert_eq!(
            held(&self.beside),
            (vec![other], other.to_string()),
            "{case}"
        );
        let [on_output, other_output] = self.outputs();
        let screen = |name: &str| {
            let output = state.space.outputs().find(|o| o.name() == name).unwrap();
            state.space.output_geometry(output).unwrap()
        };
        let beside = state.space.element_geometry(&self.beside).unwrap();
        for (x, y) in (0..13).flat_map(|x| (0..8).map(move |y| (x * 100 + 20, y * 100 + 20))) {
            let at = screen(other).loc + Point::from((x, y));
            if screen(other).contains(at) {
                let found = state.window_under(at.to_f64()).map(|(w, _)| w);
                let there = beside.contains(at).then_some(&self.beside);
                assert_eq!(found, there, "{case} {at:?}: {places:?}");
            }
            let at = screen(on).loc + Point::from((x, y));
            if screen(on).contains(at) {
                let found = state.window_under(at.to_f64()).map(|(w, _)| w);
                let there = |w: &&Window| state.space.element_geometry(w).unwrap().contains(at);
                assert_eq!(
                    found,
                    self.lanes.iter().find(there),
                    "{case} {at:?}: {places:?}"
                );
            }
        }
        for w in &self.lanes {
            assert!(state.shown_on(w, on) && !state.shown_on(w, other), "{case}");
        }
        let shown = [on, other].map(|name| state.shown_on(&self.beside, name));
        assert_eq!(shown, [false, true], "{case}");
        // No bar over there makes room for them: the window there keeps its gap to the edge.
        let area = screen(other);
        let (w, h) = (area.size.w, area.size.h);
        for (at, size) in [
            ((0, 0), (w, 4)),
            ((0, h - 4), (w, 4)),
            ((0, 0), (4, h)),
            ((w - 4, 0), (4, h)),
        ] {
            let bar = Rectangle::new(area.loc + Point::from(at), size.into());
            let hides = state.bar_overlaps_window(&other_output, area, bar);
            assert!(!hides, "{case}: {places:?}, {beside:?} in {area:?}");
        }
        let bar = Rectangle::new(middle(beside), (4, 4).into());
        let hides = state.bar_overlaps_window(&other_output, area, bar);
        assert!(hides, "{case}");
        // Voice finds the windows that each screen shows. Its click goes to one of them, also
        // where a lane reaches over the other screen.
        let part = |w: &Window, of| state.space.element_geometry(w)?.intersection(of);
        let ids = |windows: &[&Window]| {
            let ids = windows.iter().map(|w| window_state(w).unwrap().id);
            ids.collect::<Vec<_>>()
        };
        let seen = |name| {
            let windows = self.lanes.iter().chain([&self.beside]);
            let part = move |w: &&Window| part(w, screen(name)).is_some();
            windows.filter(part).collect::<Vec<_>>()
        };
        let lanes = seen(on);
        let over = self.lanes.iter().find_map(|w| part(w, screen(other)));
        let click = middle(over.unwrap_or(beside));
        let hit = beside.contains(click).then_some(&self.beside);
        for (output, windows, at, hit) in [
            (&other_output, vec![&self.beside], click, hit),
            (
                &on_output,
                lanes.clone(),
                middle(part(lanes[0], screen(on)).unwrap()),
                Some(lanes[0]),
            ),
        ] {
            let mut windows = ids(&windows);
            windows.sort();
            let [mut asks, mut sees, hits] = crate::live::finds(state, output, at.to_f64());
            asks.sort();
            sees.sort();
            assert_eq!([&asks, &sees], [&windows; 2], "{case}");
            assert_eq!(hits, ids(hit.as_slice()), "{case}");
        }
    }

    /// The strip's screen, and the other one.
    fn outputs(&self) -> [Output; 2] {
        let space = &self.desk.data.state.space;
        self.screens
            .map(|name| space.outputs().find(|o| o.name() == name).unwrap().clone())
    }

    /// The place of the strip's screen, and of the other one.
    fn areas(&self) -> [Rectangle<i32, Logical>; 2] {
        let space = &self.desk.data.state.space;
        self.screens.map(|name| {
            let screen = space.outputs().find(|o| o.name() == name).unwrap();
            space.output_geometry(screen).unwrap()
        })
    }

    /// The window of the strip that lies with its middle over the other screen, and the
    /// middle of the part its own screen shows.
    fn hanging(&self) -> (usize, Point<i32, Logical>) {
        let [on, other] = self.areas();
        let place = |w: &Window| self.desk.data.state.space.element_geometry(w).unwrap();
        let hangs = |w: &Window| other.contains(middle(place(w)));
        let i = self.lanes.iter().position(hangs).unwrap();
        let seen = place(&self.lanes[i]).intersection(on).unwrap();
        (i, middle(seen))
    }

    /// Waits until the strip has stopped, and draws every window.
    fn settle(&mut self) {
        self.desk.glide();
        for slot in 0..self.desk.windows.len() {
            self.desk.draw(slot);
        }
        self.desk.state().arrange_all();
    }

    /// Every window of the strip, which another layout has now, lies inside its screen.
    fn check_inside(&self, case: &str) {
        let space = &self.desk.data.state.space;
        let [screen, _] = self.areas();
        for (i, w) in self.lanes.iter().enumerate() {
            let on = self.desk.data.state.output_under_window(w);
            let at = space.element_geometry(w);
            assert_eq!(on.as_deref(), Some(self.screens[0]), "{case} {i}: {at:?}");
            assert!(
                at.is_some_and(|at| screen.contains_rect(at)),
                "{case} {i}: {at:?}"
            );
        }
    }

    /// How many windows of the strip lie with their middle over the other screen.
    fn over(&self) -> usize {
        let space = &self.desk.data.state.space;
        let other = space.outputs().find(|o| o.name() == self.screens[1]);
        let other = space.output_geometry(other.unwrap()).unwrap();
        let middle = |w: &&Window| {
            let rect = space.element_geometry(w).unwrap();
            other.contains(rect.loc + Point::from((rect.size.w / 2, rect.size.h / 2)))
        };
        self.lanes.iter().filter(middle).count()
    }

    /// Scrolls on until a window lies with its middle over the other screen.
    fn pan_over(&mut self) {
        for _ in 0..13 {
            if self.over() > 0 {
                return;
            }
            self.pan(100.0);
        }
        panic!("the strip never reached the other screen");
    }
}

fn middle(rect: Rectangle<i32, Logical>) -> Point<i32, Logical> {
    rect.loc + rect.size.downscale(2).to_point()
}

/// The other screen to the right, to the left, below and above.
fn each(mut play: impl FnMut(Strip, &str)) {
    let (first, second) = (["DP-1", "DP-2"], ["DP-2", "DP-1"]);
    for (mode, side, screens) in [
        ("smeary", (1280, 0), first),
        ("smeary", (1280, 0), second),
        ("smeary-vertical", (0, 800), first),
        ("smeary-vertical", (0, 800), second),
    ] {
        let strip = Strip::new(mode, side, screens);
        play(strip, &format!("{mode} on {}", screens[0]));
    }
}

/// The other screen neither takes the windows that reach over it nor shows them.
#[test]
fn a_strip_ends_at_the_edge_of_its_screen() {
    each(|mut strip, case| {
        let mut over = 0;
        for step in 0..14 {
            strip.check(&format!("{case}, step {step}"));
            over += strip.over();
            strip.pan(100.0);
        }
        assert!(over > 0, "{case}: nothing reached the other screen");
        // The same while it glides to a window the user picked.
        for picked in [0, 3] {
            let window = strip.lanes[picked].clone();
            strip.desk.focus(&window);
            assert!(strip.desk.state().layout_anim_active(), "{case}");
            while strip.desk.state().layout_anim_active() {
                strip.desk.state().arrange_all();
                strip.check(&format!("{case}, on the way to {picked}"));
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        // A floating window hangs over.
        let window = strip.lanes[3].clone();
        strip.desk.state().toggle_focused_window_float();
        strip.desk.ask(&window, (400, 300));
        strip.desk.draw(4);
        let state = strip.desk.state();
        let screen = state
            .space
            .output_geometry(
                state
                    .space
                    .outputs()
                    .find(|o| o.name() == strip.screens[1])
                    .unwrap(),
            )
            .unwrap();
        state
            .space
            .map_element(window.clone(), screen.loc - Point::from((100, 100)), true);
        state.arrange_all();
        assert!(
            strip.screens.iter().all(|on| state.shown_on(&window, on)),
            "{case}"
        );
        let found = state.window_under((screen.loc + Point::from((50, 50))).to_f64());
        assert_eq!(found.map(|(w, _)| w), Some(&window), "{case}");
    });
}

/// A window that reaches over the other screen is dragged. It stays at the pointer while its
/// strip glides, its strip keeps it until the drop, and only a drop on the other screen moves
/// it there.
#[test]
fn a_dragged_window_stays_in_its_strip() {
    // Where the drop is: nowhere for a click, and the last one ends without a drop.
    for (way, glides) in ["click", "own screen", "other screen", "cancelled"]
        .iter()
        .flat_map(|way| [(way, false), (way, true)])
    {
        each(|mut strip, case| {
            let case = format!("{way}, glides: {glides}, {case}");
            strip.pan_over();
            let (i, grip) = strip.hanging();
            let window = strip.lanes[i].clone();
            // A press on it gives it the keyboard, and the strip brings it into view.
            if glides {
                strip.desk.focus(&window);
                assert!(strip.desk.state().layout_anim_active(), "{case}");
            }
            let start = strip.desk.press((grip.x.into(), grip.y.into()));
            let serial = SERIAL_COUNTER.next_serial();
            let pressed_at = strip.desk.at(&window).unwrap();
            let state = strip.desk.state();
            assert!(state.start_window_move(window.clone(), start, serial));
            if glides {
                std::thread::sleep(Duration::from_millis(60));
            }
            // Nothing takes it out of the hand, and it is above the others.
            let holds_at = |strip: &mut Strip, to: Point<f64, Logical>| {
                let state = strip.desk.state();
                state.arrange_all();
                let at = pressed_at + (to - grip.to_f64()).to_i32_round();
                assert_eq!(state.space.element_location(&window), Some(at), "{case}");
                assert_eq!(state.space.elements().next_back(), Some(&window), "{case}");
            };
            holds_at(&mut strip, grip.to_f64());
            let id = window_state(&window).unwrap().id;
            let holds = |strip: &Strip| {
                let layouts = &strip.desk.data.state.workspaces[0].layouts;
                let holds = layouts.iter().filter(|(_, l)| l.tracks(id));
                holds.map(|(name, _)| name.clone()).collect::<Vec<_>>()
            };
            let [on, other] = strip.areas().map(|area| middle(area).to_f64());
            if *way != "click" {
                strip.desk.point((other.x, other.y));
                holds_at(&mut strip, other);
                assert_eq!(holds(&strip), [strip.screens[0]], "{case}: in the hand");
            }
            if *way == "own screen" {
                strip.desk.point((on.x, on.y));
                holds_at(&mut strip, on);
            }
            if *way == "cancelled" {
                strip.desk.state().cancel_pointer_grab();
            }
            strip.desk.button(ButtonState::Released);
            assert_eq!(strip.desk.state().tile_in_hand, None, "{case}");
            strip.settle();
            if *way == "other screen" {
                assert_eq!(holds(&strip), [strip.screens[1]], "{case}");
            } else {
                strip.check(&case);
            }
        });
    }
}

/// A window that opens while a tile is dragged gives that tile another place, and the tile
/// stays at the pointer until the drop. It leaves the pointer when its app goes fullscreen.
/// When its app maximises it, it stays a tile, because it has company.
#[test]
fn a_dragged_tile_stays_at_the_pointer_when_a_window_opens() {
    let in_place = serde_json::json!({ "fullscreenToNewWorkspace": false, "maximize": "inPlace" });
    crate::state::with_test_layout(in_place, || {
        for (mode, fills) in ["tiled", "mixed", "smeary"]
            .into_iter()
            .flat_map(|mode| ["no", "maximised", "fullscreen"].map(|fills| (mode, fills)))
        {
            let covers = fills == "fullscreen";
            let mut desk = Desk::new(mode);
            let windows = [0, 1].map(|_| {
                let (slot, window) = desk.open();
                desk.draw(slot);
                window
            });
            desk.draw(0);
            desk.glide();
            let from = desk.at(&windows[0]).unwrap();
            desk.drag(&windows[0], (700.0, 300.0));
            let held = Point::from((700 - 40, 300 - 40));
            assert_eq!(desk.at(&windows[0]), Some(held), "{mode}");
            let (slot, _) = desk.create();
            assert_eq!(desk.at(&windows[0]), Some(held), "{mode}, not drawn yet");
            desk.draw(slot);
            desk.state().arrange_all();
            assert_eq!(desk.at(&windows[0]), Some(held), "{mode}");
            match fills {
                "fullscreen" => desk.windows[0].2.set_fullscreen(None),
                "maximised" => desk.windows[0].2.set_maximized(),
                _ => {}
            }
            desk.pump();
            desk.state().arrange_all();
            let there = if covers { (0, 0).into() } else { held };
            assert_eq!(desk.at(&windows[0]), Some(there), "{mode}, {fills}");
            desk.state().cancel_pointer_grab();
            desk.glide();
            let at = desk.at(&windows[0]);
            assert_ne!(at, Some(held), "{mode}: from {from:?}");
            assert_eq!(at == Some((0, 0).into()), covers, "{mode}, {fills}: {at:?}");
        }
    });
}

/// A picture and a video of a window that reaches over the other screen are taken on its own.
/// A mirror shows the strip of its source.
#[test]
fn a_window_over_the_edge_is_captured_on_its_own_screen() {
    use crate::recording::RecordWhat;
    each(|mut strip, case| {
        strip.pan_over();
        let (i, seen) = strip.hanging();
        let window = strip.lanes[i].clone();
        let id = window_state(&window).unwrap().id as u32;
        let [on, _] = strip.areas();
        let screens = strip.screens;
        let state = strip.desk.state();
        let asked = std::rc::Rc::new(std::cell::RefCell::new(None));
        let note = asked.clone();
        state.screenshot_hook = Some(std::rc::Rc::new(
            move |_: &mut WorkspaceCore, area, _: &std::path::Path, on: Option<&str>| {
                *note.borrow_mut() = area.zip(on.map(String::from));
            },
        ));
        state.screenshot_window(id, "test", false, crate::screenshot::Pointer::Off);
        let whole = state.space.element_geometry(&window).unwrap();
        let picture = Some((whole, screens[0].to_string()));
        assert_eq!(asked.take(), picture, "{case}");
        let (output, place, area) = state.recorded_area(&RecordWhat::Window(id)).unwrap();
        assert_eq!((output.name().as_str(), place), (screens[0], on), "{case}");
        assert_eq!(Some(area), whole.intersection(on), "{case}");
        let part = Rectangle::new(seen, (10, 10).into());
        let (output, ..) = state.recorded_area(&RecordWhat::Area(part)).unwrap();
        assert_eq!(output.name(), screens[0], "{case}");
        for (source, shown) in screens.into_iter().zip([true, false]) {
            let mirrors = &mut state.displays.mirrors;
            mirrors.insert("DP-4".into(), source.into());
            assert_eq!(state.shown_on(&window, "DP-4"), shown, "{case}, {source}");
        }
    });
}

/// Neither the slide to another workspace nor the frame around a window the user is about to
/// close shows a lane on the other screen.
#[test]
fn the_other_screen_draws_nothing_of_a_strip() {
    let Some(mut renderer) = crate::switcher::tests::headless_renderer() else {
        return;
    };
    each(|mut strip, case| {
        strip.pan_over();
        let [on, other] = strip.outputs();
        let (_, grip) = strip.hanging();
        strip.desk.point((grip.x.into(), grip.y.into()));
        let state = strip.desk.state();
        state.force_close_start(None);
        let mut frame = |on| crate::forceclose::elements(state, &mut renderer, on, 1.0).len();
        assert!(frame(&on) > 0, "{case}");
        assert_eq!(frame(&other), 0, "{case}");
        state.force_close_end();
        state.reduced_animations = false;
        state.activate_workspace(1);
        state.activate_workspace(0);
        let mut slide = |on| crate::overview::slide_elements(state, &mut renderer, on, false).len();
        assert!(slide(&on) > 1, "{case}");
        assert_eq!(slide(&other), 1, "{case}");
    });
}

/// The menu of a window that reaches over the other screen opens where the window is seen.
#[test]
fn a_menu_opens_on_the_screen_of_the_strip() {
    each(|mut strip, case| {
        strip.pan_over();
        let (i, seen) = strip.hanging();
        let at = strip.desk.at(&strip.lanes[i]).unwrap();
        // Slot 0 is the window on the other screen.
        let mut menu = strip.desk.menu(i + 1, seen - at);
        menu.loc += at;
        assert!(strip.areas()[0].contains_rect(menu), "{case}: {menu:?}");
    });
}

/// A window that reaches over the other screen, or is out of view, floats: it comes into
/// view. One by one with Super+F, and all windows of the app at once with Super+Shift+F.
#[test]
fn a_window_that_leaves_the_strip_comes_into_view() {
    for picked in 0..5 {
        each(|mut strip, case| {
            strip.pan_over();
            for (_, _, top) in &strip.desk.windows {
                top.set_app_id("app".into());
            }
            strip.desk.pump();
            let window = strip.lanes[picked % 4].clone();
            strip.desk.focus(&window);
            if picked < 4 {
                strip.desk.state().toggle_focused_window_float();
                strip.lanes = vec![window];
            } else {
                strip.desk.state().toggle_focused_app_always_float();
            }
            for w in &strip.lanes {
                assert!(strip.desk.data.state.window_floats(w), "{picked}, {case}");
            }
            strip.check_inside(&format!("{picked}, {case}"));
            strip.settle();
            strip.check_inside(&format!("{picked}, {case}, later"));
        });
    }
}

/// The other screen has another scale. A window that reaches over it keeps the one of its own.
#[test]
fn a_strip_has_the_scale_of_its_screen() {
    let mut strip = Strip::new("smeary", (1280, 0), ["DP-1", "DP-2"]);
    let side = strip.desk.side.clone();
    let scale = Scale::Fractional(1.25);
    side.change_current_state(None, None, Some(scale), None);
    let state = strip.desk.state();
    state.space.map_output(&side, (1280, 0));
    state.arrange_all();
    strip.pan_over();
    let state = &strip.desk.data.state;
    for w in &strip.lanes {
        assert_eq!(state.window_scale(w), 1.0, "{:?}", strip.desk.at(w));
    }
    assert_eq!(state.window_scale(&strip.beside), 1.25);
}

/// A window of the strip leaves fullscreen, and its workspace is open again.
#[test]
fn a_strip_keeps_its_windows_when_one_was_fullscreen() {
    each(|mut strip, case| {
        for (picked, glides) in [0, 1, 2, 3, 0, 3, 0]
            .into_iter()
            .zip([false, false, false, false, true, true, true])
        {
            let window = strip.lanes[picked].clone();
            strip.desk.focus(&window);
            let wait = if glides { 20 } else { 230 };
            std::thread::sleep(Duration::from_millis(wait));
            strip.desk.state().arrange_all();
            assert_eq!(strip.desk.state().layout_anim_active(), glides, "{case}");
            strip.desk.windows[picked + 1].2.set_fullscreen(None);
            strip.desk.pump();
            strip.desk.draw(picked + 1);
            assert_eq!(strip.desk.state().fullscreen_origins.len(), 1, "{case}");
            strip.desk.windows[picked + 1].2.unset_fullscreen();
            strip.desk.pump();
            std::thread::sleep(Duration::from_millis(230));
            strip.pan(0.0);
            strip.check(&format!("{case}, {picked} was fullscreen, glides {glides}"));
        }
    });
}

/// The app in a lane that is out of view, or over the edge, fills the screen for a while.
#[test]
fn a_strip_keeps_a_window_that_filled_the_screen_from_out_of_view() {
    let play = |maximised: bool| {
        each(|mut strip, case| {
            for picked in 0..4 {
                strip.pan(-5000.0);
                strip.pan_over();
                let top = strip.desk.windows[picked + 1].2.clone();
                if maximised {
                    top.set_maximized();
                } else {
                    top.set_fullscreen(None);
                }
                strip.desk.pump();
                strip.desk.draw(picked + 1);
                if maximised {
                    top.unset_maximized();
                } else {
                    top.unset_fullscreen();
                }
                strip.desk.pump();
                std::thread::sleep(Duration::from_millis(230));
                strip.pan(0.0);
                strip.check(&format!("{case}, {picked}, maximised {maximised}"));
            }
        });
    };
    play(false);
    play(true);
    let in_place = serde_json::json!({ "maximize": "inPlace" });
    crate::state::with_test_layout(in_place, || play(true));
}

/// Both screens get another scale or place, and maybe nobody says yes to that. A strip goes
/// along with its screen, on a hidden workspace as it is, for its picture in the overview.
#[test]
fn a_strip_goes_along_with_its_screen() {
    for (hidden, confirmed) in [(false, true), (false, false), (true, true), (true, false)] {
        each(|mut strip, case| {
            let case = format!("{case}, hidden {hidden}, confirmed {confirmed}");
            strip.pan_over();
            let side = strip.desk.side.clone();
            let far = side.current_location();
            let near = Point::<i32, Logical>::from((far.x / 2, far.y / 2));
            if hidden {
                strip.desk.state().activate_workspace(1);
            }
            // Where the hidden windows are on their screens.
            let hidden_at = |strip: &Strip| {
                let state = &strip.desk.data.state;
                let corner = |name: &str| {
                    let output = state.space.outputs().find(|o| o.name() == name).unwrap();
                    state.space.output_geometry(output).unwrap().loc
                };
                let at = |(w, loc): &(Window, Point<i32, Logical>)| {
                    let name = strip.screens[usize::from(*w == strip.beside)];
                    assert_eq!(state.stash_screen(w, *loc), name, "{case}");
                    *loc - corner(name)
                };
                let stashed = &state.workspaces[0].stashed;
                stashed.iter().map(at).collect::<Vec<_>>()
            };
            let before = hidden_at(&strip);
            assert_eq!(before.len(), if hidden { 5 } else { 0 }, "{case}");
            strip.desk.state().note_before();
            for (first, second, at) in [
                (2.0, 1.0, (near.x, near.y)),
                (1.0, 1.25, (far.x, far.y)),
                (1.0, 1.25, (-far.x, -far.y)),
            ] {
                let screens = [("DP-1", first, (0, 0)), ("DP-2", second, at)];
                strip.desk.change(&screens);
                assert_eq!(hidden_at(&strip), before, "{case}");
                if !hidden {
                    strip.pan(0.0);
                    strip.check(&format!("{case} {screens:?}"));
                }
            }
            if !confirmed {
                let old = [("DP-1", 1.0, (0, 0)), ("DP-2", 1.0, (far.x, far.y))];
                strip.desk.change(&old);
                strip.desk.state().undo_unconfirmed();
                assert_eq!(hidden_at(&strip), before, "{case}");
            }
            strip.desk.state().activate_workspace(0);
            // The apps hear only now how large the tiles are.
            strip.desk.pump();
            strip.pan(0.0);
            strip.check(&case);
        });
    }
}

/// The user looks at another workspace and comes back.
#[test]
fn a_strip_keeps_its_windows_on_their_workspace() {
    let play = |mut strip: Strip, case: &str| {
        strip.pan_over();
        // The other screen gets the layout of the open workspace in the second round.
        let kind = strip.desk.state().workspaces[0].kind;
        strip.desk.state().set_workspace_layout(1, kind);
        strip.desk.state().activate_workspace(1);
        strip.pan(0.0);
        let space = &strip.desk.data.state.space;
        let shown = |w: &&Window| space.elements().any(|e| e == *w);
        assert_eq!(strip.lanes.iter().filter(shown).count(), 0, "{case}");
        strip.desk.state().activate_workspace(0);
        strip.pan(0.0);
        strip.check(case);
    };
    each(play);
    main_screen_only(|| {
        each(|strip, case| {
            // The windows of the other screen are on every workspace.
            if strip.screens[0] == "DP-1" {
                play(strip, &format!("{case}, main only"));
            }
        })
    });
}

/// The workspace gets another layout, open or hidden. The apps of a hidden one may have been
/// maximised before that and are not any more afterwards.
#[test]
fn the_windows_of_a_strip_stay_on_their_screen_in_the_next_layout() {
    for mode in ["floating", "chill", "mixed", "tiled", "smeary"] {
        for (hidden, maximised) in [(false, false), (true, false), (true, true)] {
            each(|mut strip, case| {
                let case = format!("{case} to {mode}, hidden {hidden}, maximised {maximised}");
                strip.pan_over();
                if hidden {
                    strip.desk.state().activate_workspace(1);
                }
                if maximised {
                    for (_, _, top) in &strip.desk.windows[1..] {
                        top.set_maximized();
                    }
                    strip.desk.pump();
                }
                let kind = LayoutKind::from_mode(mode).unwrap();
                let stack = strip.desk.data.state.space.elements().cloned();
                let stack: Vec<_> = stack.collect();
                strip.desk.state().set_workspace_layout(0, kind);
                if maximised {
                    for (_, _, top) in &strip.desk.windows[1..] {
                        top.unset_maximized();
                    }
                    strip.desk.pump();
                }
                if hidden && mode != "smeary" {
                    // The overview shows them at these places until the workspace opens.
                    let state = &strip.desk.data.state;
                    let screen = state.space.outputs().find(|o| o.name() == strip.screens[0]);
                    let screen = state.space.output_geometry(screen.unwrap()).unwrap();
                    let stashed = state.workspaces[0].stashed.iter();
                    let lanes = stashed.filter(|(w, _)| strip.lanes.contains(w));
                    let lanes: Vec<_> = lanes.map(|(_, loc)| *loc).collect();
                    assert_eq!(lanes.len(), 4, "{case}");
                    let inside = lanes.iter().all(|loc| screen.contains(*loc));
                    assert!(inside, "{case}: {lanes:?}");
                }
                strip.desk.state().activate_workspace(0);
                for slot in 0..5 {
                    strip.desk.draw(slot);
                }
                strip.desk.state().arrange_all();
                if mode == "floating" && !hidden {
                    let now: Vec<_> = strip.desk.data.state.space.elements().collect();
                    assert_eq!(now, stack.iter().collect::<Vec<_>>(), "{case}");
                }
                if mode == "smeary" {
                    let on = strip.lanes.iter().map(|w| strip.desk.screen(w));
                    let on: Vec<_> = on.map(|on| on.unwrap()).collect();
                    assert_eq!(on, [strip.screens[0]; 4], "{case}");
                } else {
                    strip.check_inside(&case);
                }
            });
        }
        // The strip is on a side screen, which takes the layout of the open workspace.
        main_screen_only(|| {
            each(|mut strip, case| {
                if strip.screens[0] == "DP-1" || mode == "smeary" {
                    return;
                }
                strip.pan_over();
                let kind = LayoutKind::from_mode(mode).unwrap();
                strip.desk.state().set_workspace_layout(1, kind);
                strip.desk.state().activate_workspace(1);
                for slot in 0..5 {
                    strip.desk.draw(slot);
                }
                strip.desk.state().arrange_all();
                strip.check_inside(&format!("{case} beside {mode}"));
            });
        });
    }
}

/// The user sends the windows of a strip to another workspace one by one, fetches them from
/// there, or has fewer workspaces than before.
#[test]
fn the_windows_of_a_strip_stay_on_their_screen_on_another_workspace() {
    for way in ["sent", "fetched", "folded"] {
        each(|mut strip, case| {
            let case = format!("{case}, {way}");
            let policy = |count| crate::workspace::WorkspacePolicy::Fixed { count };
            strip.desk.state().set_workspace_policy(policy(2));
            strip.pan_over();
            if way == "folded" {
                // The strip goes to the last workspace, which goes away.
                strip.desk.state().activate_workspace(1);
                strip.desk.state().workspaces.swap(0, 1);
                strip.desk.state().active_workspace = 0;
                strip.desk.state().set_workspace_policy(policy(1));
                assert_eq!(strip.desk.state().workspaces.len(), 1, "{case}");
            } else {
                if way == "fetched" {
                    strip.desk.state().activate_workspace(1);
                }
                for w in strip.lanes.clone() {
                    strip.desk.state().move_window_to_workspace(&w, 1);
                }
                strip.desk.state().activate_workspace(1);
            }
            for slot in 0..5 {
                strip.desk.draw(slot);
            }
            strip.desk.state().arrange_all();
            strip.check_inside(&case);
        });
    }
}

/// The monitor of the strip goes to sleep and comes back, or the other one does, while the
/// user looks at the workspace or at another one.
#[test]
fn a_strip_keeps_its_windows_when_a_screen_sleeps() {
    for (own, hidden) in [(true, false), (true, true), (false, false), (false, true)] {
        each(|mut strip, case| {
            let case = format!("{case}, own {own}, hidden {hidden}");
            strip.pan_over();
            let [on, other] = strip.screens;
            let [goes, stays] = if own { [on, other] } else { [other, on] };
            let main = strip.desk.data.state.layout_output_name();
            if hidden {
                strip.desk.state().activate_workspace(1);
            }
            let gone = strip.desk.screen_goes(goes, Some(stays));
            for w in strip.lanes.iter().filter(|_| !hidden) {
                let (at, state) = (strip.desk.at(w), &strip.desk.data.state);
                assert_eq!(state.output_name_for_window(w), stays, "{case}: {at:?}");
                let id = window_state(w).unwrap().id;
                let layout = state.workspaces[0].layout(stays).unwrap();
                assert!(layout.tracks(id), "{case}: {at:?}");
            }
            strip.desk.screen_returns(&gone);
            strip.desk.state().displays.primary = Some(main);
            strip.desk.state().activate_workspace(0);
            strip.pan(-5000.0);
            strip.settle();
            strip.check(&format!("{case}, back"));
        });
    }
}

/// Only the main screen has workspaces, and its monitor sleeps: the windows of both screens
/// are in one strip then. The one of the other screen is scrolled past its edge or out of
/// view when the user hides the workspace. Once the monitor is back, its own screen has it
/// again, on every workspace.
#[test]
fn a_side_screen_has_its_window_again_that_was_scrolled_away() {
    main_screen_only(|| {
        for (mode, side) in [("smeary", (1280, 0)), ("smeary-vertical", (0, 800))] {
            for (next, by) in [(mode, 5000.0), ("floating", 200.0)] {
                let mut strip = Strip::new(mode, side, ["DP-1", "DP-2"]);
                let main = strip.desk.screen_goes("DP-1", Some("DP-2"));
                let inside = |strip: &Strip| {
                    let space = &strip.desk.data.state.space;
                    let screen = space.output_geometry(&strip.desk.side).unwrap();
                    screen.contains_rect(space.element_geometry(&strip.beside).unwrap())
                };
                let there = Point::from((side.0 as f64 + 640.0, side.1 as f64 + 400.0));
                let state = strip.desk.state();
                state.layout_scroll_at(there, -5000.0);
                state.layout_scroll_at(there, by);
                state.arrange_all();
                assert!(!inside(&strip), "{mode} {next}");
                let state = strip.desk.state();
                state.activate_workspace(1);
                state.set_workspace_layout(1, LayoutKind::from_mode(next).unwrap());
                strip.desk.screen_returns(&main);
                assert!(inside(&strip), "{mode} {next}");
                if next == mode {
                    strip.desk.state().activate_workspace(0);
                    strip.pan(-5000.0);
                    strip.check(mode);
                }
            }
        }
    });
}

/// The user looks at the workspace while the monitor of the strip sleeps, and hides it before
/// that is back. The lanes are in the order they had, also those that were out of view.
#[test]
fn a_hidden_strip_has_its_order_when_its_monitor_is_back() {
    each(|mut strip, case| {
        strip.pan_over();
        let lanes = |strip: &Strip| {
            let mark = |w| window_state(w).unwrap().placement;
            strip.lanes.iter().map(mark).collect::<Vec<_>>()
        };
        let before = lanes(&strip);
        let [on, other] = strip.screens;
        let main = strip.desk.data.state.layout_output_name();
        let gone = strip.desk.screen_goes(on, Some(other));
        let last = strip.lanes[2].clone();
        strip.desk.state().space.raise_element(&last, true);
        strip.desk.state().activate_workspace(1);
        strip.desk.screen_returns(&gone);
        strip.desk.state().displays.primary = Some(main);
        strip.desk.state().activate_workspace(0);
        strip.pan(-5000.0);
        strip.settle();
        strip.check(case);
        assert_eq!(lanes(&strip), before, "{case}");
    });
}

/// Show desktop minimises the whole strip and brings it back. The user can do the same in
/// the taskbar, also from another workspace.
#[test]
fn a_strip_comes_back_to_its_screen_when_it_was_minimised() {
    each(|mut strip, case| {
        strip.pan_over();
        let on = strip.screens[0];
        strip.desk.state().toggle_show_desktop(on);
        assert_eq!(strip.desk.state().minimized.len(), 4, "{case}");
        strip.desk.state().toggle_show_desktop(on);
        strip.pan(-5000.0);
        strip.check(case);

        strip.pan_over();
        strip.desk.state().activate_workspace(1);
        let ids = strip.lanes.iter().map(|w| window_state(w).unwrap().id);
        let ids: Vec<_> = ids.map(|id| id as u32).collect();
        for id in &ids {
            let state = strip.desk.state();
            state.set_window_state_by_id(*id, "minimized", true);
        }
        assert_eq!(strip.desk.state().minimized.len(), 4, "{case}");
        assert_eq!(strip.desk.state().active_workspace, 1, "{case}");
        for id in ids {
            assert!(strip.desk.state().restore_window_by_id(id), "{case}");
        }
        strip.pan(-5000.0);
        strip.check(&format!("{case}, from another workspace"));
    });
}

/// Two of three monitors go to sleep and the main one is back first. The windows of the
/// other one wait in the strip of the screen between them, on every workspace.
#[test]
fn a_strip_keeps_the_windows_that_wait_for_their_monitor() {
    main_screen_only(|| {
        let mut desk = Desk::new("smeary");
        let id = ("ACM", "Third", "SERIAL");
        let (scale, at) = (Scale::Integer(1), (2560, 0));
        plug(
            desk.state(),
            "DP-4",
            id,
            (1280, 800),
            Transform::Normal,
            scale,
            at,
        );
        desk.state().arrange_all();
        let mut open = |x| {
            desk.point((x, 400.0));
            let (slot, window) = desk.open();
            desk.draw(slot);
            window
        };
        let beside = open(640.0);
        let lanes = (0..4).map(|_| open(3200.0)).collect();
        let main = desk.screen_goes("DP-1", Some("DP-2"));
        desk.screen_goes("DP-4", Some("DP-2"));
        desk.screen_returns(&main);
        let screens = ["DP-2", "DP-1"];
        let mut strip = Strip {
            desk,
            lanes,
            beside,
            screens,
        };
        assert_eq!(strip.desk.state().away.len(), 4);
        // The screen beside the main one has the layout of the open workspace.
        let kind = strip.desk.state().workspaces[0].kind;
        strip.desk.state().set_workspace_layout(1, kind);
        strip.pan(-5000.0);
        strip.pan_over();
        strip.desk.state().activate_workspace(1);
        strip.pan(0.0);
        for w in &strip.lanes {
            assert!(strip.desk.at(w).is_some());
        }
        strip.desk.state().activate_workspace(0);
        strip.pan(0.0);
        strip.check("back");
    });
}
