//! The window: the checks as tiles, the page of one check, one question after the other, and
//! the report. Whatever comes and goes has its place from the start, so nothing on a page
//! moves.

mod overview;
mod pages;
mod paint;
mod report;

use std::process::{Command as Program, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::{self, JoinHandle};

use serde_json::{Map, Value};
use workspace_check::checks::{self, CHECKS, Outcome, State, system};
use workspace_check::io::Real;
use workspace_check::report::{Answers, Question, Results, questions_for};
use workspace_check::runner::{not_asked, run_all, run_check};
use workspace_check::send::{Sent, send};
use workspace_check::trial::{self, Trial, Unfinished};
use workspace_check::{cli, run};
use workspace_kit::egui::{self, Context, Key, Modifiers, Ui, ViewportCommand};
use workspace_kit::header::Header;
use workspace_kit::icon::{self, Icon};
use workspace_kit::menu::{Command, Item};
use workspace_kit::parts::Notices;
use workspace_kit::style::Kind;
use workspace_kit::{App, eframe};

const ID: &str = "org.workspacedesktop.Check";
// Only people with access to the repository can open issues. Everybody can ask here.
const HELP: &str = "https://github.com/workspace-desktop/workspace/discussions/new?category=q-a";

pub fn run_window() -> eframe::Result {
    workspace_kit::run(ID, "Hardware check", egui::vec2(1040.0, 720.0), Window::new)
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Overview,
    Details(&'static str),
    Question(usize),
    Report,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Do {
    Back,
    Forward,
    CheckAgain,
    Questions,
    SkipAll,
    Report,
    Copy,
    Save,
    Send,
    Close,
}

/// The network check asks servers, so it waits for a click.
#[derive(Clone, Copy, PartialEq)]
enum Network {
    Waits,
    /// It runs for the first time, beside the other checks.
    Asking,
    /// Allowed for as long as the window is open.
    Allowed,
}

/// What the threads tell the window.
enum Event {
    Checking(&'static str),
    Found(&'static str, Outcome),
    /// All checks are done, and this is the system they ran on.
    Checked(Arc<Value>),
    /// Words for the place of the hint, from the try with this number.
    Told(u64, String),
    Level(u64, f32),
    /// What a try found, by the ID of its test.
    Tested(&'static str, Value),
    Tried(u64),
    Sent(Sent, String),
    NoBrowser,
}

/// What runs after a click on a question page.
struct Trying {
    /// The question it belongs to.
    id: &'static str,
    number: u64,
    trial: Trial,
    /// None for what may go on when the window closes: the sleep test.
    thread: Option<JoinHandle<()>>,
    done: bool,
}

#[derive(Default)]
struct Found {
    words: String,
    level: f32,
}

struct Window {
    page: Page,
    results: Results,
    checking: Option<&'static str>,
    network: Network,
    facts: Option<Arc<Value>>,
    questions: Vec<&'static Question>,
    answers: Answers,
    /// What the buttons on the question pages found out.
    tests: Map<String, Value>,
    note: String,
    exact: bool,
    trying: Option<Trying>,
    /// What the try of the open question said last.
    found: Found,
    sending: bool,
    /// The text that was sent.
    sent: Option<String>,
    asleep: Option<Unfinished>,
    elsewhere: bool,
    /// The tile that gets the keyboard back.
    focus: Option<&'static str>,
    notices: Notices<Do>,
    context: Context,
    events: Receiver<Event>,
    tell: Sender<Event>,
}

/// Sends an event and has the window draw it.
#[derive(Clone)]
struct Teller(Sender<Event>, Context);

impl Teller {
    fn tell(&self, event: Event) {
        // A window that closed does not listen.
        if self.0.send(event).is_ok() {
            self.1.request_repaint();
        }
    }
}

impl Window {
    fn new(context: &Context) -> Self {
        let (tell, events) = channel();
        let asleep = trial::last_sleep();
        let mut answers = Answers::new();
        let mut tests = Map::new();
        if let Some(asleep) = &asleep {
            if asleep.result == "no wake" {
                answers.insert("sleep".into(), "problem".into());
            }
            tests.insert("sleep".into(), cli::sleep_value(asleep));
        }
        let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
        let mut window = Self {
            page: Page::Overview,
            results: Results::new(),
            checking: None,
            network: Network::Waits,
            facts: None,
            questions: Vec::new(),
            answers,
            tests,
            note: String::new(),
            exact: false,
            trying: None,
            found: Found::default(),
            sending: false,
            sent: None,
            asleep,
            elsewhere: !desktop.split(':').any(|d| d == "Workspace"),
            focus: None,
            notices: Notices::default(),
            context: context.clone(),
            events,
            tell,
        };
        window.check();
        window
    }

    fn teller(&self) -> Teller {
        Teller(self.tell.clone(), self.context.clone())
    }

    /// Whether the checks are done.
    fn done(&self) -> bool {
        self.facts.is_some() && self.network != Network::Asking
    }

    fn check(&mut self) {
        self.results.clear();
        self.facts = None;
        self.checking = Some(CHECKS[0].id);
        let network = self.network == Network::Allowed;
        if !network {
            self.results.insert("network".into(), not_asked());
        }
        let teller = self.teller();
        thread::spawn(move || {
            let results = run_all(
                true,
                network,
                |c| teller.tell(Event::Checking(c.id)),
                |c, o| teller.tell(Event::Found(c.id, o.clone())),
            );
            if results.is_some() {
                teller.tell(Event::Checked(Arc::new(system(&Real::new(false)))));
            }
        });
    }

    /// The click that allows the network check.
    fn check_network(&mut self) {
        let Some(check) = checks::by_id("network").filter(|_| self.network == Network::Waits)
        else {
            return;
        };
        self.network = Network::Asking;
        let teller = self.teller();
        thread::spawn(move || {
            let outcome = run_check(check, false);
            if !run::stopped() {
                teller.tell(Event::Found(check.id, outcome));
            }
        });
    }

    fn take(&mut self, event: Event) {
        let open = |n: u64, trying: &Option<Trying>| {
            trying
                .as_ref()
                .is_some_and(|t| t.number == n && !t.trial.over())
        };
        match event {
            Event::Checking(id) => self.checking = Some(id),
            Event::Found(id, outcome) => {
                if id == "network" {
                    self.network = Network::Allowed;
                }
                self.results.insert(id.into(), outcome);
            }
            Event::Checked(facts) => {
                self.checking = None;
                self.facts = Some(facts);
                self.questions = questions_for(&self.results);
                // Somebody who checks again keeps the answers, but only to what is still asked.
                let old = std::mem::take(&mut self.answers);
                for q in &self.questions {
                    let answer = old.get(q.id).cloned().unwrap_or_else(|| "not tried".into());
                    self.answers.insert(q.id.into(), answer);
                }
            }
            Event::Told(n, words) if open(n, &self.trying) => self.found.words = words,
            Event::Level(n, level) if open(n, &self.trying) => self.found.level = level,
            Event::Told(..) | Event::Level(..) => {}
            Event::Tested(id, found) => {
                self.tests.insert(id.into(), found);
            }
            Event::Tried(n) => {
                if let Some(trying) = self.trying.as_mut().filter(|t| t.number == n) {
                    trying.done = true;
                }
            }
            Event::Sent(answer, text) => {
                self.sending = false;
                match answer {
                    Sent::Yes => {
                        trial::forget_sleep();
                        self.sent = Some(text);
                        self.notices.tell(Kind::Good, "Sent. Thank you.");
                    }
                    Sent::Closed => self.notices.tell(
                        Kind::Warning,
                        "Reports are not open yet. Copy the report or save it instead.",
                    ),
                    Sent::Failed => self.notices.tell(
                        Kind::Bad,
                        "The report could not be sent. Try again, or copy or save it.",
                    ),
                }
            }
            Event::NoBrowser => self.notices.tell(
                Kind::Bad,
                format!("No browser opened. The address is {HELP}"),
            ),
        }
    }

    /// End what runs for the open question.
    fn leave(&mut self) {
        if let Some(trying) = &self.trying {
            trying.trial.stop();
        }
        self.found = Found::default();
    }

    fn go(&mut self, page: Page) {
        if page != self.page {
            self.leave();
            if let Page::Details(id) = self.page {
                self.focus = Some(id);
            }
            self.page = page;
        }
    }

    fn question(&mut self, n: usize) {
        self.go(if n < self.questions.len() {
            Page::Question(n)
        } else {
            Page::Report
        });
    }

    fn back(&self) -> Option<Page> {
        match self.page {
            Page::Overview => None,
            Page::Details(_) | Page::Question(0) => Some(Page::Overview),
            Page::Question(n) => Some(Page::Question(n - 1)),
            Page::Report => Some(
                self.questions
                    .len()
                    .checked_sub(1)
                    .map_or(Page::Overview, Page::Question),
            ),
        }
    }

    fn forward(&self) -> Option<Page> {
        let first = if self.questions.is_empty() {
            Page::Report
        } else {
            Page::Question(0)
        };
        match self.page {
            Page::Overview => self.done().then_some(first),
            Page::Question(n) if n + 1 < self.questions.len() => Some(Page::Question(n + 1)),
            Page::Question(_) => Some(Page::Report),
            Page::Details(_) | Page::Report => None,
        }
    }

    /// Every command, for the main menu, the header and the keys.
    fn command(&self, what: Do) -> Command<Do> {
        let (name, icon): (&str, Icon) = match what {
            Do::Back => ("Back", icon::BACK),
            Do::Forward => ("Forward", icon::FORWARD),
            Do::CheckAgain => ("Check again", Icon(egui_phosphor::regular::ARROW_CLOCKWISE)),
            Do::Questions => ("Answer the questions", icon::HELP),
            Do::SkipAll => ("Skip all", Icon(egui_phosphor::regular::SKIP_FORWARD)),
            Do::Report => ("Show the report", icon::FILE),
            Do::Copy => ("Copy the report", icon::COPY),
            Do::Save => ("Save the report", icon::SAVE),
            Do::Send => (
                "Send the report",
                Icon(egui_phosphor::regular::PAPER_PLANE_TILT),
            ),
            Do::Close => ("Close", icon::CLOSE),
        };
        let command = Command::new(what, name).icon(icon);
        let checked = |c: Command<Do>| c.needs(self.done(), "The checks still run");
        match what {
            Do::Back => command
                .keys(Modifiers::ALT, Key::ArrowLeft)
                .needs(self.back().is_some(), "This is the first page"),
            Do::Forward => command
                .keys(Modifiers::ALT, Key::ArrowRight)
                .needs(self.forward().is_some(), "There is no next page"),
            Do::CheckAgain => checked(command.keys(Modifiers::COMMAND, Key::R)),
            Do::Questions => {
                checked(command).needs(!self.questions.is_empty(), "There is nothing to ask")
            }
            Do::SkipAll => command.needs(
                matches!(self.page, Page::Question(_)),
                "No question is open",
            ),
            Do::Report | Do::Copy => checked(command),
            Do::Save => checked(command.keys(Modifiers::COMMAND, Key::S)),
            Do::Send => checked(command).needs(!self.sending, "The report is on its way"),
            Do::Close => command.keys(Modifiers::COMMAND, Key::W),
        }
    }

    fn title(&self) -> String {
        match self.page {
            Page::Overview => "Checks".into(),
            Page::Details(id) => CHECKS
                .iter()
                .find(|c| c.id == id)
                .map_or("Check", |c| c.title)
                .into(),
            Page::Question(n) => format!("Question {} of {}", n + 1, self.questions.len()),
            Page::Report => "Report".into(),
        }
    }

    fn header(&mut self, ui: &mut Ui) -> Option<Do> {
        let all = [
            Do::Back,
            Do::Forward,
            Do::CheckAgain,
            Do::Questions,
            Do::SkipAll,
            Do::Report,
            Do::Copy,
            Do::Save,
            Do::Send,
            Do::Close,
        ];
        let menu: Vec<Item<Do>> = all
            .into_iter()
            .map(|what| self.command(what).into())
            .collect();
        let actions = match self.page {
            Page::Overview => vec![self.command(Do::CheckAgain)],
            Page::Question(_) => vec![self.command(Do::SkipAll)],
            Page::Details(_) | Page::Report => Vec::new(),
        };
        let title = self.title();
        Header::new(&title, &menu)
            .nav([self.command(Do::Back), self.command(Do::Forward)])
            .actions(actions)
            .show(ui)
    }

    fn act(&mut self, what: Do) {
        match what {
            Do::Back => {
                if let Some(page) = self.back() {
                    self.go(page);
                }
            }
            Do::Forward => {
                if let Some(page) = self.forward() {
                    self.go(page);
                }
            }
            Do::CheckAgain => {
                self.go(Page::Overview);
                self.check();
            }
            Do::Questions => self.question(0),
            Do::SkipAll | Do::Report => self.go(Page::Report),
            Do::Copy => self.copy(),
            Do::Save => self.save(),
            Do::Send => {
                // What somebody sends, they have seen.
                if self.page == Page::Report {
                    self.send();
                } else {
                    self.go(Page::Report);
                }
            }
            Do::Close => self.context.send_viewport_cmd(ViewportCommand::Close),
        }
    }

    fn copy(&mut self) {
        if let Some(text) = self.report_text() {
            self.context.copy_text(text);
            self.notices.tell(Kind::Good, "Copied.");
        }
    }

    fn save(&mut self) {
        let Some(text) = self.report_text() else {
            return;
        };
        match report::save(&text) {
            Ok(path) => self.notices.tell(Kind::Good, format!("Saved to {path}")),
            Err(e) => self
                .notices
                .tell(Kind::Bad, format!("The report could not be saved: {e}")),
        }
    }

    fn send(&mut self) {
        let Some(text) = self
            .report_text()
            .filter(|t| !self.sending && self.sent.as_ref() != Some(t))
        else {
            return;
        };
        self.sending = true;
        let teller = self.teller();
        thread::spawn(move || teller.tell(Event::Sent(send(&text), text)));
    }

    /// Copy the report and open a new question, where it can be pasted.
    fn help(&mut self) {
        self.copy();
        let teller = self.teller();
        thread::spawn(move || {
            let status = Program::new("xdg-open")
                .arg(HELP)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            if !status.is_ok_and(|s| s.success()) {
                teller.tell(Event::NoBrowser);
            }
        });
    }

    fn problems(&self) -> impl Iterator<Item = (&'static str, &'static str, &Outcome)> {
        CHECKS.iter().filter_map(|c| {
            let outcome = self
                .results
                .get(c.id)
                .filter(|o| o.state == State::Problem)?;
            Some((c.id, c.title, outcome))
        })
    }
}

impl App for Window {
    fn ui(&mut self, ui: &mut Ui) {
        while let Ok(event) = self.events.try_recv() {
            self.take(event);
        }
        // The drawing check counts the pictures of Workspace, so one has to come with every one
        // the screen shows, also with animations off and with the power saver.
        if self.checking == Some("drawing") {
            ui.ctx().request_repaint();
        }
        let mut what = self.header(ui);
        if matches!(self.page, Page::Details(_)) && ui.input(|i| i.key_pressed(Key::Escape)) {
            what = what.or(Some(Do::Back));
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE)
            .show(ui, |ui| {
                let page = self.page;
                egui::ScrollArea::vertical()
                    .id_salt(self.title())
                    .auto_shrink(false)
                    .show(ui, |ui| {
                        egui::Frame::NONE
                            .inner_margin(egui::Margin::symmetric(20, 16))
                            .show(ui, |ui| match page {
                                Page::Overview => self.overview(ui),
                                Page::Details(id) => self.details(ui, id),
                                Page::Question(n) => self.ask(ui, n),
                                Page::Report => self.report(ui),
                            });
                    });
            });
        what = what.or(self.notices.show(ui));
        if let Some(what) = what {
            self.act(what);
            ui.ctx().request_repaint();
        }
    }

    fn on_exit(&mut self) {
        self.leave();
        // A microphone or a speaker must not go on without the window.
        if let Some(thread) = self.trying.take().and_then(|t| t.thread) {
            let _ = thread.join();
        }
        run::stop_all();
    }
}
