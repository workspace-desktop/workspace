//! A circle or a rectangle drawn with the pointer selects what it encloses.
//!
//! Input reports become steps of at least `STEP` pixels first: an 8 kHz mouse
//! and a touchpad give the same steps for the same stroke, and a report closer
//! than that to the last step costs one subtraction and one compare. The two
//! detectors and the trail read steps only. Nothing here allocates.
use super::circle::Circle;
use super::rect::Corners;
use super::Sensitivity;
use std::f32::consts::{PI, TAU};

/// Wrap a heading difference into `[-PI, PI]`.
pub(super) fn wrap_angle(mut d: f32) -> f32 {
    if d > PI {
        d -= TAU;
    } else if d < -PI {
        d += TAU;
    }
    d
}

/// The heading is measured over at least this many pixels, so sensor noise
/// and sub-pixel reports do not count as turning.
pub(super) const STEP: f32 = 8.;
/// A hand that stops this long has arrived somewhere.
pub(super) const REST_MS: u32 = 250;
/// The smallest box, in logical pixels, on both sides.
pub(super) const MIN_BOX: f32 = 48.;
pub(super) const MAX_BOX: f32 = 16384.;
/// Steps kept for the trail. When they run out, every second one goes and the
/// spacing doubles, so a long shape keeps its whole path.
const TRAIL: usize = 128;
/// A half shape shows its trail once it has gone on for this long. An aiming
/// hand can curl half way round at the end of a move, then stops.
const CONFIRM_MS: u32 = 100;
/// Points handed to the trail drawing.
pub(super) const DRAWN: usize = 64;

/// One step of the path, in the coordinates of the input.
#[derive(Clone, Copy, Default)]
pub(super) struct Step {
    pub x: f32,
    pub y: f32,
    pub ms: u32,
}

impl Step {
    pub fn far(self, other: Self) -> f32 {
        (self.x - other.x).powi(2) + (self.y - other.y).powi(2)
    }
}

pub(super) struct Shape {
    tip: Step,
    started: bool,
    last: u32,
    stepped: bool,
    circle: Circle,
    rect: Corners,
    /// Where a shape that is half done began, if one is.
    under_way: Option<u32>,
    /// When the shape was first half done.
    half_since: Option<u32>,
    /// Where the last shape that closed began.
    closed_from: u32,
    trail: [Step; TRAIL],
    count: usize,
    gap: f32,
}

impl Default for Shape {
    fn default() -> Self {
        Self {
            tip: Step::default(),
            started: false,
            last: 0,
            stepped: false,
            circle: Circle::default(),
            rect: Corners::default(),
            under_way: None,
            half_since: None,
            closed_from: 0,
            trail: [Step::default(); TRAIL],
            count: 0,
            gap: STEP,
        }
    }
}

impl Shape {
    pub fn reset(&mut self) {
        self.started = false;
        self.under_way = None;
        self.half_since = None;
        self.stepped = false;
        self.circle.reset();
        self.rect.reset();
    }

    /// The start of a shape that is about half drawn: a circle that turned
    /// half way round, a rectangle with two corners done.
    pub fn under_way(&self) -> Option<u32> {
        self.under_way
    }

    /// Where the last shape that closed began, for its trail.
    pub fn closed_from(&self) -> u32 {
        self.closed_from
    }

    /// Whether the last report made a step. Only then does the trail change.
    pub fn stepped(&self) -> bool {
        self.stepped
    }

    fn start(&mut self, x: f32, y: f32, ms: u32) {
        let at = Step { x, y, ms };
        self.tip = at;
        self.started = true;
        self.under_way = None;
        self.half_since = None;
        self.circle.start(at);
        self.rect.start(at);
        self.count = 0;
        self.gap = STEP;
        self.keep(at);
    }

    /// The box `[x, y, width, height]` of a shape that closes here, in the
    /// coordinates of the input.
    pub fn motion(
        &mut self,
        x: f32,
        y: f32,
        ms: u32,
        sensitivity: Sensitivity,
    ) -> Option<[f32; 4]> {
        self.stepped = false;
        let rest = ms.wrapping_sub(std::mem::replace(&mut self.last, ms)) > REST_MS;
        if !self.started || rest {
            self.start(x, y, ms);
            return None;
        }
        let (dx, dy) = (x - self.tip.x, y - self.tip.y);
        let length = dx * dx + dy * dy;
        if length < STEP * STEP {
            return None;
        }
        let from = std::mem::replace(&mut self.tip, Step { x, y, ms });
        let (heading, length) = (dy.atan2(dx), length.sqrt());
        self.stepped = true;
        self.keep(self.tip);
        let circle = self
            .circle
            .step(from, self.tip, heading, length, sensitivity);
        let rect = self.rect.step(from, self.tip, heading, length, sensitivity);
        let half = self
            .circle
            .half(sensitivity, self.under_way.is_some())
            .or_else(|| self.rect.half(sensitivity));
        let since = *self.half_since.get_or_insert(ms);
        if half.is_none() {
            self.half_since = None;
        }
        self.under_way = half.filter(|_| ms.wrapping_sub(since) >= CONFIRM_MS);
        let (found, from) = match circle {
            // The circle marks every 30 degrees and can miss the top of an
            // oval by a few pixels: the steps since the loop began do not.
            Some((found, from)) => (self.widen(found, from), from),
            None => rect?,
        };
        self.closed_from = from;
        Some(found)
    }

    /// `[x, y, w, h]` grown to hold every kept step since `since`.
    fn widen(&self, [x, y, w, h]: [f32; 4], since: u32) -> [f32; 4] {
        let (mut left, mut top, mut right, mut bottom) = (x, y, x + w, y + h);
        for s in self.trail[..self.count]
            .iter()
            .filter(|s| s.ms.wrapping_sub(since) < u32::MAX / 2)
            .chain([&self.tip])
        {
            left = left.min(s.x);
            top = top.min(s.y);
            right = right.max(s.x);
            bottom = bottom.max(s.y);
        }
        [left, top, right - left, bottom - top]
    }

    fn keep(&mut self, at: Step) {
        if self.count > 0 && self.trail[self.count - 1].far(at) < self.gap * self.gap {
            return;
        }
        if self.count == TRAIL {
            // Older than any shape can be: gone. Then thin out what is left.
            let oldest = at.ms.wrapping_sub(Sensitivity::High.window_ms() * 3 / 2);
            let keep = self.trail[..self.count]
                .iter()
                .position(|s| s.ms.wrapping_sub(oldest) < u32::MAX / 2)
                .unwrap_or(self.count);
            if keep > TRAIL / 4 {
                self.trail.copy_within(keep..self.count, 0);
                self.count -= keep;
            } else {
                for i in 0..TRAIL / 2 {
                    self.trail[i] = self.trail[2 * i + 1];
                }
                self.count = TRAIL / 2;
                self.gap *= 2.;
            }
        }
        self.trail[self.count] = at;
        self.count += 1;
    }

    /// The path from `since` to the pointer, at most `DRAWN` points evenly
    /// picked, into `out`. Returns how many.
    pub fn trail(&self, since: u32, out: &mut [[f32; 2]; DRAWN]) -> usize {
        let kept = &self.trail[..self.count];
        let first = kept
            .iter()
            .position(|s| s.ms.wrapping_sub(since) < u32::MAX / 2)
            .unwrap_or(kept.len());
        // One step before the start, so the trail begins where the shape did.
        let path = &kept[first.saturating_sub(1)..];
        let n = path.len().min(DRAWN);
        if n < 2 {
            return 0;
        }
        for (i, slot) in out.iter_mut().take(n).enumerate() {
            let s = path[i * (path.len() - 1) / (n - 1)];
            *slot = [s.x, s.y];
        }
        out[n - 1] = [self.tip.x, self.tip.y];
        n
    }
}

impl Sensitivity {
    /// How much a circle must turn, and how fast.
    pub(super) fn circle(self) -> (f32, u32) {
        let degrees = match self {
            Self::Firm => 350.,
            Self::Low => 340.,
            Self::Standard => 330.,
            Self::Gentle => 320.,
            Self::High => 310.,
        };
        (f32::to_radians(degrees), self.window_ms())
    }

    pub(super) fn window_ms(self) -> u32 {
        match self {
            Self::Firm => 1200,
            Self::Low => 1350,
            Self::Standard => 1500,
            Self::Gentle => 1700,
            Self::High => 2400,
        }
    }

    /// How much the two highest steps forgive on top of turn and time: 0 for
    /// Standard and below, 1 for High. A circle may close later in its loop,
    /// a rectangle further from its start and with slower steps. Looser
    /// evenness, closing distance or circle steps made the aiming test in
    /// `circle.rs` find shapes, so those stay strict.
    pub(super) fn loose(self) -> f32 {
        match self {
            Self::Gentle => 0.5,
            Self::High => 1.,
            _ => 0.,
        }
    }
}

/// A pseudo random hand for the tests: eased speed, a wobble, sensor noise.
#[cfg(test)]
pub(super) mod hand {
    use super::*;
    use std::f32::consts::TAU;

    pub struct Hand {
        seed: u32,
        pub shape: Shape,
        pub preset: Sensitivity,
        pub found: Option<[f32; 4]>,
        /// A trail showed at some point.
        pub hinted: bool,
        pub events: usize,
    }

    impl Hand {
        pub fn new(seed: u32, preset: Sensitivity) -> Self {
            Self {
                seed: seed * 7919 + 13,
                shape: Shape::default(),
                preset,
                found: None,
                hinted: false,
                events: 0,
            }
        }

        pub fn pick(&mut self, range: [f32; 2]) -> f32 {
            self.seed = self
                .seed
                .wrapping_mul(1_664_525)
                .wrapping_add(1_013_904_223);
            range[0] + (range[1] - range[0]) * (self.seed >> 8) as f32 / 16_777_216.
        }

        /// Feed a path: `at(t)` for t in 0..=1, reported at `hz` over `ms`.
        pub fn trace(
            &mut self,
            hz: u32,
            start: u32,
            ms: u32,
            round: bool,
            at: impl Fn(f32) -> [f32; 2],
        ) {
            let reports = (hz * ms / 1000).max(2);
            for i in 0..=reports {
                let t = i as f32 / reports as f32;
                let [mut x, mut y] = at(t);
                let noise = self.pick([-0.6, 0.6]);
                x += noise;
                y -= noise;
                if round {
                    (x, y) = (x.round(), y.round());
                }
                let time = start + (ms as u64 * i as u64 / reports as u64) as u32;
                self.events += 1;
                if let Some(found) = self.shape.motion(x, y, time, self.preset) {
                    self.found.get_or_insert(found);
                }
                self.hinted |= self.shape.under_way().is_some();
            }
        }

        pub fn ring(
            &mut self,
            hz: u32,
            center: [f32; 2],
            radius: [f32; 2],
            turns: f32,
            ms: u32,
            way: f32,
        ) {
            let phase = self.pick([0., TAU]);
            let wobble = self.pick([0., 0.08]);
            self.trace(hz, 1000, ms, hz <= 1000, |t| {
                // Ease in and out, as a hand does.
                let s = t * t * (3. - 2. * t);
                let a = phase + way * TAU * turns * s;
                let r = 1. + wobble * (3. * a).sin();
                [
                    center[0] + radius[0] * r * a.cos(),
                    center[1] + radius[1] * r * a.sin(),
                ]
            });
        }
    }
}
