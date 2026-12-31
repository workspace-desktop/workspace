//! "Go to the Workspace thread." A small program asks T3 Code for its threads
//! and opens one with a link, so no model sees the app and nothing is sent.
use super::{plan, tools, WorkspaceCore};
use calloop::channel::Event;
use std::{
    io::{Read, Write},
    process::{Command, Stdio},
    sync::{Arc, Weak},
    time::{Duration, Instant},
};
use voice_protocol::threads::Thread;

pub(super) const FAILED: &str = "I couldn't reach T3 Code. Open it and ask again.";
/// The program itself gives up on T3 Code after four seconds.
const LIMIT: Duration = Duration::from_secs(9);
const MOST: u64 = 16 * 1024;

#[derive(serde::Deserialize)]
struct Reply {
    say: String,
    opened: bool,
}

fn request(thread: &Thread) -> String {
    let (want, name, message) = match thread {
        Thread::Open { name } => ("open", name.as_str(), ""),
        Thread::Tell { name, message } => ("tell", name.as_str(), message.as_str()),
        Thread::New { project, message } => ("new", project.as_str(), message.as_str()),
    };
    serde_json::json!({"want": want, "name": name, "message": message}).to_string()
}

/// `wanted` is gone as soon as the user stops the request. Then nothing starts,
/// and a program that runs already ends.
fn run(mut command: Command, request: &str, wanted: &Weak<()>) -> Option<Reply> {
    let stopped = || wanted.strong_count() == 0;
    if stopped() {
        return None;
    }
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;
    let sent = child
        .stdin
        .take()
        .is_some_and(|mut pipe| pipe.write_all(request.as_bytes()).is_ok());
    let end = Instant::now() + LIMIT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if sent && Instant::now() < end && !stopped() => {
                std::thread::sleep(Duration::from_millis(15));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let mut out = String::new();
    child
        .stdout
        .take()?
        .take(MOST)
        .read_to_string(&mut out)
        .ok()?;
    // Starting the app writes its own lines first.
    let reply = serde_json::from_str(out.lines().last()?).ok();
    reply.filter(|_| status.success())
}

impl WorkspaceCore {
    /// False if the program did not start. Its answer goes to the card `id`.
    pub(super) fn open_thread(&mut self, id: u64, thread: Thread) -> bool {
        if self.socket_name.is_empty() {
            return false;
        }
        let mut command = Command::new(crate::state::component_script(
            "WORKSPACE_THREADS",
            "workspace-assistant/run-thread.sh",
        ));
        command.env("CORE_WAYLAND_DISPLAY", &self.socket_name);
        crate::state::deny_core_dumps(&mut command);
        crate::state::apply_gjs_glibc_tunables(&mut command);
        // It opens T3 Code when that is closed.
        crate::state::usual_memory_score(&mut command);
        let (tx, rx) = calloop::channel::channel();
        let source = self.loop_handle.insert_source(rx, move |event, _, data| {
            if let Event::Msg(reply) = event {
                data.state.thread_opened(id, reply);
            }
        });
        let wanted = Arc::new(());
        let asked = Arc::downgrade(&wanted);
        self.voice.thread = Some((id, wanted));
        source.is_ok()
            && std::thread::Builder::new()
                .name("voice-thread".into())
                .spawn(move || {
                    let _ = tx.send(run(command, &request(&thread), &asked));
                })
                .is_ok()
    }

    /// Stop the program once its card does not wait for it anymore. Called from
    /// `check_voice`, so every way to end a request counts.
    pub(super) fn check_thread(&mut self) {
        let card = self.voice.card.as_ref().filter(|c| c.recalling);
        let id = card.map(|c| c.id);
        self.voice.thread.take_if(|(asked, _)| Some(*asked) != id);
    }

    /// Whether the card still waits for this answer. The user can have stopped
    /// it or asked for something else.
    pub(super) fn awaits(&mut self, id: u64) -> bool {
        let card = self.voice.card.as_mut().filter(|c| c.id == id);
        card.is_some_and(|c| std::mem::take(&mut c.recalling))
    }

    fn thread_opened(&mut self, id: u64, reply: Option<Reply>) {
        if !self.awaits(id) {
            return;
        }
        if let Some(app) = reply
            .as_ref()
            .filter(|r| r.opened)
            .and_then(|_| plan::t3_code())
        {
            // The link changes the thread. Only Core can bring the window up.
            if let Some(window) = tools::window_of(self, &app) {
                self.focus_window_by_id(window);
            }
        }
        self.voice_spoken(reply.map(|r| r.say).ok_or(FAILED));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn says(script: &str) -> Option<(String, bool)> {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        let thread = Thread::Tell {
            name: "workspace".into(),
            message: "Say \"hi\"".into(),
        };
        let wanted = Arc::new(());
        run(command, &request(&thread), &Arc::downgrade(&wanted)).map(|r| (r.say, r.opened))
    }

    #[test]
    fn a_stopped_request_ends_its_program() {
        let file = std::env::temp_dir().join(format!("voice-thread-{}", std::process::id()));
        let start = |wanted: &Arc<()>| {
            let mut command = Command::new("/bin/sh");
            let script = r#"cat > /dev/null; mkdir "$0"; sleep 0.5; mkdir "$0/sent""#;
            command.args(["-c", script]).arg(&file);
            let asked = Arc::downgrade(wanted);
            std::thread::spawn(move || run(command, "{}", &asked).is_none())
        };
        let wanted = Arc::new(());
        let running = start(&wanted);
        let limit = Instant::now() + Duration::from_secs(5);
        while !file.exists() {
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(wanted);
        assert!(running.join().unwrap());
        std::thread::sleep(Duration::from_millis(700));
        assert!(!file.join("sent").exists());
        std::fs::remove_dir(&file).unwrap();
        // Stopped before the program began.
        assert_eq!(Weak::<()>::new().strong_count(), 0);
        let mut command = Command::new("/bin/mkdir");
        command.arg(&file);
        assert!(run(command, "{}", &Weak::new()).is_none());
        assert!(!file.exists());
    }

    #[test]
    fn the_last_line_is_the_answer() {
        let echo = r#"read -r r; echo "a log line"; echo "$r" | sed 's/.*"message":"\([^}]*\)".*/{"say":"\1","opened":true}/'"#;
        assert_eq!(
            says(&format!("{echo}; :")),
            Some(("Say \"hi\"".into(), true))
        );
        for bad in [
            "cat",
            "cat; echo '{\"say\":1}'",
            "cat > /dev/null; echo '{\"say\":\"x\",\"opened\":true}'; exit 1",
        ] {
            assert_eq!(says(bad), None, "{bad}");
        }
    }
}
