//! How the W moves. A state picks a clip, and everything lively is added on
//! top with springs. Each spring keeps its speed, so a state can change at
//! any moment without a jump. All of it is solved for the time that passed,
//! and the same seed always gives the same movement.
use cgmath::{Deg, InnerSpace, Matrix4, Quaternion, Rotation3, Vector3, Vector4, Zero};
use std::time::{Duration, Instant};

pub(super) const DATA: &[u8] = include_bytes!("w.bin");
/// Parts of w.bin: frames, draws, vertices, indices and the brush marks.
pub(super) fn offset(block: usize) -> usize {
    let i = 4 * block;
    u32::from_le_bytes(DATA[i..i + 4].try_into().unwrap()) as usize
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Node {
    pub t: Vector3<f32>,
    pub q: Quaternion<f32>,
    pub s: Vector3<f32>,
}

impl Node {
    fn matrix(self) -> Matrix4<f32> {
        Matrix4::from_translation(self.t)
            * Matrix4::from(self.q)
            * Matrix4::from_nonuniform_scale(self.s.x, self.s.y, self.s.z)
    }
}

const ROOT: usize = 0;
const CROWN: usize = 2;
const KEEL: usize = 3;
pub(super) const SEAM: usize = 4;
pub(super) const SPARK: usize = 5;
const PILL: usize = 6;
pub(super) const LIGHT: usize = 7;

/// Whole, both shells, the orange cap, the base, the line of light, the
/// spark, the folded pill and the light channels described in RENDERER.md.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) struct Pose(pub [Node; 8]);

impl Pose {
    fn read(frame: usize) -> Self {
        Self(std::array::from_fn(|i| {
            let at = offset(0) + (frame * 8 + i) * 20;
            let [x, y, z, a, b, c, d, u, v, w] = std::array::from_fn(|k| {
                let j = at + k * 2;
                i16::from_le_bytes([DATA[j], DATA[j + 1]]) as f32 / 4096.
            });
            Node {
                t: Vector3::new(x, y, z),
                q: Quaternion::new(d, a, b, c).normalize(),
                s: Vector3::new(u, v, w),
            }
        }))
    }

    pub fn matrices(self) -> [Matrix4<f32>; 8] {
        let mut m = self.0.map(Node::matrix);
        m[1] = m[0] * m[1];
        for i in 2..=6 {
            m[i] = m[if i <= 3 { 1 } else { 0 }] * m[i];
        }
        m
    }

    fn mix(self, other: Self, k: f32) -> Self {
        if k <= 0. {
            return self;
        }
        if k >= 1. {
            return other;
        }
        let mut result = self;
        for (n, b) in result.0.iter_mut().zip(other.0) {
            n.t += (b.t - n.t) * k;
            n.q = n.q.slerp(b.q, k);
            n.s += (b.s - n.s) * k;
        }
        // The gleam starts over from zero. It must not run backwards.
        let (a, b) = (self.0[LIGHT].t.z, other.0[LIGHT].t.z);
        if (b - a).abs() > 0.2 {
            result.0[LIGHT].t.z = if k < 0.5 { a } else { b };
        }
        result
    }

    /// The same pose seen in a mirror: a look to the right becomes one to the left.
    fn mirrored(mut self) -> Self {
        for n in &mut self.0[..LIGHT] {
            n.t.x = -n.t.x;
            n.q = Quaternion::new(n.q.s, n.q.v.x, -n.q.v.y, -n.q.v.z);
        }
        self
    }

    /// Fold the pose towards the pill. 0 is awake and 1 is put away.
    fn folded(mut self, fold: f32) -> Self {
        if fold <= 0. {
            return self;
        }
        let away = Clip::Fold.sample(fold);
        if fold >= 1. {
            return away;
        }
        let rest = Clip::Fold.sample(0.);
        let shut = (1. - 2.5 * fold).max(0.);
        for (i, n) in self.0.iter_mut().enumerate() {
            let (a, r) = (away.0[i], rest.0[i]);
            if i == LIGHT {
                n.t.x += a.t.x - r.t.x;
                n.t.y += a.t.y - r.t.y;
                n.s.x *= shut;
                n.s.y *= shut;
                continue;
            }
            n.t += a.t - r.t;
            n.q = a.q * r.q.conjugate() * n.q;
            for k in 0..3 {
                n.s[k] = if i == SPARK {
                    n.s[k] * shut
                } else if r.s[k] > 0.01 {
                    n.s[k] * a.s[k] / r.s[k]
                } else {
                    n.s[k] + a.s[k]
                };
            }
        }
        self.mix(away, ease(2. * fold - 1.))
    }

    /// Whether a point of the picture, from -1 to 1, is on the W itself.
    /// The gap, the corners and the light let clicks through.
    pub fn contains(self, x: f32, y: f32) -> bool {
        let matrices = self.matrices();
        let mut start = offset(3);
        for draw in DATA[offset(1)..offset(2)].chunks_exact(4) {
            let i = draw[0] as usize;
            let n = u16::from_le_bytes([draw[2], draw[3]]) as usize;
            let triangles = &DATA[start..start + 2 * n];
            start += 2 * n;
            if !matches!(i, 2 | 3 | PILL) || self.0[i].s.y < 0.0001 {
                continue;
            }
            let point = |bytes: &[u8]| {
                let base = offset(2) + 16 * u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
                let axis = |k: usize| {
                    i16::from_le_bytes([DATA[base + k], DATA[base + k + 1]]) as f32 / 16384.
                };
                let v = matrices[i] * Vector4::new(axis(0), axis(2), axis(4), 1.);
                let scale = (178. / 36.) / (8. - v.z);
                (v.x * scale - x, v.y * scale - y)
            };
            for t in triangles.chunks_exact(6) {
                let (a, b, c) = (point(t), point(&t[2..]), point(&t[4..]));
                let cross = |a: (f32, f32), b: (f32, f32)| a.0 * b.1 - a.1 * b.0;
                let signs = [cross(a, b), cross(b, c), cross(c, a)];
                if signs.iter().all(|d| *d > 0.) || signs.iter().all(|d| *d < 0.) {
                    return true;
                }
            }
        }
        false
    }
}

/// The nine clips of the model, in the order of w.bin. The plain listening
/// loop is only an example there, because the real voice drives the light.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(super) enum Clip {
    Idle,
    Entry,
    #[cfg(test)]
    Listening,
    Think = 3,
    Work,
    Done,
    Fold,
    Look,
    Open,
}

impl Clip {
    pub fn sample(self, time: f32) -> Pose {
        let count = |i: usize| u16::from_le_bytes([DATA[20 + 2 * i], DATA[21 + 2 * i]]) as usize;
        let start = (0..self as usize).map(count).sum::<usize>();
        let end = count(self as usize) - 1;
        let frame = (time * 60.).clamp(0., end as f32);
        let i = frame as usize;
        let a = Pose::read(start + i);
        if i == end || frame.fract() == 0. {
            a
        } else {
            a.mix(Pose::read(start + i + 1), frame.fract())
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mood {
    Sleep,
    Idle,
    Listen,
    Think,
    Work,
    /// An answer is arriving.
    Speak,
    /// It needs something from the user.
    Wait,
    Done,
    Stop,
    Fail,
}

fn ease(t: f32) -> f32 {
    let k = t.clamp(0., 1.);
    k * k * (3. - 2. * k)
}

/// A weight on a spring. `step` is exact for any length of time, so a slow
/// screen and a fast one show the same movement.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Spring {
    pub at: f32,
    speed: f32,
}

impl Spring {
    pub fn still(at: f32) -> Self {
        Self { at, speed: 0. }
    }

    pub fn step(&mut self, target: f32, dt: f32, pull: f32, damping: f32) {
        let x = self.at - target;
        let k = damping * pull;
        let fade = (-k * dt).exp();
        let (x, v) = if damping < 1. {
            let w = pull * (1. - damping * damping).sqrt();
            let b = (self.speed + k * x) / w;
            let (sin, cos) = (w * dt).sin_cos();
            let at = x * cos + b * sin;
            (fade * at, fade * (w * (b * cos - x * sin)) - k * fade * at)
        } else {
            let b = self.speed + k * x;
            let at = x + b * dt;
            (fade * at, fade * (b - k * at))
        };
        (self.at, self.speed) = (target + x, v);
    }

    pub fn settle(&mut self, target: f32, close: f32) -> bool {
        if (self.at - target).abs() < close && self.speed.abs() < close * 10. {
            *self = Self::still(target);
            return true;
        }
        false
    }
}

/// How far the body still is from the clip it is joining, with its speed.
#[derive(Clone, Copy, Default)]
struct Carry([Spring; 9]);

impl Carry {
    fn between(from: Node, to: Node) -> [f32; 9] {
        let mut q = from.q * to.q.conjugate();
        if q.s < 0. {
            q = -q;
        }
        let half = q.v.magnitude().atan2(q.s);
        let turn = if half > 1e-5 {
            q.v * (2. * half / half.sin())
        } else {
            Vector3::zero()
        };
        let (t, s) = (from.t - to.t, from.s - to.s);
        [t.x, t.y, t.z, turn.x, turn.y, turn.z, s.x, s.y, s.z]
    }

    fn apply(&self, n: &mut Node) {
        let [a, b, c, x, y, z, u, v, w] = self.0.map(|s| s.at);
        n.t += Vector3::new(a, b, c);
        let turn = Vector3::new(x, y, z);
        let angle = turn.magnitude();
        if angle > 1e-5 {
            let half = angle / 2.;
            n.q = Quaternion::from_sv(half.cos(), turn * (half.sin() / angle)) * n.q;
        }
        n.s += Vector3::new(u, v, w);
        for k in 0..3 {
            n.s[k] = n.s[k].max(0.);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Gesture {
    /// Turn towards the pointer for a moment.
    Glance,
    Breathe,
    Gleam,
    /// The spark peeks out on one side and the body follows.
    Peek,
    Hop,
}

impl Gesture {
    fn length(self) -> f32 {
        match self {
            Self::Glance => 1.5,
            Self::Breathe => 3.6,
            Self::Gleam => 0.7,
            Self::Peek => 1.2,
            Self::Hop => 0.1,
        }
    }
}

/// What the W reacts to in this frame.
#[derive(Clone, Copy, Debug)]
pub(super) struct Senses {
    pub mood: Mood,
    /// Loudness of the microphone, 0 to 1.
    pub voice: f32,
    /// Direction of the thing it is talking about.
    pub look: Option<[f32; 2]>,
    pub pointer: Option<[f32; 2]>,
    /// How far its place on the screen moved, in its own widths.
    pub moved: [f32; 2],
    /// Goes up each time it understood a request.
    pub understood: u64,
    /// Reduced motion.
    pub calm: bool,
}

const FRAME: Duration = Duration::from_millis(15);
const SLOW: Duration = Duration::from_millis(33);

pub(super) struct Motion {
    mood: Mood,
    since: Instant,
    last: Instant,
    /// Put away at 1. The speed eases in, so it can turn around half way.
    fold: f32,
    folding: f32,
    body: Pose,
    speed: [[f32; 9]; 8],
    carry: [Carry; 8],
    carrying: bool,
    /// Pitch, yaw, roll, height and stretch of the whole body.
    sway: [Spring; 5],
    gaze: [Spring; 2],
    spin: Spring,
    flash: Spring,
    voice: f32,
    seed: u32,
    gesture: (Instant, Gesture, bool),
    hopped: bool,
    pokes: (Instant, u32),
    understood: Option<u64>,
    moved: [f32; 2],
    touched: bool,
    calm: bool,
    pub pose: Pose,
    pub next: Option<Instant>,
}

impl Motion {
    pub fn new(now: Instant, seed: u32) -> Self {
        let rest = Clip::Idle.sample(0.);
        Self {
            mood: Mood::Sleep,
            since: now,
            last: now,
            fold: 1.,
            folding: 0.,
            body: rest,
            speed: [[0.; 9]; 8],
            carry: Default::default(),
            carrying: false,
            sway: Default::default(),
            gaze: Default::default(),
            spin: Default::default(),
            flash: Default::default(),
            voice: 0.,
            seed,
            gesture: (now, Gesture::Breathe, false),
            hopped: false,
            pokes: (now, 0),
            understood: None,
            moved: [0.; 2],
            touched: false,
            calm: false,
            pose: Clip::Fold.sample(1.),
            next: None,
        }
    }

    /// Put away, with nothing left to show.
    pub fn asleep(&self) -> bool {
        self.mood == Mood::Sleep && self.fold >= 1.
    }

    fn random(&mut self, below: u32) -> u32 {
        self.seed = self
            .seed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        (self.seed >> 12) % below
    }

    fn plan_gesture(&mut self, now: Instant) {
        let wait = if self.mood == Mood::Wait {
            3500 + self.random(3500)
        } else {
            6000 + self.random(17000)
        };
        // It calms down when nothing happens for a minute.
        let calmed = now.saturating_duration_since(self.since) > Duration::from_secs(60);
        let wait = if calmed { 3 * wait } else { wait };
        let kind = if self.mood == Mood::Wait {
            Gesture::Hop
        } else {
            match self.random(10) {
                0..=3 => Gesture::Glance,
                4..=5 => Gesture::Breathe,
                6 => Gesture::Gleam,
                7..=8 => Gesture::Peek,
                _ => Gesture::Hop,
            }
        };
        let side = self.random(2) == 0;
        self.hopped = false;
        self.gesture = (now + Duration::from_millis(wait.into()), kind, side);
    }

    /// A hop and a blink of light. The third quick poke makes it spin.
    pub fn poke(&mut self, now: Instant) {
        if self.mood == Mood::Sleep {
            return;
        }
        let quick = now.saturating_duration_since(self.pokes.0) < Duration::from_millis(1600);
        self.pokes = (now, if quick { self.pokes.1 + 1 } else { 1 });
        self.touched = true;
        let side = if self.random(2) == 0 { 1. } else { -1. };
        self.sway[4].speed -= 3.4;
        self.sway[3].speed += 2.1;
        self.sway[2].speed += side * 190.;
        self.flash.speed += 14.;
        if self.pokes.1.is_multiple_of(3) {
            // A whole turn looks the same as none, so this is not a jump.
            self.spin.at -= side * 360.;
        }
    }

    pub fn update(&mut self, now: Instant, sense: Senses) {
        let changed = self.mood != sense.mood;
        for i in 0..2 {
            self.moved[i] += sense.moved[i];
        }
        let nod = self
            .understood
            .replace(sense.understood)
            .is_some_and(|old| sense.understood > old);
        let calm = std::mem::replace(&mut self.calm, sense.calm) != sense.calm;
        let mut due = changed || calm || nod || self.touched || self.next.is_some_and(|t| t <= now);
        let resting = self.next.is_none_or(|t| t > self.last + SLOW);
        if !due && resting {
            // Something outside has to change first.
            due = self.moved != [0.; 2]
                || sense.look.unwrap_or_default() != self.gaze.map(|s| s.at)
                || sense.mood == Mood::Listen && (sense.voice - self.voice).abs() > 0.01;
        }
        if !due {
            return;
        }
        let mut dt = now.saturating_duration_since(self.last).as_secs_f32();
        if resting {
            // A push starts now. The time it stood still must not wear it down.
            dt = dt.min(FRAME.as_secs_f32());
        }
        self.last = now;
        self.touched = false;
        if changed {
            self.since = now;
            self.mood = sense.mood;
            self.plan_gesture(now);
        }
        let t = now.saturating_duration_since(self.since).as_secs_f32();
        if sense.calm {
            self.rest(&sense, dt);
            return;
        }
        // The clip moves, the springs move, or only a slow clip moves.
        let (mut active, mut lively, mut slow) = (false, false, false);
        let mut wake = None;
        let mut look = sense.look;

        // 1. The clip for this state.
        let mut target = match sense.mood {
            Mood::Sleep => Clip::Idle.sample(0.),
            Mood::Listen => {
                active |= t < 0.55;
                Clip::Entry.sample(t)
            }
            Mood::Speak => {
                active = true;
                Clip::Entry.sample(t)
            }
            Mood::Think | Mood::Work => {
                active = true;
                // A long task does not need every frame.
                slow = t > 8.;
                let clip = if sense.mood == Mood::Think {
                    Clip::Think
                } else {
                    Clip::Work
                };
                clip.sample(t % 2.)
            }
            Mood::Done if t < 1.1 => {
                active = true;
                Clip::Done.sample(t)
            }
            _ => {
                let (at, kind, side) = self.gesture;
                let waits = sense.mood == Mood::Wait;
                let rest = if waits {
                    let mut pose = Clip::Open.sample(0.52);
                    pose.0[LIGHT].s.x = 1.;
                    pose.0[LIGHT].s.y = 0.3;
                    pose
                } else {
                    Clip::Idle.sample(0.)
                };
                let e = now.saturating_duration_since(at).as_secs_f32();
                if now < at {
                    wake = Some(at);
                    rest
                } else if e >= kind.length() {
                    self.plan_gesture(now);
                    wake = Some(self.gesture.0);
                    rest
                } else {
                    active = true;
                    slow = kind == Gesture::Breathe;
                    match kind {
                        Gesture::Breathe => Clip::Idle.sample(e),
                        Gesture::Peek if side => Clip::Look.sample(e),
                        Gesture::Peek => Clip::Look.sample(e).mirrored(),
                        Gesture::Gleam => {
                            let mut pose = rest;
                            pose.0[LIGHT].t.z = (e / 0.65).min(1.);
                            pose
                        }
                        Gesture::Glance => {
                            let side = if side { 0.8 } else { -0.8 };
                            look = look.or(sense.pointer).or(Some([side, 0.1]));
                            rest
                        }
                        Gesture::Hop => {
                            if !std::mem::replace(&mut self.hopped, true) {
                                self.sway[4].speed -= 1.3;
                                self.sway[3].speed += 1.1;
                                self.sway[2].speed += if side { 45. } else { -45. };
                            }
                            rest
                        }
                    }
                }
            }
        };

        // 2. Join it from wherever the body is, at the speed it has.
        if changed {
            for i in 0..8 {
                let gap = Carry::between(self.body.0[i], target.0[i]);
                for (k, spring) in self.carry[i].0.iter_mut().enumerate() {
                    *spring = Spring {
                        at: gap[k],
                        speed: self.speed[i][k],
                    };
                }
                if i == LIGHT {
                    self.carry[i].0[2] = Spring::default();
                }
            }
            self.carrying = true;
            match sense.mood {
                Mood::Fail => self.sway[1].speed += 420.,
                Mood::Stop => self.sway[0].speed += 120.,
                _ => {}
            }
        } else if self.carrying {
            let mut settled = true;
            for spring in self.carry.iter_mut().flat_map(|c| &mut c.0) {
                spring.step(0., dt, 13., 1.);
                settled &= spring.settle(0., 0.0004);
            }
            self.carrying = !settled;
        }
        lively |= self.carrying;
        if self.carrying {
            for (n, carry) in target.0.iter_mut().zip(&self.carry) {
                carry.apply(n);
            }
        }
        if !changed && dt > 0.001 {
            for i in 0..8 {
                let step = Carry::between(target.0[i], self.body.0[i]);
                self.speed[i] = step.map(|d| if dt < 0.1 { d / dt } else { 0. });
            }
        }
        self.body = target;
        let mut pose = target;

        // 3. The light follows the voice, or its own words while it answers.
        let loud = match sense.mood {
            Mood::Listen => sense.voice.clamp(0., 1.),
            Mood::Speak => {
                let wave = (t * 9.1).sin() + (t * 14.3 + 1.).sin() + (t * 5.3 + 2.).sin();
                (0.42 + 0.2 * wave).clamp(0.05, 0.9)
            }
            _ => 0.,
        };
        lively |= self.follow_voice(loud, dt);
        let light = &mut pose.0[LIGHT];
        let voice = self.voice * light.s.x.clamp(0., 1.);
        light.s.y += 0.76 * voice;
        // Loud words also push the two halves apart a little.
        pose.0[CROWN].t.y += 0.05 * voice;
        pose.0[KEEL].t.y -= 0.025 * voice;

        // 4. Fold away or unfold.
        let rate = if sense.mood == Mood::Sleep { 1.35 } else { -2. };
        let end = if rate > 0. { 1. } else { 0. };
        if self.fold != end {
            let tau = 0.05;
            let ease = 1. - (-dt / tau).exp();
            self.fold += rate * dt + (self.folding - rate) * tau * ease;
            self.folding += (rate - self.folding) * ease;
            if (rate > 0.) == (self.fold >= end) {
                self.fold = end;
                self.folding = 0.;
            }
            lively = true;
        }

        // 5. Springs for nods, shakes, pokes and being carried around.
        if nod {
            self.sway[0].speed += 150.;
        }
        for (i, axis, push) in [(0, 2, -62.), (1, 0, 46.)] {
            self.sway[axis].speed += (self.moved[i] * push * 10.).clamp(-260., 260.);
            self.moved[i] = 0.;
        }
        for (spring, (pull, damping, close)) in self.sway.iter_mut().zip([
            (13., 0.42, 0.05),
            (21., 0.22, 0.05),
            (14., 0.3, 0.05),
            (17., 0.38, 0.001),
            (22., 0.28, 0.001),
        ]) {
            spring.step(0., dt, pull, damping);
            lively |= !spring.settle(0., close);
        }
        let aim = look.unwrap_or_default();
        for (spring, aim) in self.gaze.iter_mut().zip(aim) {
            spring.step(aim, dt, 11., 0.8);
            lively |= !spring.settle(aim, 0.002);
        }
        self.spin.step(0., dt, 8., 1.);
        lively |= !self.spin.settle(0., 0.2);
        self.flash.step(0., dt, 11., 1.);
        lively |= !self.flash.settle(0., 0.004);

        let root = &mut pose.0[ROOT];
        let [pitch, yaw, roll, rise, stretch] = self.sway.map(|s| s.at);
        root.t.y += rise.clamp(-0.22, 0.3);
        let stretch = stretch.clamp(-0.2, 0.2);
        root.s.y *= 1. + stretch;
        root.s.x *= 1. - 0.6 * stretch;
        root.q = Quaternion::from_angle_y(Deg(yaw.clamp(-40., 40.)
            + 30. * self.gaze[0].at
            + self.spin.at))
            * Quaternion::from_angle_x(Deg(pitch.clamp(-30., 30.) + 18. * self.gaze[1].at))
            * Quaternion::from_angle_z(Deg(roll.clamp(-28., 28.)))
            * root.q;
        if self.flash.at > 0. {
            let light = &mut pose.0[LIGHT];
            light.s.x = light.s.x.max(1.);
            light.s.y = light.s.y.max(self.flash.at.min(1.));
        }
        for k in 0..2 {
            pose.0[LIGHT].s[k] = pose.0[LIGHT].s[k].clamp(0., 1.);
        }
        self.pose = pose.folded(self.fold);
        self.next = if lively || active {
            Some(now + if slow && !lively { SLOW } else { FRAME })
        } else {
            wake
        };
    }

    /// Up in a tenth of a second and down in a third, like a level meter.
    fn follow_voice(&mut self, loud: f32, dt: f32) -> bool {
        let gap = loud - self.voice;
        if gap.abs() < 0.004 {
            self.voice = loud;
            return false;
        }
        self.voice += gap * (1. - (-dt / if gap > 0. { 0.1 } else { 0.34 }).exp());
        true
    }

    /// Reduced motion shows one still pose for each state. Only the light
    /// answers the voice, because it shows that the microphone hears something.
    fn rest(&mut self, sense: &Senses, dt: f32) {
        let mut pose = match sense.mood {
            Mood::Sleep => Clip::Fold.sample(1.),
            Mood::Listen | Mood::Speak => Clip::Entry.sample(0.55),
            Mood::Think => Clip::Think.sample(0.5),
            Mood::Work => Clip::Work.sample(0.5),
            Mood::Wait => Clip::Open.sample(0.52),
            _ => Clip::Idle.sample(0.),
        };
        let loud = if sense.mood == Mood::Listen {
            sense.voice.clamp(0., 1.)
        } else {
            0.
        };
        let follows = self.follow_voice(loud, dt);
        pose.0[LIGHT].s.y += 0.76 * self.voice;
        self.body = pose;
        self.speed = [[0.; 9]; 8];
        self.sway = Default::default();
        self.gaze = Default::default();
        (self.spin, self.flash) = Default::default();
        self.carrying = false;
        self.moved = [0.; 2];
        self.fold = if sense.mood == Mood::Sleep { 1. } else { 0. };
        self.pose = pose;
        self.next = follows.then(|| self.last + FRAME);
    }
}

#[cfg(test)]
#[path = "motion_tests.rs"]
mod tests;
