//! The sender's frame loop and its clock: the pure parts of the Swift
//! sender's `FrameConverter` and `RedundancyPackerBox` (app code in
//! `Apps/Sender-macOS`), plus the starvation rule the Swift sender does not
//! need.
//!
//! - [`SenderFramer`]: staging buffer → whole 5 ms frames → gain →
//!   [`StreamFrameEncoder`] → `RedundancyPacker` → datagrams. Sequence and
//!   sample time advance for the framer's lifetime; the first frame of every
//!   run carries `DISCONTINUITY` and opens a fresh Opus stream; every run
//!   gets a fresh packer (Swift makes a new `RedundancyPackerBox` per run).
//! - [`SourceClock`]: decides how many frames are due. A device source
//!   paces the stream itself (frames go out as its callbacks deliver, like
//!   the Swift tap). When it stops delivering for longer than
//!   [`SourceClock::STALL_TIMEOUT`], the clock takes over and asks for zero
//!   frames on the sender's own 5 ms grid, with a continuous sequence and no
//!   discontinuity, so the receiver never sees a hole (a WASAPI loopback
//!   delivers nothing while nothing plays). A free-running source (the test
//!   tone) is always paced by this clock.
//!
//! Deterministic: time is passed in (`now`, seconds on a monotonic clock).

use bridge_core::{source_tag, AudioFormat, AudioPacket, AudioPacketFlags, RedundancyPacker, StreamProfile};
use bridge_proto::quality::StreamEncoding;

use crate::stream_encoder::{StreamFrameEncoder, FRAME_SAMPLE_COUNT};

/// Peak below this (about -80 dBFS) counts as silence (Swift
/// `AudibilityTracker.threshold`).
pub const AUDIBLE_THRESHOLD: f32 = 1e-4;

/// What one frame pass produced, for the stats line and the status.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameCounters {
    /// 5 ms frames encoded.
    pub frames: u64,
    /// Of those, frames the clock filled with zeros (source starved).
    pub zero_frames: u64,
    /// Encoded packets and their payload bytes.
    pub packets: u64,
    pub payload_bytes: u64,
    /// Datagrams handed to the sink and their bytes.
    pub datagrams: u64,
    pub datagram_bytes: u64,
    /// Codec of the last packet (`None`: nothing encoded yet).
    pub last_codec: Option<bridge_core::AudioCodec>,
    /// Sequence of the last frame.
    pub last_sequence: u32,
}

/// Staging buffer → 5 ms frames → encoder → packer (Swift
/// `FrameConverter.emitCompleteFrames` + `RedundancyPackerBox.pack`).
pub struct SenderFramer {
    staging: Vec<f32>,
    encoder: StreamFrameEncoder,
    packer: RedundancyPacker,
    source_tag: u32,
    next_sequence: u32,
    next_sample_time: u64,
    pending_discontinuity: bool,
    zeros: Vec<f32>,
    counters: FrameCounters,
    /// The last frame with audible samples (before the gain) was frame
    /// number `last_audible_frame` (counted in `counters.frames`).
    last_audible_frame: Option<u64>,
}

impl SenderFramer {
    /// A framer tagging its datagrams for `source_id` (Swift
    /// `SourceTag.make`). The first run starts at sequence 0, sample time 0.
    pub fn new(source_id: &str) -> Self {
        Self::with_start(source_tag(source_id), 0, 0)
    }

    /// A framer with an explicit tag and first sequence / sample time.
    pub fn with_start(source_tag: u32, sequence: u32, sample_time: u64) -> Self {
        let mut packer = RedundancyPacker::default();
        packer.source_tag = source_tag;
        Self {
            staging: Vec::with_capacity(FRAME_SAMPLE_COUNT * 64),
            encoder: StreamFrameEncoder::new(),
            packer,
            source_tag,
            next_sequence: sequence,
            next_sample_time: sample_time,
            pending_discontinuity: true,
            zeros: vec![0.0; FRAME_SAMPLE_COUNT],
            counters: FrameCounters::default(),
            last_audible_frame: None,
        }
    }

    pub fn source_tag(&self) -> u32 {
        self.source_tag
    }

    /// Starts a new streaming run (Swift `FrameConverter.start` plus a fresh
    /// `RedundancyPackerBox`): staged samples of the previous run are
    /// dropped, the next frame carries `DISCONTINUITY` and opens a fresh
    /// Opus stream. Sequence and sample time continue.
    pub fn start_run(&mut self) {
        self.staging.clear();
        self.pending_discontinuity = true;
        self.encoder.reset();
        let mut packer = RedundancyPacker::default();
        packer.source_tag = self.source_tag;
        self.packer = packer;
        self.last_audible_frame = None;
    }

    pub fn counters(&self) -> FrameCounters {
        self.counters
    }

    /// Samples waiting for a whole frame (interleaved).
    pub fn staged_samples(&self) -> usize {
        self.staging.len()
    }

    /// Whether a frame with audible samples went out within the last
    /// `frames` frames (Swift: audible within 1.5 s = 300 frames).
    pub fn audible_within(&self, frames: u64) -> bool {
        self.last_audible_frame.is_some_and(|last| self.counters.frames.saturating_sub(last) <= frames)
    }

    /// Appends 48 kHz interleaved stereo samples and sends every frame they
    /// complete. `gain` and `encoding` are read once per pass, like the
    /// Swift drain tick; `profile` is set on the packer before every frame.
    pub fn push(
        &mut self,
        samples: &[f32],
        gain: f32,
        encoding: StreamEncoding,
        profile: StreamProfile,
        sink: &mut dyn FnMut(&[u8]),
    ) {
        self.staging.extend_from_slice(samples);
        let mut start = 0;
        while self.staging.len() - start >= FRAME_SAMPLE_COUNT {
            let frame = std::mem::take(&mut self.staging);
            self.emit_frame(&frame[start..start + FRAME_SAMPLE_COUNT], gain, encoding, profile, false, sink);
            self.staging = frame;
            start += FRAME_SAMPLE_COUNT;
        }
        if start > 0 {
            self.staging.drain(..start);
        }
    }

    /// Sends `count` frames of silence on behalf of a starved source. A
    /// partly staged frame is completed with zeros first (and counts as the
    /// first of them), so the samples stay in order.
    pub fn push_zero_frames(
        &mut self,
        count: usize,
        gain: f32,
        encoding: StreamEncoding,
        profile: StreamProfile,
        sink: &mut dyn FnMut(&[u8]),
    ) {
        let mut remaining = count;
        if remaining > 0 && !self.staging.is_empty() {
            self.staging.resize(FRAME_SAMPLE_COUNT, 0.0);
            let frame = std::mem::take(&mut self.staging);
            self.emit_frame(&frame, gain, encoding, profile, true, sink);
            self.staging = frame;
            self.staging.clear();
            remaining -= 1;
        }
        let zeros = std::mem::take(&mut self.zeros);
        for _ in 0..remaining {
            self.emit_frame(&zeros, gain, encoding, profile, true, sink);
        }
        self.zeros = zeros;
    }

    fn emit_frame(
        &mut self,
        frame: &[f32],
        gain: f32,
        encoding: StreamEncoding,
        profile: StreamProfile,
        zero_filled: bool,
        sink: &mut dyn FnMut(&[u8]),
    ) {
        let flags = if self.pending_discontinuity { AudioPacketFlags::DISCONTINUITY } else { AudioPacketFlags::NONE };
        if frame.iter().any(|s| s.abs() > AUDIBLE_THRESHOLD) {
            self.last_audible_frame = Some(self.counters.frames);
        }
        let (sequence, sample_time) = (self.next_sequence, self.next_sample_time);
        let Self { encoder, packer, counters, .. } = self;
        encoder.encode(frame, gain, encoding, flags, sequence, sample_time, &mut |packet: AudioPacket| {
            counters.packets += 1;
            counters.payload_bytes += packet.payload.len() as u64;
            counters.last_codec = Some(packet.codec);
            // A profile switch first sends the frames held for an
            // incomplete WAN group (Swift `RedundancyPackerBox.pack`).
            for datagram in packer.set_profile(profile).into_iter().chain(packer.pack(packet)) {
                counters.datagrams += 1;
                counters.datagram_bytes += datagram.len() as u64;
                sink(&datagram);
            }
        });
        self.counters.frames += 1;
        if zero_filled {
            self.counters.zero_frames += 1;
        }
        self.counters.last_sequence = sequence;
        self.next_sequence = self.next_sequence.wrapping_add(1);
        self.next_sample_time = self.next_sample_time.wrapping_add(AudioFormat::SAMPLES_PER_FRAME as u64);
        self.pending_discontinuity = false;
    }
}

/// How many frames are due, per pass. See the module comment.
#[derive(Clone, Debug)]
pub struct SourceClock {
    /// Time and frame count the own-clock grid counts from: the run start,
    /// the last data from the source, or a re-anchor after a long stall.
    anchor_time: f64,
    anchor_frames: u64,
    /// When the source last delivered samples (`None`: not yet this run).
    last_data: Option<f64>,
    free_running: bool,
}

impl SourceClock {
    /// No data from a device source for this long hands pacing to the own
    /// clock. Longer than any normal callback period (10–20 ms), shorter
    /// than the receiver's smallest jitter target plus margin.
    pub const STALL_TIMEOUT: f64 = 0.060;
    /// A pass this far behind (a suspended process, a debugger) re-anchors
    /// instead of sending the whole backlog at once.
    pub const MAX_CATCH_UP_FRAMES: u64 = 200;

    pub fn new(now: f64, free_running: bool) -> Self {
        Self { anchor_time: now, anchor_frames: 0, last_data: None, free_running }
    }

    /// Restarts the grid at `now` with `frames` already sent this run.
    pub fn restart(&mut self, now: f64, frames: u64) {
        self.anchor_time = now;
        self.anchor_frames = frames;
        self.last_data = None;
    }

    pub fn is_free_running(&self) -> bool {
        self.free_running
    }

    /// The source delivered samples at `now`; `frames` were sent this run
    /// up to and including them.
    pub fn source_delivered(&mut self, now: f64, frames: u64) {
        self.last_data = Some(now);
        self.anchor_time = now;
        self.anchor_frames = frames;
    }

    /// Whether the source has been silent long enough for the own clock.
    pub fn is_starved(&self, now: f64) -> bool {
        !self.free_running && now - self.last_data.unwrap_or(self.anchor_time) > Self::STALL_TIMEOUT
    }

    /// Frames the own clock owes at `now` with `frames` sent this run: for
    /// a free-running source always, for a device source only while
    /// starved (0 otherwise).
    pub fn frames_due(&mut self, now: f64, frames: u64) -> u64 {
        if !self.free_running && !self.is_starved(now) {
            return 0;
        }
        let elapsed = (now - self.anchor_time).max(0.0);
        // The epsilon keeps 0.6 s / 5 ms from rounding down to 119.
        let target = self.anchor_frames + (elapsed / AudioFormat::FRAME_DURATION + 1e-6) as u64;
        let due = target.saturating_sub(frames);
        if due > Self::MAX_CATCH_UP_FRAMES {
            // Too far behind: send one frame and restart the grid here.
            self.anchor_time = now;
            self.anchor_frames = frames + 1;
            return 1;
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::{AudioCodec, AudioDatagram};
    use bridge_proto::quality::StreamQuality;

    fn decode_all(datagrams: &[Vec<u8>]) -> Vec<AudioDatagram> {
        datagrams.iter().map(|d| AudioDatagram::decode(d).unwrap()).collect()
    }

    #[test]
    fn frames_carry_continuous_sequence_and_one_discontinuity_per_run() {
        let mut framer = SenderFramer::with_start(7, 0xFFFF_FFFE, 0);
        let mut out = Vec::new();
        let pcm = StreamEncoding::lan(StreamQuality::Pcm);
        // 2.5 frames, then the rest: chunk boundaries do not matter.
        framer.push(&vec![0.25; FRAME_SAMPLE_COUNT * 5 / 2], 1.0, pcm, StreamProfile::Lan, &mut |d| out.push(d.to_vec()));
        framer.push(&vec![0.25; FRAME_SAMPLE_COUNT * 3 / 2], 1.0, pcm, StreamProfile::Lan, &mut |d| out.push(d.to_vec()));
        framer.start_run();
        framer.push(&vec![0.25; FRAME_SAMPLE_COUNT], 1.0, pcm, StreamProfile::Lan, &mut |d| out.push(d.to_vec()));
        let primaries: Vec<AudioPacket> =
            decode_all(&out).iter().flat_map(|d| d.packets()).filter(|p| !p.is_redundant).collect();
        let sequences: Vec<u32> = primaries.iter().map(|p| p.sequence).collect();
        assert_eq!(sequences, vec![0xFFFF_FFFE, 0xFFFF_FFFF, 0, 1, 2]);
        let discontinuities: Vec<bool> =
            primaries.iter().map(|p| p.flags.contains(AudioPacketFlags::DISCONTINUITY)).collect();
        assert_eq!(discontinuities, vec![true, false, false, false, true]);
        assert!(decode_all(&out).iter().all(|d| d.source == 7));
        assert_eq!(framer.counters().frames, 5);
    }

    #[test]
    fn gain_is_applied_before_encoding() {
        let mut framer = SenderFramer::with_start(1, 0, 0);
        let mut out = Vec::new();
        framer.push(&vec![0.5; FRAME_SAMPLE_COUNT], 0.5, StreamEncoding::lan(StreamQuality::Pcm), StreamProfile::Lan, &mut |d| {
            out.push(d.to_vec())
        });
        let packet = &AudioDatagram::decode(&out[0]).unwrap().packets()[0];
        assert_eq!(packet.codec, AudioCodec::Pcm16);
        assert_eq!(i16::from_le_bytes([packet.payload[0], packet.payload[1]]), (0.25f32 * 32767.0) as i16);
        // Audibility is judged before the gain.
        assert!(framer.audible_within(1));
    }

    #[test]
    fn zero_frames_complete_a_staged_frame_first() {
        let mut framer = SenderFramer::with_start(1, 0, 0);
        let mut out = Vec::new();
        let pcm = StreamEncoding::lan(StreamQuality::Pcm);
        framer.push(&vec![0.5; 100], 1.0, pcm, StreamProfile::Lan, &mut |d| out.push(d.to_vec()));
        assert!(out.is_empty());
        framer.push_zero_frames(2, 1.0, pcm, StreamProfile::Lan, &mut |d| out.push(d.to_vec()));
        let primaries: Vec<AudioPacket> =
            decode_all(&out).iter().flat_map(|d| d.packets()).filter(|p| !p.is_redundant).collect();
        assert_eq!(primaries.len(), 2);
        assert_ne!(primaries[0].payload[..200], [0u8; 200][..]);
        assert!(primaries[0].payload[200..].iter().all(|&b| b == 0));
        assert!(primaries[1].payload.iter().all(|&b| b == 0));
        assert_eq!(framer.counters().zero_frames, 2);
        assert_eq!(framer.staged_samples(), 0);
    }

    #[test]
    fn device_clock_waits_for_the_stall_timeout_then_fills_on_the_grid() {
        let mut clock = SourceClock::new(10.0, false);
        assert_eq!(clock.frames_due(10.05, 0), 0, "no data yet, but within the timeout");
        // 70 ms after the start with nothing delivered: 14 frames owed.
        assert_eq!(clock.frames_due(10.070, 0), 14);
        assert_eq!(clock.frames_due(10.0751, 14), 1);
        // The source comes back: it paces again.
        clock.source_delivered(10.08, 16);
        assert_eq!(clock.frames_due(10.12, 20), 0);
        // It stops: after the timeout the grid continues from the last data.
        assert_eq!(clock.frames_due(10.1405, 20), 16 + 12 - 20);
    }

    #[test]
    fn free_running_clock_paces_every_pass_and_reanchors_after_a_long_stall() {
        let mut clock = SourceClock::new(0.0, true);
        assert_eq!(clock.frames_due(0.0049, 0), 0);
        assert_eq!(clock.frames_due(0.0051, 0), 1);
        assert_eq!(clock.frames_due(0.0201, 1), 3);
        // A 5 s stall: one frame now, then the grid restarts.
        assert_eq!(clock.frames_due(5.0, 4), 1);
        assert_eq!(clock.frames_due(5.0051, 5), 1);
    }
}
