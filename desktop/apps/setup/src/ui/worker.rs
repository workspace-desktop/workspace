//! Everything slow runs here, so that the window never waits: writing the settings,
//! the style, D-Bus, reading pictures.

use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;
use workspace_kit::egui;
use workspace_setup::answers::{Choice, Touched};
use workspace_setup::files::Dirs;
use workspace_setup::session::Desk;
use workspace_setup::{desktop, wallpapers};

/// Going down a list must not rewrite the config, and restart every bar, once per row.
const DEBOUNCE: Duration = Duration::from_millis(220);
/// A new accent color fades in, so it may come at once.
const FADE_DEBOUNCE: Duration = Duration::from_millis(30);

#[derive(Clone)]
pub struct Answers {
    pub choice: Choice,
    pub touched: Touched,
}

pub enum Job {
    /// Show the answers on the real desktop.
    Preview(Answers, bool),
    Style(bool),
    /// On the way to the last page: what is on the desktop now stays.
    Save(Answers),
    /// The window closes. `saved` keeps everything, otherwise it goes back.
    Close(Answers, bool),
}

pub enum Done {
    Saved(bool),
    /// The config changed under us, and the answers now go on top of this one.
    Baseline(Option<Value>),
    /// The style could not be changed.
    Style(bool),
}

pub struct Worker {
    pub jobs: Sender<Job>,
    pub done: Receiver<Done>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub fn new(desk: Desk, ctx: &egui::Context) -> Self {
        let (jobs, inbox) = channel();
        let (outbox, done) = channel();
        let ctx = ctx.clone();
        let thread = std::thread::spawn(move || {
            let send = move |message| {
                let _ = outbox.send(message);
                ctx.request_repaint();
            };
            run(desk, &inbox, &send);
        });
        Self {
            jobs,
            done,
            thread: Some(thread),
        }
    }

    pub fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
    }

    /// Send the last job and wait until it is done.
    pub fn close(&mut self, job: Job) {
        self.send(job);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(mut desk: Desk, inbox: &Receiver<Job>, send: &dyn Fn(Done)) {
    let mut pending: Option<(Instant, Answers, bool)> = None;
    let mut known = desk.baseline.clone();
    loop {
        let job = match &pending {
            Some((at, ..)) => inbox.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match job {
            Ok(Job::Preview(answers, fade)) => {
                // A dry run shows nothing on the desktop.
                if !desk.dry_run {
                    let fade = fade || pending.as_ref().is_some_and(|p| p.2);
                    let wait = if fade { FADE_DEBOUNCE } else { DEBOUNCE };
                    pending = Some((Instant::now() + wait, answers, fade));
                }
            }
            Ok(Job::Style(dark)) => send(Done::Style(desk.set_style(dark))),
            Ok(Job::Save(answers)) => {
                pending = None;
                let saved = desk.apply(&answers.choice, &answers.touched);
                if saved {
                    desk.drop_undo();
                }
                send(Done::Saved(saved));
            }
            Ok(Job::Close(answers, saved)) => {
                if saved {
                    desk.drop_undo();
                    desk.arrange_workspaces(&answers.choice, &answers.touched);
                } else {
                    desk.leave();
                }
                // Skipping counts too. Asking again at every login would be worse than
                // no answer.
                desk.mark_done();
                return;
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Some((_, answers, fade)) = pending.take() {
                    if fade {
                        desktop::fade(None);
                    }
                    desk.apply(&answers.choice, &answers.touched);
                }
            }
            Err(RecvTimeoutError::Disconnected) => return,
        }
        if desk.baseline != known {
            known.clone_from(&desk.baseline);
            send(Done::Baseline(known.clone()));
        }
    }
}

// --- pictures ---------------------------------------------------------------------------

pub enum Loaded {
    /// The pictures there are to choose from.
    Offered(Vec<String>),
    /// A small copy, or `None` for a file that is no picture.
    Picture(String, Option<egui::ColorImage>),
}

pub struct Loader {
    pub wanted: Sender<String>,
    pub loaded: Receiver<Loaded>,
}

impl Loader {
    /// `size` is that of the small copies, in pixels.
    pub fn new(dirs: Dirs, max: usize, size: (u32, u32), ctx: &egui::Context) -> Self {
        let (wanted, inbox) = channel::<String>();
        let (outbox, loaded) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let packs = wallpapers::packs(&dirs);
            let _ = outbox.send(Loaded::Offered(wallpapers::offered(&dirs, &packs, max)));
            ctx.request_repaint();
            for path in inbox {
                let image = wallpapers::thumbnail(Path::new(&path), size.0, size.1).map(|i| {
                    let size = [i.width() as usize, i.height() as usize];
                    egui::ColorImage::from_rgba_unmultiplied(size, &i)
                });
                if outbox.send(Loaded::Picture(path, image)).is_err() {
                    return;
                }
                ctx.request_repaint();
            }
        });
        Self { wanted, loaded }
    }
}
