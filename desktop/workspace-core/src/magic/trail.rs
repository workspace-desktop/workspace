//! The light that follows a circle or rectangle while it is drawn. It shows
//! once the shape is half done, covers the path from where the shape began,
//! fades when the hand stops or leaves the shape, and runs once round a
//! closed shape before it becomes the selection box.
//!
//! It is drawn only in the live scene, like the comet, so screenshots and
//! the pictures Magic Cursor and Voice take never contain it. While no shape
//! is under way there is no timer, no element and no redraw.
use super::shape::DRAWN;
use super::WorkspaceCore;
use crate::scene::SceneElement;
use calloop::timer::{TimeoutAction, Timer};
use smithay::backend::renderer::{
    element::{Element, Id, Kind, RenderElement},
    gles::{
        GlesError, GlesFrame, GlesPixelProgram, GlesRenderer, Uniform, UniformName, UniformType,
        UniformValue,
    },
    utils::{CommitCounter, DamageSet},
};
use smithay::output::Output;
use smithay::utils::{Buffer, Logical, Physical, Rectangle, Scale, Size};
use std::time::{Duration, Instant};

type Pos = smithay::utils::Point<f64, Logical>;

/// The hand has stopped once the path has not grown for this long.
const STILL: Duration = Duration::from_millis(100);
/// Then the trail fades out over this long.
const FADE: Duration = Duration::from_millis(200);
/// A closed shape: the light runs round it, then becomes the box.
const RUN: Duration = Duration::from_millis(170);
const SETTLE: Duration = Duration::from_millis(190);
const TICK: Duration = Duration::from_millis(16);
/// In logical pixels: the width of the streak at the pointer and at its far
/// end, and how far the glow reaches.
const HEAD: f32 = 4.5;
const TAIL: f32 = 1.1;
const GLOW: f32 = 11.;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    Live,
    Fading(Instant),
    /// The shape closed around this box, global logical.
    Closing(Instant, [f32; 4]),
}

pub(super) struct Trail {
    /// The path in global logical coordinates, oldest first.
    points: [[f32; 2]; DRAWN],
    count: usize,
    phase: Phase,
    grew: Instant,
    born: Instant,
    id: Id,
    commit: CommitCounter,
    timer: calloop::RegistrationToken,
    /// What the last frame covered, global logical, to repaint it once more.
    covered: Rectangle<f64, Logical>,
}

impl Trail {
    /// The bounds of the points, grown by the glow.
    fn bounds(&self) -> Rectangle<f64, Logical> {
        let (mut l, mut t, mut r, mut b) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for [x, y] in &self.points[..self.count] {
            l = l.min(*x);
            t = t.min(*y);
            r = r.max(*x);
            b = b.max(*y);
        }
        if let Phase::Closing(_, [x, y, w, h]) = self.phase {
            l = l.min(x);
            t = t.min(y);
            r = r.max(x + w);
            b = b.max(y + h);
        }
        let pad = f64::from(reach());
        Rectangle::new(
            (f64::from(l) - pad, f64::from(t) - pad).into(),
            (f64::from(r - l) + 2. * pad, f64::from(b - t) + 2. * pad).into(),
        )
    }
}

/// How far from the path anything is drawn, in logical pixels.
fn reach() -> f32 {
    GLOW * 5. + HEAD * 2.
}

impl WorkspaceCore {
    /// Called after each motion the shape detector saw.
    pub(super) fn trail_motion(&mut self, pos: Pos) {
        let Some(start) = self.magic.circle.under_way() else {
            self.fade_trail();
            return;
        };
        // Only a path that grew shows or keeps the trail. A report that did
        // not move the pointer a step, as after the hand stopped, does not.
        if !self.magic.circle.stepped() {
            return;
        }
        let live = self
            .magic
            .trail
            .as_ref()
            .is_some_and(|t| t.phase == Phase::Live);
        if !live {
            if !self.trail_may_show(pos) {
                return;
            }
            self.start_trail();
        }
        let Some(t) = self.magic.trail.as_mut() else {
            return;
        };
        t.count = self.magic.circle.trail(start, &mut t.points);
        t.grew = Instant::now();
        t.commit.increment();
    }

    fn trail_may_show(&self, pos: Pos) -> bool {
        self.magic.armed.is_none()
            && self
                .magic
                .dismissed
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(1500))
            && self.can_arm(pos, true)
    }

    fn start_trail(&mut self) {
        if let Some(t) = self.magic.trail.as_mut() {
            t.phase = Phase::Live;
            t.born = Instant::now();
            return;
        }
        let Ok(timer) = self
            .loop_handle
            .insert_source(Timer::from_duration(TICK), |_, _, data| {
                data.state.trail_tick()
            })
        else {
            return;
        };
        self.magic.trail = Some(Box::new(Trail {
            points: [[0.; 2]; DRAWN],
            count: 0,
            phase: Phase::Live,
            grew: Instant::now(),
            born: Instant::now(),
            id: Id::new(),
            commit: CommitCounter::default(),
            timer,
            covered: Rectangle::default(),
        }));
    }

    /// The hand stopped, left the shape, clicked, scrolled or typed.
    pub(super) fn fade_trail(&mut self) {
        if let Some(t) = self.magic.trail.as_mut() {
            if t.phase == Phase::Live {
                t.phase = Phase::Fading(Instant::now());
            }
        }
    }

    /// The shape closed around `area`: run round it and become the box.
    /// With reduced motion the box shows at once.
    pub(super) fn close_trail(&mut self, area: Rectangle<f64, Logical>) {
        if !self.window_animations() {
            self.stop_trail();
            return;
        }
        if self.magic.trail.is_none() {
            self.start_trail();
        }
        let Some(t) = self.magic.trail.as_mut() else {
            return;
        };
        // Also a shape drawn so quickly that it closed before its trail showed.
        t.count = self
            .magic
            .circle
            .trail(self.magic.circle.closed_from(), &mut t.points);
        t.phase = Phase::Closing(
            Instant::now(),
            [
                area.loc.x as f32,
                area.loc.y as f32,
                area.size.w as f32,
                area.size.h as f32,
            ],
        );
        t.commit.increment();
    }

    pub(super) fn stop_trail(&mut self) {
        if let Some(t) = self.magic.trail.take() {
            self.loop_handle.remove(t.timer);
            let covered = t.covered.merge(t.bounds());
            self.redraw_over(covered);
        }
    }

    fn redraw_over(&mut self, area: Rectangle<f64, Logical>) {
        let names: Vec<String> = self
            .magic_outputs_over(area)
            .into_iter()
            .map(|o| o.name())
            .collect();
        if !names.is_empty() {
            self.queue_redraw_output_names(names);
        }
    }

    fn trail_tick(&mut self) -> TimeoutAction {
        let Some(t) = self.magic.trail.as_mut() else {
            return TimeoutAction::Drop;
        };
        let now = Instant::now();
        let done = match t.phase {
            Phase::Live => {
                if now.duration_since(t.grew) > STILL {
                    t.phase = Phase::Fading(now);
                }
                false
            }
            Phase::Fading(since) => now.duration_since(since) >= FADE,
            Phase::Closing(since, _) => now.duration_since(since) >= RUN + SETTLE,
        };
        if done {
            let t = self.magic.trail.take().expect("checked above");
            let covered = t.covered.merge(t.bounds());
            self.redraw_over(covered);
            return TimeoutAction::Drop;
        }
        t.commit.increment();
        let covered = t.covered.merge(t.bounds());
        self.redraw_over(covered);
        TimeoutAction::ToDuration(TICK)
    }

    pub(crate) fn draw_magic_trail(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        scene: &mut Vec<SceneElement>,
    ) {
        let Some(t) = self.magic.trail.as_ref() else {
            // The first scene with circling on compiles the program, so the
            // first trail does not wait for it.
            if self.magic.cfg.circle
                && renderer
                    .egl_context()
                    .user_data()
                    .get::<TrailProgram>()
                    .is_none()
            {
                let _ = program(renderer);
            }
            return;
        };
        if t.count < 2 {
            return;
        }
        let Some(bounds) = self.space.output_geometry(output) else {
            return;
        };
        let covered = t.bounds();
        let Some(program) = program(renderer) else {
            return;
        };
        let animate = self.window_animations();
        let now = Instant::now();
        let scale = output.current_scale().fractional_scale();
        let (alpha, run, settle, area) = match t.phase {
            Phase::Live => (1., 0., 0., None),
            Phase::Fading(since) => {
                let f = now.duration_since(since).as_secs_f32() / FADE.as_secs_f32();
                ((1. - f).clamp(0., 1.), 0., 0., None)
            }
            Phase::Closing(since, area) => {
                let t = now.duration_since(since).as_secs_f32();
                let run = (t / RUN.as_secs_f32()).min(1.);
                let settle = ((t - RUN.as_secs_f32()) / SETTLE.as_secs_f32()).clamp(0., 1.);
                let settle = settle * settle * (3. - 2. * settle);
                (1. - settle * settle, run, settle, Some(area))
            }
        };
        if alpha <= 0.01 {
            return;
        }
        // Local physical coordinates; a closed shape eases onto its box.
        let (ox, oy) = (bounds.loc.x as f32, bounds.loc.y as f32);
        let s = scale as f32;
        let mut points = t.points;
        let mut count = t.count;
        if let Some(area) = area {
            // The light runs on from the end back to where the shape began.
            if count < DRAWN {
                points[count] = points[0];
                count += 1;
            }
            for p in &mut points[..count] {
                *p = toward_box(*p, area, settle);
            }
        }
        let geo = Rectangle::<f64, Logical>::new(covered.loc - bounds.loc.to_f64(), covered.size)
            .to_physical_precise_round(scale);
        let screen =
            Rectangle::<i32, Physical>::from_size(bounds.size.to_physical_precise_round(scale));
        let Some(geo) = geo.intersection(screen) else {
            return;
        };
        let mut matrices = vec![[0f32; 16]; count.div_ceil(8).max(1)];
        for (i, [x, y]) in points[..count].iter().enumerate() {
            let m = &mut matrices[i / 8];
            let at = (i % 8) * 2;
            m[at] = (x - ox) * s - geo.loc.x as f32;
            m[at + 1] = (y - oy) * s - geo.loc.y as f32;
        }
        // A slow breath of the glow, not with reduced motion.
        let pulse = if animate {
            0.85 + 0.15 * (t.born.elapsed().as_secs_f32() * 5.).sin()
        } else {
            1.
        };
        let thin = 1. - 0.75 * settle;
        let element = TrailElement {
            id: t.id.clone(),
            commit: t.commit,
            geo,
            program,
            matrices,
            count: count as f32,
            look: [
                HEAD * s * thin,
                TAIL * s,
                GLOW * s,
                0.55 * pulse * (1. - settle),
            ],
            hue: crate::accent::rgb(),
            run,
            alpha,
        };
        scene.insert(0, SceneElement::MagicTrail(element));
        if let Some(t) = self.magic.trail.as_mut() {
            t.covered = covered;
        }
    }
}

/// `p` moved `k` of the way onto the edge of the box, along the line from
/// the box's middle, so a circle opens out onto its box in order.
fn toward_box([x, y]: [f32; 2], [bx, by, bw, bh]: [f32; 4], k: f32) -> [f32; 2] {
    if k <= 0. {
        return [x, y];
    }
    let (cx, cy) = (bx + bw / 2., by + bh / 2.);
    let (dx, dy) = (x - cx, y - cy);
    let reach = (dx.abs() / (bw / 2.).max(1.)).max(dy.abs() / (bh / 2.).max(1.));
    let (ex, ey) = if reach > 0.001 {
        (cx + dx / reach, cy + dy / reach)
    } else {
        (cx, cy)
    };
    [x + (ex - x) * k, y + (ey - y) * k]
}

const TRAIL_FRAG: &str = r#"
#ifdef GL_FRAGMENT_PRECISION_HIGH
precision highp float;
#else
precision mediump float;
#endif

uniform float alpha;
#if defined(DEBUG_FLAGS)
uniform float tint;
#endif
uniform vec2 size;
varying vec2 v_coords;

// 64 points, two to a column, oldest first, in pixels of this element.
uniform mat4 pts[8];
uniform float count;
// The width at the pointer and at the far end, how far the glow reaches,
// and how strong it is.
uniform vec4 look;
uniform vec3 hue;
// 0 while drawing. From 0 to 1, the light runs round a closed shape.
uniform float run;

void main() {
    vec2 p = v_coords * size;
    float best_sq = 1e18;
    float best_pos = 0.0;
    vec2 a = pts[0][0].xy;
    float i = 0.0;
    for (int m = 0; m < 8; m++) {
        if (i >= count) break;
        for (int c = 0; c < 4; c++) {
            if (i >= count) break;
            vec4 v = pts[m][c];
            vec2 b0 = v.xy;
            if (i > 0.0) {
                vec2 ab = b0 - a;
                vec2 ap = p - a;
                float t = clamp(dot(ap, ab) / max(dot(ab, ab), 0.0001), 0.0, 1.0);
                vec2 diff = ap - ab * t;
                float d2 = dot(diff, diff);
                if (d2 < best_sq) {
                    best_sq = d2;
                    best_pos = i - 1.0 + t;
                }
            }
            a = b0;
            i += 1.0;
            if (i < count) {
                vec2 b1 = v.zw;
                vec2 ab = b1 - a;
                vec2 ap = p - a;
                float t = clamp(dot(ap, ab) / max(dot(ab, ab), 0.0001), 0.0, 1.0);
                vec2 diff = ap - ab * t;
                float d2 = dot(diff, diff);
                if (d2 < best_sq) {
                    best_sq = d2;
                    best_pos = i - 1.0 + t;
                }
                a = b1;
                i += 1.0;
            }
        }
    }
    float limit = look.z * 5.0 + look.x * 2.0;
    if (best_sq > limit * limit) discard;
    float best = sqrt(best_sq);
    float at = best_pos / max(count - 1.0, 1.0);
    // Bright and thick at the pointer, thin and faint far behind it.
    float k = mix(pow(at, 1.4), 1.0, run);
    float w = mix(look.y, look.x, pow(at, 1.5));
    float core = exp(-best_sq / (w * w)) * k;
    float glow = exp(-best / look.z) * look.w * k;
    // The spark that runs round a closing shape.
    float spark = 0.0;
    if (run > 0.0 && run < 1.0) {
        float g = (at - run) * 14.0;
        spark = exp(-g * g) * exp(-best_sq / (look.x * look.x * 2.0));
    }
    vec3 light = hue * (glow + core * 0.85) + vec3(1.0) * (core * core * 0.6 + spark * 0.8);
    float cover = clamp(max(max(core, glow), spark), 0.0, 1.0);
    gl_FragColor = vec4(light, cover) * alpha;
}
"#;

#[derive(Clone)]
struct TrailProgram(Option<GlesPixelProgram>);

fn program(renderer: &mut GlesRenderer) -> Option<GlesPixelProgram> {
    if let Some(p) = renderer.egl_context().user_data().get::<TrailProgram>() {
        return p.0.clone();
    }
    let compiled = renderer
        .compile_custom_pixel_shader(
            TRAIL_FRAG,
            &[
                UniformName::new("pts", UniformType::Matrix4x4),
                UniformName::new("count", UniformType::_1f),
                UniformName::new("look", UniformType::_4f),
                UniformName::new("hue", UniformType::_3f),
                UniformName::new("run", UniformType::_1f),
            ],
        )
        .map_err(|e| tracing::warn!(error = ?e, "magic trail: the shader failed to compile"))
        .ok();
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| TrailProgram(compiled.clone()));
    compiled
}

pub struct TrailElement {
    id: Id,
    commit: CommitCounter,
    geo: Rectangle<i32, Physical>,
    program: GlesPixelProgram,
    matrices: Vec<[f32; 16]>,
    count: f32,
    look: [f32; 4],
    hue: [f32; 3],
    run: f32,
    alpha: f32,
}

impl Element for TrailElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        self.commit
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size((self.geo.size.w as f64, self.geo.size.h as f64).into())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geo
    }

    fn damage_since(
        &self,
        _scale: Scale<f64>,
        commit: Option<CommitCounter>,
    ) -> DamageSet<i32, Physical> {
        if commit == Some(self.commit) {
            DamageSet::default()
        } else {
            DamageSet::from_slice(&[Rectangle::from_size(self.geo.size)])
        }
    }

    fn alpha(&self) -> f32 {
        self.alpha
    }

    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for TrailElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        _src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _opaque_regions: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        let size = Size::<i32, Buffer>::from((self.geo.size.w.max(1), self.geo.size.h.max(1)));
        frame.render_pixel_shader_to(
            &self.program,
            Rectangle::from_size((size.w as f64, size.h as f64).into()),
            dst,
            size,
            Some(damage),
            self.alpha,
            &[
                Uniform::new(
                    "pts",
                    UniformValue::Matrix4x4 {
                        matrices: self.matrices.clone(),
                        transpose: false,
                    },
                ),
                Uniform::new("count", self.count),
                Uniform::new(
                    "look",
                    (self.look[0], self.look[1], self.look[2], self.look[3]),
                ),
                Uniform::new("hue", (self.hue[0], self.hue[1], self.hue[2])),
                Uniform::new("run", self.run),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_core;
    use super::*;

    /// Report `at(t)` for t in 0..=1 at 125 Hz over `ms`, until Magic Cursor arms.
    fn draw(state: &mut WorkspaceCore, start: u32, ms: u32, at: impl Fn(f64) -> (f64, f64)) {
        let reports = ms / 8;
        for i in 0..=reports {
            let (x, y) = at(f64::from(i) / f64::from(reports));
            state.magic_motion((x, y).into(), start + i * 8);
            if state.magic.armed() {
                return;
            }
        }
    }

    fn round(turns: f64) -> impl Fn(f64) -> (f64, f64) {
        move |t| {
            let a = std::f64::consts::TAU * turns * t;
            (400. + 120. * a.cos(), 300. + 120. * a.sin())
        }
    }

    /// Clockwise from the top left corner, ending a little past it.
    fn rectangle([x, y, w, h]: [f64; 4]) -> impl Fn(f64) -> (f64, f64) {
        move |t| {
            let s = (t * 1.06).rem_euclid(1.) * 2. * (w + h);
            if s < w {
                (x + s, y)
            } else if s < w + h {
                (x + w, y + s - w)
            } else if s < 2. * w + h {
                (x + w - (s - w - h), y + h)
            } else {
                (x, y + h - (s - 2. * w - h))
            }
        }
    }

    #[test]
    fn half_a_circle_shows_the_trail_from_where_it_began_and_a_stop_fades_it() {
        let (_events, mut state, _) = test_core();
        // A third of a circle: nothing yet.
        draw(&mut state, 0, 300, round(0.33));
        assert!(state.magic.trail.is_none());
        let (_events, mut state, _) = test_core();
        draw(&mut state, 0, 700, round(0.7));
        let t = state
            .magic
            .trail
            .as_ref()
            .expect("half a circle shows its trail");
        assert!(t.phase == Phase::Live && t.count >= 8 && !state.magic.armed());
        // From where the circle began, at its right, to the pointer.
        let [x, y] = t.points[0];
        assert!((x - 520.).abs() < 12. && (y - 300.).abs() < 12., "{x}, {y}");
        let end = round(0.7)(1.);
        let [x, y] = t.points[t.count - 1];
        assert!((f64::from(x) - end.0).abs() < 9. && (f64::from(y) - end.1).abs() < 9.);
        // The hand stops: the trail fades, then it is gone with its timer.
        let t = state.magic.trail.as_mut().unwrap();
        t.grew -= STILL * 2;
        assert!(matches!(state.trail_tick(), TimeoutAction::ToDuration(_)));
        let t = state.magic.trail.as_mut().unwrap();
        let Phase::Fading(since) = t.phase else {
            panic!("still live")
        };
        t.phase = Phase::Fading(since - FADE);
        assert!(matches!(state.trail_tick(), TimeoutAction::Drop));
        assert!(state.magic.trail.is_none());
        // A click, a key or a scroll fades it too.
        let (_events, mut state, _) = test_core();
        draw(&mut state, 0, 700, round(0.7));
        state.reset_magic();
        assert!(state
            .magic
            .trail
            .as_ref()
            .is_some_and(|t| matches!(t.phase, Phase::Fading(_))));
    }

    #[test]
    fn the_timer_fades_the_trail_out_once_the_hand_stops() {
        let (mut events, mut state, _) = test_core();
        draw(&mut state, 0, 700, round(0.7));
        assert!(state.magic.trail.is_some());
        let mut data = crate::CalloopData {
            display_handle: state.display_handle.clone(),
            state,
        };
        // Reports in place, as a backend sends them, do not keep it alive.
        let end = round(0.7)(1.);
        for i in 0..20 {
            data.state.magic_motion(end.into(), 704 + i * 8);
        }
        super::super::tests::run_for(&mut events, &mut data, 200);
        data.state.magic_motion(end.into(), 1000);
        assert!(data
            .state
            .magic
            .trail
            .as_ref()
            .is_some_and(|t| matches!(t.phase, Phase::Fading(_))));
        super::super::tests::run_for(&mut events, &mut data, 250);
        assert!(data.state.magic.trail.is_none());
    }

    #[test]
    fn a_closed_circle_or_rectangle_becomes_its_box() {
        for rect in [false, true] {
            let (_events, mut state, _) = test_core();
            if rect {
                draw(&mut state, 0, 1300, rectangle([300., 200., 400., 250.]));
            } else {
                draw(&mut state, 0, 900, round(1.05));
            }
            let area = state
                .magic
                .armed
                .as_ref()
                .and_then(|a| a.circle)
                .unwrap_or_else(|| panic!("rectangle {rect} armed"));
            if rect {
                assert!(
                    (area.loc.x - 292.).abs() < 6.
                        && (area.loc.y - 192.).abs() < 6.
                        && (area.size.w - 416.).abs() < 12.
                        && (area.size.h - 266.).abs() < 12.,
                    "{area:?}"
                );
            }
            let t = state.magic.trail.as_ref().expect("the light runs round");
            let Phase::Closing(_, [x, y, w, h]) = t.phase else {
                panic!("not closing")
            };
            assert_eq!(
                [x, y, w, h].map(f64::from),
                [area.loc.x, area.loc.y, area.size.w, area.size.h]
            );
            // The whole loop, not only what showed before it closed.
            let [x0, y0] = t.points[0];
            let [x1, y1] = t.points[t.count - 1];
            assert!(t.count > 16 && (x0 - x1).hypot(y0 - y1) < 80.);
            // It ends once it became the box.
            let t = state.magic.trail.as_mut().unwrap();
            t.phase = Phase::Closing(Instant::now() - RUN - SETTLE, [x, y, w, h]);
            assert!(matches!(state.trail_tick(), TimeoutAction::Drop));
        }
    }

    #[test]
    fn reduced_motion_keeps_the_trail_and_skips_the_ending() {
        let (_events, mut state, _) = test_core();
        state.reduced_animations = true;
        draw(&mut state, 0, 700, round(0.7));
        assert!(state.magic.trail.is_some());
        draw(&mut state, 700, 400, |t| round(1.)(0.7 + 0.35 * t));
        assert!(state.magic.armed());
        assert!(state.magic.trail.is_none());
    }

    #[test]
    fn sliding_along_the_top_edge_is_no_shape() {
        // Up to the top of the screen, along it and down again, fast and
        // straight: the trail of a rectangle would show, but the slide along
        // the edge says this is a trip to the bar.
        let (_events, mut state, _) = test_core();
        draw(&mut state, 0, 700, |t| {
            let s = t * 3.;
            if s < 1. {
                (300., 300. * (1. - s))
            } else if s < 2. {
                (300. + 400. * (s - 1.), 0.)
            } else {
                (700., 300. * (s - 2.))
            }
        });
        assert!(state.magic.trail.is_none() && !state.magic.armed());
        // The same away from the edge shows the trail.
        let (_events, mut state, _) = test_core();
        draw(&mut state, 0, 700, |t| {
            let s = t * 3.;
            if s < 1. {
                (300., 400. - 300. * s)
            } else if s < 2. {
                (300. + 400. * (s - 1.), 100.)
            } else {
                (700., 100. + 300. * (s - 2.))
            }
        });
        assert!(state.magic.trail.is_some());
    }

    #[test]
    fn the_streak_is_bright_at_the_pointer_thin_behind_and_clear_around() {
        let Some(mut r) = crate::switcher::tests::headless_renderer() else {
            return;
        };
        let program = program(&mut r).expect("the trail shader compiles");
        // Half a circle, ending at its left, as drawn by the hand.
        let mut matrices = vec![[0f32; 16]; DRAWN / 8];
        let count = 32;
        let at = |i: usize| {
            let a = std::f32::consts::PI * i as f32 / (count - 1) as f32;
            [200. + 100. * a.cos(), 150. - 100. * a.sin()]
        };
        for i in 0..count {
            let [x, y] = at(i);
            matrices[i / 8][(i % 8) * 2] = x;
            matrices[i / 8][(i % 8) * 2 + 1] = y;
        }
        let geo = Rectangle::from_size((400, 300).into());
        let element = |run: f32| TrailElement {
            id: Id::new(),
            commit: CommitCounter::default(),
            geo,
            program: program.clone(),
            matrices: matrices.clone(),
            count: count as f32,
            look: [HEAD, TAIL, GLOW, 0.55],
            hue: [0.1, 0.4, 0.9],
            run,
            alpha: 1.,
        };
        let paint = |r: &mut GlesRenderer, run: f32| {
            let scene = [SceneElement::MagicTrail(element(run))];
            let tex = super::super::wave::copy_scene(r, &scene, geo, 1.).unwrap();
            let mut bytes = vec![0; 400 * 300 * 4];
            let size = (400, 300).into();
            crate::screenshot::read_texture_into(
                r,
                &tex,
                size,
                Rectangle::from_size(size),
                true,
                &mut bytes,
            )
            .unwrap();
            bytes
        };
        let image = paint(&mut r, 0.);
        let px = |image: &[u8], [x, y]: [f32; 2]| {
            let i = (y.round() as usize * 400 + x.round() as usize) * 4;
            [image[i], image[i + 1], image[i + 2]].map(i32::from)
        };
        let light = |image: &[u8], p| px(image, p).iter().sum::<i32>();
        let head = px(&image, at(count - 1));
        // The accent's blue leads at the pointer, and white burns in its middle.
        assert!(head[2] > 230 && head[0] > 120, "{head:?}");
        let tail = light(&image, at(2));
        let middle = light(&image, at(count / 2));
        assert!(
            light(&image, at(count - 1)) > middle && middle > tail,
            "{tail} {middle}"
        );
        // The glow is soft: brighter near the streak than further out.
        let [hx, hy] = at(count - 1);
        let near = light(&image, [hx - 10., hy]);
        let far = light(&image, [hx - 30., hy]);
        let background = light(&image, [200., 290.]);
        assert!(near > far && far >= background, "{near} {far} {background}");
        assert_eq!(background, 3 * 25, "the dark test backdrop stays as it was");
        // Inside the half circle, away from the streak, nothing.
        assert_eq!(light(&image, [200., 140.]), background);
        // Running round a closed shape lights the far end too.
        let running = paint(&mut r, 0.9);
        assert!(light(&running, at(2)) > tail + 60);
    }

    #[test]
    fn a_circle_opens_out_onto_its_box_in_order() {
        let area = [100., 100., 200., 100.];
        // Points on an ellipse inside the box land on its edge.
        for i in 0..16 {
            let a = i as f32 / 16. * std::f32::consts::TAU;
            let p = [200. + 90. * a.cos(), 150. + 40. * a.sin()];
            let [x, y] = toward_box(p, area, 1.);
            let on_side = (x - 100.).abs() < 0.01 || (x - 300.).abs() < 0.01;
            let on_top = (y - 100.).abs() < 0.01 || (y - 200.).abs() < 0.01;
            assert!(on_side || on_top, "{p:?} went to {x}, {y}");
            // Half way is half way.
            let [hx, hy] = toward_box(p, area, 0.5);
            assert!((hx - (p[0] + x) / 2.).abs() < 0.01 && (hy - (p[1] + y) / 2.).abs() < 0.01);
        }
        assert_eq!(toward_box([150., 120.], area, 0.), [150., 120.]);
        // The middle stays where it is instead of dividing by nothing.
        assert_eq!(toward_box([200., 150.], area, 1.), [200., 150.]);
    }
}
