//! Sleep, restart and power off, from the overview, a shortcut or Voice.
//!
//! `workspace-search/run-action.js` does it, one short-lived process per action. It asks
//! logind which app blocks the action and prints `{ "ask": question }`. It goes on only
//! after the line `yes`, so the computer never sleeps because of an answer that came
//! after the person was told that it failed. The question goes to the system prompt. For
//! a sleep that nothing blocks it is empty, and the Core says yes itself.
//!
//! One action at a time: until it ends, another one only leads to a notice.

use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use crate::search_panel::PanelEvent;
use crate::state::WorkspaceCore;

/// The actions of `workspace-search/power.js`, and the title of the notice when one fails.
const ACTIONS: [(&str, &str); 3] = [
    ("suspend", "The computer did not go to sleep"),
    ("restart", "The computer did not restart"),
    ("power-off", "The computer did not shut down"),
];
/// The title of the notice when another one is not over yet, as in `power.js`.
const BUSY: &str = "Already under way";
/// Longest the helper may take to come up with its first question.
const ASK_LIMIT: Duration = Duration::from_secs(10);
/// Longest it may take after a yes. The system can ask for a password.
const ACT_LIMIT: Duration = Duration::from_secs(300);
/// Longest it may take to exit after it closed its output.
const EXIT_LIMIT: Duration = Duration::from_secs(2);
/// Longest line it may print. A question has at most two apps with two short texts each.
const MAX_LINE: usize = 8192;

/// What happened to an action, for the compositor thread.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// The helper wants a yes to this question. Empty when there is nothing to ask.
    Ask(String),
    /// What the person said on the system prompt.
    Answer(bool),
    /// It ended. False when the person still has to hear that it did not work.
    Done(bool),
}

/// The action that is being asked about or carried out.
#[derive(Default)]
pub struct PowerAction {
    run: u64,
    now: Option<Running>,
}

struct Running {
    id: String,
    /// Dropping this ends the helper before it does anything more.
    yes: Sender<()>,
}

pub(crate) fn is_power(id: &str) -> bool {
    ACTIONS.iter().any(|(a, _)| *a == id)
}

#[derive(serde::Deserialize)]
struct Question {
    ask: String,
}

enum Line {
    Text(Vec<u8>),
    End,
    Bad,
}

/// The next line of `out`. `kept` has what came after the last one.
fn read_line(out: &mut ChildStdout, kept: &mut Vec<u8>, limit: Duration) -> Line {
    let start = Instant::now();
    loop {
        if let Some(end) = kept.iter().position(|b| *b == b'\n') {
            let rest = kept.split_off(end + 1);
            let mut line = std::mem::replace(kept, rest);
            line.pop();
            return Line::Text(line);
        }
        let left = limit.saturating_sub(start.elapsed());
        if kept.len() > MAX_LINE || left.is_zero() {
            return Line::Bad;
        }
        let mut pfd = libc::pollfd {
            fd: out.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: pfd is a single pollfd, and `out` keeps its fd open.
        if unsafe { libc::poll(&mut pfd, 1, left.as_millis() as i32 + 1) } <= 0 {
            continue; // the limit above, or a signal
        }
        let mut buf = [0; 1024];
        match out.read(&mut buf) {
            Ok(0) if kept.is_empty() => return Line::End,
            Ok(0) => return Line::Bad, // it ended in the middle of a line
            Ok(n) => kept.extend_from_slice(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return Line::Bad,
        }
    }
}

/// Whether `child` exits by itself and says that all is well.
fn ends_well(child: &mut Child) -> bool {
    let start = Instant::now();
    while start.elapsed() < EXIT_LIMIT {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return false,
        }
    }
    false
}

/// Run the helper to its end, and tell `ask` its questions. True when there is nothing
/// left to say: it is done, the answer was no, or the helper told the person why not.
fn run_helper(
    mut cmd: Command,
    [ask_limit, act_limit]: [Duration; 2],
    yes: &Receiver<()>,
    ask: impl Fn(String),
) -> bool {
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            tracing::warn!(error = %e, "power: could not start the helper");
            return false;
        }
    };
    let ok = match (child.stdin.take(), child.stdout.take()) {
        (Some(mut input), Some(mut out)) => {
            let mut kept = Vec::new();
            let mut limit = ask_limit;
            loop {
                let line = match read_line(&mut out, &mut kept, limit) {
                    Line::Text(line) => line,
                    Line::End => break ends_well(&mut child),
                    Line::Bad => break false,
                };
                let Ok(Question { ask: question }) = serde_json::from_slice(&line) else {
                    break false;
                };
                ask(question);
                if yes.recv().is_err() {
                    break true; // no, or too late
                }
                if input.write_all(b"yes\n").is_err() {
                    break false;
                }
                limit = act_limit;
            }
        }
        _ => false,
    };
    // Nothing to stop once it has exited.
    let _ = child.kill();
    let _ = child.wait();
    ok
}

impl WorkspaceCore {
    pub(crate) fn start_power_action(&mut self, id: &str) {
        let cmd = crate::search_panel::gjs_helper("run-action.js", &[id]);
        self.start_power_helper(id, cmd, [ASK_LIMIT, ACT_LIMIT]);
    }

    fn start_power_helper(&mut self, id: &str, cmd: Command, limits: [Duration; 2]) {
        if self.power_too_late() {
            return;
        }
        if self.power_action.now.is_some() {
            tracing::debug!(id, "power: another action is not over yet");
            show_notice(
                BUSY,
                "Workspace is still busy with your last request.",
                false,
            );
            return;
        }
        let Some(tx) = self.panel_sender() else {
            power_failed(id);
            return;
        };
        let (yes, answers) = channel();
        self.power_action.run += 1;
        let run = self.power_action.run;
        self.power_action.now = Some(Running {
            id: id.to_string(),
            yes,
        });
        let spawned = std::thread::Builder::new()
            .name("power-action".into())
            .spawn(move || {
                let send = |step| {
                    let _ = tx.send(PanelEvent::Power(run, step));
                };
                let ok = run_helper(cmd, limits, &answers, |question| send(Step::Ask(question)));
                send(Step::Done(ok));
            });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "power: could not start a thread");
            self.power_step(run, Step::Done(false));
        }
    }

    /// Nobody can say yes on a locked screen, and a session that ends does nothing more.
    fn power_too_late(&self) -> bool {
        self.locked() || self.shutdown_fade_started.is_some()
    }

    pub(crate) fn power_step(&mut self, run: u64, step: Step) {
        // A helper that was given up can still have something to say.
        if self.power_action.run != run {
            return;
        }
        let too_late = self.power_too_late();
        let Some(now) = &self.power_action.now else {
            return;
        };
        match step {
            Step::Done(ok) => {
                if !ok && self.shutdown_fade_started.is_none() {
                    power_failed(&now.id);
                }
                self.power_action.now = None;
            }
            Step::Ask(_) | Step::Answer(_) if too_late => self.power_action.now = None,
            Step::Answer(false) => self.power_action.now = None,
            Step::Ask(question) if !question.is_empty() => {
                let id = now.id.clone();
                let asked = self.ask_on_prompt(&id, Some(&question), move |yes| {
                    PanelEvent::Power(run, Step::Answer(yes))
                });
                if !asked {
                    self.power_step(run, Step::Done(false));
                }
            }
            // The helper is gone when this fails, and says so itself.
            Step::Ask(_) | Step::Answer(true) => {
                let _ = now.yes.send(());
            }
        }
    }
}

/// Tell the person that `id` did not work, when the helper could not.
fn power_failed(id: &str) {
    tracing::warn!(id, "power: the helper failed");
    if let Some((_, title)) = ACTIONS.iter().find(|(a, _)| *a == id) {
        show_notice(
            title,
            "Something went wrong in Workspace. Try it again.",
            true,
        );
    }
}

#[cfg(test)]
use tests::show_notice;

#[cfg(not(test))]
fn show_notice(title: &'static str, body: &'static str, urgent: bool) {
    let spawned = std::thread::Builder::new()
        .name("power-failed".into())
        .spawn(move || {
            if let Err(e) = crate::gpureset::notify(title, body, urgent) {
                tracing::warn!(error = %e, "power: could not show the notice");
            }
        });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "power: could not start a thread for the notice");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use smithay::reexports::calloop::EventLoop;
    use smithay::reexports::wayland_server::Display;
    use std::cell::RefCell;
    use std::sync::Mutex;

    thread_local!(static NOTICES: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) });

    pub(super) fn show_notice(title: &'static str, _body: &'static str, _urgent: bool) {
        NOTICES.with_borrow_mut(|n| n.push(title));
    }

    fn notices() -> Vec<&'static str> {
        NOTICES.with_borrow_mut(std::mem::take)
    }

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]).stderr(Stdio::null());
        cmd
    }

    /// Run `script` as the helper and say yes to its first `yeses` questions.
    fn helper(script: &str, yeses: usize) -> (bool, Vec<String>) {
        let limits = [Duration::from_millis(1500), Duration::from_secs(20)];
        let (yes, answers) = channel();
        let yes = Mutex::new(Some(yes));
        let asked = Mutex::new(Vec::new());
        let ok = run_helper(sh(script), limits, &answers, |question| {
            let mut asked = asked.lock().unwrap();
            asked.push(question);
            let mut yes = yes.lock().unwrap();
            if asked.len() > yeses {
                *yes = None;
            } else if let Some(yes) = &*yes {
                yes.send(()).unwrap();
            }
        });
        (ok, asked.into_inner().unwrap())
    }

    // Not `echo`: the one of dash turns the \n in the text into a new line.
    const TWICE: &str = r#"printf '%s\n' '{"ask":""}'; read a; [ "$a" = yes ] || exit 1
        printf '%s\n' '{"ask":"\"T3 Code\" blocks sleep.\n\nSleep anyway?"}'; read a; [ "$a" = yes ]"#;

    #[test]
    fn the_helper_goes_on_after_each_yes() {
        let question = "\"T3 Code\" blocks sleep.\n\nSleep anyway?".to_string();
        assert_eq!(helper(TWICE, 2), (true, vec![String::new(), question]));
    }

    #[test]
    fn a_no_ends_the_helper_before_it_does_anything() {
        let done = std::env::temp_dir().join(format!("power-action-{}", std::process::id()));
        let script = format!(
            "echo '{{\"ask\":\"Sure?\"}}'; read a && echo > '{}'",
            done.display()
        );
        assert_eq!(helper(&script, 0), (true, vec!["Sure?".to_string()]));
        assert!(!done.exists());
        assert!(helper(&script, 1).0);
        std::fs::remove_file(&done).unwrap();
    }

    #[test]
    fn a_helper_that_fails_is_noticed_and_asks_nothing() {
        for script in [
            "exit 1",
            "kill -9 $$",
            "echo hello; sleep 60",
            "printf hello",
            r#"echo '{"body":"x"}'; sleep 60"#,
            "tr '\\0' a < /dev/zero",
            "sleep 60",
            // Too late: the person has been told that it failed.
            r#"sleep 3; echo '{"ask":"Sure?"}'; sleep 60"#,
        ] {
            let start = Instant::now();
            assert_eq!(helper(script, 9), (false, vec![]), "{script}");
            assert!(start.elapsed() < Duration::from_secs(15), "{script}");
        }
        let (_yes, answers) = channel();
        let missing = Command::new("/nonexistent/gjs");
        assert!(!run_helper(
            missing,
            [ASK_LIMIT, ACT_LIMIT],
            &answers,
            |_| { panic!("it asked") }
        ));
        // It fails after the yes.
        assert_eq!(
            helper(r#"echo '{"ask":""}'; read a; exit 1"#, 1),
            (false, vec![String::new()])
        );
    }

    fn core() -> WorkspaceCore {
        let mut event_loop: EventLoop<crate::CalloopData> = EventLoop::try_new().unwrap();
        let display: Display<WorkspaceCore> = Display::new().unwrap();
        WorkspaceCore::new(&mut event_loop, display)
    }

    /// As if the helper of `id` runs. The receiver is what it waits on.
    fn begin(state: &mut WorkspaceCore, id: &str) -> (u64, Receiver<()>) {
        let (yes, answers) = channel();
        state.power_action.run += 1;
        state.power_action.now = Some(Running { id: id.into(), yes });
        (state.power_action.run, answers)
    }

    #[test]
    fn a_free_sleep_needs_no_prompt_and_a_failure_is_told() {
        let mut state = core();
        let (run, answers) = begin(&mut state, "suspend");
        state.power_step(run, Step::Ask(String::new()));
        assert!(answers.try_recv().is_ok());
        assert!(state.prompt_child.is_none());
        state.power_step(run, Step::Done(true));
        assert!(state.power_action.now.is_none());
        assert!(notices().is_empty());

        for (id, title) in ACTIONS {
            let (run, _answers) = begin(&mut state, id);
            state.power_step(run, Step::Done(false));
            assert_eq!(notices(), [title]);
            assert!(state.power_action.now.is_none());
        }
    }

    #[test]
    fn the_answer_of_the_prompt_reaches_the_helper() {
        let mut state = core();
        let (run, answers) = begin(&mut state, "restart");
        state.power_step(run, Step::Answer(true));
        assert!(answers.try_recv().is_ok());
        state.power_step(run, Step::Answer(false));
        assert!(answers.recv().is_err());
        assert!(state.power_action.now.is_none());
        assert!(notices().is_empty());
    }

    #[test]
    fn a_locked_screen_or_a_log_out_drops_the_action() {
        for step in [
            Step::Ask(String::new()),
            Step::Ask("Restart the computer.".into()),
            Step::Answer(true),
        ] {
            for locked in [true, false] {
                let mut state = core();
                let (run, answers) = begin(&mut state, "restart");
                if locked {
                    state.lock.active = Some(1);
                } else {
                    state.shutdown_fade_started = Some(Duration::ZERO);
                }
                let step = match &step {
                    Step::Ask(q) => Step::Ask(q.clone()),
                    _ => Step::Answer(true),
                };
                state.power_step(run, step);
                assert!(answers.recv().is_err(), "it would go on");
                assert!(state.prompt_child.is_none());
                assert!(state.power_action.now.is_none());
                // Nothing starts then either.
                state.start_power_helper("suspend", sh("exit 1"), [ASK_LIMIT, ACT_LIMIT]);
                assert!(state.power_action.now.is_none());
            }
        }
    }

    #[test]
    fn one_action_at_a_time() {
        let mut state = core();
        let limits = [ASK_LIMIT, ACT_LIMIT];
        state.start_power_helper("suspend", sh(TWICE), limits);
        let first = state.power_action.run;
        state.start_power_helper("restart", sh(TWICE), limits);
        assert_eq!(notices(), [BUSY]);
        assert_eq!(state.power_action.run, first);
        assert_eq!(state.power_action.now.as_ref().unwrap().id, "suspend");
        state.power_step(first, Step::Done(true));
        state.start_power_helper("restart", sh(TWICE), limits);
        assert_eq!(state.power_action.now.as_ref().unwrap().id, "restart");
        // What the first one still has to say changes nothing.
        state.power_step(first, Step::Done(false));
        state.power_step(first, Step::Answer(false));
        assert!(state.power_action.now.is_some());
        assert!(notices().is_empty());
    }
}
