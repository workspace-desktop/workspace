use crate::{
    memory::MAX_KNOWN, Body, Message, MicrophoneProblem, ProtocolError, Schema, Tool, MAX_EARLIER,
};

enum Stage {
    New,
    Starting,
    Ready,
    Listening(u64),
    Live(u64),
    Stopping,
    Closed,
    Transcribed(String),
    Submitted {
        schema: Schema,
        workspace_count: u32,
    },
    Cancelling,
    Done,
    Quit,
}

/// One request on one connection. A conversation uses one turn per request and
/// keeps the microphone open between them. Feed outbound and inbound messages in order.
/// Only dispatch a result after on_helper accepts it.
pub struct Turn {
    turn: u64,
    stage: Stage,
    local: bool,
    stay: bool,
    revision: u32,
    earlier: usize,
    facts: usize,
    muting: bool,
}

impl Turn {
    pub fn new(turn: u64) -> Self {
        Self {
            turn,
            stage: Stage::New,
            local: false,
            stay: false,
            revision: 0,
            earlier: 0,
            facts: 0,
            muting: false,
        }
    }

    /// Only a timestamp inside the current recording can authorize decoding.
    pub fn stop_at(&self, release_ns: u64, now_ns: u64) -> Option<Body> {
        let Stage::Live(start) = self.stage else {
            return None;
        };
        if self.stay {
            return None;
        }
        (release_ns != 0 && (start..=now_ns).contains(&release_ns))
            .then_some(Body::Stop { release_ns })
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.stage, Stage::Done | Stage::Quit)
    }

    /// The microphone is still being closed.
    pub fn is_muting(&self) -> bool {
        self.muting
    }

    pub fn is_cancelling(&self) -> bool {
        matches!(self.stage, Stage::Cancelling)
    }

    fn check(&self, message: &Message) -> Result<(), ProtocolError> {
        if self.turn != message.turn {
            return Err(ProtocolError::WrongTurn);
        }
        message.validate()
    }

    pub fn on_core(&mut self, message: &Message) -> Result<(), ProtocolError> {
        self.check(message)?;
        self.stage = match (&self.stage, &message.body) {
            (Stage::Quit, _) => return Err(ProtocolError::InvalidTransition),
            (_, Body::Quit {}) => Stage::Quit,
            (Stage::New, Body::Begin { stay, .. }) => {
                self.stay = stay.is_some();
                Stage::Starting
            }
            (
                Stage::Starting
                | Stage::Ready
                | Stage::Listening(_)
                | Stage::Live(_)
                | Stage::Transcribed(_)
                | Stage::Submitted { .. },
                Body::Attend { .. },
            ) if self.stay => return Ok(()),
            (
                Stage::Starting | Stage::Ready | Stage::Listening(_) | Stage::Live(_),
                Body::Keep { .. },
            ) if !self.stay && !self.local => {
                self.stay = true;
                return Ok(());
            }
            // Core can still work on a request when the voice process is done
            // with it, and in a conversation the microphone is open then.
            (Stage::Transcribed(_) | Stage::Submitted { .. } | Stage::Done, Body::Mute {})
                if self.stay && !self.muting =>
            {
                self.muting = true;
                return Ok(());
            }
            (Stage::New, Body::BeginLocal { .. }) => {
                self.local = true;
                Stage::Starting
            }
            (Stage::Ready, Body::Listen { start_ns }) => Stage::Listening(*start_ns),
            (Stage::Listening(start) | Stage::Live(start), Body::Stop { release_ns })
                if release_ns >= start && !self.stay =>
            {
                Stage::Stopping
            }
            (Stage::Transcribed(_), Body::Earlier { .. }) if self.earlier < MAX_EARLIER => {
                self.earlier += 1;
                return Ok(());
            }
            (Stage::Transcribed(_), Body::Fact { .. }) if self.facts < MAX_KNOWN => {
                self.facts += 1;
                return Ok(());
            }
            (
                Stage::Transcribed(text),
                Body::Submit {
                    transcript,
                    schema,
                    workspace_count,
                },
            ) if transcript == text => Stage::Submitted {
                schema: *schema,
                workspace_count: *workspace_count,
            },
            (Stage::Done, Body::Cancel {}) if self.stay => Stage::Cancelling,
            (Stage::New | Stage::Done | Stage::Cancelling, _) => {
                return Err(ProtocolError::InvalidTransition)
            }
            (_, Body::Cancel {}) => Stage::Cancelling,
            _ => return Err(ProtocolError::InvalidTransition),
        };
        Ok(())
    }

    /// While cancelling, ignore late progress at the caller. Only Cancelled
    /// acknowledges that the helper has released all resources.
    pub fn on_helper(&mut self, message: &Message) -> Result<(), ProtocolError> {
        self.check(message)?;
        // The answer can cross the request to mute.
        if self.muting
            && message.body == (Body::Muted {})
            && matches!(
                self.stage,
                Stage::Transcribed(_) | Stage::Submitted { .. } | Stage::Done
            )
        {
            self.muting = false;
            return Ok(());
        }
        self.stage = match (&self.stage, &message.body) {
            (Stage::Starting, Body::Ready {}) => Stage::Ready,
            (Stage::Listening(start), Body::Live {}) => Stage::Live(*start),
            // Live and a partial may cross Stop in flight. A partial cannot authorize a
            // submission or replace the final transcript.
            (Stage::Stopping, Body::Live {}) => return Ok(()),
            (Stage::Live(_) | Stage::Stopping, Body::Level { .. }) => return Ok(()),
            (Stage::Live(_) | Stage::Stopping, Body::Partial { revision, .. })
                if *revision > self.revision =>
            {
                self.revision = *revision;
                return Ok(());
            }
            (Stage::Live(_) | Stage::Stopping | Stage::Closed, Body::Piece { .. })
                if self.local =>
            {
                return Ok(());
            }
            (Stage::Live(_), Body::Attending { .. } | Body::Overheard { .. }) if self.stay => {
                return Ok(())
            }
            (Stage::Live(_), Body::Transcript { text, .. }) if self.stay => {
                Stage::Transcribed(text.clone())
            }
            (Stage::Submitted { .. }, Body::Screen { .. }) => return Ok(()),
            (Stage::Submitted { .. }, Body::Superseded {}) if self.stay => Stage::Done,
            (
                Stage::Live(_),
                Body::MicrophoneError {
                    reason: MicrophoneProblem::Silence,
                    ..
                },
            ) if self.stay => Stage::Done,
            (Stage::Closed, Body::Transcript { .. }) if self.local => Stage::Done,
            (Stage::Stopping, Body::Closed {}) => Stage::Closed,
            (Stage::Closed, Body::Silent {}) => Stage::Done,
            (Stage::Closed, Body::Transcript { text, .. }) => Stage::Transcribed(text.clone()),
            (
                Stage::Submitted {
                    workspace_count,
                    schema,
                },
                Body::Text { .. },
            ) if *schema != Schema::Settled => {
                // A stream that started as plain text cannot end in an action.
                Stage::Submitted {
                    schema: Schema::ReplyOnly,
                    workspace_count: *workspace_count,
                }
            }
            (
                Stage::Submitted {
                    schema,
                    workspace_count,
                },
                Body::Result(tool) | Body::LocalResult(tool),
            ) => {
                if *schema == Schema::ReplyOnly && !matches!(tool, Tool::Reply { .. }) {
                    return Err(ProtocolError::InvalidTool);
                }
                if *schema == Schema::Settled && *tool != (Tool::Unavailable {}) {
                    return Err(ProtocolError::InvalidTool);
                }
                if *schema == Schema::ResolveName
                    && !matches!(
                        tool,
                        Tool::OpenApp { .. }
                            | Tool::FocusWindow { .. }
                            | Tool::Unavailable {}
                            | Tool::Reply { .. }
                    )
                {
                    return Err(ProtocolError::InvalidTool);
                }
                tool.validate(*workspace_count)?;
                Stage::Done
            }
            (Stage::Cancelling, Body::Cancelled {}) => {
                self.muting = false;
                Stage::Done
            }
            (Stage::New | Stage::Cancelling | Stage::Done | Stage::Quit, _) => {
                return Err(ProtocolError::InvalidTransition)
            }
            (
                Stage::Listening(_) | Stage::Live(_) | Stage::Stopping,
                Body::MicrophoneError {
                    reason: MicrophoneProblem::Lost,
                    ..
                },
            )
            | (
                Stage::Listening(_),
                Body::MicrophoneError {
                    reason: MicrophoneProblem::Missing | MicrophoneProblem::NoData,
                    ..
                },
            )
            | (
                Stage::Closed,
                Body::MicrophoneError {
                    reason: MicrophoneProblem::Silence,
                    ..
                },
            ) => Stage::Done,
            (_, Body::Error { .. }) => Stage::Done,
            _ => return Err(ProtocolError::InvalidTransition),
        };
        Ok(())
    }
}
