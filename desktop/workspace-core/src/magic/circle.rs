//! The circle half of `shape`: a path that turns one way, evenly, and comes
//! back to where it began. Like the shake detector this keeps a few points
//! where the path turned, not steps.
use super::shape::{wrap_angle, Step, MAX_BOX, MIN_BOX};
use super::Sensitivity;
use std::f32::consts::PI;

#[derive(Clone, Copy, Default)]
struct Mark {
    x: f32,
    y: f32,
    ms: u32,
    /// Signed heading change from the start of the path to here, in radians.
    turn: f32,
    /// Distance travelled from the start of the path, in pixels.
    len: f32,
}

impl Mark {
    fn far(self, other: Self) -> f32 {
        (self.x - other.x).powi(2) + (self.y - other.y).powi(2)
    }
}

/// A kept point every 30 degrees of turning or 96 px of travel.
const MARK_TURN: f32 = 30. * PI / 180.;
const MARK_GAP: f32 = 96.;
const MARKS: usize = 64;
/// A sharper turn than this between two steps is a reversal, as in a shake
/// or landing on a button. The path starts again there.
const CORNER: f32 = 100. * PI / 180.;
/// A circle turns one way. A wobbly hand may turn back this far against it.
const BACK: f32 = 60. * PI / 180.;
/// The end must come back near a point in the first 30 % of the loop, by
/// length, within half the size of the box.
const CLOSE_PART: f32 = 0.3;
const CLOSE: f32 = 0.5;
/// A circle turns evenly along its length: a quarter of the way round holds
/// about a quarter of the turn, give or take this much. An aimed stroke that
/// curls up at its end, as after an overshoot, holds almost none.
const EVEN: f32 = 0.2;
/// A hand that takes this long for one step has nearly stopped, as at the
/// turn of an overshoot. A circle keeps moving, even a slow one: 53 px/s.
const STEP_MS: u32 = 150;
/// A loop must enclose some of its box. An ellipse encloses 79 %, a line
/// drawn back and forth almost nothing.
const FILL: f32 = 0.35;
/// Half a circle shows the trail: this share of the turn a circle needs,
/// done in this share of the time it has.
const HALF_TURN: f32 = 0.55;
const HALF_TIME: f32 = 0.6;
/// Half a circle is round: it turns no corner, more than this between two
/// marks. An aiming hand that stops and turns aside does; so do the ends of
/// a flat ellipse, which shows its trail later or not at all.
const ROUND: f32 = 60. * PI / 180.;

pub(super) struct Circle {
    marks: [Mark; MARKS],
    count: usize,
    /// The last step and the heading that led to it.
    tip: Mark,
    heading: f32,
    moving: bool,
}

impl Default for Circle {
    fn default() -> Self {
        Self {
            marks: [Mark::default(); MARKS],
            count: 0,
            tip: Mark::default(),
            heading: 0.,
            moving: false,
        }
    }
}

impl Circle {
    pub fn reset(&mut self) {
        self.count = 0;
        self.moving = false;
    }

    pub fn start(&mut self, at: Step) {
        let mark = Mark {
            x: at.x,
            y: at.y,
            ms: at.ms,
            ..Mark::default()
        };
        self.marks[0] = mark;
        self.count = 1;
        self.tip = mark;
        self.moving = false;
    }

    fn drop_first(&mut self) {
        self.marks.copy_within(1..self.count, 0);
        self.count -= 1;
    }

    /// One step of the path. The box `[x, y, width, height]` of a circle that
    /// ends here, and when it began.
    pub fn step(
        &mut self,
        from: Step,
        to: Step,
        heading: f32,
        length: f32,
        sensitivity: Sensitivity,
    ) -> Option<([f32; 4], u32)> {
        if self.count == 0 || to.ms.wrapping_sub(from.ms) > STEP_MS {
            self.start(to);
            return None;
        }
        let mut point = Mark {
            x: to.x,
            y: to.y,
            ms: to.ms,
            turn: self.tip.turn,
            len: self.tip.len + length,
        };
        if self.moving {
            let d = wrap_angle(heading - self.heading);
            if d.abs() > CORNER {
                self.start(to);
                return None;
            }
            point.turn += d;
        }
        self.heading = heading;
        self.moving = true;
        self.tip = point;
        let (need, window) = sensitivity.circle();
        while self.count > 1 && to.ms.wrapping_sub(self.marks[0].ms) > window {
            self.drop_first();
        }
        let last = self.marks[self.count - 1];
        if (point.turn - last.turn).abs() >= MARK_TURN || point.far(last) >= MARK_GAP * MARK_GAP {
            if self.count == MARKS {
                self.drop_first();
            }
            self.marks[self.count] = point;
            self.count += 1;
        }
        if self.marks[..self.count]
            .iter()
            .all(|m| (point.turn - m.turn).abs() < need)
        {
            return None;
        }
        self.closed(point, need, sensitivity.loose())
    }

    /// Where a circle that is half way round began: it turned steadily one
    /// way, evenly, in good time, around something large enough.
    /// `held` once the trail shows: from then on the arc may take the whole
    /// window, so a slow loop's flat sides do not hide the trail again.
    pub fn half(&self, sensitivity: Sensitivity, held: bool) -> Option<u32> {
        let (need, window) = sensitivity.circle();
        let end = self.tip;
        let marks = &self.marks[..self.count];
        let want = need * HALF_TURN;
        if !marks.iter().any(|m| (end.turn - m.turn).abs() >= want) {
            return None;
        }
        let time = if held {
            window
        } else {
            (window as f32 * HALF_TIME) as u32
        };
        for (first, start) in marks.iter().enumerate() {
            let turn = end.turn - start.turn;
            if turn.abs() < want {
                // Later marks have turned less.
                break;
            }
            if end.ms.wrapping_sub(start.ms) > time {
                continue;
            }
            let arc = &marks[first..];
            if steadiness(arc, end, turn) > BACK {
                continue;
            }
            let (_, _, w, h) = bounds(arc, end);
            if w.max(h) < MIN_BOX || w.min(h) < MIN_BOX / 2. {
                continue;
            }
            let length = end.len - start.len;
            if [0.25, 0.5, 0.75]
                .into_iter()
                .any(|part| (turned(arc, end, part * length) / turn - part).abs() > EVEN)
            {
                continue;
            }
            let corner = arc
                .windows(2)
                .map(|w| (w[0], w[1]))
                .chain(arc.last().map(|&m| (m, end)))
                .any(|(a, b)| (b.turn - a.turn).abs() > ROUND);
            if corner {
                continue;
            }
            return Some(start.ms);
        }
        None
    }

    /// `loose` lets the end come back to a point later in the loop.
    fn closed(&self, end: Mark, need: f32, loose: f32) -> Option<([f32; 4], u32)> {
        let marks = &self.marks[..self.count];
        let close_part = CLOSE_PART + 0.1 * loose;
        for (first, start) in marks.iter().enumerate() {
            let turn = end.turn - start.turn;
            if turn.abs() < need {
                continue;
            }
            let loop_marks = &marks[first..];
            if steadiness(loop_marks, end, turn) > BACK {
                continue;
            }
            let (left, top, w, h) = bounds(loop_marks, end);
            if w < MIN_BOX || h < MIN_BOX || w > MAX_BOX || h > MAX_BOX {
                continue;
            }
            // Twice the enclosed area, by the shoelace formula, closed at the end.
            let mut area = 0.;
            let mut previous = end;
            for m in loop_marks {
                area += previous.x * m.y - m.x * previous.y;
                previous = *m;
            }
            area += previous.x * end.y - end.x * previous.y;
            if area.abs() / 2. < FILL * w * h {
                continue;
            }
            let length = end.len - start.len;
            if [0.25, 0.5, 0.75]
                .into_iter()
                .any(|part| (turned(loop_marks, end, part * length) / turn - part).abs() > EVEN)
            {
                continue;
            }
            let reach = (CLOSE * w.max(h)).powi(2);
            let closes = loop_marks
                .iter()
                .take_while(|m| m.len - start.len <= close_part * length)
                .any(|m| m.far(end) <= reach);
            if closes {
                return Some(([left, top, w, h], start.ms));
            }
        }
        None
    }
}

/// The furthest the path turned back after it had turned forward.
fn steadiness(marks: &[Mark], end: Mark, turn: f32) -> f32 {
    let start = marks[0];
    let way = turn.signum();
    let (mut ahead, mut back) = (0_f32, 0_f32);
    for m in marks.iter().chain([&end]) {
        let done = way * (m.turn - start.turn);
        ahead = ahead.max(done);
        back = back.max(ahead - done);
    }
    back
}

/// `(left, top, width, height)` of the marks and the end.
fn bounds(marks: &[Mark], end: Mark) -> (f32, f32, f32, f32) {
    let (mut left, mut top, mut right, mut bottom) = (end.x, end.y, end.x, end.y);
    for m in marks {
        left = left.min(m.x);
        top = top.min(m.y);
        right = right.max(m.x);
        bottom = bottom.max(m.y);
    }
    (left, top, right - left, bottom - top)
}

/// The turn after `along` pixels of the loop that starts at `marks[0]`,
/// between the two marks around that point.
fn turned(marks: &[Mark], end: Mark, along: f32) -> f32 {
    let start = marks[0];
    let mut before = start;
    for &m in marks[1..].iter().chain([&end]) {
        if m.len - start.len >= along {
            let span = (m.len - before.len).max(f32::EPSILON);
            let t = (start.len + along - before.len) / span;
            return before.turn + (m.turn - before.turn) * t - start.turn;
        }
        before = m;
    }
    end.turn - start.turn
}

#[cfg(test)]
mod tests {
    use super::super::shape::{hand::Hand, Shape};
    use super::*;
    use std::f32::consts::TAU;
    use Sensitivity::*;

    #[test]
    fn circles_of_every_size_speed_and_direction_select_their_box() {
        for hz in [60, 125, 250, 1000, 8000] {
            for radius in [40., 60., 140., 300., 500.] {
                for ms in [250, 600, 1000, 1350] {
                    for way in [1., -1.] {
                        let mut hand = Hand::new(radius as u32 + ms, Standard);
                        hand.ring(hz, [900., 540.], [radius, radius * 0.8], 1.05, ms, way);
                        let [x, y, w, h] = hand
                            .found
                            .unwrap_or_else(|| panic!("{hz} Hz r {radius} {ms} ms {way}"));
                        let (cx, cy) = (x + w / 2., y + h / 2.);
                        assert!(
                            (cx - 900.).abs() < 0.2 * radius && (cy - 540.).abs() < 0.2 * radius
                        );
                        assert!(w > 1.6 * radius && w < 2.4 * radius, "{w} for {radius}");
                        assert!(h > 1.6 * radius * 0.8 - 4. && h < 2.4 * radius * 0.8 + 4.);
                        // A circle in a quarter second closes before a trail could help.
                        assert!(
                            hand.hinted || ms < 600,
                            "no trail: {hz} Hz r {radius} {ms} ms {way}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn flat_and_tilted_ellipses_around_a_line_of_text() {
        for (wide, high) in [(240., 70.), (400., 90.), (160., 64.)] {
            for tilt in [0_f32, 0.3, -0.5] {
                for way in [1., -1.] {
                    for preset in [Standard, High] {
                        let mut hand = Hand::new(wide as u32, preset);
                        hand.trace(125, 1000, 1000, true, |t| {
                            let s = t * t * (3. - 2. * t);
                            let a = 0.7 + way * TAU * 1.06 * s;
                            let (x, y) = (wide / 2. * a.cos(), high / 2. * a.sin());
                            [
                                700. + x * tilt.cos() - y * tilt.sin(),
                                400. + x * tilt.sin() + y * tilt.cos(),
                            ]
                        });
                        assert!(
                            hand.found.is_some(),
                            "{wide}x{high} {tilt} {way} {preset:?}"
                        );
                        // The ends of a flat ellipse turn like a corner: the
                        // trail shows for rounder ones only.
                        assert!(
                            hand.hinted || wide / high > 2.4,
                            "no trail: {wide}x{high} {tilt} {way} {preset:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn rough_hand_drawn_loops_and_lassos() {
        // A rounded square and a triangle, drawn as one stroke each.
        for (corners, size) in [(4, 160.), (3, 220.), (5, 120.)] {
            for way in [1., -1.] {
                let mut hand = Hand::new(corners, Standard);
                hand.trace(125, 1000, 1100, true, |t| {
                    let a = way * TAU * 1.05 * t;
                    // Halfway between a polygon and a circle: rounded corners.
                    let n = corners as f32;
                    let sector = (a.rem_euclid(TAU / n)) - PI / n;
                    let r = size * (0.5 + 0.5 * (PI / n).cos() / sector.cos());
                    [600. + r * a.cos(), 400. + r * a.sin()]
                });
                assert!(hand.found.is_some(), "{corners} corners {way}");
            }
        }
    }

    #[test]
    fn the_box_holds_all_of_the_loop_drawn() {
        // An even oval 300 by 170, begun anywhere. The marks fall every 30
        // degrees and can miss its top or bottom; the box must not.
        for hz in [60, 1000] {
            for start in 0..12 {
                let phase = start as f32 * 0.37;
                let mut shape = Shape::default();
                let reports = hz * 1300 / 1000;
                let mut drawn = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
                let mut found = None;
                for i in 0..=reports {
                    let a = phase + i as f32 / reports as f32 * std::f32::consts::TAU * 1.06;
                    let (x, y) = (
                        (600. + 150. * a.cos()).round(),
                        (400. + 85. * a.sin()).round(),
                    );
                    drawn = [
                        drawn[0].min(x),
                        drawn[1].min(y),
                        drawn[2].max(x),
                        drawn[3].max(y),
                    ];
                    found = shape.motion(x, y, 1000 + 1300 * i / reports, Standard);
                    if found.is_some() {
                        break;
                    }
                }
                let [x, y, w, h] = found.expect("the oval did not select");
                let off = [
                    x - drawn[0],
                    y - drawn[1],
                    x + w - drawn[2],
                    y + h - drawn[3],
                ];
                assert!(
                    off.iter().all(|o| o.abs() <= 1.),
                    "{hz} Hz from {phase}: {off:?}"
                );
            }
        }
    }

    #[test]
    fn a_slow_loop_keeps_its_trail_until_it_closes() {
        // An even ellipse at the slowest pace each setting allows: the flat sides turn
        // little. Once the trail shows it stays until the loop opens the box.
        for preset in [Firm, Standard, High] {
            for hz in [60, 1000] {
                let window = preset.circle().1;
                let mut hand = Hand::new(5, preset);
                let (mut shown, mut dropped) = (false, false);
                let reports = hz * window / 1000;
                for i in 0..=reports {
                    let t = i as f32 / reports as f32;
                    // A little past the start, as a hand closes a loop.
                    let a = t * std::f32::consts::TAU * 1.05;
                    let ms = 1000 + window * i / reports;
                    let at = [600. + 300. * a.cos(), 400. + 170. * a.sin()];
                    if let Some(found) = hand.shape.motion(at[0], at[1], ms, preset) {
                        hand.found.get_or_insert(found);
                        break;
                    }
                    let now = hand.shape.under_way().is_some();
                    dropped |= shown && !now;
                    shown |= now;
                }
                assert!(
                    shown && !dropped,
                    "{preset:?} {hz} Hz: shown {shown}, dropped {dropped}"
                );
                assert!(hand.found.is_some(), "{preset:?} {hz} Hz did not select");
            }
        }
    }

    #[test]
    fn sensitivity_sets_how_far_and_how_slow() {
        // 320 degrees at an even speed: High, not Standard or Firm.
        for (preset, yes) in [(High, true), (Standard, false), (Firm, false)] {
            let mut hand = Hand::new(1, preset);
            hand.trace(125, 1000, 900, true, |t| {
                let a = 320_f32.to_radians() * t;
                [500. + 100. * a.cos(), 500. + 100. * a.sin()]
            });
            assert_eq!(hand.found.is_some(), yes, "{preset:?}");
        }
        // A full circle in 1.8 s: only High waits that long.
        for (preset, yes) in [(High, true), (Standard, false)] {
            let mut hand = Hand::new(2, preset);
            hand.trace(125, 1000, 1800, true, |t| {
                let a = TAU * 1.04 * t;
                [500. + 120. * a.cos(), 500. + 120. * a.sin()]
            });
            assert_eq!(hand.found.is_some(), yes, "{preset:?}");
        }
        // A full circle in 2.3 s: High, not Gentle.
        for (preset, yes) in [(High, true), (Gentle, false)] {
            let mut hand = Hand::new(2, preset);
            hand.trace(125, 1000, 2300, true, |t| {
                let a = TAU * 1.04 * t;
                [500. + 120. * a.cos(), 500. + 120. * a.sin()]
            });
            assert_eq!(hand.found.is_some(), yes, "{preset:?}");
        }
    }

    #[test]
    fn small_slow_open_or_paused_loops_do_not_select() {
        // Smaller than 48 px.
        let mut hand = Hand::new(3, High);
        hand.ring(1000, [300., 300.], [20., 20.], 1.2, 500, 1.);
        assert!(hand.found.is_none());
        // Four seconds for one circle at an even speed.
        let mut hand = Hand::new(4, High);
        hand.trace(125, 1000, 4000, true, |t| {
            let a = TAU * 1.05 * t;
            [300. + 150. * a.cos(), 300. + 150. * a.sin()]
        });
        assert!(hand.found.is_none());
        // A hand that stops half way round starts again.
        let mut hand = Hand::new(6, High);
        hand.trace(125, 1000, 500, true, |t| {
            let a = PI * t;
            [600. + 100. * a.cos(), 400. + 100. * a.sin()]
        });
        hand.trace(125, 1800, 500, true, |t| {
            let a = PI + PI * 1.1 * t;
            [600. + 100. * a.cos(), 400. + 100. * a.sin()]
        });
        assert!(hand.found.is_none());
    }

    /// One loop of a figure eight is half a circle, so the trail may show
    /// there. It fades when the path turns the other way, and nothing opens.
    #[test]
    fn figure_eights_never_select() {
        for hz in [60, 125, 1000, 8000] {
            for size in [60., 150., 400.] {
                for ms in [500, 1000, 2000] {
                    for (sx, sy) in [(1., 1.), (-1., 1.), (0.5, 2.)] {
                        let mut hand = Hand::new(7, High);
                        hand.trace(hz, 1000, ms, hz <= 1000, |t| {
                            // Gerono's lemniscate, twice round.
                            let a = TAU * 2. * t;
                            let (x, y) = (a.sin(), a.sin() * a.cos());
                            if sy > 1. {
                                [500. + size * sx * y, 500. + size * x]
                            } else {
                                [500. + size * sx * x, 500. + size * sy * y]
                            }
                        });
                        assert!(hand.found.is_none(), "{hz} {size} {ms} {sx} {sy}");
                    }
                }
            }
        }
    }

    #[test]
    fn shakes_are_not_circles() {
        // Back and forth with bowed strokes, as the shake tests draw them.
        for hz in [60, 125, 1000, 8000] {
            for (length, ms) in [(80., 90), (200., 160), (400., 300), (60., 250)] {
                for bow in [0., 0.15, 0.3] {
                    let mut hand = Hand::new(8, High);
                    for i in 0..8 {
                        let way = if i % 2 == 0 { 1. } else { -1. };
                        let from = if way > 0. { 0. } else { length };
                        hand.trace(hz, 1000 + i * ms, ms, hz <= 1000, |t| {
                            let s = t * t * (3. - 2. * t);
                            let x = from + way * length * s;
                            [400. + x, 400. + 0.4 * x + bow * length * (PI * s).sin()]
                        });
                    }
                    assert!(
                        hand.found.is_none() && !hand.hinted,
                        "{hz} {length} {ms} {bow}"
                    );
                }
            }
        }
    }

    #[test]
    fn going_between_buttons_and_drifting_never_select() {
        for (seed, preset, hz) in [
            (9, Standard, 125),
            (19, High, 125),
            (29, High, 1000),
            (39, Gentle, 250),
        ] {
            let mut hand = Hand::new(seed, preset);
            let mut at = [900., 500.];
            let mut ms = 1000;
            // About three hours of aiming at buttons per hand, with curved strokes,
            // overshoot, correction and pauses.
            for _ in 0..10_000 {
                let to = [hand.pick([0., 1920.]), hand.pick([0., 1080.])];
                let bow = hand.pick([-0.25, 0.25]);
                let mut miss = 0.12;
                for _ in 0..3 {
                    let part = hand.pick([-miss, miss]);
                    let aim = [0, 1].map(|i| to[i] + (to[i] - at[i]) * part);
                    let time = hand.pick([120., 450.]) as u32;
                    let from = at;
                    hand.trace(hz, ms, time, hz <= 1000, |t| {
                        let s = t * t * t * (10. - 15. * t + 6. * t * t);
                        let (dx, dy) = (aim[0] - from[0], aim[1] - from[1]);
                        let side = bow * (PI * s).sin();
                        [from[0] + dx * s - dy * side, from[1] + dy * s + dx * side]
                    });
                    at = aim;
                    ms += time + hand.pick([0., 120.]) as u32;
                    miss = 0.3;
                }
                ms += hand.pick([50., 2500.]) as u32;
            }
            assert!(hand.found.is_none(), "{preset:?}");
            assert!(!hand.hinted, "a trail while aiming, {preset:?}");
            // Slow drift of a resting hand on a touchpad, curving all the time.
            let mut hand = Hand::new(10, preset);
            hand.trace(125, 1000, 20_000, false, |t| {
                let a = TAU * 3. * t;
                [800. + 60. * a.cos() + 200. * t, 500. + 60. * a.sin()]
            });
            assert!(hand.found.is_none() && !hand.hinted, "drift {preset:?}");
        }
    }

    #[test]
    fn reading_and_scrolling_with_small_movements() {
        // Following lines of text: left to right, back to the start, down.
        let mut hand = Hand::new(11, High);
        for line in 0..60 {
            let y = 200. + 24. * line as f32;
            let start = 1000 + line * 1400;
            hand.trace(125, start, 1000, true, |t| {
                [300. + 900. * t, y + 3. * (TAU * t).sin()]
            });
            hand.trace(125, start + 1000, 250, true, |t| {
                [1200. - 900. * t, y + 24. * t + 10. * (PI * t).sin()]
            });
        }
        assert!(hand.found.is_none() && !hand.hinted);
    }

    #[test]
    fn cost_and_size() {
        assert!(std::mem::size_of::<Shape>() <= 4096);
        let mut hand = Hand::new(12, High);
        let started = std::time::Instant::now();
        for i in 0..40u32 {
            hand.ring(
                8000,
                [900., 500.],
                [300., 200.],
                0.8,
                1000 + (i % 3) * 100,
                1.,
            );
            hand.shape.reset();
        }
        let per = started.elapsed() / hand.events as u32;
        eprintln!(
            "shape detector: {per:?} per motion event over {} events",
            hand.events
        );
        assert!(hand.found.is_none());
    }
}
