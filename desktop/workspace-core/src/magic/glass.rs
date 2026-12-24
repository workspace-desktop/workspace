//! The uneven glass around the selection. wave.frag draws it from smooth
//! noise. This is the part that has a memory: two swells that wander around
//! the edge, and the push of a hand that drags it.
use std::hash::{BuildHasher, RandomState};

type Size = [f32; 2];
/// How long the push of a drag takes to come and to ease off, in seconds. Both
/// are far longer than a frame, or the light would flicker with every step.
const COME: f32 = 0.1;
const EASE: f32 = 0.4;
/// The speed of a drag is the mean of about this many seconds, so a hand that
/// trembles by a pixel does not count as a new direction.
const MEAN: f32 = 0.1;
/// A drag at this speed, in logical pixels a second, pushes with two thirds.
const BRISK: f32 = 450.;

// A larger bend needs longer patches. Otherwise a line of text folds over
// itself, so change these together and look at a page of text.
/// The strongest pull away from the edge and along it, in logical pixels.
const OUTWARD: f32 = 40.;
const ASIDE: f32 = 20.;
/// How rare a strong stretch is, and how long one is in logical pixels.
const CALM: f32 = 0.68;
const PATCH: f32 = 150.;
/// How fast a swell can run along the edge, in logical pixels a second.
const RUN: f32 = 110.;

/// What the shader needs. It is the same on every screen, so a selection
/// across two of them has no seam.
#[derive(Clone, Copy, Default)]
pub(super) struct Field {
    pub time: f32,
    pub seed: [f32; 2],
    pub look: [f32; 4],
    pub swells: [f32; 9],
}

pub(super) struct Glass {
    seed: u32,
    clock: f32,
    /// Where the two swells are, as a part of the way around the edge.
    places: [f32; 2],
    /// Where a drag pushes, from the center of the selection, and how much.
    push: [f32; 3],
    /// Where that place is going.
    aim: [f32; 2],
    /// How fast the edges move, and where the whole selection goes.
    speed: f32,
    going: [f32; 2],
}

impl Glass {
    /// Every one is different.
    pub fn new() -> Self {
        Self::seeded(random())
    }

    pub fn seeded(seed: u32) -> Self {
        let first = chance(seed, 3);
        Self {
            seed,
            clock: 0.,
            places: [first, first + 0.3 + 0.4 * chance(seed, 4)],
            push: [0.; 3],
            aim: [0.; 2],
            speed: 0.,
            going: [0.; 2],
        }
    }

    pub fn step(&mut self, seconds: f32, size: Size) {
        let part = |time: f32| 1. - (-seconds / time).exp();
        let goal = 1. - (-self.speed / BRISK).exp();
        let time = if goal > self.push[2] { COME } else { EASE };
        self.push[2] += (goal - self.push[2]) * part(time);
        // The place slides. When a drag turns around it crosses the middle of
        // the selection, so the light fades on one side and comes on the other.
        for (place, aim) in self.push.iter_mut().zip(self.aim) {
            *place += (aim - *place) * part(COME);
        }
        let fade = 1. - part(MEAN);
        self.speed *= fade;
        self.going = self.going.map(|v| v * fade);
        self.clock += seconds;
        let around = (2. * (size[0] + size[1])).max(1.);
        for (i, place) in (1..).zip(&mut self.places) {
            let v = drift(self.seed, 8 * i, self.clock * 0.22);
            // The quarter around zero is a stop.
            let v = v.signum() * (v.abs() - 0.25).max(0.) / 0.75;
            *place = (*place + v * RUN * seconds / around).rem_euclid(1.);
        }
    }

    /// The selection went from `old` to `new` with the pointer at `hand`.
    /// The glass gives way where the edge moves.
    pub fn pushed(&mut self, old: [f32; 4], new: [f32; 4], hand: [f32; 2]) {
        let half = [new[2] / 2., new[3] / 2.];
        let first = [new[0] - old[0], new[1] - old[1]];
        let last = [0, 1].map(|i| first[i] + new[i + 2] - old[i + 2]);
        let moved = first.iter().chain(&last).fold(0_f32, |a, v| a.max(v.abs()));
        self.speed = (self.speed + moved / MEAN).min(10. * BRISK);
        if (0..2).all(|i| (first[i] - last[i]).abs() < 0.5) {
            // All of it moves, and the side in front gives way.
            for (v, d) in self.going.iter_mut().zip(first) {
                *v = (*v + d / MEAN).clamp(-10. * BRISK, 10. * BRISK);
            }
            let most = self.going[0].abs().max(self.going[1].abs());
            if most > 30. {
                self.aim = [0, 1].map(|i| half[i] * self.going[i] / most);
            }
        } else {
            self.going = [0.; 2];
            self.aim = [0, 1].map(|i| match (first[i].abs() > 0.5, last[i].abs() > 0.5) {
                (true, false) => -half[i],
                (false, true) => half[i],
                _ => (hand[i] - new[i] - half[i]).clamp(-half[i], half[i]),
            });
        }
        if self.push[2] < 0.02 {
            // Nobody sees the push yet, so it can start at the right place.
            self.push[..2].copy_from_slice(&self.aim);
        }
    }

    /// Whether a drag still moves the glass. It needs every frame then.
    pub fn stirred(&self) -> bool {
        self.push[2] > 0.01 || self.speed > 10.
    }

    pub fn field(&self, size: Size) -> Field {
        // A small selection gets small patches, and bends less with them.
        let patch = (0.24 * (size[0] + size[1])).clamp(75., PATCH);
        let part = patch / PATCH;
        let mut swells = [0.; 9];
        for (i, &place) in self.places.iter().enumerate() {
            let [x, y] = on_edge(place, size);
            let power = 0.5 + 0.5 * drift(self.seed, 32 * (i as u32 + 1), self.clock * 0.3);
            // The first never fades, so some part of the edge is always alive.
            let power = if i == 0 { 0.6 + 0.4 * power } else { power };
            swells[3 * i..3 * i + 3].copy_from_slice(&[x, y, power]);
        }
        swells[6..].copy_from_slice(&self.push);
        Field {
            time: self.clock,
            seed: cut(self.seed),
            look: [OUTWARD * part, CALM, patch, ASIDE * part],
            swells,
        }
    }

    #[cfg(test)]
    pub fn clock(&self) -> f32 {
        self.clock
    }
}

fn random() -> u32 {
    RandomState::new().hash_one(0u8) as u32
}

/// Where in the endless field of wave.frag a piece is cut out.
fn cut(seed: u32) -> [f32; 2] {
    [1, 2].map(|n| 200. * chance(seed, n))
}

/// A new piece, for the water behind the comet.
pub(super) fn seed() -> [f32; 2] {
    cut(random())
}

/// A number from 0 to 1 that looks random and is always the same for `n`.
fn chance(seed: u32, n: u32) -> f32 {
    let mut h = seed.wrapping_add(n).wrapping_mul(0x9E37_79B1);
    h = (h ^ (h >> 15)).wrapping_mul(0x85EB_CA77);
    h = (h ^ (h >> 13)).wrapping_mul(0xC2B2_AE3D);
    (h ^ (h >> 16)) as f32 / u32::MAX as f32
}

/// A smooth walk between -1 and 1. Every `line` is another one.
fn drift(seed: u32, line: u32, t: f32) -> f32 {
    let seed = seed ^ line.wrapping_mul(0x27D4_EB2F);
    let (n, f) = (t.floor(), t.fract());
    let at = |n: u32| chance(seed, n) * 2. - 1.;
    let (a, b) = (at(n as u32), at((n as u32).wrapping_add(1)));
    a + (b - a) * f * f * (3. - 2. * f)
}

/// The point that lies `part` of the way around the edge, from the center.
fn on_edge(part: f32, [w, h]: Size) -> [f32; 2] {
    let mut way = part.rem_euclid(1.) * 2. * (w + h);
    for (x, y, dx, dy, side) in [
        (-w, -h, 1., 0., w),
        (w, -h, 0., 1., h),
        (w, h, -1., 0., w),
        (-w, h, 0., -1., h),
    ] {
        if way <= side {
            return [x / 2. + dx * way, y / 2. + dy * way];
        }
        way -= side;
    }
    [-w / 2., -h / 2.]
}

#[cfg(test)]
mod tests {
    use super::*;
    const SIZE: Size = [560., 320.];

    #[test]
    fn swells_stay_on_the_edge_wander_both_ways_and_rest() {
        let (mut forth, mut back, mut rest) = (0, 0, 0);
        for seed in 0..20 {
            let mut glass = Glass::seeded(seed);
            for _ in 0..1200 {
                let before = glass.places[0];
                glass.step(0.05, SIZE);
                let f = glass.field(SIZE);
                for s in f.swells[..6].chunks(3) {
                    let gap = (s[0].abs() - 280.).abs().min((s[1].abs() - 160.).abs());
                    assert!(gap < 0.01 && s[0].abs() < 280.1 && s[1].abs() < 160.1);
                    assert!((0. ..=1.).contains(&s[2]));
                }
                let way = (glass.places[0] - before + 0.5).rem_euclid(1.) - 0.5;
                assert!(way.abs() * 1760. <= RUN * 0.05 * 1.01);
                match way {
                    w if w > 1e-6 => forth += 1,
                    w if w < -1e-6 => back += 1,
                    _ => rest += 1,
                }
            }
        }
        for n in [forth, back, rest] {
            assert!(n > 2400, "{forth} {back} {rest}");
        }
    }

    #[test]
    fn every_opening_is_another_glass() {
        let [a, b] = [0; 2].map(|_| Glass::new().field(SIZE).seed);
        assert_ne!(a, b);
        assert!(a.iter().chain(&b).all(|s| (0. ..=200.).contains(s)));
    }

    /// A drag at 125 steps a second. Returns the push after every step.
    fn drag(glass: &mut Glass, steps: usize, step: impl Fn(usize) -> [f32; 4]) -> Vec<[f32; 3]> {
        let mut old = [100., 100., 400., 200.];
        (0..steps)
            .map(|n| {
                glass.step(0.008, [old[2], old[3]]);
                let by = step(n);
                let new = [0, 1, 2, 3].map(|i| old[i] + by[i]);
                glass.pushed(old, new, [new[0] + new[2], new[1] + new[3] / 2.]);
                old = new;
                glass.push
            })
            .collect()
    }

    #[test]
    fn a_drag_pushes_where_the_edge_moves_and_eases_off() {
        // The right edge, the top left corner, the whole selection.
        let cases = [
            ([4., 0.], [0., 0.], [1., 0.]),
            ([4., 4.], [-4., -4.], [-1., -1.]),
            ([0., 0.], [4., 1.], [1., 0.25]),
        ];
        for (grow, go, side) in cases {
            let mut glass = Glass::seeded(1);
            let [x, y, p] = *drag(&mut glass, 100, |_| [go[0], go[1], grow[0], grow[1]])
                .last()
                .unwrap();
            let size = [400. + 100. * grow[0], 200. + 100. * grow[1]];
            let at = [x / size[0] * 2., y / size[1] * 2.];
            assert!(p > 0.5 && p < 0.9 && glass.stirred(), "{p}");
            let off = (at[0] - side[0]).abs().max((at[1] - side[1]).abs());
            assert!(off < 0.12, "{at:?} {side:?}");
            for _ in 0..80 {
                glass.step(0.05, SIZE);
            }
            assert!(glass.push[2] < 0.001 && !glass.stirred());
        }
        let mut glass = Glass::seeded(1);
        glass.pushed(
            [100., 100., 400., 200.],
            [4000., 100., 50., 50.],
            [f32::INFINITY, 0.],
        );
        glass.step(0.1, SIZE);
        assert!(glass.push[2] < 1. && glass.push.iter().all(|n| n.is_finite()));
    }

    #[test]
    fn the_push_never_jumps_when_the_hand_trembles_or_turns_around() {
        // To the right with a tremble of one pixel, then back to the left.
        let mut glass = Glass::seeded(1);
        let seen = drag(&mut glass, 240, |n| {
            let x = if n < 120 { 5. } else { -5. };
            [x, [0., 1., 0., -1.][n % 4], 0., 0.]
        });
        for pair in seen.windows(2).skip(5) {
            let [a, b] = [pair[0], pair[1]];
            assert!((a[0] - b[0]).hypot(a[1] - b[1]) < 35., "{a:?} {b:?}");
            assert!((a[2] - b[2]).abs() < 0.06, "{a:?} {b:?}");
        }
        // The tremble alone never moves it to a corner.
        assert!(seen[40..115].iter().all(|p| p[1].abs() < 12.));
        assert!(seen[115][0] > 180. && seen[239][0] < -180.);
    }

    #[test]
    fn a_tiny_selection_bends_less_and_stays_finite() {
        let mut glass = Glass::seeded(7);
        for size in [[1., 1.], [160., 90.], [65536., 65536.]] {
            glass.step(0.05, size);
            let f = glass.field(size);
            assert!((75. ..=PATCH).contains(&f.look[2]));
            assert!(f.swells.iter().chain(&f.look).all(|n| n.is_finite()));
        }
        assert!(glass.field([160., 90.]).look[0] < 30.);
    }
}
