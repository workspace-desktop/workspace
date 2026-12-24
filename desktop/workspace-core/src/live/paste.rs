//! Only a requested terminal shortcut needs a preview. The helper never
//! receives clipboard contents. Bind approval to the exact text on screen.
use super::*;
use smithay::wayland::selection::data_device::request_data_device_client_selection;
use std::io::{self, Read};

pub(super) fn requested(core: &WorkspaceCore, picture: &eyes::Picture, step: &Step) -> bool {
    let shortcut = match step {
        Step::Press { key } => {
            key.eq_ignore_ascii_case("ctrl+shift+v") || key.eq_ignore_ascii_case("shift+ctrl+v")
        }
        Step::Hold { keys, .. } => ["ctrl", "shift", "v"]
            .iter()
            .all(|name| keys.iter().any(|key| key.eq_ignore_ascii_case(name))),
        _ => false,
    };
    shortcut
        && picture
            .windows
            .iter()
            .any(|w| w.focused && hands::terminal(core, picture, w))
}

pub(super) struct Reading {
    pub task: TaskId,
    pub request: ToCore,
    serial: u64,
    deadline: Instant,
    stream: UnixStream,
    bytes: Vec<u8>,
}

pub(super) struct Preview {
    pub serial: u64,
    pub text: String,
}

fn safe(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_NOTE_BYTES
        && text
            .chars()
            .all(|c| voice_protocol::valid_text_char(c) || matches!(c, '\n' | '\t'))
        && format!("{text:?}").len() <= MAX_NOTE_BYTES + 2
}

impl Session {
    pub(super) fn preview_paste(
        &mut self,
        core: &mut WorkspaceCore,
        task: TaskId,
        request: ToCore,
    ) -> Result<(), ()> {
        self.release(core);
        if let Some(content) = &core.clipboard {
            if !safe(&content.text) {
                return self.answer(request, Outcome::NotAllowed);
            }
            return self.ask_paste(core, task, request, content.text.clone());
        }
        let stream = ["text/plain;charset=utf-8", "text/plain", "UTF8_STRING"]
            .into_iter()
            .find_map(|mime| {
                let (read, write) = UnixStream::pair().ok()?;
                read.set_nonblocking(true).ok()?;
                request_data_device_client_selection(&core.seat, mime.into(), write.into()).ok()?;
                Some(read)
            });
        let Some(stream) = stream else {
            return self.answer(request, Outcome::NotAllowed);
        };
        self.reading = Some(Reading {
            task,
            request,
            stream,
            serial: core.clipboard_id,
            deadline: Instant::now() + Duration::from_secs(1),
            bytes: Vec::new(),
        });
        Ok(())
    }

    pub(super) fn read_paste(&mut self, core: &mut WorkspaceCore) -> Result<(), ()> {
        let Some(mut pending) = self.reading.take() else {
            return Ok(());
        };
        if pending.serial != core.clipboard_id || Instant::now() >= pending.deadline {
            return self.answer(pending.request, Outcome::Stale);
        }
        let mut buf = [0; MAX_NOTE_BYTES + 1];
        match pending.stream.read(&mut buf) {
            Ok(0) => {
                if let Ok(text) = String::from_utf8(pending.bytes) {
                    if safe(&text) {
                        return self.ask_paste(core, pending.task, pending.request, text);
                    }
                }
            }
            Ok(n) if pending.bytes.len() + n <= MAX_NOTE_BYTES => {
                pending.bytes.extend_from_slice(&buf[..n]);
                self.reading = Some(pending);
                return Ok(());
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                self.reading = Some(pending);
                return Ok(());
            }
            _ => {}
        }
        self.answer(pending.request, Outcome::NotAllowed)
    }

    fn ask_paste(
        &mut self,
        core: &mut WorkspaceCore,
        task: TaskId,
        request: ToCore,
        text: String,
    ) -> Result<(), ()> {
        let question = format!(
            "Paste this into the terminal with Ctrl+Shift+V? The clipboard will keep only this plain text.\n\n{text:?}"
        );
        let (heading, body) = step_prompt(self.title(task), &question, None);
        self.ask(core, request, heading, &body)?;
        if let Some(prompt) = &mut self.prompt {
            prompt.paste = Some(Preview {
                serial: core.clipboard_id,
                text,
            });
        }
        Ok(())
    }
}

#[test]
fn preview_requires_bounded_text() {
    assert!(safe("Grüße\n"));
    assert!(!safe(""));
    assert!(!safe("abc\u{202e}"));
    assert!(!safe(&"\n".repeat(MAX_NOTE_BYTES)));
    assert!(!safe("\u{1b}"));
    assert!(!safe(&"x".repeat(MAX_NOTE_BYTES + 1)));
}
