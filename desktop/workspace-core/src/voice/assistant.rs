//! The W is the face of Voice. It sits beside the words in the card, and
//! stays a moment longer than the card to fold itself away.
use super::{
    card::{Answer, Card},
    Phase, Voice,
};
use crate::{
    assistant::{Face, Mood, Options, Rect, Scene},
    overlay::OverlayElement,
    WorkspaceCore,
};
use smithay::{
    backend::renderer::gles::GlesRenderer,
    output::Output,
    utils::{Logical, Point},
};
use std::time::{Duration, Instant};

const GAP: i32 = 18;
/// Start folding this long before a card closes by itself.
const FOLD: Duration = Duration::from_millis(320);

/// The face of one card.
pub(super) struct Portrait {
    pub options: Options,
    face: Option<Box<Face>>,
    home: Rect,
}

/// The W after its card closed.
pub(super) struct Leaving {
    portrait: Portrait,
    output: Output,
    calm: bool,
    since: Instant,
}

impl Portrait {
    pub fn new(compact: bool) -> Option<Self> {
        let options = Options::read();
        (options.show && !compact).then(|| Self {
            options,
            face: None,
            home: Rect::default(),
        })
    }

    /// Width of the card that belongs to the W.
    pub fn inset(&self, card: i32) -> i32 {
        self.side(card) + GAP
    }

    fn side(&self, card: i32) -> i32 {
        self.options.size.min(card / 4)
    }

    pub fn height(&self, card: i32) -> i32 {
        46 + self.side(card) + GAP
    }

    /// In the small label of a conversation.
    pub fn stand(&mut self, home: Rect) {
        self.home = home;
    }

    #[cfg(test)]
    pub fn home(&self) -> Rect {
        self.home
    }

    /// `card` is the place of the whole card on the desktop.
    pub fn seat(&mut self, card: Rect) {
        let side = self.side(card.size.w);
        // Tall answers keep it beside their first lines.
        let room = (card.size.h - 46).min(side + 2 * GAP);
        let top = 46 + ((room - side) / 2).max(0) - 4;
        self.home = Rect::new(card.loc + Point::from((GAP, top)), (side, side).into());
    }
}

impl Card {
    pub(super) fn poke(&mut self, pos: Point<i32, Logical>) -> bool {
        let face = self.portrait.as_mut().and_then(|p| p.face.as_mut());
        let Some(face) = face.filter(|f| f.hit(pos.to_f64())) else {
            return false;
        };
        face.poke(Instant::now());
        true
    }

    pub(super) fn leave(&mut self, now: Instant) -> Option<Leaving> {
        let portrait = self.portrait.take()?;
        portrait.face.as_ref()?;
        Some(Leaving {
            portrait,
            output: self.output(),
            calm: self.reduced,
            since: now,
        })
    }
}

impl Voice {
    /// The W is on the Voice card, so the one on the desktop steps out.
    pub(crate) fn has_face(&self) -> bool {
        let portrait = self.card.as_ref().and_then(|c| c.portrait.as_ref());
        portrait.is_some_and(|p| p.face.is_some())
    }

    /// What the W should look like, how loud the microphone is, and whether
    /// the spoken words were understood.
    pub(crate) fn assistant_state(&self, now: Instant) -> Option<(Mood, f32, u64)> {
        let card = self.card.as_ref()?;
        let mood = match self.phase {
            Phase::Idle => return None,
            Phase::Setup | Phase::Prompt => Mood::Wait,
            Phase::Starting | Phase::Ready | Phase::Opening => Mood::Idle,
            Phase::Listening => Mood::Listen,
            Phase::Staying if card.hearing => Mood::Listen,
            Phase::Muted if card.folded => Mood::Sleep,
            Phase::Staying if card.folded => Mood::Idle,
            Phase::Staying | Phase::Muted if card.reading() => Mood::Speak,
            Phase::Staying | Phase::Muted if card.answer == Some(Answer::Failure) => Mood::Fail,
            Phase::Staying | Phase::Muted if card.launch.is_some() => Mood::Work,
            Phase::Staying | Phase::Muted => Mood::Done,
            Phase::Stopping | Phase::Decoding => Mood::Think,
            Phase::Submitted | Phase::Loading if card.reading() => Mood::Speak,
            Phase::Submitted | Phase::Loading => Mood::Think,
            Phase::Cancelling => Mood::Stop,
            Phase::Reaping => Mood::Fail,
            Phase::Done if !card.reduced && self.deadline.is_some_and(|at| at <= now + FOLD) => {
                Mood::Sleep
            }
            Phase::Done if card.answer == Some(Answer::Failure) => Mood::Fail,
            // An app it started has not opened its window yet.
            Phase::Done if card.launch.is_some() => Mood::Work,
            Phase::Done => Mood::Done,
        };
        Some((mood, card.target, u64::from(!card.transcript.is_empty())))
    }
}

impl WorkspaceCore {
    /// Draw the W of the open card. `target` is the window it talks about.
    pub(super) fn voice_portrait(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        target: Option<Rect>,
        out: &mut Vec<OverlayElement>,
    ) {
        let now = Instant::now();
        let Some((mut mood, voice, understood)) = self.voice.assistant_state(now) else {
            return;
        };
        if let Some(work) = self.live.mood().filter(|_| self.voice.folded()) {
            // Nobody talks, so the label shows how the task is going.
            mood = work;
        }
        let pointer = self.seat.get_pointer().map(|p| p.current_location());
        let end = (self.voice.phase == Phase::Done)
            .then_some(self.voice.deadline)
            .flatten();
        let leaving = &mut self.voice.leaving;
        let Some(card) = self.voice.card.as_mut() else {
            return;
        };
        let calm = card.reduced;
        let Some(portrait) = card.portrait.as_mut() else {
            return;
        };
        let Some(origin) = self.space.output_geometry(output).map(|g| g.loc) else {
            return;
        };
        let face = portrait.face.get_or_insert_with(|| {
            // A new question can catch it while it still folds.
            leaving
                .take()
                .filter(|l| l.output == *output)
                .and_then(|l| l.portrait.face)
                .unwrap_or_else(|| Box::new(Face::new(now)))
        });
        let scene = Scene {
            output,
            origin,
            mood,
            voice,
            understood,
            target: target.map(|r| r.loc + Point::from((r.size.w / 2, r.size.h / 2))),
            pointer: pointer.map(|p| p.to_i32_floor()),
            calm,
            options: portrait.options,
            handle: &self.loop_handle,
        };
        let mut front = vec![];
        if face.render(renderer, &scene, portrait.home, 17., 1., now, &mut front) {
            let first = front.len();
            out.splice(0..0, front);
            if let Some((_, words, _)) = card.overheard.as_mut() {
                // Captures leave these out, so they must still be the words.
                *words = words.start + first..words.end + first;
            }
            if let Some(end) = end.filter(|_| mood != Mood::Sleep) {
                face.wake(&scene, end - FOLD);
            }
        }
    }

    /// The live helper ended. Its W folds up where it stands, or goes to the
    /// card if one opens there.
    pub(crate) fn assistant_leaves(&mut self, face: Box<Face>) {
        let home = face.bounds;
        let centre = home.loc + Point::from((home.size.w / 2, home.size.h / 2));
        if let Some(output) = self.space.output_under(centre.to_f64()).next() {
            self.voice.leaving = Some(Leaving {
                portrait: Portrait {
                    options: Options::read(),
                    face: Some(face),
                    home,
                },
                output: output.clone(),
                calm: self.reduced_animations,
                since: Instant::now(),
            });
        }
    }

    /// The card is gone. Let the W fold up in its place. The model stays
    /// loaded while Voice is on, so the next key press does not wait for it.
    pub(super) fn voice_farewell(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
    ) -> Vec<OverlayElement> {
        let mut out = vec![];
        let hidden = self.locked() || self.modal.is_some() || self.live.connected();
        if let Some(leaving) = &mut self.voice.leaving {
            let now = Instant::now();
            let age = now.saturating_duration_since(leaving.since);
            let shown = self.space.output_geometry(&leaving.output);
            let face = leaving.portrait.face.as_mut();
            let done = hidden || age > Duration::from_secs(2);
            match (shown, face) {
                (Some(area), Some(face)) if !done => {
                    if leaving.output != *output {
                        return out;
                    }
                    let alpha = if leaving.calm {
                        1. - age.as_secs_f32() / 0.2
                    } else {
                        ((0.95 - age.as_secs_f32()) / 0.2).min(1.)
                    };
                    if alpha > 0. {
                        let scene = Scene {
                            output,
                            origin: area.loc,
                            mood: if leaving.calm {
                                Mood::Idle
                            } else {
                                Mood::Sleep
                            },
                            voice: 0.,
                            understood: 0,
                            target: None,
                            pointer: None,
                            calm: leaving.calm,
                            options: leaving.portrait.options,
                            handle: &self.loop_handle,
                        };
                        let home = leaving.portrait.home;
                        if face.render(renderer, &scene, home, 17., alpha, now, &mut out) {
                            face.wake(&scene, now + Duration::from_millis(12));
                            return out;
                        }
                    }
                }
                _ => {}
            }
            self.voice.leaving = None;
            // Loading the model leaves several megabytes of free heap behind.
            // Keep malloc_trim and its arena page scans off the compositor thread.
            #[cfg(target_env = "gnu")]
            let _ = std::thread::Builder::new()
                .name("voice-trim".into())
                .spawn(|| {
                    // SAFETY: malloc_trim(0) only returns unused heap pages.
                    unsafe {
                        libc::malloc_trim(0);
                    }
                });
        }
        if !self.voice.enabled() && !self.live.connected() {
            crate::assistant::release(renderer);
        }
        out
    }
}
