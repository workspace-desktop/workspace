//! Transcript-only turns share Voice's presentation gate, clock and helper.
//! The private socket belongs to the sheet. A layer name alone is not proof.
use super::{KeyAction, Phase, WorkspaceCore};
use smithay::reexports::wayland_server::Resource;
use std::time::{Duration, Instant};

/// After this time without words, Core asks if the user still talks.
const QUIET: Duration = Duration::from_secs(60);
/// How long the user has to answer then.
const QUIET_ANSWER: Duration = Duration::from_secs(30);
/// How long words alone keep the microphone open. Every Yes adds as much.
const SPAN: Duration = Duration::from_secs(600);
/// The question comes this long before the end of it.
const SPAN_ANSWER: Duration = Duration::from_secs(60);

/// For the countdown. Never 0, which means no question.
fn seconds(left: Duration) -> u32 {
    (left.as_secs_f32().round() as u32).max(1)
}

#[derive(Clone, Copy)]
pub(super) struct SheetTurn {
    pub pid: u32,
    pub id: u32,
    /// Some of the words are in the text field already.
    pub spoke: bool,
    /// When the last words came.
    pub heard: Instant,
    /// When the microphone closes unless the user says Yes.
    pub until: Instant,
    /// The question is on the screen, and this is when its time is up.
    pub asked: Option<Instant>,
}

impl SheetTurn {
    pub fn new(pid: u32, id: u32) -> Self {
        let now = Instant::now();
        Self {
            pid,
            id,
            spoke: false,
            heard: now,
            until: now + SPAN,
            asked: None,
        }
    }

    fn ask_at(&self) -> Instant {
        (self.until - SPAN_ANSWER).min(self.heard + QUIET)
    }

    fn stop_at(&self, now: Instant) -> Instant {
        if now >= self.until - SPAN_ANSWER {
            self.until
        } else {
            self.until.min(self.heard + QUIET + QUIET_ANSWER)
        }
    }
}

impl WorkspaceCore {
    pub(crate) fn sheet_talking(&self) -> bool {
        self.voice.sheet.is_some()
    }

    pub(crate) fn owns_sheet(&self, pid: u32) -> bool {
        // No process has this number, so only a test can use it.
        #[cfg(test)]
        if pid == 0 {
            return self.magic.sheet_open();
        }
        self.magic.sheet_open()
            && self.magic.enabled()
            && self
                .focused_layer
                .as_ref()
                .and_then(|layer| layer.client())
                .and_then(|client| client.get_credentials(&self.display_handle).ok())
                .is_some_and(|c| c.pid as u32 == pid)
            && self.focused_layer_namespace().as_deref() == Some("workspace-magic")
    }

    pub(crate) fn cancel_sheet_voice(&mut self) {
        if self.sheet_talking() {
            self.cancel_voice();
            self.voice.close();
        }
    }

    pub(crate) fn sheet_voice(&mut self, pid: u32, id: u32, action: u8, micros: u64) {
        if action == b'P' {
            let error = if !self.voice.config.enabled || !self.voice.dictation_valid {
                Some("Turn on Voice in Settings.")
            } else if self.voice.staying() {
                // It waits until the sheet is gone, and has the microphone.
                Some("End the Voice conversation first.")
            } else if self.voice.inactive
                || self.voice.phase != Phase::Idle
                || !self.owns_sheet(pid)
            {
                Some("Voice is busy. Try again.")
            } else {
                None
            };
            if let Some(message) = error {
                self.magic.talk(id, "error", message);
                return;
            }
            self.voice.sheet = Some(SheetTurn::new(pid, id));
            if !self.voice_eligible() {
                self.clear_voice();
                return;
            }
            if self.voice.sheet_approved {
                self.start_voice();
            } else {
                if !self.magic.talk(id, "consent", "") {
                    self.clear_voice();
                    return;
                }
                self.ask_voice_consent(false);
            }
        } else if self.voice.sheet.is_some_and(|t| t.pid == pid && t.id == id) {
            match action {
                b'C' => self.cancel_voice(),
                b'R' if self.voice.phase == Phase::Listening => {
                    self.voice_key_action(KeyAction::Stop, micros);
                }
                b'R' if self.voice.phase.held() => self.cancel_voice(),
                b'Y' if self.voice.phase == Phase::Listening => {
                    let end = self.voice.pressed + voice_protocol::DICTATION;
                    if let Some(turn) = self.voice.sheet.as_mut() {
                        turn.until = end.min(Instant::now() + SPAN);
                    }
                    self.sheet_listens_on();
                }
                _ => {}
            }
        }
        self.check_voice();
    }

    /// New words came in, so the microphone stays open.
    pub(super) fn sheet_listens_on(&mut self) {
        let Some(turn) = self.voice.sheet.as_mut() else {
            return;
        };
        let now = Instant::now();
        turn.heard = now;
        // Words answer the question about silence, but not the one about time.
        let before = turn.asked;
        turn.asked = before.filter(|_| now >= turn.ask_at()).map(|_| turn.until);
        let after = turn.asked;
        self.voice.deadline = Some(after.unwrap_or(turn.ask_at()));
        if before != after {
            self.sheet_update("ask", after.map_or(0, |t| seconds(t - now)));
        }
    }

    /// The deadline of a listening sheet has passed. True if the microphone
    /// stays open for an answer.
    pub(super) fn sheet_asks(&mut self) -> bool {
        let Some(turn) = self.voice.sheet.as_mut() else {
            return false;
        };
        let now = Instant::now();
        let stop = turn.stop_at(now);
        if turn.asked.is_some() || stop <= now {
            let state = if turn.until <= now { "long" } else { "quiet" };
            self.sheet_update("stopped", state);
            return false;
        }
        turn.asked = Some(stop);
        self.voice.deadline = Some(stop);
        self.sheet_update("ask", seconds(stop - now));
        true
    }

    pub(super) fn sheet_update(&mut self, state: &str, value: impl serde::Serialize) {
        if let Some(t) = self.voice.sheet {
            if !self.magic.talk(t.id, state, value) {
                self.cancel_sheet_voice();
            }
        }
    }

    pub(super) fn end_sheet_turn(&mut self, state: &str, text: &str) {
        if let Some(t) = self.voice.sheet.take() {
            self.magic.talk(t.id, state, text);
        }
    }
}
