//! The sender's frame encoder: port of Swift `StreamFrameEncoder.swift`
//! (BridgeCore). Turns 5 ms frames of interleaved `f32` samples into
//! `AudioPacket`s in the selected `StreamEncoding`, switching live between
//! Opus bitrates, Opus frame durations and PCM16 from one frame to the next.
//!
//! 20 ms frames (the Internet profile): four 5 ms input frames are collected
//! and encoded as one Opus frame covering their four sequence slots (the
//! packet carries the first slot's sequence, sample time and flags). A second
//! encoder at `StreamEncoding::copy_bitrate` encodes the same 20 ms for the
//! redundant copies (`AudioPacket::copy_payload`). A group cut short (a
//! switch to 5 ms frames or PCM, a discontinuity) is sent first as 5 ms Opus
//! frames, so the sequence stays continuous and in order.
//!
//! Switching rules (the receiver mirrors them, see `PcmFrameReader`):
//! - a bitrate or frame-duration change stays in the same Opus stream (no
//!   reset: every Opus packet carries its own frame size);
//! - the first Opus frame after PCM, and the first frame of a run
//!   (`DISCONTINUITY`), start a fresh Opus stream (encoder reset);
//! - should libopus fail, the frame goes out as PCM16 instead.
//!
//! No allocation per frame apart from the packets' payload `Vec`s (the
//! network send needs them anyway). Not thread-safe: owned by the sender
//! thread. Output is byte-identical to Swift for the same input on arm64
//! macOS (`tests/sender_golden.rs`).

use bridge_core::{AudioCodec, AudioFormat, AudioPacket, AudioPacketFlags};
use bridge_opus::Encoder;
use bridge_proto::quality::{StreamEncoding, StreamQuality};

/// Interleaved samples per 5 ms frame (240 × 2).
pub const FRAME_SAMPLE_COUNT: usize = AudioFormat::SAMPLES_PER_FRAME * AudioFormat::CHANNEL_COUNT;
/// Most 5 ms slots one Opus frame covers (`OpusSettings.maxFrameSlots`).
const MAX_FRAME_SLOTS: usize = 4;

pub struct StreamFrameEncoder {
    scaled: Vec<f32>,
    /// The 5 ms frames of the 20 ms group being collected.
    group: Vec<f32>,
    opus: Option<Encoder>,
    /// The low-rate encoder for the redundant copies.
    copy_opus: Option<Encoder>,
    /// The previous frame was Opus from the current encoder state.
    opus_stream_open: bool,
    /// The copy encoder continues the current run's 20 ms frames.
    copy_stream_open: bool,
    group_frames: usize,
    group_sequence: u32,
    group_sample_time: u64,
    group_flags: AudioPacketFlags,
    group_encoding: StreamEncoding,
}

impl Default for StreamFrameEncoder {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamFrameEncoder {
    pub fn new() -> Self {
        Self {
            scaled: vec![0.0; FRAME_SAMPLE_COUNT],
            group: vec![0.0; FRAME_SAMPLE_COUNT * MAX_FRAME_SLOTS],
            opus: Encoder::new(StreamQuality::default().opus_bitrate().unwrap_or(192_000) as i32).ok(),
            copy_opus: Encoder::new(StreamEncoding::WAN_COPY_BITRATE as i32).ok(),
            opus_stream_open: false,
            copy_stream_open: false,
            group_frames: 0,
            group_sequence: 0,
            group_sample_time: 0,
            group_flags: AudioPacketFlags::NONE,
            group_encoding: StreamEncoding::lan(StreamQuality::default()),
        }
    }

    /// Whether libopus is available (false only if it failed to create an
    /// encoder; Opus qualities then fall back to PCM16).
    pub fn opus_available(&self) -> bool {
        self.opus.is_some()
    }

    /// 5 ms frames collected for an incomplete 20 ms group.
    pub fn pending_frames(&self) -> usize {
        self.group_frames
    }

    /// Starts a new run: the next Opus frame opens a fresh stream; a group
    /// still being collected is dropped (it belongs to the previous run).
    pub fn reset(&mut self) {
        self.opus_stream_open = false;
        self.copy_stream_open = false;
        self.group_frames = 0;
    }

    /// Feeds one 5 ms frame: `samples` holds [`FRAME_SAMPLE_COUNT`]
    /// interleaved samples, scaled by `gain` and clipped to -1...1 first.
    /// Hands every finished packet to `emit`, in sequence order: none while
    /// a 20 ms group is filling, one per completed group or 5 ms frame, plus
    /// the 5 ms frames of a group cut short.
    #[allow(clippy::too_many_arguments)]
    pub fn encode(
        &mut self,
        samples: &[f32],
        gain: f32,
        encoding: StreamEncoding,
        flags: AudioPacketFlags,
        sequence: u32,
        sample_time: u64,
        emit: &mut dyn FnMut(AudioPacket),
    ) {
        for (scaled, &sample) in self.scaled.iter_mut().zip(&samples[..FRAME_SAMPLE_COUNT]) {
            // Swift `min(1, max(-1, x))`.
            *scaled = (sample * gain).clamp(-1.0, 1.0);
        }
        let grouped = encoding.frame_slots > 1 && encoding.quality.opus_bitrate().is_some() && self.opus.is_some();
        if self.group_frames > 0
            && (!grouped
                || encoding.frame_slots != self.group_encoding.frame_slots
                || flags.contains(AudioPacketFlags::DISCONTINUITY))
        {
            self.flush_group(emit);
        }
        if !grouped {
            self.copy_stream_open = false;
            let packet = Self::encode_single(
                &mut self.opus,
                &mut self.opus_stream_open,
                &self.scaled,
                encoding.quality,
                flags,
                sequence,
                sample_time,
            );
            emit(packet);
            return;
        }
        if self.group_frames == 0 {
            self.group_sequence = sequence;
            self.group_sample_time = sample_time;
            self.group_flags = flags;
        }
        // The latest pick wins for the whole group (bitrate changes apply
        // from the next packet either way).
        self.group_encoding = encoding;
        let at = self.group_frames * FRAME_SAMPLE_COUNT;
        self.group[at..at + FRAME_SAMPLE_COUNT].copy_from_slice(&self.scaled);
        self.group_frames += 1;
        if self.group_frames != encoding.frame_slots {
            return;
        }
        if let Some(packet) = self.encode_group() {
            self.group_frames = 0;
            emit(packet);
        } else {
            self.flush_group(emit);
        }
    }

    /// The collected group as one Opus frame (`None` if libopus failed).
    fn encode_group(&mut self) -> Option<AudioPacket> {
        let bitrate = self.group_encoding.quality.opus_bitrate()?;
        let restart = !self.opus_stream_open || self.group_flags.contains(AudioPacketFlags::DISCONTINUITY);
        let frames = self.group_frames * AudioFormat::SAMPLES_PER_FRAME;
        let pcm = &self.group[..frames * AudioFormat::CHANNEL_COUNT];
        let opus = self.opus.as_mut()?;
        if restart {
            opus.reset();
        }
        let payload = match opus.set_bitrate(bitrate as i32).and_then(|_| opus.encode_frames(pcm, frames)) {
            Ok(packet) => packet.to_vec(),
            Err(_) => {
                self.opus_stream_open = false;
                return None;
            }
        };
        self.opus_stream_open = true;
        let mut copy_payload = None;
        if let (Some(copy_bitrate), Some(copy_opus)) = (self.group_encoding.copy_bitrate, self.copy_opus.as_mut()) {
            if restart || !self.copy_stream_open {
                copy_opus.reset();
            }
            match copy_opus.set_bitrate(copy_bitrate as i32).and_then(|_| copy_opus.encode_frames(pcm, frames)) {
                Ok(copy) => {
                    copy_payload = Some(copy.to_vec());
                    self.copy_stream_open = true;
                }
                Err(_) => self.copy_stream_open = false,
            }
        }
        Some(AudioPacket {
            codec: AudioCodec::Opus,
            flags: self.group_flags,
            sequence: self.group_sequence,
            sample_time: self.group_sample_time,
            payload,
            is_redundant: false,
            frame_slots: self.group_frames,
            copy_payload,
            is_low_rate_copy: false,
        })
    }

    /// Sends the collected frames as 5 ms frames (a group cut short, or a
    /// failed 20 ms encode).
    fn flush_group(&mut self, emit: &mut dyn FnMut(AudioPacket)) {
        let count = self.group_frames;
        self.group_frames = 0;
        self.copy_stream_open = false;
        let quality = self.group_encoding.quality;
        for index in 0..count {
            let frame = &self.group[index * FRAME_SAMPLE_COUNT..(index + 1) * FRAME_SAMPLE_COUNT];
            let packet = Self::encode_single(
                &mut self.opus,
                &mut self.opus_stream_open,
                frame,
                quality,
                if index == 0 { self.group_flags } else { AudioPacketFlags::NONE },
                self.group_sequence.wrapping_add(index as u32),
                self.group_sample_time.wrapping_add((index * AudioFormat::SAMPLES_PER_FRAME) as u64),
            );
            emit(packet);
        }
    }

    /// One 5 ms frame of already-scaled samples, Opus or PCM16.
    fn encode_single(
        opus: &mut Option<Encoder>,
        opus_stream_open: &mut bool,
        frame: &[f32],
        quality: StreamQuality,
        flags: AudioPacketFlags,
        sequence: u32,
        sample_time: u64,
    ) -> AudioPacket {
        if let (Some(bitrate), Some(opus)) = (quality.opus_bitrate(), opus.as_mut()) {
            if !*opus_stream_open || flags.contains(AudioPacketFlags::DISCONTINUITY) {
                opus.reset();
            }
            if let Ok(packet) = opus.set_bitrate(bitrate as i32).and_then(|_| opus.encode(frame)) {
                let payload = packet.to_vec();
                *opus_stream_open = true;
                return AudioPacket {
                    codec: AudioCodec::Opus,
                    flags,
                    sequence,
                    sample_time,
                    payload,
                    is_redundant: false,
                    frame_slots: 1,
                    copy_payload: None,
                    is_low_rate_copy: false,
                };
            }
        }
        *opus_stream_open = false;
        let mut payload = Vec::with_capacity(FRAME_SAMPLE_COUNT * 2);
        for &sample in frame {
            // Swift `Int16(x * 32767)`: truncation toward zero.
            payload.extend_from_slice(&((sample * 32767.0) as i16).to_le_bytes());
        }
        AudioPacket {
            codec: AudioCodec::Pcm16,
            flags,
            sequence,
            sample_time,
            payload,
            is_redundant: false,
            frame_slots: 1,
            copy_payload: None,
            is_low_rate_copy: false,
        }
    }
}
