//! Keep turning points, not input reports. An 8 kHz mouse and a touchpad
//! spend one slot each on the same stroke.
use super::Sensitivity;

#[derive(Clone, Copy, Default)]
struct Point {
    x: f32,
    y: f32,
    ms: u32,
}
impl Point {
    fn delta(self, start: Self) -> (f32, f32) {
        (self.x - start.x, self.y - start.y)
    }
}

// Match the practice area in workspace-assistant/magic.js.
impl Sensitivity {
    fn limits(self) -> (usize, u32, f32) {
        match self {
            Self::Firm => (5, 800, 40.),
            Self::Low => (4, 1000, 26.),
            Self::Standard => (3, 1900, 14.),
            Self::Gentle => (3, 2200, 9.),
            Self::High => (3, 2500, 6.),
        }
    }
}

#[derive(Default)]
pub(super) struct Shake {
    turns: [Point; 6],
    count: usize,
    tip: Point,
    probe: Option<Point>,
    last: u32,
    /// When the hand last turned around. A reset keeps it.
    turned: u32,
    pub(super) progress: f32,
}

pub(super) const PAUSE_MS: u32 = 700;
/// A hand that stops this long has arrived somewhere. Even a tired shake
/// turns around sooner.
const REST_MS: u32 = 250;
/// The longest stroke may be this many times the shortest one.
const RATIO: f32 = 6.;

impl Shake {
    pub fn reset(&mut self) {
        self.count = 0;
        self.probe = None;
        self.progress = 0.;
    }

    pub fn origin(&self) -> (f64, f64) {
        let start = self.turns[0];
        (start.x.into(), start.y.into())
    }

    pub fn preview(&self) -> bool {
        self.count >= 3
    }

    /// Whether the hand still goes back and forth.
    pub fn wiggling(&self, ms: u32) -> bool {
        ms.wrapping_sub(self.turned) <= PAUSE_MS + REST_MS
    }

    pub fn velocity(&self) -> [f32; 2] {
        let start = self.turns[self.count.saturating_sub(1)];
        let (x, y) = self.tip.delta(start);
        let ms = self.tip.ms.wrapping_sub(start.ms).max(1) as f32;
        [x * 16. / ms, y * 16. / ms]
    }

    pub fn motion(&mut self, x: f32, y: f32, ms: u32, sensitivity: Sensitivity) -> bool {
        let p = Point { x, y, ms };
        let (changes, window, span) = sensitivity.limits();
        let rest = ms.wrapping_sub(std::mem::replace(&mut self.last, ms)) > REST_MS;
        if self.count == 0 || rest || ms.wrapping_sub(self.tip.ms) > PAUSE_MS {
            self.reset();
            self.turns[0] = p;
            self.count = 1;
            self.tip = p;
            return false;
        }
        let start = self.turns[self.count - 1];
        let (dx, dy) = self.tip.delta(start);
        let (u, v) = p.delta(self.tip);
        let dot = dx * u + dy * v;
        let old = dx * dx + dy * dy;
        let new = u * u + v * v;
        if old < span * span || dot >= 0. {
            self.probe = None;
            self.tip = p;
            return false;
        }
        // Check the early return as well as the full stroke. A circle
        // changes direction gradually, even when two chords look opposite.
        if new >= span * span / 4. && self.probe.is_none() {
            self.probe = Some(p);
        }
        if new < span * span {
            return false;
        }
        let (a, b) = self.probe.take().unwrap_or(p).delta(self.tip);
        let early = dx * a + dy * b;
        if self.tip.ms.wrapping_sub(start.ms) > PAUSE_MS
            || old > 760. * 760.
            || dot * dot <= 0.45 * old * new
            || early >= 0.
            || early * early < 0.45 * old * (a * a + b * b)
        {
            self.reset();
        }
        while self.count > changes || (self.count > 0 && ms.wrapping_sub(self.turns[0].ms) > window)
        {
            self.turns.copy_within(1..self.count, 0);
            self.count -= 1;
        }
        self.turns[self.count] = self.tip;
        self.count += 1;
        self.tip = p;
        self.turned = ms;
        // Landing on a button leaves strokes that shrink each time. A shake
        // keeps its size, even from an uneven hand.
        let (mut short, mut long) = (f32::MAX, 0_f32);
        for pair in self.turns[..self.count].windows(2) {
            let (x, y) = pair[1].delta(pair[0]);
            let length = x * x + y * y;
            short = short.min(length);
            long = long.max(length);
        }
        let ready = self.count > changes && long <= RATIO * RATIO * short;
        let seen = if ready {
            changes
        } else {
            (self.count - 1).min(changes - 1)
        };
        self.progress = seen as f32 / changes as f32;
        ready
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn trace(hz: usize, duration: usize, span: f32, preset: Sensitivity, strokes: usize) -> bool {
        let mut shake = Shake::default();
        let steps = (hz * duration / 1000).max(1);
        (0..=steps * strokes).any(|i| {
            let t = (i % steps) as f32 / steps as f32;
            let x = span
                * if (i / steps).is_multiple_of(2) {
                    t
                } else {
                    1. - t
                };
            shake.motion(x, x * 0.3 + (i % 3) as f32, (1000 * i / hz) as u32, preset)
        })
    }

    #[test]
    fn mouse_touchpad_trackpoint_and_painting() {
        use Sensitivity::*;
        for hz in [60, 125, 250, 1000, 8000] {
            assert!(trace(hz, 80, 72., Standard, 5), "{hz}");
            assert!(trace(hz, 72, 65., Gentle, 4));
            assert!(!trace(hz, 72, 65., Firm, 5));
            assert!(trace(hz, 72, 65., Firm, 6));
            assert!(trace(hz, 250, 22., Standard, 4));
            assert!(!trace(hz, 30, 5., Gentle, 40));
        }
    }

    #[test]
    fn progress_counts_returns_until_confirmation() {
        let mut s = Shake::default();
        for i in 0..=4 {
            let yes = s.motion(
                300. + (i % 2 * 80) as f32,
                90.,
                i * 70,
                Sensitivity::Standard,
            );
            assert_eq!(yes, i == 4);
            assert_eq!(s.progress > 0., i >= 2);
            if yes {
                assert_eq!(s.origin(), (300., 90.));
            }
        }
    }

    #[test]
    fn circles_and_ordinary_mouse_use_never_confirm() {
        for hz in [60, 125, 250, 1000, 8000] {
            for radius in [14., 25., 45., 80., 180.] {
                for period in [140, 250, 480] {
                    let mut s = Shake::default();
                    for i in 0..hz {
                        let ms = i * 1000 / hz;
                        let a = std::f32::consts::TAU * ms as f32 / period as f32;
                        assert!(!s.motion(
                            radius * a.cos(),
                            radius * a.sin(),
                            ms,
                            Sensitivity::Gentle
                        ));
                        assert_eq!(s.progress, 0., "circle {hz} {radius} {period}");
                    }
                }
            }
            // Acquire a target, overshoot, correct and pause to read.
            let mut s = Shake::default();
            for i in 0..hz * 20 {
                let ms = i * 1000 / hz;
                let x = match ms % 1000 {
                    t @ 0..=200 => 3. * t as f32,
                    t @ 201..=280 => 600. - (t - 200) as f32,
                    _ => 520.,
                };
                let x = if ms / 1000 % 2 == 0 { x } else { 520. - x };
                assert!(!s.motion(x, (ms % 7) as f32, ms, Sensitivity::Gentle));
                assert!(s.progress < 0.5);
            }
        }
    }

    #[test]
    fn drawing_an_ellipse_does_not_open_the_sheet() {
        for hz in [60, 75, 90, 120, 125, 144, 250, 1000, 8000] {
            let mut s = Shake::default();
            for i in 0..hz * 2 {
                let ms = i as f32 * 1000. / hz as f32;
                let angle = std::f32::consts::TAU * ms / 300.;
                assert!(
                    !s.motion(
                        (80. * angle.cos()).round(),
                        (20. * angle.sin()).round(),
                        ms as u32,
                        Sensitivity::Standard
                    ),
                    "{hz}"
                );
            }
        }
    }

    #[test]
    fn slow_curved_strokes_with_drift_and_uneven_timing() {
        let mut s = Shake::default();
        let mut ms = 0;
        for (i, duration) in [300, 410, 220, 360].into_iter().enumerate() {
            for j in 0..=20 {
                let t = j as f32 / 20.;
                let x = if i % 2 == 0 { t } else { 1. - t };
                let y = 5. * (i as f32 + t) + 2. * (std::f32::consts::PI * t).sin();
                if s.motion(x * 24., y, ms + j * duration / 20, Sensitivity::Standard) {
                    return;
                }
            }
            ms += duration;
        }
        panic!("missed slow shake");
    }

    #[test]
    fn fast_corner_to_corner_trips_and_scrolling() {
        let mut s = Shake::default();
        for i in 0..100 {
            let t = (i % 2) as f32;
            assert!(!s.motion(t * 1920., t * 1080., i * 90, Sensitivity::High));
        }
        for i in 0..100 {
            // PointerAxis resets the detector between bursts of motion.
            if i % 3 == 0 {
                s.reset();
            }
            assert!(!s.motion((i % 2) as f32 * 36., 100., i * 90, Sensitivity::High));
        }
    }

    #[test]
    fn crossing_three_screens_and_reset_during_drag() {
        let mut s = Shake::default();
        for x in -1920..3840 {
            assert!(!s.motion(
                x as f32,
                (x % 5) as f32,
                ((x + 1920) / 8) as u32,
                Sensitivity::Standard
            ));
        }
        for i in 0..40 {
            if i % 4 == 0 {
                s.reset();
            }
            assert!(!s.motion((i % 2 * 80) as f32, 0., 800 + i * 70, Sensitivity::Standard));
        }
        assert!(std::mem::size_of::<Shake>() <= 512);
    }

    /// A hand that moves like a person's: it speeds up and slows down, bows
    /// its strokes, drifts, trembles and never repeats a stroke exactly.
    struct Hand {
        seed: u32,
        at: [f32; 2],
        ms: f32,
        shake: Shake,
        preset: Sensitivity,
        opened: Option<u32>,
    }

    impl Hand {
        fn new(seed: u32, preset: Sensitivity) -> Self {
            Self {
                seed: seed * 7919 + 13,
                at: [900., 500.],
                ms: 1000.,
                shake: Shake::default(),
                preset,
                opened: None,
            }
        }

        fn pick(&mut self, range: [f32; 2]) -> f32 {
            self.seed = self
                .seed
                .wrapping_mul(1_664_525)
                .wrapping_add(1_013_904_223);
            range[0] + (range[1] - range[0]) * (self.seed >> 8) as f32 / 16_777_216.
        }

        fn go(&mut self, to: [f32; 2], duration: f32, bow: f32) {
            let [x, y] = self.at;
            let (dx, dy) = (to[0] - x, to[1] - y);
            let steps = (duration / 2.).ceil();
            for i in 1..=steps as usize {
                let t = i as f32 / steps;
                let s = t * t * t * (10. - 15. * t + 6. * t * t);
                let side = bow * (std::f32::consts::PI * s).sin();
                let noise = self.pick([-0.7, 0.7]);
                let px = (x + dx * s - dy * side + noise).round();
                let py = (y + dy * s + dx * side - noise).round();
                let ms = (self.ms + duration * t) as u32;
                if self.shake.motion(px, py, ms, self.preset) {
                    self.opened.get_or_insert(ms);
                }
            }
            self.at = to;
            self.ms += duration;
        }

        fn wiggle(&mut self, length: [f32; 2], duration: [f32; 2], pause: f32, drift: f32) {
            let angle = self.pick([0., std::f32::consts::TAU]);
            let away = self.pick([0., std::f32::consts::TAU]);
            let (mut x, mut y) = (self.at[0], self.at[1]);
            for i in 0..7 {
                x += drift * away.cos();
                y += drift * away.sin();
                let half = self.pick(length) / if i % 2 == 0 { 2. } else { -2. };
                let turn = angle + self.pick([-0.25, 0.25]);
                let (time, bow) = (self.pick(duration), self.pick([-0.2, 0.2]));
                self.go([x + half * turn.cos(), y + half * turn.sin()], time, bow);
                self.ms += self.pick([0., pause]);
            }
        }
    }

    #[test]
    fn tired_hands_open_it_within_seven_strokes() {
        for (length, duration, pause, drift) in [
            ([80., 200.], [90., 160.], 10., 8.),
            ([40., 120.], [130., 220.], 20., 8.),
            ([20., 60.], [180., 340.], 40., 6.),
            ([18., 40.], [250., 420.], 60., 5.),
            ([200., 500.], [300., 480.], 30., 15.),
            ([20., 160.], [100., 420.], 60., 10.),
        ] {
            let opened = (0..200)
                .filter(|seed| {
                    let mut hand = Hand::new(*seed, Sensitivity::Standard);
                    hand.wiggle(length, duration, pause, drift);
                    hand.opened.is_some()
                })
                .count();
            assert!(opened >= 190, "{length:?} {duration:?}: {opened} of 200");
        }
    }

    #[test]
    fn landing_on_a_button_is_not_a_shake() {
        // Four hours of aiming, overshooting and correcting without a break.
        for preset in [Sensitivity::Standard, Sensitivity::High] {
            let mut hand = Hand::new(5, preset);
            for _ in 0..9000 {
                let to = [hand.pick([0., 1920.]), hand.pick([0., 1080.])];
                let mut miss = 0.12;
                for _ in 0..4 {
                    let part = hand.pick([-miss, miss]);
                    let aim = [0, 1].map(|i| to[i] + (to[i] - hand.at[i]) * part);
                    let time = hand.pick([90., 260.]);
                    hand.go(aim, time, 0.05);
                    hand.ms += hand.pick([0., 80.]);
                    miss = 0.35;
                }
                hand.ms += hand.pick([50., 2500.]);
            }
            assert!(hand.opened.is_none(), "{preset:?}");
        }
    }

    #[test]
    fn going_through_a_menu_with_stops_is_not_a_shake() {
        let mut hand = Hand::new(3, Sensitivity::High);
        for i in 0..4000 {
            let y = if i % 2 == 0 { 300. } else { 420. };
            let time = hand.pick([150., 400.]);
            hand.go([900., y], time, 0.05);
            hand.ms += hand.pick([260., 900.]);
        }
        assert!(hand.opened.is_none());
    }
}
