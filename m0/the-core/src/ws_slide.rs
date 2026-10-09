//! The workspace-switch slide: a critically damped spring that moves a continuous
//! position along the row of workspaces.
//!
//! The position is measured in workspace widths. Slot 2.0 means workspace 2 fills
//! the screen; 1.4 means workspace 1 sits 0.4 screens to the left and workspace 2
//! fills the remaining 0.6 on the right. A switch only moves the spring's target, so
//! a second press while the first is still in flight carries on from the current
//! position and velocity, and a burst of presses glides across every workspace in
//! between instead of restarting from the last one.
//!
//! Everything here is pure (no compositor state) so the tests can drive it with
//! synthetic clocks. [`crate::workspace`] arms it and [`crate::overview::slide_elements`]
//! draws it.

use std::time::Instant;

/// Spring stiffness as the angular frequency of a critically damped spring, in
/// radians per second. A one-workspace step from rest closes to within
/// [`POS_EPS`] (about one pixel on a 1920 px screen) at `omega * t = 10`, so 40
/// settles in 250 ms. Half the distance is covered after 42 ms and 90 % after
/// 97 ms, close to the 220 ms ease-out-cubic slide this replaced.
pub const WS_SLIDE_OMEGA: f64 = 40.0;

/// Distance to the target, in workspace widths, below which the slide snaps.
pub const POS_EPS: f64 = 5e-4;

/// Speed, in workspace widths per second, below which the slide may snap.
pub const VEL_EPS: f64 = 0.02;

/// The production stiffness: [`WS_SLIDE_OMEGA`] slowed by `THESHELL_ANIMATION_SCALE`
/// like every other animation (scale 10 makes the slide ten times slower).
pub fn slide_omega() -> f64 {
    WS_SLIDE_OMEGA / crate::scene::animation_scale()
}

/// A critically damped spring on one axis, solved in closed form.
///
/// `x(t) = target + (c1 + c2 t) e^(-omega t)` with `c1 = x0 - target` and
/// `c2 = v0 + omega c1`. Sampling reads the solution at a wall-clock instant and
/// changes nothing, so the result is the same for any frame rate and any number of
/// frames in between.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    start: f64,
    vel: f64,
    target: f64,
    since: Instant,
    omega: f64,
}

impl Spring {
    /// A spring at `pos` moving at `vel`, heading for `target` from `now` on.
    ///
    /// A critically damped spring overshoots only when it already moves toward the
    /// target faster than `omega` times the remaining distance (then `c2` has the
    /// opposite sign of `c1`). That happens when a retarget picks a workspace nearer
    /// than the one the slide was heading for. The velocity is capped to the largest
    /// one that still arrives without passing the target; position stays continuous.
    pub fn new(pos: f64, vel: f64, target: f64, now: Instant, omega: f64) -> Self {
        let omega = if omega.is_finite() { omega.max(1e-3) } else { WS_SLIDE_OMEGA };
        let pos = if pos.is_finite() { pos } else { target };
        let mut vel = if vel.is_finite() { vel } else { 0.0 };
        let c1 = pos - target;
        if c1 == 0.0 {
            vel = 0.0;
        } else if (vel + omega * c1) * c1 < 0.0 {
            vel = -omega * c1;
        }
        Self { start: pos, vel, target, since: now, omega }
    }

    /// Position and velocity at `now`. Instants before the start read as the start.
    pub fn sample(&self, now: Instant) -> (f64, f64) {
        let t = now.saturating_duration_since(self.since).as_secs_f64();
        let c1 = self.start - self.target;
        let c2 = self.vel + self.omega * c1;
        let decay = (-self.omega * t).exp();
        let x = self.target + (c1 + c2 * t) * decay;
        let v = (c2 - self.omega * (c1 + c2 * t)) * decay;
        (x, v)
    }

    /// True once the spring is close enough and slow enough to snap onto the
    /// target. A non-finite state counts as settled, so it can never animate forever.
    pub fn settled(&self, now: Instant) -> bool {
        let (x, v) = self.sample(now);
        if !(x.is_finite() && v.is_finite()) {
            return true;
        }
        (x - self.target).abs() < POS_EPS && v.abs() < VEL_EPS
    }

    pub fn target(&self) -> f64 {
        self.target
    }
}

/// An in-flight workspace switch. Purely visual: input, focus and the bus see the
/// switch at once, this only decides how the next quarter second is painted.
pub struct WsSlide {
    /// Stable ids of the workspaces along the row the position is measured on.
    /// Workspaces that collapsed while the slide was running stay in the row as
    /// gaps (their id no longer resolves, so nothing is drawn there), so the
    /// neighbours keep their screen positions instead of jumping one slot.
    row: Vec<u64>,
    spring: Spring,
    /// When set, only this output slides. Under `layout.workspacesOnlyOnPrimary` a
    /// switch changes the primary's window set and nothing else, so animating the
    /// other screens shows motion that corresponds to no change. `None` means every
    /// output slides, which is right when every output changed.
    pub only_output: Option<String>,
}

impl WsSlide {
    /// A slide from rest on workspace `from` toward `to`, both stable ids in `row`.
    /// `None` when either id is missing or they are the same workspace.
    pub fn start(
        row: Vec<u64>,
        from: u64,
        to: u64,
        now: Instant,
        omega: f64,
        only_output: Option<String>,
    ) -> Option<Self> {
        let a = row.iter().position(|&id| id == from)?;
        let b = row.iter().position(|&id| id == to)?;
        if a == b {
            return None;
        }
        Some(Self {
            spring: Spring::new(a as f64, 0.0, b as f64, now, omega),
            row,
            only_output,
        })
    }

    /// Head for `to` from wherever the slide is at `now`, keeping its position and
    /// velocity. `current` is the workspace row as it is now.
    ///
    /// The row may have changed since the slide last looked: a workspace collapsed,
    /// or one was inserted (a fullscreened window gets its own next to the active
    /// one). The position is remapped through the tile on the low side of the
    /// screen, and [`merge_row`] keeps that tile's on-screen neighbour next to it,
    /// so the picture is the same before and after the retarget. Returns false
    /// only when `to` is not in `current`; the caller then starts a fresh slide.
    pub fn retarget(
        &mut self,
        current: &[u64],
        to: u64,
        now: Instant,
        omega: f64,
        only_output: Option<String>,
    ) -> bool {
        if self.row.is_empty() {
            return false;
        }
        let (x, v) = self.sample(now);
        let lo = x.floor().clamp(0.0, (self.row.len() - 1) as f64);
        let low_id = self.row[lo as usize];
        // The next tile is on screen too unless the slide sits exactly on `low_id`.
        let pair_visible = x - lo > 1e-9 && (lo as usize + 1) < self.row.len();
        let row = merge_row(&self.row, current, pair_visible.then_some(low_id));
        let (Some(new_lo), Some(to_slot)) = (
            row.iter().position(|&id| id == low_id),
            row.iter().position(|&id| id == to),
        ) else {
            return false;
        };
        let x = x + new_lo as f64 - lo;
        self.spring = Spring::new(x, v, to_slot as f64, now, omega);
        self.row = row;
        self.only_output = only_output;
        true
    }

    /// Position (in row slots) and velocity at `now`; exactly the target once settled.
    pub fn sample(&self, now: Instant) -> (f64, f64) {
        if self.spring.settled(now) {
            (self.spring.target(), 0.0)
        } else {
            self.spring.sample(now)
        }
    }

    pub fn settled(&self, now: Instant) -> bool {
        self.spring.settled(now)
    }

    /// Whether the compositor should drop the slide before painting at `now`: it
    /// has come to rest, or the overview is up. The overview never draws the
    /// slide, so keeping it would only keep frames coming at full rate (for
    /// seconds under `THESHELL_ANIMATION_SCALE`) and uncover a stale slide when
    /// the overview closes.
    pub fn should_clear(&self, now: Instant, overview_showing: bool) -> bool {
        overview_showing || self.settled(now)
    }

    /// The workspaces on screen at `now`: (stable id, offset in screen widths along
    /// the slide axis), at most two. Offset 0 fills the screen, +0.3 is shifted
    /// toward the higher-index side by 30 % of the screen. The id may name a
    /// workspace that no longer exists; the renderer draws nothing for it.
    pub fn visible(&self, now: Instant) -> Vec<(u64, f64)> {
        let (p, _) = self.sample(now);
        let lo = p.floor();
        let mut out = Vec::with_capacity(2);
        for slot in [lo, lo + 1.0] {
            let off = slot - p;
            if off.abs() >= 1.0 || slot < 0.0 {
                continue;
            }
            if let Some(&id) = self.row.get(slot as usize) {
                out.push((id, off));
            }
        }
        out
    }
}

/// Arm or retarget the slide for a switch from workspace `from` to `to`.
///
/// `animate` false (reduced animations, or the overview is up) clears any slide,
/// so the switch shows at once. Otherwise an existing slide retargets, and a fresh
/// one starts from rest on `from` when there is none.
#[allow(clippy::too_many_arguments)]
pub fn arm(
    slide: &mut Option<WsSlide>,
    animate: bool,
    row: Vec<u64>,
    from: u64,
    to: u64,
    now: Instant,
    omega: f64,
    only_output: Option<String>,
) {
    if !animate {
        *slide = None;
        return;
    }
    if let Some(s) = slide.as_mut() {
        if s.retarget(&row, to, now, omega, only_output.clone()) {
            return;
        }
    }
    *slide = WsSlide::start(row, from, to, now, omega, only_output);
}

/// The slide's row brought up to date with `current`, the workspace ids as they are now.
///
/// Every id already in the slide's row keeps its slot order, including workspaces
/// that have collapsed since (they stay as empty gaps until the slide ends). An id
/// new to the slide goes in right after the id before it in `current`. The one
/// exception is `keep_pair`: when the slide shows that workspace and the one after
/// it side by side, a new id is never put between them, but after the second, so
/// half of the screen cannot swap to a different workspace in one frame.
fn merge_row(old: &[u64], current: &[u64], keep_pair: Option<u64>) -> Vec<u64> {
    let mut out = old.to_vec();
    let mut prev: Option<u64> = None;
    for &id in current {
        if !out.contains(&id) {
            let mut at = prev
                .and_then(|p| out.iter().position(|&x| x == p))
                .map_or(0, |i| i + 1);
            if at > 0 && Some(out[at - 1]) == keep_pair && at < out.len() {
                at += 1;
            }
            out.insert(at, id);
        }
        prev = Some(id);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const W: f64 = WS_SLIDE_OMEGA;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn step_is_monotonic_and_never_overshoots() {
        let t0 = Instant::now();
        let s = Spring::new(0.0, 0.0, 1.0, t0, W);
        let mut last = 0.0;
        for i in 0..=600 {
            let (x, v) = s.sample(t0 + Duration::from_micros(i * 500));
            assert!(x >= last - 1e-12, "moved backwards at {i}: {x} < {last}");
            assert!(x <= 1.0 + 1e-12, "overshot at {i}: {x}");
            assert!(v >= -1e-12);
            last = x;
        }
    }

    #[test]
    fn one_step_settles_in_about_250_ms() {
        let t0 = Instant::now();
        let s = Spring::new(0.0, 0.0, 1.0, t0, W);
        assert!(!s.settled(t0 + ms(200)));
        assert!(!s.settled(t0 + ms(230)));
        assert!(s.settled(t0 + ms(260)));
        // Half way after about 42 ms, like the old ease-out slide.
        let (x, _) = s.sample(t0 + ms(42));
        assert!((x - 0.5).abs() < 0.02, "{x}");
    }

    #[test]
    fn retarget_keeps_position_and_velocity() {
        let t0 = Instant::now();
        let a = Spring::new(0.0, 0.0, 1.0, t0, W);
        let at = t0 + ms(60);
        let (x, v) = a.sample(at);
        let b = Spring::new(x, v, 2.0, at, W);
        let (x2, v2) = b.sample(at);
        assert!((x - x2).abs() < 1e-12);
        assert!((v - v2).abs() < 1e-9);
        // And it keeps going the same way without stalling.
        let (x3, _) = b.sample(at + ms(5));
        assert!(x3 > x2);
    }

    #[test]
    fn reversal_does_not_pass_the_new_target() {
        let t0 = Instant::now();
        let a = Spring::new(0.0, 0.0, 1.0, t0, W);
        let at = t0 + ms(40);
        let (x, v) = a.sample(at);
        let b = Spring::new(x, v, 0.0, at, W);
        let mut peak = x;
        for i in 0..400 {
            let (y, _) = b.sample(at + ms(i));
            assert!(y >= -1e-12, "passed the target: {y}");
            peak = peak.max(y);
        }
        // It coasts on a little before turning, as momentum should.
        assert!(peak > x);
        assert!(b.settled(at + ms(400)));
    }

    #[test]
    fn nearer_target_caps_velocity_instead_of_overshooting() {
        let t0 = Instant::now();
        let a = Spring::new(0.0, 0.0, 3.0, t0, W);
        let at = t0 + ms(30);
        let (x, v) = a.sample(at);
        assert!(x < 2.0 && v > W * (2.0 - x), "test needs a fast approach");
        let b = Spring::new(x, v, 2.0, at, W);
        for i in 0..400 {
            let (y, _) = b.sample(at + ms(i));
            assert!(y <= 2.0 + 1e-12, "overshot: {y}");
        }
    }

    #[test]
    fn frame_interval_does_not_change_the_motion() {
        // Two renderers, one at 250 Hz, one at 30 Hz, retargeting at the same press
        // times. Sampling has no side effects, so their positions agree wherever
        // both draw, and both see the slide settle in the same frame window.
        let t0 = Instant::now();
        let presses = [(ms(0), 1u64), (ms(50), 2), (ms(90), 3)];
        let run = |step: u64| {
            let row = vec![10, 11, 12, 13];
            let mut slide: Option<WsSlide> = None;
            let mut active = 10u64;
            let mut samples = Vec::new();
            let mut settled_at = None;
            let mut t = 0;
            let mut next_press = 0;
            while t <= 1000 {
                while next_press < presses.len() && presses[next_press].0 <= ms(t) {
                    let to = row[presses[next_press].1 as usize];
                    arm(&mut slide, true, row.clone(), active, to, t0 + presses[next_press].0, W, None);
                    active = to;
                    next_press += 1;
                }
                let s = slide.as_ref().unwrap();
                samples.push((t, s.sample(t0 + ms(t)).0));
                if settled_at.is_none() && next_press == presses.len() && s.settled(t0 + ms(t)) {
                    settled_at = Some(t);
                }
                t += step;
            }
            (samples, settled_at.unwrap())
        };
        let (fast, fast_settled) = run(4);
        let (slow, slow_settled) = run(30);
        for (t, x) in &slow {
            if let Some((_, y)) = fast.iter().find(|(u, _)| u == t) {
                assert!((x - y).abs() < 1e-12, "t={t}: {x} vs {y}");
            }
        }
        assert!(fast_settled.abs_diff(slow_settled) <= 30);
        assert!(fast_settled > 250 && fast_settled < 450, "{fast_settled}");
    }

    #[test]
    fn burst_glides_through_the_workspaces_in_between() {
        let t0 = Instant::now();
        let row = vec![1, 2, 3, 4];
        let mut slide = None;
        arm(&mut slide, true, row.clone(), 1, 2, t0, W, None);
        arm(&mut slide, true, row.clone(), 2, 3, t0 + ms(30), W, None);
        arm(&mut slide, true, row.clone(), 3, 4, t0 + ms(60), W, None);
        let s = slide.as_ref().unwrap();
        let mut last = 0.0;
        let mut seen_on_screen = std::collections::BTreeSet::new();
        for i in 60..600 {
            let (x, _) = s.sample(t0 + ms(i));
            assert!(x >= last - 1e-12 && x <= 3.0 + 1e-12);
            // No jumps: at 1 ms frames the position moves a small step at a time.
            assert!(i == 60 || x - last < 0.1, "jumped {} at {i}", x - last);
            last = x;
            for (id, off) in s.visible(t0 + ms(i)) {
                assert!(off.abs() < 1.0);
                if off.abs() < 0.5 {
                    seen_on_screen.insert(id);
                }
            }
        }
        // Workspace 3 sits in the middle of the screen on the way to 4.
        assert!(seen_on_screen.contains(&3));
        assert!(s.settled(t0 + ms(600)));
        assert_eq!(s.visible(t0 + ms(600)), vec![(4, 0.0)]);
    }

    #[test]
    fn visible_shows_both_neighbours_mid_flight() {
        let t0 = Instant::now();
        let s = WsSlide::start(vec![5, 6, 7], 5, 6, t0, W, None).unwrap();
        assert_eq!(s.visible(t0), vec![(5, 0.0)]);
        let v = s.visible(t0 + ms(40));
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].0, 5);
        assert_eq!(v[1].0, 6);
        assert!((v[1].1 - v[0].1 - 1.0).abs() < 1e-12);
        assert!(v[0].1 < 0.0 && v[1].1 > 0.0);
    }

    #[test]
    fn collapsed_workspace_stays_a_gap() {
        // Row A B C with B empty: leaving B for C collapses it, and the next press
        // (C to the new spare S) must not slide A into the slot B held.
        let t0 = Instant::now();
        let mut slide = None;
        arm(&mut slide, true, vec![1, 2, 3], 2, 3, t0, W, None);
        let at = t0 + ms(30);
        let before = slide.as_ref().unwrap().visible(at);
        assert_eq!(before.iter().map(|e| e.0).collect::<Vec<_>>(), vec![2, 3]);
        arm(&mut slide, true, vec![1, 3, 4], 3, 4, at, W, None);
        let after = slide.as_ref().unwrap().visible(at);
        assert_eq!(after.len(), 2);
        for (b, a) in before.iter().zip(&after) {
            assert_eq!(b.0, a.0);
            assert!((b.1 - a.1).abs() < 1e-9);
        }
        assert_eq!(merge_row(&[1, 2, 3], &[1, 3, 4], None), vec![1, 2, 3, 4]);
    }

    #[test]
    fn reduced_animations_clear_the_slide() {
        let t0 = Instant::now();
        let mut slide = None;
        arm(&mut slide, true, vec![1, 2], 1, 2, t0, W, None);
        assert!(slide.is_some());
        arm(&mut slide, false, vec![1, 2], 2, 1, t0 + ms(10), W, None);
        assert!(slide.is_none());
    }

    #[test]
    fn insert_mid_row_keeps_the_picture() {
        // A B C, switching C to B: about 40 ms in, B and C share the screen. A
        // fullscreened window then gets workspace X right after B and is switched
        // to. The screen must show the same B and C split right after the retarget.
        let t0 = Instant::now();
        let mut slide = None;
        arm(&mut slide, true, vec![1, 2, 3], 3, 2, t0, W, None);
        let at = t0 + ms(40);
        let before = slide.as_ref().unwrap().visible(at);
        assert_eq!(before.iter().map(|e| e.0).collect::<Vec<_>>(), vec![2, 3]);
        arm(&mut slide, true, vec![1, 2, 9, 3], 2, 9, at, W, None);
        let s = slide.as_ref().unwrap();
        let after = s.visible(at);
        assert_eq!(after.len(), 2);
        for (b, a) in before.iter().zip(&after) {
            assert_eq!(b.0, a.0);
            assert!((b.1 - a.1).abs() < 1e-9, "{before:?} vs {after:?}");
        }
        // X goes in past C, so the slide turns around, runs on through C and
        // lands on X, without a jump on the way.
        let mut last = s.sample(at).0;
        for i in 1..600 {
            let (x, _) = s.sample(at + ms(i));
            assert!((x - last).abs() < 0.1, "jumped at {i}");
            last = x;
        }
        assert_eq!(s.visible(at + ms(600)), vec![(9, 0.0)]);
        // With only B on screen, X goes where the row says: right after B.
        assert_eq!(merge_row(&[1, 2, 3], &[1, 2, 9, 3], None), vec![1, 2, 9, 3]);
        assert_eq!(merge_row(&[1, 2, 3], &[1, 2, 9, 3], Some(2)), vec![1, 2, 3, 9]);
        // A new id in front shifts the slots, the picture stays.
        assert_eq!(merge_row(&[1, 2], &[9, 1, 2], Some(1)), vec![9, 1, 2]);
    }

    #[test]
    fn insert_in_front_keeps_the_picture() {
        let t0 = Instant::now();
        let mut slide = None;
        arm(&mut slide, true, vec![1, 2], 1, 2, t0, W, None);
        let at = t0 + ms(30);
        let before = slide.as_ref().unwrap().visible(at);
        arm(&mut slide, true, vec![9, 1, 2], 9, 1, at, W, Some("DP-1".into()));
        let s = slide.as_ref().unwrap();
        let after = s.visible(at);
        assert_eq!(after.len(), before.len());
        for (b, a) in before.iter().zip(&after) {
            assert_eq!(b.0, a.0);
            assert!((b.1 - a.1).abs() < 1e-9);
        }
        assert_eq!(s.only_output.as_deref(), Some("DP-1"));
        assert!(WsSlide::start(vec![1, 2], 1, 1, t0, W, None).is_none());
        assert!(WsSlide::start(vec![1, 2], 1, 3, t0, W, None).is_none());
    }

    #[test]
    fn overview_clears_a_moving_slide() {
        let t0 = Instant::now();
        // Slowed ten times, as THESHELL_ANIMATION_SCALE=10 does: seconds of motion.
        let s = WsSlide::start(vec![1, 2], 1, 2, t0, W / 10.0, None).unwrap();
        assert!(!s.should_clear(t0 + ms(500), false));
        assert!(s.should_clear(t0 + ms(500), true));
        assert!(s.should_clear(t0 + ms(5000), false));
    }

    #[test]
    fn settles_and_reports_exact_target() {
        let t0 = Instant::now();
        let s = WsSlide::start(vec![1, 2, 3], 3, 1, t0, W, None).unwrap();
        assert!(!s.settled(t0 + ms(100)));
        assert!(s.settled(t0 + ms(2000)));
        assert_eq!(s.sample(t0 + ms(2000)), (0.0, 0.0));
        assert_eq!(s.visible(t0 + ms(2000)), vec![(1, 0.0)]);
    }

    #[test]
    fn bad_numbers_settle_instead_of_animating_forever() {
        let t0 = Instant::now();
        let s = Spring::new(f64::NAN, f64::INFINITY, 1.0, t0, f64::NAN);
        assert!(s.settled(t0));
        let s = Spring::new(0.0, 0.0, 1.0, t0, -5.0);
        // A nonsense stiffness clamps to a tiny positive one: slow, but finite.
        assert!(s.sample(t0 + ms(10)).0.is_finite());
    }
}
