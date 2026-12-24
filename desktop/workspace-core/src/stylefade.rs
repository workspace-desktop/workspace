//! The change between the light and the dark style, and to another accent color.
//!
//! The bars, the wallpaper and every app repaint on their own, each a few
//! frames after the other. While they do, every screen shows a copy of its last
//! frame, which then fades out over the new look. [`WorkspaceCore::switch_style`] is
//! the one place for it: it takes the copies first, and only then tells its
//! caller to write the setting that the others listen to.
//!
//! The copy is the Core's own texture and never a client's buffer. The scene
//! below goes on as always, so clients get their frame callbacks, input goes
//! where it went, the pointer is drawn on top, and captures, which compose their
//! own scene, never see a copy.

use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};
use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::damage::OutputDamageTracker;
use smithay::backend::renderer::element::{Element, Id, Kind, RenderElement};
use smithay::backend::renderer::gles::{GlesError, GlesFrame, GlesRenderer, GlesTexture};
use smithay::backend::renderer::utils::CommitCounter;
use smithay::backend::renderer::{Bind, ContextId, Offscreen, Renderer, Texture};
use smithay::output::Output;
use smithay::utils::{Buffer, Physical, Rectangle, Scale, Size, Transform};

use crate::blur::OwnedTex;
use crate::state::WorkspaceCore;

/// How many changes in a row may fade before one goes without.
const MAX_CHAINED: u8 = 3;
/// How long the copy takes to fade out, at the normal speed.
const FADE_MS: u64 = 280;
/// A screen that paints no frame in this time goes without a copy.
const COPY_LIMIT: Duration = Duration::from_millis(60);
/// The fade waits until the clients have been quiet for this long.
const QUIET: Duration = Duration::from_millis(70);
/// It never starts before this and never waits longer than [`HOLD_MAX`].
const HOLD_MIN: Duration = Duration::from_millis(110);
const HOLD_MAX: Duration = Duration::from_millis(250);
/// The same for a color from config.json. The shell reads that file again 150 ms
/// after it was written (`workspace-theme/theme.js`).
const LOOK_HOLD_MIN: Duration = Duration::from_millis(230);
const LOOK_HOLD_MAX: Duration = Duration::from_millis(400);
/// The largest screen that gets a copy, in pixels (64 MiB).
const MAX_PIXELS: i64 = 16_777_216;

struct Cover {
    tex: OwnedTex,
    context: ContextId<GlesTexture>,
    id: Id,
    version: CommitCounter,
    /// When the fade began. `None` while the clients repaint.
    fading: Option<Instant>,
    /// The copy shows the sign that the microphone is on.
    indicator: bool,
}

impl Cover {
    fn alpha(&self, now: Instant) -> f32 {
        self.fading.map_or(1., |since| {
            let t = crate::scene::progress(since, FADE_MS, now);
            (1. - crate::scene::curve().ease_unit(t)).clamp(0., 1.) as f32
        })
    }
}

struct Hold {
    since: Instant,
    /// The last time a client drew something new.
    drawn: Option<Instant>,
    /// It never ends before this and never after that.
    min: Duration,
    max: Duration,
}

impl Hold {
    /// How much longer to wait, zero when the fade can start.
    fn left(&self, now: Instant) -> Duration {
        let held = now.saturating_duration_since(self.since);
        let quiet = self.drawn.map_or(QUIET, |at| {
            QUIET.saturating_sub(now.saturating_duration_since(at))
        });
        quiet
            .max(self.min.saturating_sub(held))
            .min(self.max.saturating_sub(held))
    }
}

#[derive(Default)]
pub(crate) struct StyleFade {
    covers: HashMap<Output, Cover>,
    /// The screens whose next frame is to be copied.
    waiting: Vec<Output>,
    /// The style to change to once every copy is there.
    next: Option<bool>,
    /// That change comes with a new color from config.json.
    look: bool,
    /// Who waits for the copies before writing the setting.
    ready: Vec<mpsc::Sender<()>>,
    calls: Vec<async_channel::Sender<()>>,
    hold: Option<Hold>,
    timer: Option<calloop::RegistrationToken>,
    /// Changes in a row that began while the last one was still on the screen.
    chained: u8,
    /// Counts the changes, so a late call for one does not end the next.
    round: u32,
    /// The style was read from the desktop's settings at least once.
    pub(crate) known: bool,
}

impl StyleFade {
    fn idle(&self) -> bool {
        self.covers.is_empty() && self.waiting.is_empty()
    }

    /// Everyone who waits may write the setting now.
    fn answer(&mut self) {
        for tx in self.ready.drain(..) {
            let _ = tx.send(());
        }
        for reply in self.calls.drain(..) {
            let _ = reply.try_send(());
        }
    }

    #[cfg(test)]
    pub(crate) fn covered(&self) -> usize {
        self.covers.len()
    }

    #[cfg(test)]
    pub(crate) fn hold_limits(&self) -> Option<(Duration, Duration)> {
        self.hold.as_ref().map(|h| (h.min, h.max))
    }

    #[cfg(test)]
    pub(crate) fn waits_for_a_timer(&self) -> bool {
        self.timer.is_some()
    }

    #[cfg(test)]
    pub(crate) fn holds(&self) -> bool {
        self.hold.is_some()
    }
}

/// The size of the composed frame: the mode, turned the way the screen is.
fn frame_size(output: &Output) -> Option<Size<i32, Physical>> {
    let mode = output.current_mode()?;
    let size = output.current_transform().transform_size(mode.size);
    (size.w > 0 && size.h > 0 && i64::from(size.w) * i64::from(size.h) <= MAX_PIXELS)
        .then_some(size)
}

fn copy<E: RenderElement<GlesRenderer>>(
    renderer: &mut GlesRenderer,
    elements: &[E],
    output: &Output,
) -> Option<OwnedTex> {
    let size = frame_size(output)?;
    let tex: GlesTexture = renderer
        .create_buffer(Fourcc::Abgr8888, (size.w, size.h).into())
        .ok()?;
    let mut tex = OwnedTex(tex);
    let mut target = renderer.bind(&mut tex.0).ok()?;
    let scale = output.current_scale().fractional_scale();
    OutputDamageTracker::new(size, scale, Transform::Normal)
        .render_output(renderer, &mut target, 0, elements, [0.1, 0.1, 0.1, 1.])
        .ok()?;
    drop(target);
    Some(tex)
}

impl WorkspaceCore {
    /// Change to the dark or the light style. `ready` hears once the copies are
    /// taken, or right away when there is nothing to fade: write
    /// `org.gnome.desktop.interface color-scheme` then.
    pub(crate) fn switch_style(&mut self, dark: bool) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        self.style_fade.ready.push(tx);
        self.begin_style_fade(dark);
        rx
    }

    /// [`WorkspaceCore::switch_style`] for a shell component on the bus.
    pub(crate) fn switch_style_for(&mut self, dark: bool, reply: async_channel::Sender<()>) {
        self.style_fade.calls.push(reply);
        self.begin_style_fade(dark);
    }

    /// The accent color is about to change in config.json, the style stays.
    /// `reply` hears once the copies are taken: write the file then.
    pub(crate) fn fade_look_for(&mut self, reply: async_channel::Sender<()>) {
        self.style_fade.look = true;
        self.fade_wallpaper_for(reply);
    }

    /// The new style is there, and now its wallpaper. `reply` hears once the copies
    /// are taken: show it then.
    pub(crate) fn fade_wallpaper_for(&mut self, reply: async_channel::Sender<()>) {
        self.style_fade.calls.push(reply);
        if self.style_fade.next.is_none() {
            self.take_style_copies(self.overview.dark);
        }
    }

    /// The desktop's setting says `dark`. Most of the time the Core knows, since
    /// the shell asks it first. When another program wrote the setting this is
    /// the first word of it: some clients may have repainted by now, and the
    /// rest still goes smoothly.
    pub(crate) fn style_changed(&mut self, dark: bool) {
        let first = !std::mem::replace(&mut self.style_fade.known, true);
        if self.style_fade.next.unwrap_or(self.overview.dark) == dark {
            return;
        }
        if first {
            self.overview.dark = dark;
            self.queue_redraw();
        } else {
            self.begin_style_fade(dark);
        }
    }

    fn begin_style_fade(&mut self, dark: bool) {
        if self.style_fade.next.unwrap_or(self.overview.dark) == dark {
            // Done already, or the copies for this very change are on their way.
            if self.style_fade.next.is_none() {
                self.style_fade.answer();
            }
            return;
        }
        self.take_style_copies(dark);
    }

    fn take_style_copies(&mut self, dark: bool) {
        self.style_fade.next = Some(dark);
        self.style_fade.round = self.style_fade.round.wrapping_add(1);
        self.style_fade.chained = if self.style_fade.idle() {
            0
        } else {
            self.style_fade.chained.saturating_add(1)
        };
        // Each copy is of the copy before it. A program that keeps switching
        // would hold one old picture over windows that still take clicks.
        let possible = self.style_fade.chained < MAX_CHAINED
            && self.window_animations()
            && !self.locked()
            && !self.idle.blanked()
            && !self.intro.covers()
            && self.modal.is_none()
            && !crate::state::low_memory_mode();
        let screens: Vec<Output> = if possible {
            self.space
                .outputs()
                .filter(|o| frame_size(o).is_some())
                // A game or a film keeps the screen, and its direct scan-out.
                .filter(|o| crate::barhide::hidden(self, o) == 0.)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        self.keep_style_covers(|o| screens.contains(o));
        self.style_fade.waiting = screens;
        if self.style_fade.waiting.is_empty() {
            self.style_copied();
            return;
        }
        self.style_timer(COPY_LIMIT);
        self.queue_redraw();
    }

    /// Take the other copies away. What is below them shows again, so it has to
    /// be drawn.
    fn keep_style_covers(&mut self, keep: impl Fn(&Output) -> bool) {
        let before = self.style_fade.covers.len();
        self.style_fade.covers.retain(|o, _| keep(o));
        if self.style_fade.covers.len() < before {
            self.queue_redraw();
        }
    }

    /// The same as soon as the event loop is back, but not for another change
    /// that began in the meantime.
    fn style_copied_soon(&mut self) {
        let round = self.style_fade.round;
        self.loop_handle.insert_idle(move |data| {
            if data.state.style_fade.round == round {
                data.state.style_copied();
            }
        });
    }

    /// Every copy is there, or late. The new style starts below them.
    fn style_copied(&mut self) {
        let fade = &mut self.style_fade;
        let late = std::mem::take(&mut fade.waiting);
        let (min, max) = if std::mem::take(&mut fade.look) {
            (LOOK_HOLD_MIN, LOOK_HOLD_MAX)
        } else {
            (HOLD_MIN, HOLD_MAX)
        };
        let Some(dark) = fade.next.take() else {
            return;
        };
        fade.answer();
        // An older copy in mid fade must not come back in full.
        self.keep_style_covers(|o| !late.contains(o));
        let fade = &mut self.style_fade;
        if fade.covers.is_empty() {
            self.drop_style_covers();
            self.stop_style_timer();
        } else {
            for cover in fade.covers.values_mut() {
                cover.fading = None;
            }
            fade.hold = Some(Hold {
                since: Instant::now(),
                drawn: None,
                min,
                max,
            });
            self.style_timer(min);
        }
        if self.overview.dark != dark {
            self.overview.dark = dark;
            self.queue_redraw();
        }
    }

    fn stop_style_timer(&mut self) {
        if let Some(old) = self.style_fade.timer.take() {
            self.loop_handle.remove(old);
        }
    }

    fn style_timer(&mut self, after: Duration) {
        self.stop_style_timer();
        let armed = self
            .loop_handle
            .insert_source(Timer::from_duration(after), |_, _, data| {
                match data.state.style_step(Instant::now()) {
                    Some(next) => TimeoutAction::ToDuration(next),
                    None => {
                        data.state.style_fade.timer = None;
                        TimeoutAction::Drop
                    }
                }
            });
        match armed {
            Ok(token) => self.style_fade.timer = Some(token),
            // Without a clock nothing may stay on the screen.
            Err(_) => self.end_style_fade(),
        }
    }

    /// The next step of the change, and how long until the one after it. Two
    /// or three for the whole change.
    fn style_step(&mut self, now: Instant) -> Option<Duration> {
        if self.style_fade.next.is_some() {
            // `style_copied` arms its own timer and takes this one out.
            self.style_copied_soon();
            return Some(HOLD_MAX);
        }
        if let Some(hold) = &self.style_fade.hold {
            let left = hold.left(now);
            if !left.is_zero() {
                return Some(left.max(Duration::from_millis(5)));
            }
            self.style_fade.hold = None;
            for cover in self.style_fade.covers.values_mut() {
                cover.fading = Some(now);
            }
            self.queue_redraw();
            // The copies go here, also when the screens stop painting.
            let length = Duration::from_millis(FADE_MS).mul_f64(crate::scene::time_scale());
            return Some(length + Duration::from_millis(1));
        }
        self.drop_style_covers();
        None
    }

    /// Free the copies now. The renderers delete dropped textures only when
    /// told, and an idle desktop has no next frame to do it.
    fn drop_style_covers(&mut self) {
        self.style_fade.hold = None;
        self.keep_style_covers(|_| false);
        // Also those that a frame or a new change took away before.
        crate::blur::clean_dropped(self, None);
    }

    /// Stop at once, for the lock screen. Nobody is left waiting.
    pub(crate) fn end_style_fade(&mut self) {
        self.drop_style_covers();
        self.style_copied();
        self.stop_style_timer();
    }

    /// A client drew something new.
    pub(crate) fn note_style_commit(&mut self) {
        if let Some(hold) = &mut self.style_fade.hold {
            hold.drawn = Some(Instant::now());
        }
    }

    /// Lay the copy over the finished frame of `output`, behind its first
    /// `pointer` elements, and take a new copy when one is asked for.
    /// `indicator` says that the frame shows the sign that the microphone is on.
    pub(crate) fn paint_style_fade<E>(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        elements: &mut Vec<E>,
        pointer: usize,
        indicator: bool,
    ) where
        E: RenderElement<GlesRenderer> + From<CoverElement>,
    {
        if self.style_fade.idle() {
            return;
        }
        let at = pointer.min(elements.len());
        let now = Instant::now();
        let context = renderer.context_id();
        let size = frame_size(output);
        // Nothing may hide a system prompt or the microphone's sign.
        let modal = self.modal.is_some();
        let animate = self.window_animations();
        if let Some(cover) = self.style_fade.covers.get_mut(output) {
            let tex = cover.tex.0.size();
            let alpha = cover.alpha(now);
            let fits = size.is_some_and(|s| (s.w, s.h) == (tex.w, tex.h));
            if !fits
                || cover.context != context
                || modal
                || !animate
                || (indicator && !cover.indicator)
            {
                self.style_fade.covers.remove(output);
            } else if alpha > 0. {
                if cover.fading.is_some() {
                    cover.version.increment();
                }
                let element = CoverElement {
                    id: cover.id.clone(),
                    version: cover.version,
                    tex: cover.tex.0.clone(),
                    alpha,
                };
                let fading = cover.fading.is_some();
                elements.insert(at, element.into());
                if fading {
                    self.queue_redraw_output(output);
                }
            }
        }
        let Some(i) = self.style_fade.waiting.iter().position(|o| o == output) else {
            return;
        };
        self.style_fade.waiting.swap_remove(i);
        // What is on the screen right now, an earlier copy in mid fade included.
        match copy(renderer, &elements[at..], output) {
            Some(tex) => {
                self.style_fade.covers.insert(
                    output.clone(),
                    Cover {
                        tex,
                        context,
                        id: Id::new(),
                        version: CommitCounter::default(),
                        fading: None,
                        indicator,
                    },
                );
            }
            None => {
                tracing::debug!(output = %output.name(), "style: no copy of this screen");
                // This frame still has the earlier copy, so ask for another.
                if self.style_fade.covers.remove(output).is_some() {
                    self.queue_redraw_output(output);
                }
            }
        }
        if self.style_fade.waiting.is_empty() {
            self.style_copied_soon();
        }
    }
}

/// The copy on its screen, pixel for pixel.
pub struct CoverElement {
    id: Id,
    version: CommitCounter,
    tex: GlesTexture,
    alpha: f32,
}

// No opaque region: a covered client would get no frame callbacks, and the fade
// waits for exactly its next frame.
impl Element for CoverElement {
    fn id(&self) -> &Id {
        &self.id
    }
    fn current_commit(&self) -> CommitCounter {
        self.version
    }
    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size(self.tex.size().to_f64())
    }
    fn geometry(&self, _: Scale<f64>) -> Rectangle<i32, Physical> {
        let size = self.tex.size();
        Rectangle::from_size((size.w, size.h).into())
    }
    fn alpha(&self) -> f32 {
        self.alpha
    }
    fn kind(&self) -> Kind {
        Kind::Unspecified
    }
}

impl RenderElement<GlesRenderer> for CoverElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        _: &[Rectangle<i32, Physical>],
    ) -> Result<(), GlesError> {
        frame.render_texture_from_to(
            &self.tex,
            src,
            dst,
            damage,
            &[],
            Transform::Normal,
            self.alpha,
            None,
            &[],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fade_waits_for_quiet_clients_and_never_longer_than_the_limit() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let mut hold = Hold {
            since: t0,
            drawn: None,
            min: HOLD_MIN,
            max: HOLD_MAX,
        };
        // Nothing drew yet: wait, up to the limit.
        assert!(!hold.left(at(120)).is_zero());
        assert!(hold.left(at(250)).is_zero());
        // One client drew early. The others get the minimum.
        hold.drawn = Some(at(10));
        assert_eq!(hold.left(at(90)), Duration::from_millis(20));
        assert!(hold.left(at(110)).is_zero());
        // Still drawing.
        hold.drawn = Some(at(140));
        assert_eq!(hold.left(at(150)), Duration::from_millis(60));
        // A film never stops drawing.
        hold.drawn = Some(at(249));
        assert!(hold.left(at(250)).is_zero());
    }
}
