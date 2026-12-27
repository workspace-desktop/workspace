use super::{
    assistant::Portrait,
    indicator::{self, Page, Text},
    ink::Ink,
    label::{self, Art, Button, Grow, Has, Icon, Painter, Room, State},
    wave, Phase,
};
use crate::{overlay::OverlayElement, text::TextRenderer, WorkspaceCore};
use calloop::channel::{self, Event};
use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::RenderElement,
            element::{
                memory::{MemoryRenderBuffer, MemoryRenderBufferRenderElement},
                solid::SolidColorBuffer,
                Kind,
            },
            gles::GlesRenderer,
        },
    },
    output::Output,
    utils::{Logical, Point, Rectangle, Transform},
};
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use voice_protocol::{handover::no_answer, memory::By};

type Rect = Rectangle<i32, Logical>;
pub(super) type Element = OverlayElement;
const PAD: i32 = 22;
/// Height of a choice, large enough to click.
const ROW: i32 = 36;
const FADE: Duration = Duration::from_millis(220);
static CARDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[derive(PartialEq)]
pub(super) struct Screen {
    pub output: Output,
    pub rect: Rect,
    pub scale: f64,
    pub transform: Transform,
}

impl Screen {
    pub fn all(core: &WorkspaceCore) -> Vec<Self> {
        core.space
            .outputs()
            .filter_map(|o| {
                Some(Screen {
                    output: o.clone(),
                    rect: core.space.output_geometry(o)?,
                    scale: o.current_scale().fractional_scale(),
                    transform: o.current_transform(),
                })
            })
            .collect()
    }
}

#[derive(PartialEq)]
pub(super) enum Answer {
    Local,
    Model,
    Question,
    Failure,
}

pub(super) struct Card {
    pub stale: bool,
    pub interrupted: bool,
    pub desktop_answer: bool,
    pub windows_changed: bool,
    /// The app Voice just started and the windows that were open before.
    pub launch: Option<(Box<crate::appsearch::AppEntry>, Vec<u32>)>,
    pub transcript: String,
    /// When the user said it, in milliseconds. None once it is in the memory,
    /// as the card also shows what comes after it.
    pub said: Option<u64>,
    pub name_error: Option<String>,
    /// Core's own plan for this turn.
    pub settled: Option<super::plan::Settled>,
    /// What the memory answered, and whether the card waits for it.
    pub recalled: Option<super::conversation::Reply>,
    pub recalling: bool,
    /// What the user just deleted. It is gone for good with this card.
    pub undo: Option<super::conversation::Undo>,
    /// Words may answer this although it looks like a command.
    pub free: bool,
    /// The apps to choose from, one clickable row each.
    pub rows: Vec<String>,
    /// The start of an answer that is too short to show.
    pub held: String,
    /// Replaces the status line of a finished card.
    pub title: Option<&'static str>,
    pub screens: Vec<Screen>,
    pub ink: Ink,
    pub mark: Option<u32>,
    primary: usize,
    pub compact: bool,
    width: i32,
    height_limit: i32,
    dark: bool,
    pub bounds: Rect,
    /// What the card can do besides its buttons, in the same row.
    copy: Option<&'static str>,
    body: Option<Page>,
    /// Where the words start, counted from the top of the card.
    pub body_top: i32,
    pub label: String,
    pub answer: Option<Answer>,
    pub model_replied: bool,
    /// Voice also works on the screen, and the model for that gets the words.
    pub live: bool,
    /// This sentence counts only because every sentence does.
    pub anyone: bool,
    /// Another model answers first. Whether the one for the screen took this
    /// request, and did so alone.
    pub screened: Option<bool>,
    pub words: String,
    pub copied: bool,
    full: bool,
    pub drawing: bool,
    worker: Option<mpsc::SyncSender<Text>>,
    /// Goes up when the words of the room are gone. A thread from before can
    /// still send them.
    rooms: u32,
    pending: Option<Text>,
    next: Instant,
    outlines: Vec<Outline>,
    pub shown: Vec<(Output, Instant)>,
    glass: wave::Glass,
    fallback: Option<(i32, MemoryRenderBuffer)>,
    bar: SolidColorBuffer,
    scroll: SolidColorBuffer,
    amount: f64,
    tick: Option<Instant>,
    level: f32,
    pub target: f32,
    pub portrait: Option<Portrait>,
    released: Option<Instant>,
    pub reduced: bool,
    pub text_scale: f32,
    pub id: u64,
    /// Part of a conversation, so the microphone is on all the time.
    pub stay: bool,
    pub folded: bool,
    /// The words of a request are coming in.
    pub hearing: bool,
    /// Somebody asked a question without the name.
    pub hint: bool,
    /// The user turned the microphone off for a while.
    pub muted: bool,
    /// The next words need no name.
    pub go_on: bool,
    /// What a screen task does now, for the label of a conversation. The
    /// pill stays away then, so the label says it.
    pub task: Option<&'static str>,
    /// Words overheard in the room are for the screen only. While a label shows
    /// them: the screen index, where they are among the elements of this
    /// frame, and the state line that captures show in their place.
    pub overheard: Option<(usize, std::ops::Range<usize>, Vec<Element>)>,
    /// A fullscreen app is below. It loses no more of its corner than before.
    pub tight: bool,
    /// The last word of a conversation. It is on the label and has no button.
    note: bool,
    /// The card opened from the label, so it stays in that corner.
    corner: bool,
    grow: Option<Grow>,
    pub room: Room,
    /// Text of the small label.
    pub small: String,
    /// Width of the label on the main display, and where it is going.
    wide: f32,
    goal: i32,
    /// When the label or the card moves on.
    moves: Option<Instant>,
    art: Art,
    middle: Vec<SolidColorBuffer>,
    loud: SolidColorBuffer,
    /// The button under the pointer, and the display if it is on a label.
    pub over: Option<(Option<usize>, Button)>,
    /// Where the small labels are on the desktop.
    pub labels: Vec<Rect>,
}

impl Card {
    pub fn same_screens(&self, core: &WorkspaceCore) -> bool {
        self.screens.len() == core.space.outputs().count()
            && self.screens.iter().all(|s| {
                core.space.output_geometry(&s.output) == Some(s.rect)
                    && s.output.current_scale().fractional_scale() == s.scale
                    && s.output.current_transform() == s.transform
            })
    }

    pub fn new(core: &WorkspaceCore) -> Option<Self> {
        Self::at(core, core.seat.get_pointer()?.current_location())
    }

    /// A card on the screen at `pos`.
    pub fn at(core: &WorkspaceCore, pos: Point<f64, Logical>) -> Option<Self> {
        let screens = Screen::all(core);
        let primary = screens
            .iter()
            .position(|s| s.output.name() == core.output_name_at(pos))?;
        let area = core.work_area_for(&screens[primary].output.name()).rect;
        if area.size.w < 216
            || area.size.h < 176
            || screens.iter().any(|s| {
                let size = core.work_area_for(&s.output.name()).rect.size;
                size.w < 192 || size.h < 72
            })
        {
            return None;
        }
        let solid = || SolidColorBuffer::new((1, 1), [0.; 4]);
        Some(Self {
            stale: false,
            interrupted: false,
            desktop_answer: false,
            windows_changed: false,
            launch: None,
            transcript: String::new(),
            said: None,
            name_error: None,
            settled: None,
            recalled: None,
            recalling: false,
            undo: None,
            free: false,
            rows: vec![],
            held: String::new(),
            title: None,
            outlines: screens.iter().map(|_| Outline::default()).collect(),
            labels: vec![Rect::default(); screens.len()],
            middle: screens.iter().map(|_| solid()).collect(),
            screens,
            primary,
            compact: core.sheet_talking(),
            width: (area.size.w - 24).min(488),
            height_limit: (area.size.h * 2 / 3).clamp(128, 440),
            dark: core.overview.dark,
            bounds: Rect::default(),
            ink: Ink::default(),
            mark: None,
            copy: None,
            body: None,
            body_top: 44,
            label: String::new(),
            answer: None,
            model_replied: false,
            live: false,
            screened: None,
            anyone: false,
            words: String::new(),
            copied: false,
            full: false,
            drawing: false,
            worker: None,
            rooms: 0,
            pending: None,
            next: Instant::now(),
            shown: vec![],
            glass: wave::Glass::default(),
            fallback: None,
            bar: solid(),
            scroll: solid(),
            amount: 0.,
            tick: None,
            level: 0.,
            target: 0.,
            portrait: Portrait::new(core.sheet_talking()),
            released: None,
            reduced: core.reduced_animations,
            text_scale: 1.,
            id: CARDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            stay: false,
            folded: false,
            hearing: false,
            hint: false,
            muted: false,
            go_on: false,
            task: None,
            overheard: None,
            tight: false,
            note: false,
            corner: false,
            grow: None,
            room: Room::default(),
            small: String::new(),
            wide: label::REST as f32,
            goal: label::REST,
            moves: None,
            art: Art::default(),
            loud: solid(),
            over: None,
        })
    }

    /// The next card of a conversation. The W comes from the last one, but
    /// not the proof that its label is on the display.
    pub fn after(mut self, old: Option<Self>) -> Self {
        self.stay = true;
        if let Some(old) = old {
            if self.portrait.is_some() && old.portrait.is_some() {
                self.portrait = old.portrait;
            }
            self.text_scale = old.text_scale;
            self.muted = old.muted;
            self.art = old.art;
            self.wide = old.wide;
            self.corner = old.folded || old.corner;
            let from = old.labels.get(old.primary).copied().unwrap_or_default();
            let here = old.screens[old.primary].output == self.output();
            if old.folded && here && !self.reduced && !from.is_empty() {
                let since = Instant::now();
                self.moves = Some(since);
                self.grow = Some(Grow {
                    from,
                    since,
                    page: old.room.page,
                });
            }
        }
        self
    }

    /// The waveform instead of finished words.
    fn wave(&self, phase: Phase) -> bool {
        if self.stay && self.answer.is_some() {
            return false;
        }
        phase.held() || self.thinking(phase) || phase == Phase::Staying && self.hearing
    }

    /// Room for the W beside the words.
    fn inset(&self) -> i32 {
        self.portrait.as_ref().map_or(0, |p| p.inset(self.width))
    }

    /// The microphone opens once this display has shown the status. A held key
    /// has a label on every display, a conversation on one.
    pub fn must_show(&self, output: &Output) -> bool {
        !self.stay || *output == self.screens[self.primary].output
    }

    pub fn output(&self) -> Output {
        self.screens[self.primary].output.clone()
    }

    pub fn answerable(&self) -> bool {
        self.free || voice_protocol::commands::answerable(&self.transcript)
    }

    /// How many letters fit on a line. A click finds its row by the line, so
    /// nothing may wrap.
    fn fit(&self) -> usize {
        let width = self.width - 2 * PAD - self.inset();
        (width as f32 / (ROW as f32 * self.text_scale * 0.3)) as usize
    }

    /// A question with its answers as rows.
    pub fn question_text(&self, question: &str) -> String {
        let fits = question.chars().count() <= self.fit();
        let mut text = String::from(if fits { question } else { "Forget all?" });
        for row in &self.rows {
            text.push_str(&self.row(row));
        }
        text
    }

    /// One row below the question, cut to its line.
    fn row(&self, words: &str) -> String {
        let fit = self.fit();
        let line = format!("\u{2029}{words}");
        if line.chars().count() <= fit {
            return line;
        }
        let start = line.chars().take(fit.saturating_sub(1));
        start.chain(['…']).collect()
    }

    pub fn choice_text(&self) -> String {
        let mut text = String::from(if self.rows.len() == 1 {
            "Did you mean this?"
        } else {
            "Which one?"
        });
        for (i, name) in self.rows.iter().enumerate() {
            text.push_str(&self.row(&format!("{}.  {name}", i + 1)));
        }
        text
    }

    /// Who got the words of the request that was answered just now.
    pub fn receiver(&self, config: &voice_protocol::VoiceConfig) -> &'static str {
        const HERE: &str = "Answered on this computer";
        // The words may have left before Voice knew that it needs no model.
        if !self.model_replied && !self.live {
            return HERE;
        }
        service(config, self.live, self.screened == Some(true)).map_or(HERE, |s| s.sent)
    }

    /// The choice under `pos`. The first line is the question. The text size
    /// can have changed since the rows were drawn.
    pub fn row_at(&self, pos: Point<i32, Logical>) -> Option<usize> {
        let own = || (ROW as f32 * self.text_scale).round() as i32;
        let line = self.body.as_ref().map_or_else(own, |b| b.line);
        let y = pos.y - self.bounds.loc.y - self.body_top - line;
        let row = usize::try_from(y.div_euclid(line)).ok()?;
        (row < self.rows.len()).then_some(row)
    }

    /// Apply the same checks to previews and the final reply. A model
    /// cannot observe desktop history or confirm a change by itself. None
    /// means that prose is no answer here: Core says what Voice can do.
    pub fn answer_text(&mut self, text: String, dark: bool) -> Option<String> {
        if no_answer(&text, &self.transcript) {
            return None;
        }
        // The word of a model is no proof that something was kept or deleted.
        let doubtful =
            text != "Working on it." && voice_protocol::claim::doubtful(&self.transcript, &text);
        let mut text = self.checked_text(text, dark);
        if doubtful {
            text += super::conversation::NOTHING;
        }
        Some(text)
    }

    fn checked_text(&mut self, text: String, dark: bool) -> String {
        use voice_protocol::commands::desktop;
        let question = self
            .transcript
            .trim_end_matches(['.', '?', '!'])
            .to_ascii_lowercase();
        self.desktop_answer |= desktop(&question) || desktop(&text);
        if matches!(
            question.as_str(),
            "is dark mode on" | "is dark mode enabled"
        ) {
            return if dark {
                "Dark mode is on."
            } else {
                "Dark mode is off."
            }
            .into();
        }
        let answer = text
            .trim_start()
            .replace('\u{2019}', "'")
            .to_ascii_lowercase();
        let answer = [
            "sure, ",
            "sure! ",
            "okay, ",
            "ok, ",
            "of course! ",
            "certainly! ",
        ]
        .iter()
        .find_map(|s| answer.strip_prefix(s))
        .unwrap_or(&answer);
        if question.starts_with("did you ") || question.starts_with("have you ") {
            return "I can't check earlier actions.".into();
        }
        // A translation or sentence may contain these words without a claim.
        let words_only = [
            "translate ",
            "write ",
            "rewrite ",
            "correct ",
            "say ",
            "how do you say ",
            "how do i say ",
            "what does ",
            "complete ",
            "finish ",
            "use ",
            "give me ",
        ]
        .iter()
        .any(|start| question.starts_with(start));
        if self.desktop_answer
            && !words_only
            && ([
                "i opened ",
                "i closed ",
                "i turned ",
                "i switched ",
                "i muted ",
                "i moved ",
                "i took a screenshot",
                "i've ",
                "i have opened ",
                "i have closed ",
                "i have turned ",
                "i have set ",
                "i have moved ",
                "i set ",
                "i started ",
                "i launched ",
                "i'll open ",
                "i will open ",
                "opening ",
                "launching ",
            ]
            .iter()
            .any(|prefix| answer.starts_with(prefix))
                || (answer.starts_with("yes,")
                    // "Is the Suez Canal open" is not about this desktop.
                    && question.rsplit_once(' ').is_some_and(|(subject, _)| desktop(subject))
                    && ["is ", "has ", "was ", "are ", "have "]
                        .iter()
                        .any(|prefix| question.starts_with(prefix))
                    && [
                        " on",
                        " off",
                        " enabled",
                        " disabled",
                        " taken",
                        " muted",
                        " closed",
                        " open",
                        " locked",
                    ]
                    .iter()
                    .any(|suffix| question.ends_with(suffix))))
        {
            return "I can't verify that on this computer.".into();
        }
        text
    }

    pub fn reading(&self) -> bool {
        self.answer == Some(Answer::Question)
    }

    pub fn update(
        &mut self,
        tr: &mut TextRenderer,
        phase: Phase,
        config: &voice_protocol::VoiceConfig,
    ) {
        let service = service(config, self.live, self.screened == Some(true));
        let provider = provider_name(config, service);
        let now = Instant::now();
        if phase == Phase::Stopping {
            self.released = Some(now);
        }
        let waiting = phase == Phase::Submitted && !self.reading();
        let status = match phase {
            Phase::Done | Phase::Staying | Phase::Muted if self.title.is_some() => {
                self.title.unwrap_or_default()
            }
            Phase::Muted => "Muted",
            Phase::Staying if self.hint => "Start with \"Workspace\"",
            // The answer is long and nobody spoke. Now it needs the name again.
            Phase::Staying if !self.go_on && !self.hearing && !config.everything => {
                "Say \"Workspace\" first"
            }
            Phase::Staying if config.everything => service
                .filter(|_| self.model_replied && self.width >= 400)
                .map_or(EVERYTHING, |s| s.everything),
            Phase::Staying => match service.filter(|_| self.model_replied && self.width >= 400) {
                Some(s) => s.listening,
                None => "Listening",
            },
            Phase::Submitted | Phase::Loading | Phase::Done
                if self.reading() && self.desktop_answer =>
            {
                match (service, self.width) {
                    (Some(s), 460..) => s.unchanged,
                    (Some(s), 345..) => s.no_change,
                    (_, 396..) => "Nothing changed on your desktop",
                    (_, 286..) => "Nothing changed",
                    _ => "No change",
                }
            }
            Phase::Setup if self.width < 330 => "Release to set up",
            Phase::Setup => "Release to set up the microphone",
            Phase::Starting | Phase::Ready | Phase::Opening => "Starting microphone",
            Phase::Listening if self.ink.full => "Listening · Drawing full",
            Phase::Listening => "Listening",
            Phase::Stopping | Phase::Cancelling | Phase::Reaping if self.folded => "Stopping",
            Phase::Stopping | Phase::Cancelling | Phase::Reaping => "Stopping microphone",
            Phase::Decoding => "Transcribing",
            // Submit also covers the helper's exact command lookup. It can
            // finish locally even when a service is the selected answerer.
            Phase::Submitted
                if waiting
                    && self.name_error.is_none()
                    && (self.settled.is_some()
                        || self.recalling
                        || voice_protocol::commands::command(&self.transcript).is_some()
                        || (service.is_none() || !self.live)
                            && voice_protocol::commands::pointing(&self.transcript)) =>
            {
                "On this computer"
            }
            Phase::Submitted | Phase::Loading if service.is_some() && !self.reading() => service
                .map_or(provider, |s| match self.width {
                    ..230 => s.name,
                    360.. if phase == Phase::Loading => s.waiting_long,
                    _ => s.waiting,
                }),
            Phase::Done if service.is_some() && self.model_replied => {
                service.map_or(provider, |s| if self.width < 320 { s.name } else { s.sent })
            }
            Phase::Loading if !self.reading() => {
                if self.width < 320 {
                    "Loading · Esc to stop"
                } else {
                    "Loading the model · Esc to cancel"
                }
            }
            Phase::Submitted if waiting && self.width < 300 => "Thinking",
            Phase::Submitted if waiting => provider,
            Phase::Submitted | Phase::Loading | Phase::Done if self.reading() => {
                if self.width < 380 {
                    "Answer"
                } else {
                    provider
                }
            }
            Phase::Done if self.answer == Some(Answer::Failure) => "Voice",
            Phase::Done if self.answer == Some(Answer::Model) && self.ink.marked() => {
                "Only your words were sent"
            }
            Phase::Done => "On this computer",
            _ => return,
        };
        if !self.compact
            && !self.reduced
            && (self.thinking(phase) || phase == Phase::Done && !self.reading())
        {
            self.tick = Some(if phase == Phase::Done {
                now + if self.rows.is_empty() {
                    super::RESULT_TIME
                } else {
                    super::CHOICE_TIME
                } - FADE
            } else {
                now
            });
        } else if phase != Phase::Listening && !self.hearing && phase != Phase::Staying {
            self.tick = None;
        }
        self.full = self.ink.full;
        self.label = status.into();
        let copy = self.reading().then_some(match self.undo {
            Some(_) => "Undo",
            None if self.copied => "Copied",
            None => "Copy",
        });
        self.copy = copy.filter(|_| !self.compact);
        // A conversation shows this on every screen, until it ends. It says
        // only what the microphone does. The rest is on the card.
        let small = match phase {
            _ if self.note => &self.words,
            _ if !self.stay => status,
            Phase::Staying if self.hint && self.tight => "Say \"Workspace\"",
            Phase::Staying if self.hint => status,
            Phase::Stopping | Phase::Decoding | Phase::Submitted | Phase::Loading
                if !self.reading() =>
            {
                "Thinking"
            }
            Phase::Submitted | Phase::Loading => "Answering",
            Phase::Staying if self.task.is_some() => self.task.unwrap_or_default(),
            Phase::Staying if config.everything && self.tight => "Hears everything",
            Phase::Staying if config.everything => EVERYTHING,
            Phase::Staying if self.go_on || self.hearing => "Listening",
            // It still listens, but only for its name.
            Phase::Staying => "Say \"Workspace\"",
            Phase::Muted => "Muted",
            _ => status,
        };
        self.small = small.to_owned();
        self.art.theme(self.dark);
        self.refit(tr);
    }

    /// The label shows something else, so its width may change.
    pub fn refit(&mut self, tr: &mut TextRenderer) {
        self.goal = self.fits(tr);
        if self.goal as f32 != self.wide {
            self.moves = Some(Instant::now());
        }
    }

    pub fn noted(&self) -> bool {
        self.note
    }

    /// "Copy" or "Undo", this far from the right edge of the card.
    pub fn copy_at(&self, x: i32) -> bool {
        let end = self.has().room();
        (end..end + self.copy_room()).contains(&x)
    }

    /// Room for "Copied" beside the buttons of an answer.
    fn copy_room(&self) -> i32 {
        (64. * self.text_scale.max(1.)).round() as i32
    }

    /// Width of the label on the main display with what it shows now.
    fn fits(&mut self, tr: &mut TextRenderer) -> i32 {
        let end = self.has().room();
        if self.room.page.is_some() {
            return (self.text_at() + self.room.width + end).max(label::REST);
        }
        let scale = self.screens[self.primary].scale.ceil().clamp(1., 2.) as i32;
        let font = 14. * self.text_scale;
        let start = self.text_at();
        let text = match self.over {
            Some((Some(_), button)) => self.hint_for(button),
            _ => &self.small,
        };
        let line = self.art.line(tr, text, label::Ink::Text, font, scale);
        (start + line.width + end).clamp(label::REST, label::WIDEST)
    }

    /// What a button does, for a pointer that rests on it.
    fn hint_for(&self, button: Button) -> &'static str {
        match button {
            Button::Close if self.stay => "Turn Voice off",
            Button::Close if self.answer.is_some() => "Close",
            Button::Close => "Cancel",
            Button::Mute if self.muted => "Unmute",
            Button::Mute => "Mute",
        }
    }

    fn has(&self) -> Has {
        if self.compact || self.note {
            Has::None
        } else if self.stay {
            Has::Both
        } else {
            Has::Close
        }
    }

    /// Where the text of a label starts. A single request has a picture of the
    /// microphone there, and a conversation has a button for it instead.
    fn text_at(&self) -> i32 {
        if self.stay || self.note {
            // The W has its place in the label.
            let face = self.portrait.is_some() && !self.compact;
            if face {
                label::FACE
            } else {
                label::PAD
            }
        } else {
            44
        }
    }

    #[cfg(test)]
    pub fn shows_text(&self) -> bool {
        !self.folded && self.body.is_some()
    }

    #[cfg(test)]
    pub fn outlines(&self) -> usize {
        self.outlines.len()
    }

    /// Drop panel-only GPU and raster buffers while folded to the small label.
    pub fn release_panel(&mut self) {
        self.glass = wave::Glass::default();
        self.fallback = None;
        self.body = None;
        self.outlines.fill_with(Outline::default);
    }

    /// The last word of a conversation or of two taps, on the label.
    pub fn note(&mut self, text: String) {
        self.stay = false;
        self.folded = true;
        self.release_panel();
        self.said = None;
        self.title = None;
        self.clear_preview();
        self.room.clear();
        self.answer = Some(Answer::Local);
        self.note = true;
        self.words = text;
    }

    /// Words in the room. They are no request, so they go nowhere but here.
    pub fn hear_room(&mut self, words: String, widest: i32, lines: usize) {
        let fixed = indicator::settled(&self.room.words, &words);
        if self.folded {
            self.pending = Some(Text {
                settled: fixed,
                words: words.clone(),
                answer: false,
                left: true,
                rows: 0,
                offset: usize::MAX,
                line: (label::LINE as f32 * self.text_scale).round() as i32,
                lines,
                width: (widest - self.text_at() - Has::Both.room()).max(1),
                room: true,
            });
        }
        self.room.hear(words);
    }

    pub fn stir(&mut self, now: Instant) {
        self.moves = Some(now);
    }

    /// The microphone goes off. Nothing on the screen may still move with it.
    pub fn silence(&mut self) {
        self.forget_room();
        (self.target, self.level) = (0., 0.);
    }

    /// The words of the room are gone, and so is the thread that drew them.
    pub fn forget_room(&mut self) {
        self.room.clear();
        self.pending.take_if(|t| t.room);
        if self.folded {
            self.worker = None;
            self.drawing = false;
            self.rooms += 1;
        }
    }

    /// Where a press on one of the buttons would land.
    pub fn button_at(&self, pos: Point<i32, Logical>) -> Option<(Option<usize>, Button)> {
        let has = self.has();
        let row = |r: &Rect, top| Rect::new((r.loc.x, top).into(), (r.size.w, label::ROW).into());
        let label = self.labels.iter().enumerate().find_map(|(i, r)| {
            let row = row(r, r.loc.y + r.size.h - label::ROW);
            Some((Some(i), label::button_at(row, has, pos)?))
        });
        label.or_else(|| {
            let shown = !self.folded && !self.compact;
            let row = row(&self.bounds, self.bounds.loc.y);
            let button = label::button_at(row, has, pos).filter(|_| shown)?;
            Some((None, button))
        })
    }

    /// Move the label and the card one step. True if that changes a picture.
    pub fn glide(&mut self, now: Instant) -> bool {
        if self.moves.is_none_or(|t| t > now) {
            return false;
        }
        let moving = label::glide(&mut self.wide, self.goal, self.reduced);
        self.grow
            .take_if(|g| now.saturating_duration_since(g.since) >= label::GROW);
        let step = (moving || self.grow.is_some()).then(|| now + Duration::from_millis(16));
        let fade = self.room.next(now, self.reduced);
        self.moves = step.into_iter().chain(fade).min();
        true
    }

    fn thinking(&self, phase: Phase) -> bool {
        matches!(
            phase,
            Phase::Stopping | Phase::Decoding | Phase::Submitted | Phase::Loading
        ) && !self.reading()
    }

    pub fn level(&mut self, value: u8) {
        self.target = f32::from(value) / 255.;
        self.tick = Some(Instant::now());
    }

    pub fn advance(&mut self, now: Instant, phase: Phase, deadline: Option<Instant>) -> bool {
        if self.tick.is_none_or(|t| t > now) {
            return false;
        }
        self.level += (self.target - self.level) * if self.reduced { 1. } else { 0.42 };
        if self.level < 0.006 {
            self.level = 0.;
        }
        let wave = phase == Phase::Listening || self.hearing;
        let label = phase == Phase::Staying && !wave;
        let animate = self.thinking(phase) || (wave || label) && self.level > 0.;
        self.tick = if self.reduced {
            None
        } else if phase == Phase::Done {
            deadline.map(|d| (now + Duration::from_millis(16)).max(d - FADE))
        } else if animate && phase == Phase::Loading {
            Some(now + Duration::from_millis(50))
        } else if animate && label {
            Some(now + Duration::from_millis(33))
        } else if animate {
            Some(now + Duration::from_millis(16))
        } else {
            None
        };
        true
    }

    fn request(&mut self, text: String, settled: usize, offset: usize) {
        let answer = self.reading();
        let rows = self.rows.len();
        let base = if rows > 0 {
            ROW
        } else if answer {
            24
        } else if self.width < 330 {
            23
        } else {
            28
        };
        let line = (base as f32 * self.text_scale).round() as i32;
        let lines = if answer || self.answer.is_some() {
            ((self.height_limit - 68) / line).max(1) as usize
        } else {
            (56 / line).max(1) as usize
        };
        if self.words != text {
            self.copied = false;
        }
        self.words.clone_from(&text);
        self.pending = Some(Text {
            words: text,
            settled,
            answer,
            left: self.portrait.is_some() && self.answer.is_some(),
            rows,
            offset,
            line,
            lines,
            width: self.width - 2 * PAD - self.inset(),
            room: false,
        });
    }

    pub fn partial(&mut self, text: String) {
        if text.is_empty() {
            return;
        }
        let fixed = indicator::settled(&self.words, &text);
        self.request(text, fixed, usize::MAX);
    }
    pub fn text(&mut self, text: String) {
        self.request(
            text.clone(),
            text.len(),
            if self.answer.is_none() {
                usize::MAX
            } else if self.reading() {
                self.pending
                    .as_ref()
                    .map(|t| t.offset)
                    .or_else(|| self.body.as_ref().map(|p| p.offset))
                    .unwrap_or(0)
            } else {
                0
            },
        );
    }
    pub fn text_now(&mut self, text: String) {
        self.text(text);
        self.next = Instant::now();
    }
    pub fn clear_preview(&mut self) {
        self.mark = None;
        self.words.clear();
        self.body = None;
        self.pending = None;
    }
    pub fn deadline(&self) -> Option<Instant> {
        let moves = self.tick.into_iter().chain(self.moves);
        self.text_deadline().into_iter().chain(moves).min()
    }
    /// How many lines the card shows, and how many more it hides.
    #[cfg(test)]
    pub fn lines(&self) -> Option<(i32, usize)> {
        self.body.as_ref().map(|b| (b.height / b.line, b.last))
    }
    #[cfg(test)]
    pub fn timers(&self) -> [bool; 4] {
        let text = self.pending.is_some();
        [
            self.tick.is_some(),
            self.moves.is_some(),
            text,
            self.drawing,
        ]
    }
    fn text_deadline(&self) -> Option<Instant> {
        (self.pending.is_some() && !self.drawing).then_some(self.next)
    }
}

/// Hold a preview until its first sentence is complete. Earlier text may still
/// turn into something Core replaces.
pub(super) fn shows_early(text: &str) -> bool {
    text.len() > 200
        || text.contains('\u{2029}')
        || [". ", "! ", "? "].iter().any(|s| text.contains(s))
}

const EVERYTHING: &str = "Listening to everything";

/// What the card says about a service on the internet that gets the words.
struct Service {
    name: &'static str,
    sent: &'static str,
    listening: &'static str,
    everything: &'static str,
    waiting: &'static str,
    waiting_long: &'static str,
    no_change: &'static str,
    unchanged: &'static str,
}

macro_rules! service {
    ($name:literal) => {
        Service {
            name: $name,
            sent: concat!("Words sent to ", $name),
            listening: concat!("Listening · Words sent to ", $name),
            everything: concat!("Listening to everything · ", $name),
            waiting: concat!("Waiting for ", $name),
            waiting_long: concat!("Waiting for ", $name, " · Esc to cancel"),
            no_change: concat!($name, " · Nothing changed"),
            unchanged: concat!($name, " · Nothing changed on your desktop"),
        }
    };
}

static CHATGPT: Service = service!("ChatGPT");
static CLAUDE: Service = service!("Claude");
/// One answers and the other works on the screen. These have to fit as well.
static BOTH: Service = Service {
    name: "ChatGPT and Claude",
    sent: "Sent to ChatGPT and Claude",
    listening: "Listening · Sent to ChatGPT and Claude",
    everything: "Listening to everything · ChatGPT, Claude",
    waiting: "ChatGPT and Claude",
    waiting_long: "Waiting for ChatGPT and Claude",
    no_change: "ChatGPT, Claude · No change",
    unchanged: "ChatGPT and Claude · Nothing changed",
};

/// None only if no service gets the words. `alone` if the model that answers
/// does not get them.
fn service(
    config: &voice_protocol::VoiceConfig,
    live: bool,
    alone: bool,
) -> Option<&'static Service> {
    let screen = live.then(|| config.screen_reader()).flatten();
    match (config.reader(), screen) {
        (By::Chatgpt, Some(By::Claude)) if alone => Some(&CLAUDE),
        (By::Chatgpt, Some(By::Claude)) => Some(&BOTH),
        (By::Claude, _) | (_, Some(By::Claude)) => Some(&CLAUDE),
        (By::Chatgpt, _) | (_, Some(By::Chatgpt)) => Some(&CHATGPT),
        (By::Local, _) => None,
    }
}

/// A model id may contain a registry, a tag or a path. Only name known families.
fn provider_name(
    config: &voice_protocol::VoiceConfig,
    service: Option<&'static Service>,
) -> &'static str {
    if let Some(service) = service {
        return service.name;
    }
    match config.model.split(':').next().unwrap_or("") {
        "granite4.1" => "Granite 4.1, on this computer",
        "granite4.2" => "Granite 4.2, on this computer",
        "ministral-3" => "Ministral 3, on this computer",
        "qwen3.5" => "Qwen 3.5, on this computer",
        _ => "On this computer",
    }
}

fn buffer(pixels: &[u8], w: i32, h: i32) -> MemoryRenderBuffer {
    MemoryRenderBuffer::from_slice(pixels, Fourcc::Abgr8888, (w, h), 1, Transform::Normal, None)
}

fn rounded(w: i32, h: i32, dark: bool) -> Vec<u8> {
    let bg = if dark {
        [32, 34, 41, 255]
    } else {
        [249, 249, 252, 255]
    };
    let mut pixels = vec![0; (w * h * 4) as usize];
    for y in 0..h {
        let dy = (21 - y.min(h - 1 - y)).max(0);
        let cut = 21 - ((441 - dy * dy) as f32).sqrt().round() as i32;
        for p in pixels[((y * w + cut) * 4) as usize..((y * w + w - cut) * 4) as usize]
            .chunks_exact_mut(4)
        {
            p.copy_from_slice(&bg);
        }
    }
    pixels
}

impl WorkspaceCore {
    /// Settings stores the UI text size in GNOME's interface schema.
    /// A slow settings service must never delay listening.
    pub(super) fn read_voice_text_scale(&mut self) {
        use std::process::{Command, Stdio};
        let turn = self.voice.card.as_ref().map(|c| c.id);
        let (tx, rx) = channel::channel::<f32>();
        if self
            .loop_handle
            .insert_source(rx, move |event, _, data| {
                // A conversation has a new card by now. The size still fits.
                if let (Event::Msg(scale), Some(card)) = (event, data.state.voice.card.as_mut()) {
                    if card.stay || Some(card.id) == turn {
                        card.text_scale = scale;
                    }
                }
            })
            .is_err()
        {
            return;
        }
        let mut cmd = Command::new("/usr/bin/gsettings");
        cmd.args(["get", "org.gnome.desktop.interface", "text-scaling-factor"])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        crate::search_panel::run_off_thread(
            "voice-text-size",
            cmd,
            Duration::from_millis(400),
            true,
            move |ok, text| {
                if let Some(value) = text
                    .trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|v| ok && v.is_finite())
                {
                    let _ = tx.send(value.clamp(0.85, 2.));
                }
            },
        );
    }

    pub(super) fn shape_voice_text(&mut self, now: Instant) {
        let Some(card) = self.voice.card.as_mut() else {
            return;
        };
        if card.text_deadline().is_none_or(|t| t > now) {
            return;
        }
        let Some(text) = card.pending.take() else {
            return;
        };
        if let Some(worker) = &card.worker {
            card.drawing = worker.try_send(text).is_ok();
            return;
        }
        // An answer outlives its turn in a conversation.
        let (id, rooms) = (card.id, card.rooms);
        let scale = card.screens[card.primary].scale.ceil().clamp(1., 2.) as i32;
        let dark = card.dark;
        let (worker, requests) = mpsc::sync_channel::<Text>(1);
        let (tx, rx) = channel::sync_channel::<Page>(1);
        if self
            .loop_handle
            .insert_source(rx, move |event, _, data| {
                let state = &mut data.state;
                let Some(card) = state.voice.card.as_mut() else {
                    return;
                };
                if (card.id, card.rooms) != (id, rooms) {
                    return;
                }
                if let Event::Msg(page) = event {
                    card.drawing = false;
                    if page.room {
                        if card.folded && !card.room.is_empty() {
                            card.next = Instant::now() + Duration::from_millis(70);
                            card.room.show(page);
                            card.refit(&mut state.text_renderer);
                            card.stir(Instant::now());
                            state.check_voice();
                        }
                        return;
                    }
                    if card.words.is_empty() || card.pending.is_some() {
                        return;
                    }
                    if matches!(
                        state.voice.phase,
                        Phase::Done | Phase::Staying | Phase::Muted
                    ) && !card.hearing
                        && page.last == 0
                    {
                        card.worker = None;
                    }
                    card.body = Some(page);
                    card.next = Instant::now() + Duration::from_millis(70);
                    let output = card.output();
                    state.queue_redraw_output(&output);
                }
            })
            .is_err()
        {
            return;
        }
        let (locale, db) = self.text_renderer.clone_db();
        if std::thread::Builder::new()
            .name("voice-label".into())
            .spawn(move || {
                let mut fonts = cosmic_text::FontSystem::new_with_locale_and_db(locale, db);
                let mut cache = cosmic_text::SwashCache::new();
                while let Ok(text) = requests.recv() {
                    let page = indicator::raster(&mut fonts, &mut cache, text, scale, dark);
                    if tx.try_send(page).is_err() {
                        break;
                    }
                }
            })
            .is_ok()
        {
            card.drawing = worker.try_send(text).is_ok();
            card.worker = Some(worker);
        }
    }

    pub(crate) fn scroll_voice(&mut self, delta: f64) -> bool {
        if self.locked() || self.modal.is_some() || self.voice_card_hidden() {
            return false;
        }
        let Some(card) = self.voice.card.as_mut() else {
            return false;
        };
        // A folded card still knows where it was.
        if card.compact
            || card.folded
            || !self
                .seat
                .get_pointer()
                .is_some_and(|p| card.bounds.to_f64().contains(p.current_location()))
        {
            return false;
        }
        if !card.reading() {
            return true;
        }
        if let Some(page) = &card.body {
            card.amount += delta;
            let lines = (card.amount / 12.) as isize;
            card.amount -= lines as f64 * 12.;
            if lines != 0 && page.last > 0 {
                let offset = card
                    .pending
                    .as_ref()
                    .map_or(page.offset, |t| t.offset)
                    .saturating_add_signed(lines)
                    .min(page.last);
                card.request(card.words.clone(), card.words.len(), offset);
                self.check_voice();
            }
        }
        true
    }

    pub(crate) fn advance_voice_ink(&mut self) {
        let Some(card) = self.voice.card.as_mut() else {
            return;
        };
        let pending = card.ink.advance();
        if card.ink.full != card.full {
            card.update(
                &mut self.text_renderer,
                self.voice.phase,
                &self.voice.config,
            );
        }
        if pending {
            self.queue_redraw();
        }
    }

    pub(crate) fn voice_elements<E: RenderElement<GlesRenderer>>(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
        scene: &[E],
    ) -> Vec<Element> {
        // The pill of a screen task shows the words.
        let hidden = self.voice_card_hidden();
        if hidden && !self.voice_label_stays() {
            return vec![];
        }
        let Some(card) = self.voice.card.as_ref() else {
            return self.voice_farewell(renderer, output);
        };
        let Some(index) = card.screens.iter().position(|s| &s.output == output) else {
            return vec![];
        };
        let marked = card
            .mark
            .and_then(|id| self.window_by_id(id))
            .filter(|(w, _)| self.shown_on(w, &output.name()))
            .and_then(|(w, _)| self.space.element_geometry(&w));
        let origin = card.screens[index].rect.loc;
        let scale = card.screens[index].scale;
        let mut area = self.work_area_for(&output.name()).rect;
        area.loc -= origin;
        let mut out = vec![];
        let phase = self.voice.phase;
        let Some(card) = self.voice.card.as_mut() else {
            return out;
        };
        let alpha = if phase == Phase::Done && !card.reduced {
            self.voice.deadline.map_or(1., |d| {
                (d.saturating_duration_since(Instant::now()).as_secs_f32() / FADE.as_secs_f32())
                    .min(1.)
            })
        } else {
            1.
        };
        let now = Instant::now();
        let pixel = scale.ceil().clamp(1., 2.) as i32;
        let font = 14. * card.text_scale;
        let has = card.has();
        let down = self.voice.input.pressed.as_ref().map(|p| p.1);
        if card.folded && card.dark != self.overview.dark {
            card.dark = self.overview.dark;
            card.forget_room();
        }
        card.art.theme(card.dark);
        let mut paint = Painter {
            renderer,
            scale,
            alpha,
            out: &mut out,
        };
        card.labels[index] = Rect::default();
        card.overheard.take_if(|o| o.0 == index);
        // A conversation shows one label, on the screen with the pointer.
        if card.stay && index != card.primary {
            return out;
        }
        if card.compact || index != card.primary || card.folded || hidden {
            let first = index == card.primary && !card.compact && !hidden;
            if card.note && !first {
                return out;
            }
            let over = card.over.filter(|(at, _)| *at == Some(index)).map(|o| o.1);
            let words = first && over.is_none() && !card.room.is_empty();
            let page = card.room.page.as_ref().filter(|_| words);
            let text = over.map_or(card.small.as_str(), |b| card.hint_for(b));
            let start = card.text_at();
            let line = card
                .art
                .line(&mut self.text_renderer, text, label::Ink::Text, font, pixel);
            let width = if card.compact {
                176
            } else if first {
                card.wide.round() as i32
            } else {
                (start + line.width + has.room()).clamp(label::REST, label::WIDEST)
            }
            .min(area.size.w - 2 * label::MARGIN);
            let height = page.map_or(label::ROW, |p| label::ROW.max(p.height + 22));
            let at = if card.stay || card.note {
                // It can stay for a long time, so it leaves the middle of the
                // screen to the apps.
                Point::from((
                    area.size.w - width - label::MARGIN,
                    area.size.h - height - label::MARGIN,
                ))
            } else {
                Point::from((
                    (area.size.w - width) / 2,
                    if card.compact {
                        label::MARGIN
                    } else {
                        area.size.h - height - label::MARGIN
                    },
                ))
            };
            let rect = Rect::new(area.loc + at, (width, height).into());
            let row = Rect::new(
                rect.loc + Point::from((0, height - label::ROW)),
                (width, label::ROW).into(),
            );
            if has != Has::None {
                card.labels[index] = Rect::new(rect.loc + origin, rect.size);
            }
            let mine = index == card.primary && (card.stay || card.note);
            if let Some(portrait) = card.portrait.as_mut().filter(|_| mine) {
                let side = label::FACE - 18;
                portrait.stand(Rect::new(
                    row.loc + origin + Point::from((10, (label::ROW - side) / 2)),
                    (side, side).into(),
                ));
            }
            let room = width - start - has.room();
            let from = row.loc + Point::from((start, 0));
            let drawn = if words {
                let first = paint.out.len();
                paint.alpha = alpha * card.room.alpha(now, card.reduced);
                let drawn = page.is_none_or(|page| {
                    let at = Point::from((start, (height - page.height) / 2));
                    paint.page(page, rect.loc + at, room)
                });
                paint.alpha = alpha;
                let end = paint.out.len();
                paint.line(line, from, room, false);
                let state = paint.out.split_off(end);
                card.overheard = Some((index, first..end, state));
                drawn
            } else {
                paint.line(line, from, room, false)
            };
            if !card.stay && !card.note {
                let mic = card.art.icon(Icon::Mic, State::Plain, pixel);
                paint.image(mic, row.loc + Point::from((11, 7)));
            }
            paint.buttons(&mut card.art, row, has, card.muted, over, down, pixel);
            if first && card.level > 0. {
                let length = ((width - 2 * label::PAD) as f32 * card.level)
                    .round()
                    .max(6.) as i32;
                card.loud.update((length, 3), crate::accent::rgba(1.));
                let at = Point::from(((width - length) / 2, height - 7));
                paint.solid(&card.loud, rect.loc + at);
            }
            let middle = &mut card.middle[index];
            paint.panel(&mut card.art, middle, rect, pixel);
            if !drawn {
                self.cancel_voice();
                return vec![];
            }
        } else {
            let wave = card.wave(phase);
            let body_height = card.body.as_ref().map_or(0, |p| p.height);
            let least = card.portrait.as_ref().map_or(0, |p| p.height(card.width));
            let h = if wave {
                154
            } else {
                (62 + body_height.max(28)).max(least)
            };
            let w = card.width;
            let x = if card.corner {
                area.size.w - w - label::MARGIN
            } else {
                (area.size.w - w) / 2
            };
            let low = if card.corner { label::MARGIN } else { 28 };
            let margin = ((area.size.h - h) / 2).clamp(0, low);
            let mut loc = area.loc + Point::from((x, area.size.h - h - margin));
            let bounds = |pos| Rect::new(pos, (w, h).into());
            if card.ink.intersects(index, bounds(loc)) != 0 {
                let top = area.loc + Point::from((x, margin));
                if card.ink.intersects(index, bounds(top)) == 0 {
                    loc = top;
                }
            }
            card.bounds = bounds(loc);
            card.bounds.loc += origin;
            if let Some(portrait) = &mut card.portrait {
                portrait.seat(card.bounds);
            }
            // While the label opens, its words go and the card's come.
            let mut shape = bounds(loc);
            let mut come = 1.;
            let first = paint.out.len();
            if let Some(grow) = &card.grow {
                let p = grow.at(now);
                let from = Rect::new(grow.from.loc - origin, grow.from.size);
                let mix = |a: i32, b: i32| a + ((b - a) as f32 * p).round() as i32;
                shape = Rect::new(
                    (mix(from.loc.x, loc.x), mix(from.loc.y, loc.y)).into(),
                    (mix(from.size.w, w), mix(from.size.h, h)).into(),
                );
                come = ((p - 0.6) / 0.4).clamp(0., 1.);
                if let Some(page) = grow.page.as_ref().filter(|_| p < 0.5) {
                    paint.alpha = alpha * (1. - 2. * p);
                    let at = Point::from((card.text_at(), (from.size.h - page.height) / 2));
                    paint.page(page, from.loc + at, page.width);
                }
            }
            paint.alpha = alpha * come;
            let over = card.over.filter(|(at, _)| at.is_none()).map(|o| o.1);
            // The buttons of the label become those of the card, so they move
            // with its corner and can be read all the time.
            let top = shape.loc;
            let row = Rect::new(top, (shape.size.w, label::ROW).into());
            let start = if card.stay { PAD } else { 44 };
            let copied = card.copy.map_or(0, |_| card.copy_room());
            let heard = over.is_none() && !card.room.is_empty();
            let text = match over {
                Some(button) => card.hint_for(button),
                None if heard => &card.room.words,
                None => &card.label,
            };
            // Only the end fits, and only the end is worth the work.
            let skip = text.char_indices().rev().nth(90).map_or(0, |(i, _)| i);
            let text = if heard { &text[skip..] } else { text };
            let line = card
                .art
                .line(&mut self.text_renderer, text, label::Ink::Text, font, pixel);
            let room = w - start - has.room() - copied;
            if heard {
                paint.alpha *= card.room.alpha(now, card.reduced);
            }
            let faded = paint.out.len();
            let drawn = paint.line(line, top + Point::from((start, 0)), room, heard);
            paint.alpha = alpha * come;
            if heard {
                let end = paint.out.len();
                let line = card.art.line(
                    &mut self.text_renderer,
                    &card.label,
                    label::Ink::Text,
                    font,
                    pixel,
                );
                paint.line(line, top + Point::from((start, 0)), room, false);
                let state = paint.out.split_off(end);
                card.overheard = Some((index, first..end, state));
            } else if faded > first {
                // The words of the label are still from the room.
                card.overheard = Some((index, first..faded, vec![]));
            }
            if let Some(text) = card.copy {
                let line = card.art.line(
                    &mut self.text_renderer,
                    text,
                    label::Ink::Accent,
                    font,
                    pixel,
                );
                let at = w - has.room() - 8 - line.width.min(copied - 8);
                paint.line(line, top + Point::from((at, 0)), copied - 8, false);
            }
            if !card.stay {
                let on = phase.held() || phase.audio();
                let icon = if on { Icon::Mic } else { Icon::Dot };
                let icon = card.art.icon(icon, State::Plain, pixel);
                paint.image(icon, top + Point::from((11, 7)));
            }
            paint.alpha = alpha;
            paint.buttons(&mut card.art, row, has, card.muted, over, down, pixel);
            paint.alpha = alpha * come;
            if !wave && phase == Phase::Staying && card.level > 0. {
                let length = ((w - 2 * PAD) as f32 * card.level).round().max(6.) as i32;
                card.loud.update((length, 2), crate::accent::rgba(1.));
                paint.solid(&card.loud, loc + Point::from(((w - length) / 2, 43)));
            }
            if !drawn {
                self.cancel_voice();
                return vec![];
            }
            if let Some(page) = &card.body {
                let y = if wave {
                    70 - page.height / 2
                } else {
                    // Short words sit level with the W.
                    let spare = (h - 62 - page.height.max(28)) / 2;
                    44 + spare + spare.min(5)
                };
                card.body_top = y;
                paint.image(&page.pixels, loc + Point::from((PAD + card.inset(), y)));
                if card.reading() && page.last > 0 {
                    let thumb =
                        (page.height * page.height / (page.height + page.last as i32 * 24)).max(12);
                    let top = (page.height - thumb) * page.offset as i32 / page.last as i32;
                    card.scroll.update((3, thumb), crate::accent::rgba(1.));
                    paint.solid(&card.scroll, loc + Point::from((w - 10, y + top)));
                }
            }
            paint.alpha = alpha;
            let glass = card.glass.element(
                paint.renderer,
                scene,
                bounds(loc),
                scale,
                wave::Style {
                    dark: card.dark,
                    alpha,
                    level: card.level,
                    wave,
                    reduced: card.reduced,
                    time: self.voice.pressed.elapsed().as_secs_f32(),
                    gather: card
                        .released
                        .map_or(0., |t| (t.elapsed().as_secs_f32() / 0.26).min(1.)),
                    inset: card.inset(),
                    shape,
                },
            );
            if let Some(glass) = glass {
                paint.out.push(Element::VoiceGlass(glass));
            } else {
                if wave {
                    let length = ((w - 48) as f32 * card.level).round().max(6.) as i32;
                    card.bar.update((length, 4), crate::accent::rgba(1.));
                    paint.solid(&card.bar, loc + Point::from(((w - length) / 2, h - 32)));
                }
                if card.fallback.as_ref().is_none_or(|(last, _)| *last != h) {
                    card.fallback = Some((h, buffer(&rounded(w, h, card.dark), w, h)));
                }
                if let Some((_, b)) = &card.fallback {
                    if !paint.image(b, loc) {
                        self.cancel_voice();
                        return vec![];
                    }
                }
            }
        }
        card.ink.elements(renderer, index, scale, &mut out);
        let marked = marked.filter(|_| card.mark.is_some());
        // The label of a conversation always has the W in it. Only one is on the
        // screens, see `live_elements`.
        if index == card.primary && (!hidden || card.stay) {
            self.voice_portrait(renderer, output, marked, &mut out);
        }
        if let (Some(rect), Some(card)) = (marked, self.voice.card.as_mut()) {
            let outline = &mut card.outlines[index];
            outline.update(rect, card.screens[index].rect);
            for (edge, pixels) in &outline.strips {
                let pos = (edge.loc - origin).to_physical_precise_round(scale);
                if let Ok(e) = MemoryRenderBufferRenderElement::from_buffer(
                    renderer,
                    pos,
                    pixels,
                    None,
                    None,
                    None,
                    Kind::Unspecified,
                ) {
                    out.push(OverlayElement::Memory(e.into()));
                }
            }
        }
        out
    }
}

// Cache at most four thin textures per output. Clip the original edges
// individually so a window crossing a seam has no border along the seam.
#[derive(Default)]
struct Outline {
    geometry: Option<(Rect, Rect)>,
    strips: Vec<(Rect, MemoryRenderBuffer)>,
}

impl Outline {
    fn update(&mut self, window: Rect, output: Rect) {
        if self.geometry == Some((window, output)) {
            return;
        }
        self.geometry = Some((window, output));
        self.strips.clear();
        if !window.overlaps(output) {
            return;
        }
        let (w, h) = (window.size.w, window.size.h);
        for (x, y, width, height, horizontal) in [
            (0, 0, w, h.min(3), true),
            (0, (h - 3).max(0), w, h.min(3), true),
            (0, 0, w.min(3), h, false),
            ((w - 3).max(0), 0, w.min(3), h, false),
        ] {
            let edge = Rect::new(window.loc + Point::from((x, y)), (width, height).into());
            let Some(clip) = edge.intersection(output) else {
                continue;
            };
            let (width, height) = (clip.size.w, clip.size.h);
            let start = clip.loc - window.loc;
            let mut rgba = vec![0; (width * height * 4) as usize];
            for y in 0..height {
                for x in 0..width {
                    let distance = if horizontal { start.x + x } else { start.y + y };
                    if distance % 18 < 10 {
                        let i = ((y * width + x) * 4) as usize;
                        rgba[i..i + 4].copy_from_slice(&[64, 171, 255, 255]);
                    }
                }
            }
            self.strips.push((clip, buffer(&rgba, width, height)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_names_every_service_that_gets_the_words() {
        use voice_protocol::{Source, VoiceConfig};
        let local = VoiceConfig::default();
        let chatgpt = VoiceConfig {
            source: Source::Chatgpt,
            profile_id: Some("a".repeat(32)),
            ..local.clone()
        };
        let claude = VoiceConfig {
            source: Source::Chatgpt,
            claude_model: Some("claude-haiku-5-5".into()),
            ..local.clone()
        };
        let named = |config: &VoiceConfig, screen: bool, live, alone| {
            let config = VoiceConfig {
                claude_screen: screen.then(|| "claude-opus-5-5".into()),
                ..config.clone()
            };
            provider_name(&config, service(&config, live, alone))
        };
        let name = |config: &VoiceConfig, screen, live| named(config, screen, live, false);
        for live in [false, true] {
            assert_eq!(name(&local, false, live), "On this computer");
            assert_eq!(name(&chatgpt, false, live), "ChatGPT");
            assert_eq!(name(&claude, false, live), "Claude");
            assert_eq!(name(&claude, true, live), "Claude");
        }
        assert_eq!(name(&local, true, false), "On this computer");
        assert_eq!(name(&local, true, true), "Claude");
        assert_eq!(name(&chatgpt, true, false), "ChatGPT");
        assert_eq!(name(&chatgpt, true, true), "ChatGPT and Claude");
        assert_eq!(named(&chatgpt, true, true, true), "Claude");
        assert_eq!(CLAUDE.waiting, "Waiting for Claude");
    }

    #[test]
    fn denials_and_the_action_word_are_not_answers() {
        for text in [
            "ACTION",
            "ACTION.",
            "I don\u{2019}t have access to your computer, so I can't open apps.",
            "I'm sorry, but I cannot open applications on your device.",
            "I cannot access your email directly. Please check your mail client.",
            "I don't have access to your calendar.",
            "To open Firefox, reply with the word ACTION and I'll perform it.",
            "I don't have a tool to turn on airplane mode in this desktop.",
            "Ich habe leider keinen Zugriff auf deinen Computer.",
        ] {
            assert!(no_answer(text, ""), "{text}");
        }
        for text in [
            "Action films became popular in the 1980s.",
            "Click Open in the File menu.",
            "I don't have access to live weather data.",
            "Paris is the capital of France.",
        ] {
            assert!(!no_answer(text, "Tell me more"), "{text}");
        }
        assert!(no_answer(
            "I don't have access to that state.",
            "Is night light on?"
        ));
        assert!(!shows_early("I don't have"));
        assert!(shows_early("Paris. It has"));
    }

    #[test]
    fn outline_clips_edges_and_reuses_their_buffers() {
        let window = Rect::from_size((3840, 2160).into());
        let mut outline = Outline::default();
        for pos in [(3840, 0), (100, 100)] {
            outline.update(window, Rect::new(pos.into(), (1280, 720).into()));
            assert!(outline.strips.is_empty());
        }
        let right = Rect::new((1920, 0).into(), (1920, 2160).into());
        outline.update(window, right);
        assert_eq!(outline.strips.len(), 3);
        assert!(outline
            .strips
            .iter()
            .all(|(edge, _)| edge.intersection(right) == Some(*edge)));
        // The right output starts 12 pixels into the 18-pixel pattern.
        outline.strips[0]
            .1
            .render()
            .draw::<_, ()>(|pixels| {
                assert_eq!(pixels[3], 0);
                assert_eq!(pixels[6 * 4 + 3], 255);
                pixels[0] = 1;
                Ok(vec![])
            })
            .unwrap();
        outline.update(window, right);
        outline.strips[0]
            .1
            .render()
            .draw::<_, ()>(|pixels| {
                assert_eq!(pixels[0], 1);
                Ok(vec![])
            })
            .unwrap();
        outline.update(window, window);
        assert_eq!(outline.strips.len(), 4);
    }
}
