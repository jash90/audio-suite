//! Opus for the audio bridge: the vendored libopus 1.5.2 behind a small,
//! safe API configured exactly like the Swift `OpusEncoderBox` /
//! `OpusDecoderBox` (48 kHz stereo, `RESTRICTED_LOWDELAY`, hard CBR,
//! complexity 10, music, full band, 5 ms frames).
//!
//! Realtime: all memory is allocated in `new`; `encode` / `decode` write into
//! caller or preallocated buffers and libopus uses only stack scratch.
//! Neither type is `Sync`: each is owned by one thread (sender drain queue,
//! receiver decode path).

mod ffi;
mod voice;

pub use voice::{VoiceDecoder, VOICE_FRAME_SAMPLES};

use std::fmt;
use std::ptr::NonNull;

/// Sample rate of every stream.
pub const SAMPLE_RATE: i32 = 48_000;
/// Interleaved channels.
pub const CHANNELS: i32 = 2;
/// Samples per channel in one 5 ms frame.
pub const FRAME_SAMPLES: usize = 240;
/// The largest packet libopus produces for one frame.
pub const MAX_PACKET_BYTES: usize = 1275;
/// Encoder complexity used by the Swift sender.
pub const COMPLEXITY: i32 = 10;

/// A libopus status code below zero.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpusError(pub i32);

impl fmt::Display for OpusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self.0 {
            ffi::OPUS_BAD_ARG => "bad argument",
            ffi::OPUS_BUFFER_TOO_SMALL => "buffer too small",
            ffi::OPUS_INTERNAL_ERROR => "internal error",
            ffi::OPUS_INVALID_PACKET => "invalid packet",
            ffi::OPUS_UNIMPLEMENTED => "unimplemented",
            ffi::OPUS_INVALID_STATE => "invalid state",
            ffi::OPUS_ALLOC_FAIL => "allocation failed",
            _ => "unknown error",
        };
        write!(f, "opus error {} ({text})", self.0)
    }
}

impl std::error::Error for OpusError {}

fn check(status: i32) -> Result<i32, OpusError> {
    if status < 0 {
        Err(OpusError(status))
    } else {
        Ok(status)
    }
}

/// The libopus version string, e.g. `"libopus 1.5.2"`.
pub fn version() -> &'static str {
    // SAFETY: opus_get_version_string returns a static NUL-terminated string.
    unsafe { std::ffi::CStr::from_ptr(ffi::opus_get_version_string()) }.to_str().unwrap_or("libopus ?")
}

/// The sender's encoder. Every 5 ms frame at `bitrate` encodes to exactly
/// `bitrate / 1600` bytes (hard CBR).
pub struct Encoder {
    raw: NonNull<ffi::OpusEncoder>,
    packet: Box<[u8; MAX_PACKET_BYTES]>,
    bitrate: i32,
}

// SAFETY: the encoder state is plain heap memory with no thread affinity;
// moving it between threads is fine, sharing it is not (no Sync).
unsafe impl Send for Encoder {}

impl Encoder {
    /// An encoder at `bitrate` bits/s with the Swift settings.
    pub fn new(bitrate: i32) -> Result<Self, OpusError> {
        Self::with_complexity(bitrate, COMPLEXITY)
    }

    pub fn with_complexity(bitrate: i32, complexity: i32) -> Result<Self, OpusError> {
        let mut error = ffi::OPUS_OK;
        // SAFETY: valid arguments; `error` outlives the call.
        let raw = unsafe {
            ffi::opus_encoder_create(SAMPLE_RATE, CHANNELS, ffi::OPUS_APPLICATION_RESTRICTED_LOWDELAY, &mut error)
        };
        check(error)?;
        let raw = NonNull::new(raw).ok_or(OpusError(ffi::OPUS_ALLOC_FAIL))?;
        let encoder = Encoder { raw, packet: Box::new([0; MAX_PACKET_BYTES]), bitrate };
        for (request, value) in [
            (ffi::OPUS_SET_VBR_REQUEST, 0),
            (ffi::OPUS_SET_BITRATE_REQUEST, bitrate),
            (ffi::OPUS_SET_COMPLEXITY_REQUEST, complexity),
            (ffi::OPUS_SET_SIGNAL_REQUEST, ffi::OPUS_SIGNAL_MUSIC),
            (ffi::OPUS_SET_BANDWIDTH_REQUEST, ffi::OPUS_BANDWIDTH_FULLBAND),
        ] {
            encoder.set(request, value)?;
        }
        Ok(encoder)
    }

    fn set(&self, request: i32, value: i32) -> Result<(), OpusError> {
        // SAFETY: SET requests take one opus_int32 vararg.
        check(unsafe { ffi::opus_encoder_ctl(self.raw.as_ptr(), request, value) }).map(|_| ())
    }

    pub fn bitrate(&self) -> i32 {
        self.bitrate
    }

    /// Changes the bitrate without resetting the encoder state.
    pub fn set_bitrate(&mut self, bitrate: i32) -> Result<(), OpusError> {
        self.set(ffi::OPUS_SET_BITRATE_REQUEST, bitrate)?;
        self.bitrate = bitrate;
        Ok(())
    }

    /// Clears the encoder history (after a discontinuity).
    pub fn reset(&mut self) {
        // SAFETY: OPUS_RESET_STATE takes no argument.
        unsafe { ffi::opus_encoder_ctl(self.raw.as_ptr(), ffi::OPUS_RESET_STATE) };
    }

    /// Look-ahead in samples per channel (120 = 2.5 ms for RESTRICTED_LOWDELAY).
    pub fn lookahead(&self) -> i32 {
        let mut value: i32 = 0;
        // SAFETY: GET requests take one opus_int32* vararg that outlives the call.
        unsafe { ffi::opus_encoder_ctl(self.raw.as_ptr(), ffi::OPUS_GET_LOOKAHEAD_REQUEST, &mut value as *mut i32) };
        value
    }

    /// Encodes one 5 ms frame of interleaved stereo (`2 × 240` floats).
    pub fn encode(&mut self, pcm: &[f32]) -> Result<&[u8], OpusError> {
        self.encode_frames(pcm, FRAME_SAMPLES)
    }

    /// Encodes `frames` samples per channel (120, 240, 480, 960 …).
    pub fn encode_frames(&mut self, pcm: &[f32], frames: usize) -> Result<&[u8], OpusError> {
        if pcm.len() < frames * CHANNELS as usize {
            return Err(OpusError(ffi::OPUS_BAD_ARG));
        }
        // SAFETY: `pcm` holds `frames` interleaved stereo samples; the packet
        // buffer holds MAX_PACKET_BYTES.
        let count = check(unsafe {
            ffi::opus_encode_float(
                self.raw.as_ptr(),
                pcm.as_ptr(),
                frames as i32,
                self.packet.as_mut_ptr(),
                MAX_PACKET_BYTES as i32,
            )
        })?;
        Ok(&self.packet[..count as usize])
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_encoder_create, destroyed once.
        unsafe { ffi::opus_encoder_destroy(self.raw.as_ptr()) }
    }
}

/// The receiver's decoder.
pub struct Decoder {
    raw: NonNull<ffi::OpusDecoder>,
}

// SAFETY: as for Encoder.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self, OpusError> {
        let mut error = ffi::OPUS_OK;
        // SAFETY: valid arguments; `error` outlives the call.
        let raw = unsafe { ffi::opus_decoder_create(SAMPLE_RATE, CHANNELS, &mut error) };
        check(error)?;
        Ok(Decoder { raw: NonNull::new(raw).ok_or(OpusError(ffi::OPUS_ALLOC_FAIL))? })
    }

    /// Decodes one packet into `out` (interleaved stereo, at most 240 frames
    /// like the Swift decoder). Returns decoded samples per channel.
    pub fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize, OpusError> {
        self.decode_max(packet, out, FRAME_SAMPLES)
    }

    /// Decodes one packet of up to `max_frames` samples per channel.
    pub fn decode_max(&mut self, packet: &[u8], out: &mut [f32], max_frames: usize) -> Result<usize, OpusError> {
        let max_frames = max_frames.min(out.len() / CHANNELS as usize);
        // SAFETY: `out` holds at least `max_frames` stereo samples.
        let n = check(unsafe {
            ffi::opus_decode_float(
                self.raw.as_ptr(),
                packet.as_ptr(),
                packet.len() as i32,
                out.as_mut_ptr(),
                max_frames as i32,
                0,
            )
        })?;
        Ok(n as usize)
    }

    /// Packet-loss concealment for one missing 5 ms frame.
    pub fn conceal(&mut self, out: &mut [f32]) -> Result<usize, OpusError> {
        let frames = FRAME_SAMPLES.min(out.len() / CHANNELS as usize);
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

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by opus_decoder_create, destroyed once.
        unsafe { ffi::opus_decoder_destroy(self.raw.as_ptr()) }
    }
}
