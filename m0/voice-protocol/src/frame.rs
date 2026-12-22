use crate::{Message, ProtocolError, MAX_FRAME_BYTES};

/// Incremental decoder for one connection. Discard it on the first error.
#[derive(Default)]
pub struct Decoder {
    header: [u8; 4],
    filled: usize,
    payload: Vec<u8>,
}

impl Decoder {
    /// Consume at most one frame, leaving any subsequent bytes in input.
    /// None means the decoder needs another read.
    pub fn decode(&mut self, input: &mut &[u8]) -> Result<Option<Message>, ProtocolError> {
        if self.filled < self.header.len() {
            let tail = &mut self.header[self.filled..];
            let (bytes, rest) = input.split_at(input.len().min(tail.len()));
            tail[..bytes.len()].copy_from_slice(bytes);
            self.filled += bytes.len();
            *input = rest;
            if self.filled < self.header.len() {
                return Ok(None);
            }
        }
        let len = u32::from_be_bytes(self.header) as usize;
        if len == 0 {
            return Err(ProtocolError::EmptyFrame);
        }
        if len > MAX_FRAME_BYTES {
            return Err(ProtocolError::Oversize);
        }
        let remaining = len - self.payload.len();
        self.payload.reserve_exact(remaining);
        let (bytes, rest) = input.split_at(input.len().min(remaining));
        self.payload.extend_from_slice(bytes);
        *input = rest;
        if self.payload.len() < len {
            return Ok(None);
        }
        self.filled = 0;
        let payload = std::mem::take(&mut self.payload);
        let json = std::str::from_utf8(&payload).map_err(|_| ProtocolError::InvalidUtf8)?;
        Message::from_json(json).map(Some)
    }

    /// Check for a truncated frame at EOF.
    pub fn finish(self) -> Result<(), ProtocolError> {
        if self.filled == 0 {
            Ok(())
        } else {
            Err(ProtocolError::Truncated)
        }
    }
}

pub fn encode(message: &Message) -> Result<Vec<u8>, ProtocolError> {
    message.validate()?;
    let mut frame = vec![0; 4];
    serde_json::to_writer(&mut frame, message).map_err(|_| ProtocolError::InvalidJson)?;
    let len = frame.len() - 4;
    if len > MAX_FRAME_BYTES {
        return Err(ProtocolError::Oversize);
    }
    frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
    Ok(frame)
}
