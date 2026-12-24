//! The motion curves every timed animation shares, picked by `animations.curve`
//! in config.json (CONFIG.md, "Animations").
//!
//! A curve maps the time fraction of an animation, `t` in `[0, 1]`, to how far
//! along the motion is. The functions here are pure and allocate nothing, so a
//! frame may call them per window. `desktop/workspace-theme/easing.js` is the same code for
//! the GJS components; both are checked against `desktop/workspace-theme/tests/easing-fixture.json`.

/// One of the motion curves `animations.curve` names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Curve {
    /// Ease out, cubic-bezier(0.2, 0, 0, 1): quick to leave, long to settle.
    #[default]
    Smooth,
    /// cubic-bezier(0.4, 0, 0.2, 1): speeds up, then slows down.
    EaseInOut,
    /// A spring with a small bounce: the shape of the workspace switch.
    Springy,
    /// Constant speed.
    Linear,
}

/// `animations.curve = "smooth"`.
pub const SMOOTH: CubicBezier = CubicBezier::new(0.2, 0.0, 0.0, 1.0);
/// `animations.curve = "ease-in-out"`.
pub const EASE_IN_OUT: CubicBezier = CubicBezier::new(0.4, 0.0, 0.2, 1.0);

/// `omega * duration` of the springy curve. [`crate::ws_slide`]'s spring
/// (`WS_SLIDE_OMEGA` = 40 per second, slowed by [`SPRING_STRETCH`]) reaches the
/// same product after 500 ms, so a timed springy animation has the shape of a
/// workspace switch from rest.
pub const SPRING_OMEGA_T: f64 = 10.0;

/// Damping ratio of the springy curve and of the workspace switch under it.
/// Below 1 the spring passes its target once and comes back: at 0.68 the
/// first peak is 5.6 % past the target, at about 43 % of the time, and the
/// dip after it is 0.15 %, too small to see.
pub const SPRING_ZETA: f64 = 0.68;

/// How much longer a springy animation runs than one on another curve. The
/// spring covers 90 % of the way in 26 % of its time, where smooth takes 54 %
/// and ease-in-out 63 %, so at the same length it looked twice as fast.
pub const SPRING_STRETCH: f64 = 2.0;

/// How far past the target a spring with [`SPRING_ZETA`] goes when it starts
/// from rest, as a share of the distance: `e^(-pi zeta / sqrt(1 - zeta^2))`.
#[cfg(test)]
pub fn spring_overshoot() -> f64 {
    (-std::f64::consts::PI * SPRING_ZETA / (1.0 - SPRING_ZETA * SPRING_ZETA).sqrt()).exp()
}

impl Curve {
    /// The curve a config value names. Anything else is [`Curve::Smooth`].
    pub fn parse(name: &str) -> Self {
        match name {
            "smooth" => Self::Smooth,
            "ease-in-out" => Self::EaseInOut,
            "springy" => Self::Springy,
            "linear" => Self::Linear,
            _ => Self::Smooth,
        }
    }

    /// The config value for this curve.
    #[cfg(test)]
    pub fn name(self) -> &'static str {
        match self {
            Self::Smooth => "smooth",
            Self::EaseInOut => "ease-in-out",
            Self::Springy => "springy",
            Self::Linear => "linear",
        }
    }

    /// What the length of an animation on this curve is multiplied by.
    pub fn stretch(self) -> f64 {
        if self == Self::Springy {
            SPRING_STRETCH
        } else {
            1.0
        }
    }

    /// How far along the motion is at time fraction `t`. `t` is clamped to
    /// `[0, 1]` (NaN reads as 1, the end), and the result is 0 at 0 and 1 at 1.
    /// [`Curve::Springy`] goes past 1 on the way (up to about 1.056), so use
    /// this only for a position, a size or a scale. An alpha, a blend weight or
    /// a colour mix takes [`Self::ease_unit`].
    pub fn ease(self, t: f64) -> f64 {
        let t = if t.is_nan() { 1.0 } else { t.clamp(0.0, 1.0) };
        match self {
            Self::Smooth => SMOOTH.sample(t),
            Self::EaseInOut => EASE_IN_OUT.sample(t),
            Self::Springy => spring(t),
            Self::Linear => t,
        }
    }

    /// [`Self::ease`] for `f32` callers.
    pub fn ease_f32(self, t: f32) -> f32 {
        self.ease(t as f64) as f32
    }

    /// [`Self::ease`] kept in `[0, 1]`: for an alpha, a blend weight, a
    /// colour mix, or anything else that breaks outside that range.
    pub fn ease_unit(self, t: f64) -> f64 {
        self.ease(t).clamp(0.0, 1.0)
    }
}

/// The step response of a spring from rest with damping ratio
/// [`SPRING_ZETA`], `1 - e^(-z w t) (cos(d t) + z / sqrt(1 - z^2) sin(d t))`
/// with `w` = [`SPRING_OMEGA_T`] and `d = w sqrt(1 - z^2)`, scaled so it ends
/// exactly at 1 when `t` is 1. It rises past 1 once (see [`spring_overshoot`])
/// and settles back. At `t` = 1 the unscaled value is 0.9985, so the scaling
/// moves the curve by at most 0.15 %.
pub fn spring(t: f64) -> f64 {
    let t = if t.is_nan() { 1.0 } else { t.clamp(0.0, 1.0) };
    let z = SPRING_ZETA;
    let w = SPRING_OMEGA_T;
    let root = (1.0 - z * z).sqrt();
    let d = w * root;
    let k = z / root;
    let raw = |t: f64| 1.0 - (-z * w * t).exp() * ((d * t).cos() + k * (d * t).sin());
    raw(t) / raw(1.0)
}

/// A CSS cubic-bezier timing function: the curve from (0, 0) to (1, 1) with
/// control points (x1, y1) and (x2, y2). The x coordinates must lie in `[0, 1]`
/// so x grows with the curve parameter and each time has one answer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CubicBezier {
    ax: f64,
    bx: f64,
    cx: f64,
    ay: f64,
    by: f64,
    cy: f64,
}

impl CubicBezier {
    pub const fn new(x1: f64, y1: f64, x2: f64, y2: f64) -> Self {
        // The polynomial coefficients of B(s) = a s^3 + b s^2 + c s.
        let cx = 3.0 * x1;
        let bx = 3.0 * (x2 - x1) - cx;
        let ax = 1.0 - cx - bx;
        let cy = 3.0 * y1;
        let by = 3.0 * (y2 - y1) - cy;
        let ay = 1.0 - cy - by;
        Self {
            ax,
            bx,
            cx,
            ay,
            by,
            cy,
        }
    }

    fn x(&self, s: f64) -> f64 {
        ((self.ax * s + self.bx) * s + self.cx) * s
    }

    fn y(&self, s: f64) -> f64 {
        ((self.ay * s + self.by) * s + self.cy) * s
    }

    fn dx(&self, s: f64) -> f64 {
        (3.0 * self.ax * s + 2.0 * self.bx) * s + self.cx
    }

    /// The curve parameter whose x is `t`: Newton's method from `s = t`, which
    /// converges in a few steps almost everywhere, then bisection where the
    /// slope is too flat for Newton (near an end with a control point on it).
    fn solve_x(&self, t: f64) -> f64 {
        const EPS: f64 = 1e-9;
        let mut s = t;
        for _ in 0..8 {
            let err = self.x(s) - t;
            if err.abs() < EPS {
                return s;
            }
            let d = self.dx(s);
            if d.abs() < 1e-6 {
                break;
            }
            s -= err / d;
        }
        let (mut lo, mut hi) = (0.0, 1.0);
        s = t;
        for _ in 0..64 {
            let x = self.x(s);
            if (x - t).abs() < EPS {
                break;
            }
            if x < t {
                lo = s;
            } else {
                hi = s;
            }
            s = 0.5 * (lo + hi);
        }
        s
    }

    /// The curve's y at time `t`, `t` clamped to `[0, 1]`.
    pub fn sample(&self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        if t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }
        self.y(self.solve_x(t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With the stretch, springy covers most of the way in about the time the
    /// other curves need, instead of twice as fast.
    #[test]
    fn springy_keeps_the_pace_of_the_other_curves() {
        let t90 = |c: Curve| {
            (0..=1000)
                .map(|i| i as f64 / 1000.0)
                .find(|&t| c.ease(t) >= 0.9)
                .unwrap()
                * c.stretch()
        };
        let (springy, smooth, ease) = (
            t90(Curve::Springy),
            t90(Curve::Smooth),
            t90(Curve::EaseInOut),
        );
        assert!(
            springy > 0.9 * smooth && springy < ease,
            "{springy} {smooth} {ease}"
        );
    }

    const ALL: [Curve; 4] = [
        Curve::Smooth,
        Curve::EaseInOut,
        Curve::Springy,
        Curve::Linear,
    ];

    #[test]
    fn every_curve_starts_at_zero_and_ends_at_one() {
        for c in ALL {
            assert_eq!(c.ease(0.0), 0.0, "{c:?}");
            assert!((c.ease(1.0) - 1.0).abs() < 1e-12, "{c:?}");
            assert_eq!(c.ease(-3.0), 0.0, "{c:?}");
            assert!((c.ease(7.0) - 1.0).abs() < 1e-12, "{c:?}");
            assert!((c.ease(f64::NAN) - 1.0).abs() < 1e-12, "{c:?}");
        }
    }

    #[test]
    fn every_curve_but_springy_is_monotonic_and_in_range() {
        for c in [Curve::Smooth, Curve::EaseInOut, Curve::Linear] {
            let mut last = 0.0;
            for i in 0..=1000 {
                let v = c.ease(i as f64 / 1000.0);
                assert!((0.0..=1.0).contains(&v), "{c:?} at {i}: {v}");
                assert!(v >= last - 1e-12, "{c:?} goes back at {i}");
                last = v;
            }
        }
    }

    /// Springy rises to one peak 5 to 8 % past the target, then settles back
    /// without a second wobble anyone could see, and never goes below 0.
    #[test]
    fn springy_bounces_once() {
        let n = 100_000;
        let vals: Vec<f64> = (0..=n)
            .map(|i| Curve::Springy.ease(i as f64 / n as f64))
            .collect();
        let (peak_i, peak) = vals
            .iter()
            .copied()
            .enumerate()
            .fold((0, f64::MIN), |a, (i, v)| if v > a.1 { (i, v) } else { a });
        let peak_t = peak_i as f64 / n as f64;
        // The peak value, for the record: 1.0558 at t = 0.428.
        assert!((peak - 1.055_8).abs() < 1e-4, "peak {peak} at {peak_t}");
        assert!((1.05..=1.08).contains(&peak), "peak {peak}");
        assert!((0.40..0.46).contains(&peak_t), "peak at {peak_t}");
        // The closed form agrees, less the 0.15 % end scaling.
        assert!((peak - (1.0 + spring_overshoot())).abs() < 2e-3);
        // Up to the peak it only rises.
        for w in vals[..=peak_i].windows(2) {
            assert!(w[1] >= w[0] - 1e-12);
        }
        // After it, it never dips more than 0.2 % below the target.
        let dip = vals[peak_i..].iter().copied().fold(f64::MAX, f64::min);
        assert!(dip > 0.998, "dip {dip}");
        assert!(vals.iter().all(|v| *v >= 0.0));
        // The clamped form stays in range everywhere.
        for i in 0..=1000 {
            let v = Curve::Springy.ease_unit(i as f64 / 1000.0);
            assert!((0.0..=1.0).contains(&v), "{i}: {v}");
        }
        assert_eq!(Curve::Springy.ease_unit(peak_t), 1.0);
    }

    #[test]
    fn the_bezier_solver_finds_x() {
        for b in [
            SMOOTH,
            EASE_IN_OUT,
            CubicBezier::new(0.0, 0.0, 1.0, 1.0),
            CubicBezier::new(1.0, 0.0, 0.0, 1.0),
        ] {
            for i in 1..1000 {
                let t = i as f64 / 1000.0;
                let s = b.solve_x(t);
                assert!((b.x(s) - t).abs() < 1e-7, "{b:?} at {t}");
            }
        }
    }

    #[test]
    fn known_points() {
        // cubic-bezier(0, 0, 1, 1) is the straight line.
        let line = CubicBezier::new(0.0, 0.0, 1.0, 1.0);
        for t in [0.1, 0.25, 0.5, 0.9] {
            assert!((line.sample(t) - t).abs() < 1e-9);
        }
        // A curve symmetric about its middle passes through (0.5, 0.5).
        assert!((CubicBezier::new(0.42, 0.0, 0.58, 1.0).sample(0.5) - 0.5).abs() < 1e-9);
        // CSS "ease", cubic-bezier(0.25, 0.1, 0.25, 1), at 0.5 is 0.8024033877399112
        // (the value browsers compute).
        assert!(
            (CubicBezier::new(0.25, 0.1, 0.25, 1.0).sample(0.5) - 0.802_403_387_7).abs() < 1e-6
        );
        // Smooth is past halfway at a quarter of the time and ease-in-out is
        // still slow there.
        assert!(Curve::Smooth.ease(0.25) > 0.55);
        assert!(Curve::EaseInOut.ease(0.25) < 0.3);
        // The spring at half time, written out with zeta 0.68 and w t = 5.
        let (z, root) = (0.68f64, (1.0 - 0.68f64 * 0.68).sqrt());
        let raw =
            |wt: f64| 1.0 - (-z * wt).exp() * ((root * wt).cos() + z / root * (root * wt).sin());
        assert!((Curve::Springy.ease(0.5) - raw(5.0) / raw(10.0)).abs() < 1e-12);
        // Past the target at half time: the bounce is under way.
        assert!(Curve::Springy.ease(0.5) > 1.0);
        assert_eq!(Curve::Linear.ease(0.3), 0.3);
    }

    #[test]
    fn names_round_trip_and_unknown_is_smooth() {
        for c in ALL {
            assert_eq!(Curve::parse(c.name()), c);
        }
        assert_eq!(Curve::parse(""), Curve::Smooth);
        assert_eq!(Curve::parse("bouncy"), Curve::Smooth);
        assert_eq!(Curve::parse("Linear"), Curve::Smooth);
    }

    /// The values the GJS copy (desktop/workspace-theme/easing.js) must give too; its node
    /// test reads the same file.
    #[test]
    fn matches_the_shared_fixture() {
        let doc: serde_json::Value = serde_json::from_str(include_str!(
            "../../workspace-theme/tests/easing-fixture.json"
        ))
        .unwrap();
        let cases = doc["cases"].as_array().unwrap();
        assert!(cases.len() >= 40);
        for case in cases {
            let c = Curve::parse(case["curve"].as_str().unwrap());
            assert_eq!(c.name(), case["curve"].as_str().unwrap());
            let t = case["t"].as_f64().unwrap();
            let want = case["value"].as_f64().unwrap();
            let got = c.ease(t);
            assert!((got - want).abs() < 1e-9, "{c:?} at {t}: {got} vs {want}");
        }
    }

    /// A frame's worth of calls stays far below a frame: the curve is cheap
    /// enough to call per window.
    #[test]
    fn cheap_enough_per_window() {
        let start = std::time::Instant::now();
        let mut sum = 0.0;
        for i in 0..10_000 {
            for c in ALL {
                sum += c.ease(i as f64 / 10_000.0);
            }
        }
        assert!(sum > 0.0);
        let limit = std::time::Duration::from_millis(if cfg!(debug_assertions) { 200 } else { 20 });
        assert!(start.elapsed() < limit, "{:?}", start.elapsed());
    }
}
