//! The phone's microphone stream ("Talk through iPhone"): 48 kHz mono, 10 ms
//! frames, phone → Mac on the existing UDP flow (the reply direction of the
//! Mac's audio stream, where the keepalives travel too).
//!
//! Port of Swift `MicStream.swift` (`MicFormat`, `MicDatagramFlags`,
//! `MicDatagram` version 5, `MicPacker`, the mic jitter-buffer preset,
//! `MicDemand`), `LinearResampler.swift` and `MicFrameReader.swift`. The
//! reader takes its Opus decoder through the `MicVoiceDecoder` trait, so this
//! crate does not depend on libopus.

use bridge_core::{
    AudioCodec, AudioDatagram, AudioFormat, AudioPacket, AudioPacketError, AudioPacketFlags,
    DatagramEntry, JitterBuffer, JitterBufferConfig, PlayoutFrame, PlayoutSlot, StreamProfile,
};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;

// MARK: - Format

/// Constants of the mic stream.
pub struct MicFormat;

impl MicFormat {
    /// Stream id in the mic datagram header (the Mac → phone playback stream
    /// is stream 0, carried by `AudioDatagram` version 6).
    pub const STREAM_ID: u8 = 1;
    pub const SAMPLE_RATE: f64 = 48_000.0;
    pub const FRAME_DURATION_MS: usize = 10;
    /// `FRAME_DURATION_MS` in seconds.
    pub const FRAME_DURATION: f64 = Self::FRAME_DURATION_MS as f64 / 1000.0;
    /// Mono samples per frame (480 at 10 ms).
    pub const SAMPLES_PER_FRAME: usize = 480;
    /// PCM16 mono frame payload (the fallback codec): 960 B.
    pub const PCM16_FRAME_BYTES: usize = Self::SAMPLES_PER_FRAME * 2;
    /// Opus CBR bitrate on the LAN profile: 50 B per 10 ms frame.
    pub const LAN_BITRATE: u32 = 40_000;
    /// Opus CBR bitrate on the WAN profile: 40 B per 10 ms frame.
    pub const WAN_BITRATE: u32 = 32_000;

    pub fn bitrate(profile: StreamProfile) -> u32 {
        if profile == StreamProfile::Wan {
            Self::WAN_BITRATE
        } else {
            Self::LAN_BITRATE
        }
    }

    /// Whole 10 ms frames covering `milliseconds` (rounded up, at least 1).
    pub fn frames(milliseconds: f64) -> usize {
        let frames = (milliseconds / Self::FRAME_DURATION_MS as f64 - 1e-9).ceil();
        (frames as i64).max(1) as usize
    }
}

// MARK: - Datagram

/// Per-datagram flags of a mic datagram (4 bits on the wire).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MicDatagramFlags(pub u8);

impl MicDatagramFlags {
    pub const NONE: Self = Self(0);
    /// The oldest primary starts a new stream (arm, codec change, encoder
    /// reset): the Mac resets its jitter buffer and decoder.
    pub const DISCONTINUITY: Self = Self(1 << 0);
    /// The phone's mute is on (the frames carry silence).
    pub const MUTED: Self = Self(1 << 1);

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

impl std::ops::BitOr for MicDatagramFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

/// One mic datagram (phone → Mac): a 24-byte big-endian header and one or
/// more codec frames.
///
/// ```text
/// offset  size  field
///    0      4   magic "MABA" (0x4D414241)
///    4      1   version (5: the version that adds stream ids)
///    5      1   stream id (`MicFormat::STREAM_ID` = 1)
///    6      1   codec (`AudioCodec` raw value)
///    7      1   bits 0-3: `MicDatagramFlags`; bits 4-6: primary
///               count - 1 (1...8); bit 7: profile (0 = LAN, 1 = WAN)
///    8      4   reference sequence (the newest primary, wrapping)
///   12      8   reference sampleTime (48 kHz samples)
///   20      2   samples per frame (480)
///   22      1   entry count (>= 1)
///   23      1   reserved (0)
///   24      …   entries: back offset k (1), length (2, all 16 bits), payload
/// ```
///
/// Unlike the version 6 playback entry, the length field has no frame-slot
/// or low-rate bits: `DatagramEntry::frame_slots` and `low_rate` are not
/// carried (encode ignores them, decode yields 1 and false).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicDatagram {
    pub codec: AudioCodec,
    pub flags: MicDatagramFlags,
    pub sequence: u32,
    pub sample_time: u64,
    pub samples_per_frame: usize,
    pub primary_count: usize,
    pub profile: StreamProfile,
    pub entries: Vec<DatagramEntry>,
}

impl MicDatagram {
    pub const HEADER_SIZE: usize = 24;
    pub const MAGIC: u32 = AudioDatagram::MAGIC;
    pub const VERSION: u8 = 5;
    pub const MAX_PRIMARY_COUNT: usize = 8;

    const FLAGS_MASK: u8 = 0x0F;
    const PRIMARY_COUNT_SHIFT: u8 = 4;
    const PRIMARY_COUNT_MASK: u8 = 0x70;
    const PROFILE_BIT: u8 = 0x80;

    /// A datagram with the Swift initializer's defaults: 480 samples per
    /// frame, one primary, LAN profile.
    pub fn new(
        codec: AudioCodec,
        flags: MicDatagramFlags,
        sequence: u32,
        sample_time: u64,
        entries: Vec<DatagramEntry>,
    ) -> Self {
        Self {
            codec,
            flags,
            sequence,
            sample_time,
            samples_per_frame: MicFormat::SAMPLES_PER_FRAME,
            primary_count: 1,
            profile: StreamProfile::Lan,
            entries,
        }
    }

    /// Whether `data` looks like a mic datagram (magic + version + stream
    /// id), without decoding it.
    pub fn is_mic_datagram(data: &[u8]) -> bool {
        data.len() >= Self::HEADER_SIZE
            && data[0] == 0x4D
            && data[1] == 0x41
            && data[2] == 0x42
            && data[3] == 0x41
            && data[4] == Self::VERSION
            && data[5] == MicFormat::STREAM_ID
    }

    /// The frames carried: primaries oldest first, then the redundant copies
    /// in entry order (`DISCONTINUITY` on the oldest primary when the
    /// datagram has it; `MUTED` is not a frame flag).
    pub fn packets(&self) -> Vec<AudioPacket> {
        let oldest_primary = (self.primary_count - 1) as u8;
        let discontinuity = self.flags.contains(MicDatagramFlags::DISCONTINUITY);
        let make = |entry: &DatagramEntry| {
            let offset = entry.offset as u32;
            AudioPacket {
                codec: self.codec,
                flags: if entry.offset == oldest_primary && discontinuity {
                    AudioPacketFlags::DISCONTINUITY
                } else {
                    AudioPacketFlags::NONE
                },
                sequence: self.sequence.wrapping_sub(offset),
                sample_time: self
                    .sample_time
                    .wrapping_sub(offset as u64 * self.samples_per_frame as u64),
                payload: entry.payload.clone(),
                is_redundant: entry.offset as usize >= self.primary_count,
                frame_slots: 1,
                copy_payload: None,
                is_low_rate_copy: false,
            }
        };
        let mut primaries: Vec<&DatagramEntry> = self
            .entries
            .iter()
            .filter(|e| (e.offset as usize) < self.primary_count)
            .collect();
        primaries.sort_by_key(|e| std::cmp::Reverse(e.offset));
        let copies = self
            .entries
            .iter()
            .filter(|e| e.offset as usize >= self.primary_count);
        primaries.into_iter().chain(copies).map(make).collect()
    }

    pub fn encoded_size(&self) -> usize {
        AudioDatagram::encoded_size(self.entries.iter().map(|e| e.payload.len()))
    }

    /// Big-endian wire encoding. Panics (the Swift `precondition`s) on no
    /// entries or more than 255, a primary count outside 1...8, or an entry
    /// payload over 65535 bytes.
    pub fn encoded(&self) -> Vec<u8> {
        assert!(
            !self.entries.is_empty() && self.entries.len() <= u8::MAX as usize,
            "1...255 entries"
        );
        assert!(
            (1..=Self::MAX_PRIMARY_COUNT).contains(&self.primary_count),
            "1...8 primaries"
        );
        let mut data = Vec::with_capacity(self.encoded_size());
        data.extend_from_slice(&Self::MAGIC.to_be_bytes());
        data.push(Self::VERSION);
        data.push(MicFormat::STREAM_ID);
        data.push(self.codec as u8);
        data.push(
            (self.flags.0 & Self::FLAGS_MASK)
                | (((self.primary_count - 1) as u8) << Self::PRIMARY_COUNT_SHIFT)
                | if self.profile == StreamProfile::Wan {
                    Self::PROFILE_BIT
                } else {
                    0
                },
        );
        data.extend_from_slice(&self.sequence.to_be_bytes());
        data.extend_from_slice(&self.sample_time.to_be_bytes());
        data.push(((self.samples_per_frame >> 8) & 0xFF) as u8);
        data.push((self.samples_per_frame & 0xFF) as u8);
        data.push(self.entries.len() as u8);
        data.push(0);
        for entry in &self.entries {
            assert!(
                entry.payload.len() <= u16::MAX as usize,
                "entry payload too large"
            );
            data.push(entry.offset);
            data.extend_from_slice(&(entry.payload.len() as u16).to_be_bytes());
            data.extend_from_slice(&entry.payload);
        }
        data
    }

    /// Decodes a mic datagram. Checks, in Swift's order: size, magic,
    /// version, stream id (`MalformedEntries`), codec, then entry count and
    /// samples per frame (both > 0), the entries (no truncation, no repeated
    /// offset) and no trailing bytes. The reserved byte 23 is not checked.
    pub fn decode(data: &[u8]) -> Result<MicDatagram, AudioPacketError> {
        if data.len() < Self::HEADER_SIZE {
            return Err(AudioPacketError::TooShort);
        }
        let read32 =
            |o: usize| u32::from_be_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
        if read32(0) != Self::MAGIC {
            return Err(AudioPacketError::BadMagic);
        }
        if data[4] != Self::VERSION {
            return Err(AudioPacketError::UnsupportedVersion(data[4]));
        }
        if data[5] != MicFormat::STREAM_ID {
            return Err(AudioPacketError::MalformedEntries);
        }
        let codec = AudioCodec::from_raw(data[6]).ok_or(AudioPacketError::UnknownCodec(data[6]))?;
        let flags_byte = data[7];
        let samples_per_frame = (data[20] as usize) << 8 | data[21] as usize;
        let entry_count = data[22] as usize;
        if entry_count == 0 || samples_per_frame == 0 {
            return Err(AudioPacketError::MalformedEntries);
        }
        let mut entries = Vec::with_capacity(entry_count);
        let mut cursor = Self::HEADER_SIZE;
        let mut seen = [false; 256];
        for _ in 0..entry_count {
            if data.len() - cursor < AudioDatagram::ENTRY_HEADER_SIZE {
                return Err(AudioPacketError::MalformedEntries);
            }
            let offset = data[cursor];
            let length = (data[cursor + 1] as usize) << 8 | data[cursor + 2] as usize;
            cursor += AudioDatagram::ENTRY_HEADER_SIZE;
            if data.len() - cursor < length || seen[offset as usize] {
                return Err(AudioPacketError::MalformedEntries);
            }
            seen[offset as usize] = true;
            entries.push(DatagramEntry::new(
                offset,
                data[cursor..cursor + length].to_vec(),
            ));
            cursor += length;
        }
        if cursor != data.len() {
            return Err(AudioPacketError::MalformedEntries);
        }
        Ok(MicDatagram {
            codec,
            flags: MicDatagramFlags(flags_byte & Self::FLAGS_MASK),
            sequence: read32(8),
            sample_time: (read32(12) as u64) << 32 | read32(16) as u64,
            samples_per_frame,
            primary_count: ((flags_byte & Self::PRIMARY_COUNT_MASK) >> Self::PRIMARY_COUNT_SHIFT)
                as usize
                + 1,
            profile: if flags_byte & Self::PROFILE_BIT != 0 {
                StreamProfile::Wan
            } else {
                StreamProfile::Lan
            },
            entries,
        })
    }
}

// MARK: - Packer

/// Groups mic frames into datagrams with redundant copies.
///
/// - LAN: one 10 ms frame per datagram (100 pps) plus copies of the three
///   previous frames: 24 + 4 × (3 + 50) = 236 B at 40 kbit/s.
/// - WAN: two frames per datagram (50 pps) plus copies of the four before
///   them: 24 + 6 × 43 = 282 B at 32 kbit/s.
/// - PCM16 (fallback when Opus cannot be created): one 960 B frame per
///   datagram, no copies.
///
/// Not thread-safe; owned by the phone's mic send queue.
#[derive(Clone, Debug)]
pub struct MicPacker {
    history: Vec<AudioPacket>,
    pending: Vec<AudioPacket>,
    flags: MicDatagramFlags,
    pub profile: StreamProfile,
    pub max_datagram_bytes: usize,
}

impl Default for MicPacker {
    fn default() -> Self {
        Self::new()
    }
}

impl MicPacker {
    pub const LAN_COPY_OFFSETS: [usize; 3] = [1, 2, 3];
    pub const WAN_FRAMES_PER_DATAGRAM: usize = 2;
    pub const WAN_COPY_OFFSETS: [usize; 4] = [2, 3, 4, 5];
    /// The farthest copy, in frames (the jitter buffer's loss horizon).
    pub const MAX_COPY_OFFSET: usize = 5;

    pub fn new() -> Self {
        Self {
            history: Vec::with_capacity(Self::MAX_COPY_OFFSET + 2),
            pending: Vec::with_capacity(Self::WAN_FRAMES_PER_DATAGRAM),
            flags: MicDatagramFlags::NONE,
            profile: StreamProfile::Lan,
            max_datagram_bytes: AudioFormat::MAX_DATAGRAM_BYTES,
        }
    }

    /// Forgets the history and any pending frame (keeps the profile).
    pub fn reset(&mut self) {
        self.history.clear();
        self.pending.clear();
    }

    /// The datagrams to send for `frame` (empty while a WAN pair fills).
    /// `muted` marks the datagram (the frames carry silence).
    pub fn pack(&mut self, frame: AudioPacket, muted: bool) -> Vec<Vec<u8>> {
        let per_datagram = if frame.codec == AudioCodec::Opus && self.profile == StreamProfile::Wan
        {
            Self::WAN_FRAMES_PER_DATAGRAM
        } else {
            1
        };
        let discontinuity = frame.flags.contains(AudioPacketFlags::DISCONTINUITY);
        let mut out = Vec::new();
        if !self.pending.is_empty()
            && (self.pending.len() >= per_datagram
                || self.pending[0].codec != frame.codec
                || discontinuity)
        {
            out.push(self.emit());
        }
        if discontinuity {
            self.history.clear();
        }
        // Set after the early flush: a flushed datagram keeps the previous
        // frame's mute state.
        self.flags = if muted {
            MicDatagramFlags::MUTED
        } else {
            MicDatagramFlags::NONE
        };
        self.pending.push(frame);
        if self.pending.len() >= per_datagram {
            out.push(self.emit());
        }
        out
    }

    fn emit(&mut self) -> Vec<u8> {
        let primaries = std::mem::replace(
            &mut self.pending,
            Vec::with_capacity(Self::WAN_FRAMES_PER_DATAGRAM),
        );
        let reference = &primaries[primaries.len() - 1];
        let mut entries: Vec<DatagramEntry> = primaries
            .iter()
            .rev()
            .map(|p| {
                let offset = u8::try_from(reference.sequence.wrapping_sub(p.sequence))
                    .expect("primary offset");
                DatagramEntry::new(offset, p.payload.clone())
            })
            .collect();
        let mut size = AudioDatagram::encoded_size(entries.iter().map(|e| e.payload.len()));
        if reference.codec == AudioCodec::Opus {
            let offsets: &[usize] = if primaries.len() > 1 {
                &Self::WAN_COPY_OFFSETS
            } else {
                &Self::LAN_COPY_OFFSETS
            };
            for copy in self
                .history
                .iter()
                .rev()
                .filter(|c| c.codec == reference.codec)
            {
                let distance = reference.sequence.wrapping_sub(copy.sequence) as usize;
                if !offsets.contains(&distance) {
                    continue;
                }
                let added = AudioDatagram::ENTRY_HEADER_SIZE + copy.payload.len();
                if size + added > self.max_datagram_bytes {
                    break;
                }
                entries.push(DatagramEntry::new(distance as u8, copy.payload.clone()));
                size += added;
            }
        }
        let mut flags = self.flags;
        if primaries[0].flags.contains(AudioPacketFlags::DISCONTINUITY) {
            flags.insert(MicDatagramFlags::DISCONTINUITY);
        }
        let datagram = MicDatagram {
            codec: reference.codec,
            flags,
            sequence: reference.sequence,
            sample_time: reference.sample_time,
            samples_per_frame: MicFormat::SAMPLES_PER_FRAME,
            primary_count: primaries.len(),
            profile: if primaries.len() > 1 {
                StreamProfile::Wan
            } else {
                self.profile
            },
            entries,
        };
        let encoded = datagram.encoded();
        self.history.extend(primaries);
        if self.history.len() > Self::MAX_COPY_OFFSET {
            let excess = self.history.len() - Self::MAX_COPY_OFFSET;
            self.history.drain(..excess);
        }
        encoded
    }
}

// MARK: - Jitter buffer preset

/// The Mac's mic jitter buffer: 10 ms frames, a small adaptive target (p99
/// delay of the last 10 s + 10 ms, 40-120 ms on the LAN; 80-300 ms on the
/// WAN profile), no frame-level latency trim (the mic reader's sample-level
/// drift correction keeps the fill on the target instead), a loss horizon
/// past the farthest redundant copy. Swift `JitterBufferConfig.mic(_:)`.
pub fn mic_jitter_config(profile: StreamProfile) -> JitterBufferConfig {
    let mut config = JitterBufferConfig {
        frame_duration: MicFormat::FRAME_DURATION,
        ..Default::default()
    };
    match profile {
        StreamProfile::Lan => {
            config.min_target_frames = MicFormat::frames(40.0);
            config.max_target_frames = MicFormat::frames(120.0);
            config.delay_window_seconds = 10.0;
            config.safety_margin = 0.010;
            config.overflow_frames = config.max_target_frames + MicFormat::frames(60.0);
        }
        StreamProfile::Wan => {
            config.min_target_frames = MicFormat::frames(80.0);
            config.max_target_frames = MicFormat::frames(300.0);
            config.delay_window_seconds = 20.0;
            config.safety_margin = 0.020;
            config.overflow_frames = config.max_target_frames + MicFormat::frames(100.0);
        }
    }
    config.delay_quantile = 0.99;
    config.latency_trim_slack_frames = None;
    config.loss_horizon_frames = Some(MicPacker::MAX_COPY_OFFSET + 2);
    config
}

/// `JitterBufferConfig::mic(profile)`, the Swift spelling of
/// `mic_jitter_config`.
pub trait MicJitterConfig {
    fn mic(profile: StreamProfile) -> Self;
}

impl MicJitterConfig for JitterBufferConfig {
    fn mic(profile: StreamProfile) -> Self {
        mic_jitter_config(profile)
    }
}

// MARK: - Demand

/// What `MicDemand` asks the Mac to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MicDemandAction {
    /// Send `micStart`, run the feeder.
    Start,
    /// Send `micStop`, stop the feeder.
    Stop,
}

/// When the Mac asks the phone for its mic: while an app has the mic device
/// open, plus a grace after it closes (apps reopen the device when the user
/// changes the device picker), so a quick close/reopen does not restart the
/// phone's stream. Time is passed in by the caller (seconds).
#[derive(Clone, Debug, PartialEq)]
pub struct MicDemand {
    pub stop_grace: f64,
    active: bool,
    in_use: bool,
    idle_since: Option<f64>,
}

impl Default for MicDemand {
    fn default() -> Self {
        Self::new(Self::DEFAULT_STOP_GRACE)
    }
}

impl MicDemand {
    pub const DEFAULT_STOP_GRACE: f64 = 2.0;

    pub fn new(stop_grace: f64) -> Self {
        Self {
            stop_grace,
            active: false,
            in_use: false,
            idle_since: None,
        }
    }

    /// The phone was asked to send (between `Start` and `Stop`).
    pub fn active(&self) -> bool {
        self.active
    }

    /// The device is open by some app right now.
    pub fn in_use(&self) -> bool {
        self.in_use
    }

    /// The mic device's "running somewhere" state changed (or was polled).
    pub fn update(&mut self, in_use: bool, now: f64) -> Option<MicDemandAction> {
        self.in_use = in_use;
        if in_use {
            self.idle_since = None;
            if self.active {
                return None;
            }
            self.active = true;
            return Some(MicDemandAction::Start);
        }
        if !self.active {
            return None;
        }
        if self.idle_since.is_none() {
            self.idle_since = Some(now);
        }
        self.tick(now)
    }

    /// Ends the grace once it has run out.
    pub fn tick(&mut self, now: f64) -> Option<MicDemandAction> {
        match self.idle_since {
            Some(since) if self.active && !self.in_use && now - since >= self.stop_grace => {
                self.active = false;
                self.idle_since = None;
                Some(MicDemandAction::Stop)
            }
            _ => None,
        }
    }
}

// MARK: - Resampler

/// Converts a mono stream from the input hardware rate to 48 kHz by linear
/// interpolation (the phone's capture path, for a route whose input is not
/// at 48 kHz). Port of Swift `LinearResampler.swift`.
///
/// Realtime: no allocation, no locks. Not thread-safe: one (render) thread.
#[derive(Clone, Debug, PartialEq)]
pub struct LinearResampler {
    input_rate: f64,
    output_rate: f64,
    /// Input samples advanced per output sample.
    step: f64,
    /// Position of the next output sample, relative to `previous` (0 =
    /// exactly `previous`, 1 = the first new input sample).
    position: f64,
    previous: f32,
}

impl LinearResampler {
    /// A resampler from `input_rate` to 48 kHz.
    pub fn new(input_rate: f64) -> Self {
        Self::with_output_rate(input_rate, MicFormat::SAMPLE_RATE)
    }

    pub fn with_output_rate(input_rate: f64, output_rate: f64) -> Self {
        Self {
            input_rate,
            output_rate,
            step: input_rate / output_rate,
            position: 1.0,
            previous: 0.0,
        }
    }

    pub fn input_rate(&self) -> f64 {
        self.input_rate
    }

    pub fn output_rate(&self) -> f64 {
        self.output_rate
    }

    pub fn is_passthrough(&self) -> bool {
        self.input_rate == self.output_rate
    }

    /// Most output samples `input_count` input samples can produce.
    pub fn max_output(&self, input_count: usize) -> usize {
        (input_count as f64 / self.step).ceil() as usize + 2
    }

    pub fn reset(&mut self, input_rate: Option<f64>) {
        if let Some(rate) = input_rate {
            self.input_rate = rate;
            self.step = rate / self.output_rate;
        }
        self.position = 1.0;
        self.previous = 0.0;
    }

    /// Converts `input`; returns the output samples written (at most
    /// `output.len()`, which should be `max_output(input.len())`).
    pub fn process(&mut self, input: &[f32], output: &mut [f32]) -> usize {
        let input_count = input.len();
        if input_count == 0 {
            return 0;
        }
        if self.is_passthrough() {
            let n = input_count.min(output.len());
            output[..n].copy_from_slice(&input[..n]);
            self.previous = input[input_count - 1];
            return n;
        }
        let mut written = 0;
        // `position` counts from `previous` (index -1 of this block).
        while written < output.len() {
            let index = self.position as usize; // 0 = previous, k = input[k - 1]
            if index >= input_count {
                break;
            }
            let fraction = (self.position - index as f64) as f32;
            let a = if index == 0 {
                self.previous
            } else {
                input[index - 1]
            };
            let b = input[index];
            output[written] = a + fraction * (b - a);
            written += 1;
            self.position += self.step;
        }
        self.position -= input_count as f64;
        self.previous = input[input_count - 1];
        written
    }
}

// MARK: - Frame reader

/// Counters of the mic reader (relaxed snapshot).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MicReaderStats {
    /// 10 ms frames decoded from the jitter buffer.
    pub frames_played: usize,
    /// Frames concealed (lost, late, or the buffer ran dry while playing).
    pub concealed_frames: usize,
    /// Single samples dropped / inserted by the drift correction.
    pub samples_dropped: usize,
    pub samples_inserted: usize,
    pub decode_errors: usize,
}

/// The 10 ms mono voice decoder the reader uses for Opus frames (Swift
/// `VoiceOpusDecoder`). Implemented outside this crate (bridge-opus).
pub trait MicVoiceDecoder: Send {
    /// Decodes one packet into `out` (480 samples); returns the samples
    /// decoded (anything but 480 counts as an error).
    fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> usize;
    /// Packet loss concealment for one frame into `out`; returns the samples
    /// produced.
    fn conceal(&mut self, out: &mut [f32]) -> usize;
    fn reset(&mut self);
}

/// The reader's controls and counters, shared with other threads (atomics,
/// relaxed ordering, like Swift's).
#[derive(Debug, Default)]
pub struct MicReaderControl {
    fade_out: AtomicBool,
    reset: AtomicBool,
    level_bits: AtomicU32,
    played: AtomicUsize,
    concealed: AtomicUsize,
    dropped: AtomicUsize,
    inserted: AtomicUsize,
    decode_errors: AtomicUsize,
}

impl MicReaderControl {
    /// True: fade to silence and stay silent (stop, Mac-side mute).
    pub fn fade_out(&self) -> bool {
        self.fade_out.load(Ordering::Relaxed)
    }

    /// True: fade to silence; false: play again (fading in).
    pub fn set_fade_out(&self, value: bool) {
        self.fade_out.store(value, Ordering::Relaxed);
    }

    /// The next `read` starts from scratch (silence, decoder reset).
    pub fn request_reset(&self) {
        self.reset.store(true, Ordering::Relaxed);
    }

    /// Output level, a decaying RMS (0...1), for the menu's meter.
    pub fn output_level(&self) -> f32 {
        f32::from_bits(self.level_bits.load(Ordering::Relaxed))
    }

    pub fn stats(&self) -> MicReaderStats {
        MicReaderStats {
            frames_played: self.played.load(Ordering::Relaxed),
            concealed_frames: self.concealed.load(Ordering::Relaxed),
            samples_dropped: self.dropped.load(Ordering::Relaxed),
            samples_inserted: self.inserted.load(Ordering::Relaxed),
            decode_errors: self.decode_errors.load(Ordering::Relaxed),
        }
    }
}

/// Turns the mic jitter buffer's 10 ms slots into arbitrary-size reads (mono
/// f32, 48 kHz): the Mac side of "Talk through iPhone".
///
/// - Decoding: Opus (through `MicVoiceDecoder`) or PCM16, in playout order.
/// - Concealment: the first missing frame is Opus PLC (PCM: the previous
///   frame again); a longer gap fades to silence within 5 ms, and audio
///   fades back in over 5 ms.
/// - Clock drift: once per decoded frame the reader smooths the fill
///   (buffered frames + what it still holds) and, when it leaves a band
///   around the jitter buffer's target, drops or repeats ONE sample,
///   crossfading over 2 ms; at most one correction per 5 ms.
///
/// `source` is the jitter buffer's realtime pop (`JitterBuffer::pop_into`),
/// `depth_probe` its `playout_depth`. Every buffer is allocated in `new`;
/// `read` never allocates. Control from other threads goes through the
/// shared `MicReaderControl` (`control()`). One reading thread only.
pub struct MicFrameReader<S, P>
where
    S: FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot,
    P: FnMut() -> (usize, usize),
{
    source: S,
    depth_probe: P,
    decoder: Option<Box<dyn MicVoiceDecoder>>,

    // Sample buffer: decoded frames appended at `count`, read at `cursor`;
    // the sample before `cursor` is kept (a repeat needs it).
    buffer: Vec<f32>,
    cursor: usize,
    count: usize,
    last_frame: Vec<f32>,
    payload: Vec<u8>,
    skipped: Vec<u8>,

    gain: f32,
    target_gain: f32,
    conceal_run: usize,
    has_audio: bool,
    last_codec: Option<AudioCodec>,

    fill_estimate: Option<f64>,
    steady_frames: usize,
    /// +1 drop, -1 repeat, 0 none.
    correcting: isize,
    correction_phase: usize,
    /// The band we are correcting out of.
    correction_direction: isize,
    samples_since_correction: usize,

    control: Arc<MicReaderControl>,
    level: f32,
}

impl<S, P> MicFrameReader<S, P>
where
    S: FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot,
    P: FnMut() -> (usize, usize),
{
    pub const FRAME_SAMPLES: usize = MicFormat::SAMPLES_PER_FRAME;
    /// Fade length for starts, stops and concealment: 5 ms.
    pub const FADE_SAMPLES: usize = 240;
    /// Crossfade of one drift correction: 2 ms.
    pub const CORRECTION_CROSSFADE: usize = 96;
    /// Minimum spacing between corrections: 5 ms.
    pub const CORRECTION_SPACING: usize = 240;
    /// Smoothing of the fill (per frame): time constant about 0.5 s.
    pub const FILL_SMOOTHING: f64 = 0.02;
    /// Band around the target, in frames: drop above `target + DROP_ABOVE`
    /// until back at `target + DROP_UNTIL`; repeat below
    /// `target - INSERT_BELOW` until back at `target - INSERT_UNTIL`.
    pub const DROP_ABOVE: f64 = 1.0;
    pub const DROP_UNTIL: f64 = 0.5;
    pub const INSERT_BELOW: f64 = 1.25;
    pub const INSERT_UNTIL: f64 = 0.75;
    /// Frames of steady playout before the correction acts: 1 s.
    pub const CORRECTION_WARM_UP_FRAMES: usize = 100;

    const BUFFER_CAPACITY: usize = 4 * MicFormat::SAMPLES_PER_FRAME + 4;

    /// `decoder`: the Opus voice decoder (`None` when it could not be
    /// created: Opus frames then count as decode errors).
    pub fn new(source: S, depth_probe: P, decoder: Option<Box<dyn MicVoiceDecoder>>) -> Self {
        Self {
            source,
            depth_probe,
            decoder,
            buffer: vec![0.0; Self::BUFFER_CAPACITY],
            cursor: 1,
            count: 1,
            last_frame: vec![0.0; Self::FRAME_SAMPLES],
            payload: vec![0; JitterBuffer::MAX_FRAME_PAYLOAD_BYTES],
            skipped: vec![0; JitterBuffer::MAX_FRAME_PAYLOAD_BYTES],
            gain: 0.0,
            target_gain: 0.0,
            conceal_run: 0,
            has_audio: false,
            last_codec: None,
            fill_estimate: None,
            steady_frames: 0,
            correcting: 0,
            correction_phase: 0,
            correction_direction: 0,
            samples_since_correction: 0,
            control: Arc::new(MicReaderControl::default()),
            level: 0.0,
        }
    }

    /// The shared controls and counters (for other threads).
    pub fn control(&self) -> Arc<MicReaderControl> {
        Arc::clone(&self.control)
    }

    pub fn fade_out(&self) -> bool {
        self.control.fade_out()
    }

    pub fn set_fade_out(&self, value: bool) {
        self.control.set_fade_out(value);
    }

    pub fn request_reset(&self) {
        self.control.request_reset();
    }

    pub fn output_level(&self) -> f32 {
        self.control.output_level()
    }

    pub fn stats(&self) -> MicReaderStats {
        self.control.stats()
    }

    /// Fills `out` with mono samples. Realtime-safe: no allocation.
    pub fn read(&mut self, out: &mut [f32]) {
        if self.control.reset.swap(false, Ordering::Relaxed) {
            self.reset_state();
        }
        let want_gain: f32 = if self.control.fade_out() { 0.0 } else { 1.0 };
        let gain_step = 1.0 / Self::FADE_SAMPLES as f32;
        let sample_count = out.len();
        let mut sum_squares: f32 = 0.0;
        let mut i = 0;
        while i < sample_count {
            if self.count.saturating_sub(self.cursor) < 2 {
                self.pull_frame();
            }
            // Hot loop on locals; state is written back before the next pull.
            let samples = &self.buffer;
            let available = self.count;
            let goal = self.target_gain.min(want_gain);
            let mut position = self.cursor;
            let mut direction = self.correcting;
            let mut phase = self.correction_phase;
            let mut since = self.samples_since_correction;
            let mut current_gain = self.gain;
            while i < sample_count && available.saturating_sub(position) >= 2 {
                let mut sample = samples[position];
                if direction != 0 {
                    phase += 1;
                    let weight = phase as f32 / (Self::CORRECTION_CROSSFADE + 1) as f32;
                    sample += weight * (samples[position.wrapping_add_signed(direction)] - sample);
                    if phase == Self::CORRECTION_CROSSFADE {
                        position = position.wrapping_add_signed(direction);
                        direction = 0;
                        since = 0;
                    }
                }
                position += 1;
                since += 1;
                if current_gain < goal {
                    current_gain = goal.min(current_gain + gain_step);
                } else if current_gain > goal {
                    current_gain = goal.max(current_gain - gain_step);
                }
                let value = sample * current_gain;
                out[i] = value;
                sum_squares += value * value;
                i += 1;
            }
            self.cursor = position;
            self.correcting = direction;
            self.correction_phase = phase;
            self.samples_since_correction = since;
            self.gain = current_gain;
        }
        if sample_count > 0 {
            let rms = (sum_squares / sample_count as f32).sqrt();
            self.level = rms.max(self.level * 0.9);
            self.control
                .level_bits
                .store(self.level.to_bits(), Ordering::Relaxed);
        }
    }

    fn reset_state(&mut self) {
        self.cursor = 1;
        self.count = 1;
        self.buffer[0] = 0.0;
        self.gain = 0.0;
        self.target_gain = 0.0;
        self.conceal_run = 0;
        self.has_audio = false;
        self.last_codec = None;
        self.fill_estimate = None;
        self.steady_frames = 0;
        self.correcting = 0;
        self.correction_phase = 0;
        self.correction_direction = 0;
        self.samples_since_correction = 0;
        self.level = 0.0;
        self.last_frame.fill(0.0);
        if let Some(decoder) = self.decoder.as_mut() {
            decoder.reset();
        }
    }

    /// Compacts the buffer (keeping one sample before the cursor) and
    /// appends the next 10 ms frame or its concealment.
    fn pull_frame(&mut self) {
        let keep_from = self.cursor - 1;
        let keep = self.count - keep_from;
        if keep_from > 0 {
            self.buffer.copy_within(keep_from..self.count, 0);
            self.cursor -= keep_from;
            self.count = keep;
        }
        let destination = self.count;
        self.count += Self::FRAME_SAMPLES;

        match (self.source)(&mut self.payload, &mut self.skipped) {
            PlayoutSlot::Frame(frame) => {
                if frame.flags.contains(AudioPacketFlags::DISCONTINUITY)
                    || Some(frame.codec) != self.last_codec
                {
                    if let Some(decoder) = self.decoder.as_mut() {
                        decoder.reset();
                    }
                    self.fill_estimate = None;
                    self.steady_frames = 0;
                }
                self.last_codec = Some(frame.codec);
                if self.decode(&frame, destination) {
                    self.control.played.fetch_add(1, Ordering::Relaxed);
                    self.has_audio = true;
                    self.conceal_run = 0;
                    self.target_gain = 1.0;
                    self.last_frame.copy_from_slice(
                        &self.buffer[destination..destination + Self::FRAME_SAMPLES],
                    );
                    self.steady_frames += 1;
                    self.update_drift_correction();
                } else {
                    self.control.decode_errors.fetch_add(1, Ordering::Relaxed);
                    self.conceal(destination, false);
                }
            }
            // Playout moves past the frame: the fill is not disturbed.
            PlayoutSlot::Lost { .. } => self.conceal(destination, false),
            PlayoutSlot::Underrun => self.conceal(destination, true),
            PlayoutSlot::Buffering => {
                if self.gain > 0.0 || self.target_gain > 0.0 {
                    self.conceal(destination, true);
                } else {
                    self.buffer[destination..destination + Self::FRAME_SAMPLES].fill(0.0);
                }
            }
        }
    }

    fn decode(&mut self, frame: &PlayoutFrame, destination: usize) -> bool {
        let out = &mut self.buffer[destination..destination + Self::FRAME_SAMPLES];
        match frame.codec {
            AudioCodec::Opus => match self.decoder.as_mut() {
                Some(decoder) if frame.byte_count > 0 => {
                    decoder.decode(&self.payload[..frame.byte_count], out) == Self::FRAME_SAMPLES
                }
                _ => false,
            },
            AudioCodec::Pcm16 => {
                let samples = (frame.byte_count / 2).min(Self::FRAME_SAMPLES);
                for (i, sample) in out.iter_mut().enumerate().take(samples) {
                    let value = i16::from_le_bytes([self.payload[i * 2], self.payload[i * 2 + 1]]);
                    *sample = value as f32 / 32768.0;
                }
                out[samples..].fill(0.0);
                samples > 0
            }
        }
    }

    /// One missing frame: PLC (or the previous frame) at full level for the
    /// first one, fading to silence from the second; silence once faded.
    /// `starved`: the buffer ran dry, so the fill estimate starts over.
    fn conceal(&mut self, destination: usize, starved: bool) {
        self.conceal_run += 1;
        if starved {
            self.fill_estimate = None;
            self.steady_frames = 0;
        }
        let out = &mut self.buffer[destination..destination + Self::FRAME_SAMPLES];
        if !self.has_audio {
            out.fill(0.0);
            return;
        }
        self.control.concealed.fetch_add(1, Ordering::Relaxed);
        let concealed_by_decoder = self.last_codec == Some(AudioCodec::Opus)
            && self
                .decoder
                .as_mut()
                .is_some_and(|d| d.conceal(out) == Self::FRAME_SAMPLES);
        if !concealed_by_decoder {
            out.copy_from_slice(&self.last_frame);
        }
        if self.conceal_run >= 2 {
            self.target_gain = 0.0;
        }
    }

    /// Once per decoded frame: smooth the fill and start a one-sample
    /// correction when it leaves the band around the target.
    fn update_drift_correction(&mut self) {
        let (depth, target) = (self.depth_probe)();
        let fill = depth as f64 + (self.count - self.cursor) as f64 / Self::FRAME_SAMPLES as f64;
        let estimate = match self.fill_estimate {
            Some(previous) => previous + Self::FILL_SMOOTHING * (fill - previous),
            None => fill,
        };
        self.fill_estimate = Some(estimate);
        if self.steady_frames < Self::CORRECTION_WARM_UP_FRAMES
            || self.correcting != 0
            || self.samples_since_correction < Self::CORRECTION_SPACING
        {
            return;
        }
        let deviation = estimate - target as f64;
        match self.correction_direction {
            1 if deviation <= Self::DROP_UNTIL => self.correction_direction = 0,
            -1 if deviation >= -Self::INSERT_UNTIL => self.correction_direction = 0,
            0 if deviation > Self::DROP_ABOVE => self.correction_direction = 1,
            0 if deviation < -Self::INSERT_BELOW => self.correction_direction = -1,
            _ => {}
        }
        if self.correction_direction == 0 {
            return;
        }
        // Drop: crossfade into the stream one sample ahead; repeat: into the
        // stream one sample behind.
        self.correcting = self.correction_direction;
        self.correction_phase = 0;
        let shift = self.correction_direction as f64 / Self::FRAME_SAMPLES as f64;
        self.fill_estimate = Some(estimate - shift);
        if self.correction_direction > 0 {
            self.control.dropped.fetch_add(1, Ordering::Relaxed);
        } else {
            self.control.inserted.fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_up_to_whole_10ms_frames() {
        assert_eq!(MicFormat::frames(40.0), 4);
        assert_eq!(MicFormat::frames(45.0), 5);
        assert_eq!(MicFormat::frames(0.0), 1);
        assert_eq!(MicFormat::PCM16_FRAME_BYTES, 960);
    }

    #[test]
    fn mic_jitter_preset_matches_swift() {
        let lan = mic_jitter_config(StreamProfile::Lan);
        assert_eq!(lan.frame_duration, 0.01);
        assert_eq!(
            (
                lan.min_target_frames,
                lan.max_target_frames,
                lan.overflow_frames
            ),
            (4, 12, 18)
        );
        assert_eq!(lan.loss_horizon_frames, Some(7));
        assert_eq!(lan.latency_trim_slack_frames, None);
        let wan = <JitterBufferConfig as MicJitterConfig>::mic(StreamProfile::Wan);
        assert_eq!(
            (
                wan.min_target_frames,
                wan.max_target_frames,
                wan.overflow_frames
            ),
            (8, 30, 40)
        );
        assert_eq!(
            (
                wan.delay_window_seconds,
                wan.safety_margin,
                wan.delay_quantile
            ),
            (20.0, 0.020, 0.99)
        );
    }

    #[test]
    fn decode_rejects_wrong_stream_id_and_zero_samples_per_frame() {
        let datagram = MicDatagram::new(
            AudioCodec::Opus,
            MicDatagramFlags::NONE,
            1,
            480,
            vec![DatagramEntry::new(0, vec![1, 2])],
        );
        let good = datagram.encoded();
        let mut bad = good.clone();
        bad[5] = 0;
        assert_eq!(
            MicDatagram::decode(&bad),
            Err(AudioPacketError::MalformedEntries)
        );
        let mut bad = good.clone();
        bad[20] = 0;
        bad[21] = 0;
        assert_eq!(
            MicDatagram::decode(&bad),
            Err(AudioPacketError::MalformedEntries)
        );
        let mut bad = good.clone();
        bad[6] = 9;
        assert_eq!(
            MicDatagram::decode(&bad),
            Err(AudioPacketError::UnknownCodec(9))
        );
        // Reserved byte 23 is not checked (Swift).
        let mut reserved = good;
        reserved[23] = 0xFF;
        assert!(MicDatagram::decode(&reserved).is_ok());
    }
}
