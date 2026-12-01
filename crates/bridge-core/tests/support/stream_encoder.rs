//! Test-only port of Swift `StreamFrameEncoder.swift` (the sender's encoder:
//! 5 ms frames → `AudioPacket`s in the selected `StreamEncoding`, 20 ms Opus
//! groups with low-rate copies). The WAN playout tests need real WAN
//! datagrams. The sender milestone should move this into production code (it
//! needs both bridge-opus and bridge-proto, so not bridge-core).

use bridge_core::{AudioCodec, AudioFormat, AudioPacket, AudioPacketFlags};
use bridge_opus::Encoder;
use bridge_proto::quality::{StreamEncoding, StreamQuality};

const FRAME_SAMPLE_COUNT: usize = AudioFormat::SAMPLES_PER_FRAME * AudioFormat::CHANNEL_COUNT;
const MAX_FRAME_SLOTS: usize = 4;

pub struct StreamFrameEncoder {
    scaled: Vec<f32>,
    group: Vec<f32>,
    opus: Option<Encoder>,
    copy_opus: Option<Encoder>,
    opus_stream_open: bool,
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
            opus: Encoder::new(192_000).ok(),
            copy_opus: Encoder::new(StreamEncoding::WAN_COPY_BITRATE as i32).ok(),
            opus_stream_open: false,
            copy_stream_open: false,
            group_frames: 0,
            group_sequence: 0,
            group_sample_time: 0,
            group_flags: AudioPacketFlags::NONE,
            group_encoding: StreamEncoding::lan(StreamQuality::Opus192),
        }
    }

    /// 5 ms frames collected for an incomplete 20 ms group.
    pub fn pending_frames(&self) -> usize {
        self.group_frames
    }

    /// Feeds one 5 ms frame (`FRAME_SAMPLE_COUNT` interleaved samples,
    /// scaled by `gain` and clipped); hands every finished packet to `emit`
    /// in sequence order.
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
            let scaled = self.scaled.clone();
            let packet = self.encode_single(&scaled, encoding.quality, flags, sequence, sample_time);
            emit(packet);
            return;
        }
        if self.group_frames == 0 {
            self.group_sequence = sequence;
            self.group_sample_time = sample_time;
            self.group_flags = flags;
        }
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

    fn encode_group(&mut self) -> Option<AudioPacket> {
        let bitrate = self.group_encoding.quality.opus_bitrate()?;
        let restart = !self.opus_stream_open || self.group_flags.contains(AudioPacketFlags::DISCONTINUITY);
        let frames = self.group_frames * AudioFormat::SAMPLES_PER_FRAME;
        let opus = self.opus.as_mut()?;
        if restart {
            opus.reset();
        }
        let payload = match opus.set_bitrate(bitrate as i32).and_then(|_| opus.encode_frames(&self.group, frames)) {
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
            match copy_opus.set_bitrate(copy_bitrate as i32).and_then(|_| copy_opus.encode_frames(&self.group, frames)) {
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

    fn flush_group(&mut self, emit: &mut dyn FnMut(AudioPacket)) {
        let count = self.group_frames;
        self.group_frames = 0;
        self.copy_stream_open = false;
        let quality = self.group_encoding.quality;
        for index in 0..count {
            let frame = self.group[index * FRAME_SAMPLE_COUNT..(index + 1) * FRAME_SAMPLE_COUNT].to_vec();
            let packet = self.encode_single(
                &frame,
                quality,
                if index == 0 { self.group_flags } else { AudioPacketFlags::NONE },
                self.group_sequence.wrapping_add(index as u32),
                self.group_sample_time.wrapping_add((index * AudioFormat::SAMPLES_PER_FRAME) as u64),
            );
            emit(packet);
        }
    }

    fn encode_single(
        &mut self,
        frame: &[f32],
        quality: StreamQuality,
        flags: AudioPacketFlags,
        sequence: u32,
        sample_time: u64,
    ) -> AudioPacket {
        if let (Some(bitrate), Some(opus)) = (quality.opus_bitrate(), self.opus.as_mut()) {
            if !self.opus_stream_open || flags.contains(AudioPacketFlags::DISCONTINUITY) {
                opus.reset();
            }
            if let Ok(packet) = opus.set_bitrate(bitrate as i32).and_then(|_| opus.encode(frame)) {
                let payload = packet.to_vec();
                self.opus_stream_open = true;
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
        self.opus_stream_open = false;
        let payload = frame.iter().flat_map(|&s| ((s * 32767.0) as i16).to_le_bytes()).collect();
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
