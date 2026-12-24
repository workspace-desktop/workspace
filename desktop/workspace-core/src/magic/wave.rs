//! Draw only in the live scene, below the sheet. The texture never leaves GL.
//! The sheet measures the crop relative to the output holding the panel.
use super::glass::{Field, Glass};
use super::WorkspaceCore;
use crate::scene::SceneElement;
use calloop::timer::{TimeoutAction, Timer};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::{
    damage::OutputDamageTracker,
    element::{
        solid::SolidColorRenderElement,
        utils::{Relocate, RelocateRenderElement},
        Element, Id, Kind, RenderElement,
    },
    gles::{
        GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName,
        UniformType, UniformValue,
    },
    utils::CommitCounter,
    Bind, Offscreen, Renderer, Texture,
};
use smithay::output::Output;
use smithay::utils::{Buffer, Logical, Physical, Point, Rectangle, Scale, Size, Transform};
use std::time::{Duration, Instant};

type Rect = Rectangle<i32, Physical>;
const TRAVEL: f32 = 1.05;
/// How far the glow reaches out of the selection, in logical pixels.
/// Keep in step with the last part of wave.frag.
const REACH: f32 = 130.;
/// The glass moves slowly. Thirty frames a second are enough for it.
const TICK: Duration = Duration::from_millis(33);
/// A push of the glass needs every frame. Any screen is slower than this or
/// only a little faster.
const QUICK: Duration = Duration::from_millis(8);
/// The glow slows down and stops once the selection has not changed for a
/// while, so a forgotten sheet costs no redraws.
const LIVELY: f32 = 20.;
const SLOWING: f32 = 10.;
/// How long the glass takes to come to rest when the selection goes away, at
/// the normal speed. The sheet is gone sooner, so this is the last thing to see.
pub(super) const CALM_MS: u64 = 540;
/// How far the ring of a sent message runs, in logical pixels.
const SENT_REACH: f32 = 420.;

pub(super) struct Wave {
    target: [f32; 4],
    pub(super) start: Option<Instant>,
    pub(super) plain: bool,
    dim: [Id; 4],
    glow: [Id; 4],
    /// Counts the changes of the glow. Moving the pointer is not one.
    version: CommitCounter,
    glass: Glass,
    ticked: Instant,
    changed: Instant,
    timer: Option<calloop::RegistrationToken>,
    ending: Option<Ending>,
}

/// The selection went away: the message is sent, or the sheet leaves.
#[derive(Clone, Copy)]
struct Ending {
    since: Instant,
    /// In milliseconds, at the normal speed.
    length: u64,
    /// How much of the effect was there at that moment.
    from: f32,
    /// One last ring runs out from the selection.
    sent: bool,
}

impl Ending {
    /// What is left of the light and the darker desktop, how far the glass is
    /// back at rest, and the way of the ring, all from 0 to 1.
    /// The glass is flat before its picture fades. Otherwise the bent picture
    /// and the desktop below it would show every letter twice.
    fn at(&self, t: f32) -> (f32, f32, Option<f32>) {
        let ramp = |a: f32, b: f32| {
            let x = ((t - a) / (b - a)).clamp(0., 1.);
            x * x * (3. - 2. * x)
        };
        let left = self.from * (1. - ramp(0.4, 1.));
        (left, ramp(0., 0.72), self.sent.then_some(t))
    }
}

#[cfg(test)]
impl Wave {
    pub(super) fn moving(&self) -> bool {
        self.timer.is_some()
    }
    pub(super) fn clock(&self) -> f32 {
        self.glass.clock()
    }
    pub(super) fn ending(&self) -> bool {
        self.ending.is_some()
    }
}

/// How fast the glow moves after `idle` seconds without a change.
fn pace(idle: f32) -> f32 {
    (1. - (idle - LIVELY) / SLOWING).clamp(0., 1.)
}

impl Wave {
    /// Move the glass on to `now`.
    fn flow(&mut self, now: Instant, pace: f32) {
        let step = now.duration_since(self.ticked).as_secs_f32();
        self.glass
            .step(step.min(0.1) * pace, [self.target[2], self.target[3]]);
        self.ticked = now;
        self.version.increment();
    }
}

struct Program(Option<GlesTexProgram>);
fn shader(renderer: &mut GlesRenderer) -> Option<GlesTexProgram> {
    if let Some(p) = renderer.egl_context().user_data().get::<Program>() {
        return p.0.clone();
    }
    let compiled = renderer
        .compile_custom_texture_shader(
            include_str!("wave.frag"),
            &[
                UniformName::new("band", UniformType::_4f),
                UniformName::new("box_rect", UniformType::_4f),
                UniformName::new("screen", UniformType::_2f),
                UniformName::new("scale", UniformType::_1f),
                UniformName::new("follow", UniformType::_1f),
                UniformName::new("travel", UniformType::_1f),
                UniformName::new("time", UniformType::_1f),
                UniformName::new("accent", UniformType::_4f),
                UniformName::new("pointer", UniformType::_4f),
                UniformName::new("seed", UniformType::_2f),
                UniformName::new("look", UniformType::_4f),
                UniformName::new("swells", UniformType::Matrix3x3),
            ],
        )
        .map_err(|error| tracing::warn!(?error, "Magic Cursor shader unavailable"))
        .ok();
    // Some drivers defer compilation to the first draw. Exercise the
    // texture program once on private pixels, before a shake starts.
    if let Some(program) = &compiled {
        let geo = Rect::from_size((2, 2).into());
        if let Ok(tex) = renderer.create_buffer(Fourcc::Abgr8888, (2, 2).into()) {
            let probe = SceneElement::Magic(Band {
                id: Id::new(),
                version: CommitCounter::default(),
                field: Glass::new().field([2., 2.]),
                geo,
                edge: geo,
                full: geo.size,
                shader: program.clone(),
                tex,
                scale: 1.,
                travel: 2.,
                pointer: (0., 0., 0., 1.),
                accent: [0.; 3],
                follow: false,
                power: 1.,
                alpha: 1.,
            });
            let _ = copy_scene(renderer, &[probe], geo, 1.);
        }
    }
    renderer
        .egl_context()
        .user_data()
        .insert_if_missing(|| Program(compiled.clone()));
    compiled
}

pub(super) fn valid([x, y, w, h]: [f32; 4]) -> bool {
    x.abs() <= 65536. && y.abs() <= 65536. && w > 0. && w <= 65536. && h > 0. && h <= 65536.
}

fn target([x, y, w, h]: [f32; 4], scale: f64, [dx, dy]: [f32; 2]) -> Rect {
    let px = |n: f32| (n as f64 * scale).round() as i32;
    let (a, b) = (px(x - dx), px(y - dy));
    Rect::new(
        (a, b).into(),
        ((px(x + w - dx) - a).max(1), (px(y + h - dy) - b).max(1)).into(),
    )
}

pub(super) fn copy_scene(
    renderer: &mut GlesRenderer,
    scene: &[SceneElement],
    geo: Rect,
    scale: f64,
) -> Option<GlesTexture> {
    let size = (geo.size.w, geo.size.h);
    if i64::from(size.0) * i64::from(size.1) > 16_777_216 {
        return None;
    }
    let mut tex: GlesTexture = renderer.create_buffer(Fourcc::Abgr8888, size.into()).ok()?;
    {
        let shifted: Vec<_> = scene
            .iter()
            .map(|e| {
                RelocateRenderElement::from_element(e, (-geo.loc.x, -geo.loc.y), Relocate::Relative)
            })
            .collect();
        let mut fb = renderer.bind(&mut tex).ok()?;
        OutputDamageTracker::new(size, scale, Transform::Normal)
            .render_output(renderer, &mut fb, 0, &shifted, [0.1, 0.1, 0.1, 1.])
            .ok()?;
    }
    Some(tex)
}

// Clip the annulus to horizontal strips. Pixels well behind or ahead of
// the crest do not need a texture read or damage on the next frame.
fn ripple(screen: Rect, [x, y]: [f32; 2], radius: f32, width: f32) -> Vec<Rect> {
    let mut pieces = Vec::with_capacity(16);
    let extent = |r: f32, dy: f32| (r * r - dy * dy).max(0.).sqrt();
    let outer = radius + width;
    let inner = (radius - width).max(0.);
    let step = (screen.size.h + 7) / 8;
    for i in 0..8 {
        let top = i * step;
        let bottom = top + step;
        let near = (y - bottom as f32).max(top as f32 - y).max(0.);
        let far = (y - top as f32).abs().max((y - bottom as f32).abs());
        let a = extent(outer, near);
        let b = extent(inner, far);
        if a <= b {
            continue;
        }
        let mut add = |l: f32, r: f32| {
            let left = l.floor() as i32;
            let right = r.ceil() as i32;
            if let Some(piece) =
                Rect::new((left, top).into(), (right - left, step).into()).intersection(screen)
            {
                pieces.push(piece);
            }
        };
        if b < 1. {
            add(x - a, x + a);
        } else {
            add(x - a, x - b);
            add(x + b, x + a);
        }
    }
    pieces
}

// A rounded rectangle has straight sides. Leave enough room at the
// corners of the inner cutout for the diagonal part of the crest.
fn box_ripple(screen: Rect, edge: Rect, radius: f32, width: f32, scale: f32) -> Vec<Rect> {
    let outer = (radius + width).ceil() as i32;
    let inner =
        ((radius - width - 24. * scale).max(0.) * std::f32::consts::FRAC_1_SQRT_2).floor() as i32;
    let expand = |r| {
        Rect::new(
            (edge.loc.x - r, edge.loc.y - r).into(),
            (edge.size.w + 2 * r, edge.size.h + 2 * r).into(),
        )
    };
    expand(outer)
        .intersection(screen)
        .map(|r| r.subtract_rect(expand(inner)))
        .unwrap_or_default()
}

/// The bands that darken everything outside the selection.
fn dim_bands<'a>(
    screen: Rect,
    edge: Rect,
    ids: &'a [Id; 4],
    strength: f32,
) -> impl Iterator<Item = SolidColorRenderElement> + 'a {
    // Keep in step with wave.frag. Otherwise its part of the desktop is darker
    // than the rest while the light comes and goes.
    let color = [0., 0., 0., 0.17 * strength];
    let bands = screen.subtract_rect(edge).into_iter().zip(ids);
    bands.map(move |(geo, id)| {
        let version = CommitCounter::default();
        SolidColorRenderElement::new(id.clone(), geo, version, color, Kind::Unspecified)
    })
}

fn reached(start: Point<f64, Logical>, [x, y, w, h]: [f32; 4]) -> Rectangle<f64, Logical> {
    Rectangle::new(
        (
            start.x + f64::from(x - REACH),
            start.y + f64::from(y - REACH),
        )
            .into(),
        (f64::from(w + 2. * REACH), f64::from(h + 2. * REACH)).into(),
    )
}

impl WorkspaceCore {
    /// What is left of the darker desktop when another scene takes over while
    /// the sheet leaves. The bands get new ids, so every step repaints them.
    pub(crate) fn leaving_dim(&self, output: &Output) -> Vec<SolidColorRenderElement> {
        let (Some(wave), Some((s, _)), Some(_)) =
            (&self.magic.wave, &self.magic.sheet, self.magic.leaving)
        else {
            return Vec::new();
        };
        let strength = wave.ending.map_or(0., |e| {
            let t = crate::scene::progress(e.since, e.length, Instant::now());
            e.at(t as f32).0
        });
        let Some(bounds) = self.space.output_geometry(output).filter(|_| strength > 0.) else {
            return Vec::new();
        };
        let scale = output.current_scale().fractional_scale();
        let delta = bounds.loc - s.geometry.loc;
        let edge = target(wave.target, scale, [delta.x as f32, delta.y as f32]);
        let screen = Rect::from_size(bounds.size.to_physical_precise_round(scale));
        let ids = std::array::from_fn(|_| Id::new());
        dim_bands(screen, edge, &ids, strength).collect()
    }

    pub(super) fn stop_wave(&mut self) {
        if let Some(wave) = self.magic.wave.take() {
            if let Some(timer) = wave.timer {
                self.loop_handle.remove(timer);
            }
            self.queue_redraw();
        }
    }

    /// Let the glass come to rest and the light and the darker desktop fade.
    /// Returns whether there is something to wait for.
    pub(super) fn end_wave(&mut self, length: u64, sent: bool) -> bool {
        if !self.window_animations() {
            self.stop_wave();
            return false;
        }
        let since = Instant::now();
        let from = self.magic.strength(true, since);
        let Some(wave) = &mut self.magic.wave else {
            return false;
        };
        wave.ending.get_or_insert(Ending {
            since,
            length,
            from,
            sent,
        });
        self.queue_redraw();
        true
    }

    fn wake_glow(&mut self) {
        if !self.window_animations() {
            return;
        }
        let Some(wave) = &mut self.magic.wave else {
            return;
        };
        wave.changed = Instant::now();
        if wave.plain || wave.timer.is_some() {
            return;
        }
        wave.ticked = wave.changed;
        wave.timer = self
            .loop_handle
            .insert_source(Timer::from_duration(TICK), |_, _, data| {
                data.state.move_glow(Instant::now())
            })
            .ok();
    }

    fn move_glow(&mut self, now: Instant) -> TimeoutAction {
        let animate = self.window_animations();
        let Some(wave) = &mut self.magic.wave else {
            return TimeoutAction::Drop;
        };
        let pace = pace(now.duration_since(wave.changed).as_secs_f32());
        if pace <= 0. || wave.plain || !animate {
            wave.timer = None;
            return TimeoutAction::Drop;
        }
        let target = wave.target;
        wave.flow(now, pace);
        let stirred = wave.glass.stirred();
        let mut next = if stirred {
            Duration::from_millis(16)
        } else {
            TICK
        };
        if let Some((s, _)) = &self.magic.sheet {
            let area = reached(s.geometry.loc.to_f64(), target);
            let lit = self.magic_outputs_over(area);
            if stirred {
                let fastest_mhz = lit
                    .iter()
                    .filter_map(|o| o.current_mode().map(|m| m.refresh))
                    .filter(|&r| r > 0)
                    .max();
                if let Some(mhz) = fastest_mhz {
                    let frame_us =
                        (1_000_000_000u64 / mhz as u64).clamp(QUICK.as_micros() as u64, 16_667);
                    next = Duration::from_micros(frame_us);
                }
            }
            for output in lit {
                self.queue_redraw_output(&output);
            }
        }
        TimeoutAction::ToDuration(next)
    }

    pub(super) fn select_magic_area(&mut self, values: [f32; 4], plain: bool) {
        if self.magic.sheet.is_none() || self.locked() {
            self.stop_wave();
            return;
        }
        if !valid(values) {
            self.end_wave(CALM_MS, true);
            return;
        }
        // The sheet can still report a rectangle while it leaves.
        if self.magic.leaving.is_some() {
            return;
        }
        let target = values;
        if self
            .magic
            .wave
            .as_ref()
            .is_some_and(|w| w.target == target && w.plain == plain && w.ending.is_none())
        {
            return;
        }
        // The wave starts where the comet is now, not where the shake began.
        if let (Some(c), Some((s, _))) = (&self.magic.comet, &self.magic.sheet) {
            let p = c.point - s.geometry.loc.to_f64();
            self.magic.wave_origin = [p.x as f32, p.y as f32];
            self.stop_comet();
        }
        let hand = self.seat.get_pointer().map(|p| p.current_location());
        let hand = hand.zip(self.magic.sheet.as_ref()).map(|(p, (s, _))| {
            let p = p - s.geometry.loc.to_f64();
            [p.x as f32, p.y as f32]
        });
        let previous_target = self
            .magic
            .wave
            .as_ref()
            .filter(|w| {
                w.ending.is_none() && w.start.is_none_or(|s| s.elapsed().as_secs_f32() >= TRAVEL)
            })
            .map(|w| w.target);
        let wave = self.magic.wave.get_or_insert_with(|| {
            Box::new(Wave {
                target,
                plain,
                start: (!self.magic.wave_played).then(Instant::now),
                dim: std::array::from_fn(|_| Id::new()),
                glow: std::array::from_fn(|_| Id::new()),
                version: CommitCounter::default(),
                glass: Glass::new(),
                ticked: Instant::now(),
                changed: Instant::now(),
                timer: None,
                ending: None,
            })
        });
        self.magic.wave_played = true;
        if let Some(hand) = hand.filter(|_| wave.ending.is_none()) {
            // A drag comes in as often as the screen draws, and the glass goes
            // along at the same rate. The timer alone would be too slow.
            if wave.timer.is_some() {
                wave.flow(Instant::now(), 1.);
            }
            wave.glass.pushed(wave.target, target, hand);
        }
        wave.target = target;
        wave.plain = plain;
        wave.ending = None;
        wave.version.increment();
        self.wake_glow();
        if let (Some(old), Some((s, _))) = (previous_target, &self.magic.sheet) {
            let start = s.geometry.loc.to_f64();
            let area = reached(start, old).merge(reached(start, target));
            for output in self.magic_outputs_over(area) {
                self.queue_redraw_output(&output);
            }
        } else {
            self.queue_redraw();
        }
    }

    pub(crate) fn draw_magic_comet(
        &self,
        renderer: &mut GlesRenderer,
        output: &Output,
        scene: &mut Vec<SceneElement>,
    ) {
        // The first normal scene after enabling Magic Cursor warms the program.
        let Some(c) = &self.magic.comet else {
            if renderer
                .egl_context()
                .user_data()
                .get::<Program>()
                .is_none()
            {
                let _ = shader(renderer);
            }
            return;
        };
        let Some(shader) = shader(renderer) else {
            return;
        };
        let Some(bounds) = self.space.output_geometry(output) else {
            return;
        };
        if !bounds.to_f64().contains(c.point) || self.magic_blocked() {
            return;
        }
        let scale = output.current_scale().fractional_scale();
        let pos = c.point - bounds.loc.to_f64();
        let x = (pos.x * scale) as f32;
        let y = (pos.y * scale) as f32;
        let [vx, vy] = c.velocity;
        let speed = vx.hypot(vy).max(0.01);
        let fade =
            (1. - c.last.elapsed().as_secs_f32() / super::SETTLE_TIME.as_secs_f32()).clamp(0., 1.);
        let strength = c.strength * fade.sqrt();
        if strength < 0.01 {
            return;
        }
        let length = (56. + (speed * 9.).min(200.)) * strength * scale as f32;
        let dx = length * vx / speed;
        let dy = length * vy / speed;
        // Keep the whole glass ball of wave.frag inside the copy.
        let pad = 104. * scale as f32;
        let patch = Rect::new(
            (
                ((x - dx.max(0.) - pad).floor()) as i32,
                ((y - dy.max(0.) - pad).floor()) as i32,
            )
                .into(),
            (
                (dx.abs() + 2. * pad).ceil() as i32,
                (dy.abs() + 2. * pad).ceil() as i32,
            )
                .into(),
        );
        let screen = Rect::from_size(bounds.size.to_physical_precise_round(scale));
        let Some(geo) = patch.intersection(screen) else {
            return;
        };
        let Some(tex) = copy_scene(renderer, scene, geo, scale) else {
            return;
        };
        scene.insert(
            0,
            SceneElement::Magic(Band {
                id: Id::new(),
                version: CommitCounter::default(),
                field: Field {
                    time: c.born.elapsed().as_secs_f32(),
                    seed: c.seed,
                    ..Field::default()
                },
                geo,
                edge: geo,
                full: screen.size,
                shader,
                tex,
                scale: scale as f32,
                travel: -strength,
                pointer: (x, y, vx, vy),
                accent: crate::accent::rgb(),
                follow: self.magic.cfg.follow_selection,
                power: if self.magic.cfg.soft { 0.52 } else { 1. },
                alpha: 1.,
            }),
        );
    }

    pub(crate) fn draw_magic_wave(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        scene: &mut Vec<SceneElement>,
        at: usize,
        mirror: bool,
    ) {
        let animate = self.window_animations();
        let mut strength = self.magic.strength(animate, Instant::now());
        let (mut rest, mut ring) = (0., None);
        if let Some(ending) = self.magic.wave.as_ref().and_then(|w| w.ending) {
            let t = crate::scene::progress(ending.since, ending.length, Instant::now());
            if t >= 1. || !animate {
                self.stop_wave();
                return;
            }
            (strength, rest, ring) = ending.at(t as f32);
            self.queue_redraw();
        }
        let Some((s, _)) = &self.magic.sheet else {
            return;
        };
        let Some(bounds) = self.space.output_geometry(output) else {
            return;
        };
        let delta = bounds.loc - s.geometry.loc;
        let (dx, dy) = (delta.x as f32, delta.y as f32);
        let Some(wave) = &mut self.magic.wave else {
            return;
        };
        let Some(mode) = output.current_mode() else {
            return;
        };
        let full = output.current_transform().transform_size(mode.size);
        let screen = Rect::from_size(full);
        let oscale = output.current_scale().fractional_scale();
        let scale = oscale as f32;
        // Clip the bands, not the box. A clipped box grows an extra line at the seam.
        let edge = target(wave.target, oscale, [dx, dy]);
        if strength < 1. || rest > 0. {
            // The bands repaint on every step of the fade.
            wave.version.increment();
            wave.dim = std::array::from_fn(|_| Id::new());
        }
        let dims = dim_bands(screen, edge, &wave.dim, strength);
        scene.splice(at..at, dims.map(SceneElement::Plain));
        let accent = crate::accent::rgb();
        let plain = |scene: &mut Vec<SceneElement>| {
            let reach = scale.ceil() as i32;
            for r in crate::backdrop::shadow_bands(edge, reach, reach)
                .into_iter()
                .flatten()
            {
                if let Some(geo) = r.intersection(screen) {
                    scene.insert(
                        at,
                        SceneElement::Plain(SolidColorRenderElement::new(
                            Id::new(),
                            geo,
                            CommitCounter::default(),
                            [accent[0], accent[1], accent[2], 1.].map(|c| c * strength),
                            Kind::Unspecified,
                        )),
                    );
                }
            }
        };
        let Some(shader) = (animate && !wave.plain).then(|| shader(renderer)).flatten() else {
            plain(scene);
            return;
        };
        let t = wave
            .start
            .map_or(1., |start| start.elapsed().as_secs_f32() / TRAVEL);
        let moving = t < 1.;
        if moving {
            wave.version.increment();
        }
        let Some(image) = self.magic.desktop.as_ref().and_then(|desktop| {
            desktop
                .screens
                .iter()
                .zip(&desktop.images)
                .find(|(screen, _)| screen.output == *output)
                .and_then(|(_, image)| image.as_ref())
                .filter(|image| image.context == renderer.context_id())
        }) else {
            plain(scene);
            return;
        };
        let [ox, oy] = self.magic.wave_origin;
        let (x, y) = ((ox - dx) * scale, (oy - dy) * scale);
        let far = ox
            .max(s.geometry.size.w as f32 - ox)
            .hypot(oy.max(s.geometry.size.h as f32 - oy))
            * scale;
        let progress = 1. - (1. - t.min(1.)).powf(2.2);
        let radius = progress * (far + 90. * scale);
        let width = (46. + 74. * progress) * scale;
        let version = wave.version;
        let field = wave.glass.field([wave.target[2], wave.target[3]]);
        let usual = if self.magic.cfg.soft { 0.52 } else { 1. };
        let band = |id, geo, travel, pointer, follow, power| Band {
            id,
            version,
            field,
            geo,
            edge,
            full,
            shader: shader.clone(),
            tex: image.texture.clone(),
            scale,
            travel,
            pointer,
            accent,
            follow,
            power,
            alpha: strength,
        };
        let follow = self.magic.cfg.follow_selection;
        let opening = (x, y, radius, width);
        if moving {
            let pieces = if follow {
                box_ripple(screen, edge, radius, 2.4 * width, scale)
            } else {
                ripple(screen, [x, y], radius, 2.4 * width)
            };
            scene.splice(
                at..at,
                pieces.into_iter().map(|geo| {
                    SceneElement::Magic(band(Id::new(), geo, t, opening, follow, usual))
                }),
            );
        }
        let reach = (REACH * scale).ceil() as i32;
        let inside = (scale * 2.).ceil() as i32;
        let inside = inside.min(edge.size.w.min(edge.size.h) / 2);
        let bands = crate::backdrop::shadow_bands(edge, reach, inside);
        scene.splice(
            at..at,
            bands
                .into_iter()
                .zip(&wave.glow)
                .filter_map(|(r, id)| Some((r?.intersection(screen)?, id)))
                .map(|(geo, id)| {
                    // The shader grows the bend and the light from 1.1 to 1.5.
                    // Coming to rest is the same way back.
                    let travel =
                        (1. + t.min(1.)).min(if rest > 0. { 1.5 - 0.42 * rest } else { 2. });
                    SceneElement::Magic(band(id.clone(), geo, travel, opening, follow, usual))
                }),
        );
        if let Some(t) = ring {
            let way = 1. - (1. - t).powi(2);
            let (radius, width) = (way * SENT_REACH * scale, (26. + 40. * way) * scale);
            let ring = (x, y, radius, width);
            let pieces = box_ripple(screen, edge, radius, 2.4 * width, scale);
            // The shader draws a ring below 1 and fades it from a half on.
            let travel = 0.3 + 0.69 * t;
            // It starts right over the glow, so it fades in there instead of hiding it.
            let alpha = strength * (4. * t).min(1.);
            let pieces = pieces.into_iter().map(|geo| Band {
                alpha,
                ..band(Id::new(), geo, travel, ring, true, 0.6 * usual)
            });
            scene.splice(at..at, pieces.map(SceneElement::Magic));
        }
        if moving && !mirror {
            self.queue_redraw_output(output);
        }
    }
}

pub struct Band {
    id: Id,
    version: CommitCounter,
    field: Field,
    geo: Rect,
    edge: Rect,
    full: Size<i32, Physical>,
    shader: GlesTexProgram,
    tex: GlesTexture,
    scale: f32,
    travel: f32,
    pointer: (f32, f32, f32, f32),
    accent: [f32; 3],
    power: f32,
    follow: bool,
    /// Follows the sheet as it comes and goes.
    alpha: f32,
}

impl Element for Band {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.version
    }
    fn geometry(&self, _: Scale<f64>) -> Rect {
        self.geo
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size(self.tex.size().to_f64())
    }
}

impl RenderElement<GlesRenderer> for Band {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rect,
        damage: &[Rect],
        _: &[Rect],
    ) -> Result<(), GlesError> {
        let rect = |r: Rect| {
            (
                r.loc.x as f32,
                r.loc.y as f32,
                r.size.w as f32,
                r.size.h as f32,
            )
        };
        frame.render_texture_from_to(
            &self.tex,
            src,
            dst,
            damage,
            &[],
            Transform::Normal,
            self.alpha,
            Some(&self.shader),
            &[
                Uniform::new("band", rect(self.geo)),
                Uniform::new("box_rect", rect(self.edge)),
                Uniform::new("screen", (self.full.w as f32, self.full.h as f32)),
                Uniform::new("scale", self.scale),
                Uniform::new("travel", self.travel),
                Uniform::new("time", self.field.time),
                Uniform::new("seed", self.field.seed),
                Uniform::new("look", self.field.look),
                Uniform::new(
                    "swells",
                    UniformValue::Matrix3x3 {
                        matrices: vec![self.field.swells],
                        transpose: false,
                    },
                ),
                Uniform::new("follow", if self.follow { 1.0_f32 } else { 0.0 }),
                Uniform::new("pointer", self.pointer),
                Uniform::new(
                    "accent",
                    (self.accent[0], self.accent[1], self.accent[2], self.power),
                ),
            ],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::switcher::tests::headless_renderer;
    use smithay::backend::renderer::ImportMem;

    const PAPER: [u8; 4] = [200, 200, 200, 255];

    /// The glass around `edge` on a screen of plain paper, after some seconds.
    fn paint(r: &mut GlesRenderer, screen: i32, edge: Rect, scale: f32, glass: &Glass) -> Vec<u8> {
        let full: Size<i32, Physical> = (screen, 480).into();
        let pixels = PAPER.repeat((screen * 480) as usize);
        let tex = r
            .import_memory(&pixels, Fourcc::Abgr8888, (screen, 480).into(), false)
            .unwrap();
        let logical = [edge.size.w as f32 / scale, edge.size.h as f32 / scale];
        let shader = shader(r).expect("wave.frag compiles");
        let bands: Vec<_> = crate::backdrop::shadow_bands(edge, (REACH * scale) as i32, 2)
            .into_iter()
            .filter_map(|geo| geo?.intersection(Rect::from_size(full)))
            .map(|geo| {
                SceneElement::Magic(Band {
                    id: Id::new(),
                    version: CommitCounter::default(),
                    field: glass.field(logical),
                    geo,
                    edge,
                    full,
                    shader: shader.clone(),
                    tex: tex.clone(),
                    scale,
                    travel: 2.,
                    pointer: (0., 0., 0., 1.),
                    accent: [0.9, 0.4, 0.1],
                    follow: false,
                    power: 1.,
                    alpha: 1.,
                })
            })
            .collect();
        let size = (screen, 480).into();
        let out = copy_scene(r, &bands, Rect::from_size(full), 1.).unwrap();
        let mut bytes = vec![0; pixels.len()];
        let all = Rectangle::from_size(size);
        crate::screenshot::read_texture_into(r, &out, size, all, true, &mut bytes).unwrap();
        bytes
    }

    fn worn(seconds: i32) -> Glass {
        let mut glass = Glass::seeded(11);
        for _ in 0..seconds * 20 {
            glass.step(0.05, [360., 200.]);
        }
        glass
    }

    #[test]
    fn the_glass_is_one_piece_across_two_screens() {
        let Some(mut r) = headless_renderer() else {
            return;
        };
        let glass = worn(4);
        let whole = paint(
            &mut r,
            640,
            Rect::new((140, 140).into(), (360, 200).into()),
            1.,
            &glass,
        );
        let mut halves = [140, 140 - 320].map(|x| {
            let edge = Rect::new((x, 140).into(), (360, 200).into());
            paint(&mut r, 320, edge, 1., &glass)
        });
        for y in 0..480 {
            for (i, half) in halves.iter_mut().enumerate() {
                let row = &half[y * 1280..][..1280];
                let same = &whole[y * 2560 + i * 1280..][..1280];
                let apart = row.iter().zip(same).map(|(a, b)| a.abs_diff(*b)).max();
                assert!(apart <= Some(1), "row {y} of screen {i}: {apart:?}");
            }
        }
    }

    #[test]
    fn the_glass_is_uneven_moves_and_leaves_the_inside_alone() {
        let Some(mut r) = headless_renderer() else {
            return;
        };
        let edge = Rect::new((140, 140).into(), (360, 200).into());
        let early = paint(&mut r, 640, edge, 1., &worn(4));
        let late = paint(&mut r, 640, edge, 1., &worn(9));
        let red = |image: &[u8], x: usize, y: usize| i32::from(image[(y * 640 + x) * 4 + 2]);
        let empty = red(&early, 320, 240);
        for (x, y) in [(144, 144), (320, 144), (495, 335), (200, 300)] {
            assert_eq!(red(&early, x, y), empty, "inside at {x}, {y}");
        }
        assert_eq!(red(&early, 4, 4), empty, "beyond the reach");
        // The blue that the light takes away, 12 pixels above the edge.
        let along = |image: &[u8]| -> Vec<i32> { (150..490).map(|x| red(image, x, 128)).collect() };
        let (a, b) = (along(&early), along(&late));
        let range = a.iter().max().unwrap() - a.iter().min().unwrap();
        assert!(range > 25, "the light is even: {range}");
        let changed = a.iter().zip(&b).map(|(a, b)| (a - b).abs()).max().unwrap();
        assert!(changed > 15, "the light stands still: {changed}");
    }
    #[test]
    fn strips_cover_the_crest_once_even_at_display_edges() {
        let screen = Rect::from_size((320, 201).into());
        for pos in [[0., 0.], [153.5, 65.], [319., 200.]] {
            for radius in [1., 31., 166., 328.] {
                let pieces = ripple(screen, pos, radius, 15.);
                assert!(pieces.len() <= 16);
                for y in 0..201 {
                    for x in 0..320 {
                        let d = (x as f32 + 0.5 - pos[0]).hypot(y as f32 + 0.5 - pos[1]);
                        if (d - radius).abs() < 15. {
                            assert_eq!(pieces.iter().filter(|r| r.contains((x, y))).count(), 1);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_glass_is_flat_before_its_picture_fades() {
        let ending = Ending {
            since: Instant::now(),
            length: CALM_MS,
            from: 0.8,
            sent: false,
        };
        assert_eq!(ending.at(0.), (0.8, 0., None));
        assert_eq!(ending.at(1.), (0., 1., None));
        let mut last = ending.at(0.);
        for t in 1..=100 {
            let now = ending.at(t as f32 / 100.);
            assert!(now.0 <= last.0 && now.1 >= last.1);
            // The shader has taken the whole bend back at a rest of 0.95.
            if now.0 < 0.5 * ending.from {
                assert!(now.1 > 0.95, "a bent picture at {t}: {now:?}");
            }
            last = now;
        }
        let sent = Ending {
            sent: true,
            ..ending
        };
        assert_eq!(sent.at(0.5).2, Some(0.5));
    }

    #[test]
    fn the_glow_slows_down_and_stops_when_nothing_changes() {
        assert_eq!(pace(0.), 1.);
        assert_eq!(pace(LIVELY), 1.);
        assert!(pace(LIVELY + SLOWING / 2.) < 1.);
        assert_eq!(pace(LIVELY + SLOWING), 0.);
        let frag = include_str!("wave.frag");
        assert!(frag.contains(&format!("d > {REACH:.1}) discard")));
    }

    #[test]
    fn rounded_wave_covers_sides_and_corners_once() {
        let screen = Rect::from_size((640, 480).into());
        let edge = Rect::new((240, 180).into(), (160, 120).into());
        let pieces = box_ripple(screen, edge, 120., 30., 1.);
        assert!(pieces.len() <= 4);
        for point in [(120, 240), (320, 60), (520, 240), (155, 95), (482, 382)] {
            assert_eq!(pieces.iter().filter(|r| r.contains(point)).count(), 1);
        }
        assert!(!pieces.iter().any(|r| r.contains((320, 240))));
    }

    #[test]
    fn edges_cross_the_seam_without_an_extra_border() {
        let crop = [-240., -80., 600., 240.];
        assert!(valid(crop));
        let left = target(crop, 1.25, [-1280., -200.]);
        let right = target(crop, 2., [0., 0.]);
        assert_eq!(left.loc.x + left.size.w, 2050);
        assert_eq!(left.loc.y, 150);
        assert_eq!(right.loc.x, -480);
        assert_eq!(right.loc.y, -160);
    }

    #[test]
    fn local_crop_reaches_the_same_pixels_on_rotated_outputs() {
        use Transform::*;
        for transform in [
            Normal, _90, _180, _270, Flipped, Flipped90, Flipped180, Flipped270,
        ] {
            let full = transform.transform_size(Size::from((1920, 1080)));
            let screen = Rect::from_size(full);
            for scale in [1., 1.25, 1.5, 2.] {
                let crop = target([100., 160., 360., 220.], scale, [0., 0.]);
                assert!(screen.contains_rect(crop));
                assert_eq!(crop.loc.x, (100. * scale) as i32);
                assert_eq!(crop.size.h, (220. * scale) as i32);
            }
            assert!(!valid([0.; 4]));
            assert!(!valid([f32::NAN; 4]));
        }
    }

    #[test]
    fn move_glow_matches_display_refresh_when_stirred() {
        let (_events, mut state, output) = super::super::tests::test_core();
        // Plugged test output has 60 Hz mode (60_000 mHz).
        assert_eq!(output.current_mode().map(|m| m.refresh), Some(60_000));
        let (peer, _child) = std::os::unix::net::UnixStream::pair().unwrap();
        state.set_test_sheet(Some(peer), (400., 300.).into());
        state.select_magic_area([100., 100., 300., 200.], false);
        // Simulate a drag push so wave.glass.stirred() becomes true.
        state.select_magic_area([140., 100., 300., 200.], false);
        assert!(state.magic.wave.as_ref().unwrap().glass.stirred());
        let action = state.move_glow(Instant::now() + Duration::from_millis(16));
        match action {
            TimeoutAction::ToDuration(d) => {
                assert!(
                    d >= Duration::from_millis(16) && d <= Duration::from_millis(17),
                    "expected ~60 Hz interval, got {d:?}"
                );
            }
            other => panic!("expected ToDuration, got {other:?}"),
        }
    }
}
