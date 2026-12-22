//! Version 4 of the private connection between the Core and the voice helper.
//! Use one Decoder per connection and one Turn per request. Drop the connection
//! on a framing error. Neither errors nor diagnostics include peer text.
#![forbid(unsafe_code)]

pub mod address;
pub mod claim;
pub mod commands;
mod config;
mod forget;
mod frame;
mod german;
pub mod handover;
pub mod harmless;
pub mod live;
pub mod meaning;
pub mod memory;
mod message;
mod object;
pub mod recall;
pub mod refusal;
mod secret;
pub mod threads;
mod tool;
mod turn;
pub mod web;

pub use config::*;
pub use frame::{encode, Decoder};
pub use message::*;
pub use tool::*;
pub use turn::Turn;

pub const VERSION: u8 = 4;
pub const MODEL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(80);
pub const MICROPHONE_STARTUP: std::time::Duration = std::time::Duration::from_secs(5);
pub const MAX_FRAME_BYTES: usize = 16 * 1024;
pub const MAX_TRANSCRIPT_BYTES: usize = 2 * 1024;
pub const MAX_TEXT_BYTES: usize = 4096;
pub const MAX_PENDING: usize = 8;
/// The longest recording for a text field. Core asks the user long before.
pub const DICTATION: std::time::Duration = std::time::Duration::from_secs(3600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtocolError {
    EmptyFrame,
    Oversize,
    Truncated,
    InvalidUtf8,
    InvalidJson,
    WrongVersion,
    InvalidConfig,
    InvalidText,
    InvalidTool,
    WrongTurn,
    InvalidTransition,
}

impl std::fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for ProtocolError {}

#[cfg(test)]
mod tests;
