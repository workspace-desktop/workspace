//! The workspace-switch slide: a spring that moves a continuous position along
//! the row of workspaces. It is critically damped, except under
//! `animations.curve` "springy", where it bounces a little past the target.
//!
//! The position is measured in workspace widths along a row of tiles. Slot 2.0 means
//! the third tile fills the screen; 1.4 means the second tile sits 0.4 screens to
//! the left and the third fills the remaining 0.6 on the right. A switch only moves
//! the spring's target, so a second press while the first is still in flight
//! carries on from the current position and velocity, and a burst of presses
//! glides across every workspace it stepped through instead of restarting from the
//! last one. A single jump (workspace 1 to 5) shows only the two ends.
//!
//! With `animations.curve` other than "springy", a switch from the keyboard or
//! the bus glides on that curve instead, over the time the spring takes to
//! settle ([`Tween`]); a retarget then starts a new glide from the position on
//! screen. A swipe's release always uses the spring, which carries the fingers'
//! velocity on.
//!
//! Everything here is pure (no compositor state) so the tests can drive it with
//! synthetic clocks. [`crate::workspace`] arms it and [`crate::overview::slide_elements`]
//! draws it.

use std::time::Instant;

use smithay::utils::{Logical, Rectangle};

use crate::home_move::HomeMove;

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

/// Most tiles a retarget keeps on the side the slide heads for, the target
/// included. A burst of steps faster than the picture keeps its nearest steps and
/// skips the rest, like a jump. With [`MAX_BEHIND`] and the two tiles on screen this
/// bounds the row, so a client flooding fullscreen requests (each one a new
/// workspace and a retarget) costs a constant amount per request.
pub const MAX_AHEAD: usize = 6;

/// Most tiles a retarget keeps on the side away from the target.
pub const MAX_BEHIND: usize = 2;

/// How the slide's spring moves: its stiffness and its damping.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Motion {
    /// Natural angular frequency, in radians per second.
    pub omega: f64,
    /// Damping ratio: 1 arrives without passing the target, below 1 bounces.
    pub zeta: f64,
}

impl Motion {
    /// A critically damped spring at `omega`.
    pub const fn critical(omega: f64) -> Self {
        Self { omega, zeta: 1.0 }
    }

    /// The same motion with bad numbers replaced: a non-finite or tiny omega
    /// reads as [`WS_SLIDE_OMEGA`] or 0.001, and a damping ratio outside
    /// `[0.3, 1]` (or not a number) as 1.
    fn sane(self) -> Self {
        let omega = if self.omega.is_finite() {
            self.omega.max(1e-3)
        } else {
            WS_SLIDE_OMEGA
        };
        let zeta = if (0.3..1.0).contains(&self.zeta) {
            self.zeta
        } else {
            1.0
        };
        Self { omega, zeta }
    }
}

/// The production stiffness: [`WS_SLIDE_OMEGA`] slowed by `WORKSPACE_ANIMATION_SCALE`
/// like every other animation (scale 10 makes the slide ten times slower).
pub fn slide_omega() -> f64 {
    WS_SLIDE_OMEGA / crate::scene::animation_scale()
}

/// The production motion under `curve`: [`slide_omega`], slowed by the curve's
/// [`crate::easing::Curve::stretch`], with the springy curve's damping
/// ([`crate::easing::SPRING_ZETA`]) under "springy" and critical damping under
/// every other curve, where only a swipe's release uses the spring.
pub fn slide_motion(curve: crate::easing::Curve) -> Motion {
    let zeta = if curve == crate::easing::Curve::Springy {
        crate::easing::SPRING_ZETA
    } else {
        1.0
    };
    Motion {
        omega: slide_omega() / curve.stretch(),
        zeta,
    }
}

/// A damped spring on one axis, solved in closed form.
///
/// With `c1 = x0 - target`, critically damped (`zeta` 1):
/// `x(t) = target + (c1 + c2 t) e^(-omega t)`, `c2 = v0 + omega c1`.
/// Underdamped (`zeta` below 1), with `a = zeta omega` and
/// `d = omega sqrt(1 - zeta^2)`:
/// `x(t) = target + e^(-a t) (c1 cos(d t) + b sin(d t))`, `b = (v0 + a c1) / d`.
/// Sampling reads the solution at a wall-clock instant and changes nothing, so
/// the result is the same for any frame rate and any number of frames in between.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    start: f64,
    vel: f64,
    target: f64,
    since: Instant,
    omega: f64,
    zeta: f64,
}

impl Spring {
    /// A spring at `pos` moving at `vel`, heading for `target` from `now` on.
    ///
    /// A critically damped spring overshoots only when it already moves toward the
    /// target faster than `omega` times the remaining distance (then `c2` has the
    /// opposite sign of `c1`). That happens when a retarget picks a workspace nearer
    /// than the one the slide was heading for. The velocity is capped to the largest
    /// one that still arrives without passing the target; position stays continuous.
    ///
    /// An underdamped spring always passes the target. Its velocity is capped so
    /// it passes by no more than [`max_overshoot`]: a fast swipe or a retarget
    /// to a nearer workspace bounces about as far as a normal switch, while a
    /// burst of presses keeps its speed.
    pub fn new(pos: f64, vel: f64, target: f64, now: Instant, motion: Motion) -> Self {
        let Motion { omega, zeta } = motion.sane();
        let pos = if pos.is_finite() { pos } else { target };
        let mut vel = if vel.is_finite() { vel } else { 0.0 };
        let c1 = pos - target;
        if c1 == 0.0 {
            vel = 0.0;
        } else if zeta >= 1.0 {
            if (vel + omega * c1) * c1 < 0.0 {
                vel = -omega * c1;
            }
        } else {
            let limit = max_overshoot(c1, zeta);
            if overshoot(c1, vel, omega, zeta) > limit {
                // The overshoot is convex in the velocity and within the limit
                // at rest, so the allowed scales of `vel` form a range from 0.
                let (mut lo, mut hi) = (0.0, 1.0);
                for _ in 0..48 {
                    let mid = 0.5 * (lo + hi);
                    if overshoot(c1, vel * mid, omega, zeta) > limit {
                        hi = mid;
                    } else {
                        lo = mid;
                    }
                }
                vel *= lo;
            }
        }
        Self {
            start: pos,
            vel,
            target,
            since: now,
            omega,
            zeta,
        }
    }

    /// Position and velocity at `now`. Instants before the start read as the start.
    pub fn sample(&self, now: Instant) -> (f64, f64) {
        let t = now.saturating_duration_since(self.since).as_secs_f64();
        let c1 = self.start - self.target;
        if self.zeta >= 1.0 {
            let c2 = self.vel + self.omega * c1;
            let decay = (-self.omega * t).exp();
            let x = self.target + (c1 + c2 * t) * decay;
            let v = (c2 - self.omega * (c1 + c2 * t)) * decay;
            return (x, v);
        }
        let (e, v) = underdamped(c1, self.vel, self.omega, self.zeta, t);
        (self.target + e, v)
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

/// An underdamped spring's offset from its target and its velocity at time
/// `t`, from offset `c1` and velocity `v0` (see [`Spring`]).
fn underdamped(c1: f64, v0: f64, omega: f64, zeta: f64, t: f64) -> (f64, f64) {
    let a = zeta * omega;
    let d = omega * (1.0 - zeta * zeta).sqrt();
    let b = (v0 + a * c1) / d;
    let decay = (-a * t).exp();
    let (sin, cos) = (d * t).sin_cos();
    let e = decay * (c1 * cos + b * sin);
    let v = decay * (v0 * cos - (c1 * d + a * b) * sin);
    (e, v)
}

/// How far an underdamped spring from offset `c1` at velocity `v0` goes past
/// its target, as a distance (0 when it never does). The spring turns where
/// its velocity is zero: at `d t = phi` and `phi + pi` for the first two
/// turns, `tan(phi) = v0 / (c1 d + a b)`. One of them is the first turn on
/// the far side, the largest there, since each later one is smaller.
fn overshoot(c1: f64, v0: f64, omega: f64, zeta: f64) -> f64 {
    let a = zeta * omega;
    let d = omega * (1.0 - zeta * zeta).sqrt();
    let b = (v0 + a * c1) / d;
    let q = c1 * d + a * b;
    let mut phi = if q == 0.0 {
        std::f64::consts::FRAC_PI_2
    } else {
        (v0 / q).atan()
    };
    if phi < 0.0 {
        phi += std::f64::consts::PI;
    }
    let past = |phase: f64| -underdamped(c1, v0, omega, zeta, phase / d).0 * c1.signum();
    past(phi).max(past(phi + std::f64::consts::PI)).max(0.0)
}

/// How much further than a step from rest a moving spring may pass its
/// target. A burst of key repeats (a press every 15 to 50 ms) carries the
/// slide's speed into each retarget and passes by up to 1.33 times what a
/// step from rest would, so 1.5 leaves bursts alone. A retarget to a nearer
/// workspace mid-flight would pass by 5 times as much without the cap.
const OVERSHOOT_ALLOWANCE: f64 = 1.5;

/// The most an underdamped spring at `zeta` may pass its target from offset
/// `c1`: [`OVERSHOOT_ALLOWANCE`] times what a step from rest passes by, for a
/// step of `|c1|` but at least one workspace.
fn max_overshoot(c1: f64, zeta: f64) -> f64 {
    let from_rest = (-std::f64::consts::PI * zeta / (1.0 - zeta * zeta).sqrt()).exp();
    OVERSHOOT_ALLOWANCE * from_rest * c1.abs().max(1.0)
}

/// A timed glide on a motion curve from `from` to `target`, the slide's motion
/// for every curve but the spring.
#[derive(Clone, Copy, Debug)]
struct Tween {
    from: f64,
    target: f64,
    since: Instant,
    /// Length in seconds, positive.
    dur: f64,
    curve: crate::easing::Curve,
}

impl Tween {
    fn progress(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.since).as_secs_f64() / self.dur
    }

    /// Position and velocity at `now`. The velocity is a central difference of
    /// the curve, so a retarget or a swipe that takes over keeps moving.
    fn sample(&self, now: Instant) -> (f64, f64) {
        const H: f64 = 1e-4;
        let t = self.progress(now);
        let span = self.target - self.from;
        let x = self.from + span * self.curve.ease(t);
        let (a, b) = ((t - H).max(0.0), (t + H).min(1.0));
        let v = if b > a {
            span * (self.curve.ease(b) - self.curve.ease(a)) / ((b - a) * self.dur)
        } else {
            0.0
        };
        (x, v)
    }

    fn settled(&self, now: Instant) -> bool {
        self.progress(now) >= 1.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepartingSlot {
    pub index: usize,
    pub id: u64,
    pub size: f32,
}

impl DepartingSlot {
    /// Crossing an empty slot shifts the centre by the space it still occupies.
    pub fn shift(self, from: usize, to: usize) -> f32 {
        match (from < self.index, to < self.index) {
            (true, false) => -self.size,
            (false, true) => self.size,
            _ => 0.0,
        }
    }
}

/// An in-flight workspace switch. Purely visual: input, focus and the bus see the
/// switch at once, this only decides how the next quarter second is painted.
pub struct WsSlide {
    /// The window that moves along with this switch, if one does.
    pub(crate) home: Option<HomeMove>,
    /// The tiles the position is measured along, as stable workspace ids. This is
    /// the picture's row, not the real one: it holds the workspaces the slide has
    /// shown or is heading through, side by side, so a jump from workspace 1 to 5
    /// is the two tiles [1, 5] and never shows 2 to 4. A workspace that collapsed
    /// mid-slide keeps its tile (its id no longer resolves, so nothing is drawn).
    row: Vec<u64>,
    /// The disappearing card and the offset when it started shrinking.
    departure: Option<(DepartingSlot, f32)>,
    spring: Spring,
    /// Set when the switch glides on a motion curve: it then decides the
    /// position instead of the spring, until the next retarget or release.
    tween: Option<Tween>,
    /// Set while a touchpad swipe holds the slide: (position in row slots,
    /// velocity in slots per second). The fingers own the position then, so the
    /// spring is ignored and the slide never settles on its own. A retarget or
    /// [`Self::release`] hands the position and velocity to the spring.
    held: Option<(f64, f64)>,
    /// When set, only this output slides. Under `layout.workspacesOnlyOnPrimary` a
    /// switch changes the primary's window set and nothing else, so animating the
    /// other screens shows motion that corresponds to no change. `None` means every
    /// output slides, which is right when every output changed.
    pub only_output: Option<String>,
}

/// Which way `to` lies from `from` in the real workspace row: +1 toward higher
/// indexes, -1 toward lower. An id missing from `current` counts as +1.
fn real_side(current: &[u64], from: u64, to: u64) -> i32 {
    match (
        current.iter().position(|&id| id == from),
        current.iter().position(|&id| id == to),
    ) {
        (Some(f), Some(t)) if t < f => -1,
        _ => 1,
    }
}

impl WsSlide {
    /// A slide from rest on workspace `from` toward `to`, both stable ids in
    /// `current` (the real row). The picture is only the two of them side by side,
    /// in real-row order, however far apart they are. `None` when either id is
    /// missing or they are the same workspace.
    pub fn start(
        current: &[u64],
        from: u64,
        to: u64,
        now: Instant,
        motion: Motion,
        only_output: Option<String>,
    ) -> Option<Self> {
        if from == to || !current.contains(&from) || !current.contains(&to) {
            return None;
        }
        let (row, a, b) = if real_side(current, from, to) > 0 {
            (vec![from, to], 0.0, 1.0)
        } else {
            (vec![to, from], 1.0, 0.0)
        };
        Some(Self {
            home: None,
            spring: Spring::new(a, 0.0, b, now, motion),
            tween: None,
            row,
            departure: None,
            only_output,
            held: None,
        })
    }

    /// A slide held by a touchpad swipe at `pos` along `row` (the real workspace
    /// row, every workspace in order). `None` for an empty row.
    pub fn hold(
        row: Vec<u64>,
        pos: f64,
        now: Instant,
        only_output: Option<String>,
    ) -> Option<Self> {
        if row.is_empty() {
            return None;
        }
        let pos = if pos.is_finite() {
            pos.clamp(0.0, (row.len() - 1) as f64)
        } else {
            0.0
        };
        Some(Self {
            home: None,
            spring: Spring::new(pos, 0.0, pos, now, Motion::critical(WS_SLIDE_OMEGA)),
            tween: None,
            row,
            departure: None,
            only_output,
            held: Some((pos, 0.0)),
        })
    }

    /// A held slide that takes this one over at `now` with the same picture.
    /// `current` is the real workspace row. The one or two tiles on screen keep
    /// their places, and the real row continues past them on both sides, so a
    /// jump from 1 to 4 caught mid-flight shows 1 and 4 and goes on to 5, but
    /// never shows 2 or 3. `active` (the workspace the slide heads for) stays in
    /// the row even when the real row puts it between the two tiles, next to
    /// them on the side this slide had it, so a cancelled swipe can spring back
    /// to it. `None` when no tile on screen is in `current` and there is no
    /// picture to keep.
    pub fn take_over(
        &self,
        current: &[u64],
        active: u64,
        now: Instant,
        only_output: Option<String>,
    ) -> Option<Self> {
        let vis = self.visible(now);
        let idx = |id: u64| current.iter().position(|&c| c == id);
        match *vis.as_slice() {
            [(a, off_a), (b, _)] => {
                let (lo, hi) = match (idx(a), idx(b)) {
                    (Some(x), Some(y)) => (x.min(y), x.max(y)),
                    (Some(x), None) | (None, Some(x)) => (x, x),
                    (None, None) => return None,
                };
                let keep = |id: &u64| *id != a && *id != b;
                let mut left: Vec<u64> = current[..lo].iter().copied().filter(keep).collect();
                let mut right: Vec<u64> = current[hi + 1..].iter().copied().filter(keep).collect();
                if active != a && active != b && idx(active).is_some_and(|i| i > lo && i < hi) {
                    match (self.slot_of(active), self.slot_of(a)) {
                        (Some(s), Some(sa)) if s < sa => left.push(active),
                        _ => right.insert(0, active),
                    }
                }
                let pos = left.len() as f64 - off_a;
                left.extend([a, b]);
                left.append(&mut right);
                Self::hold(left, pos, now, only_output)
            }
            [(a, off_a)] => Self::hold(current.to_vec(), idx(a)? as f64 - off_a, now, only_output),
            _ => None,
        }
    }

    /// The last row slot.
    pub fn last_slot(&self) -> usize {
        self.row.len().saturating_sub(1)
    }

    /// Move a held slide to `pos` (row slots) at `vel` (slots per second).
    /// Does nothing once the slide is no longer held.
    pub fn set_held(&mut self, pos: f64, vel: f64) {
        if self.held.is_some() && pos.is_finite() {
            let last = self.row.len().saturating_sub(1) as f64;
            self.held = Some((
                pos.clamp(0.0, last),
                if vel.is_finite() { vel } else { 0.0 },
            ));
        }
    }

    /// Whether a touchpad swipe holds the slide.
    pub fn held(&self) -> bool {
        self.held.is_some()
    }

    /// The stable id at row slot `slot`.
    pub fn id_at(&self, slot: usize) -> Option<u64> {
        self.row.get(slot).copied()
    }

    /// The row slot of workspace `id`.
    pub fn slot_of(&self, id: u64) -> Option<usize> {
        self.row.iter().position(|&r| r == id)
    }

    /// Let go of a held slide: spring from where the fingers left it, with their
    /// velocity, to row slot `target`.
    pub fn release(&mut self, target: usize, vel: f64, now: Instant, motion: Motion) {
        let (x, held_vel) = self.sample(now);
        let vel = if vel.is_finite() { vel } else { held_vel };
        let target = target.min(self.row.len().saturating_sub(1)) as f64;
        self.held = None;
        self.tween = None;
        self.spring = Spring::new(x, vel, target, now, motion);
    }

    /// Glide from where the spring was just aimed (by [`Self::start`] or
    /// [`Self::retarget`]) to its target on `curve`, over the time the spring
    /// takes to settle at `motion`'s omega. Springy keeps the spring.
    pub fn ease_on(&mut self, curve: crate::easing::Curve, now: Instant, motion: Motion) {
        if curve == crate::easing::Curve::Springy || self.held.is_some() {
            return;
        }
        let omega = motion.sane().omega;
        let dur = crate::easing::SPRING_OMEGA_T / omega;
        self.tween = Some(Tween {
            from: self.spring.start,
            target: self.spring.target,
            since: now,
            dur,
            curve,
        });
    }

    /// Head for `to` (the switch was from `from`, the previously active workspace)
    /// from wherever the slide is at `now`, keeping its position and velocity.
    /// `current` is the real workspace row as it is now.
    ///
    /// The picture's row is rebuilt around the one or two tiles on screen, which
    /// keep their places, so nothing on screen changes in the retarget frame:
    /// - `to` on screen: the row stays and the slide heads for that tile.
    /// - `to` on the stretch the slide was crossing toward `from`: the row is cut
    ///   just past `to`, so turning back retraces the same tiles.
    /// - otherwise `to` goes on the side the real row puts it relative to `from`,
    ///   right after the stretch toward `from` when that is the same side (a burst
    ///   of steps keeps every workspace it stepped through) and right next to the
    ///   screen when not. The other side keeps the tiles already there, which is
    ///   what the spring shows if it coasts on before turning.
    ///
    /// Returns false when the slide has no tiles; the caller then starts afresh.
    pub fn retarget(
        &mut self,
        current: &[u64],
        from: u64,
        to: u64,
        now: Instant,
        motion: Motion,
        only_output: Option<String>,
    ) -> bool {
        if self.row.is_empty() {
            return false;
        }
        let (x, v) = self.sample(now);
        // A retarget ends any hold and any glide: the switch takes over from
        // the position and velocity on screen.
        self.held = None;
        self.home = None;
        self.departure = None;
        self.tween = None;
        let last = self.row.len() - 1;
        let lo = (x.floor().max(0.0) as usize).min(last);
        // The next tile is on screen too unless the slide sits exactly on `lo`.
        let hi = if x - lo as f64 > 1e-9 && lo < last {
            lo + 1
        } else {
            lo
        };
        if let Some(slot) = self.row[lo..=hi].iter().position(|&id| id == to) {
            self.spring = Spring::new(x, v, (lo + slot) as f64, now, motion);
            self.only_output = only_output;
            return true;
        }
        // Off-screen tiles stay only while their workspace exists: a collapsed one
        // matters only on screen. Both checks keep the row small (see MAX_AHEAD).
        let live = |id: &u64| current.contains(id);
        // The tiles past the screen up to `from`, nearest first, and their side.
        let (path_side, path): (i32, Vec<u64>) = match self.row.iter().position(|&id| id == from) {
            Some(f) if f > hi => (
                1,
                self.row[hi + 1..=f].iter().copied().filter(live).collect(),
            ),
            Some(f) if f < lo => (
                -1,
                self.row[f..lo].iter().rev().copied().filter(live).collect(),
            ),
            _ => (0, Vec::new()),
        };
        let (side, mut ahead) = match path.iter().position(|&id| id == to) {
            Some(i) => (path_side, path[..=i].to_vec()),
            None => {
                let side = real_side(current, from, to);
                (side, if side == path_side { path } else { Vec::new() })
            }
        };
        if ahead.last() != Some(&to) {
            ahead.push(to);
        }
        // Steps queued faster than the picture moves: keep the nearest ones and the
        // target, so a flood of switches cannot grow the row without bound.
        if ahead.len() > MAX_AHEAD {
            ahead.drain(MAX_AHEAD - 1..ahead.len() - 1);
        }
        // The other side, nearest first, without `to` (an old tile of it may still
        // sit there from an earlier order of the row). Only what a coast before
        // turning can reach, which is less than one screen.
        let others = |id: &u64| *id != to && live(id);
        let behind: Vec<u64> = if side > 0 {
            self.row[..lo]
                .iter()
                .rev()
                .copied()
                .filter(others)
                .take(MAX_BEHIND)
                .collect()
        } else {
            self.row[hi + 1..]
                .iter()
                .copied()
                .filter(others)
                .take(MAX_BEHIND)
                .collect()
        };
        let (left, right) = if side > 0 {
            (behind, ahead)
        } else {
            (ahead, behind)
        };
        let mut row: Vec<u64> = left.iter().rev().copied().collect();
        let shift = row.len() as f64 - lo as f64;
        row.extend_from_slice(&self.row[lo..=hi]);
        row.extend(right);
        let Some(to_slot) = row.iter().position(|&id| id == to) else {
            return false;
        };
        self.spring = Spring::new(x + shift, v, to_slot as f64, now, motion);
        self.row = row;
        self.only_output = only_output;
        true
    }

    /// Position (in row slots) and velocity at `now`; exactly the target once settled.
    pub fn sample(&self, now: Instant) -> (f64, f64) {
        if let Some(h) = self.held {
            return h;
        }
        if let Some(tw) = self.tween {
            return if tw.settled(now) {
                (tw.target, 0.0)
            } else {
                tw.sample(now)
            };
        }
        if self.spring.settled(now) {
            (self.spring.target(), 0.0)
        } else {
            self.spring.sample(now)
        }
    }

    pub fn settled(&self, now: Instant) -> bool {
        self.held.is_none()
            && self
                .tween
                .map_or_else(|| self.spring.settled(now), |tw| tw.settled(now))
    }

    /// Whether output `name` paints the slide at `now`: the slide is still moving
    /// and covers that output. A settled slide that no render has cleared yet is
    /// not painted, so an off-screen capture taken in between gets the normal scene.
    pub fn shows_on(&self, name: &str, now: Instant) -> bool {
        !self.settled(now) && self.only_output.as_deref().is_none_or(|o| o == name)
    }

    /// The picker already shows the neighbours, so keep the real row even
    /// on a long jump. Measure the old position relative to its destination.
    /// That workspace may have changed index when an empty one disappeared.
    pub fn picker(
        previous: Option<&Self>,
        row: Vec<u64>,
        from: usize,
        to: usize,
        now: Instant,
        only_output: Option<String>,
        curve: crate::easing::Curve,
    ) -> Self {
        let motion = slide_motion(curve);
        let (offset, velocity) = previous.map_or((0.0, 0.0), |s| s.offset(now));
        // A reversal across an empty card must start with the same gap
        // between its neighbours, even though its workspace is gone.
        let gap = previous
            .and_then(|s| s.departing_slot(offset as f32))
            .filter(|slot| !row.contains(&slot.id));
        let shift = gap.map_or(0.0, |slot| slot.shift(from, to) as f64);
        let departure = gap.or_else(|| {
            row.get(from).map(|&id| DepartingSlot {
                index: from,
                id,
                size: 1.0,
            })
        });
        let spring = Spring::new(
            from as f64 + offset + shift,
            velocity,
            to as f64,
            now,
            motion,
        );
        let departure = departure.map(|slot| (slot, (spring.start - spring.target()) as f32));
        let mut slide = Self {
            home: None,
            row,
            departure,
            spring,
            tween: None,
            held: None,
            only_output,
        };
        slide.ease_on(curve, now, motion);
        slide
    }

    /// Keep a removed card's space in the last drawn frame. Close the gap
    /// over the rest of the slide, even if the card was halfway along the row.
    pub fn picker_slot_removed(&mut self, index: usize, id: u64, at: Instant) {
        let offset = self.offset(at).0 as f32;
        self.departure = Some((
            DepartingSlot {
                index,
                id,
                size: 1.0,
            },
            offset,
        ));
    }

    /// Old index, identity and remaining width of the outgoing picker slot.
    pub fn departing_slot(&self, offset: f32) -> Option<DepartingSlot> {
        let (mut slot, start) = self.departure?;
        if start == 0.0 {
            return None;
        }
        let fraction = offset / start;
        slot.size *= fraction.min(1.0);
        (fraction > 0.0).then_some(slot)
    }

    pub fn offset(&self, now: Instant) -> (f64, f64) {
        let (x, v) = self.sample(now);
        (x - self.spring.target(), v)
    }

    /// How far the switch is from where it was last aimed, 0 to 1. On reversal
    /// the slide starts partway between slots, so measure from that start.
    pub(crate) fn progress(&self, now: Instant) -> f64 {
        let span = self.spring.target - self.spring.start;
        if span.abs() < f64::EPSILON {
            return 1.0;
        }
        (1.0 + self.offset(now).0 / span).clamp(0.0, 1.0)
    }

    /// Where the window moving along is drawn.
    pub(crate) fn home_rect(&self, now: Instant) -> Option<Rectangle<i32, Logical>> {
        let home = self.home.as_ref()?;
        Some(crate::scene::lerp_rect(
            home.from,
            home.to,
            self.progress(now),
        ))
    }

    /// Which side of the target tile workspace `id` lies on: -1, 0 or 1.
    pub(crate) fn side_of(&self, id: u64) -> Option<i32> {
        let slot = self.slot_of(id)? as f64;
        Some((slot - self.spring.target()).clamp(-1.0, 1.0) as i32)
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

/// Arm or retarget the slide for a switch from workspace `from` to `to`, with
/// `current` the real workspace row.
///
/// `animate` false (reduced animations) clears any slide,
/// so the switch shows at once. Otherwise an existing slide retargets, and a fresh
/// one starts from rest on `from` when there is none. Either way it then moves on
/// `curve` (see [`WsSlide::ease_on`]).
#[allow(clippy::too_many_arguments)]
pub fn arm(
    slide: &mut Option<WsSlide>,
    animate: bool,
    current: Vec<u64>,
    from: u64,
    to: u64,
    now: Instant,
    motion: Motion,
    only_output: Option<String>,
    curve: crate::easing::Curve,
) {
    if !animate {
        *slide = None;
        return;
    }
    let aimed = slide
        .as_mut()
        .is_some_and(|s| s.retarget(&current, from, to, now, motion, only_output.clone()));
    if !aimed {
        *slide = WsSlide::start(&current, from, to, now, motion, only_output);
    }
    if let Some(s) = slide.as_mut() {
        s.ease_on(curve, now, motion);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use crate::easing::Curve::{Smooth, Springy};

    /// The critically damped spring, what a swipe's release uses under every
    /// curve but springy. The picture tests below use it.
    const W: Motion = Motion::critical(WS_SLIDE_OMEGA);
    /// The springy curve's spring.
    const B: Motion = Motion {
        omega: WS_SLIDE_OMEGA,
        zeta: crate::easing::SPRING_ZETA,
    };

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
        assert!(
            x < 2.0 && v > W.omega * (2.0 - x),
            "test needs a fast approach"
        );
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
                    arm(
                        &mut slide,
                        true,
                        row.clone(),
                        active,
                        to,
                        t0 + presses[next_press].0,
                        W,
                        None,
                        Springy,
                    );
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
        arm(&mut slide, true, row.clone(), 1, 2, t0, W, None, Springy);
        arm(
            &mut slide,
            true,
            row.clone(),
            2,
            3,
            t0 + ms(30),
            W,
            None,
            Springy,
        );
        arm(
            &mut slide,
            true,
            row.clone(),
            3,
            4,
            t0 + ms(60),
            W,
            None,
            Springy,
        );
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
        let s = WsSlide::start(&[5, 6, 7], 5, 6, t0, W, None).unwrap();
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
        arm(&mut slide, true, vec![1, 2, 3], 2, 3, t0, W, None, Springy);
        let at = t0 + ms(30);
        let before = slide.as_ref().unwrap().visible(at);
        assert_eq!(before.iter().map(|e| e.0).collect::<Vec<_>>(), vec![2, 3]);
        arm(&mut slide, true, vec![1, 3, 4], 3, 4, at, W, None, Springy);
        let after = slide.as_ref().unwrap().visible(at);
        assert_eq!(after.len(), 2);
        for (b, a) in before.iter().zip(&after) {
            assert_eq!(b.0, a.0);
            assert!((b.1 - a.1).abs() < 1e-9);
        }
    }

    #[test]
    fn reduced_animations_clear_the_slide() {
        let t0 = Instant::now();
        let mut slide = None;
        arm(&mut slide, true, vec![1, 2], 1, 2, t0, W, None, Springy);
        assert!(slide.is_some());
        arm(
            &mut slide,
            false,
            vec![1, 2],
            2,
            1,
            t0 + ms(10),
            W,
            None,
            Springy,
        );
        assert!(slide.is_none());
    }

    #[test]
    fn insert_mid_row_keeps_the_picture() {
        // A B C, switching C to B: about 40 ms in, B and C share the screen. A
        // fullscreened window then gets workspace X right after B and is switched
        // to. The screen must show the same B and C split right after the retarget.
        let t0 = Instant::now();
        let mut slide = None;
        arm(&mut slide, true, vec![1, 2, 3], 3, 2, t0, W, None, Springy);
        let at = t0 + ms(40);
        let before = slide.as_ref().unwrap().visible(at);
        assert_eq!(before.iter().map(|e| e.0).collect::<Vec<_>>(), vec![2, 3]);
        arm(
            &mut slide,
            true,
            vec![1, 2, 9, 3],
            2,
            9,
            at,
            W,
            None,
            Springy,
        );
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
    }

    #[test]
    fn insert_in_front_keeps_the_picture() {
        let t0 = Instant::now();
        let mut slide = None;
        arm(&mut slide, true, vec![1, 2], 1, 2, t0, W, None, Springy);
        let at = t0 + ms(30);
        let before = slide.as_ref().unwrap().visible(at);
        arm(
            &mut slide,
            true,
            vec![9, 1, 2],
            9,
            1,
            at,
            W,
            Some("DP-1".into()),
            Springy,
        );
        let s = slide.as_ref().unwrap();
        let after = s.visible(at);
        assert_eq!(after.len(), before.len());
        for (b, a) in before.iter().zip(&after) {
            assert_eq!(b.0, a.0);
            assert!((b.1 - a.1).abs() < 1e-9);
        }
        assert_eq!(s.only_output.as_deref(), Some("DP-1"));
        assert!(WsSlide::start(&[1, 2], 1, 1, t0, W, None).is_none());
        assert!(WsSlide::start(&[1, 2], 1, 3, t0, W, None).is_none());
    }

    fn same_picture(a: &[(u64, f64)], b: &[(u64, f64)]) {
        assert_eq!(a.len(), b.len(), "{a:?} vs {b:?}");
        for (x, y) in a.iter().zip(b) {
            assert_eq!(x.0, y.0, "{a:?} vs {b:?}");
            assert!((x.1 - y.1).abs() < 1e-9, "{a:?} vs {b:?}");
        }
    }

    /// Steps `slide` in 1 ms frames from `from` for `n` ms: every visible id must be
    /// in `allowed`, and the position must never jump. Returns the positions.
    fn walk(s: &WsSlide, from: Instant, n: u64, allowed: &[u64]) -> Vec<f64> {
        let mut xs: Vec<f64> = Vec::new();
        for i in 0..n {
            let at = from + ms(i);
            let (x, _) = s.sample(at);
            if let Some(&last) = xs.last() {
                assert!((x - last).abs() < 0.1, "jumped at {i}: {last} -> {x}");
            }
            xs.push(x);
            for (id, _) in s.visible(at) {
                assert!(allowed.contains(&id), "workspace {id} showed at {i}");
            }
        }
        xs
    }

    #[test]
    fn jump_from_rest_shows_only_both_ends() {
        let t0 = Instant::now();
        let real = vec![1, 2, 3, 4, 5, 6];
        let mut slide = None;
        arm(&mut slide, true, real.clone(), 1, 5, t0, W, None, Springy);
        walk(slide.as_ref().unwrap(), t0, 40, &[1, 5]);
        // Next from 5 mid-flight: 6 joins past 5, still nothing from 2 to 4.
        let at = t0 + ms(40);
        let before = slide.as_ref().unwrap().visible(at);
        arm(&mut slide, true, real.clone(), 5, 6, at, W, None, Springy);
        same_picture(&slide.as_ref().unwrap().visible(at), &before);
        walk(slide.as_ref().unwrap(), at, 600, &[1, 5, 6]);
        assert_eq!(
            slide.as_ref().unwrap().visible(at + ms(600)),
            vec![(6, 0.0)]
        );

        // Backwards from 5 mid-flight: 4 goes past the 1 already on screen, never
        // between the two tiles on screen.
        let mut slide = None;
        arm(&mut slide, true, real.clone(), 1, 5, t0, W, None, Springy);
        let before = slide.as_ref().unwrap().visible(at);
        arm(&mut slide, true, real.clone(), 5, 4, at, W, None, Springy);
        let s = slide.as_ref().unwrap();
        same_picture(&s.visible(at), &before);
        walk(s, at, 600, &[1, 4, 5]);
        assert_eq!(s.visible(at + ms(600)), vec![(4, 0.0)]);

        // Backwards and the target is already on screen: head for that tile.
        let mut slide = None;
        arm(&mut slide, true, real.clone(), 1, 5, t0, W, None, Springy);
        arm(&mut slide, true, real, 5, 1, at, W, None, Springy);
        walk(slide.as_ref().unwrap(), at, 600, &[1, 5]);
        assert_eq!(
            slide.as_ref().unwrap().visible(at + ms(600)),
            vec![(1, 0.0)]
        );
    }

    #[test]
    fn burst_keeps_every_step_even_when_presses_outrun_the_picture() {
        // Presses come faster than the picture moves: when 3 to 4 arrives, the
        // screen still shows 1 and 2. Workspace 3 was stepped through, so it stays.
        let t0 = Instant::now();
        let real = vec![1, 2, 3, 4];
        let mut slide = None;
        arm(&mut slide, true, real.clone(), 1, 2, t0, W, None, Springy);
        arm(
            &mut slide,
            true,
            real.clone(),
            2,
            3,
            t0 + ms(5),
            W,
            None,
            Springy,
        );
        arm(
            &mut slide,
            true,
            real.clone(),
            3,
            4,
            t0 + ms(10),
            W,
            None,
            Springy,
        );
        let s = slide.as_ref().unwrap();
        let ids: Vec<u64> = s.visible(t0 + ms(10)).iter().map(|e| e.0).collect();
        assert_eq!(ids, vec![1, 2]);
        let mut seen = std::collections::BTreeSet::new();
        for i in 10..700 {
            for (id, off) in s.visible(t0 + ms(i)) {
                if off.abs() < 0.5 {
                    seen.insert(id);
                }
            }
        }
        assert_eq!(seen.into_iter().collect::<Vec<_>>(), vec![1, 2, 3, 4]);
        // Turning back onto a workspace on that stretch retraces it.
        let at = t0 + ms(30);
        let mut slide2 = None;
        arm(&mut slide2, true, real.clone(), 1, 2, t0, W, None, Springy);
        arm(
            &mut slide2,
            true,
            real.clone(),
            2,
            3,
            t0 + ms(5),
            W,
            None,
            Springy,
        );
        arm(
            &mut slide2,
            true,
            real.clone(),
            3,
            4,
            t0 + ms(10),
            W,
            None,
            Springy,
        );
        arm(&mut slide2, true, real, 4, 3, at, W, None, Springy);
        let xs = walk(slide2.as_ref().unwrap(), at, 700, &[1, 2, 3, 4]);
        assert!(xs.iter().all(|&x| x <= 2.0 + 1e-9));
        assert_eq!(
            slide2.as_ref().unwrap().visible(at + ms(700)),
            vec![(3, 0.0)]
        );
    }

    #[test]
    fn next_switch_follows_the_real_row_after_an_insert() {
        // After the mid-row insert the picture holds B C X while the real row is
        // B X C. Once only X is on screen, a switch to C (the real next one) must
        // move toward higher indexes, not back across the stale C tile.
        let t0 = Instant::now();
        let mut slide = None;
        arm(&mut slide, true, vec![1, 2, 3], 3, 2, t0, W, None, Springy);
        let at = t0 + ms(40);
        arm(
            &mut slide,
            true,
            vec![1, 2, 9, 3],
            2,
            9,
            at,
            W,
            None,
            Springy,
        );
        let later = at + ms(600);
        assert_eq!(slide.as_ref().unwrap().visible(later), vec![(9, 0.0)]);
        arm(
            &mut slide,
            true,
            vec![1, 2, 9, 3],
            9,
            3,
            later,
            W,
            None,
            Springy,
        );
        let s = slide.as_ref().unwrap();
        let xs = walk(s, later, 600, &[2, 3, 9]);
        assert!(
            xs.windows(2).all(|w| w[1] >= w[0] - 1e-12),
            "moved backwards"
        );
        let mid = s.visible(later + ms(40));
        assert_eq!(mid.iter().map(|e| e.0).collect::<Vec<_>>(), vec![9, 3]);
        assert_eq!(s.visible(later + ms(600)), vec![(3, 0.0)]);
    }

    #[test]
    fn retarget_flood_stays_small_and_fast() {
        // A client asking for fullscreen over and over: each request makes a new
        // workspace next to the active one and switches to it, all within a frame
        // or two, while the previous one collapses.
        let t0 = Instant::now();
        let started = Instant::now();
        let mut slide = None;
        let mut prev = 2u64;
        arm(&mut slide, true, vec![1, 2, 3], 1, 2, t0, W, None, Springy);
        for k in 0..30_000u64 {
            let next = 100 + k;
            let at = t0 + Duration::from_micros(k / 10);
            arm(
                &mut slide,
                true,
                vec![1, prev, next, 3],
                prev,
                next,
                at,
                W,
                None,
                Springy,
            );
            let s = slide.as_ref().unwrap();
            assert!(
                s.row.len() <= MAX_AHEAD + MAX_BEHIND + 2,
                "row grew to {}",
                s.row.len()
            );
            prev = next;
        }
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
        // Still a working slide: it ends on the last workspace asked for.
        let end = t0 + ms(5_000);
        assert_eq!(slide.as_ref().unwrap().visible(end), vec![(prev, 0.0)]);
    }

    #[test]
    fn settled_slide_is_not_painted() {
        let t0 = Instant::now();
        let s = WsSlide::start(&[1, 2], 1, 2, t0, W, Some("DP-1".into())).unwrap();
        assert!(s.shows_on("DP-1", t0 + ms(50)));
        assert!(!s.shows_on("HDMI-A-1", t0 + ms(50)));
        assert!(!s.shows_on("DP-1", t0 + ms(2000)));
        let all = WsSlide::start(&[1, 2], 1, 2, t0, W, None).unwrap();
        assert!(all.shows_on("HDMI-A-1", t0 + ms(50)));
    }

    #[test]
    fn desktop_retarget_drops_the_picker_gap() {
        let t = Instant::now();
        let mut s = WsSlide::picker(None, vec![1, 2, 3], 0, 1, t, None, Smooth);
        assert!(s.retarget(&[1, 2, 3], 2, 1, t + ms(40), W, None));
        assert!(s.departure.is_none());
    }

    #[test]
    fn picker_reverses_across_a_collapsing_empty_slot() {
        let t = Instant::now();
        let at = t + ms(50).mul_f64(crate::scene::animation_scale());
        for (target, active, back) in [(0, 0, 1), (2, 1, 0)] {
            let first = WsSlide::picker(None, vec![1, 2, 3], 1, target, t, None, Smooth);
            let x = first.offset(at).0 as f32;
            let gap = first.departing_slot(x).unwrap();
            let reverse =
                WsSlide::picker(Some(&first), vec![1, 3, 4], active, back, at, None, Smooth);
            let y = reverse.offset(at).0 as f32;
            assert_eq!(reverse.departing_slot(y), Some(gap));
            for i in [0, 1] {
                let old = active as f32 + x + gap.shift(active, i);
                let new = back as f32 + y + gap.shift(back, i);
                assert!((old - new).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn picker_keeps_neighbours_and_reverses_after_compaction() {
        let t = Instant::now();
        let scale = crate::scene::animation_scale();
        let at = t + ms(30).mul_f64(scale);
        let s = WsSlide::picker(
            None,
            vec![1, 2, 3, 4],
            1,
            3,
            t,
            Some("DP-1".into()),
            Springy,
        );
        assert!(s.shows_on("DP-1", at));
        assert!(!s.shows_on("HDMI-1", at));
        assert_eq!(s.visible(at)[1].0, 3);
        assert_eq!(
            s.departing_slot(-2.0),
            Some(DepartingSlot {
                index: 1,
                id: 2,
                size: 1.0
            })
        );
        assert_eq!(
            s.departing_slot(-1.0),
            Some(DepartingSlot {
                index: 1,
                id: 2,
                size: 0.5
            })
        );
        assert_eq!(s.departing_slot(0.0), None);
        assert_eq!(s.departing_slot(0.1), None);
        let (x, v) = s.sample(at);
        let back = WsSlide::picker(Some(&s), vec![2, 3, 4, 5], 2, 0, at, None, Springy);
        let (x2, v2) = back.sample(at);
        assert!((x2 - (x - 1.0)).abs() < 1e-8);
        assert!((v2 - v).abs() < 1e-8);
        assert_eq!(back.offset(t + ms(2000).mul_f64(scale)), (0.0, 0.0));
    }

    #[test]
    fn settles_and_reports_exact_target() {
        let t0 = Instant::now();
        let s = WsSlide::start(&[1, 2, 3], 3, 1, t0, W, None).unwrap();
        assert!(!s.settled(t0 + ms(100)));
        assert!(s.settled(t0 + ms(2000)));
        assert_eq!(s.sample(t0 + ms(2000)), (0.0, 0.0));
        assert_eq!(s.visible(t0 + ms(2000)), vec![(1, 0.0)]);
    }

    #[test]
    fn held_slide_follows_the_fingers_and_never_settles() {
        let t0 = Instant::now();
        let mut s = WsSlide::hold(vec![1, 2, 3], 1.0, t0, None).unwrap();
        assert!(s.held());
        assert_eq!(s.visible(t0), vec![(2, 0.0)]);
        s.set_held(1.25, 3.0);
        assert_eq!(s.sample(t0 + ms(5000)), (1.25, 3.0));
        assert!(!s.settled(t0 + ms(5000)));
        let v = s.visible(t0);
        assert_eq!(v.iter().map(|e| e.0).collect::<Vec<_>>(), vec![2, 3]);
        assert!((v[0].1 + 0.25).abs() < 1e-12);
        // Bounded to the row.
        s.set_held(7.0, 0.0);
        assert_eq!(s.sample(t0).0, 2.0);
        s.set_held(f64::NAN, 0.0);
        assert_eq!(s.sample(t0).0, 2.0);
        assert!(WsSlide::hold(Vec::new(), 0.0, t0, None).is_none());
    }

    #[test]
    fn release_hands_the_velocity_to_the_spring() {
        let t0 = Instant::now();
        let mut s = WsSlide::hold(vec![1, 2, 3], 1.0, t0, None).unwrap();
        s.set_held(1.3, -4.0);
        s.release(1, -4.0, t0, W);
        assert!(!s.held());
        let (x, v) = s.sample(t0);
        assert!((x - 1.3).abs() < 1e-12);
        assert!((v + 4.0).abs() < 1e-9);
        let xs = walk(&s, t0, 600, &[1, 2, 3]);
        assert!(
            xs.iter().all(|&x| x >= 1.0 - 1e-9),
            "spring passed the target"
        );
        assert!(s.settled(t0 + ms(600)));
        assert_eq!(s.visible(t0 + ms(600)), vec![(2, 0.0)]);
    }

    #[test]
    fn switch_from_a_held_slide_keeps_the_picture() {
        // The swipe passed half way to 3 and the switch to it retargets.
        let t0 = Instant::now();
        let mut slide = WsSlide::hold(vec![1, 2, 3], 1.0, t0, Some("DP-1".into()));
        slide.as_mut().unwrap().set_held(1.6, 2.0);
        let before = slide.as_ref().unwrap().visible(t0);
        arm(
            &mut slide,
            true,
            vec![1, 2, 3],
            2,
            3,
            t0,
            W,
            Some("DP-1".into()),
            Springy,
        );
        let s = slide.as_ref().unwrap();
        assert!(!s.held());
        same_picture(&s.visible(t0), &before);
        assert!((s.sample(t0).1 - 2.0).abs() < 1e-9);
        walk(s, t0, 600, &[2, 3]);
        assert_eq!(s.visible(t0 + ms(600)), vec![(3, 0.0)]);
        assert_eq!(s.slot_of(3), Some(2));
        assert_eq!(s.id_at(0), Some(1));
    }

    #[test]
    fn switch_on_release_starts_at_the_release_velocity() {
        // The last update moved fast, but the fingers slowed before lifting. The
        // release puts its own velocity in before the switch retargets, so the
        // spring starts at that, not at the last update's.
        let t0 = Instant::now();
        let mut slide = WsSlide::hold(vec![1, 2, 3], 1.0, t0, None);
        slide.as_mut().unwrap().set_held(1.6, 9.0);
        slide.as_mut().unwrap().set_held(1.6, 0.5);
        arm(&mut slide, true, vec![1, 2, 3], 2, 3, t0, W, None, Springy);
        let (x, v) = slide.as_ref().unwrap().sample(t0);
        assert!((x - 1.6).abs() < 1e-12);
        assert!((v - 0.5).abs() < 1e-9, "{v}");
    }

    #[test]
    fn take_over_of_a_jump_keeps_the_picture() {
        // A switch from 1 to 4 is mid-flight, so 1 and 4 share the screen. A swipe
        // that takes it over must keep showing 1 and 4, not 3 where 1 was.
        let t0 = Instant::now();
        let real = vec![1, 2, 3, 4, 5];
        let mut slide = None;
        arm(&mut slide, true, real.clone(), 1, 4, t0, W, None, Springy);
        let at = t0 + ms(40);
        let before = slide.as_ref().unwrap().visible(at);
        assert_eq!(before.iter().map(|e| e.0).collect::<Vec<_>>(), vec![1, 4]);
        let mut held = slide
            .as_ref()
            .unwrap()
            .take_over(&real, 4, at, None)
            .unwrap();
        assert!(held.held());
        same_picture(&held.visible(at), &before);
        // The real row goes on past 4, and 2 and 3 stay out of the picture.
        assert_eq!(held.slot_of(5), Some(2));
        assert_eq!(held.slot_of(2), None);
        assert_eq!(held.last_slot(), 2);
        held.set_held(2.0, 0.0);
        assert_eq!(held.visible(at), vec![(5, 0.0)]);

        // Backwards: 4 to 1 mid-flight, then 5 lies past 4 on the right.
        let mut slide = None;
        arm(&mut slide, true, real.clone(), 4, 1, t0, W, None, Springy);
        let before = slide.as_ref().unwrap().visible(at);
        let held = slide
            .as_ref()
            .unwrap()
            .take_over(&real, 1, at, Some("DP-1".into()))
            .unwrap();
        same_picture(&held.visible(at), &before);
        assert_eq!(held.only_output.as_deref(), Some("DP-1"));

        // 1 to 4, then 4 to 3 while 1 and 4 still share the screen: the slide
        // heads for 3 past the 1, and the held slide keeps 3 there.
        let mut slide = None;
        arm(&mut slide, true, real.clone(), 1, 4, t0, W, None, Springy);
        arm(
            &mut slide,
            true,
            real.clone(),
            4,
            3,
            t0 + ms(20),
            W,
            None,
            Springy,
        );
        let before = slide.as_ref().unwrap().visible(at);
        assert_eq!(before.iter().map(|e| e.0).collect::<Vec<_>>(), vec![1, 4]);
        let held = slide
            .as_ref()
            .unwrap()
            .take_over(&real, 3, at, None)
            .unwrap();
        same_picture(&held.visible(at), &before);
        assert_eq!(held.slot_of(3), Some(0));
        assert_eq!(held.slot_of(5), Some(3));

        // A settled slide shows one tile: the held slide spans the real row.
        let settled = WsSlide::start(&real, 1, 2, t0, W, None).unwrap();
        let held = settled.take_over(&real, 2, t0 + ms(2000), None).unwrap();
        assert_eq!(held.visible(t0 + ms(2000)), vec![(2, 0.0)]);
        assert_eq!(held.last_slot(), 4);
        // Nothing on screen is a workspace any more: no picture to keep.
        assert!(settled.take_over(&[7, 8], 7, t0 + ms(2000), None).is_none());
    }

    #[test]
    fn bad_numbers_settle_instead_of_animating_forever() {
        let t0 = Instant::now();
        let s = Spring::new(
            f64::NAN,
            f64::INFINITY,
            1.0,
            t0,
            Motion {
                omega: f64::NAN,
                zeta: f64::NAN,
            },
        );
        assert!(s.settled(t0));
        let s = Spring::new(0.0, 0.0, 1.0, t0, Motion::critical(-5.0));
        // A nonsense stiffness clamps to a tiny positive one: slow, but finite.
        assert!(s.sample(t0 + ms(10)).0.is_finite());
        // A nonsense damping ratio reads as critical: no bounce.
        for zeta in [f64::NAN, 0.0, -1.0, 7.0] {
            let s = Spring::new(
                0.0,
                0.0,
                1.0,
                t0,
                Motion {
                    omega: WS_SLIDE_OMEGA,
                    zeta,
                },
            );
            for i in 0..400 {
                assert!(s.sample(t0 + ms(i)).0 <= 1.0 + 1e-12, "{zeta}");
            }
        }
        let s = Spring::new(0.0, f64::NAN, 1.0, t0, B);
        assert!(s.sample(t0 + ms(10)).0.is_finite());
    }

    #[test]
    fn a_curve_glides_over_the_spring_settle_time() {
        use crate::easing::Curve;
        let t0 = Instant::now();
        let mut slide = None;
        arm(
            &mut slide,
            true,
            vec![1, 2],
            1,
            2,
            t0,
            W,
            None,
            Curve::Smooth,
        );
        let s = slide.as_ref().unwrap();
        assert_eq!(s.sample(t0).0, 0.0);
        // 10 / omega = 250 ms; half way in time is Smooth's value at 0.5.
        let (mid, v) = s.sample(t0 + ms(125));
        assert!((mid - Curve::Smooth.ease(0.5)).abs() < 1e-6, "{mid}");
        assert!(v > 0.0);
        assert!(!s.settled(t0 + ms(249)));
        assert!(s.settled(t0 + ms(250)));
        assert_eq!(s.sample(t0 + ms(250)), (1.0, 0.0));
        // Linear moves at constant speed: four workspaces a second.
        let mut lin = None;
        arm(&mut lin, true, vec![1, 2], 1, 2, t0, W, None, Curve::Linear);
        let (x, v) = lin.as_ref().unwrap().sample(t0 + ms(100));
        assert!((x - 0.4).abs() < 1e-6 && (v - 4.0).abs() < 1e-3, "{x} {v}");
    }

    #[test]
    fn a_curve_retarget_starts_from_the_picture() {
        use crate::easing::Curve;
        let t0 = Instant::now();
        let mut slide = None;
        arm(
            &mut slide,
            true,
            vec![1, 2, 3],
            1,
            2,
            t0,
            W,
            None,
            Curve::EaseInOut,
        );
        let at = t0 + ms(100);
        let before = slide.as_ref().unwrap().sample(at).0;
        arm(
            &mut slide,
            true,
            vec![1, 2, 3],
            2,
            3,
            at,
            W,
            None,
            Curve::EaseInOut,
        );
        let s = slide.as_ref().unwrap();
        assert!(
            (s.sample(at).0 - before).abs() < 1e-9,
            "no jump on a retarget"
        );
        assert!(s.settled(at + ms(250)));
        assert_eq!(s.id_at(s.sample(at + ms(250)).0 as usize), Some(3));
    }

    #[test]
    fn a_swipe_release_keeps_the_spring_under_any_curve() {
        use crate::easing::Curve;
        let t0 = Instant::now();
        let mut s = WsSlide::hold(vec![1, 2], 0.3, t0, None).unwrap();
        s.ease_on(Curve::Linear, t0, W);
        assert_eq!(s.sample(t0).0, 0.3, "a held slide follows the fingers");
        s.release(1, 2.0, t0, W);
        let (_, v) = s.sample(t0);
        assert!((v - 2.0).abs() < 1e-9, "the fingers' velocity carries on");
    }

    #[test]
    fn springy_step_bounces_once_and_settles() {
        let t0 = Instant::now();
        let s = Spring::new(0.0, 0.0, 1.0, t0, B);
        let samples: Vec<f64> = (0..=1200)
            .map(|i| s.sample(t0 + Duration::from_micros(i * 250)).0)
            .collect();
        let (peak_i, peak) = samples
            .iter()
            .copied()
            .enumerate()
            .fold((0, f64::MIN), |a, (i, x)| if x > a.1 { (i, x) } else { a });
        // 5.4 % of a screen past the target, about 107 ms in: pi / (omega sqrt(1 - zeta^2)).
        assert!(
            (peak - (1.0 + crate::easing::spring_overshoot())).abs() < 1e-4,
            "peak {peak}"
        );
        assert!((1.05..1.06).contains(&peak), "peak {peak}");
        let peak_ms = peak_i as f64 * 0.25;
        assert!((100.0..115.0).contains(&peak_ms), "peak at {peak_ms} ms");
        // Rising until then, and no dip of more than 0.3 % (6 px on 1920) after.
        for w in samples[..=peak_i].windows(2) {
            assert!(w[1] >= w[0] - 1e-12);
        }
        let dip = samples[peak_i..].iter().copied().fold(f64::MAX, f64::min);
        assert!(dip > 0.997, "dip {dip}");
        // Comes to rest a little after the critically damped one.
        assert!(!s.settled(t0 + ms(200)));
        assert!(s.settled(t0 + ms(320)));
    }

    #[test]
    fn springy_retarget_keeps_position_and_velocity() {
        let t0 = Instant::now();
        let a = Spring::new(0.0, 0.0, 1.0, t0, B);
        for at_ms in [20, 60, 100, 150] {
            let at = t0 + ms(at_ms);
            let (x, v) = a.sample(at);
            let b = Spring::new(x, v, 2.0, at, B);
            let (x2, v2) = b.sample(at);
            assert!((x - x2).abs() < 1e-12, "{at_ms}");
            assert!((v - v2).abs() < 1e-9, "{at_ms}: {v} vs {v2}");
        }
    }

    #[test]
    fn springy_burst_keeps_its_speed() {
        // Key repeat at 30 ms: every retarget carries the velocity on.
        let t0 = Instant::now();
        let row: Vec<u64> = (1..=6).collect();
        let mut slide = None;
        let mut at = t0;
        for (from, to) in [(1, 2), (2, 3), (3, 4), (4, 5)] {
            let before = slide.as_ref().map(|s: &WsSlide| s.sample(at));
            arm(
                &mut slide,
                true,
                row.clone(),
                from,
                to,
                at,
                B,
                None,
                Springy,
            );
            if let Some((x, v)) = before {
                let (x2, v2) = slide.as_ref().unwrap().sample(at);
                assert!(
                    (x - x2).abs() < 1e-9 && (v - v2).abs() < 1e-6,
                    "{to}: {v} vs {v2}"
                );
            }
            at += ms(30);
        }
        let s = slide.as_ref().unwrap();
        assert!(s.settled(at + ms(600)));
        assert_eq!(s.sample(at + ms(600)), (4.0, 0.0));
    }

    #[test]
    fn springy_nearer_target_bounces_no_further_than_allowed() {
        let t0 = Instant::now();
        let a = Spring::new(0.0, 0.0, 3.0, t0, B);
        let at = t0 + ms(30);
        let (x, v) = a.sample(at);
        let b = Spring::new(x, v, 2.0, at, B);
        // Position stays; the speed drops to what the cap allows.
        assert!((b.sample(at).0 - x).abs() < 1e-12);
        let limit = max_overshoot(x - 2.0, B.zeta);
        let peak = (0..2000)
            .map(|i| b.sample(at + Duration::from_micros(i * 250)).0)
            .fold(f64::MIN, f64::max);
        assert!(peak > 2.0, "still bounces");
        assert!(
            peak - 2.0 <= limit + 1e-6,
            "passed by {} > {limit}",
            peak - 2.0
        );
        assert!(limit < 0.09);
    }

    #[test]
    fn springy_flick_is_capped_and_a_gentle_release_is_not() {
        let t0 = Instant::now();
        let mut s = WsSlide::hold(vec![1, 2], 0.6, t0, None).unwrap();
        s.release(1, 3.0, t0, B);
        assert!(
            (s.sample(t0).1 - 3.0).abs() < 1e-9,
            "a normal release keeps the fingers' speed"
        );
        let mut f = WsSlide::hold(vec![1, 2], 0.6, t0, None).unwrap();
        f.release(1, 40.0, t0, B);
        let (_, v) = f.sample(t0);
        assert!(v > 3.0 && v < 40.0, "{v}");
        let peak = (0..2000)
            .map(|i| f.sample(t0 + Duration::from_micros(i * 250)).0)
            .fold(f64::MIN, f64::max);
        assert!(peak - 1.0 <= max_overshoot(-0.4, B.zeta) + 1e-6, "{peak}");
    }

    #[test]
    fn overshoot_matches_a_sampled_peak() {
        let (w, z) = (WS_SLIDE_OMEGA, crate::easing::SPRING_ZETA);
        for (c1, v0) in [
            (-1.0, 0.0),
            (-1.0, 10.0),
            (-0.3, 20.0),
            (0.5, 8.0),
            (2.0, -30.0),
            (-0.2, -5.0),
        ] {
            let sampled = (0..20_000)
                .map(|i| -underdamped(c1, v0, w, z, i as f64 * 5e-5).0 * f64::signum(c1))
                .fold(0.0, f64::max);
            let closed = overshoot(c1, v0, w, z);
            assert!(
                (sampled - closed).abs() < 1e-6,
                "{c1} {v0}: {sampled} vs {closed}"
            );
        }
    }

    #[test]
    fn slide_motion_bounces_only_under_springy() {
        use crate::easing::Curve;
        assert_eq!(
            slide_motion(Curve::Springy).zeta,
            crate::easing::SPRING_ZETA
        );
        for c in [Curve::Smooth, Curve::EaseInOut, Curve::Linear] {
            assert_eq!(slide_motion(c).zeta, 1.0);
        }
        // And takes its longer time there.
        let slower = slide_motion(Curve::Smooth).omega / slide_motion(Curve::Springy).omega;
        assert!((slower - crate::easing::SPRING_STRETCH).abs() < 1e-9);
    }
}
