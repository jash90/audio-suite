//! Payload-agnostic adaptive jitter buffer (port of Swift `JitterBuffer.swift`).
//!
//! Decoding and concealment happen in the caller; this type only reorders,
//! times and accounts for frames. Threading: `insert` from one network
//! thread, `pop` from the audio render thread. The playout state lives behind
//! one short mutex; the delay estimator behind a second one that `pop` never
//! takes. `pop_into` copies into caller buffers and never allocates; a render
//! callback that must never wait uses [`JitterBuffer::try_pop_into`], which
//! only tries the lock. Every blocking lock here asserts (debug builds) that
//! it is not taken inside a `realtime::RealtimeScope`.

use crate::delay_histogram::{DelayHistogram, DelayPercentiles};
use crate::format::AudioFormat;
use crate::packet::{sequence_is_after, AudioCodec, AudioPacket, AudioPacketFlags};
use crate::realtime::assert_may_block;
use crate::redundancy::AudioRedundancy;
use std::sync::{Mutex, MutexGuard, TryLockError};

/// Named latency modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JitterLatencyMode {
    Low,
    Balanced,
    Safe,
}

/// How the adaptive target depth is derived.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetEstimator {
    /// RFC 3550 interarrival jitter × `jitter_multiplier` (legacy).
    Rfc3550,
    /// The `delay_quantile` of the windowed relative delay + `safety_margin`.
    DelayPercentile,
}

/// Tuning parameters. Frame counts are in 5 ms units.
#[derive(Clone, Debug, PartialEq)]
pub struct JitterBufferConfig {
    pub frame_duration: f64,
    pub min_target_frames: usize,
    pub max_target_frames: usize,
    pub jitter_multiplier: f64,
    pub overflow_frames: usize,
    pub target_estimator: TargetEstimator,
    pub delay_quantile: f64,
    pub safety_margin: f64,
    pub delay_window_seconds: f64,
    pub target_fall_hold_seconds: f64,
    pub target_fall_step_seconds: f64,
    pub outage_threshold_seconds: f64,
    pub outage_settle_seconds: f64,
    pub latency_trim_slack_frames: Option<usize>,
    pub latency_trim_window_seconds: f64,
    pub loss_horizon_frames: Option<usize>,
}

impl Default for JitterBufferConfig {
    fn default() -> Self {
        Self {
            frame_duration: AudioFormat::FRAME_DURATION,
            min_target_frames: AudioFormat::frames(40.0),
            max_target_frames: AudioFormat::frames(80.0),
            jitter_multiplier: 3.0,
            overflow_frames: AudioFormat::frames(160.0),
            target_estimator: TargetEstimator::DelayPercentile,
            delay_quantile: 0.99,
            safety_margin: 0.010,
            delay_window_seconds: 10.0,
            target_fall_hold_seconds: 5.0,
            target_fall_step_seconds: 1.0,
            outage_threshold_seconds: 1.0,
            outage_settle_seconds: 0.5,
            latency_trim_slack_frames: Some(AudioFormat::frames(20.0)),
            latency_trim_window_seconds: 0.5,
            loss_horizon_frames: Some(AudioRedundancy::MAX_OFFSET + 2),
        }
    }
}

impl JitterBufferConfig {
    /// Preset for a latency mode.
    pub fn latency(mode: JitterLatencyMode) -> Self {
        let mut c = Self::default();
        let slack_ms = match mode {
            JitterLatencyMode::Low => {
                c.min_target_frames = AudioFormat::frames(20.0);
                c.max_target_frames = AudioFormat::frames(120.0);
                c.delay_quantile = 0.99;
                c.delay_window_seconds = 10.0;
                c.safety_margin = 0.010;
                30.0
            }
            JitterLatencyMode::Balanced => {
                c.min_target_frames = AudioFormat::frames(30.0);
                c.max_target_frames = AudioFormat::frames(300.0);
                c.delay_quantile = 1.0;
                c.delay_window_seconds = 45.0;
                c.safety_margin = 0.010;
                30.0
            }
            JitterLatencyMode::Safe => {
                c.min_target_frames = AudioFormat::frames(80.0);
                c.max_target_frames = AudioFormat::frames(500.0);
                c.delay_quantile = 1.0;
                c.delay_window_seconds = 90.0;
                c.safety_margin = 0.030;
                60.0
            }
        };
        c.overflow_frames = c.max_target_frames + AudioFormat::frames(slack_ms);
        c
    }
}

/// One playout slot (allocating convenience form, see `JitterBuffer::pop`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JitterBufferOutput {
    Packet(AudioPacket),
    Lost { sequence: u32 },
    Underrun,
    Buffering,
}

/// A frame handed out by `pop_into`; its payload was copied into the
/// caller's buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayoutFrame {
    pub sequence: u32,
    pub sample_time: u64,
    pub codec: AudioCodec,
    pub flags: AudioPacketFlags,
    pub byte_count: usize,
    pub skipped_byte_count: usize,
    pub recovered: bool,
    pub skipped_codec: AudioCodec,
    pub frame_slots: usize,
    pub part: usize,
    pub has_skipped: bool,
    pub skipped_frame_slots: usize,
    pub skipped_part: usize,
    pub low_rate_copy: bool,
}

/// What [`JitterBuffer::try_pop_into`] did with the slots its caller missed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CatchUp {
    /// Late frames dropped before the pop.
    pub dropped: usize,
    /// Missed slots still to catch up at the next pop: the next slot started
    /// a multi-slot frame, which is played rather than dropped. Zero when the
    /// buffer is at or below its target (nothing more to catch up).
    pub owed: usize,
}

/// One playout slot from `pop_into`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayoutSlot {
    Frame(PlayoutFrame),
    Lost { sequence: u32 },
    Underrun,
    Buffering,
}

/// Session counters and the current buffer state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JitterBufferStats {
    pub received: usize,
    pub redundant_received: usize,
    pub played: usize,
    pub recovered: usize,
    pub low_rate_recovered: usize,
    pub lost: usize,
    pub late: usize,
    pub redundant_late: usize,
    pub duplicates: usize,
    pub overflow_dropped: usize,
    pub trimmed: usize,
    pub underruns: usize,
    pub underrun_frames: usize,
    pub wait_frames: usize,
    pub rebuffers: usize,
    pub buffering_pops: usize,
    pub depth_frames: usize,
    pub target_frames: usize,
    pub jitter_seconds: f64,
    pub delay_p50_seconds: f64,
    pub delay_p95_seconds: f64,
    pub delay_p99_seconds: f64,
    pub delay_max_seconds: f64,
}

const SLOT_COUNT: usize = 512;
const SLOT_MASK: u32 = (SLOT_COUNT - 1) as u32;
const EMPTY: u8 = 0;
const PRIMARY: u8 = 1;
const REDUNDANT: u8 = 2;

#[derive(PartialEq, Eq, Clone, Copy)]
enum Phase {
    Buffering,
    Playing,
}

struct State {
    config: JitterBufferConfig,
    generation: u64,
    phase: Phase,
    slot_sequence: Vec<u32>,
    slot_kind: Vec<u8>,
    slot_sample_time: Vec<u64>,
    slot_length: Vec<usize>,
    slot_codec: Vec<u8>,
    slot_flags: Vec<u8>,
    slot_span: Vec<u8>,
    slot_part: Vec<u8>,
    slot_low_rate: Vec<bool>,
    payloads: Vec<u8>,
    buffered_count: usize,
    newest_sequence: Option<u32>,
    next_expected: Option<u32>,
    floor_sequence: Option<u32>,
    has_played_once: bool,
    in_underrun: bool,
    waiting: bool,
    grow_frames: usize,
    target: usize,
    consecutive_empty_pops: usize,
    anchor_sequence: Option<u32>,
    anchor_media_time: f64,
    cushion_estimate: f64,
    min_offset_seen: Option<f64>,
    trim_window_pops: usize,
    trim_window_max_depth: usize,
    trim_pending: bool,
    counters: JitterBufferStats,
    overflow_limit: usize,
}

struct Estimator {
    config: JitterBufferConfig,
    generation: u64,
    histogram: DelayHistogram,
    jitter: f64,
    last_arrival: Option<f64>,
    last_media_time: Option<f64>,
    target: usize,
    low_estimate_since: Option<f64>,
    last_target_decrease_at: f64,
    suppress_until: f64,
}

impl Estimator {
    fn new(config: JitterBufferConfig) -> Self {
        let histogram = Self::make_histogram(&config);
        Self {
            target: config.min_target_frames,
            config,
            generation: 0,
            histogram,
            jitter: 0.0,
            last_arrival: None,
            last_media_time: None,
            low_estimate_since: None,
            last_target_decrease_at: f64::NEG_INFINITY,
            suppress_until: f64::NEG_INFINITY,
        }
    }

    fn make_histogram(config: &JitterBufferConfig) -> DelayHistogram {
        DelayHistogram::new(
            config.delay_window_seconds,
            DelayHistogram::capacity_for(config.delay_window_seconds, 1.0 / config.frame_duration),
        )
    }

    fn reset(&mut self, keep_target: bool) {
        self.histogram.reset();
        self.jitter = 0.0;
        self.last_arrival = None;
        self.last_media_time = None;
        self.low_estimate_since = None;
        self.suppress_until = f64::NEG_INFINITY;
        if !keep_target {
            self.target = self.config.min_target_frames;
            self.last_target_decrease_at = f64::NEG_INFINITY;
        }
    }

    /// Feeds one accepted primary and recomputes the target: rises at once,
    /// falls one frame per step after the hold.
    fn observe(&mut self, arrival: f64, media: f64) {
        let config = &self.config;
        if let Some(last) = self.last_arrival.filter(|&l| arrival - l > config.outage_threshold_seconds) {
            let _ = last;
            self.histogram.reset();
            self.low_estimate_since = None;
            self.suppress_until = arrival + config.outage_settle_seconds;
        } else if let (Some(last), Some(last_media)) = (self.last_arrival, self.last_media_time) {
            let deviation = ((arrival - last) - (media - last_media)).abs();
            self.jitter += (deviation - self.jitter) / 16.0;
        }
        self.last_arrival = Some(arrival);
        self.last_media_time = Some(media);
        if arrival < self.suppress_until {
            return;
        }
        self.histogram.record(arrival, media);

        let computed = match config.target_estimator {
            TargetEstimator::Rfc3550 => {
                (config.jitter_multiplier * self.jitter / config.frame_duration).ceil() as i64 + 1
            }
            TargetEstimator::DelayPercentile => {
                let Some(delay) = self.histogram.quantile(config.delay_quantile, arrival) else {
                    return;
                };
                ((delay + config.safety_margin) / config.frame_duration - 1e-9).ceil() as i64
            }
        };
        let clamped =
            computed.clamp(config.min_target_frames as i64, config.max_target_frames as i64) as usize;
        if clamped > self.target {
            self.target = clamped;
            self.low_estimate_since = None;
            return;
        }
        if clamped >= self.target {
            self.low_estimate_since = None;
            return;
        }
        let since = *self.low_estimate_since.get_or_insert(arrival);
        let hold = if config.target_estimator == TargetEstimator::DelayPercentile {
            config.target_fall_hold_seconds
        } else {
            0.0
        };
        if arrival - since >= hold && arrival - self.last_target_decrease_at >= config.target_fall_step_seconds
        {
            self.target = clamped.max(self.target - 1);
            self.last_target_decrease_at = arrival;
        }
    }
}

/// Headroom above the depth kept by a retune that lowers the overflow limit.
fn retune_overflow_slack() -> usize {
    AudioFormat::frames(40.0)
}

/// Adaptive jitter buffer for `AudioPacket` frames.
pub struct JitterBuffer {
    state: Mutex<State>,
    estimator: Mutex<Estimator>,
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    assert_may_block("JitterBuffer");
    // A panic while holding the lock leaves plain data; keep going.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The lock if it is free right now (or poisoned: plain data, keep going).
fn try_guard<T>(m: &Mutex<T>) -> Option<MutexGuard<'_, T>> {
    match m.try_lock() {
        Ok(guard) => Some(guard),
        Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(TryLockError::WouldBlock) => None,
    }
}

impl Default for JitterBuffer {
    fn default() -> Self {
        Self::new(JitterBufferConfig::default())
    }
}

impl JitterBuffer {
    /// Largest frame payload accepted.
    pub const MAX_FRAME_PAYLOAD_BYTES: usize = AudioFormat::MAX_DATAGRAM_BYTES;
    /// Slots in the ring (2.56 s at 5 ms).
    pub const SLOT_COUNT: usize = SLOT_COUNT;

    pub fn new(config: JitterBufferConfig) -> Self {
        assert!(config.overflow_frames < SLOT_COUNT - 16, "overflowFrames exceeds the slot ring");
        let state = State {
            target: config.min_target_frames,
            overflow_limit: config.overflow_frames,
            config: config.clone(),
            generation: 0,
            phase: Phase::Buffering,
            slot_sequence: vec![0; SLOT_COUNT],
            slot_kind: vec![EMPTY; SLOT_COUNT],
            slot_sample_time: vec![0; SLOT_COUNT],
            slot_length: vec![0; SLOT_COUNT],
            slot_codec: vec![0; SLOT_COUNT],
            slot_flags: vec![0; SLOT_COUNT],
            slot_span: vec![1; SLOT_COUNT],
            slot_part: vec![0; SLOT_COUNT],
            slot_low_rate: vec![false; SLOT_COUNT],
            payloads: vec![0; SLOT_COUNT * Self::MAX_FRAME_PAYLOAD_BYTES],
            buffered_count: 0,
            newest_sequence: None,
            next_expected: None,
            floor_sequence: None,
            has_played_once: false,
            in_underrun: false,
            waiting: false,
            grow_frames: 0,
            consecutive_empty_pops: 0,
            anchor_sequence: None,
            anchor_media_time: 0.0,
            cushion_estimate: 0.0,
            min_offset_seen: None,
            trim_window_pops: 0,
            trim_window_max_depth: 0,
            trim_pending: false,
            counters: JitterBufferStats::default(),
        };
        Self { state: Mutex::new(state), estimator: Mutex::new(Estimator::new(config)) }
    }

    // MARK: Insert

    /// Buffers a received frame. `arrival_time` is the receive timestamp in
    /// seconds, injected by the caller.
    pub fn insert(&self, packet: &AudioPacket, arrival_time: f64) {
        let media_time = packet.sample_time as f64 / AudioFormat::SAMPLE_RATE;
        let accepted = guard(&self.state).store(packet, arrival_time, media_time);
        let Some(generation) = accepted else { return };
        let target = {
            let mut est = guard(&self.estimator);
            if est.generation != generation {
                est.generation = generation;
                est.reset(true);
            }
            est.observe(arrival_time, media_time);
            est.target
        };
        let mut state = guard(&self.state);
        if state.generation == generation {
            state.target = target;
        }
    }

    // MARK: Pop

    /// Next playout slot; copies the frame's payload into `payload` (at least
    /// `MAX_FRAME_PAYLOAD_BYTES`) and a trimmed frame into `skipped_payload`.
    /// Call exactly once per frame duration. Does not allocate.
    pub fn pop_into(&self, payload: &mut [u8], skipped_payload: &mut [u8]) -> PlayoutSlot {
        guard(&self.state).pop(payload, skipped_payload)
    }

    /// `pop_into` for a thread that must never wait: `None`, with nothing
    /// popped, when another thread holds the playout lock right now (an
    /// `insert`, a `stats` read, a reset). Never blocks, never allocates.
    ///
    /// `missed`: slots the caller concealed since its last successful pop
    /// because the lock was taken. Their frames are still buffered, one slot
    /// late each; before the pop, up to `missed` of them are dropped while the
    /// buffer is playing above its target and holds them, so a missed pop
    /// does not add 5 ms of latency for good. The first slot of a multi-slot
    /// (20 ms Opus) frame is never dropped: the reader decodes the whole
    /// frame from it. A later part of the frame goes instead, at a following
    /// pop ([`CatchUp::owed`]).
    pub fn try_pop_into(
        &self,
        payload: &mut [u8],
        skipped_payload: &mut [u8],
        missed: usize,
    ) -> Option<(PlayoutSlot, CatchUp)> {
        try_guard(&self.state).map(|mut state| {
            let catch_up = state.catch_up(missed);
            (state.pop(payload, skipped_payload), catch_up)
        })
    }

    /// Holds the playout lock until the returned value is dropped, so a test
    /// can make [`JitterBuffer::try_pop_into`] find it taken.
    #[cfg(any(test, feature = "test-support"))]
    pub fn hold_playout_lock_for_test(&self) -> impl Sized + '_ {
        guard(&self.state)
    }

    /// Allocating convenience form of `pop_into` (tests, tools).
    pub fn pop(&self) -> JitterBufferOutput {
        let mut payload = vec![0u8; Self::MAX_FRAME_PAYLOAD_BYTES];
        let mut skipped = vec![0u8; Self::MAX_FRAME_PAYLOAD_BYTES];
        match self.pop_into(&mut payload, &mut skipped) {
            PlayoutSlot::Frame(f) => JitterBufferOutput::Packet(AudioPacket {
                codec: f.codec,
                flags: f.flags,
                sequence: f.sequence,
                sample_time: f.sample_time,
                payload: payload[..f.byte_count].to_vec(),
                is_redundant: false,
                frame_slots: f.frame_slots,
                copy_payload: None,
                is_low_rate_copy: false,
            }),
            PlayoutSlot::Lost { sequence } => JitterBufferOutput::Lost { sequence },
            PlayoutSlot::Underrun => JitterBufferOutput::Underrun,
            PlayoutSlot::Buffering => JitterBufferOutput::Buffering,
        }
    }

    // MARK: Control

    /// Clears buffered audio and returns to prebuffering.
    pub fn reset(&self) {
        guard(&self.state).reset_playout();
    }

    /// Swaps the configuration and resets the buffered audio.
    pub fn apply_config(&self, config: JitterBufferConfig) {
        assert!(config.overflow_frames < SLOT_COUNT - 16, "overflowFrames exceeds the slot ring");
        {
            let mut est = guard(&self.estimator);
            est.histogram = Estimator::make_histogram(&config);
            est.config = config.clone();
            est.reset(false);
        }
        let mut state = guard(&self.state);
        state.overflow_limit = config.overflow_frames;
        state.target = config.min_target_frames;
        state.config = config;
        state.reset_playout();
    }

    /// Swaps the configuration in place, without a reset or gap.
    pub fn retune(&self, config: JitterBufferConfig) {
        assert!(config.overflow_frames < SLOT_COUNT - 16, "overflowFrames exceeds the slot ring");
        let target = {
            let mut est = guard(&self.estimator);
            let window_changed = est.config.delay_window_seconds != config.delay_window_seconds
                || est.config.frame_duration != config.frame_duration;
            if window_changed {
                est.histogram = Estimator::make_histogram(&config);
            }
            est.target = est.target.max(config.min_target_frames).min(config.max_target_frames);
            est.low_estimate_since = None;
            est.config = config.clone();
            est.target
        };
        let mut state = guard(&self.state);
        let previous = state.overflow_limit;
        state.overflow_limit =
            config.overflow_frames.max(previous.min(state.buffered_count + retune_overflow_slack()));
        state.config = config;
        state.target = target;
    }

    /// Frames buffered and the adaptive target (playout lock only).
    pub fn playout_depth(&self) -> (usize, usize) {
        let s = guard(&self.state);
        (s.buffered_count, s.target)
    }

    pub fn config(&self) -> JitterBufferConfig {
        guard(&self.state).config.clone()
    }

    pub fn stats(&self) -> JitterBufferStats {
        let mut stats = {
            let s = guard(&self.state);
            let mut stats = s.counters.clone();
            stats.depth_frames = s.buffered_count;
            stats.target_frames = s.target;
            stats
        };
        let (jitter, percentiles): (f64, Option<DelayPercentiles>) = {
            let mut est = guard(&self.estimator);
            let now = est.last_arrival.unwrap_or(0.0);
            (est.jitter, est.histogram.percentiles(now))
        };
        stats.jitter_seconds = jitter;
        if let Some(p) = percentiles {
            stats.delay_p50_seconds = p.p50;
            stats.delay_p95_seconds = p.p95;
            stats.delay_p99_seconds = p.p99;
            stats.delay_max_seconds = p.max;
        }
        stats
    }
}

impl State {
    fn store(&mut self, packet: &AudioPacket, arrival: f64, media: f64) -> Option<u64> {
        let sequence = packet.sequence;
        let redundant = packet.is_redundant;
        if !redundant && packet.flags.contains(AudioPacketFlags::DISCONTINUITY) {
            self.reset_playout();
            self.floor_sequence = Some(sequence);
        }
        if redundant {
            self.counters.redundant_received += 1;
        } else {
            self.counters.received += 1;
        }
        if let Some(floor) = self.floor_sequence {
            if sequence_is_after(floor, sequence) {
                self.count_late(redundant);
                return None;
            }
        }
        if !redundant {
            self.anchor_sequence = Some(sequence);
            self.anchor_media_time = media;
            self.update_cushion_estimate(arrival);
        }

        let index = (sequence & SLOT_MASK) as usize;
        let kind = self.slot_kind[index];
        let span = packet.frame_slots.clamp(1, u8::MAX as usize);
        if kind != EMPTY && self.slot_sequence[index] == sequence {
            if redundant {
                return None;
            }
            if kind == REDUNDANT {
                self.slot_kind[index] = PRIMARY;
                if packet.payload.len() <= JitterBuffer::MAX_FRAME_PAYLOAD_BYTES {
                    self.write_slot(index, packet, 0, span);
                }
                for part in 1..span.max(1) {
                    let part_seq = sequence.wrapping_add(part as u32);
                    let part_index = (part_seq & SLOT_MASK) as usize;
                    if self.slot_kind[part_index] == REDUNDANT && self.slot_sequence[part_index] == part_seq {
                        self.slot_kind[part_index] = PRIMARY;
                    }
                }
                return Some(self.generation);
            }
            self.counters.duplicates += 1;
            return None;
        }
        if let Some(expected) = self.next_expected {
            if sequence_is_after(expected, sequence) {
                self.count_late(redundant);
                return if redundant { None } else { Some(self.generation) };
            }
        }
        if packet.payload.len() > JitterBuffer::MAX_FRAME_PAYLOAD_BYTES {
            return None;
        }
        for part in 0..span {
            let slot_seq = sequence.wrapping_add(part as u32);
            let slot_index = (slot_seq & SLOT_MASK) as usize;
            if part > 0 && self.slot_kind[slot_index] != EMPTY && self.slot_sequence[slot_index] == slot_seq {
                continue;
            }
            if !self.occupy(slot_index, slot_seq) {
                continue;
            }
            self.slot_kind[slot_index] = if redundant { REDUNDANT } else { PRIMARY };
            self.write_slot(slot_index, packet, part, span);
            self.buffered_count += 1;
            if self.newest_sequence.map_or(true, |n| sequence_is_after(slot_seq, n)) {
                self.newest_sequence = Some(slot_seq);
            }
        }

        if self.overflow_limit > self.config.overflow_frames {
            self.overflow_limit = self
                .config
                .overflow_frames
                .max(self.overflow_limit.min(self.buffered_count + retune_overflow_slack()));
        }
        if self.buffered_count > self.overflow_limit {
            let keep = self.target;
            self.drop_oldest(keep);
        }
        if redundant {
            None
        } else {
            Some(self.generation)
        }
    }

    /// Frees `index` for `sequence`: false when it holds a newer frame.
    fn occupy(&mut self, index: usize, sequence: u32) -> bool {
        if self.slot_kind[index] == EMPTY {
            return true;
        }
        self.counters.overflow_dropped += 1;
        if !sequence_is_after(sequence, self.slot_sequence[index]) {
            return false;
        }
        self.remove_slot(index);
        true
    }

    fn write_slot(&mut self, index: usize, packet: &AudioPacket, part: usize, span: usize) {
        self.slot_sequence[index] = packet.sequence.wrapping_add(part as u32);
        self.slot_sample_time[index] =
            packet.sample_time.wrapping_add((part * AudioFormat::SAMPLES_PER_FRAME) as u64);
        self.slot_codec[index] = packet.codec as u8;
        self.slot_flags[index] = if part == 0 { packet.flags.0 } else { 0 };
        self.slot_span[index] = span as u8;
        self.slot_part[index] = part as u8;
        self.slot_low_rate[index] = packet.is_redundant && packet.is_low_rate_copy;
        if part != 0 {
            self.slot_length[index] = 0;
            return;
        }
        let len = packet.payload.len();
        self.slot_length[index] = len;
        let start = index * JitterBuffer::MAX_FRAME_PAYLOAD_BYTES;
        self.payloads[start..start + len].copy_from_slice(&packet.payload);
    }

    fn count_late(&mut self, redundant: bool) {
        if redundant {
            self.counters.redundant_late += 1;
        } else {
            self.counters.late += 1;
        }
    }

    fn pop(&mut self, payload: &mut [u8], skipped_payload: &mut [u8]) -> PlayoutSlot {
        if self.phase == Phase::Buffering {
            let deep_enough = self.buffered_count >= self.target;
            let cushioned = self.buffered_count > 0
                && self.cushion_estimate >= self.required_cushion(self.target);
            if !(deep_enough || cushioned) {
                if self.has_played_once {
                    self.counters.buffering_pops += 1;
                }
                return PlayoutSlot::Buffering;
            }
            self.phase = Phase::Playing;
            self.has_played_once = true;
            self.consecutive_empty_pops = 0;
            self.in_underrun = false;
            self.waiting = false;
            self.grow_frames = 0;
            self.reset_trim_window();
            self.next_expected = self.lowest_sequence();
        }

        let Some(mut expected) = self.next_expected else { return PlayoutSlot::Buffering };
        let mut skipped_bytes = 0;
        let mut skipped_codec = AudioCodec::Pcm16;
        let mut has_skipped = false;
        let mut skipped_span = 1;
        let mut skipped_part = 0;
        if self.should_trim(expected) {
            let index = (expected & SLOT_MASK) as usize;
            skipped_bytes = self.copy_out(index, skipped_payload);
            skipped_codec = AudioCodec::from_raw(self.slot_codec[index]).unwrap_or(AudioCodec::Pcm16);
            has_skipped = true;
            skipped_span = self.slot_span[index] as usize;
            skipped_part = self.slot_part[index] as usize;
            self.remove_slot(index);
            self.counters.trimmed += 1;
            expected = expected.wrapping_add(1);
            self.next_expected = Some(expected);
        }

        let index = (expected & SLOT_MASK) as usize;
        if self.slot_kind[index] != EMPTY && self.slot_sequence[index] == expected {
            if self.waiting && self.buffered_count < self.target && self.grow_frames < self.target {
                self.grow_frames += 1;
                self.counters.wait_frames += 1;
                return PlayoutSlot::Underrun;
            }
            self.waiting = false;
            self.grow_frames = 0;
            let recovered = self.slot_kind[index] == REDUNDANT;
            let low_rate = recovered && self.slot_low_rate[index];
            let frame = PlayoutFrame {
                sequence: expected,
                sample_time: self.slot_sample_time[index],
                codec: AudioCodec::from_raw(self.slot_codec[index]).unwrap_or(AudioCodec::Pcm16),
                flags: AudioPacketFlags(self.slot_flags[index]),
                byte_count: self.copy_out(index, payload),
                skipped_byte_count: skipped_bytes,
                recovered,
                skipped_codec,
                frame_slots: self.slot_span[index] as usize,
                part: self.slot_part[index] as usize,
                has_skipped,
                skipped_frame_slots: skipped_span,
                skipped_part,
                low_rate_copy: low_rate,
            };
            self.remove_slot(index);
            self.consecutive_empty_pops = 0;
            self.in_underrun = false;
            self.counters.played += 1;
            if recovered {
                self.counters.recovered += 1;
            }
            if low_rate {
                self.counters.low_rate_recovered += 1;
            }
            self.next_expected = Some(expected.wrapping_add(1));
            return PlayoutSlot::Frame(frame);
        }

        let beyond_horizon = self.config.loss_horizon_frames.is_some_and(|horizon| {
            self.newest_sequence.is_some_and(|newest| {
                sequence_is_after(newest, expected.wrapping_add(horizon as u32).wrapping_sub(1))
            })
        });
        if self.buffered_count > 0 && (self.buffered_count >= self.target || beyond_horizon) {
            self.waiting = false;
            self.grow_frames = 0;
            self.counters.lost += 1;
            self.consecutive_empty_pops = 0;
            self.in_underrun = false;
            self.next_expected = Some(expected.wrapping_add(1));
            return PlayoutSlot::Lost { sequence: expected };
        }

        self.waiting = true;
        if self.buffered_count == 0 {
            if !self.in_underrun {
                self.in_underrun = true;
                self.counters.underruns += 1;
            }
            self.counters.underrun_frames += 1;
            self.consecutive_empty_pops += 1;
            if self.consecutive_empty_pops >= self.config.max_target_frames {
                self.phase = Phase::Buffering;
                self.counters.rebuffers += 1;
                self.consecutive_empty_pops = 0;
                self.in_underrun = false;
                self.reset_trim_window();
            }
        } else {
            self.counters.wait_frames += 1;
            self.consecutive_empty_pops = 0;
        }
        PlayoutSlot::Underrun
    }

    /// Drops up to `missed` next slots, the frames of pops the caller missed
    /// (see `JitterBuffer::try_pop_into`): only while playing, not waiting
    /// out an underrun, above the target, and the next slot is buffered. Stops
    /// before the first slot of a multi-slot frame and owes the rest.
    fn catch_up(&mut self, missed: usize) -> CatchUp {
        let mut dropped = 0;
        while dropped < missed && self.phase == Phase::Playing && !self.waiting && self.buffered_count > self.target {
            let Some(expected) = self.next_expected else { break };
            if !self.holds(expected) {
                break;
            }
            let index = (expected & SLOT_MASK) as usize;
            if self.slot_span[index] > 1 && self.slot_part[index] == 0 {
                return CatchUp { dropped, owed: missed - dropped };
            }
            self.remove_slot(index);
            self.next_expected = Some(expected.wrapping_add(1));
            dropped += 1;
        }
        CatchUp { dropped, owed: 0 }
    }

    fn should_trim(&mut self, expected: u32) -> bool {
        let Some(slack) = self.config.latency_trim_slack_frames else { return false };
        self.trim_window_max_depth = self.trim_window_max_depth.max(self.buffered_count);
        self.trim_window_pops += 1;
        if self.trim_window_pops as f64 * self.config.frame_duration
            >= self.config.latency_trim_window_seconds - 1e-9
        {
            if self.trim_window_max_depth > self.target + slack {
                self.trim_pending = true;
            }
            self.trim_window_pops = 0;
            self.trim_window_max_depth = 0;
        }
        if !(self.trim_pending
            && self.buffered_count > self.target
            && self.holds(expected)
            && self.holds(expected.wrapping_add(1)))
        {
            return false;
        }
        self.trim_pending = false;
        true
    }

    fn holds(&self, sequence: u32) -> bool {
        let index = (sequence & SLOT_MASK) as usize;
        self.slot_kind[index] != EMPTY && self.slot_sequence[index] == sequence
    }

    fn copy_out(&self, index: usize, buffer: &mut [u8]) -> usize {
        let count = self.slot_length[index].min(buffer.len());
        let start = index * JitterBuffer::MAX_FRAME_PAYLOAD_BYTES;
        buffer[..count].copy_from_slice(&self.payloads[start..start + count]);
        count
    }

    fn remove_slot(&mut self, index: usize) {
        if self.slot_kind[index] == EMPTY {
            return;
        }
        self.slot_kind[index] = EMPTY;
        self.buffered_count -= 1;
    }

    fn drop_oldest(&mut self, keeping: usize) {
        let Some(mut sequence) = self.lowest_sequence() else { return };
        let mut steps = 0;
        while self.buffered_count > keeping && steps < SLOT_COUNT {
            let index = (sequence & SLOT_MASK) as usize;
            if self.holds(sequence) {
                self.remove_slot(index);
                self.counters.overflow_dropped += 1;
            }
            sequence = sequence.wrapping_add(1);
            steps += 1;
        }
        if let Some(expected) = self.next_expected {
            if sequence_is_after(sequence, expected) {
                self.next_expected = Some(sequence);
            }
        }
    }

    fn reset_trim_window(&mut self) {
        self.trim_window_pops = 0;
        self.trim_window_max_depth = 0;
        self.trim_pending = false;
    }

    fn required_cushion(&self, target: usize) -> f64 {
        target.saturating_sub(1) as f64 * self.config.frame_duration
    }

    fn update_cushion_estimate(&mut self, arrival: f64) {
        let Some(anchor) = self.anchor_sequence else { return };
        let current = arrival - self.anchor_media_time;
        if self.min_offset_seen.map_or(true, |m| current < m) {
            self.min_offset_seen = Some(current);
        }
        let reference =
            if self.phase == Phase::Playing { self.next_expected } else { self.lowest_sequence() };
        let Some(reference) = reference else { return };
        let offset = reference.wrapping_sub(anchor) as i32 as f64;
        let reference_media = self.anchor_media_time + offset * self.config.frame_duration;
        self.cushion_estimate = arrival - reference_media - self.min_offset_seen.unwrap_or(current);
    }

    fn lowest_sequence(&self) -> Option<u32> {
        let mut lowest: Option<u32> = None;
        for index in 0..SLOT_COUNT {
            if self.slot_kind[index] == EMPTY {
                continue;
            }
            let s = self.slot_sequence[index];
            lowest = Some(match lowest {
                Some(current) if !sequence_is_after(current, s) => current,
                _ => s,
            });
        }
        lowest
    }

    fn reset_playout(&mut self) {
        self.slot_kind.fill(EMPTY);
        self.buffered_count = 0;
        self.newest_sequence = None;
        self.generation += 1;
        self.next_expected = None;
        self.floor_sequence = None;
        self.phase = Phase::Buffering;
        self.in_underrun = false;
        self.waiting = false;
        self.grow_frames = 0;
        self.consecutive_empty_pops = 0;
        self.anchor_sequence = None;
        self.anchor_media_time = 0.0;
        self.cushion_estimate = 0.0;
        self.min_offset_seen = None;
        self.reset_trim_window();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::realtime::RealtimeScope;

    fn packet(sequence: u32) -> AudioPacket {
        AudioPacket::new(AudioCodec::Pcm16, sequence, u64::from(sequence) * 240, vec![1; 960])
    }

    fn buffers() -> (Vec<u8>, Vec<u8>) {
        (vec![0; JitterBuffer::MAX_FRAME_PAYLOAD_BYTES], vec![0; JitterBuffer::MAX_FRAME_PAYLOAD_BYTES])
    }

    #[test]
    fn try_pop_gives_up_while_the_lock_is_held_and_pops_nothing() {
        let buffer = JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Low));
        for sequence in 0..20 {
            buffer.insert(&packet(sequence), f64::from(sequence) * 0.005);
        }
        let (mut payload, mut skipped) = buffers();
        let depth = buffer.playout_depth().0;
        {
            let _held = buffer.hold_playout_lock_for_test();
            assert_eq!(buffer.try_pop_into(&mut payload, &mut skipped, 0), None);
        }
        assert_eq!(buffer.playout_depth().0, depth, "a failed try pops nothing");
        let mut frames = 0;
        for _ in 0..20 {
            if let Some((PlayoutSlot::Frame(_), _)) = buffer.try_pop_into(&mut payload, &mut skipped, 0) {
                frames += 1;
            }
        }
        assert!(frames > 0, "the free lock is taken");
    }

    #[test]
    fn missed_pops_are_caught_up_only_above_the_target() {
        let buffer = JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Low));
        for sequence in 0..40 {
            buffer.insert(&packet(sequence), f64::from(sequence) * 0.005);
        }
        let (mut payload, mut skipped) = buffers();
        let first = match buffer.try_pop_into(&mut payload, &mut skipped, 0) {
            Some((PlayoutSlot::Frame(frame), _)) => frame.sequence,
            other => panic!("expected a frame: {other:?}"),
        };
        let (depth, target) = buffer.playout_depth();
        assert!(depth > target + 2, "deep enough to catch up: {depth} / {target}");
        // Two missed pops: their frames are dropped, the third one plays.
        match buffer.try_pop_into(&mut payload, &mut skipped, 2) {
            Some((PlayoutSlot::Frame(frame), CatchUp { dropped: 2, owed: 0 })) => assert_eq!(frame.sequence, first + 3),
            other => panic!("expected a caught-up frame: {other:?}"),
        }
        // Down at the target nothing more is dropped, whatever is owed.
        while buffer.playout_depth().0 > buffer.playout_depth().1 {
            buffer.try_pop_into(&mut payload, &mut skipped, 0);
        }
        let owed_five = buffer.try_pop_into(&mut payload, &mut skipped, 5);
        assert!(matches!(owed_five, Some((_, CatchUp { dropped: 0, owed: 0 }))));
    }

    #[test]
    fn catching_up_keeps_the_first_part_of_a_multi_slot_frame() {
        let buffer = JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Low));
        let frame = |sequence: u32| {
            let mut packet = AudioPacket::new(AudioCodec::Opus, sequence, u64::from(sequence) * 240, vec![7; 200]);
            packet.frame_slots = 4;
            packet
        };
        for group in 0..12 {
            buffer.insert(&frame(group * 4), f64::from(group) * 0.02);
        }
        let (mut payload, mut skipped) = buffers();
        // Pop to the end of a frame, so the next slot is a frame's part 0.
        loop {
            match buffer.try_pop_into(&mut payload, &mut skipped, 0) {
                Some((PlayoutSlot::Frame(f), _)) if f.part == 3 => break,
                Some(_) => {}
                None => unreachable!(),
            }
        }
        let (depth, target) = buffer.playout_depth();
        assert!(depth > target + 2, "deep enough to catch up: {depth} / {target}");
        // One missed slot: part 0 plays, the debt is kept ...
        match buffer.try_pop_into(&mut payload, &mut skipped, 1) {
            Some((PlayoutSlot::Frame(f), CatchUp { dropped: 0, owed: 1 })) => assert_eq!(f.part, 0),
            other => panic!("part 0 must play: {other:?}"),
        }
        // ... and part 1 is dropped at the next pop instead.
        match buffer.try_pop_into(&mut payload, &mut skipped, 1) {
            Some((PlayoutSlot::Frame(f), CatchUp { dropped: 1, owed: 0 })) => assert_eq!(f.part, 2),
            other => panic!("part 1 must be dropped: {other:?}"),
        }
    }

    #[test]
    fn try_pop_recovers_a_poisoned_lock() {
        let buffer = std::sync::Arc::new(JitterBuffer::default());
        let poisoner = std::sync::Arc::clone(&buffer);
        let _ = std::thread::spawn(move || {
            let _held = poisoner.hold_playout_lock_for_test();
            panic!("poison the playout lock");
        })
        .join();
        let (mut payload, mut skipped) = buffers();
        let popped = buffer.try_pop_into(&mut payload, &mut skipped, 0);
        assert_eq!(popped, Some((PlayoutSlot::Buffering, CatchUp::default())));
    }

    #[test]
    fn try_pop_is_allowed_inside_a_realtime_scope() {
        let buffer = JitterBuffer::default();
        let (mut payload, mut skipped) = buffers();
        let _scope = RealtimeScope::enter();
        assert!(buffer.try_pop_into(&mut payload, &mut skipped, 0).is_some());
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "blocking lock `JitterBuffer` taken on the realtime path")]
    fn the_blocking_pop_inside_a_realtime_scope_panics() {
        let buffer = JitterBuffer::default();
        let (mut payload, mut skipped) = buffers();
        let _scope = RealtimeScope::enter();
        buffer.pop_into(&mut payload, &mut skipped);
    }
}
