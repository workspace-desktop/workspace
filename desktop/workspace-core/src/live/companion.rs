//! The W as a small companion on the desktop while the live helper is on.
//! It belongs to the display-only pass of the helper's marks, so pictures and
//! screen sharing never contain it. It has no surface and takes no focus.
use super::{draw::Pos, Session};
use crate::{
    assistant::{Face, Mood, Options, Rect, Scene},
    overlay::OverlayElement,
    WorkspaceCore,
};
use serde::{Deserialize, Serialize};
use smithay::{
    backend::renderer::gles::GlesRenderer,
    output::Output,
    utils::{Logical, Point},
};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};
use voice_protocol::live::TaskState;

type Location = Point<i32, Logical>;
/// It leaves a window alone for this long after the last key.
const TYPING: Duration = Duration::from_secs(4);
const VISIT: Duration = Duration::from_millis(1900);
const MARGIN: i32 = 24;
/// The gap between it and what it shows.
const NEAR: i32 = 30;

/// Where the user put it: one place per screen, as a share of the free room, so a
/// place survives another resolution. `on` is the screen it lives on.
#[derive(Default, Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default)]
pub(super) struct Places {
    on: String,
    screens: BTreeMap<String, Place>,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Debug)]
struct Place {
    x: f64,
    y: f64,
    /// The user dropped it on top of a window, so windows do not push it away.
    #[serde(default)]
    over: bool,
}

impl Places {
    fn path() -> Option<PathBuf> {
        Some(crate::displays::config_path()?.with_file_name("assistant.json"))
    }

    fn load() -> Self {
        Self::path()
            .and_then(|p| crate::gpureset::read_small(p.to_str()?, 16384))
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Off the compositor thread. Losing it only costs the remembered place.
    fn save(&self) {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static ASKED: AtomicU64 = AtomicU64::new(0);
        static SAVED: std::sync::Mutex<u64> = std::sync::Mutex::new(0);
        let (Some(path), Ok(text)) = (Self::path(), serde_json::to_string_pretty(self)) else {
            return;
        };
        let number = ASKED.fetch_add(1, Relaxed) + 1;
        let _ = std::thread::Builder::new()
            .name("assistant-place".into())
            .spawn(move || {
                // One at a time, and never an older place over a newer one.
                let Ok(mut saved) = SAVED.lock() else { return };
                if *saved > number {
                    return;
                }
                *saved = number;
                let next = path.with_extension("json.tmp");
                if std::fs::write(&next, text + "\n").is_ok() {
                    let _ = std::fs::rename(next, path);
                }
            });
    }

    fn home(&self, screen: &str, work: Rect, side: i32) -> Location {
        let free = (work.size.w - side, work.size.h - side);
        work.loc
            + match self.screens.get(screen) {
                Some(p) if p.x.is_finite() && p.y.is_finite() => Point::from((
                    (p.x.clamp(0., 1.) * free.0 as f64).round() as i32,
                    (p.y.clamp(0., 1.) * free.1 as f64).round() as i32,
                )),
                _ => Point::from((free.0 - MARGIN, free.1 - MARGIN)),
            }
    }

    fn set(&mut self, screen: &str, work: Rect, side: i32, at: Location, over: bool) {
        let share = |at: i32, free: i32| f64::from(at) / f64::from(free.max(1));
        let p = at - work.loc;
        self.on = screen.into();
        // Screens come and go with odd names. Keep the file small.
        while self.screens.len() >= 16 && !self.screens.contains_key(screen) {
            self.screens.pop_first();
        }
        self.screens.insert(
            screen.into(),
            Place {
                x: share(p.x, work.size.w - side).clamp(0., 1.),
                y: share(p.y, work.size.h - side).clamp(0., 1.),
                over,
            },
        );
    }
}

struct Drag {
    start: Location,
    offset: Location,
    at: Location,
    moved: bool,
}

pub(super) struct Companion {
    face: Face,
    places: Places,
    drag: Option<Drag>,
    /// The thing it is showing the user, and until when.
    visit: Option<(Rect, Instant)>,
    /// A note stands beside that thing.
    noted: bool,
    pub typed: Option<Instant>,
    goal: Option<Location>,
}

/// One screen as the companion sees it.
struct Desk<'a> {
    name: &'a str,
    work: Rect,
    pill: Rect,
    /// The label of a conversation, with the buttons of the microphone.
    label: Option<Rect>,
    notes: &'a [Rect],
    windows: &'a [Rect],
    /// The window with the keyboard, and the text cursor in it if known.
    focused: Option<Rect>,
    caret: Option<Rect>,
    /// A fullscreen window or the Voice card is there.
    hidden: bool,
}

fn middle(r: Rect) -> Location {
    r.loc + Point::from((r.size.w / 2, r.size.h / 2))
}

fn inside(work: Rect, side: i32, at: Location) -> Location {
    let p = at - work.loc;
    work.loc
        + Point::from((
            p.x.clamp(0, (work.size.w - side).max(0)),
            p.y.clamp(0, (work.size.h - side).max(0)),
        ))
}

/// The free spot nearest to `home` on a nine by nine grid.
fn nearest(work: Rect, side: i32, home: Location, taken: &[Rect]) -> Option<Location> {
    let free = |at| {
        let r = Rect::new(at, (side, side).into());
        !taken.iter().any(|t| t.overlaps(r))
    };
    if free(home) {
        return Some(home);
    }
    (0..81)
        .map(|i| {
            let (x, y) = (i % 9, i / 9);
            work.loc + Point::from(((work.size.w - side) * x / 8, (work.size.h - side) * y / 8))
        })
        .filter(|at| free(*at))
        .min_by_key(|at| {
            let d = *at - home;
            i64::from(d.x).pow(2) + i64::from(d.y).pow(2)
        })
}

impl Companion {
    pub fn new(now: Instant) -> Self {
        Self {
            face: Face::new(now),
            places: Places::load(),
            drag: None,
            visit: None,
            noted: false,
            typed: None,
            goal: None,
        }
    }

    /// Go to a place on the screen, stay a moment and come back.
    pub fn visit(&mut self, spot: Rect, noted: bool, now: Instant) {
        self.visit = Some((spot, now + VISIT));
        self.noted = noted;
    }

    /// Where it wants to be, or `None` when it should not be seen.
    fn plan(&self, desk: &Desk<'_>, side: i32, now: Instant) -> Option<Location> {
        let work = desk.work;
        if desk.hidden || work.size.w < 2 * side || work.size.h < 2 * side {
            return None;
        }
        let mut never = desk.notes.to_vec();
        never.push(desk.pill);
        never.extend(desk.label);
        if let Some(caret) = desk.caret {
            // The line the user writes in, and the next one.
            never.push(Rect::new(
                caret.loc - Point::from((160, 40)),
                (caret.size.w + 320, caret.size.h + 90).into(),
            ));
        } else if self.typed.is_some_and(|t| now < t + TYPING) {
            never.extend(desk.focused);
        }
        if let Some((spot, _)) = self.visit.filter(|(r, _)| work.contains(middle(*r))) {
            // Stand beside it without covering it, its note or the pill. If
            // no side is free it stays where it lives.
            let c = middle(spot) - Point::from((side / 2, side / 2));
            let end = spot.loc + spot.size;
            let right = Point::from((end.x + NEAR, c.y));
            let mut places = [
                right,
                (c.x, end.y + NEAR).into(),
                (spot.loc.x - NEAR - side, c.y).into(),
                (c.x, spot.loc.y - NEAR - side).into(),
            ];
            if self.noted {
                places.swap(0, 1);
            }
            // At an edge it slides along the thing.
            let places = places.map(|at| inside(work, side, at));
            let free = |at: &Location| {
                let r = Rect::new(*at, (side, side).into());
                !spot.overlaps(r) && !never.iter().any(|t| t.overlaps(r))
            };
            if let Some(at) = places.into_iter().find(free) {
                return Some(at);
            }
        }
        let mut home = self.places.home(desk.name, work, side);
        if let Some(label) = desk.label {
            // It stands on the label, not in front of it.
            if label.overlaps(Rect::new(home, (side, side).into())) {
                home = inside(work, side, (home.x, label.loc.y - 8 - side).into());
            }
        }
        let over = self.places.screens.get(desk.name).is_some_and(|p| p.over);
        if !over {
            let taken: Vec<_> = never.iter().chain(desk.windows).copied().collect();
            if let Some(at) = nearest(work, side, home, &taken) {
                return Some(at);
            }
        }
        // Windows fill the screen. Stay on top of them, away from the text.
        nearest(work, side, home, &never)
    }
}

impl Session {
    /// The state worth showing: one that needs the user, then work, then the rest.
    pub(super) fn mood(&self) -> (Mood, u64) {
        let tasks = self.status.as_ref().map_or(&[][..], |s| &s.tasks);
        let has = |state| tasks.iter().any(|t| t.state == state);
        let mood = if has(TaskState::Asking) {
            Mood::Wait
        } else if has(TaskState::Working) {
            Mood::Work
        } else if has(TaskState::Thinking) {
            Mood::Think
        } else {
            match tasks.last().map(|t| t.state) {
                Some(TaskState::Paused) => Mood::Wait,
                Some(TaskState::Done) => Mood::Done,
                Some(TaskState::Failed) => Mood::Fail,
                Some(TaskState::Stopped) => Mood::Stop,
                _ => Mood::Idle,
            }
        };
        (
            mood,
            tasks
                .iter()
                .map(|t| u64::from(t.task.0) + 1)
                .max()
                .unwrap_or(0),
        )
    }

    pub(super) fn press_face(&mut self, pos: Pos) -> bool {
        let now = Instant::now();
        for face in self.faces.values_mut() {
            if face.hit(pos) {
                // The pill below still opens its task list.
                face.poke(now);
                return false;
            }
        }
        let Some(c) = self.companion.as_mut().filter(|c| c.face.hit(pos)) else {
            return false;
        };
        c.face.poke(now);
        c.visit = None;
        let start = pos.to_i32_floor();
        c.drag = Some(Drag {
            start,
            offset: start - c.face.bounds.loc,
            at: start,
            moved: false,
        });
        true
    }

    #[cfg(test)]
    pub(super) fn put_face_for_test(&mut self, bounds: Rect) {
        let mut c = Companion::new(Instant::now());
        c.face.bounds = bounds;
        self.companion = Some(Box::new(c));
    }

    pub(super) fn dragging_face(&self) -> bool {
        self.companion.as_ref().is_some_and(|c| c.drag.is_some())
    }

    /// The face on the desktop, so that it can fold away after the session.
    pub(super) fn leave_desktop(&mut self) -> Option<Box<Face>> {
        let face = Box::new(self.companion.take()?.face);
        (!face.bounds.is_empty()).then_some(face)
    }

    /// The label of a conversation has the W. Nothing may fold up later where
    /// the other one stood before.
    pub(super) fn fold_faces(&mut self) {
        self.companion = None;
        self.faces.clear();
    }

    /// The lock screen or a dialog took the pointer.
    pub(super) fn drop_face(&mut self) {
        if let Some(c) = &mut self.companion {
            c.drag = None;
        }
    }

    pub(super) fn show_place(&mut self, spot: Option<(Rect, bool)>) {
        if let Some((c, (spot, noted))) = self.companion.as_mut().zip(spot) {
            c.visit(spot, noted, Instant::now());
        }
    }

    pub(super) fn drag_face(&mut self, pos: Pos) -> bool {
        let Some(drag) = self.companion.as_mut().and_then(|c| c.drag.as_mut()) else {
            return false;
        };
        drag.at = pos.to_i32_floor();
        let d = drag.at - drag.start;
        drag.moved |= d.x.abs().max(d.y.abs()) >= 4;
        true
    }
}

impl WorkspaceCore {
    /// The user let go of the companion. A press without a drag opens the task list.
    pub(super) fn release_face(&mut self) -> bool {
        let Some(mut s) = self.live.session.take() else {
            return false;
        };
        let drag = s.companion.as_mut().and_then(|c| c.drag.take());
        let released = drag.is_some();
        if let (Some(drag), Some(c)) = (drag, &mut s.companion) {
            let side = c.face.bounds.size.w;
            let output = self.space.output_under(drag.at.to_f64()).next().cloned();
            if let Some(output) = output {
                if !drag.moved {
                    if let Some(pill) = s.pills.get_mut(&output) {
                        pill.toggle_tasks();
                    }
                } else if side > 0 {
                    let name = output.name();
                    let work = self.work_area_for(&name).rect;
                    let at = inside(work, side, drag.at - drag.offset);
                    let body = Rect::new(at, (side, side).into());
                    let over = self.space.elements().any(|w| {
                        self.shown_rect(w, &output)
                            .is_some_and(|r| r.overlaps(body))
                    });
                    c.places.set(&name, work, side, at, over);
                    c.places.save();
                }
            }
        }
        self.live.session = Some(s);
        if released {
            self.queue_redraw();
            self.refresh_pointer_focus();
        }
        released
    }

    /// Draw the companion and the W in the pill on this output.
    pub(super) fn live_faces(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        viewer: bool,
        leaves: bool,
        out: &mut Vec<OverlayElement>,
    ) {
        let options = Options::read();
        let now = Instant::now();
        let Some(area) = self.space.output_geometry(output) else {
            return;
        };
        // While the user speaks, the voice leads. After that the tasks do.
        let spoken = self
            .voice
            .assistant_state(now)
            .filter(|(mood, ..)| !matches!(mood, Mood::Sleep | Mood::Done));
        let Some(mut s) = self.live.session.take() else {
            return;
        };
        let (mood, understood) = s.mood();
        let (mood, voice) = spoken.map_or((mood, 0.), |(mood, voice, _)| (mood, voice));
        let pointer = self.seat.get_pointer().map(|p| p.current_location());
        let mut scene = Scene {
            output,
            origin: area.loc,
            mood,
            voice,
            understood,
            target: s
                .companion
                .as_ref()
                .and_then(|c| c.visit)
                .map(|(spot, _)| middle(spot)),
            pointer: pointer.map(|p| p.to_i32_floor()),
            calm: self.reduced_animations,
            options,
            handle: &self.loop_handle,
        };
        s.faces.retain(|o, _| s.pills.contains_key(o));
        let mut front = vec![];
        let mut all = false;
        let pill = s.pills.get(output).map(|p| (p.bounds, p.face_room()));
        match pill {
            Some((_, Some(room))) if options.show => {
                let face = s
                    .faces
                    .entry(output.clone())
                    .or_insert_with(|| Face::new(now));
                if !face.render(renderer, &scene, room, 0., 1., now, &mut front) {
                    if let Some(pill) = s.pills.get_mut(output) {
                        pill.flat = true;
                    }
                }
            }
            _ => {
                s.faces.remove(output);
            }
        }
        if options.show && !viewer {
            let c = s
                .companion
                .get_or_insert_with(|| Box::new(Companion::new(now)));
            let pill = pill.map_or(Rect::default(), |(bounds, _)| bounds);
            all = self.draw_companion(
                c,
                renderer,
                &mut scene,
                area,
                (pill, &s.ui.notes, leaves),
                now,
                &mut front,
            );
        } else if !options.show {
            s.companion = None;
        }
        out.splice(0..0, front);
        self.live.session = Some(s);
        if all {
            self.queue_redraw();
        }
    }

    /// Returns true when every screen has to draw again, because it crosses
    /// from one to the next.
    #[allow(clippy::too_many_arguments)]
    fn draw_companion(
        &self,
        c: &mut Companion,
        renderer: &mut GlesRenderer,
        scene: &mut Scene<'_>,
        area: Rect,
        (pill, notes, leaves): (Rect, &[Rect], bool),
        now: Instant,
        out: &mut Vec<OverlayElement>,
    ) -> bool {
        let side = scene.options.size;
        let name = scene.output.name();
        if !self.space.outputs().any(|o| o.name() == c.places.on) {
            // Start on the screen in use.
            let at = self.seat.get_pointer().map(|p| p.current_location());
            c.places.on = at.map_or_else(|| name.clone(), |p| self.output_name_at(p));
        }
        let mut all = false;
        if c.visit.is_some_and(|(_, until)| until <= now) {
            c.visit = None;
            all = true;
        }
        let here = match (&c.drag, c.visit) {
            (Some(drag), _) => area.contains(drag.at),
            (None, Some((spot, _))) => area.contains(middle(spot)),
            _ => c.places.on == name,
        };
        if here {
            let rects: Vec<_> = self
                .space
                .elements()
                .filter(|w| !crate::layout::is_covered(w))
                .filter_map(|w| self.shown_rect(w, scene.output))
                .collect();
            let window = self.focused_window();
            let focused = window.as_ref();
            let focused = focused.and_then(|w| self.shown_rect(w, scene.output));
            let caret = window.as_ref().zip(focused).and_then(|(w, r)| {
                let mut caret = self.live.fields.cursor(w)?;
                caret.loc += r.loc - w.geometry().loc;
                Some(caret)
            });
            let desk = Desk {
                name: &name,
                work: self.work_area_for(&name).rect,
                pill,
                label: self.voice.label(scene.output),
                notes,
                windows: &rects,
                focused,
                caret,
                hidden: leaves
                    || self.voice.has_face()
                    || crate::barhide::hidden(self, scene.output) > 0.,
            };
            c.goal = match &c.drag {
                Some(drag) => Some(inside(desk.work, side, drag.at - drag.offset)),
                None => c.plan(&desk, side, now),
            };
        }
        let back = c.visit.map(|(_, until)| until);
        let typed = c.typed.map(|t| t + TYPING).filter(|t| *t > now);
        if let Some(at) = back.into_iter().chain(typed).min().filter(|_| here) {
            c.face.wake(scene, at);
        }
        // It folds away where it stands, and unfolds at its next place.
        let at = match c.goal {
            Some(at) => {
                if c.face.gone() {
                    c.face.hide();
                }
                at
            }
            None if c.face.gone() || c.face.bounds.is_empty() => {
                c.face.hide();
                return all;
            }
            None => {
                scene.mood = Mood::Sleep;
                c.face.bounds.loc
            }
        };
        let body = Rect::new(at, (side, side).into());
        if !body.overlaps(area) && !c.face.bounds.overlaps(area) {
            return all;
        }
        // It trails the hand a little, and travels in about half a second.
        let pull = if c.drag.is_some() { 60. } else { 9. };
        c.face.render(renderer, scene, body, pull, 1., now, out);
        all || c.face.gliding && !(area.contains_rect(body) && area.contains_rect(c.face.bounds))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDE: i32 = 80;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect::new((x, y).into(), (w, h).into())
    }

    fn desk<'a>(windows: &'a [Rect]) -> Desk<'a> {
        Desk {
            name: "DP-1",
            work: rect(100, 32, 1920, 1048),
            pill: rect(900, 40, 300, 56),
            label: None,
            notes: &[],
            windows,
            focused: windows.first().copied(),
            caret: None,
            hidden: false,
        }
    }

    fn companion(now: Instant) -> Companion {
        Companion {
            places: Places::default(),
            ..Companion::new(now)
        }
    }

    fn body(at: Location) -> Rect {
        Rect::new(at, (SIDE, SIDE).into())
    }

    #[test]
    fn it_starts_in_the_corner_and_steps_aside_for_windows() {
        let now = Instant::now();
        let mut c = companion(now);
        let corner = c.plan(&desk(&[]), SIDE, now).unwrap();
        assert_eq!(corner, (100 + 1920 - 104, 32 + 1048 - 104).into());
        let windows = [rect(1100, 500, 920, 580)];
        let at = c.plan(&desk(&windows), SIDE, now).unwrap();
        assert!(!body(at).overlaps(windows[0]) && desk(&[]).work.contains_rect(body(at)));
        // When windows fill the screen it goes back to its corner.
        let full = [rect(100, 32, 1920, 1048)];
        assert_eq!(c.plan(&desk(&full), SIDE, now), Some(corner));
        // The label of a conversation is in that corner too.
        let label = rect(1819, 1022, 189, 46);
        for windows in [&[][..], &full] {
            let mut d = desk(windows);
            d.label = Some(label);
            let at = c.plan(&d, SIDE, now).unwrap();
            assert_eq!(at, (corner.x, 1022 - 8 - SIDE).into());
            c.visit(rect(1900, 1030, 20, 20), false, now);
            let at = c.plan(&d, SIDE, now).unwrap();
            assert!(!body(at).overlaps(label), "{at:?}");
            c.visit = None;
        }
    }

    #[test]
    fn it_never_covers_the_text_being_typed() {
        let now = Instant::now();
        let mut c = companion(now);
        let full = [rect(100, 32, 1920, 1048)];
        let mut d = desk(&full);
        // Without a known text cursor it leaves the whole window alone.
        c.typed = Some(now);
        assert_eq!(c.plan(&d, SIDE, now), None);
        assert!(c.plan(&d, SIDE, now + TYPING).is_some());
        // With one it only keeps away from that line.
        d.caret = Some(rect(1900, 1000, 2, 18));
        let at = c.plan(&d, SIDE, now).unwrap();
        assert!(!body(at).overlaps(rect(1740, 960, 322, 108)));
        assert!(!body(at).overlaps(d.pill));
        // Showing something is no reason to cover it either.
        c.visit(rect(1900, 940, 20, 20), false, now);
        let at = c.plan(&d, SIDE, now).unwrap();
        assert!(!body(at).overlaps(rect(1740, 960, 322, 108)), "{at:?}");
        d.caret = None;
        assert_eq!(c.plan(&d, SIDE, now), None);
    }

    #[test]
    fn it_stays_home_if_no_side_of_a_thing_is_free() {
        let now = Instant::now();
        let mut c = companion(now);
        let mut d = desk(&[]);
        d.work = rect(0, 0, 800, 600);
        d.pill = rect(250, 8, 300, 56);
        let home = c.plan(&d, 80, now);
        c.visit(rect(450, 10, 20, 20), false, now);
        assert!(home.is_some());
        assert_eq!(c.plan(&d, 80, now), home);
    }

    #[test]
    fn it_hides_in_fullscreen_and_on_tiny_screens() {
        let now = Instant::now();
        let c = companion(now);
        let mut d = desk(&[]);
        d.hidden = true;
        assert_eq!(c.plan(&d, SIDE, now), None);
        d.hidden = false;
        d.work = rect(0, 0, 150, 1000);
        assert_eq!(c.plan(&d, SIDE, now), None);
    }

    #[test]
    fn it_stands_beside_what_it_shows_and_returns() {
        let now = Instant::now();
        let mut c = companion(now);
        let home = c.plan(&desk(&[]), SIDE, now).unwrap();
        for spot in [
            rect(400, 500, 1, 1),
            rect(105, 40, 60, 30),
            rect(2000, 1060, 20, 20),
            rect(1040, 60, 90, 40),
        ] {
            c.visit(spot, false, now);
            let at = c.plan(&desk(&[]), SIDE, now).unwrap();
            assert!(!body(at).overlaps(spot), "{spot:?} {at:?}");
            assert!(desk(&[]).work.contains_rect(body(at)));
            let far = middle(body(at)) - middle(spot);
            assert!(far.x.abs().max(far.y.abs()) <= 130, "{spot:?} {at:?}");
        }
        // It leaves the note readable.
        let note = [rect(460, 490, 300, 36)];
        for noted in [true, false] {
            c.visit(rect(400, 490, 40, 30), noted, now);
            let at = c
                .plan(
                    &Desk {
                        notes: &note,
                        ..desk(&[])
                    },
                    SIDE,
                    now,
                )
                .unwrap();
            assert!(!body(at).overlaps(note[0]));
        }
        c.visit = None;
        assert_eq!(c.plan(&desk(&[]), SIDE, now), Some(home));
    }

    #[test]
    fn it_remembers_one_place_per_screen() {
        let now = Instant::now();
        let mut c = companion(now);
        let work = desk(&[]).work;
        c.places.set("DP-1", work, SIDE, (500, 300).into(), false);
        c.places
            .set("HDMI-1", work, SIDE, (9000, -50).into(), false);
        assert_eq!(c.places.on, "HDMI-1");
        let text = serde_json::to_string(&c.places).unwrap();
        c.places = serde_json::from_str(&text).unwrap();
        assert_eq!(c.plan(&desk(&[]), SIDE, now), Some((500, 300).into()));
        let other = Desk {
            name: "HDMI-1",
            ..desk(&[])
        };
        assert_eq!(c.plan(&other, SIDE, now), Some((1940, 32).into()));
        // The user may put it on a window. It stays there.
        let windows = [rect(300, 200, 800, 600)];
        assert_ne!(c.plan(&desk(&windows), SIDE, now), Some((500, 300).into()));
        c.places.set("DP-1", work, SIDE, (500, 300).into(), true);
        assert_eq!(c.plan(&desk(&windows), SIDE, now), Some((500, 300).into()));
        // A damaged file is not fatal.
        assert!(serde_json::from_str::<Places>("[1]").is_err());
        for i in 0..40 {
            c.places
                .set(&format!("X-{i}"), work, SIDE, (0, 0).into(), false);
        }
        assert!(c.places.screens.len() <= 16);
    }
}
