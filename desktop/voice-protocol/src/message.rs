use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    object::object, tool::validate_text, ProtocolError, Tool, VoiceConfig, MAX_TEXT_BYTES,
    MAX_TRANSCRIPT_BYTES, VERSION,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Schema {
    Phase1,
    /// Core found no exact local match. Ask the provider for the spoken name.
    ResolveName,
    ReplyOnly,
    /// Core knows the answer already. The helper only ends the turn.
    Settled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MicrophoneProblem {
    Missing,
    NoData,
    Lost,
    Silence,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ErrorCode {
    InvalidConfig,
    SpeechPackUnavailable,
    MicrophoneUnavailable,
    MicrophoneRenamed,
    DeviceLost,
    NoAudioData,
    AudioOverflow,
    TranscriptionFailed,
    /// Nothing answers at the address of the model server.
    ModelUnavailable,
    /// The server answers, but the model does not work.
    ModelFailed,
    /// The automatic choice has models, but no room for one.
    NoRoom,
    NoLocalModel,
    ToolsUnsupported,
    Timeout,
    MalformedOutput,
    TruncatedOutput,
    EmptyOutput,
    Authentication,
    SignInExpired,
    PlanUnavailable,
    PermissionDenied,
    Offline,
    Keyring,
    AccountBusy,
    ChatgptUnavailable,
    /// Claude needs a key and none is saved.
    KeyMissing,
    NoCredit,
    ClaudeUnavailable,
    /// Claude refused to answer this.
    Declined,
    Quota,
    Internal,
}

impl ErrorCode {
    /// What the user reads when Claude was asked, on a card or on the screen.
    pub fn claude(self) -> Option<&'static str> {
        Some(match self {
            Self::KeyMissing => "Claude has no API key yet. Add one in Settings > Voice and doodle.",
            Self::Authentication => "Anthropic refused the API key. Check it in Settings > Voice and doodle.",
            Self::NoCredit => "Your Anthropic account has no credit left or reached its monthly limit.",
            Self::Quota => "Too many requests for your Anthropic account. Try again in a minute.",
            Self::PermissionDenied => "Anthropic refused this request. Check the access and spend limit of your key in the Claude Console.",
            Self::ModelUnavailable => "Anthropic no longer offers this model for your key. Choose another in Settings > Voice and doodle.",
            Self::Offline => "Can't reach Anthropic. Check your internet connection.",
            Self::Timeout => "Claude took too long to reply. Try again.",
            Self::Declined => "Claude declined this request. Try asking another way.",
            Self::ClaudeUnavailable => "Claude is unavailable. Try again later.",
            _ => return None,
        })
    }
}

/// Which speech may become the next request of a conversation. The helper
/// falls back to `Named` after the given seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Attention {
    Named {},
    /// `context` means that "the other one" can refer to an earlier answer.
    /// With `talk` the conversation goes on and any clear sentence counts.
    Follow {
        seconds: u8,
        choices: u8,
        context: bool,
        talk: bool,
    },
    Open {
        seconds: u8,
    },
}

/// How many earlier questions can come with a request.
pub const MAX_EARLIER: usize = 4;
pub const MAX_EARLIER_BYTES: usize = 1024;

/// The longest time that speech without the name can count as a request.
pub const MAX_ATTENTION: u8 = 30;

impl Attention {
    fn is_valid(self) -> bool {
        match self {
            Self::Named {} => true,
            Self::Follow { seconds, .. } | Self::Open { seconds } => seconds <= MAX_ATTENTION,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Attending {
    /// The microphone is on. Nobody talks to Workspace.
    #[default]
    Waiting,
    /// The current or next sentence is a request.
    Request,
    /// A follow-up question came without the name.
    NeedsName,
}

/// Both times use CLOCK_MONOTONIC in nanoseconds.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "body",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Body {
    Begin {
        config: VoiceConfig,
        /// Keep the microphone open after this request and find the end of
        /// each sentence without a key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stay: Option<Attention>,
    },
    /// On-device recognition only. The final transcript ends the turn.
    BeginLocal {
        config: VoiceConfig,
    },
    Listen {
        start_ns: u64,
    },
    Stop {
        release_ns: u64,
    },
    /// A question and its answer from before, oldest first. Core sends these
    /// right before `Submit`.
    Earlier {
        request: String,
        answer: String,
    },
    /// Something the user asked Voice to remember and that fits this request.
    /// Core sends these before `Submit` too.
    Fact {
        text: String,
    },
    Submit {
        transcript: String,
        schema: Schema,
        workspace_count: u32,
    },
    /// The user turned to Workspace during a conversation, so the next
    /// sentence needs no name.
    Attend {
        seconds: u8,
    },
    /// The held key was only tapped. The recording goes on as a conversation,
    /// with everything it already has.
    Keep {
        seconds: u8,
    },
    /// Close the microphone of a conversation, but finish the request that is
    /// being answered.
    Mute {},
    /// Always closes the microphone, also in a conversation.
    Cancel {},
    Quit {},
    Ready {},
    Live {},
    /// Smoothed microphone level. Zero is silence and 255 is full scale.
    Level {
        value: u8,
    },
    Partial {
        revision: u32,
        text: String,
    },
    /// Finished words of a local recording that goes on. The next `Partial` and
    /// the final `Transcript` only have what was said after them.
    Piece {
        text: String,
    },
    Attending {
        state: Attending,
    },
    /// Words in a conversation that are no request so far, or will never be
    /// one. Core only draws them. Nothing may save, log or answer them.
    Overheard {
        text: String,
    },
    /// The microphone is closed. Any answer still follows.
    Muted {},
    /// The user asked for something else before the answer was ready.
    Superseded {},
    Closed {},
    Silent {},
    Transcript {
        text: String,
        /// Only in a conversation. When the sentence began, if a key, a click
        /// or the name shows that the user talked to Workspace. None for the
        /// few words that pass without that, because anybody can say them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        asked_ns: Option<u64>,
        /// Counts only because the user wants every sentence answered. It is
        /// no proof that the user said it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        anyone: bool,
    },
    /// The model for the screen takes this request. `alone` if the model that
    /// answers has not seen it.
    Screen {
        alone: bool,
    },
    /// Complete replacement preview for a read-only answer.
    Text {
        text: String,
    },
    Result(Tool),
    LocalResult(Tool),
    Cancelled {},
    MicrophoneError {
        reason: MicrophoneProblem,
        device: String,
    },
    Error {
        code: ErrorCode,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub turn: u64,
    pub body: Body,
}

impl Message {
    pub(crate) fn from_json(json: &str) -> Result<Self, ProtocolError> {
        let mut map = object(json).map_err(|_| ProtocolError::InvalidJson)?;
        if map.remove("version").and_then(|v| v.as_u64()) != Some(VERSION.into()) {
            return Err(ProtocolError::WrongVersion);
        }
        let turn = map
            .remove("turn")
            .and_then(|v| v.as_u64())
            .ok_or(ProtocolError::InvalidJson)?;
        let body =
            serde_json::from_value(Value::Object(map)).map_err(|_| ProtocolError::InvalidJson)?;
        let message = Self { turn, body };
        message.validate()?;
        Ok(message)
    }

    /// Check context-free limits. Turn checks the actual workspace count.
    pub fn validate(&self) -> Result<(), ProtocolError> {
        match &self.body {
            Body::Begin { config, .. } | Body::BeginLocal { config }
                if !config.enabled || !config.is_valid() =>
            {
                Err(ProtocolError::InvalidConfig)
            }
            Body::Begin {
                stay: Some(stay), ..
            } if !stay.is_valid() => Err(ProtocolError::InvalidConfig),
            Body::Attend { seconds } | Body::Keep { seconds } if *seconds > MAX_ATTENTION => {
                Err(ProtocolError::InvalidConfig)
            }
            Body::Submit {
                transcript: text, ..
            }
            | Body::Transcript { text, .. }
            | Body::Piece { text } => {
                if text.trim().is_empty() {
                    return Err(ProtocolError::InvalidText);
                }
                validate_text(text, MAX_TRANSCRIPT_BYTES)
            }
            Body::Earlier { request, answer } => {
                if request.trim().is_empty() || answer.trim().is_empty() {
                    return Err(ProtocolError::InvalidText);
                }
                validate_text(request, MAX_EARLIER_BYTES)?;
                validate_text(answer, MAX_EARLIER_BYTES)
            }
            Body::Fact { text } => {
                if text.trim().is_empty() {
                    return Err(ProtocolError::InvalidText);
                }
                validate_text(text, crate::memory::MAX_FACT_BYTES)
            }
            Body::MicrophoneError { device, .. } if !crate::valid_device_text(device, 128) => {
                Err(ProtocolError::InvalidText)
            }
            // An empty replacement retracts a previous hypothesis.
            Body::Partial { text, .. } | Body::Overheard { text } => {
                validate_text(text, MAX_TRANSCRIPT_BYTES)
            }
            Body::Text { text } => validate_text(text, MAX_TEXT_BYTES),
            Body::Result(tool) | Body::LocalResult(tool) => tool.validate(u32::MAX),
            _ => Ok(()),
        }
    }
}

impl Serialize for Message {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Envelope<'a> {
            version: u8,
            turn: u64,
            #[serde(flatten)]
            body: &'a Body,
        }
        Envelope {
            version: VERSION,
            turn: self.turn,
            body: &self.body,
        }
        .serialize(serializer)
    }
}
