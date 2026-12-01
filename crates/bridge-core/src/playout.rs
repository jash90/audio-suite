//! The receiver's playout reader: arbitrary-size reads of interleaved stereo
//! f32 samples from the jitter buffer's 5 ms playout slots.
//!
//! Port of Swift `PCMFrameReader.swift` (`ConcealmentStats`, `PlayoutStream`,
//! `PCMFrameReader`). Opus frames are decoded through the `PlayoutDecoder`
//! trait, implemented outside this crate (bridge-opus is not a dependency).
//! Checked sample for sample against the Swift reader by
//! `tests/swift_playout.rs`.

use crate::{AudioCodec, AudioFormat, AudioPacketFlags, JitterBuffer, PlayoutFrame, PlayoutSlot};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;

/// Concealment counters of a `PcmFrameReader`, for the stats line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConcealmentStats {
    /// Playout slots synthesized instead of played (losses, underrun waits,
    /// mid-stream buffering), counted once audio has started.
    pub concealed_frames: usize,
    /// Concealment events: transitions from real audio into concealment.
    pub concealments: usize,
    /// Concealments that ran long enough to fade all the way to silence.
    pub fade_outs: usize,
    /// Resumes into real audio after concealment or silence (crossfaded or
    /// faded in).
    pub fade_ins: usize,
    /// Splices inside real audio (latency trim, overflow resync, codec
    /// switch) that were crossfaded.
    pub crossfades: usize,
    /// Slots synthesized by Opus packet-loss concealment.
    pub opus_plc_frames: usize,
    /// Frames whose payload could not be decoded (concealed instead).
    pub decode_errors: usize,
}

/// The codec and frame size of the stream being played, for the UI
/// (`bridge_proto::quality::StreamQuality::receiver_description` turns it
/// into "Opus 96 kbit/s · 20 ms").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayoutStream {
    pub codec: AudioCodec,
    /// Payload bytes of the last frame played (a primary, not a copy).
    pub payload_bytes: usize,
    /// 5 ms slots of that frame (4 = 20 ms).
    pub frame_slots: usize,
}

/// The stereo Opus decoder the reader uses (Swift `OpusDecoderBox`), 48 kHz,
/// interleaved. Implemented outside this crate, over bridge-opus. Must not
/// allocate or lock: it runs on the render thread.
pub trait PlayoutDecoder: Send {
    /// Decodes one packet of up to `max_frames` samples per channel into
    /// `out` (interleaved, at least `2 × max_frames` long). Returns the
    /// samples per channel decoded; 0 on error.
    fn decode(&mut self, packet: &[u8], out: &mut [f32], max_frames: usize) -> usize;
    /// Packet-loss concealment for one missing 5 ms frame (240 samples per
    /// channel) into `out`. Returns the samples per channel produced; 0 on
    /// error.
    fn conceal(&mut self, out: &mut [f32]) -> usize;
    /// Forgets all previous frames: the next packet starts a new stream.
    fn reset(&mut self);
}

/// Most 5 ms slots one Opus frame covers (20 ms; Swift
/// `OpusSettings.maxFrameSlots`).
pub const MAX_FRAME_SLOTS: usize = 4;

const CHANNELS: usize = AudioFormat::CHANNEL_COUNT;
/// Sample frames per playout slot (240 = 5 ms).
const SLOT_FRAMES: usize = AudioFormat::SAMPLES_PER_FRAME;
const SLOT_SAMPLES: usize = SLOT_FRAMES * CHANNELS;
/// Output history kept for the concealment loop (42.7 ms).
const HISTORY_FRAMES: usize = 2_048;
/// Loop length range (10–20 ms), searched by autocorrelation.
const MIN_LOOP_FRAMES: usize = 480;
const MAX_LOOP_FRAMES: usize = 960;
/// Blend at the loop seam and offset correction at the join (2 ms).
const SEAM_FRAMES: usize = 96;
/// Decimation factor of the loop search.
const DECIMATION: usize = 4;
/// Correlation window of the decimated search (5 ms).
const SEARCH_WINDOW: usize = 60;
/// `PlayoutStream` codec slot: no frame played yet.
const NO_CODEC: u8 = u8::MAX;

/// Counters and readouts of a reader, shared with other threads (relaxed
/// atomics, like Swift's).
#[derive(Debug)]
pub struct PlayoutReaderShared {
    pending_samples: AtomicUsize,
    concealed_frames: AtomicUsize,
    concealments: AtomicUsize,
    fade_outs: AtomicUsize,
    fade_ins: AtomicUsize,
    crossfades: AtomicUsize,
    opus_plc_frames: AtomicUsize,
    decode_errors: AtomicUsize,
    last_codec: AtomicU8,
    last_payload_bytes: AtomicUsize,
    last_frame_slots: AtomicUsize,
}

impl Default for PlayoutReaderShared {
    fn default() -> Self {
        Self {
            pending_samples: AtomicUsize::new(0),
            concealed_frames: AtomicUsize::new(0),
            concealments: AtomicUsize::new(0),
            fade_outs: AtomicUsize::new(0),
            fade_ins: AtomicUsize::new(0),
            crossfades: AtomicUsize::new(0),
            opus_plc_frames: AtomicUsize::new(0),
            decode_errors: AtomicUsize::new(0),
            last_codec: AtomicU8::new(NO_CODEC),
            last_payload_bytes: AtomicUsize::new(0),
            last_frame_slots: AtomicUsize::new(1),
        }
    }
}

fn bump(counter: &AtomicUsize) {
    counter.fetch_add(1, Ordering::Relaxed);
}

impl PlayoutReaderShared {
    /// Fraction of the in-flight playout frame (0..<1, in frames) not yet
    /// rendered: the "partially played frame" part of the buffer-depth
    /// readout.
    pub fn partially_played_frames(&self) -> f64 {
        self.pending_samples.load(Ordering::Relaxed) as f64 / SLOT_SAMPLES as f64
    }

    /// Concealment counters since creation (relaxed snapshot).
    pub fn stats(&self) -> ConcealmentStats {
        ConcealmentStats {
            concealed_frames: self.concealed_frames.load(Ordering::Relaxed),
            concealments: self.concealments.load(Ordering::Relaxed),
            fade_outs: self.fade_outs.load(Ordering::Relaxed),
            fade_ins: self.fade_ins.load(Ordering::Relaxed),
            crossfades: self.crossfades.load(Ordering::Relaxed),
            opus_plc_frames: self.opus_plc_frames.load(Ordering::Relaxed),
            decode_errors: self.decode_errors.load(Ordering::Relaxed),
        }
    }

    /// Codec and frame size of the last frame played; `None` before the
    /// first (relaxed snapshot).
    pub fn stream(&self) -> Option<PlayoutStream> {
        AudioCodec::from_raw(self.last_codec.load(Ordering::Relaxed)).map(|codec| PlayoutStream {
            codec,
            payload_bytes: self.last_payload_bytes.load(Ordering::Relaxed),
            frame_slots: self.last_frame_slots.load(Ordering::Relaxed),
        })
    }
}

/// What generates concealment samples.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConcealSource {
    /// Loop of the output history (PCM16 streams).
    Loop,
    /// The Opus decoder's packet-loss concealment.
    OpusPlc,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Silence (start, after a reset, or after concealment decayed).
    Silent,
    /// The last slot was real audio.
    Audio,
    /// The concealment generator is running.
    Concealing,
}

/// How a frame joins the output before it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Join {
    /// Continues the previous frame exactly.
    AsIs,
    /// From silence: 5 ms fade-in.
    FadeIn,
    /// After a trimmed frame: crossfade from the skipped frame.
    Trim,
    /// Crossfade from a continuation of the old stream (`scratch`).
    Continuation,
    /// After Opus PLC of the same stream: the decoded frame continues the
    /// PLC signal, only the concealment gain ramps back to 1.
    RampFromPlc,
}

/// Serves arbitrary-size reads of interleaved stereo f32 samples from the
/// jitter buffer's 5 ms playout slots, decoding PCM16 and Opus (per frame,
/// following each frame's codec) and concealing every gap so that the output
/// never jumps: no step between audio and silence, no hard splice.
///
/// `S` supplies the next playout slot, copying the payload (and a trimmed
/// predecessor's payload) into the given buffers, exactly like
/// `JitterBuffer::pop_into`; it is called exactly once per slot consumed.
///
/// Realtime contract: all storage is preallocated by `new`; `read` performs
/// no allocation and takes no locks of its own (the source, the jitter
/// buffer's `pop_into`, copies the payload under its short lock). Owned by
/// the render thread; the counters are read from any thread through
/// `shared()`.
///
/// 20 ms Opus frames occupy four consecutive slots: the frame is decoded
/// whole (960 samples) when its first slot comes up and the next three slots
/// are served from that block. A missing slot is concealed by Opus PLC 5 ms
/// at a time.
///
/// Playout rules, one slot at a time:
/// - a frame continuing the previous one is played as is;
/// - a frame after the latency trim skipped its predecessor is crossfaded
///   from the skipped frame over the whole 5 ms slot;
/// - a frame after any other skip (overflow resync), or of another codec or
///   a restarted Opus stream, is crossfaded from a continuation of the old
///   stream over 5 ms;
/// - a loss / underrun / buffering slot after audio starts concealment.
///   PCM16: the last 10–20 ms of output are looped (loop length chosen by
///   autocorrelation, loop seam blended), joined to the last output sample
///   with a 2 ms offset correction, held at full level for 10 ms and then
///   faded to silence with a raised cosine over 40 ms. Opus: the decoder's
///   own PLC continues the signal, at full level for 20 ms and then under
///   the same 40 ms fade;
/// - the first frame after concealment is crossfaded from the (still
///   running) concealment over 5 ms; after Opus PLC only the fade gain ramps
///   back to 1; after silence it fades in over 5 ms.
pub struct PcmFrameReader<S> {
    source: S,
    decoder: Option<Box<dyn PlayoutDecoder>>,
    shared: Arc<PlayoutReaderShared>,

    // Preallocated buffers (render thread only).
    current: Box<[f32]>,
    skipped_frame: Box<[f32]>,
    scratch: Box<[f32]>,
    payload: Box<[u8]>,
    skipped_payload: Box<[u8]>,
    history: Box<[f32]>,
    loop_samples: Box<[f32]>,
    decimated: Box<[f32]>,
    fade_table: Box<[f32]>,
    seam_table: Box<[f32]>,
    decay_table: Box<[f32]>,
    /// The decoded multi-slot frame being served (up to 20 ms).
    block: Box<[f32]>,

    mode: Mode,
    has_started: bool,
    /// Sequence of the last frame played, while `mode == Audio`.
    previous_sequence: Option<u32>,
    /// Interleaved samples of `current` already served; `SLOT_SAMPLES` when
    /// no slot is loaded, so the next read pops a fresh one.
    cursor: usize,
    current_is_audio: bool,
    /// Next write position in the history ring (sample frames).
    history_write: usize,
    loop_length: usize,
    loop_phase: usize,
    conceal_position: usize,
    correction_left: f32,
    correction_right: f32,
    conceal_source: ConcealSource,
    /// Full-level part of the running concealment (loop or Opus hold).
    hold_frames: usize,
    /// Codec of the last frame decoded (`None` before the first): the stream
    /// the Opus decoder state belongs to.
    stream_codec: Option<AudioCodec>,
    /// `block` holds the decoded frame whose first slot is `block_base`,
    /// `block_slots` slots long.
    block_valid: bool,
    block_base: u32,
    block_slots: usize,
}

/// Raised-cosine rise 0 → 1 with zero slope at both ends (f64 like Swift's
/// `cos(Double)`, stored as f32).
fn rise(i: usize, length: usize) -> f32 {
    (0.5 - 0.5 * (std::f64::consts::PI * (i as f64 + 0.5) / length as f64).cos()) as f32
}

impl<S> PcmFrameReader<S>
where
    S: FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot,
{
    /// Fade-in / resume / splice crossfade length: one whole slot (5 ms).
    pub const FADE_FRAMES: usize = SLOT_FRAMES;
    /// Loop concealment (PCM16) holds full level for 10 ms …
    pub const CONCEAL_HOLD_FRAMES: usize = 480;
    /// … Opus PLC for 20 ms (it is a real continuation, not a loop) …
    pub const OPUS_CONCEAL_HOLD_FRAMES: usize = 960;
    /// … then both fade to silence over 40 ms (50 / 60 ms of concealment).
    pub const CONCEAL_DECAY_FRAMES: usize = 1_920;

    /// A reader pulling slots from `source`. Without a decoder (`None`),
    /// Opus frames are concealed.
    pub fn new(source: S, decoder: Option<Box<dyn PlayoutDecoder>>) -> Self {
        Self::with_shared(source, decoder, Arc::new(PlayoutReaderShared::default()))
    }

    /// A reader that reports into existing `shared` readouts, so a reader
    /// rebuilt after its owner lost the old one keeps counting where the old
    /// one stopped.
    pub fn with_shared(source: S, decoder: Option<Box<dyn PlayoutDecoder>>, shared: Arc<PlayoutReaderShared>) -> Self {
        let zeros = |n: usize| vec![0f32; n].into_boxed_slice();
        Self {
            source,
            decoder,
            shared,
            current: zeros(SLOT_SAMPLES),
            skipped_frame: zeros(SLOT_SAMPLES),
            scratch: zeros(SLOT_SAMPLES),
            payload: vec![0u8; JitterBuffer::MAX_FRAME_PAYLOAD_BYTES].into_boxed_slice(),
            skipped_payload: vec![0u8; JitterBuffer::MAX_FRAME_PAYLOAD_BYTES].into_boxed_slice(),
            history: zeros(HISTORY_FRAMES * CHANNELS),
            loop_samples: zeros(MAX_LOOP_FRAMES * CHANNELS),
            decimated: zeros(HISTORY_FRAMES / DECIMATION),
            fade_table: (0..Self::FADE_FRAMES).map(|i| rise(i, Self::FADE_FRAMES)).collect(),
            seam_table: (0..SEAM_FRAMES).map(|i| rise(i, SEAM_FRAMES)).collect(),
            decay_table: (0..Self::CONCEAL_DECAY_FRAMES)
                .map(|i| 1.0 - rise(i, Self::CONCEAL_DECAY_FRAMES))
                .collect(),
            block: zeros(SLOT_SAMPLES * MAX_FRAME_SLOTS),
            mode: Mode::Silent,
            has_started: false,
            previous_sequence: None,
            cursor: SLOT_SAMPLES,
            current_is_audio: false,
            history_write: 0,
            loop_length: MIN_LOOP_FRAMES,
            loop_phase: 0,
            conceal_position: 0,
            correction_left: 0.0,
            correction_right: 0.0,
            conceal_source: ConcealSource::Loop,
            hold_frames: Self::CONCEAL_HOLD_FRAMES,
            stream_codec: None,
            block_valid: false,
            block_base: 0,
            block_slots: 0,
        }
    }

    /// The counters and readouts, for other threads.
    pub fn shared(&self) -> Arc<PlayoutReaderShared> {
        Arc::clone(&self.shared)
    }

    /// Concealment counters since creation (relaxed snapshot).
    pub fn stats(&self) -> ConcealmentStats {
        self.shared.stats()
    }

    /// Codec and frame size of the last frame played; `None` before the first.
    pub fn stream(&self) -> Option<PlayoutStream> {
        self.shared.stream()
    }

    /// Fraction of the in-flight playout frame not yet rendered.
    pub fn partially_played_frames(&self) -> f64 {
        self.shared.partially_played_frames()
    }

    /// Fills all of `destination` with interleaved samples from the playout
    /// stream, popping a new slot whenever the current one is exhausted.
    /// Never runs dry: gaps are concealed or silent. Does not allocate.
    pub fn read(&mut self, destination: &mut [f32]) {
        let sample_count = destination.len();
        let mut served = 0;
        while served < sample_count {
            if self.cursor >= SLOT_SAMPLES {
                self.advance();
            }
            let chunk = (sample_count - served).min(SLOT_SAMPLES - self.cursor);
            destination[served..served + chunk].copy_from_slice(&self.current[self.cursor..self.cursor + chunk]);
            self.cursor += chunk;
            served += chunk;
        }
        let pending = if self.current_is_audio && self.cursor < SLOT_SAMPLES { SLOT_SAMPLES - self.cursor } else { 0 };
        self.shared.pending_samples.store(pending, Ordering::Relaxed);
    }

    /// Discards the in-flight frame and the concealment state before a fresh
    /// run (with the render thread stopped). The next audio fades in.
    pub fn reset(&mut self) {
        self.cursor = SLOT_SAMPLES;
        self.current_is_audio = false;
        self.mode = Mode::Silent;
        self.previous_sequence = None;
        self.block_valid = false;
        self.history.fill(0.0);
        self.history_write = 0;
        self.shared.pending_samples.store(0, Ordering::Relaxed);
    }

    // MARK: - Slot processing (render thread)

    fn advance(&mut self) {
        self.cursor = 0;
        // Moving the buffers out and back swaps pointers; no allocation.
        let mut payload = std::mem::take(&mut self.payload);
        let mut skipped_payload = std::mem::take(&mut self.skipped_payload);
        match (self.source)(&mut payload, &mut skipped_payload) {
            PlayoutSlot::Frame(frame) => self.play(&frame, &payload, &skipped_payload),
            _ => self.conceal(),
        }
        self.payload = payload;
        self.skipped_payload = skipped_payload;
        self.append_current_to_history();
    }

    fn play(&mut self, frame: &PlayoutFrame, payload: &[u8], skipped_payload: &[u8]) {
        // A fresh Opus stream (codec switch, or a sender restart) needs a
        // fresh decoder; either way the old stream's state does not continue.
        let restarts_opus = frame.codec == AudioCodec::Opus
            && (self.stream_codec != Some(AudioCodec::Opus) || frame.flags.contains(AudioPacketFlags::DISCONTINUITY));
        let switches_stream =
            self.stream_codec.is_some() && (Some(frame.codec) != self.stream_codec || restarts_opus);

        let join = match self.mode {
            Mode::Silent => Join::FadeIn,
            Mode::Audio => match self.previous_sequence {
                Some(previous)
                    if frame.has_skipped
                        && frame.sequence == previous.wrapping_add(2)
                        && !switches_stream
                        && frame.skipped_codec == frame.codec =>
                {
                    Join::Trim
                }
                Some(previous) if frame.sequence == previous.wrapping_add(1) && !switches_stream => Join::AsIs,
                _ => Join::Continuation,
            },
            Mode::Concealing => {
                if self.conceal_source == ConcealSource::OpusPlc && frame.codec == AudioCodec::Opus && !restarts_opus {
                    Join::RampFromPlc
                } else {
                    Join::Continuation
                }
            }
        };

        // The continuation is generated BEFORE the new frame is decoded: an
        // Opus PLC continuation must come from the old decoder state.
        if join == Join::Continuation {
            if self.mode == Mode::Audio {
                self.start_concealment();
            }
            let mut scratch = std::mem::take(&mut self.scratch);
            self.generate(&mut scratch, Self::FADE_FRAMES);
            self.scratch = scratch;
        }
        if restarts_opus {
            if let Some(decoder) = self.decoder.as_mut() {
                decoder.reset();
            }
        }
        if join == Join::Trim {
            let mut skipped = std::mem::take(&mut self.skipped_frame);
            let ok = self.render(
                frame.skipped_codec,
                skipped_payload,
                frame.skipped_byte_count,
                frame.sequence.wrapping_sub(1),
                frame.skipped_frame_slots,
                frame.skipped_part,
                &mut skipped,
            );
            if !ok {
                // The skipped frame continues the last output exactly; when
                // it cannot be decoded, conceal it instead (Opus: PLC, which
                // keeps the decoder in step).
                bump(&self.shared.decode_errors);
                self.start_concealment();
                self.generate(&mut skipped, Self::FADE_FRAMES);
            }
            self.skipped_frame = skipped;
        }
        let mut current = std::mem::take(&mut self.current);
        let ok = self.render(
            frame.codec,
            payload,
            frame.byte_count,
            frame.sequence,
            frame.frame_slots,
            frame.part,
            &mut current,
        );
        self.current = current;
        if !ok {
            bump(&self.shared.decode_errors);
            if restarts_opus {
                // The decoder was just reset: its PLC would be silence, so
                // conceal from the output history instead.
                self.stream_codec = None;
            }
            self.conceal();
            return;
        }
        self.stream_codec = Some(frame.codec);

        match join {
            Join::AsIs => {}
            Join::FadeIn => {
                for i in 0..Self::FADE_FRAMES {
                    let gain = self.fade_table[i];
                    self.current[2 * i] *= gain;
                    self.current[2 * i + 1] *= gain;
                }
                if self.has_started {
                    bump(&self.shared.fade_ins);
                }
            }
            Join::Trim => {
                // Latency trim: the skipped frame continues the last output
                // exactly; crossfade it into this one across the slot.
                Self::crossfade(&mut self.current, &self.skipped_frame, &self.fade_table);
                bump(&self.shared.crossfades);
            }
            Join::Continuation => {
                Self::crossfade(&mut self.current, &self.scratch, &self.fade_table);
                if self.mode == Mode::Audio {
                    bump(&self.shared.crossfades);
                } else {
                    bump(&self.shared.fade_ins);
                }
            }
            Join::RampFromPlc => {
                let gain = self.envelope_gain(self.conceal_position);
                if gain < 1.0 {
                    for i in 0..Self::FADE_FRAMES {
                        let weight = gain + (1.0 - gain) * self.fade_table[i];
                        self.current[2 * i] *= weight;
                        self.current[2 * i + 1] *= weight;
                    }
                }
                bump(&self.shared.fade_ins);
            }
        }
        self.mode = Mode::Audio;
        self.has_started = true;
        self.previous_sequence = Some(frame.sequence);
        self.current_is_audio = true;
        if frame.part == 0 && !frame.recovered {
            self.shared.last_codec.store(frame.codec as u8, Ordering::Relaxed);
            self.shared.last_payload_bytes.store(frame.byte_count, Ordering::Relaxed);
            self.shared.last_frame_slots.store(frame.frame_slots, Ordering::Relaxed);
        }
    }

    fn conceal(&mut self) {
        if self.has_started {
            bump(&self.shared.concealed_frames);
        }
        self.current_is_audio = false;
        self.previous_sequence = None;
        match self.mode {
            Mode::Audio => {
                self.start_concealment();
                bump(&self.shared.concealments);
                self.mode = Mode::Concealing;
            }
            Mode::Concealing => {}
            Mode::Silent => {
                self.current.fill(0.0);
                return;
            }
        }
        let mut current = std::mem::take(&mut self.current);
        self.generate(&mut current, SLOT_FRAMES);
        self.current = current;
        if self.conceal_position >= self.hold_frames + Self::CONCEAL_DECAY_FRAMES {
            self.mode = Mode::Silent;
            bump(&self.shared.fade_outs);
        }
    }

    /// `current[i] = from[i] × (1 − w) + current[i] × w` over the first
    /// `FADE_FRAMES` frames, w a raised cosine 0 → 1.
    fn crossfade(current: &mut [f32], from: &[f32], fade_table: &[f32]) {
        for (i, &weight) in fade_table.iter().enumerate().take(Self::FADE_FRAMES) {
            for channel in 0..CHANNELS {
                let index = 2 * i + channel;
                current[index] = from[index] + (current[index] - from[index]) * weight;
            }
        }
    }

    // MARK: - Concealment generator

    /// History sample `back` frames before the newest one (1 = newest).
    #[inline(always)]
    fn history_sample(&self, back: usize, channel: usize) -> f32 {
        let index = (self.history_write + HISTORY_FRAMES - back) % HISTORY_FRAMES;
        self.history[index * CHANNELS + channel]
    }

    /// Starts a concealment of the current stream at full level: Opus PLC
    /// for an Opus stream (the decoder continues the signal), the history
    /// loop otherwise.
    fn start_concealment(&mut self) {
        self.conceal_position = 0;
        if self.stream_codec == Some(AudioCodec::Opus) && self.decoder.is_some() {
            self.conceal_source = ConcealSource::OpusPlc;
            self.hold_frames = Self::OPUS_CONCEAL_HOLD_FRAMES;
        } else {
            self.build_loop();
            self.conceal_source = ConcealSource::Loop;
            self.hold_frames = Self::CONCEAL_HOLD_FRAMES;
        }
    }

    /// Concealment gain at `position` frames into the concealment: 1 during
    /// the hold, then the raised-cosine decay, then 0.
    #[inline(always)]
    fn envelope_gain(&self, position: usize) -> f32 {
        if position < self.hold_frames {
            return 1.0;
        }
        let decay_index = position - self.hold_frames;
        if decay_index < Self::CONCEAL_DECAY_FRAMES {
            self.decay_table[decay_index]
        } else {
            0.0
        }
    }

    /// Builds the loop from the output history: the last `loop_length`
    /// frames, with the seam blended towards the period before so that the
    /// loop wraps without a step, and an offset correction that joins the
    /// first generated sample to the last output sample.
    fn build_loop(&mut self) {
        let length = self.find_loop_length();
        self.loop_length = length;
        for j in 0..length {
            for channel in 0..CHANNELS {
                let mut value = self.history_sample(length - j, channel);
                let seam_start = length - SEAM_FRAMES;
                if j >= seam_start {
                    // Towards the sample one loop earlier, whose successor is
                    // exactly loop[0].
                    let earlier = self.history_sample(2 * length - j, channel);
                    value += (earlier - value) * self.seam_table[j - seam_start];
                }
                self.loop_samples[j * CHANNELS + channel] = value;
            }
        }
        let last_left = self.history_sample(1, 0);
        let last_right = self.history_sample(1, 1);
        // loop[0]'s natural predecessor is loop[length − 1].
        self.correction_left = last_left - self.loop_samples[(length - 1) * CHANNELS];
        self.correction_right = last_right - self.loop_samples[(length - 1) * CHANNELS + 1];
        self.loop_phase = 0;
    }

    /// Writes `frames` concealment frames (interleaved) into `out`.
    fn generate(&mut self, out: &mut [f32], frames: usize) {
        let end = self.hold_frames + Self::CONCEAL_DECAY_FRAMES;
        if self.conceal_source == ConcealSource::OpusPlc && frames == SLOT_FRAMES {
            if let Some(decoder) = self.decoder.as_mut() {
                if decoder.conceal(&mut out[..SLOT_SAMPLES]) == frames {
                    bump(&self.shared.opus_plc_frames);
                    for i in 0..frames {
                        let gain = self.envelope_gain(self.conceal_position);
                        out[2 * i] *= gain;
                        out[2 * i + 1] *= gain;
                        self.conceal_position = (self.conceal_position + 1).min(end);
                    }
                    return;
                }
                // PLC failed (should not happen): fall back to the loop.
                bump(&self.shared.decode_errors);
                self.build_loop();
                self.conceal_source = ConcealSource::Loop;
            }
        }
        for i in 0..frames {
            let position = self.conceal_position;
            let gain = self.envelope_gain(position);
            let mut left = self.loop_samples[self.loop_phase * CHANNELS];
            let mut right = self.loop_samples[self.loop_phase * CHANNELS + 1];
            if position < SEAM_FRAMES {
                let fade = 1.0 - self.seam_table[position];
                left += self.correction_left * fade;
                right += self.correction_right * fade;
            }
            out[2 * i] = left * gain;
            out[2 * i + 1] = right * gain;
            self.loop_phase += 1;
            if self.loop_phase == self.loop_length {
                self.loop_phase = 0;
            }
            self.conceal_position = (position + 1).min(end);
        }
    }

    /// Loop length in [10, 20] ms that best repeats the recent output:
    /// normalized autocorrelation on a 4× decimated mono copy, refined at
    /// full rate. Bounded work (≈ 10 k multiply-adds), no allocation.
    fn find_loop_length(&mut self) -> usize {
        let decimated_count = 2 * MAX_LOOP_FRAMES / DECIMATION; // 480
        // decimated[k], k = 0 oldest … decimated_count − 1 newest.
        for k in 0..decimated_count {
            let mut sum: f32 = 0.0;
            for d in 0..DECIMATION {
                let back = (decimated_count - k) * DECIMATION - d;
                sum += self.history_sample(back, 0) + self.history_sample(back, 1);
            }
            self.decimated[k] = sum;
        }
        let window = SEARCH_WINDOW;
        let min_lag = MIN_LOOP_FRAMES / DECIMATION;
        let max_lag = MAX_LOOP_FRAMES / DECIMATION;
        let mut energy_tail: f32 = 0.0;
        for i in 0..window {
            let value = self.decimated[decimated_count - window + i];
            energy_tail += value * value;
        }
        if energy_tail <= 1e-9 {
            return MIN_LOOP_FRAMES;
        }
        let mut best_lag = min_lag;
        let mut best_score = f32::NEG_INFINITY;
        for lag in min_lag..=max_lag {
            let mut cross: f32 = 0.0;
            let mut energy: f32 = 0.0;
            for i in 0..window {
                let a = self.decimated[decimated_count - window + i];
                let b = self.decimated[decimated_count - window + i - lag];
                cross += a * b;
                energy += b * b;
            }
            let score = cross / swift_max(energy * energy_tail, 1e-12).sqrt();
            if score > best_score + 1e-4 {
                best_score = score;
                best_lag = lag;
            }
        }
        // Full-rate refinement around the decimated lag.
        let coarse = best_lag * DECIMATION;
        let low = MIN_LOOP_FRAMES.max(coarse - DECIMATION);
        let high = MAX_LOOP_FRAMES.min(coarse + DECIMATION);
        let full_window = SLOT_FRAMES;
        let mut best = coarse;
        best_score = f32::NEG_INFINITY;
        for length in low..=high {
            let mut cross: f32 = 0.0;
            let mut energy_a: f32 = 0.0;
            let mut energy_b: f32 = 0.0;
            for back in 1..=full_window {
                let a = self.history_sample(back, 0) + self.history_sample(back, 1);
                let b = self.history_sample(back + length, 0) + self.history_sample(back + length, 1);
                cross += a * b;
                energy_a += a * a;
                energy_b += b * b;
            }
            let score = cross / swift_max(energy_a * energy_b, 1e-12).sqrt();
            if score > best_score + 1e-6 {
                best_score = score;
                best = length;
            }
        }
        best
    }

    // MARK: - Helpers

    fn append_current_to_history(&mut self) {
        for i in 0..SLOT_FRAMES {
            let index = self.history_write * CHANNELS;
            self.history[index] = self.current[2 * i];
            self.history[index + 1] = self.current[2 * i + 1];
            self.history_write = if self.history_write + 1 == HISTORY_FRAMES { 0 } else { self.history_write + 1 };
        }
    }

    /// One slot of audio into `out`: a single-slot frame is decoded directly;
    /// part 0 of a multi-slot frame decodes the whole frame into `block` and
    /// serves its first slot, later parts are served from that block. False
    /// when the payload is not a valid frame, or a later part's first slot was
    /// never decoded (dropped by an overflow resync).
    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        codec: AudioCodec,
        bytes: &[u8],
        byte_count: usize,
        sequence: u32,
        slots: usize,
        part: usize,
        out: &mut [f32],
    ) -> bool {
        if slots <= 1 {
            self.block_valid = false;
            return self.decode(codec, bytes, byte_count, out);
        }
        if slots > MAX_FRAME_SLOTS || part >= slots {
            return false;
        }
        if part == 0 {
            self.block_valid = false;
            let frames = slots * SLOT_FRAMES;
            if codec != AudioCodec::Opus || byte_count == 0 || byte_count > bytes.len() {
                return false;
            }
            let Some(decoder) = self.decoder.as_mut() else { return false };
            if decoder.decode(&bytes[..byte_count], &mut self.block[..frames * CHANNELS], frames) != frames {
                return false;
            }
            self.block_valid = true;
            self.block_base = sequence;
            self.block_slots = slots;
        } else if !self.block_valid || self.block_slots != slots || self.block_base.wrapping_add(part as u32) != sequence
        {
            return false;
        }
        out[..SLOT_SAMPLES].copy_from_slice(&self.block[part * SLOT_SAMPLES..(part + 1) * SLOT_SAMPLES]);
        true
    }

    /// Decodes one frame of `codec` into `out` (one whole slot); false when
    /// the payload is not a valid frame.
    fn decode(&mut self, codec: AudioCodec, bytes: &[u8], byte_count: usize, out: &mut [f32]) -> bool {
        match codec {
            AudioCodec::Pcm16 => {
                decode_pcm16(bytes, byte_count, out);
                true
            }
            AudioCodec::Opus => {
                // A zero-length packet would ask libopus for PLC: not a frame.
                if byte_count == 0 || byte_count > bytes.len() {
                    return false;
                }
                match self.decoder.as_mut() {
                    Some(decoder) => decoder.decode(&bytes[..byte_count], &mut out[..SLOT_SAMPLES], SLOT_FRAMES) == SLOT_FRAMES,
                    None => false,
                }
            }
        }
    }
}

/// Swift's `max(x, y)` (returns `y` only when `x < y`).
#[inline(always)]
fn swift_max(x: f32, y: f32) -> f32 {
    if x < y {
        y
    } else {
        x
    }
}

/// Decodes little-endian i16 interleaved bytes into `out` (one slot),
/// zero-filling any shortfall (defensive against short payloads).
fn decode_pcm16(bytes: &[u8], byte_count: usize, out: &mut [f32]) {
    let to_decode = (byte_count.min(bytes.len()) / 2).min(SLOT_SAMPLES);
    for i in 0..to_decode {
        let value = i16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]);
        out[i] = value as f32 / 32768.0;
    }
    out[to_decode..SLOT_SAMPLES].fill(0.0);
}
