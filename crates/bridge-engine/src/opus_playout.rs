//! `bridge_opus::Decoder` as the playout reader's [`PlayoutDecoder`].
//!
//! A newtype because neither the trait (bridge-core) nor the decoder
//! (bridge-opus) is local to either of those crates; this is where both meet.

use bridge_core::PlayoutDecoder;
use bridge_opus::{Decoder, OpusError};

/// The receiver's stereo 48 kHz Opus decoder for `PcmFrameReader`. Decoding
/// and concealment call libopus directly: no allocation, no locks.
pub struct OpusPlayoutDecoder(Decoder);

impl OpusPlayoutDecoder {
    pub fn new() -> Result<Self, OpusError> {
        Decoder::new().map(Self)
    }

    /// A boxed decoder for `PcmFrameReader::new` (`None` when libopus fails to
    /// create one; Opus frames are then concealed).
    pub fn boxed() -> Option<Box<dyn PlayoutDecoder>> {
        Self::new().ok().map(|decoder| Box::new(decoder) as Box<dyn PlayoutDecoder>)
    }
}

impl PlayoutDecoder for OpusPlayoutDecoder {
    fn decode(&mut self, packet: &[u8], out: &mut [f32], max_frames: usize) -> usize {
        self.0.decode_max(packet, out, max_frames).unwrap_or(0)
    }

    fn conceal(&mut self, out: &mut [f32]) -> usize {
        self.0.conceal(out).unwrap_or(0)
    }

    fn reset(&mut self) {
        self.0.reset();
    }
}
