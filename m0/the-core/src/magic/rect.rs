//! The rectangle half of `shape`: straight strokes joined by corners of about
//! 90 degrees, all turning the same way, back to where the path began. The
//! path may start at a corner or in the middle of an edge.
use super::shape::{wrap_angle, Step, MAX_BOX, MIN_BOX};
use super::Sensitivity;
use std::f32::consts::PI;

/// An edge stays within this angle of its own average direction.
const STRAIGHT: f32 = 25. * PI / 180.;
/// A bend has ended once the heading is within this of the heading two steps
/// before. Sensor noise moves it about 14 degrees; a corner rounded by up to
/// 40 px turns more than this in two steps.
const SETTLED: f32 = 20. * PI / 180.;
/// A corner is a bend of 55 to 125 degrees within this many pixels, or four
/// steps of a fast hand. A longer bend is a curve.
const BEND: f32 = 64.;
const BEND_STEPS: u8 = 4;
const CORNER_LEAST: f32 = 55. * PI / 180.;
const CORNER_MOST: f32 = 125. * PI / 180.;
/// A turn sharper than this between two steps goes back the way it came.
const REVERSE: f32 = 150. * PI / 180.;
/// The edges between two corners are at least this long.
const EDGE: f32 = 32.;
/// A hand that draws slows down at a corner but does not stop there. One that
/// aims stops at each place it reaches.
const STEP_MS: u32 = 100;
/// The end comes back to within this share of the larger side of the box,
/// or 24 px, of where the path began.
const CLOSE: f32 = 0.2;
/// A rectangle encloses most of its box, a rotated one at least half.
const FILL: f32 = 0.45;
/// A bend slower than this share of the edge before it is a stop. A trail
/// shows only for corners drawn without one.
const PACE: f32 = 0.3;
/// Rectangles take longer to draw than circles.
fn window(sensitivity: Sensitivity) -> u32 {
    sensitivity.window_ms() * 3 / 2
}

#[derive(Clone, Copy, Default)]
struct Corner {
    /// Where the bend began and ended.
    from: Step,
    to: Step,
    /// The hand nearly stopped in the bend, as one that aims does.
    stopped: bool,
}

#[derive(Default)]
pub(super) struct Corners {
    /// Where the path began.
    start: Step,
    corners: [Corner; 5],
    count: usize,
    /// The way all corners turn, 1 or -1.
    way: f32,
    /// The edge being drawn: where it began, the sum of its steps and length.
    edge: Step,
    sum: [f32; 2],
    length: f32,
    /// A bend under way: where it began, its length and steps.
    bend: Option<(Step, f32, u8)>,
    heading: f32,
    /// The heading one step earlier.
    before: f32,
    moving: bool,
    tip: Step,
}

impl Corners {
    pub fn reset(&mut self) {
        self.count = 0;
        self.moving = false;
        self.bend = None;
    }

    pub fn start(&mut self, at: Step) {
        self.start = at;
        self.count = 0;
        self.edge = at;
        self.sum = [0., 0.];
        self.length = 0.;
        self.bend = None;
        self.moving = false;
        self.tip = at;
    }

    /// Start again with the step `from` to `to` as the first of a new edge.
    fn again(&mut self, from: Step, to: Step, heading: f32, length: f32) {
        self.start(from);
        self.before = heading;
        self.extend(to, heading, length);
    }

    fn extend(&mut self, to: Step, heading: f32, length: f32) {
        self.sum[0] += heading.cos() * length;
        self.sum[1] += heading.sin() * length;
        self.length += length;
        self.heading = heading;
        self.moving = true;
        self.tip = to;
    }

    /// The edge's average direction against `heading`: cosine and sine.
    fn off(&self, heading: f32) -> (f32, f32) {
        let n = self.sum[0].hypot(self.sum[1]).max(f32::EPSILON);
        let (ex, ey) = (self.sum[0] / n, self.sum[1] / n);
        let (hx, hy) = (heading.cos(), heading.sin());
        (ex * hx + ey * hy, ex * hy - ey * hx)
    }

    fn drop_first(&mut self) {
        self.start = self.corners[0].to;
        self.corners.copy_within(1..self.count, 0);
        self.count -= 1;
    }

    pub fn step(
        &mut self,
        from: Step,
        to: Step,
        heading: f32,
        length: f32,
        sensitivity: Sensitivity,
    ) -> Option<([f32; 4], u32)> {
        let step_ms = STEP_MS + (60. * sensitivity.loose()) as u32;
        if !self.moving || to.ms.wrapping_sub(from.ms) > step_ms {
            self.again(from, to, heading, length);
            return None;
        }
        let d = wrap_angle(heading - self.heading);
        if d.abs() > REVERSE {
            self.again(from, to, heading, length);
            return None;
        }
        let two = wrap_angle(heading - self.before);
        self.before = self.heading;
        self.heading = heading;
        self.tip = to;
        if let Some((began, bent, steps)) = self.bend {
            let (bent, steps) = (bent + length, steps + 1);
            if bent > BEND && steps > BEND_STEPS {
                self.again(from, to, heading, length);
                return None;
            }
            if d.abs() >= SETTLED || two.abs() >= SETTLED {
                self.bend = Some((began, bent, steps));
                return None;
            }
            self.bend = None;
            let (cos, sin) = self.off(heading);
            let angle = sin.atan2(cos);
            let way = angle.signum();
            if angle.abs() < CORNER_LEAST {
                // The edge drifted a little: it goes on in the new direction.
                self.sum = [heading.cos() * self.length, heading.sin() * self.length];
                self.extend(to, heading, length);
            } else if angle.abs() > CORNER_MOST {
                self.again(from, to, heading, length);
                return None;
            } else {
                // Half of the bend belongs to each edge.
                if self.count > 0 && (way != self.way || self.length + bent / 2. < EDGE) {
                    // Not this rectangle, but maybe one that begins with the
                    // edge before this corner.
                    self.start = self.edge;
                    self.count = 0;
                }
                if self.count == self.corners.len() {
                    self.drop_first();
                }
                let edge =
                    began.far(self.edge).sqrt() / began.ms.wrapping_sub(self.edge.ms).max(1) as f32;
                let bend = bent / to.ms.wrapping_sub(began.ms).max(1) as f32;
                self.corners[self.count] = Corner {
                    from: began,
                    to,
                    stopped: bend < PACE * edge,
                };
                self.count += 1;
                self.way = way;
                self.edge = to;
                self.sum = [0., 0.];
                self.length = (bent - length) / 2.;
                self.extend(to, heading, length);
            }
        } else if self.length < 2. * super::shape::STEP || self.off(heading).0 >= STRAIGHT.cos() {
            self.extend(to, heading, length);
        } else {
            self.bend = Some((from, length, 1));
            return None;
        }
        while self.count > 0 && to.ms.wrapping_sub(self.start.ms) > window(sensitivity) {
            self.drop_first();
        }
        if self.count == 0 && to.ms.wrapping_sub(self.start.ms) > window(sensitivity) {
            self.start = self.edge;
        }
        self.closed(sensitivity.loose())
    }

    /// `(left, top, width, height)` of the start, the corners and the tip.
    fn bounds(&self) -> (f32, f32, f32, f32) {
        let end = self.tip;
        let (mut left, mut top, mut right, mut bottom) = (end.x, end.y, end.x, end.y);
        for p in self.corners[..self.count]
            .iter()
            .flat_map(|c| [c.from, c.to])
            .chain([self.start])
        {
            left = left.min(p.x);
            top = top.min(p.y);
            right = right.max(p.x);
            bottom = bottom.max(p.y);
        }
        (left, top, right - left, bottom - top)
    }

    fn closed(&self, loose: f32) -> Option<([f32; 4], u32)> {
        if self.count < 3 || self.length < EDGE / 2. {
            return None;
        }
        let (left, top, w, h) = self.bounds();
        if w < MIN_BOX || h < MIN_BOX || w > MAX_BOX || h > MAX_BOX {
            return None;
        }
        let reach = ((CLOSE + 0.1 * loose) * w.max(h)).max(24.);
        if self.tip.far(self.start) > reach * reach {
            return None;
        }
        // Twice the enclosed area, by the shoelace formula.
        let mut area = 0.;
        let mut previous = self.start;
        for p in self.corners[..self.count]
            .iter()
            .flat_map(|c| [c.from, c.to])
            .chain([self.tip, self.start])
        {
            area += previous.x * p.y - p.x * previous.y;
            previous = p;
        }
        (area.abs() / 2. >= FILL * w * h).then_some(([left, top, w, h], self.start.ms))
    }

    /// Where a rectangle with two corners done began.
    pub fn half(&self, sensitivity: Sensitivity) -> Option<u32> {
        // Two corners and some of the edge after them. A bend after that may
        // be the next corner, so the shape stays under way through it.
        if self.count < 2 || (self.count == 2 && self.length < EDGE) {
            return None;
        }
        if self.corners[..self.count].iter().any(|c| c.stopped) {
            return None;
        }
        if self.tip.ms.wrapping_sub(self.start.ms) > window(sensitivity) {
            return None;
        }
        let (_, _, w, h) = self.bounds();
        (w.max(h) >= MIN_BOX && w.min(h) >= MIN_BOX / 2.).then_some(self.start.ms)
    }
}

#[cfg(test)]
mod tests {
    use super::super::shape::hand::Hand;
    use super::*;
    use Sensitivity::*;

    /// A rectangle `[x, y, w, h]` drawn from a corner or the middle of an edge,
    /// `along` of the way round from the top left, either way, with corners
    /// rounded by `round` pixels and a speed that drops at each corner.
    fn rectangle(hand: &mut Hand, hz: u32, r: [f32; 4], along: f32, way: f32, round: f32, ms: u32) {
        let [x, y, w, h] = r;
        let perimeter = 2. * (w + h);
        // Ten percent past the start, as a hand closes a shape.
        let total = 1.08;
        hand.trace(hz, 1000, ms, hz <= 1000, |t| {
            // Slow at the corners: the speed follows the distance to the next one.
            let u = t * total;
            let s = (along + way * u).rem_euclid(1.) * perimeter;
            let wobble = 0.25 * (u * 60.).sin();
            let ease = |v: f32, side: f32| {
                // Pull points near the corners in, by up to `round` pixels.
                let near = v.min(side - v);
                (round - near).max(0.) / round.max(1.)
            };
            let (mut px, mut py, cut) = if s < w {
                (x + s, y + wobble, ease(s, w))
            } else if s < w + h {
                (x + w + wobble, y + s - w, ease(s - w, h))
            } else if s < 2. * w + h {
                (x + w - (s - w - h), y + h + wobble, ease(s - w - h, w))
            } else {
                (
                    x + wobble,
                    y + h - (s - 2. * w - h),
                    ease(s - 2. * w - h, h),
                )
            };
            // Round the corner toward the middle of the box.
            let (cx, cy) = (x + w / 2., y + h / 2.);
            px += (cx - px).signum() * cut * round * 0.3;
            py += (cy - py).signum() * cut * round * 0.3;
            [px, py]
        });
    }

    #[test]
    fn rectangles_of_every_size_start_and_direction_select_their_box() {
        for hz in [60, 125, 1000, 8000] {
            for r in [
                [400., 300., 600., 300.],
                [200., 200., 120., 90.],
                [700., 100., 70., 400.],
                [100., 100., 1500., 800.],
            ] {
                for along in [0., 0.1, 0.37, 0.5, 0.8] {
                    for way in [1., -1.] {
                        for (round, ms) in [(0., 1200), (14., 1500), (6., 2000)] {
                            let mut hand = Hand::new(hz + along as u32, Standard);
                            rectangle(&mut hand, hz, r, along, way, round, ms);
                            let [x, y, w, h] = hand.found.unwrap_or_else(|| {
                                panic!("{hz} Hz {r:?} from {along} {way} round {round} {ms} ms")
                            });
                            let edge = 0.08 * r[2].max(r[3]) + 4.;
                            assert!(
                                (x - r[0]).abs() < edge
                                    && (y - r[1]).abs() < edge
                                    && (w - r[2]).abs() < 2. * edge
                                    && (h - r[3]).abs() < 2. * edge,
                                "{r:?} gave {:?}",
                                [x, y, w, h]
                            );
                            assert!(
                                hand.hinted,
                                "no trail: {hz} Hz {r:?} from {along} {way} {round} {ms}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn two_corners_show_the_trail_three_sides_do_not_select() {
        let mut hand = Hand::new(3, Standard);
        // Three sides of a box: the trail shows, nothing opens.
        hand.trace(125, 1000, 900, true, |t| {
            let s = t * 3.;
            if s < 1. {
                [300. + 300. * s, 300.]
            } else if s < 2. {
                [600., 300. + 200. * (s - 1.)]
            } else {
                [600. - 300. * (s - 2.), 500.]
            }
        });
        assert!(hand.hinted && hand.found.is_none());
        // One corner only: no trail.
        let mut hand = Hand::new(4, Standard);
        hand.trace(125, 1000, 600, true, |t| {
            let s = t * 2.;
            if s < 1. {
                [300. + 300. * s, 300.]
            } else {
                [600., 300. + 200. * (s - 1.)]
            }
        });
        assert!(!hand.hinted && hand.found.is_none());
    }

    #[test]
    fn steps_zigzags_and_menus_do_not_select_or_show() {
        // A staircase: right, down, right, down. The corners turn both ways.
        let mut hand = Hand::new(5, High);
        hand.trace(125, 1000, 1200, true, |t| {
            let s = t * 6.;
            let n = s.floor();
            let f = s - n;
            let step = (n / 2.).floor();
            if n as i32 % 2 == 0 {
                [300. + 120. * (step + f), 300. + 120. * step]
            } else {
                [300. + 120. * (step + 1.), 300. + 120. * (step + f)]
            }
        });
        assert!(!hand.hinted && hand.found.is_none());
        // Down a menu, across into a submenu, down again.
        let mut hand = Hand::new(6, High);
        hand.trace(125, 1000, 1200, true, |t| {
            let s = t * 3.;
            if s < 1. {
                [400., 100. + 300. * s]
            } else if s < 2. {
                [400. + 200. * (s - 1.), 400.]
            } else {
                [600., 400. + 200. * (s - 2.)]
            }
        });
        assert!(!hand.hinted && hand.found.is_none());
    }
}
