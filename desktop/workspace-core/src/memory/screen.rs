//! Opens the low memory screen, takes its input and closes it again.

use super::panel::{Act, Hit, Kit, Layout, Question as Asked, Shown, View, ROWS};
use super::typed::Typed;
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
use smithay::reexports::calloop::LoopHandle;
use smithay::utils::{Logical, Point, SERIAL_COUNTER};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// A click or a key meant for the app before lands in this time.
const GUARD: Duration = Duration::from_millis(500);
/// Typing that goes on ends with a pause this long.
const TYPING: Duration = Duration::from_millis(400);
/// Escape closes the screen after this long, even if no picture of it came up.
const BLIND: Duration = Duration::from_secs(3);
/// How often the screen makes sure that somebody can see it.
const CHECK: Duration = Duration::from_millis(500);
/// The screen closes by itself only after such a pause on top of that.
const PAUSE: Duration = Duration::from_secs(1);
/// "There is enough room again" stays this long, and longer when Linux closed
/// something, since that wants reading.
const GOOD: Duration = Duration::from_secs(3);
const CLOSED: Duration = Duration::from_secs(15);
/// After a press the screen says that it takes a moment, unless it is done by then.
const SLOW: Duration = Duration::from_millis(200);
const MOMENT: &str = "One moment";

/// What the thread that lists the programs reports.
#[derive(Clone, Debug)]
pub enum News {
    View(View),
    /// The system is about to ask for a password, to end the program `name`.
    Asking {
        name: String,
        asker: Arc<Asker>,
    },
    /// A press on Stop is done. The text says what went wrong, or is empty.
    Done(&'static str),
    /// The same for a program that needed a password.
    Asked {
        asker: Arc<Asker>,
        problem: &'static str,
    },
    /// An app was asked to close its window and may have a question.
    Aside,
}

/// The process that asks for the password.
#[derive(Debug, Default)]
pub struct Asker {
    /// Its number, 0 before and after it runs. The lock is held while it starts, so
    /// its question never comes before its number.
    pub pid: Mutex<u32>,
    /// The user typed a password.
    pub answered: AtomicBool,
    /// Nobody waits for it any more, so it has to end.
    pub off: AtomicBool,
}

impl Asker {
    /// It starts in a moment. If that takes long, the question is from another
    /// program: the desktop never waits for a program to load.
    fn is(&self, pid: u32) -> bool {
        for _ in 0..20 {
            if let Ok(own) = self.pid.try_lock() {
                return pid != 0 && *own == pid;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }
}

/// The threads that list the programs and end them, and what is prepared at login.
#[derive(Debug)]
pub(super) struct Lister {
    pub asks: mpsc::Sender<apps::Ask>,
    stops: mpsc::Sender<apps::Press>,
    passwords: mpsc::Sender<apps::Press>,
    pub kit: Arc<Mutex<Option<Kit>>>,
}

/// The question for a password that polkit has for the user. The answer goes to
/// it through the portal, like one from the password dialog.
struct Question {
    /// Whose password, or what the system says about it.
    more: String,
    label: String,
    secret: bool,
    text: Typed,
    reply: async_channel::Sender<String>,
    body: String,
    /// It is in the last picture that went to the display, and there since then.
    sent: bool,
    seen: Option<Instant>,
}

/// Longer ones do not fit into one line to the portal.
const LONGEST: usize = 512;

impl Question {
    fn new(body: &str, secret: bool, reply: &async_channel::Sender<String>) -> Option<Self> {
        let mut lines = body.lines();
        let user = lines.find_map(|l| l.strip_prefix("Authenticate as: "))?;
        let own = std::env::var("USER").is_ok_and(|name| name == user);
        let whose = if own {
            "your password".into()
        } else {
            format!("the password of {user}")
        };
        let label = lines.next_back().unwrap_or("").trim().trim_end_matches(':');
        // Between the two stands what the system has to say, such as that the
        // account is locked.
        let said = lines.map(str::trim).filter(|l| !l.is_empty());
        let said = said.collect::<Vec<_>>().join(" ");
        Some(Self {
            more: if said.is_empty() {
                format!("Another user runs it, so this needs {whose}.")
            } else {
                said
            },
            label: if label.is_empty() { "Password" } else { label }.into(),
            secret,
            text: Typed::new()?,
            reply: reply.clone(),
            body: body.into(),
            sent: false,
            seen: None,
        })
    }

    fn type_in(&mut self, letter: char) {
        if !letter.is_control() && self.text.as_str().chars().count() < LONGEST {
            self.text.push(letter);
        }
    }

    /// What the dialog needs. The typed part is gone, it has to be typed again.
    fn hand_over(mut self) -> (String, async_channel::Sender<String>) {
        let nobody = async_channel::bounded(1).0;
        let reply = std::mem::replace(&mut self.reply, nobody);
        (std::mem::take(&mut self.body), reply)
    }

    fn send(self) {
        use base64::Engine;
        let text = base64::engine::general_purpose::STANDARD.encode(self.text.as_str());
        if let Err(e) = self.reply.try_send(format!("SECRET:{text}")) {
            crate::control::wipe_string(e.into_inner());
        }
        crate::control::wipe_string(text);
    }
}

impl Drop for Question {
    fn drop(&mut self) {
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
    asker: Arc<Asker>,
    question: Option<Question>,
    /// The password dialog gets the screen as soon as it is there.
    aside: bool,
}

/// What the user knows of one row.
#[derive(Clone, Copy, Debug)]
struct Row {
    id: u64,
    act: Act,
    /// It is in the last picture that went to the display.
    sent: bool,
    /// Since when the display shows it with this program and this button.
    seen: Option<Instant>,
}

#[derive(Debug)]
pub(crate) struct Screen {
    warning: Arc<Warning>,
    output: Output,
    view: View,
    rows: Vec<Row>,
    /// What was pressed, until a list says what came of it.
    pressing: Vec<apps::Press>,
    hint: &'static str,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    focus: Option<Hit>,
    opened: Instant,
    /// The picture that was made last has all its parts. None once it is on its way
    /// to the display.
    made: Option<bool>,
    on_way: bool,
    /// The user can see it since then.
    seen: Option<Instant>,
    keys_from: Option<Instant>,
    asking: Option<Asking>,
    ended: Option<Instant>,
    /// How many programs Linux had closed when the warning opened.
    kills: u64,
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
            dots: q.text.as_str().chars().count(),
            plain: if q.secret { "" } else { q.text.as_str() },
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

    /// The user had time to see the screen. Somebody who can't see it needs a way
    /// out too.
    fn known(&self, now: Instant) -> bool {
        let since = |at: Instant| now.saturating_duration_since(at);
        self.seen.is_some_and(|at| since(at) >= GUARD) || since(self.opened) >= BLIND
    }

    /// Whether a press on `hit` at `now` was meant for what is there.
    fn meant(&self, hit: Hit, now: Instant) -> bool {
        let old = |at: Instant| now.saturating_duration_since(at) >= GUARD;
        match hit {
            Hit::Keep => self.known(now),
            // An Enter for the list must not send a password that is not typed yet.
            Hit::Go => self.question().is_some_and(|q| q.seen.is_some_and(old)),
            Hit::Row(id) => {
                let row = self.rows.iter().find(|r| r.id == id);
                self.seen.is_some_and(old)
                    && row.is_some_and(|r| r.act != Act::None && r.seen.is_some_and(old))
            }
        }
    }

    fn look(&mut self, view: View) {
        let rows = view.rows.iter().flatten().enumerate();
        self.rows = rows
            .map(|(i, r)| match self.rows.get(i) {
                Some(old) if (old.id, old.act) == (r.id, r.act) => *old,
                _ => Row {
                    id: r.id,
                    act: r.act,
                    sent: false,
                    seen: None,
                },
            })
            .collect();
        self.pressing.retain(|p| view.done != Some(p.number));
        if self.pressing.is_empty() && self.asking.is_none() && self.hint == MOMENT {
            self.hint = "";
        }
        let gone = |hit: &Hit| match hit {
            Hit::Keep | Hit::Go => false,
            Hit::Row(id) => !self.rows.iter().any(|r| r.id == *id && r.act != Act::None),
        };
        for choice in [&mut self.hover, &mut self.pressed, &mut self.focus] {
            if choice.as_ref().is_some_and(gone) {
                *choice = None;
            }
        }
        let closed = self.view.closed.take();
        self.view = view;
        self.view.closed = self.view.closed.take().or(closed);
    }

    /// Linux has closed a program, but the list is still busy and can't name it yet.
    fn count_kills(&mut self, kills: u64) {
        if kills > self.kills && self.view.closed.is_none() {
            self.view.closed = Some("a program".into());
        }
    }

    /// The last picture is on its way to the display.
    fn send(&mut self) {
        if self.made == Some(true) {
            self.made = None;
            self.on_way = true;
            // The question hides the list.
            if let Some(question) = self.asking.as_mut().and_then(|a| a.question.as_mut()) {
                question.sent = true;
                return;
            }
            for row in &mut self.rows {
                row.sent = true;
            }
        }
    }

    /// The display shows the picture that was on its way. True if it is the first one.
    fn show(&mut self, now: Instant) -> bool {
        if !std::mem::take(&mut self.on_way) {
            return false;
        }
        let question = self.asking.as_mut().and_then(|a| a.question.as_mut());
        if let Some(question) = question.filter(|q| q.sent) {
            question.seen.get_or_insert(now);
        }
        for row in self.rows.iter_mut().filter(|r| r.sent) {
            row.seen.get_or_insert(now);
        }
        self.seen.replace(self.seen.unwrap_or(now)).is_none()
    }

    /// Somebody pressed keys a moment ago that did nothing here, maybe for a password.
    fn typing(&self) -> bool {
        let lately = |at: Instant| Instant::now() < at + PAUSE;
        self.keys_from.is_some_and(lately)
    }

    /// "One moment" stays until the list says what came of it.
    fn done(&mut self, problem: &'static str) {
        if !problem.is_empty() || self.hint != MOMENT {
            self.hint = problem;
        }
    }

    /// The question is over. A key that was meant for it must not close the screen.
    fn asked(&mut self) {
        self.keys_from = Some(Instant::now() + TYPING);
    }
}

impl super::Monitor {
    /// The last picture for `output` is on its way to the display.
    pub(crate) fn submitted(&mut self, output: &Output) {
        if let Some(screen) = self.screen.as_mut().filter(|s| s.output == *output) {
            screen.send();
        }
    }

    /// `output` shows that picture. What is in it can be pressed from now on, and the
    /// sound never warns of something nobody can see.
    pub(crate) fn presented(
        &mut self,
        output: &Output,
        handle: &LoopHandle<'static, crate::CalloopData>,
    ) {
        let Some(screen) = self.screen.as_mut().filter(|s| s.output == *output) else {
            return;
        };
        if screen.show(Instant::now()) && !screen.enough() {
            handle.insert_idle(|data| data.state.warning_sound());
        }
    }
}

fn later(
    handle: &LoopHandle<'static, crate::CalloopData>,
    delay: Duration,
    then: impl FnOnce(&mut WorkspaceCore) + 'static,
) {
    let mut then = Some(then);
    let timer = Timer::from_duration(delay);
    let _ = handle.insert_source(timer, move |_, _, data| {
        if let Some(then) = then.take() {
            then(&mut data.state);
        }
        TimeoutAction::Drop
    });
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

    /// The screen for the warning: the one with the pointer.
    fn memory_output(&self) -> Option<Output> {
        let pointer = self.seat.get_pointer().map(|p| p.current_location());
        let output = pointer
            .and_then(|pos| self.output_at(pos).map(|(o, _)| o.clone()))
            .or_else(|| self.primary_output())?;
        let source = self.displays.mirror_source(&output.name());
        let source = source.and_then(|name| self.space.outputs().find(|o| o.name() == *name));
        Some(source.cloned().unwrap_or(output))
    }

    /// Tell the thread that lists the programs. It exists since the login.
    fn memory_ask(&self, ask: apps::Ask) -> bool {
        let lister = self.memory.lister.as_ref();
        lister.is_some_and(|l| l.asks.send(ask).is_ok())
    }

    /// False if there is nobody to list the programs. Then a message has to do.
    pub(super) fn memory_open(&mut self, w: Arc<Warning>) -> bool {
        let Some(output) = self.memory_output() else {
            // No screen is connected. Try again as long as memory is low.
            self.memory.limits.last_open.remove(&w.kind);
            w.delivered.store(false, Ordering::Release);
            self.memory_later(CHECK, move |state| state.memory_warning(w, false));
            return true;
        };
        // An open dialog could not be answered behind the warning, and the system asks
        // for one password at a time.
        if let Some((reply, _)) = &self.pending_confirm {
            self.cancel_prompt(&reply.downgrade());
        }
        let silent = self.alerts_are_silent();
        if !self.memory_ask(apps::Ask::Open(w.clone(), silent)) {
            self.memory.lister = None;
            self.memory_prepare();
            if !self.memory_ask(apps::Ask::Open(w.clone(), silent)) {
                return false;
            }
        }
        self.memory.screen = Some(Screen {
            view: View {
                used: w.used.load(Ordering::Acquire),
                ..View::default()
            },
            warning: w.clone(),
            output,
            rows: Vec::new(),
            pressing: Vec::new(),
            hint: "",
            hover: None,
            pressed: None,
            focus: None,
            opened: Instant::now(),
            made: None,
            on_way: false,
            seen: None,
            keys_from: None,
            asking: None,
            ended: None,
            kills: apps::kernel_kills(),
        });
        self.memory_take_input();
        self.memory_check(w);
        true
    }

    /// While the warning takes all input, somebody has to see it: its screen can be
    /// unplugged. And it ends with the shortage, whatever the other threads do.
    fn memory_check(&mut self, w: Arc<Warning>) {
        self.memory_later(CHECK, move |state| {
            let Some(screen) = &state.memory.screen else {
                return;
            };
            if !Arc::ptr_eq(&screen.warning, &w) {
                return;
            }
            let part = screen.made == Some(false);
            if !w.live() && !screen.enough() {
                let view = screen.view.clone();
                state.memory_news(w.clone(), News::View(view));
            }
            if part {
                state.queue_redraw();
            }
            state.memory_follow();
            state.memory_check(w);
        });
    }

    /// Move the warning if its screen is gone or shows the picture of another one.
    fn memory_follow(&mut self) {
        let Some(screen) = &self.memory.screen else {
            return;
        };
        let name = screen.output.name();
        if self.space.outputs().any(|o| *o == screen.output)
            && self.displays.mirror_source(&name).is_none()
        {
            return;
        }
        let new = self.memory_output();
        if let Some((screen, new)) = self.memory.screen.as_mut().zip(new) {
            screen.output = new;
            screen.on_way = false;
            screen.seen = None;
            self.queue_redraw();
        }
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
        let Some(screen) = self.memory.screen.take() else {
            return;
        };
        if let Some(asking) = screen.asking {
            asking.asker.off.store(true, Ordering::Release);
        }
        self.memory_ask(apps::Ask::Close);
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
        let screen = self.memory.screen.as_mut();
        let Some(screen) = screen.filter(|s| Arc::ptr_eq(&s.warning, &w)) else {
            // The user was faster.
            if let News::Asking { asker, .. } = news {
                asker.off.store(true, Ordering::Release);
            }
            return;
        };
        let now = Instant::now();
        let told = screen.view.closed.is_some();
        let mut left_open = false;
        match news {
            News::View(view) => screen.look(view),
            News::Asking { name, asker } => {
                screen.hint = MOMENT;
                screen.asking = Some(Asking {
                    name,
                    asker,
                    ..Asking::default()
                });
            }
            // The rest of a password must not go to that app. The list says that it closes.
            News::Aside if screen.asking.is_some() => {}
            News::Aside => {
                self.memory.limits.aside(&w);
                self.memory_shut();
                return;
            }
            News::Done(problem) => screen.done(problem),
            News::Asked { asker, problem } => {
                if screen.question().is_some() {
                    screen.asked();
                }
                let this = |a: &mut Asking| Arc::ptr_eq(&a.asker, &asker);
                left_open = screen.asking.take_if(this).is_some_and(|a| a.aside);
                if !problem.is_empty() {
                    // Another try does not have to wait for the next list.
                    screen.pressing.retain(|p| p.act != Act::Ask);
                }
                screen.done(problem);
            }
        }
        // What Linux closed can be known a moment later, and that wants reading.
        if !w.live() && (screen.ended.is_none() || screen.view.closed.is_some() && !told) {
            screen.count_kills(apps::kernel_kills());
            screen.ended = Some(now);
            screen.hint = "";
            screen.focus = None;
            screen.hover = None;
            screen.pressed = None;
            // Nothing has to be stopped any more, so no password is needed.
            if screen.question().is_some() {
                screen.asked();
            }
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
        // A dialog that is open after that is from another program, which did not say so.
        // Nobody could answer it behind the warning.
        if let Some((reply, _)) = self.pending_confirm.as_ref().filter(|_| left_open) {
            self.cancel_prompt(&reply.downgrade());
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
            if screen.typing() {
                state.memory_leave(ended, PAUSE);
            } else {
                state.memory_shut();
            }
        });
    }

    /// False while no dialog can open: it could not be answered behind the warning. Only
    /// the one that this screen handed its question to can. "There is enough room again"
    /// closes for any of them.
    pub(crate) fn memory_lets_dialogs_open(&mut self) -> bool {
        let Some(screen) = &self.memory.screen else {
            return true;
        };
        if screen.asking.as_ref().is_some_and(|a| a.aside) {
            return true;
        }
        // The rest of a password must not go to an app or into the new dialog.
        if screen.enough() && !screen.typing() {
            self.memory_shut();
            return true;
        }
        false
    }

    /// Take a question for a password if it belongs to this screen, or give it back.
    /// `asker` is the process that polkit asks for. Another program can ask at the
    /// same moment, and that one has to try again later.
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
        // One question at a time, as with the dialogs.
        if asking.question.is_some() {
            let _ = reply.try_send("cancel".into());
            return None;
        }
        let secret = mode == PromptMode::Secret;
        let answer = secret || mode == PromptMode::VisibleInput;
        let own = asker.is_some_and(|pid| asking.asker.is(pid));
        if answer && own {
            if screen.ended.is_some() {
                let _ = reply.try_send("cancel".into());
                return None;
            }
            asking.question = Question::new(body, secret, &reply);
        }
        if asking.question.is_none() {
            // The dialog has more room for a question that does not fit in here, and
            // for one that does not say who asks.
            if answer && (own || asker.is_none()) {
                asking.aside = true;
                self.memory_swap(true);
            }
            return Some(reply);
        }
        (screen.hover, screen.focus, screen.pressed) = (None, None, None);
        for row in &mut screen.rows {
            (row.sent, row.seen) = (false, None);
        }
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
        if let Some(screen) = &mut self.memory.screen {
            screen.asked();
        }
        self.queue_redraw();
        true
    }

    /// A key while the screen asks for a password. `letter` is what it types.
    fn memory_answer(&mut self, sym: u32, letter: Option<char>, now: Instant) {
        let asking = self.memory.screen.as_mut().and_then(|s| s.asking.as_mut());
        let Some(question) = asking.and_then(|a| a.question.as_mut()) else {
            return;
        };
        match sym {
            keysyms::KEY_Escape => self.memory_press(Hit::Keep, now),
            keysyms::KEY_Return | keysyms::KEY_KP_Enter => self.memory_press(Hit::Go, now),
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
        // The system only knows the command, and that says little.
        let title = format!("Stop {}?", asking.name);
        self.memory_swap(true);
        let mode = if question.secret {
            crate::bus::PromptMode::Secret
        } else {
            crate::bus::PromptMode::VisibleInput
        };
        // The dialog answers from here on.
        let (body, reply) = question.hand_over();
        self.spawn_prompt(&title, &body, reply, mode, false);
    }

    pub(super) fn memory_later(
        &mut self,
        delay: Duration,
        then: impl FnOnce(&mut WorkspaceCore) + 'static,
    ) {
        later(&self.loop_handle, delay, then);
    }

    /// `now` is when it was pressed.
    fn memory_press(&mut self, hit: Hit, now: Instant) {
        let Some(screen) = &mut self.memory.screen else {
            return;
        };
        if !screen.meant(hit, now) {
            return;
        }
        if let Some(asking) = &mut screen.asking {
            if let Some(question) = asking.question.take() {
                if hit == Hit::Go {
                    screen.hint = MOMENT;
                    asking.asker.answered.store(true, Ordering::Release);
                    question.send();
                }
                // The second Escape of two must not close the list too.
                screen.asked();
                self.queue_redraw();
                return;
            }
        }
        match hit {
            Hit::Go => {}
            Hit::Keep => self.memory_keep(),
            Hit::Row(id) => {
                let Some(act) = screen.rows.iter().find(|r| r.id == id).map(|r| r.act) else {
                    return;
                };
                // The answer to the last press is still on its way. The system asks for one
                // password at a time, and the other programs do not have to wait for it.
                let ask = act == Act::Ask;
                let mut pressing = screen.pressing.iter();
                if pressing.any(|p| p.row == id || ask && p.act == Act::Ask) {
                    return;
                }
                let asking = screen.asking.is_some();
                if ask && asking {
                    return;
                }
                screen.hint = if asking { MOMENT } else { "" };
                self.memory.presses += 1;
                let press = apps::Press {
                    number: self.memory.presses,
                    warning: screen.warning.clone(),
                    row: id,
                    act,
                };
                screen.pressing.push(press.clone());
                if let Some(lister) = &self.memory.lister {
                    let thread = if ask {
                        &lister.passwords
                    } else {
                        &lister.stops
                    };
                    let _ = thread.send(press);
                }
                self.memory_later(SLOW, |state| state.memory_slow());
                self.queue_redraw();
            }
        }
    }

    fn memory_slow(&mut self) {
        let Some(screen) = &mut self.memory.screen else {
            return;
        };
        if !screen.pressing.is_empty() && screen.asking.is_none() && screen.hint.is_empty() {
            screen.hint = MOMENT;
            self.queue_redraw();
        }
    }

    /// A key while the screen is up. All of them end here. `now` is when it was pressed.
    pub(crate) fn memory_key(&mut self, sym: u32, letter: Option<char>, now: Instant) {
        let Some(screen) = &mut self.memory.screen else {
            return;
        };
        if screen.question().is_some() {
            self.memory_answer(sym, letter, now);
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
        let typing = screen.keys_from.is_some_and(|at| now < at);
        if !(back || on || enter || escape) || typing || !screen.known(now) {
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
            self.memory_press(Hit::Keep, now);
        } else if let Some(hit) = screen.focus {
            self.memory_press(hit, now);
        }
    }

    /// A password is typed here, so no key may end up in a log.
    pub(crate) fn memory_asks(&self) -> bool {
        let screen = self.memory.screen.as_ref();
        screen.is_some_and(|s| s.question().is_some())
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
        let at = match &event {
            InputEvent::PointerMotion { event, .. } => Event::time(event),
            InputEvent::PointerMotionAbsolute { event, .. } => Event::time(event),
            InputEvent::PointerButton { event, .. } => Event::time(event),
            _ => return,
        };
        // After a graphics card reset the display shows an old list for a moment.
        let hidden = crate::udev::display_frozen(self, at);
        let at = crate::udev::happened(at);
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
                let left = event.button_code() == 0x110 && !hidden;
                if event.state() == ButtonState::Pressed {
                    self.swallowed_buttons.insert(key);
                    let hit = hit.filter(|_| left);
                    if let Some(screen) = &mut self.memory.screen {
                        screen.pressed = hit.filter(|h| screen.meant(*h, at));
                    }
                } else {
                    self.swallowed_buttons.remove(&key);
                    let pressed = self.memory.screen.as_mut().and_then(|s| s.pressed.take());
                    if let Some(hit) = hit.filter(|_| left && hit == pressed) {
                        self.memory_press(hit, at);
                    }
                }
                return;
            }
            _ => return,
        };
        if hidden {
            return;
        }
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
        let size = self.space.output_geometry(output)?.size;
        let scale = output.current_scale().fractional_scale();
        if !here
            && (self.memory.screen.is_some()
                || self.intro.covers()
                || self.memory.ready.iter().any(|r| r.is(output, size, scale)))
        {
            return None;
        }
        let shelf = self.memory.lister.as_ref()?.kit.clone();
        let mut kit = shelf.lock().unwrap_or_else(|e| e.into_inner());
        if !here && kit.is_none() {
            return None;
        }
        let kit = kit.get_or_insert_with(|| Kit::new(&self.text_renderer));
        if !here {
            // This display is new or has changed. Forget the pictures of those that are gone.
            let outputs: Vec<_> = self.space.outputs().cloned().collect();
            let space = &self.space;
            self.memory.ready.retain(|r| {
                outputs.iter().any(|o| {
                    let geo = space.output_geometry(o);
                    geo.is_some_and(|g| r.is(o, g.size, o.current_scale().fractional_scale()))
                })
            });
            kit.keep(&self.memory.ready);
        }
        kit.fit(size, scale);
        let mut out = Vec::new();
        let (dark, accent) = (self.overview.dark, crate::accent::rgb());
        if !here {
            // Once for each display: this gives every part its texture. The first picture
            // has all rows, and the second one the button that replaces them.
            let view = View {
                rows: Some(vec![super::panel::Line::default(); ROWS]),
                ..View::default()
            };
            for enough in [false, true] {
                let sample = Shown {
                    question: None,
                    kind: super::Kind::Ram,
                    total: 1,
                    view: &view,
                    enough,
                    hint: "",
                    hover: None,
                    focus: None,
                };
                kit.draw(&sample, dark, accent);
                kit.elements(renderer, &mut out);
            }
            self.memory.ready.push(super::panel::Ready {
                output: output.downgrade(),
                size,
                scale,
            });
            return None;
        }
        let screen = self.memory.screen.as_mut()?;
        kit.draw(&screen.shown(), dark, accent);
        screen.made = Some(kit.elements(renderer, &mut out));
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
    let board = apps::Board::default();
    let kit = Arc::new(Mutex::new(None));
    let (fonts, ready) = (text.clone_db(), kit.clone());
    let thread = |name: &str| {
        let (presses, pressed) = mpsc::channel();
        let (board, look, news) = (board.clone(), asks.clone(), tx.clone());
        std::thread::Builder::new()
            .name(name.into())
            .spawn(move || apps::end_pressed(pressed, board, look, news))
            .ok()?;
        Some(presses)
    };
    let (stops, passwords) = (thread("memory-stop")?, thread("memory-ask")?);
    std::thread::Builder::new()
        .name("memory-apps".into())
        .spawn(move || {
            let made = Kit::from_fonts(fonts);
            ready
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert(made);
            let _ = tx.send(DbusCmd::MemoryReady);
            // Have the names of the apps ready before the first warning.
            let _ = crate::appsearch::known_window_app("");
            apps::serve(inbox, shared, source, board, tx);
        })
        .ok()?;
    Some(Lister {
        asks,
        stops,
        passwords,
        kit,
    })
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
            rows: Vec::new(),
            pressing: Vec::new(),
            hint: "",
            hover: None,
            pressed: None,
            focus: None,
            opened: Instant::now(),
            made: Some(true),
            on_way: false,
            seen: None,
            keys_from: None,
            asking: None,
            ended: None,
            kills: apps::kernel_kills(),
        };
        screen.look(view(rows));
        appear(&mut screen, Instant::now());
        screen.seen = None;
        screen
    }

    /// The next picture goes to the display and is there at `now`.
    fn appear(screen: &mut Screen, now: Instant) {
        screen.made = Some(true);
        screen.send();
        screen.show(now);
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
        s.look(view(vec![row(1, Act::Stop), row(3, Act::Stop)]));
        s.show(later);
        assert!(!s.meant(Hit::Row(3), later + GUARD), "not in a picture yet");
        appear(&mut s, later);
        assert!(s.meant(Hit::Row(1), later));
        assert!(!s.meant(Hit::Row(3), later));
        assert!(!s.meant(Hit::Row(2), later));
        assert!(s.meant(Hit::Row(3), later + GUARD));
        // "Stop" turned into "Force stop" under the pointer.
        s.look(view(vec![row(1, Act::Force)]));
        appear(&mut s, later);
        assert!(!s.meant(Hit::Row(1), later + GUARD / 2));
    }

    #[test]
    fn a_screen_that_never_came_up_can_be_closed() {
        let mut s = screen(vec![row(1, Act::Stop)]);
        s.opened = Instant::now();
        assert!(!s.meant(Hit::Keep, s.opened + GUARD));
        assert!(s.meant(Hit::Keep, s.opened + BLIND));
        assert!(!s.meant(Hit::Row(1), s.opened + BLIND), "but nothing else");
    }

    const BODY: &str = "Action: org.freedesktop.policykit.exec\nProgram: Not provided\n\
                        Authenticate as: someone\n\nPassword: ";

    #[test]
    fn a_question_says_whose_password_it_wants() {
        let (reply, _answer) = async_channel::bounded(1);
        let ask = |body: &str| Question::new(body, true, &reply);
        let own = ask(BODY).unwrap();
        assert_eq!(own.label, "Password");
        assert!(own.more.ends_with("the password of someone."));
        let locked = BODY.replace("\n\nPassword", "\n\nThe account is locked.\n\nPassword");
        let locked = ask(&locked).unwrap();
        assert_eq!(
            (&*locked.more, &*locked.label),
            ("The account is locked.", "Password")
        );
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
                asker: Arc::new(Asker {
                    pid: Mutex::new(7),
                    ..Asker::default()
                }),
                ..Asking::default()
            });
            state.memory.screen = Some(s);
            let (reply, answer) = async_channel::bounded(1);
            let back = state.memory_question("", BODY, mode, asker, reply);
            appear(state.memory.screen.as_mut().unwrap(), Instant::now());
            (back, answer)
        };
        let press = |state: &mut WorkspaceCore, sym, letter| {
            state.memory_key(sym, letter, Instant::now() + GUARD);
        };

        let (back, answer) = ask(&mut state, Some(7));
        assert!(back.is_none() && state.memory_shows());
        // This Enter was for the list.
        state.memory_key(keysyms::KEY_Return, Some('\r'), Instant::now());
        assert!(answer.try_recv().is_err() && state.memory_asks());
        for letter in "sesamx".chars() {
            press(&mut state, letter as u32, Some(letter));
        }
        press(&mut state, keysyms::KEY_BackSpace, Some('\u{8}'));
        press(&mut state, 'e' as u32, Some('e'));
        assert!(answer.try_recv().is_err());
        press(&mut state, keysyms::KEY_Return, Some('\r'));
        // "sesame"
        assert_eq!(answer.try_recv().unwrap(), "SECRET:c2VzYW1l");
        assert!(state.memory_shows() && !state.memory_asks());

        let (_, answer) = ask(&mut state, Some(7));
        press(&mut state, 'a' as u32, Some('a'));
        press(&mut state, keysyms::KEY_Escape, None);
        assert_eq!(answer.try_recv().unwrap(), "cancel");
        state.memory_key(keysyms::KEY_Escape, None, Instant::now());
        assert!(
            state.memory_shows(),
            "back to the list, also with two of them"
        );

        // The lock closes the screen, and with it the question and its program.
        let (_, answer) = ask(&mut state, Some(7));
        let asking = state.memory.screen.as_ref().unwrap().asking.as_ref();
        let asker = asking.unwrap().asker.clone();
        state.memory_shut();
        assert_eq!(answer.try_recv().unwrap(), "cancel");
        assert!(asker.off.load(Ordering::Acquire));

        // One question at a time.
        let (_, first) = ask(&mut state, Some(7));
        let (reply, second) = async_channel::bounded(1);
        assert!(state
            .memory_question("", BODY, mode, Some(8), reply)
            .is_none());
        assert_eq!(second.try_recv().unwrap(), "cancel");
        assert!(first.try_recv().is_err() && state.memory_asks());

        // polkit no longer wants it.
        let (_, answer) = ask(&mut state, Some(7));
        let owner = {
            let s = state.memory.screen.as_ref().unwrap();
            s.question().unwrap().reply.downgrade()
        };
        assert!(state.memory_question_over(&owner));
        assert!(!state.memory_question_over(&owner));
        assert_eq!(answer.try_recv().unwrap(), "cancel");
        // The Escape that was meant for it leaves the list open.
        state.memory_key(keysyms::KEY_Escape, None, Instant::now());
        assert!(state.memory_shows());

        // Another program asks at the same moment. No dialog opens for it, and the
        // question of this screen can still come.
        let (back, answer) = ask(&mut state, Some(8));
        state.spawn_prompt("", BODY, back.unwrap(), mode, false);
        assert_eq!(answer.try_recv().unwrap(), "cancel");
        assert!(!state.memory_lets_dialogs_open() && state.memory_shows());
        let (reply, _answer) = async_channel::bounded(1);
        assert!(state
            .memory_question("", BODY, mode, Some(7), reply)
            .is_none());
        assert!(state.memory_asks());

        // polkit does not say who asks, so the dialog has to. Until that is there the
        // list stays, and nothing on it can be pressed.
        let (back, _answer) = ask(&mut state, None);
        assert!(back.is_some() && state.memory_lets_dialogs_open());
        let screen = state.memory.screen.as_ref().unwrap();
        assert!(screen.asking.as_ref().unwrap().aside && screen.question().is_none());
        assert!(state.memory_shows());
    }

    #[test]
    fn an_open_dialog_ends_when_the_warning_comes() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let (reply, answer) = async_channel::bounded(1);
        state.pending_confirm = Some((reply, String::new()));
        // No screen is connected yet, so the warning waits and the dialog stays.
        let w = screen(Vec::new()).warning;
        assert!(state.memory_open(w.clone()));
        assert!(answer.try_recv().is_err() && state.memory.screen.is_none());
        let output = screen(Vec::new()).output;
        output.create_global::<WorkspaceCore>(&state.display_handle);
        state.space.map_output(&output, (0, 0));
        state.memory_open(w);
        assert_eq!(answer.try_recv().unwrap(), "cancel");
    }

    #[test]
    fn only_a_whole_picture_on_the_display_counts() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let mut s = screen(Vec::new());
        s.look(view(vec![row(1, Act::Stop)]));
        let output = s.output.clone();
        state.memory.screen = Some(s);
        let seen = |state: &WorkspaceCore| {
            let s = state.memory.screen.as_ref().unwrap();
            (s.seen.is_some(), s.rows[0].seen.is_some())
        };
        for (made, there) in [(None, false), (Some(false), false), (Some(true), true)] {
            state.memory.screen.as_mut().unwrap().made = made;
            state.memory.submitted(&output);
            assert_eq!(seen(&state), (false, false), "still on its way");
            state.memory.presented(&output, &state.loop_handle);
            assert_eq!(seen(&state), (there, there), "{made:?}");
        }
        // Another program gets the row while a picture is on its way. That one has the
        // old row, so the new one waits for its own picture.
        let s = state.memory.screen.as_mut().unwrap();
        s.made = Some(true);
        state.memory.submitted(&output);
        let s = state.memory.screen.as_mut().unwrap();
        s.look(view(vec![row(2, Act::Stop)]));
        state.memory.presented(&output, &state.loop_handle);
        assert_eq!(seen(&state), (true, false));
    }

    #[test]
    fn a_press_counts_from_when_it_happened() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let mut s = screen(vec![row(1, Act::Stop)]);
        let shown = Instant::now() - GUARD * 2;
        appear(&mut s, shown);
        s.rows[0].seen = Some(shown);
        s.opened = shown;
        state.memory.screen = Some(s);
        // The Core gets to it long after the row came up, but it was pressed before.
        state.memory_press(Hit::Row(1), shown + GUARD / 2);
        let pressing = |state: &WorkspaceCore| {
            let rows = state.memory.screen.as_ref().unwrap().pressing.iter();
            rows.map(|p| p.row).collect::<Vec<_>>()
        };
        assert!(pressing(&state).is_empty());
        state.memory_key(keysyms::KEY_Escape, None, shown + GUARD / 2);
        assert!(state.memory_shows());
        state.memory_press(Hit::Row(1), shown + GUARD);
        assert_eq!(pressing(&state), [1]);
        state.memory_press(Hit::Row(1), shown + GUARD);
        assert_eq!(pressing(&state), [1], "a second click does nothing");
        // It takes long. A list from before says nothing about that press.
        state.memory_slow();
        let look = |state: &mut WorkspaceCore, done| {
            let view = View {
                done,
                ..view(vec![row(1, Act::Force)])
            };
            let screen = state.memory.screen.as_mut().unwrap();
            screen.look(view);
            screen.hint
        };
        assert_eq!(look(&mut state, None), MOMENT);
        assert_eq!(pressing(&state), [1]);
        assert_eq!(look(&mut state, Some(1)), "");
        assert!(pressing(&state).is_empty());
    }

    #[test]
    fn other_programs_can_be_stopped_while_the_system_asks_for_a_password() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let (asks, _looks) = mpsc::channel();
        let (stops, stopped) = mpsc::channel();
        let (passwords, asked) = mpsc::channel();
        let kit = Arc::default();
        state.memory.lister = Some(Lister {
            asks,
            stops,
            passwords,
            kit,
        });
        let rows = || {
            let acts = [Act::Ask, Act::Ask, Act::Stop, Act::Stop];
            (1..).zip(acts).map(|(id, act)| row(id, act)).collect()
        };
        let mut s = screen(rows());
        appear(&mut s, Instant::now());
        let w = s.warning.clone();
        state.memory.screen = Some(s);
        let at = Instant::now() + GUARD;
        for id in 1..=3 {
            state.memory_press(Hit::Row(id), at);
        }
        let numbers = |inbox: &mpsc::Receiver<apps::Press>| {
            let all = inbox.try_iter().map(|p| (p.row, p.number));
            all.collect::<Vec<_>>()
        };
        assert_eq!(numbers(&asked), [(1, 1)], "one password at a time");
        assert_eq!(numbers(&stopped), [(3, 2)]);

        let asker = Arc::new(Asker::default());
        let asking = News::Asking {
            name: "script".into(),
            asker: asker.clone(),
        };
        state.memory_news(w.clone(), asking);
        // What becomes of the others does not end the wait for the password.
        state.memory_news(w.clone(), News::Done(""));
        state.memory_news(w.clone(), News::Aside);
        let look = |state: &mut WorkspaceCore, done| {
            let view = View {
                done: Some(done),
                ..view(rows())
            };
            state.memory_news(w.clone(), News::View(view));
        };
        look(&mut state, 2);
        state.memory_press(Hit::Row(2), at);
        state.memory_press(Hit::Row(4), at);
        assert_eq!(numbers(&asked), []);
        assert_eq!(numbers(&stopped), [(4, 3)]);
        let now = |state: &WorkspaceCore| {
            let s = state.memory.screen.as_ref().unwrap();
            (s.asking.is_some(), s.hint)
        };
        assert_eq!(now(&state), (true, MOMENT));
        let over = |asker: &Arc<Asker>| News::Asked {
            asker: asker.clone(),
            problem: "",
        };
        // An older request, from before the warning closed and opened again.
        state.memory_news(w.clone(), over(&Arc::default()));
        assert!(now(&state).0);
        state.memory_news(w.clone(), over(&asker));
        look(&mut state, 3);
        assert_eq!(now(&state), (false, MOMENT));
        look(&mut state, 1);
        assert_eq!(now(&state), (false, ""));
        state.memory_press(Hit::Row(2), at);
        assert_eq!(numbers(&asked), [(2, 4)]);
    }

    #[test]
    fn a_question_hides_the_rows_and_needs_its_own_picture() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let start = Instant::now();
        let mut s = screen(vec![row(1, Act::Stop)]);
        appear(&mut s, start);
        s.asking = Some(Asking::default());
        *s.asking.as_ref().unwrap().asker.pid.lock().unwrap() = 7;
        // A picture of the list is on its way when the question comes.
        s.made = Some(true);
        s.send();
        state.memory.screen = Some(s);
        let mode = crate::bus::PromptMode::Secret;
        let (reply, _answer) = async_channel::bounded(1);
        assert!(state
            .memory_question("", BODY, mode, Some(7), reply)
            .is_none());
        let s = state.memory.screen.as_mut().unwrap();
        s.show(start);
        let later = start + GUARD;
        assert!(!s.meant(Hit::Go, later), "only the list was there");
        appear(s, start);
        assert!(!s.meant(Hit::Go, start) && s.meant(Hit::Go, later));
        // The question is over. Nobody could see the list behind it.
        s.asking = None;
        assert!(!s.meant(Hit::Row(1), later));
        appear(s, later);
        assert!(!s.meant(Hit::Row(1), later) && s.meant(Hit::Row(1), later + GUARD));
    }

    #[test]
    fn a_client_hears_nothing_of_the_keys_for_the_warning() {
        use smithay::backend::input::KeyState::{Pressed, Released};
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let key = |code| ("kbd".to_string(), code);
        // "a" was held before the warning came, and "s" is pressed after that.
        state.route_keyboard_key(key(38), Pressed, 0);
        state.memory.screen = Some(screen(vec![row(1, Act::Stop)]));
        assert!(state.route_keyboard_key(key(39), Pressed, 1));
        let held = state.held_repeating_keys();
        assert_eq!(held.iter().map(|k| k.raw()).collect::<Vec<_>>(), [38]);
        assert!(state.route_keyboard_key(key(39), Released, 2));
        for (shift, state_of_it) in [(50, Pressed), (50, Released)] {
            assert!(state.route_keyboard_key(key(shift), state_of_it, 3));
        }
        assert!(!state.route_keyboard_key(key(38), Released, 4));
    }

    #[test]
    fn a_name_that_comes_after_the_good_news_can_be_read() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let s = screen(vec![row(1, Act::Stop)]);
        let w = s.warning.clone();
        state.memory.screen = Some(s);
        w.active.store(false, Ordering::Release);
        let mut news = |closed: Option<&str>| {
            let view = View {
                closed: closed.map(Into::into),
                ..view(Vec::new())
            };
            state.memory_news(w.clone(), News::View(view));
            state.memory.screen.as_ref().unwrap().ended.unwrap()
        };
        let first = news(None);
        assert_eq!(news(None), first);
        // It starts again, so it stays as long as this text needs.
        let named = news(Some("script"));
        assert!(named > first);
        assert_eq!(news(Some("script")), named);
    }

    #[test]
    fn a_busy_list_does_not_hide_that_linux_closed_a_program() {
        let mut s = screen(vec![row(1, Act::Stop)]);
        s.count_kills(s.kills);
        assert_eq!(s.view.closed, None);
        s.count_kills(s.kills + 1);
        assert_eq!(s.view.closed.as_deref(), Some("a program"));
        // An old list does not take it back, and the next one can have the name.
        s.look(view(Vec::new()));
        assert_eq!(s.view.closed.as_deref(), Some("a program"));
        s.look(View {
            closed: Some("script".into()),
            ..view(Vec::new())
        });
        s.count_kills(s.kills + 1);
        assert_eq!(s.view.closed.as_deref(), Some("script"));
    }

    #[test]
    fn a_dialog_does_not_wait_for_the_good_news() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        assert!(state.memory_lets_dialogs_open());
        let s = screen(vec![row(1, Act::Stop)]);
        let w = s.warning.clone();
        state.memory.screen = Some(s);
        assert!(!state.memory_lets_dialogs_open());
        w.active.store(false, Ordering::Release);
        state.memory_news(w, News::View(view(Vec::new())));
        assert!(state.memory_shows());
        // This may be the rest of a password.
        state.memory_key('a' as u32, Some('a'), Instant::now());
        assert!(!state.memory_lets_dialogs_open());
        state.memory.screen.as_mut().unwrap().keys_from = Some(Instant::now() - PAUSE);
        assert!(state.memory_lets_dialogs_open() && !state.memory_shows());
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
        s.look(view(vec![row(1, Act::Stop), row(4, Act::Stop)]));
        assert_eq!(s.focus, None);
    }

    #[test]
    fn the_warning_moves_when_its_screen_goes_and_ends_with_the_shortage() {
        let mut events = calloop::EventLoop::try_new().unwrap();
        let display = smithay::reexports::wayland_server::Display::new().unwrap();
        let mut state = WorkspaceCore::new(&mut events, display);
        let mode = smithay::output::Mode {
            size: (1280, 800).into(),
            refresh: 60_000,
        };
        let add = |state: &mut WorkspaceCore, name: &str, x| {
            let output = screen(Vec::new()).output;
            let output = Output::new(name.into(), output.physical_properties());
            output.change_current_state(Some(mode), None, None, Some((x, 0).into()));
            output.set_preferred(mode);
            state.space.map_output(&output, (x, 0));
            output
        };
        let left = add(&mut state, "left", 0);
        let right = add(&mut state, "right", 1280);
        let mut s = screen(vec![row(1, Act::Stop)]);
        s.output = right.clone();
        s.seen = Some(Instant::now());
        let warning = s.warning.clone();
        state.memory.screen = Some(s);
        state.memory_follow();
        let shown = |state: &WorkspaceCore| {
            let s = state.memory.screen.as_ref().unwrap();
            (s.output.name(), s.seen.is_some(), s.enough())
        };
        assert_eq!(shown(&state), ("right".into(), true, false));
        state.space.unmap_output(&right);
        state.memory_follow();
        assert_eq!(shown(&state), ("left".into(), false, false));
        // Without any screen it waits for the next one.
        state.space.unmap_output(&left);
        state.memory_follow();
        assert_eq!(shown(&state).0, "left");

        warning.active.store(false, Ordering::Release);
        state.memory_news(warning, News::View(view(Vec::new())));
        assert!(shown(&state).2);
    }
}
