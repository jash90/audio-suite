//! Shared audio format constants (Swift `AudioFormat`).

/// Shared audio format constants of the bridge pipeline.
pub struct AudioFormat;

impl AudioFormat {
    pub const SAMPLE_RATE: f64 = 48_000.0;
    pub const CHANNEL_COUNT: usize = 2;
    /// Duration of one audio frame (one jitter-buffer slot). 5 ms keeps a
    /// PCM16 stereo frame at 960 bytes, below `MAX_DATAGRAM_BYTES`.
    pub const FRAME_DURATION_MS: usize = 5;
    /// `FRAME_DURATION_MS` in seconds.
    pub const FRAME_DURATION: f64 = Self::FRAME_DURATION_MS as f64 / 1000.0;
    /// Samples per channel in one frame (240 at 5 ms).
    pub const SAMPLES_PER_FRAME: usize = 48_000 * Self::FRAME_DURATION_MS / 1000;
    /// Payload bytes of one PCM16 interleaved frame (960 at 5 ms).
    pub const PCM16_FRAME_BYTES: usize = Self::SAMPLES_PER_FRAME * Self::CHANNEL_COUNT * 2;
    /// Upper bound for one UDP payload, so datagrams are never fragmented.
    pub const MAX_DATAGRAM_BYTES: usize = 1200;

    /// Whole frames covering `milliseconds` (rounded up, at least 1).
    pub fn frames(milliseconds: f64) -> usize {
        let frames = (milliseconds / Self::FRAME_DURATION_MS as f64 - 1e-9).ceil();
        (frames as i64).max(1) as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // AudioFormatTests.swift
    #[test]
    fn derived_constants() {
        assert_eq!(AudioFormat::SAMPLES_PER_FRAME, 240);
        assert_eq!(AudioFormat::PCM16_FRAME_BYTES, 960);
    }

    // A full PCM frame plus header and one entry fits in one datagram.
    const _: () = assert!(AudioFormat::PCM16_FRAME_BYTES + 24 + 3 <= AudioFormat::MAX_DATAGRAM_BYTES);

    #[test]
    fn frames_round_up() {
        assert_eq!(AudioFormat::frames(5.0), 1);
        assert_eq!(AudioFormat::frames(5.1), 2);
        assert_eq!(AudioFormat::frames(40.0), 8);
        assert_eq!(AudioFormat::frames(0.0), 1);
        assert_eq!(AudioFormat::frames(160.0), 32);
    }
}
