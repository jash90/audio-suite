//! Length-prefixed control frames (Swift `ControlFrameDecoder` and
//! `ControlMessage.frame()` in `ControlProtocol.swift`).
//!
//! ```text
//! offset  size  field
//!    0      4   payload length n (big-endian, 1...MAX_FRAME_BYTES)
//!    4      n   UTF-8 JSON envelope
//! ```

use crate::control::{ControlProtocol, ControlProtocolError};

/// One complete wire frame: the big-endian `u32` length prefix + `payload`.
///
/// Like Swift, an empty payload (the encoder failed) still produces a frame
/// with a zero length, which the peer treats as fatal.
pub fn encode_frame(payload: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(ControlProtocol::LENGTH_PREFIX_BYTES + payload.len());
    data.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    data.extend_from_slice(payload);
    data
}

/// Splits a TCP byte stream into frame payloads. One per connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ControlFrameDecoder {
    buffer: Vec<u8>,
}

impl ControlFrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends received bytes and returns every complete payload. Errors on a
    /// length that can never be valid (zero or above
    /// [`ControlProtocol::MAX_FRAME_BYTES`]); the connection must then be
    /// closed. As in Swift, payloads completed earlier in the same call are
    /// dropped with the error, and the buffer keeps the bad prefix (every
    /// later call fails the same way).
    pub fn append(&mut self, data: &[u8]) -> Result<Vec<Vec<u8>>, ControlProtocolError> {
        self.buffer.extend_from_slice(data);
        let mut frames = Vec::new();
        let mut consumed = 0;
        let prefix = ControlProtocol::LENGTH_PREFIX_BYTES;
        while self.buffer.len() - consumed >= prefix {
            let header = &self.buffer[consumed..consumed + prefix];
            let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
            if length == 0 {
                self.buffer.drain(..consumed);
                return Err(ControlProtocolError::EmptyFrame);
            }
            if length > ControlProtocol::MAX_FRAME_BYTES {
                self.buffer.drain(..consumed);
                return Err(ControlProtocolError::FrameTooLarge(length));
            }
            let total = prefix + length;
            if self.buffer.len() - consumed < total {
                break;
            }
            frames.push(self.buffer[consumed + prefix..consumed + total].to_vec());
            consumed += total;
        }
        self.buffer.drain(..consumed);
        Ok(frames)
    }

    /// Bytes waiting for the rest of their frame.
    pub fn pending_bytes(&self) -> usize {
        self.buffer.len()
    }
}
