//! The W that gives Voice and the live helper a face. Both use this code.
//! Nothing here is loaded until one of them shows it.
mod gpu;
mod motion;

use crate::{cfgwatch, overlay::OverlayElement, CalloopData};
use calloop::{
    timer::{TimeoutAction, Timer},
    RegistrationToken,
};
pub(crate) use gpu::release;
pub(crate) use motion::Mood;
use smithay::{
    backend::renderer::gles::GlesRenderer,
    output::Output,
    utils::{Logical, Point, Rectangle},
};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

pub(crate) type Rect = Rectangle<i32, Logical>;
/// The approved orange, in linear light.
const ORANGE: [f32; 3] = [0.847, 0.105, 0.];
const FADE: f32 = 0.22;

/// The assistant block of config.json.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) struct Options {
    pub show: bool,
    pub size: i32,
    pub accent: bool,
}

impl Options {
    pub fn read() -> Self {
        thread_local! {static CACHE: std::cell::RefCell<Option<cfgwatch::Cached<Options>>> = const {std::cell::RefCell::new(None)};}
        CACHE.with_borrow_mut(|cache| cfgwatch::cached(cache, Self::parse))
    }

    fn parse(doc: Option<&serde_json::Value>) -> Self {
        let opts = doc.map_or(&serde_json::Value::Null, |d| &d["assistant"]);
        Self {
            show: opts["show"] != false,
            size: opts["size"].as_i64().unwrap_or(80).clamp(64, 96) as i32,
            accent: opts["accent"] == true,
        }
    }
}

/// What is going on around the W in this frame. Places are global.
pub(crate) struct Scene<'a> {
    pub output: &'a Output,
    /// Top left corner of the output.
    pub origin: Point<i32, Logical>,
    pub mood: Mood,
    /// Loudness of the microphone, 0 to 1.
    pub voice: f32,
    /// Goes up each time it understood a request.
    pub understood: u64,
    /// The thing it is talking about.
    pub target: Option<Point<i32, Logical>>,
    pub pointer: Option<Point<i32, Logical>>,
    /// Reduced motion.
    pub calm: bool,
    pub options: Options,
    pub handle: &'a calloop::LoopHandle<'static, CalloopData>,
}

pub(crate) struct Face {
    motion: motion::Motion,
    picture: Option<gpu::Picture>,
    /// Reduced motion fades from the last still picture to this one.
    last: Option<(gpu::Picture, Instant)>,
    drawn: Mood,
    /// Where it is. It glides to a new home instead of jumping there.
    place: Option<[motion::Spring; 2]>,
    seen: Instant,
    /// Since when it has been put away. The pill fades out after that.
    stored: Option<Instant>,
    /// On its way to a new place.
    pub gliding: bool,
    pub bounds: Rect,
    timer: Rc<Cell<Option<(Instant, RegistrationToken)>>>,
}

impl Face {
    pub fn new(now: Instant) -> Self {
        Self {
            motion: motion::Motion::new(now, 0x574f_524b),
            picture: None,
            last: None,
            drawn: Mood::Sleep,
            place: None,
            seen: now,
            stored: None,
            gliding: false,
            bounds: Rect::default(),
            timer: Rc::default(),
        }
    }

    pub fn poke(&mut self, now: Instant) {
        self.motion.poke(now);
    }

    /// Put away and faded out.
    pub fn gone(&self) -> bool {
        self.stored
            .is_some_and(|t| self.seen.saturating_duration_since(t).as_secs_f32() >= FADE)
    }

    /// Forget its place, so that it unfolds at the next one.
    pub fn hide(&mut self) {
        self.bounds = Rect::default();
        self.place = None;
    }

    /// Draw the W so that it fills `home` at rest. The picture is larger,
    /// because it opens, leans and hops past its own edge. `pull` is how
    /// fast it glides to a new home, and 0 puts it there at once.
    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        renderer: &mut GlesRenderer,
        scene: &Scene<'_>,
        home: Rect,
        pull: f32,
        alpha: f32,
        now: Instant,
        out: &mut Vec<OverlayElement>,
    ) -> bool {
        let dt = now.saturating_duration_since(self.seen).as_secs_f32();
        self.seen = now;
        let goal = [home.loc.x as f32, home.loc.y as f32];
        let old = self.place;
        let place = self
            .place
            .get_or_insert_with(|| goal.map(motion::Spring::still));
        let mut gliding = false;
        for (spring, goal) in place.iter_mut().zip(goal) {
            if pull > 0. && !scene.calm {
                spring.step(goal, dt.min(0.1), pull, 1.);
                gliding |= !spring.settle(goal, 0.3);
            } else {
                *spring = motion::Spring::still(goal);
            }
        }
        let at = place.map(|s| s.at);
        let moved = old.map_or([0.; 2], |old| {
            [0, 1].map(|i| (at[i] - old[i].at) / home.size.w as f32)
        });
        let at = Point::from((at[0].round() as i32, at[1].round() as i32));
        let body = Rect::new(at, home.size);
        self.motion.update(
            now,
            motion::Senses {
                mood: scene.mood,
                voice: scene.voice,
                look: scene.target.map(|p| direction(body, p)),
                pointer: scene.pointer.map(|p| direction(body, p)),
                moved,
                understood: scene.understood,
                calm: scene.calm,
            },
        );
        if scene.calm && self.drawn != scene.mood {
            self.last = self.picture.take().map(|p| (p, now));
        }
        self.drawn = scene.mood;
        let fade = self.last.as_ref().map_or(1., |(_, since)| {
            now.saturating_duration_since(*since).as_secs_f32() / FADE
        });
        if fade >= 1. {
            self.last = None;
        }
        self.stored = self.motion.asleep().then(|| self.stored.unwrap_or(now));
        let alpha = self.stored.map_or(alpha, |t| {
            let age = now.saturating_duration_since(t).as_secs_f32();
            alpha * (1. - age / FADE).max(0.)
        });
        let cap = if scene.options.accent {
            crate::accent::rgb().map(|x| ((x + 0.055) / 1.055).powf(2.4))
        } else {
            ORANGE
        };
        let side = (home.size.w as f32 * gpu::ROOM).round() as i32;
        let edge = (side - home.size.w) / 2;
        let local = Rect::new(
            at - scene.origin - Point::from((edge, edge)),
            (side, side).into(),
        );
        let scale = scene.output.current_scale().fractional_scale();
        self.bounds = Rect::default();
        let Some(image) = gpu::Picture::draw(
            &mut self.picture,
            renderer,
            local,
            scale,
            alpha * (2. * fade).min(1.),
            self.motion.pose,
            cap,
        ) else {
            return false;
        };
        out.push(image);
        if let Some((picture, _)) = &self.last {
            out.push(picture.element(local, scale, alpha * (2. - 2. * fade).min(1.)));
        }
        self.bounds = body;
        let mut next = self.motion.next;
        let fading = self.last.is_some() || self.stored.is_some() && !self.gone();
        if gliding || fading {
            let soon = now + Duration::from_millis(12);
            next = Some(next.map_or(soon, |t| t.min(soon)));
        }
        if let Some(at) = next {
            self.wake(scene, at);
        }
        self.gliding = gliding;
        true
    }

    /// Draw this output again at a set time. Between gestures this is one
    /// timer that is seconds away.
    pub fn wake(&self, scene: &Scene<'_>, at: Instant) {
        if let Some((old, token)) = self.timer.take() {
            if old <= at && old > self.seen {
                self.timer.set(Some((old, token)));
                return;
            }
            scene.handle.remove(token);
        }
        let output = scene.output.clone();
        let pending = Rc::downgrade(&self.timer);
        let timer = scene
            .handle
            .insert_source(Timer::from_deadline(at), move |_, _, data| {
                if let Some(pending) = pending.upgrade() {
                    pending.take();
                    data.state.queue_redraw_output(&output);
                }
                TimeoutAction::Drop
            });
        if let Ok(token) = timer {
            self.timer.set(Some((at, token)));
        }
    }

    /// Whether a click lands on the W itself. Only asked on a button press.
    pub fn hit(&self, pos: Point<f64, Logical>) -> bool {
        if self.bounds.is_empty() {
            return false;
        }
        let half = self.bounds.size.to_f64().w / 2.;
        let p = pos - self.bounds.loc.to_f64() - Point::from((half, half));
        let k = 1. / (half * gpu::ROOM as f64);
        let (x, y) = ((p.x * k) as f32, (-p.y * k) as f32);
        x.abs() <= 1. && y.abs() <= 1. && self.motion.pose.contains(x, y)
    }
}

/// From the middle of the W towards a place: right and down are positive.
fn direction(from: Rect, to: Point<i32, Logical>) -> [f32; 2] {
    let d = to - from.loc - Point::from((from.size.w / 2, from.size.h / 2));
    let (x, y) = (d.x as f32, d.y as f32);
    let far = x.hypot(y).max(from.size.w as f32);
    [x / far, y / far]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_have_safe_defaults() {
        let usual = Options {
            show: true,
            size: 80,
            accent: false,
        };
        assert_eq!(Options::parse(None), usual);
        for (text, want) in [
            (r#"{"assistant":7}"#, usual),
            (
                r#"{"assistant":{"show":"no","size":"big","accent":1}}"#,
                usual,
            ),
            (
                r#"{"assistant":{"show":false,"size":900,"accent":true}}"#,
                Options {
                    show: false,
                    size: 96,
                    accent: true,
                },
            ),
        ] {
            let doc = serde_json::from_str(text).unwrap();
            assert_eq!(Options::parse(Some(&doc)), want, "{text}");
        }
    }

    #[test]
    fn it_looks_the_right_way() {
        let home = Rect::new((100, 100).into(), (80, 80).into());
        assert_eq!(direction(home, (140, 140).into()), [0., 0.]);
        assert_eq!(direction(home, (1140, 140).into()), [1., 0.]);
        let [x, y] = direction(home, (0, 0).into());
        assert!(x < -0.6 && y < -0.6);
    }
}
