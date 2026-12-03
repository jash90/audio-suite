//! The phone microphone's decoder on the Mac (Swift `VoiceOpusDecoder`):
//! 48 kHz mono, 10 ms frames (480 samples).
//!
//! Realtime: allocated in `new`; `decode` and `conceal` write into the
//! caller's buffer, take no locks and never allocate, so both run on the
//! mic feeder's IO thread. Not `Sync`: that thread only.

use std::ptr::NonNull;

use crate::{check, ffi, OpusError, SAMPLE_RATE};

/// Samples in one 10 ms mono voice frame.
pub const VOICE_FRAME_SAMPLES: usize = 480;

/// libopus decoder for the mic stream (48 kHz mono).
pub struct VoiceDecoder {
    raw: NonNull<ffi::OpusDecoder>,
}

// SAFETY: as for `Decoder`: plain heap state, moved between threads, never
// shared.
unsafe impl Send for VoiceDecoder {}

impl VoiceDecoder {
    pub fn new() -> Result<Self, OpusError> {
        let mut error = ffi::OPUS_OK;
        // SAFETY: valid arguments; `error` outlives the call.
        let raw = unsafe { ffi::opus_decoder_create(SAMPLE_RATE, 1, &mut error) };
        check(error)?;
        Ok(Self { raw: NonNull::new(raw).ok_or(OpusError(ffi::OPUS_ALLOC_FAIL))? })
    }

    /// Decodes one packet into `out` (at most 480 mono samples). Returns the
    /// samples decoded.
    pub fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize, OpusError> {
        let frames = VOICE_FRAME_SAMPLES.min(out.len());
        // SAFETY: `out` holds at least `frames` samples.
        let n = check(unsafe {
            ffi::opus_decode_float(
                self.raw.as_ptr(),
                packet.as_ptr(),
                packet.len() as i32,
                out.as_mut_ptr(),
                frames as i32,
                0,
            )
        })?;
        Ok(n as usize)
    }

    /// Packet-loss concealment for one missing 10 ms frame.
    pub fn conceal(&mut self, out: &mut [f32]) -> Result<usize, OpusError> {
        let frames = VOICE_FRAME_SAMPLES.min(out.len());
        // SAFETY: a null packet asks libopus for PLC of `frames` samples.
        let n = check(unsafe {
            ffi::opus_decode_float(self.raw.as_ptr(), std::ptr::null(), 0, out.as_mut_ptr(), frames as i32, 0)
        })?;
        Ok(n as usize)
    }

    pub fn reset(&mut self) {
        // SAFETY: OPUS_RESET_STATE takes no argument.
        unsafe { ffi::opus_decoder_ctl(self.raw.as_ptr(), ffi::OPUS_RESET_STATE) };
    }
}

impl Drop for VoiceDecoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create, destroyed once.
        unsafe { ffi::opus_decoder_destroy(self.raw.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Encoder;

    /// A 10 ms stereo packet (any Opus stream decodes to mono) of a 440 Hz
    /// tone decodes to 480 samples that carry the tone; PLC fills a frame.
    #[test]
    fn decodes_ten_ms_frames_to_mono_and_conceals() {
        let mut encoder = Encoder::new(64_000).unwrap();
        let mut decoder = VoiceDecoder::new().unwrap();
        let mut out = [0f32; VOICE_FRAME_SAMPLES];
        let mut energy = 0.0f32;
        for frame in 0..20 {
            let pcm: Vec<f32> = (0..VOICE_FRAME_SAMPLES)
                .flat_map(|i| {
                    let t = (frame * VOICE_FRAME_SAMPLES + i) as f32 / SAMPLE_RATE as f32;
                    let v = 0.4 * (2.0 * std::f32::consts::PI * 440.0 * t).sin();
                    [v, v]
                })
                .collect();
            let packet = encoder.encode_frames(&pcm, VOICE_FRAME_SAMPLES).unwrap().to_vec();
            assert_eq!(decoder.decode(&packet, &mut out).unwrap(), VOICE_FRAME_SAMPLES);
            if frame >= 10 {
                energy += out.iter().map(|v| v * v).sum::<f32>();
            }
        }
        let rms = (energy / (10 * VOICE_FRAME_SAMPLES) as f32).sqrt();
        assert!(rms > 0.2 && rms < 0.4, "rms {rms}");
        assert_eq!(decoder.conceal(&mut out).unwrap(), VOICE_FRAME_SAMPLES);
        decoder.reset();
        // A buffer shorter than a frame is never overrun.
        let mut short = [0f32; 240];
        assert_eq!(decoder.conceal(&mut short).unwrap(), 240);
    }
}
