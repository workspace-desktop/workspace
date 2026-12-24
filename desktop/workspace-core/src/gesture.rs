//! Touchpad swipe recognition for the shell's own gestures.
//!
//! A 3 or 4 finger swipe either walks the workspace row (horizontal) or steps
//! through the overview stages (vertical). This module decides which axis a
//! swipe is on, turns finger travel into a position along that axis, measures
//! the release velocity, and picks the stop to settle on. It holds no compositor
//! state, so the tests drive it with synthetic deltas and timestamps.
//! [`crate::gesture_input`] feeds it from libinput and applies the result.
//!
//! Positions are in "steps": one step is one workspace width along the row, or
//! one overview stage (desktop to window picker, picker to app grid). Every
//! piece here is fixed-size, so a gesture update allocates nothing.

/// Finger travel, in libinput's unaccelerated touchpad units, that moves the
/// picture by one step. libinput normalises touchpad deltas to a 1000 dpi
/// device, so one unit is 1/1000 inch and 400 units are about 10 mm. That is
/// the distance GNOME Shell uses for a workspace swipe (`TOUCHPAD_BASE_WIDTH`
/// in swipeTracker.js), so people coming from GNOME get the same feel. The
/// picture moves in direct proportion to the fingers with no acceleration
/// curve, which is what makes it track 1:1: half a step of travel always shows
/// exactly half the next workspace. The same distance is used for both axes so
/// one number tunes the whole feature.
pub const UNITS_PER_STEP: f64 = 400.0;

/// Travel, in the same units, after which a swipe picks its axis. About 0.4 mm:
/// enough that the first jitter of the fingers landing does not decide it,
/// short enough that the picture starts following within the first frame or
/// two of motion. GNOME waits for 16 units too (`DRAG_THRESHOLD_DISTANCE`).
pub const AXIS_LOCK_UNITS: f64 = 16.0;

/// Update events after which a swipe picks its axis even if it has not yet
/// travelled [`AXIS_LOCK_UNITS`]: a slow start still locks within a few events.
pub const AXIS_LOCK_EVENTS: u32 = 4;

/// Release speed, in steps per second, from which a swipe counts as a flick
/// and lands on the next stop in the direction it was moving, however short it
/// was. With [`UNITS_PER_STEP`] this is about 20 mm/s of finger speed: a swipe
/// still moving when the fingers lift goes on, one that stopped first does not.
pub const FLICK_SPEED: f64 = 2.0;

/// How far back, in microseconds, the release velocity looks. Samples older
/// than this describe motion the fingers have already stopped making.
pub const VELOCITY_WINDOW_US: u64 = 100_000;

/// Samples kept for the release velocity. libinput sends touchpad gestures at
/// the sensor rate (about 60 to 140 Hz), so 16 samples cover the window.
const HISTORY: usize = 16;

/// The axis a swipe moves along once locked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Horizontal,
    Vertical,
}

/// Decides a swipe's axis from its first few updates, then stays on it.
#[derive(Clone, Copy, Debug, Default)]
pub struct AxisLock {
    sum_x: f64,
    sum_y: f64,
    events: u32,
    axis: Option<Axis>,
}

impl AxisLock {
    /// Feed one update. Before the lock it returns `None` and keeps the travel.
    /// On the update that locks it returns the axis with all travel so far along
    /// it, so the picture does not lose the first millimetres. After that it
    /// returns the axis with this update's travel along it.
    pub fn feed(&mut self, dx: f64, dy: f64) -> Option<(Axis, f64)> {
        let (dx, dy) = (finite(dx), finite(dy));
        if let Some(axis) = self.axis {
            return Some((axis, along(axis, dx, dy)));
        }
        self.sum_x += dx;
        self.sum_y += dy;
        self.events = self.events.saturating_add(1);
        let travel = self.sum_x.abs().max(self.sum_y.abs());
        if travel < AXIS_LOCK_UNITS && (self.events < AXIS_LOCK_EVENTS || travel == 0.0) {
            return None;
        }
        let axis = if self.sum_x.abs() >= self.sum_y.abs() {
            Axis::Horizontal
        } else {
            Axis::Vertical
        };
        self.axis = Some(axis);
        Some((axis, along(axis, self.sum_x, self.sum_y)))
    }

    #[cfg(test)]
    pub fn axis(&self) -> Option<Axis> {
        self.axis
    }
}

fn along(axis: Axis, dx: f64, dy: f64) -> f64 {
    match axis {
        Axis::Horizontal => dx,
        Axis::Vertical => dy,
    }
}

fn finite(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

/// A position along one axis, in steps, bounded to `[lo, hi]`, with the recent
/// history needed for the release velocity.
#[derive(Clone, Copy, Debug)]
pub struct Track {
    pos: f64,
    lo: f64,
    hi: f64,
    /// Ring of (time in microseconds, position), `len` of them valid, the newest
    /// at `head`.
    ring: [(u64, f64); HISTORY],
    len: usize,
    head: usize,
}

impl Track {
    /// A track at `pos` that can move within `[lo, hi]`, starting at time `t_us`.
    /// A `pos` outside the bounds widens them to include it, so starting never
    /// moves the picture.
    pub fn new(pos: f64, lo: f64, hi: f64, t_us: u64) -> Self {
        let pos = finite(pos);
        let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        let mut t = Self {
            pos,
            lo: lo.min(pos),
            hi: hi.max(pos),
            ring: [(0, 0.0); HISTORY],
            len: 0,
            head: 0,
        };
        t.push(t_us);
        t
    }

    fn push(&mut self, t_us: u64) {
        self.head = (self.head + 1) % HISTORY;
        self.ring[self.head] = (t_us, self.pos);
        self.len = (self.len + 1).min(HISTORY);
    }

    /// Move by `steps` at time `t_us`, stopping at the bounds.
    pub fn move_by(&mut self, steps: f64, t_us: u64) {
        self.pos = (self.pos + finite(steps)).clamp(self.lo, self.hi);
        self.push(t_us);
    }

    pub fn pos(&self) -> f64 {
        self.pos
    }

    #[cfg(test)]
    pub fn bounds(&self) -> (f64, f64) {
        (self.lo, self.hi)
    }

    /// Speed in steps per second at time `t_us` (the release), from the samples
    /// in the last [`VELOCITY_WINDOW_US`] that move the way the fingers last
    /// moved. Fingers that rested before lifting leave no recent motion and read
    /// as zero, and a swipe that turned back reads only its motion since the
    /// turn, so the release goes the way the fingers went last.
    pub fn velocity(&self, t_us: u64) -> f64 {
        let newest = self.ring[self.head];
        if t_us.saturating_sub(newest.0) > VELOCITY_WINDOW_US {
            return 0.0;
        }
        let mut oldest = newest;
        // The sign of the latest motion, once a sample shows one.
        let mut dir = 0.0;
        for i in 1..self.len {
            let s = self.ring[(self.head + HISTORY - i) % HISTORY];
            if t_us.saturating_sub(s.0) > VELOCITY_WINDOW_US || s.0 > oldest.0 {
                break;
            }
            let step = oldest.1 - s.1;
            if step != 0.0 {
                if dir == 0.0 {
                    dir = step.signum();
                } else if step.signum() != dir {
                    break;
                }
            }
            oldest = s;
        }
        let dt = newest.0.saturating_sub(oldest.0) as f64 / 1e6;
        if dt < 1e-3 {
            return 0.0;
        }
        let v = (newest.1 - oldest.1) / dt;
        if v.is_finite() {
            v
        } else {
            0.0
        }
    }

    /// The whole step to settle on after a release at `t_us`: the next one in
    /// the direction of a flick, otherwise the nearest (past half a step goes
    /// on, short of it springs back). Always within the bounds.
    pub fn settle_target(&self, t_us: u64) -> f64 {
        let v = self.velocity(t_us);
        let p = self.pos;
        let target = if v >= FLICK_SPEED {
            (p + 1e-6).floor() + 1.0
        } else if v <= -FLICK_SPEED {
            (p - 1e-6).ceil() - 1.0
        } else {
            p.round()
        };
        // Bounds can be fractional only when a track started between stops; the
        // nearest whole stop inside them is the furthest one can go.
        target.clamp(self.lo.ceil(), self.hi.floor().max(self.lo.ceil()))
    }
}

/// How long an ease-out-quad settle over `distance` steps should take so it
/// starts at the release speed `speed_toward` (steps per second, positive when
/// moving toward the target). `full` is the motion's normal length for the same
/// distance. The ease starts at `2 * distance / duration`, so matching the speed
/// gives `2 * distance / speed`. A slow or backward release takes the normal
/// length; a hard flick never goes below a quarter of it, so the end of the
/// motion stays visible.
pub fn ease_duration(
    distance: f64,
    speed_toward: f64,
    full: std::time::Duration,
) -> std::time::Duration {
    let d = finite(distance).abs();
    if d < 1e-6 || full.is_zero() {
        return std::time::Duration::ZERO;
    }
    let full_s = full.as_secs_f64();
    let matched = if speed_toward > 1e-6 && speed_toward.is_finite() {
        2.0 * d / speed_toward
    } else {
        full_s
    };
    std::time::Duration::from_secs_f64(matched.clamp(full_s * 0.25, full_s))
}

/// The overview stage weights (desktop, window picker, app grid) for a
/// continuous stage position `s` in `[0, 2]`: 0.5 is half way into the picker,
/// 1.5 half way from the picker to the app grid.
pub fn stage_weights(s: f64) -> [f32; 3] {
    let s = finite(s).clamp(0.0, 2.0) as f32;
    if s <= 1.0 {
        [1.0 - s, s, 0.0]
    } else {
        [0.0, 2.0 - s, s - 1.0]
    }
}

/// Whether `w` lies on the path [`stage_weights`] draws: desktop to picker, or
/// picker to app grid. A direct motion between the desktop and the app grid
/// leaves it (both ends weigh in at once), and [`stage_position`] of such
/// weights names a picture that is not the one on screen.
pub fn on_stage_path(w: [f32; 3]) -> bool {
    w[0].min(w[2]) < 1e-3
}

/// The continuous stage position for a set of weights, the inverse of
/// [`stage_weights`] for weights on that path.
pub fn stage_position(w: [f32; 3]) -> f64 {
    (w[1] as f64 + 2.0 * w[2] as f64).clamp(0.0, 2.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const MS: u64 = 1000;

    #[test]
    fn axis_locks_on_the_dominant_direction() {
        let mut l = AxisLock::default();
        assert_eq!(l.feed(3.0, 1.0), None);
        assert_eq!(l.feed(6.0, -2.0), None);
        // 18 units across beats 1 up: horizontal, with all the travel so far.
        assert_eq!(l.feed(9.0, 0.0), Some((Axis::Horizontal, 18.0)));
        // Locked: a later vertical burst stays on the horizontal axis.
        assert_eq!(l.feed(1.0, 50.0), Some((Axis::Horizontal, 1.0)));
        assert_eq!(l.axis(), Some(Axis::Horizontal));

        let mut l = AxisLock::default();
        assert_eq!(l.feed(-2.0, -20.0), Some((Axis::Vertical, -20.0)));
    }

    #[test]
    fn slow_start_locks_after_a_few_events() {
        let mut l = AxisLock::default();
        for _ in 0..AXIS_LOCK_EVENTS - 1 {
            assert_eq!(l.feed(0.0, 1.0), None);
        }
        assert_eq!(
            l.feed(0.0, 1.0),
            Some((Axis::Vertical, AXIS_LOCK_EVENTS as f64))
        );
        // No travel at all never locks, so a resting hand picks nothing.
        let mut l = AxisLock::default();
        for _ in 0..20 {
            assert_eq!(l.feed(0.0, 0.0), None);
        }
        // Garbage deltas count as no travel.
        assert_eq!(l.feed(f64::NAN, f64::INFINITY), None);
    }

    #[test]
    fn position_follows_the_fingers_linearly() {
        let mut t = Track::new(1.0, 0.0, 3.0, 0);
        for i in 1..=10 {
            t.move_by(0.05, i * 8 * MS);
            assert!((t.pos() - (1.0 + 0.05 * i as f64)).abs() < 1e-12);
        }
        // Bounded: it cannot pass the last workspace.
        t.move_by(10.0, 90 * MS);
        assert_eq!(t.pos(), 3.0);
        t.move_by(-10.0, 100 * MS);
        assert_eq!(t.pos(), 0.0);
        t.move_by(f64::NAN, 110 * MS);
        assert_eq!(t.pos(), 0.0);
    }

    #[test]
    fn start_outside_bounds_widens_them() {
        let t = Track::new(1.4, 1.0, 2.0, 0);
        assert_eq!(t.bounds(), (1.0, 2.0));
        let t = Track::new(0.4, 1.0, 2.0, 0);
        assert_eq!(t.bounds(), (0.4, 2.0));
        let t = Track::new(1.0, 2.0, 0.0, 0);
        assert_eq!(t.bounds(), (0.0, 2.0));
    }

    #[test]
    fn velocity_reads_recent_motion_only() {
        let mut t = Track::new(0.0, 0.0, 5.0, 0);
        // 0.1 steps every 10 ms: 10 steps per second.
        for i in 1..=10u64 {
            t.move_by(0.1, i * 10 * MS);
        }
        let v = t.velocity(100 * MS);
        assert!((v - 10.0).abs() < 1e-6, "{v}");
        // The fingers rest 200 ms before lifting: no velocity.
        assert_eq!(t.velocity(300 * MS), 0.0);
        // A single sample: no velocity either.
        assert_eq!(Track::new(0.0, 0.0, 1.0, 0).velocity(0), 0.0);
    }

    #[test]
    fn velocity_survives_a_full_ring() {
        let mut t = Track::new(0.0, 0.0, 100.0, 0);
        for i in 1..=200u64 {
            t.move_by(0.01, i * 4 * MS);
        }
        let v = t.velocity(800 * MS);
        assert!((v - 2.5).abs() < 1e-6, "{v}");
    }

    #[test]
    fn settle_rounds_when_slow() {
        let mut t = Track::new(1.0, 0.0, 3.0, 0);
        t.move_by(0.4, 50 * MS);
        // Rested before lifting: back to where it started.
        assert_eq!(t.settle_target(400 * MS), 1.0);
        t.move_by(0.2, 450 * MS);
        assert_eq!(t.settle_target(900 * MS), 2.0);
    }

    #[test]
    fn flick_goes_on_however_short() {
        let mut t = Track::new(1.0, 0.0, 3.0, 0);
        t.move_by(0.05, 10 * MS);
        t.move_by(0.05, 20 * MS);
        t.move_by(0.05, 30 * MS);
        assert!(t.velocity(30 * MS) > FLICK_SPEED);
        assert_eq!(t.settle_target(30 * MS), 2.0);
        // Same, the other way.
        let mut t = Track::new(1.0, 0.0, 3.0, 0);
        for i in 1..=3 {
            t.move_by(-0.05, i * 10 * MS);
        }
        assert_eq!(t.settle_target(30 * MS), 0.0);
    }

    #[test]
    fn flick_back_after_passing_half_returns() {
        let mut t = Track::new(1.0, 0.0, 3.0, 0);
        t.move_by(0.7, 100 * MS);
        for i in 1..=3 {
            t.move_by(-0.05, (100 + i * 10) * MS);
        }
        assert!((t.pos() - 1.55).abs() < 1e-9);
        assert_eq!(t.settle_target(130 * MS), 1.0);
    }

    #[test]
    fn a_swipe_that_turns_back_releases_the_way_it_went_last() {
        // 0.7 steps forward at 10 steps per second, then back at 5 steps per
        // second, all inside the velocity window. Over the whole window that is
        // still +5.5 steps per second, a forward flick.
        let mut t = Track::new(1.0, 0.0, 3.0, 0);
        for i in 1..=7 {
            t.move_by(0.1, i * 10 * MS);
        }
        for i in 8..=10 {
            t.move_by(-0.05, i * 10 * MS);
        }
        assert!((t.pos() - 1.55).abs() < 1e-9);
        let v = t.velocity(100 * MS);
        assert!((v + 5.0).abs() < 1e-6, "{v}");
        assert_eq!(t.settle_target(100 * MS), 1.0);
        // A pause at a bound (no motion) does not count as a turn.
        let mut t = Track::new(0.0, 0.0, 1.0, 0);
        for i in 1..=5 {
            t.move_by(0.25, i * 10 * MS);
        }
        assert_eq!(t.pos(), 1.0);
        assert!(t.velocity(50 * MS) > FLICK_SPEED);
    }

    #[test]
    fn flick_at_a_bound_stays_inside() {
        // The spare workspace is the last one: a flick past it lands on it.
        let mut t = Track::new(2.0, 0.0, 2.0, 0);
        for i in 1..=3 {
            t.move_by(0.1, i * 10 * MS);
        }
        assert_eq!(t.pos(), 2.0);
        assert_eq!(t.settle_target(30 * MS), 2.0);
        let mut t = Track::new(0.0, 0.0, 2.0, 0);
        for i in 1..=3 {
            t.move_by(-0.1, i * 10 * MS);
        }
        assert_eq!(t.settle_target(30 * MS), 0.0);
    }

    #[test]
    fn fractional_bounds_settle_on_whole_stops() {
        // An overview gesture that started mid-animation at 0.4 heading up to 2.
        let mut t = Track::new(0.4, 1.0, 2.0, 0);
        t.move_by(-0.3, 100 * MS);
        assert!((t.pos() - 0.4).abs() < 1e-9, "clamped to the widened bound");
        assert_eq!(t.settle_target(500 * MS), 1.0);
    }

    #[test]
    fn whole_swipe_in_libinput_units() {
        // A swipe of 1.5 * UNITS_PER_STEP to the left, read as content following
        // the fingers: the row moves 1.5 workspaces toward higher indexes.
        let mut l = AxisLock::default();
        let mut t: Option<Track> = None;
        let mut at = 0u64;
        for _ in 0..60 {
            at += 10 * MS;
            if let Some((axis, d)) = l.feed(-UNITS_PER_STEP * 1.5 / 60.0, 0.3) {
                assert_eq!(axis, Axis::Horizontal);
                let tr = t.get_or_insert_with(|| Track::new(0.0, 0.0, 4.0, at));
                tr.move_by(-d / UNITS_PER_STEP, at);
            }
        }
        let t = t.unwrap();
        assert!((t.pos() - 1.5).abs() < 1e-9, "{}", t.pos());
        // Still moving at 1.5 steps per 0.6 s = 2.5 steps/s when lifted: a flick.
        assert_eq!(t.settle_target(at), 2.0);
    }

    #[test]
    fn ease_duration_matches_release_speed() {
        let full = Duration::from_millis(400);
        // 0.5 steps left at 4 steps per second: the ease starts at 2 * 0.5 / T.
        let d = ease_duration(0.5, 4.0, full);
        assert!((d.as_secs_f64() - 0.25).abs() < 1e-9, "{d:?}");
        // Slow or backward: normal length.
        assert_eq!(ease_duration(0.5, 0.1, full), full);
        assert_eq!(ease_duration(0.5, -3.0, full), full);
        // Very hard flick: not below a quarter.
        assert_eq!(ease_duration(0.5, 1000.0, full), full / 4);
        assert_eq!(ease_duration(0.0, 3.0, full), Duration::ZERO);
        assert_eq!(ease_duration(0.5, f64::NAN, full), full);
    }

    #[test]
    fn stage_weights_round_trip() {
        assert_eq!(stage_weights(0.0), [1.0, 0.0, 0.0]);
        assert_eq!(stage_weights(1.0), [0.0, 1.0, 0.0]);
        assert_eq!(stage_weights(2.0), [0.0, 0.0, 1.0]);
        let w = stage_weights(0.25);
        assert!((w.iter().sum::<f32>() - 1.0).abs() < 1e-6);
        for s in [0.0, 0.3, 1.0, 1.7, 2.0] {
            assert!((stage_position(stage_weights(s)) - s).abs() < 1e-6);
        }
        assert_eq!(stage_weights(f64::NAN), [1.0, 0.0, 0.0]);
        assert_eq!(stage_weights(5.0), [0.0, 0.0, 1.0]);
    }

    #[test]
    fn a_direct_desktop_to_grid_motion_is_off_the_path() {
        for s in [0.0, 0.3, 1.0, 1.7, 2.0] {
            assert!(on_stage_path(stage_weights(s)));
        }
        // Half way through double Super (desktop straight to the app grid): its
        // stage position reads as the picker, which is not on screen.
        let mid = [0.5, 0.0, 0.5];
        assert!(!on_stage_path(mid));
        assert_eq!(stage_position(mid), 1.0);
        assert!(!on_stage_path([0.2, 0.1, 0.7]));
    }
}
