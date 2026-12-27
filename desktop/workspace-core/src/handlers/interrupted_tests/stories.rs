//! A change of screens that nobody confirms leaves nothing behind. Each story here is
//! played twice, with the change and without it, and both have to end the same.
use super::*;
use crate::snap::SnapZone;

/// The scale of each screen, from left to right. `None` is off.
type Scales = [Option<f64>; 3];

const NAMES: [&str; 3] = ["DP-1", "DP-2", "DP-3"];
/// The first screen is the largest: a maximised window never grows on its own.
const SIZES: [(i32, i32); 3] = [(1600, 900), (1280, 800), (1000, 700)];
/// The workspace and the screen of each window, and the size its app chooses when it
/// may. The second one floats where windows can, and is larger than the last screen.
const WINDOWS: [(u32, usize, (i32, i32)); 5] = [
    (0, 0, (500, 400)),
    (0, 0, (1200, 760)),
    (1, 0, (600, 460)),
    (0, 1, (900, 600)),
    (0, 2, (500, 400)),
];

#[derive(Clone, Debug)]
struct Story {
    mode: &'static str,
    /// Workspaces on the main screen only.
    main_only: bool,
    /// The arrangement the user has said yes to.
    confirmed: Scales,
    /// This monitor sleeps when the change starts.
    asleep: Option<usize>,
    /// What one of the windows on the first screen does.
    does: Does,
    /// What the user tries out. Each one follows the one before without a yes.
    trial: Vec<Scales>,
    /// What the user does after the first of them.
    acts: Acts,
    end: End,
    /// Apps draw after each step, or only at the very end.
    draws: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Does {
    Nothing,
    FillsItsRoom,
    FillsItsScreen,
    SitsInAHalf,
    Hides,
}

/// What the user does while the change waits for a yes.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Acts {
    Nothing,
    /// The window no longer does what it did, see [`Does`].
    EndsIt,
    OpensAnother,
    OpensAnotherAndComesBack,
    /// A tile floats, or a float becomes a tile.
    TogglesFloat,
    HidesAWindow,
    FillsARoom,
    /// The open workspace gets another layout.
    LaysOutAnew,
}

/// What ends the wait for a yes.
#[derive(Clone, Copy, PartialEq, Debug)]
enum End {
    Revert,
    /// This monitor goes to sleep, or wakes up. The change is dropped at once then.
    Toggles(usize),
}

struct World {
    desk: Desk,
    screens: [Output; 3],
    confirmed: Scales,
    awake: [bool; 3],
    windows: Vec<Opened>,
}

type Opened = (usize, Window);

/// A window, and the screen it waits for.
#[derive(Clone, Debug, Default, PartialEq)]
struct Seen {
    workspace: Option<usize>,
    hidden: bool,
    on: Option<String>,
    at: (i32, i32),
    asked: (i32, i32),
    size: (i32, i32),
    /// The screens whose layouts have it, and whether it floats there.
    held: Vec<(String, bool)>,
    waits: Option<String>,
}

/// Whether both ways through the story end the same.
fn same(story: &Story, with: &[Seen], without: &[Seen]) -> bool {
    if story.acts != Acts::Nothing {
        return same_for_the_others(story, with) == same_for_the_others(story, without);
    }
    let tile = |w: &Seen| matches!(&w.held[..], [(_, false)]);
    let [with, without] = [with, without].map(|all| {
        let all = all.iter().cloned().map(|mut w| {
            if w.hidden {
                // The layout sizes it when the user opens its workspace, and places a tile.
                if tile(&w) {
                    w.at = Default::default();
                }
                (w.asked, w.size, w.held) = Default::default();
            }
            w
        });
        all.collect::<Vec<_>>()
    });
    let fills = matches!(story.does, Does::FillsItsRoom | Does::FillsItsScreen);
    if story.end == End::Revert && !fills {
        return with == without;
    }
    // A monitor that goes or comes takes windows along. The order in which they reach a
    // screen says which tile each one gets, and where Chill puts it. That is also so for the
    // windows next to one that fills the screen: a layout forgets the order of windows that
    // leave its screen for a moment while it does not place them.
    let tiles = |all: &[Seen]| {
        let tiles = all.iter().filter(|w| tile(w));
        let mut tiles: Vec<_> = tiles.map(|w| (w.at, w.asked, w.size)).collect();
        tiles.sort();
        tiles
    };
    let rest = |all: &[Seen]| {
        let all = all.iter().cloned().map(|mut w| {
            if tile(&w) {
                (w.asked, w.size) = Default::default();
            }
            if tile(&w) || story.mode == "chill" {
                w.at = Default::default();
            }
            w
        });
        all.collect::<Vec<_>>()
    };
    tiles(&with) == tiles(&without) && rest(&with) == rest(&without)
}

/// What stays the same when the user acts in the middle of a story: the window they act on
/// stays where they put it, and the ones around it make room. The others keep their
/// workspace and their screen, and tiles stay tiles.
fn same_for_the_others(story: &Story, all: &[Seen]) -> Vec<Seen> {
    let touched = match story.acts {
        Acts::Nothing | Acts::OpensAnother | Acts::OpensAnotherAndComesBack => None,
        Acts::EndsIt if matches!(story.does, Does::FillsItsRoom | Does::FillsItsScreen) => None,
        Acts::LaysOutAnew => None,
        Acts::TogglesFloat if story.does == Does::SitsInAHalf => Some(1),
        _ => Some(0),
    };
    let all = all.iter().enumerate().map(|(n, w)| {
        let mut w = w.clone();
        let lanes = story.mode == "smeary" || story.acts == Acts::LaysOutAnew;
        if w.on.is_none() && lanes {
            // A lane out of view. Which ones are follows from their order.
            w.on = w.held.first().map(|(name, _)| name.clone());
        }
        let lost = w.on.is_none();
        (w.at, w.asked, w.size) = Default::default();
        // The layout of a screen that is off still has a hidden window until its workspace
        // opens, and one of a float changes nothing.
        let floats = w.held.first().map(|(_, floats)| *floats);
        if w.hidden || floats == Some(true) {
            w.held = floats.map(|it| (String::new(), it)).into_iter().collect();
        }
        if w.hidden {
            w.on = None;
        }
        w.waits = w.waits.map(|_| String::new());
        if Some(n) == touched {
            // Wherever it is, it is on a screen.
            return Seen {
                hidden: lost,
                ..Default::default()
            };
        }
        w
    });
    all.collect()
}

/// Where each screen is in this arrangement.
fn places(scales: Scales) -> [(i32, i32); 3] {
    let mut x = 0;
    std::array::from_fn(|i| {
        let at = (x, 0);
        x += scales[i].map_or(0, |s| (f64::from(SIZES[i].0) / s).ceil() as i32);
        at
    })
}

fn show(state: &mut WorkspaceCore, screen: &Output, scale: f64, at: (i32, i32)) {
    let scale = Scale::Fractional(scale);
    screen.change_current_state(None, None, Some(scale), Some(at.into()));
    state.space.map_output(screen, at);
}

impl World {
    fn new(story: &Story) -> Self {
        let mut desk = Desk::new(story.mode);
        let third = plug(
            desk.state(),
            NAMES[2],
            crate::screenfit::desk::DP3_ID,
            SIZES[2],
            Transform::Normal,
            Scale::Integer(1),
            (2560, 0),
        );
        let first = desk.state().space.outputs().next().unwrap().clone();
        let screens = [first, desk.side.clone(), third];
        let at = places([Some(1.0); 3]);
        for i in 0..3 {
            let mode = smithay::output::Mode {
                size: SIZES[i].into(),
                refresh: 60_000,
            };
            screens[i].change_current_state(Some(mode), None, None, None);
            show(desk.state(), &screens[i], 1.0, at[i]);
            smithay::desktop::layer_map_for_output(&screens[i]).arrange();
        }
        let kind = LayoutKind::from_mode(story.mode).unwrap();
        let mut windows = Vec::new();
        for (i, (workspace, on, own)) in WINDOWS.into_iter().enumerate() {
            desk.state().activate_workspace(workspace);
            if desk.state().workspaces[workspace as usize].kind != kind {
                desk.state().set_workspace_layout(workspace as usize, kind);
            }
            let x = at[on].0;
            desk.point((f64::from(x) + 700.0, 500.0));
            let it = desk.create();
            desk.draw_as(it.0, own);
            let float = i == 1 && matches!(story.mode, "mixed" | "smeary");
            if float || story.mode == "floating" {
                desk.place(&it, own, (x + 90, 70));
            }
            windows.push(it);
        }
        desk.state().activate_workspace(0);
        desk.pump();
        let mut world = World {
            desk,
            screens,
            confirmed: [Some(1.0); 3],
            awake: [true; 3],
            windows,
        };
        world.draw();
        world.start(story.does);
        world.draw();
        world.confirmed = story.confirmed;
        world.apply(story.confirmed);
        world.draw();
        if let Some(asleep) = story.asleep {
            world.toggle(asleep);
            world.draw();
        }
        world
    }

    /// The window that does something: a tile, but only a float sits in a half.
    fn doer(&self, does: Does) -> Opened {
        self.windows[usize::from(does == Does::SitsInAHalf)].clone()
    }

    fn start(&mut self, does: Does) {
        let (slot, window) = self.doer(does);
        let top = &self.desk.windows[slot].2;
        match does {
            Does::Nothing => {}
            Does::FillsItsRoom => top.set_maximized(),
            Does::FillsItsScreen => top.set_fullscreen(None),
            Does::SitsInAHalf => assert!(self.desk.state().snap_to_zone(&window, SnapZone::Right)),
            Does::Hides => assert!(self.desk.state().minimize_window(&window)),
        }
        self.desk.pump();
    }

    fn stop(&mut self, does: Does) {
        let (slot, window) = self.doer(does);
        let top = &self.desk.windows[slot].2;
        match does {
            Does::Nothing | Does::SitsInAHalf => {}
            Does::FillsItsRoom => top.unset_maximized(),
            Does::FillsItsScreen => top.unset_fullscreen(),
            Does::Hides => {
                let id = window_state(&window).unwrap().id as u32;
                self.desk.state().restore_window_by_id(id);
            }
        }
        self.desk.pump();
    }

    fn act(&mut self, story: &Story) {
        match story.acts {
            Acts::Nothing => return,
            Acts::EndsIt => self.stop(story.does),
            Acts::OpensAnother => self.desk.state().activate_workspace(1),
            Acts::OpensAnotherAndComesBack => {
                self.desk.state().activate_workspace(1);
                self.desk.pump();
                self.draw();
                self.desk.state().activate_workspace(0);
            }
            Acts::TogglesFloat => {
                let (_, window) = self.doer(story.does);
                self.desk.focus(&window);
                self.desk.state().toggle_focused_window_float();
            }
            Acts::LaysOutAnew => {
                let next = match story.mode {
                    "floating" => "mixed",
                    "chill" => "tiled",
                    "tiled" => "smeary",
                    _ => "floating",
                };
                let kind = LayoutKind::from_mode(next).unwrap();
                let open = self.desk.state().active_workspace;
                self.desk.state().set_workspace_layout_by_user(open, kind);
            }
            Acts::HidesAWindow => {
                let (_, window) = self.windows[0].clone();
                assert!(self.desk.state().minimize_window(&window));
            }
            Acts::FillsARoom => self.start(Does::FillsItsRoom),
        }
        self.desk.pump();
        if story.draws {
            self.draw();
        }
    }

    fn on(&self, screen: usize) -> bool {
        let state = &self.desk.data.state;
        state.space.outputs().any(|o| *o == self.screens[screen])
    }

    /// The first screen that is on is the main one.
    fn main(&self, scales: Scales) -> Option<&'static str> {
        let on = (0..3).find(|i| scales[*i].is_some() && self.awake[*i]);
        on.map(|i| NAMES[i])
    }

    /// `udev::realize_output_config`.
    fn apply(&mut self, scales: Scales) {
        let main = self.main(scales);
        let at = places(scales);
        let was: [bool; 3] = std::array::from_fn(|i| self.on(i));
        let awake = self.awake;
        let screens = self.screens.clone();
        crate::udev::with_windows(self.desk.state(), |state| {
            for i in 0..3 {
                if let Some(scale) = scales[i].filter(|_| was[i]) {
                    show(state, &screens[i], scale, at[i]);
                }
            }
            for i in 0..3 {
                if was[i] && scales[i].is_none() {
                    unplug(state, NAMES[i], main);
                }
            }
            for i in 0..3 {
                if let Some(scale) = scales[i].filter(|_| !was[i] && awake[i]) {
                    show(state, &screens[i], scale, at[i]);
                }
            }
            state.displays.primary = main.map(str::to_string);
        });
        self.desk.state().return_away();
        self.desk.state().arrange_all();
        self.desk.pump();
    }

    /// `udev::device_changed`: a monitor went to sleep or woke up. A change that waits for
    /// a yes is dropped before anything else.
    fn toggle(&mut self, monitor: usize) {
        self.awake[monitor] = !self.awake[monitor];
        let scales = self.confirmed;
        let main = self.main(scales);
        let at = places(scales);
        let was: [bool; 3] = std::array::from_fn(|i| self.on(i));
        let awake = self.awake;
        let screens = self.screens.clone();
        crate::udev::with_windows(self.desk.state(), |state| {
            for i in 0..3 {
                if was[i] && (scales[i].is_none() || !awake[i]) {
                    unplug(state, NAMES[i], main);
                }
            }
            for i in 0..3 {
                if let Some(scale) = scales[i].filter(|_| !was[i] && awake[i]) {
                    show(state, &screens[i], scale, at[i]);
                }
            }
            state.displays.primary = main.map(str::to_string);
        });
        crate::udev::with_windows(self.desk.state(), |state| {
            for i in 0..3 {
                if let Some(scale) = scales[i].filter(|_| awake[i]) {
                    show(state, &screens[i], scale, at[i]);
                }
            }
        });
        self.desk.state().return_away();
        self.desk.state().arrange_all();
        self.desk.state().undo_unconfirmed();
        self.desk.pump();
    }

    fn draw(&mut self) {
        for (slot, (_, _, own)) in WINDOWS.into_iter().enumerate() {
            let asked = self.desk.app.sizes.get(&slot).copied();
            let asked = asked.filter(|s| s.0 > 0 && s.1 > 0);
            self.desk.draw_as(slot, asked.unwrap_or(own));
        }
        self.desk.glide();
        self.desk.pump();
    }

    /// Every window, and what waits for a screen.
    fn seen(&self) -> Vec<Seen> {
        let state = &self.desk.data.state;
        let seen = self.windows.iter().map(|(slot, window)| {
            let id = window_state(window).unwrap().id;
            let workspace = state.workspace_of(window);
            let shown = self.desk.at(window);
            let stash = workspace.map_or(&[][..], |i| &state.workspaces[i].stashed);
            let hidden = stash.iter().find(|(w, _)| w == window).map(|(_, at)| *at);
            let away = state.minimized.iter().find(|m| m.window == *window);
            let at = shown.or(hidden).or(away.map(|m| m.loc)).unwrap();
            let size = window.geometry().size;
            let centre = (at + Point::from((size.w / 2, size.h / 2))).to_f64();
            let on = state.space.output_under(centre).next();
            let layouts = workspace.iter().flat_map(|i| &state.workspaces[*i].layouts);
            let held = layouts.filter(|(_, l)| l.tracks(id));
            let mut held: Vec<_> = held.map(|(name, l)| (name.clone(), l.floats(id))).collect();
            held.sort();
            // An app that may choose its size has the one it chose.
            let asked = self.desk.app.sizes.get(slot).copied();
            Seen {
                workspace,
                hidden: shown.is_none(),
                on: away.map(|m| m.output.clone()).or(on.map(|o| o.name())),
                at: at.into(),
                asked: asked.filter(|s| *s != (0, 0)).unwrap_or(size.into()),
                size: size.into(),
                held,
                waits: state.away.get(&id).map(|a| {
                    let monitor = a.identity.split('|').next_back().unwrap_or_default();
                    format!("{monitor} {:?} of {:?} {:?}", a.rect, a.screen, a.mark)
                }),
            }
        });
        seen.collect()
    }

    /// The story from the change on. Without `tried` the user leaves the screens alone.
    fn play(story: &Story, tried: bool) -> Vec<(&'static str, Vec<Seen>)> {
        let mut world = World::new(story);
        let mut seen = vec![("before", world.seen())];
        if !tried {
            world.act(story);
        } else {
            for (step, scales) in story.trial.iter().enumerate() {
                if step == 1 {
                    world.act(story);
                }
                world.desk.state().note_before();
                world.apply(*scales);
                if story.draws {
                    world.draw();
                }
                if std::env::var_os("STORY_SHOW").is_some() {
                    eprintln!("  during the change");
                    for (n, window) in world.seen().iter().enumerate() {
                        eprintln!("    {n}: {window:?}");
                    }
                }
            }
            if story.trial.len() == 1 {
                world.act(story);
            }
        }
        match story.end {
            End::Revert if tried => {
                world.apply(world.confirmed);
                world.desk.state().undo_unconfirmed();
                world.desk.pump();
            }
            End::Revert => {}
            End::Toggles(monitor) => world.toggle(monitor),
        }
        world.draw();
        // An empty workspace too many goes with the next change of the windows, or when Core
        // next tells the bar about them, which depends on the time.
        world.desk.state().ensure_workspace_invariant();
        seen.push(("at the end", world.seen()));
        for monitor in 0..3 {
            if !world.awake[monitor] {
                world.toggle(monitor);
                world.draw();
            }
        }
        world.desk.state().ensure_workspace_invariant();
        seen.push(("with every monitor", world.seen()));
        let home = world.desk.state().active_workspace;
        let all = 0..world.desk.state().workspaces.len();
        for workspace in all.filter(|i| *i != home).chain([home]) {
            world.desk.state().activate_workspace(workspace as u32);
            world.desk.pump();
            world.draw();
            seen.push(("on another workspace", world.seen()));
        }
        world.stop(story.does);
        world.draw();
        seen.push(("without what it did", world.seen()));
        seen
    }
}

impl Desk {
    /// Give a window this size and place. In a layout with tiles it floats from then on.
    fn place(&mut self, (slot, window): &Opened, size: (i32, i32), at: (i32, i32)) {
        self.focus(window);
        if !self.state().window_floats(window) {
            self.state().toggle_focused_window_float();
        }
        let top = window.toplevel().unwrap();
        top.with_pending_state(|state| state.size = Some(size.into()));
        top.send_pending_configure();
        self.pump();
        self.draw(*slot);
        self.state().space.map_element(window.clone(), at, false);
    }
}

fn stories() -> Vec<Story> {
    let choices = [None, Some(1.0), Some(2.0)];
    let mut arrangements: Vec<Scales> = Vec::new();
    for a in choices {
        for b in choices {
            for c in choices {
                if a.or(b).or(c).is_some() {
                    arrangements.push([a, b, c]);
                }
            }
        }
    }
    let starts: [(Scales, Option<usize>); 5] = [
        ([Some(1.0); 3], None),
        ([Some(1.0); 3], Some(0)),
        ([Some(1.0), Some(1.25), Some(1.0)], Some(1)),
        ([None, Some(1.0), Some(1.0)], None),
        ([Some(1.5), None, Some(1.0)], None),
    ];
    let all_does = [
        Does::Nothing,
        Does::FillsItsRoom,
        Does::FillsItsScreen,
        Does::SitsInAHalf,
        Does::Hides,
    ];
    let all_acts = [
        Acts::Nothing,
        Acts::EndsIt,
        Acts::OpensAnother,
        Acts::OpensAnotherAndComesBack,
        Acts::TogglesFloat,
        Acts::HidesAWindow,
        Acts::FillsARoom,
        Acts::LaysOutAnew,
    ];
    let mut out = Vec::new();
    for mode in ["floating", "chill", "mixed", "tiled", "smeary"] {
        for does in all_does {
            if matches!(mode, "tiled" | "smeary") && does == Does::SitsInAHalf {
                continue;
            }
            for (confirmed, asleep) in starts {
                for (i, first) in arrangements.iter().enumerate() {
                    let second = arrangements[(i * 7 + 11) % arrangements.len()];
                    for trial in [vec![*first], vec![*first, second]] {
                        for end in [End::Revert, End::Toggles(0), End::Toggles(1)] {
                            for (main_only, draws) in
                                [(false, false), (false, true), (true, false), (true, true)]
                            {
                                for acts in all_acts {
                                    let story = Story {
                                        mode,
                                        main_only,
                                        confirmed,
                                        asleep,
                                        does,
                                        trial: trial.clone(),
                                        acts,
                                        end,
                                        draws,
                                    };
                                    if story.can_be_told() {
                                        out.push(story);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

impl Story {
    /// A step never leaves the desktop without a screen, not even for a moment. And a few
    /// things a story does stay for reasons of their own.
    fn can_be_told(&self) -> bool {
        let does = self.does != Does::Nothing;
        let can_act = match self.acts {
            Acts::EndsIt => does && self.does != Does::SitsInAHalf,
            Acts::TogglesFloat => !does || self.does == Does::SitsInAHalf,
            Acts::HidesAWindow | Acts::FillsARoom => !does,
            _ => true,
        };
        if !can_act {
            return false;
        }
        let on = |scales: &Scales, toggled: bool| -> [bool; 3] {
            std::array::from_fn(|i| {
                let asleep = self.asleep == Some(i);
                scales[i].is_some() && asleep == (toggled && self.end == End::Toggles(i))
            })
        };
        let mut steps = vec![on(&self.confirmed, false)];
        steps.extend(self.trial.iter().map(|scales| on(scales, false)));
        // A screen that was off before and comes on for the trial takes windows that waited for
        // it. They do not always get their old tile back.
        let off = |i: usize| self.confirmed[i].is_none();
        if (0..3).any(|i| off(i) && self.trial.iter().any(|scales| scales[i].is_some())) {
            return false;
        }
        // Another layout shares the windows out by their middle as drawn. One gets none while
        // that is on no screen: before its app has drawn the new size, or when it is more than
        // twice as large as the only screen left.
        let small = on(&self.trial[0], false) == [false, false, true];
        let small = small && self.trial[0][2] == Some(2.0);
        if self.acts == Acts::LaysOutAnew && (small || !self.draws) {
            return false;
        }
        let tiles = matches!(self.mode, "mixed" | "tiled" | "smeary");
        // A maximised tile ends that when another tile comes to its screen.
        let company = steps
            .windows(2)
            .any(|two| (0..3).any(|i| two[0][i] && !two[1][i]));
        if tiles && self.does == Does::FillsItsRoom && company {
            return false;
        }
        // A fullscreen window has a workspace of its own, so the others are hidden meanwhile.
        // Hidden tiles that move to another screen and back can end in another tile or lane.
        if self.does == Does::FillsItsScreen && (company || (0..3).any(off)) {
            return false;
        }
        steps.push(on(&self.confirmed, true));
        let stays = |a: &[bool; 3], b: &[bool; 3]| (0..3).any(|i| a[i] && b[i]);
        let without = stays(&steps[0], &steps[steps.len() - 1]);
        let mut before = &self.confirmed;
        let changes = self.trial.iter().all(|now| {
            let other = now != before;
            before = now;
            other
        });
        changes && without && steps.windows(2).all(|two| stays(&two[0], &two[1]))
    }
}

#[test]
fn a_change_nobody_confirms_leaves_nothing_behind() {
    let step: usize = std::env::var("STORY_STEP").map_or(397, |s| s.parse().unwrap());
    let from: usize = std::env::var("STORY_FROM").map_or(0, |s| s.parse().unwrap());
    let mut all = stories();
    if let Ok(only) = std::env::var("STORY_ONLY") {
        all.retain(|s| only.split('&').all(|part| format!("{s:?}").contains(part)));
    }
    let (mut told, mut wrong) = (0, 0);
    for story in all.iter().skip(from).step_by(step) {
        let play = |tried| {
            let mut layout = serde_json::json!({ "workspacesOnlyOnPrimary": story.main_only });
            if story.acts == Acts::FillsARoom {
                layout["maximize"] = "inPlace".into();
            }
            crate::state::with_test_layout(layout, || World::play(story, tried))
        };
        told += 1;
        let (with, without) = (play(true), play(false));
        let show = std::env::var_os("STORY_SHOW").is_some();
        let ends = || with.iter().zip(&without);
        let differ = ends().any(|((_, a), (_, b))| !same(story, a, b));
        wrong += usize::from(differ);
        if differ || show {
            eprintln!("STORY {story:?}");
        }
        for ((when, a), (_, b)) in ends() {
            let differ = !same(story, a, b);
            if differ || show {
                eprintln!("  {when}{}", if differ { ", not the same" } else { "" });
            }
            for (n, (a, b)) in a.iter().zip(b).enumerate() {
                if show || differ && a != b {
                    eprintln!("    {n} with    {a:?}\n    {n} without {b:?}");
                }
            }
        }
    }
    assert_eq!(wrong, 0, "of {told} stories, {} in all", all.len());
}

/// The main monitor goes to sleep during a trial that made the next one small. The middle of a
/// fullscreen window is on the third one then, before its app has drawn the new size.
#[test]
fn a_fullscreen_window_floats_after_its_monitor_slept_next_to_a_small_one() {
    let story = Story {
        mode: "floating",
        main_only: true,
        confirmed: [Some(1.0); 3],
        asleep: None,
        does: Does::FillsItsScreen,
        trial: vec![[Some(1.0), Some(2.0), Some(1.0)]],
        acts: Acts::LaysOutAnew,
        end: End::Toggles(0),
        draws: true,
    };
    let layout = serde_json::json!({ "workspacesOnlyOnPrimary": true });
    let [with, without] = [true, false]
        .map(|tried| crate::state::with_test_layout(layout.clone(), || World::play(&story, tried)));
    for ((when, with), (_, without)) in with.iter().zip(&without) {
        assert!(same(&story, with, without), "{when}: {with:?} {without:?}");
    }
}
