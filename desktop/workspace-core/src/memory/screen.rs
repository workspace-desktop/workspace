//! Opens the low memory screen, takes its input and closes it again.

use super::panel::{Act, Hit, Kit, Layout, Question as Asked, Shown, View, ROWS};
use super::{apps, Warning};
use crate::bus::DbusCmd;
use crate::overlay::OverlayElement;
use crate::state::WorkspaceCore;
use smithay::backend::input::{
    AbsolutePositionEvent, ButtonState, Event, InputBackend, InputEvent, PointerButtonEvent,
    PointerMotionEvent,
};
use smithay::backend::renderer::element::solid::{SolidColorBuffer, SolidColorRenderElement};
use smithay::backend::renderer::element::Kind as Use;
use smithay::backend::renderer::gles::GlesRenderer;
use smithay::input::keyboard::keysyms;
use smithay::input::pointer::MotionEvent;
use smithay::output::Output;
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use std::sync::atomic::Ordering;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// A click or a key meant for the app before lands in this time.
const GUARD: Duration = Duration::from_millis(500);
/// Typing that goes on ends with a pause this long.
const TYPING: Duration = Duration::from_millis(400);
/// The screen closes by itself only after such a pause on top of that.
const PAUSE: Duration = Duration::from_secs(1);
/// "There is enough room again" stays this long, and longer when Linux closed
/// something, since that wants reading.
const GOOD: Duration = Duration::from_secs(3);
const CLOSED: Duration = Duration::from_secs(15);

/// What the thread that lists the programs reports.
#[derive(Clone, Debug)]
pub enum News {
    View(View),
    /// The system is about to ask for a password, to end the program `name`.
    Asking {
        name: String,
        asker: Asker,
    },
    /// A press on Stop is done. The text says what went wrong, or is empty.
    Done(&'static str),
    /// An app was asked to close its window and may have a question.
    Aside,
}

/// The number of the process that asks for the password, 0 before it runs. The
/// lock is held while it starts, so its question never comes before its number.
pub type Asker = Arc<Mutex<u32>>;

/// The thread that lists the programs, and what it prepares at login.
#[derive(Debug)]
pub(super) struct Lister {
    pub asks: mpsc::Sender<apps::Ask>,
    pub kit: Arc<Mutex<Option<Kit>>>,
}

/// The question for a password that polkit has for the user. The answer goes to
/// it through the portal, like one from the password dialog.
struct Question {
    /// Whose password, in words.
    more: String,
    label: String,
    secret: bool,
    text: String,
    reply: async_channel::Sender<String>,
    title: String,
    body: String,
}

/// Longer ones do not fit into one line to the portal.
const LONGEST: usize = 512;

impl Question {
    fn new(
        title: &str,
        body: &str,
        secret: bool,
        reply: &async_channel::Sender<String>,
    ) -> Option<Self> {
        let mut lines = body.lines();
        let user = lines.find_map(|l| l.strip_prefix("Authenticate as: "))?;
        let own = std::env::var("USER").is_ok_and(|name| name == user);
        let whose = if own {
            "your password".into()
        } else {
            format!("the password of {user}")
        };
        let label = lines.next_back().unwrap_or("").trim().trim_end_matches(':');
        Some(Self {
            more: format!("Another user runs it, so this needs {whose}."),
            label: if label.is_empty() { "Password" } else { label }.into(),
            secret,
            // It never grows, or it would leave copies behind.
            text: String::with_capacity(LONGEST * 4),
            reply: reply.clone(),
            title: title.into(),
            body: body.into(),
        })
    }

    fn type_in(&mut self, letter: char) {
        if !letter.is_control() && self.text.chars().count() < LONGEST {
            self.text.push(letter);
        }
    }

    /// What the dialog needs. The typed part is gone, it has to be typed again.
    fn hand_over(mut self) -> (String, String, async_channel::Sender<String>) {
        let nobody = async_channel::bounded(1).0;
        let reply = std::mem::replace(&mut self.reply, nobody);
        let take = std::mem::take::<String>;
        (take(&mut self.title), take(&mut self.body), reply)
    }

    fn send(self) {
        use base64::Engine;
        let text = base64::engine::general_purpose::STANDARD.encode(&self.text);
        if let Err(e) = self.reply.try_send(format!("SECRET:{text}")) {
            crate::control::wipe_string(e.into_inner());
        }
        crate::control::wipe_string(text);
    }
}

impl Drop for Question {
    fn drop(&mut self) {
        crate::control::wipe_string(std::mem::take(&mut self.text));
        // Without an answer it means "Cancel".
        let _ = self.reply.try_send("cancel".into());
    }
}

impl std::fmt::Debug for Question {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Question").finish_non_exhaustive()
    }
}

/// While the system asks for a password.
#[derive(Debug, Default)]
struct Asking {
    name: String,
    asker: Asker,
    question: Option<Question>,
    /// The password dialog gets the screen as soon as it is there.
    aside: bool,
}

#[derive(Debug)]
pub(crate) struct Screen {
    warning: Arc<Warning>,
    output: Output,
    view: View,
    /// When each row got the program and the button it has now.
    since: Vec<(u64, Act, Instant)>,
    hint: &'static str,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    focus: Option<Hit>,
    drawn: bool,
    /// The user can see it since then.
    seen: Option<Instant>,
    keys_from: Option<Instant>,
    asking: Option<Asking>,
    ended: Option<Instant>,
}

impl Screen {
    fn enough(&self) -> bool {
        self.ended.is_some()
    }

    pub fn warning(&self) -> &Arc<Warning> {
        &self.warning
    }

    fn question(&self) -> Option<&Question> {
        self.asking.as_ref()?.question.as_ref()
    }

    fn shown(&self) -> Shown<'_> {
        let asking = self.asking.as_ref();
        let question = self.question().zip(asking).map(|(q, asking)| Asked {
            name: &asking.name,
            more: &q.more,
            label: &q.label,
            dots: q.text.chars().count(),
            plain: if q.secret { "" } else { &q.text },
        });
        Shown {
            question,
            kind: self.warning.kind,
            total: self.warning.total,
            view: &self.view,
            enough: self.enough(),
            hint: self.hint,
            hover: self.hover,
            focus: self.focus,
        }
    }

    /// The buttons from top to bottom, for the keyboard.
    fn choices(&self) -> Vec<Hit> {
        let rows = self.view.rows.iter().flatten().take(ROWS);
        let rows = rows.filter(|r| r.act != Act::None && !self.enough());
        rows.map(|r| Hit::Row(r.id)).chain([Hit::Keep]).collect()
    }

    fn step(&mut self, back: bool) {
        let all = self.choices();
        let last = all.len() - 1;
        let at = self.focus.and_then(|f| all.iter().position(|h| *h == f));
        let next = match (at, back) {
            (None, false) => 0,
            (None, true) => last,
            (Some(i), false) => (i + 1) % all.len(),
            (Some(i), true) => (i + last) % all.len(),
        };
        self.focus = Some(all[next]);
    }

    /// Whether a press on `hit` at `now` was meant for what is there.
    fn meant(&self, hit: Hit, now: Instant) -> bool {
        let old = |at: Instant| now.saturating_duration_since(at) >= GUARD;
        if !self.seen.is_some_and(old) {
            return false;
        }
        match hit {
            Hit::Keep => true,
            Hit::Go => self.question().is_some(),
            Hit::Row(id) => {
                let row = self.since.iter().find(|r| r.0 == id);
                row.is_some_and(|r| r.1 != Act::None && old(r.2))
            }
        }
    }

    fn look(&mut self, view: View, now: Instant) {
        let rows = view.rows.iter().flatten().enumerate();
        self.since = rows
            .map(|(i, r)| match self.since.get(i) {
                Some(old) if (old.0, old.1) == (r.id, r.act) => *old,
                // The first list appears as soon as it is there. Only what
                // changes later could trade places under the pointer.
                _ if self.view.rows.is_none() => (r.id, r.act, now - GUARD),
                _ => (r.id, r.act, now),
            })
            .collect();
        let gone = |hit: &Hit| match hit {
            Hit::Keep | Hit::Go => false,
            Hit::Row(id) => !self.since.iter().any(|r| r.0 == *id && r.1 != Act::None),
        };
        for choice in [&mut self.hover, &mut self.pressed, &mut self.focus] {
            if choice.as_ref().is_some_and(gone) {
                *choice = None;
            }
        }
        self.view = view;
    }
}

impl WorkspaceCore {
    /// The low memory screen is up and takes all input.
    pub(crate) fn memory_shows(&self) -> bool {
        let dialog = self.modal.is_some();
        let aside = |s: &Screen| dialog && s.asking.as_ref().is_some_and(|a| a.aside);
        self.memory.screen.as_ref().is_some_and(|s| !aside(s))
    }

    /// Call this after a change that can hide the screen or bring it back, with
    /// what [`Self::memory_shows`] said before.
    pub(crate) fn memory_swap(&mut self, before: bool) {
        match (before, self.memory_shows()) {
            (true, false) => self.memory_give_input(),
            (false, true) => self.memory_take_input(),
            _ => {}
        }
    }

    /// The Core shows a panel of its own that takes all input.
    pub(crate) fn panel_shows(&self) -> bool {
        self.agent_watch.is_some() || self.memory_shows()
    }

    pub(super) fn memory_open(&mut self, w: Arc<Warning>) {
        let pointer = self.seat.get_pointer().map(|p| p.current_location());
        let Some(output) = pointer
            .and_then(|pos| self.output_at(pos).map(|(o, _)| o.clone()))
            .or_else(|| self.primary_output())
        else {
            self.memory.pending = Some(w);
            return;
        };
        let source = match self.displays.mirror_source(&output.name()) {
            Some(name) => self.space.outputs().find(|o| o.name() == *name).cloned(),
            None => None,
        };
        let ask = apps::Ask::Open(w.clone(), self.alerts_are_silent());
        if let Some(lister) = &self.memory.lister {
            let _ = lister.asks.send(ask);
        }
        self.memory.screen = Some(Screen {
            view: View {
                used: w.used.load(Ordering::Acquire),
                ..View::default()
            },
            warning: w,
            output: source.unwrap_or(output),
            since: Vec::new(),
            hint: "",
            hover: None,
            pressed: None,
            focus: None,
            drawn: false,
            seen: None,
            keys_from: None,
            asking: None,
            ended: None,
        });
        self.memory_take_input();
    }

    /// Nothing behind the screen gets keys, clicks or the rest of a drag.
    fn memory_take_input(&mut self) {
        self.agent_cancel();
        self.pending_super_overview = false;
        self.snap_assist_dismiss();
        self.end_held_button();
        self.start_input_freeze();
        self.refresh_pointer_focus();
        self.constraint_queue_refresh();
        self.queue_redraw();
    }

    pub(super) fn memory_shut(&mut self) {
        if self.memory.screen.take().is_none() {
            return;
        }
        if let Some(lister) = &self.memory.lister {
            let _ = lister.asks.send(apps::Ask::Close);
        }
        self.memory_give_input();
    }

    fn memory_give_input(&mut self) {
        if !self.locked() {
            self.end_input_freeze();
        }
        self.refresh_pointer_focus();
        self.constraint_queue_refresh();
        self.queue_redraw();
    }

    fn memory_keep(&mut self) {
        if let Some(screen) = &self.memory.screen {
            if !screen.enough() {
                let w = screen.warning.clone();
                self.memory.limits.keep(&w, Instant::now());
            }
        }
        self.memory_shut();
    }

    pub(crate) fn memory_news(&mut self, w: Arc<Warning>, news: News) {
        let shown = self.memory_shows();
        let Some(screen) = &mut self.memory.screen else {
            return;
        };
        if !Arc::ptr_eq(&screen.warning, &w) {
            return;
        }
        let now = Instant::now();
        match news {
            News::View(view) => screen.look(view, now),
            News::Asking { name, asker } => {
                screen.hint = "One moment";
                screen.asking = Some(Asking {
                    name,
                    asker,
                    ..Asking::default()
                });
            }
            News::Aside => {
                self.memory.limits.aside(&w);
                self.memory_shut();
                return;
            }
            News::Done(problem) => {
                screen.hint = problem;
                screen.asking = None;
            }
        }
        if !w.live() && screen.ended.is_none() {
            screen.ended = Some(now);
            screen.hint = "";
            screen.focus = None;
            screen.hover = None;
            screen.pressed = None;
            // Nothing has to be stopped any more, so no password is needed.
            if let Some(asking) = &mut screen.asking {
                asking.question = None;
            }
            let stay = if screen.view.closed.is_some() {
                CLOSED
            } else {
                GOOD
            };
            self.memory_leave(now, stay);
        }
        self.memory_swap(shown);
        self.queue_redraw();
    }

    /// Close "There is enough room again", but never in the middle of a password: the
    /// rest of it would go to an app.
    fn memory_leave(&mut self, ended: Instant, stay: Duration) {
        self.memory_later(stay, move |state| {
            let screen = state.memory.screen.as_ref();
            let Some(screen) = screen.filter(|s| s.ended == Some(ended)) else {
                return;
            };
            let typing = |at: Instant| Instant::now() < at + PAUSE;
            if screen.keys_from.is_some_and(typing) {
                state.memory_leave(ended, PAUSE);
            } else {
                state.memory_shut();
            }
        });
    }

    /// Take a question for a password if it belongs to this screen. Another program
    /// can ask at the same moment, and that one has to say what it is for: its
    /// question comes back, and the dialog for it gets the screen. `asker` is the
    /// process that polkit asks for.
    pub(crate) fn memory_question(
        &mut self,
        title: &str,
        body: &str,
        mode: crate::bus::PromptMode,
        asker: Option<u32>,
        reply: async_channel::Sender<String>,
    ) -> Option<async_channel::Sender<String>> {
        use crate::bus::PromptMode;
        let Some(screen) = &mut self.memory.screen else {
            return Some(reply);
        };
        let Some(asking) = screen.asking.as_mut().filter(|a| !a.aside) else {
            return Some(reply);
        };
        // The result of a wrong password follows in the hint.
        if mode == PromptMode::Info && title == "Authentication failed" {
            let _ = reply.try_send("confirm".into());
            return None;
        }
        let own = *asking.asker.lock().unwrap_or_else(|e| e.into_inner());
        let secret = mode == PromptMode::Secret;
        if asker.is_some_and(|pid| pid == own) && (secret || mode == PromptMode::VisibleInput) {
            if screen.ended.is_some() {
                let _ = reply.try_send("cancel".into());
                return None;
            }
            asking.question = Question::new(title, body, secret, &reply);
        }
        if asking.question.is_none() {
            asking.aside = true;
            self.memory_swap(true);
            return Some(reply);
        }
        (screen.hover, screen.focus, screen.pressed) = (None, None, None);
        self.queue_redraw();
        None
    }

    /// The system no longer wants the answer, for example because the program is
    /// gone. False if the question is not on this screen.
    pub(crate) fn memory_question_over(
        &mut self,
        owner: &async_channel::WeakSender<String>,
    ) -> bool {
        let asking = self.memory.screen.as_mut().and_then(|s| s.asking.as_mut());
        let Some((asking, owner)) = asking.zip(owner.upgrade()) else {
            return false;
        };
        let this = |q: &Question| q.reply.same_channel(&owner);
        if !asking.question.as_ref().is_some_and(this) {
            return false;
        }
        asking.question = None;
        self.queue_redraw();
        true
    }

    /// A key while the screen asks for a password. `letter` is what it types.
    fn memory_answer(&mut self, sym: u32, letter: Option<char>) {
        let asking = self.memory.screen.as_mut().and_then(|s| s.asking.as_mut());
        let Some(question) = asking.and_then(|a| a.question.as_mut()) else {
            return;
        };
        match sym {
            keysyms::KEY_Escape => self.memory_press(Hit::Keep),
            keysyms::KEY_Return | keysyms::KEY_KP_Enter => self.memory_press(Hit::Go),
            keysyms::KEY_BackSpace => {
                question.text.pop();
            }
            // An accent that waits for its letter. The dialog can put them together.
            keysyms::KEY_dead_grave..=keysyms::KEY_dead_greek | keysyms::KEY_Multi_key => {
                self.memory_question_aside();
            }
            _ => {
                if let Some(letter) = letter {
                    question.type_in(letter);
                }
            }
        }
        self.queue_redraw();
    }

    fn memory_question_aside(&mut self) {
        let asking = self.memory.screen.as_mut().and_then(|s| s.asking.as_mut());
        let Some(asking) = asking else {
            return;
        };
        let Some(question) = asking.question.take() else {
            return;
        };
        asking.aside = true;
        self.memory_swap(true);
        let mode = if question.secret {
            crate::bus::PromptMode::Secret
        } else {
            crate::bus::PromptMode::VisibleInput
        };
        // The dialog answers from here on.
        let (title, body, reply) = question.hand_over();
        self.spawn_prompt(&title, &body, reply, mode, false);
    }

    pub(super) fn memory_later(
        &mut self,
        delay: Duration,
        then: impl FnOnce(&mut WorkspaceCore) + 'static,
    ) {
        let mut then = Some(then);
        let timer = Timer::from_duration(delay);
        let _ = self.loop_handle.insert_source(timer, move |_, _, data| {
            if let Some(then) = then.take() {
                then(&mut data.state);
            }
            TimeoutAction::Drop
        });
    }

    fn memory_press(&mut self, hit: Hit) {
        let now = Instant::now();
        let Some(screen) = &mut self.memory.screen else {
            return;
        };
        if !screen.meant(hit, now) {
            return;
        }
        if let Some(question) = screen.asking.as_mut().and_then(|a| a.question.take()) {
            if hit == Hit::Go {
                screen.hint = "One moment";
                question.send();
            }
            self.queue_redraw();
            return;
        }
        match hit {
            Hit::Go => {}
            Hit::Keep => self.memory_keep(),
            // The answer to the last press is still on its way.
            Hit::Row(_) if screen.asking.is_some() => {}
            Hit::Row(id) => {
                screen.hint = "";
                let act = screen.since.iter().find(|r| r.0 == id).map(|r| r.1);
                if let Some((lister, act)) = self.memory.lister.as_ref().zip(act) {
                    let _ = lister.asks.send(apps::Ask::Stop(id, act));
                }
                self.queue_redraw();
            }
        }
    }

    /// A key while the screen is up. All of them end here.
    pub(crate) fn memory_key(&mut self, sym: u32, letter: Option<char>) {
        let now = Instant::now();
        let Some(screen) = &mut self.memory.screen else {
            return;
        };
        if screen.question().is_some() {
            self.memory_answer(sym, letter);
            return;
        }
        let shift = matches!(sym, keysyms::KEY_Shift_L | keysyms::KEY_Shift_R);
        let back = matches!(
            sym,
            keysyms::KEY_Up | keysyms::KEY_Left | keysyms::KEY_ISO_Left_Tab
        );
        let on = matches!(
            sym,
            keysyms::KEY_Down | keysyms::KEY_Right | keysyms::KEY_Tab
        );
        let enter = matches!(
            sym,
            keysyms::KEY_Return | keysyms::KEY_KP_Enter | keysyms::KEY_space
        );
        let escape = sym == keysyms::KEY_Escape;
        let seen = screen
            .seen
            .is_some_and(|at| now.duration_since(at) >= GUARD);
        let typing = screen.keys_from.is_some_and(|at| now < at);
        if !(back || on || enter || escape) || typing || !seen {
            // Words that were meant for an app must not press a button here.
            if !shift {
                screen.keys_from = Some(now + TYPING);
            }
            return;
        }
        if back || on {
            screen.step(back);
            self.queue_redraw();
        } else if escape {
            self.memory_press(Hit::Keep);
        } else if let Some(hit) = screen.focus {
            self.memory_press(hit);
        }
    }

    fn memory_hit(&self, pos: Point<f64, Logical>) -> Option<Hit> {
        let screen = self.memory.screen.as_ref()?;
        let geo = self.space.output_geometry(&screen.output)?;
        if !geo.to_f64().contains(pos) {
            return None;
        }
        Layout::new(geo.size).hit(&screen.shown(), pos.to_i32_floor() - geo.loc)
    }

    pub(crate) fn memory_input<I: InputBackend>(&mut self, event: InputEvent<I>) {
        let Some(pointer) = self.seat.get_pointer() else {
            return;
        };
        let (pos, time) = match event {
            InputEvent::PointerMotion { event, .. } => (
                pointer.current_location() + event.delta(),
                event.time_msec(),
            ),
            InputEvent::PointerMotionAbsolute { event, .. } => {
                let Some(bbox) = self.outputs_bbox() else {
                    return;
                };
                (
                    event.position_transformed(bbox.size) + bbox.loc.to_f64(),
                    event.time_msec(),
                )
            }
            InputEvent::PointerButton { event, .. } => {
                let key = (
                    smithay::backend::input::Device::id(&event.device()),
                    event.button_code(),
                );
                let hit = self.memory_hit(pointer.current_location());
                let left = event.button_code() == 0x110;
                if event.state() == ButtonState::Pressed {
                    self.swallowed_buttons.insert(key);
                    let hit = hit.filter(|_| left);
                    if let Some(screen) = &mut self.memory.screen {
                        screen.pressed = hit.filter(|h| screen.meant(*h, Instant::now()));
                    }
                } else {
                    self.swallowed_buttons.remove(&key);
                    let pressed = self.memory.screen.as_mut().and_then(|s| s.pressed.take());
                    if let Some(hit) = hit.filter(|_| left && hit == pressed) {
                        self.memory_press(hit);
                    }
                }
                return;
            }
            _ => return,
        };
        let location = self.clamp_to_outputs(pos);
        pointer.motion(
            self,
            None,
            &MotionEvent {
                location,
                time,
                serial: SERIAL_COUNTER.next_serial(),
            },
        );
        pointer.frame(self);
        let hover = self.memory_hit(location);
        if let Some(screen) = &mut self.memory.screen {
            screen.hover = hover;
        }
        self.queue_redraw();
    }

    /// The whole picture of the screen that has the warning. It replaces
    /// everything else there, so it costs less to draw than the desktop. On the
    /// other screens, and while nothing is wrong, None.
    pub(crate) fn memory_elements(
        &mut self,
        renderer: &mut GlesRenderer,
        output: &Output,
    ) -> Option<Vec<OverlayElement>> {
        let here = self.memory_shows()
            && self
                .memory
                .screen
                .as_ref()
                .is_some_and(|s| s.output == *output);
        if !here && (self.memory.ready || self.intro.covers()) {
            return None;
        }
        let size = self.space.output_geometry(output)?.size;
        let scale = output.current_scale().fractional_scale();
        let shelf = self.memory.lister.as_ref()?.kit.clone();
        let mut kit = shelf.lock().unwrap_or_else(|e| e.into_inner());
        if !here && kit.is_none() {
            return None;
        }
        let kit = kit.get_or_insert_with(|| Kit::new(&self.text_renderer));
        kit.fit(size, scale);
        let mut out = Vec::new();
        let (dark, accent) = (self.overview.dark, crate::accent::rgb());
        if !here {
            // Once at login: this gives every part its texture.
            let view = View::default();
            let sample = Shown {
                question: None,
                kind: super::Kind::Ram,
                total: 1,
                view: &view,
                enough: false,
                hint: "",
                hover: None,
                focus: None,
            };
            kit.draw(&sample, dark, accent);
            kit.elements(renderer, &mut out);
            self.memory.ready = true;
            return None;
        }
        let screen = self.memory.screen.as_mut()?;
        kit.draw(&screen.shown(), dark, accent);
        kit.elements(renderer, &mut out);
        let back = self
            .memory
            .back
            .get_or_insert_with(|| SolidColorBuffer::new(size, [0.; 4]));
        let [r, g, b] = super::panel::background(dark).map(|c| f32::from(c) / 255.);
        back.update(size, [r, g, b, 1.]);
        out.push(OverlayElement::Solid(SolidColorRenderElement::from_buffer(
            back,
            (0, 0),
            scale,
            1.,
            Use::Unspecified,
        )));
        if !std::mem::replace(&mut screen.drawn, true) {
            // By then the picture is on its way to the display. The sound never
            // warns of something nobody can see.
            self.memory_later(Duration::from_millis(40), |state| {
                if let Some(screen) = &mut state.memory.screen {
                    screen.seen = Some(Instant::now());
                    state.warning_sound();
                }
            });
        }
        Some(out)
    }

    /// The other screens turn dark, so it is clear where to look.
    pub(crate) fn memory_dim(&mut self, output: &Output) -> Option<SolidColorRenderElement> {
        if !self.memory_shows() {
            return None;
        }
        let size = self.space.output_geometry(output)?.size;
        let dim = self
            .memory
            .dim
            .entry(output.name())
            .or_insert_with(|| SolidColorBuffer::new(size, [0.; 4]));
        dim.update(size, [0., 0., 0., 0.65]);
        Some(SolidColorRenderElement::from_buffer(
            dim,
            (0, 0),
            output.current_scale().fractional_scale(),
            1.,
            Use::Unspecified,
        ))
    }
}

pub(super) fn lister(
    source: super::Source,
    shared: Arc<crate::bus::SharedState>,
    tx: calloop::channel::Sender<DbusCmd>,
    text: &crate::text::TextRenderer,
) -> Option<Lister> {
    let (asks, inbox) = mpsc::channel();
    let kit = Arc::new(Mutex::new(None));
    let (fonts, ready) = (text.clone_db(), kit.clone());
    std::thread::Builder::new()
        .name("memory-apps".into())
        .spawn(move || {
            let made = Kit::from_fonts(fonts);
            ready
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert(made);
            let _ = tx.send(DbusCmd::MemoryReady);
            apps::serve(inbox, shared, source, tx);
        })
        .ok()?;
    Some(Lister { asks, kit })
}

#[cfg(test)]
mod tests {
    use super::super::panel::Line;
    use super::*;

    fn screen(rows: Vec<Line>) -> Screen {
        let warning = Arc::new(Warning::new(super::super::watch::Reading {
            kind: super::super::Kind::Ram,
            total: 64 << 30,
            used: 62 << 30,
        }));
        let output = Output::new(
            "test".into(),
            smithay::output::PhysicalProperties {
                size: (0, 0).into(),
                subpixel: smithay::output::Subpixel::Unknown,
                make: String::new(),
                model: String::new(),
            },
        );
        let mut screen = Screen {
            warning,
            output,
            view: View::default(),
            since: Vec::new(),
            hint: "",
            hover: None,
            pressed: None,
            focus: None,
            drawn: true,
            seen: None,
            keys_from: None,
            asking: None,
            ended: None,
        };
        screen.look(view(rows), Instant::now());
        screen
    }

    fn view(rows: Vec<Line>) -> View {
        View {
            rows: Some(rows),
            ..View::default()
        }
    }

    fn row(id: u64, act: Act) -> Line {
        Line {
            id,
            act,
            ..Line::default()
        }
    }

    #[test]
    fn a_press_counts_only_for_what_was_there_long_enough() {
        let mut s = screen(vec![row(1, Act::Stop), row(2, Act::Ask)]);
        let start = Instant::now();
        assert!(!s.meant(Hit::Keep, start), "nobody could see it yet");
        s.seen = Some(start);
        assert!(!s.meant(Hit::Row(1), start + GUARD / 2));
        let later = start + GUARD * 4;
        assert!(s.meant(Hit::Row(1), later));
        // Another program takes the second row. The first keeps its button.
        s.look(view(vec![row(1, Act::Stop), row(3, Act::Stop)]), later);
        assert!(s.meant(Hit::Row(1), later));
        assert!(!s.meant(Hit::Row(3), later));
        assert!(!s.meant(Hit::Row(2), later));
        assert!(s.meant(Hit::Row(3), later + GUARD));
        // "Stop" turned into "Force stop" under the pointer.
        s.look(view(vec![row(1, Act::Force)]), later);
        assert!(!s.meant(Hit::Row(1), later + GUARD / 2));
    }

    const BODY: &str = "Action: org.freedesktop.policykit.exec\nProgram: Not provided\n\
                        Authenticate as: someone\n\nPassword: ";

    #[test]
    fn a_question_says_whose_password_it_wants() {
        let (reply, _answer) = async_channel::bounded(1);
        let ask = |body: &str| Question::new("", body, true, &reply);
        let own = ask(BODY).unwrap();
        assert_eq!(own.label, "Password");
        assert!(own.more.ends_with("the password of someone."));
        assert!(ask("Action: org.example.other\n").is_none());
        assert!(ask("").is_none());
    }

    #[test]
    fn a_typed_password_reaches_the_system_and_back_cancels() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let mode = crate::bus::PromptMode::Secret;
        let ask = |state: &mut WorkspaceCore, asker: Option<u32>| {
            let mut s = screen(vec![row(1, Act::Ask)]);
            s.seen = Some(Instant::now() - GUARD);
            s.asking = Some(Asking {
                name: "script".into(),
                asker: Arc::new(Mutex::new(7)),
                ..Asking::default()
            });
            state.memory.screen = Some(s);
            let (reply, answer) = async_channel::bounded(1);
            let back = state.memory_question("", BODY, mode, asker, reply);
            (back, answer)
        };
        let press = |state: &mut WorkspaceCore, sym, letter| state.memory_key(sym, letter);

        let (back, answer) = ask(&mut state, Some(7));
        assert!(back.is_none() && state.memory_shows());
        for letter in "sesamx".chars() {
            press(&mut state, letter as u32, Some(letter));
        }
        press(&mut state, keysyms::KEY_BackSpace, Some('\u{8}'));
        press(&mut state, 'e' as u32, Some('e'));
        assert!(answer.try_recv().is_err());
        press(&mut state, keysyms::KEY_Return, Some('\r'));
        // "sesame"
        assert_eq!(answer.try_recv().unwrap(), "SECRET:c2VzYW1l");
        assert!(state.memory_shows());

        let (_, answer) = ask(&mut state, Some(7));
        press(&mut state, 'a' as u32, Some('a'));
        press(&mut state, keysyms::KEY_Escape, None);
        assert_eq!(answer.try_recv().unwrap(), "cancel");
        assert!(state.memory_shows(), "back to the list");

        // The lock closes the screen, and with it the question.
        let (_, answer) = ask(&mut state, Some(7));
        state.memory_shut();
        assert_eq!(answer.try_recv().unwrap(), "cancel");

        // polkit no longer wants it.
        let (_, answer) = ask(&mut state, Some(7));
        let owner = {
            let s = state.memory.screen.as_ref().unwrap();
            s.question().unwrap().reply.downgrade()
        };
        assert!(state.memory_question_over(&owner));
        assert!(!state.memory_question_over(&owner));
        assert_eq!(answer.try_recv().unwrap(), "cancel");

        // Another program asks at the same moment: its dialog gets the screen.
        // Until that is there the list stays, and nothing on it can be pressed.
        for asker in [Some(8), None] {
            let (back, _answer) = ask(&mut state, asker);
            assert!(back.is_some());
            let screen = state.memory.screen.as_ref().unwrap();
            assert!(screen.asking.as_ref().unwrap().aside && screen.question().is_none());
            assert!(state.memory_shows());
        }
    }

    #[test]
    fn the_keyboard_reaches_every_button_and_nothing_else() {
        let mut s = screen(vec![row(1, Act::Stop), row(2, Act::None), row(3, Act::Ask)]);
        let mut seen = Vec::new();
        for _ in 0..4 {
            s.step(false);
            seen.extend(s.focus);
        }
        let all = [Hit::Row(1), Hit::Row(3), Hit::Keep, Hit::Row(1)];
        assert_eq!(seen, all);
        s.step(true);
        assert_eq!(s.focus, Some(Hit::Keep));
        // The chosen program is gone: Enter must not press its successor.
        s.focus = Some(Hit::Row(3));
        s.look(
            view(vec![row(1, Act::Stop), row(4, Act::Stop)]),
            Instant::now(),
        );
        assert_eq!(s.focus, None);
    }
}
