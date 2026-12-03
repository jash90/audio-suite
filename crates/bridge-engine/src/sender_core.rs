//! The sender's audio path between a source and the datagrams: what the
//! Swift `FrameConverter` drain tick does, plus starvation handling.
//!
//! - [`SenderSource`]: where samples come from. [`RingSource`] drains the
//!   SPSC ring a capture device callback fills (`audio_io::AudioSource`),
//!   resampling to 48 kHz when the device runs at another rate;
//!   [`ToneSource`] is a free-running test tone.
//! - [`SenderCore::tick`]: one drain pass at time `now`. Everything the
//!   source has is framed and encoded at once (a late pass costs latency,
//!   not audio); the [`SourceClock`] adds zero frames when a device source
//!   starves, and paces a free-running source. Deterministic: tests drive
//!   it with a manual clock. [`SenderCore::tick_with_clock`] reads the
//!   clock after the drain as well, so a stalled pass is not taken for a
//!   starved device (the pipeline thread uses it).

use bridge_core::{AudioFormat, LinearResampler, SpscConsumer, StreamProfile};
use bridge_proto::quality::StreamEncoding;

use crate::sender_frames::{FrameCounters, SenderFramer, SourceClock};
use crate::stream_encoder::FRAME_SAMPLE_COUNT;

/// Interleaved stereo `f32` samples for the sender.
pub trait SenderSource: Send {
    /// Rate of the samples `read` returns.
    fn sample_rate(&self) -> f64;
    /// `true`: the source has no clock of its own (a generator); `read`
    /// fills the whole buffer and the sender's clock decides how much to
    /// ask for. `false`: a device; `read` returns what has arrived.
    fn is_free_running(&self) -> bool;
    /// Interleaved stereo samples into `dst`; returns the count written (a
    /// multiple of 2). 0 from a device: nothing new right now.
    fn read(&mut self, dst: &mut [f32]) -> usize;
    /// Ring counters for the stats line (zeros for a generator).
    fn diagnostics(&self) -> SourceDiagnostics {
        SourceDiagnostics::default()
    }
}

/// Capture-ring counters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SourceDiagnostics {
    /// Samples the ring dropped because it was full, since the start.
    pub dropped_samples: usize,
    /// Samples waiting in the ring.
    pub fill_samples: usize,
    /// Samples the device wrote (stored + dropped), since the start.
    pub captured_samples: usize,
}

/// A capture device's ring (`audio_io::AudioSource` writes it).
pub struct RingSource {
    consumer: SpscConsumer,
    sample_rate: f64,
}

impl RingSource {
    pub fn new(consumer: SpscConsumer, sample_rate: f64) -> Self {
        Self { consumer, sample_rate }
    }

    /// Samples dropped by the ring so far (producer side overflow).
    pub fn dropped_samples(&self) -> usize {
        self.consumer.dropped_sample_count()
    }

    /// Samples waiting in the ring.
    pub fn fill(&self) -> usize {
        self.consumer.available_to_read()
    }
}

impl SenderSource for RingSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    fn is_free_running(&self) -> bool {
        false
    }

    fn read(&mut self, dst: &mut [f32]) -> usize {
        let even = dst.len() & !1;
        self.consumer.read(&mut dst[..even]) & !1
    }

    fn diagnostics(&self) -> SourceDiagnostics {
        SourceDiagnostics {
            dropped_samples: self.consumer.dropped_sample_count(),
            fill_samples: self.consumer.available_to_read(),
            captured_samples: self.consumer.stored_sample_count() + self.consumer.dropped_sample_count(),
        }
    }
}

/// A 48 kHz sine on both channels, continuous across reads.
pub struct ToneSource {
    frequency: f64,
    amplitude: f32,
    index: u64,
}

impl ToneSource {
    /// 440 Hz at -12 dBFS.
    pub fn new() -> Self {
        Self::with(440.0, 0.25)
    }

    pub fn with(frequency: f64, amplitude: f32) -> Self {
        Self { frequency, amplitude, index: 0 }
    }
}

impl Default for ToneSource {
    fn default() -> Self {
        Self::new()
    }
}

impl SenderSource for ToneSource {
    fn sample_rate(&self) -> f64 {
        AudioFormat::SAMPLE_RATE
    }

    fn is_free_running(&self) -> bool {
        true
    }

    fn read(&mut self, dst: &mut [f32]) -> usize {
        let period = (AudioFormat::SAMPLE_RATE / self.frequency * 1000.0).round() as u64;
        for pair in dst.as_chunks_mut::<2>().0 {
            // Phase from an integer index (kept below one period), so the
            // tone never drifts or loses precision over hours.
            let phase = (self.index % period) as f64 / period as f64 * 1000.0;
            let value = self.amplitude * (2.0 * std::f64::consts::PI * phase).sin() as f32;
            pair[0] = value;
            pair[1] = value;
            self.index = (self.index + 1) % period;
        }
        dst.len() & !1
    }
}

/// What one pass encodes with: the control side's current picks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SenderSettings {
    /// Volume, 0 when muted (Swift `VolumeGate`).
    pub gain: f32,
    pub encoding: StreamEncoding,
    pub profile: StreamProfile,
}

impl Default for SenderSettings {
    fn default() -> Self {
        Self {
            gain: 1.0,
            encoding: StreamEncoding::lan(bridge_proto::quality::StreamQuality::default()),
            profile: StreamProfile::Lan,
        }
    }
}

/// Source → (resampler) → framer, paced by [`SourceClock`].
pub struct SenderCore {
    source: Box<dyn SenderSource>,
    framer: SenderFramer,
    clock: SourceClock,
    /// One per channel when the source does not run at 48 kHz.
    resamplers: Option<[LinearResampler; 2]>,
    read_buffer: Vec<f32>,
    channel_in: [Vec<f32>; 2],
    channel_out: [Vec<f32>; 2],
    resampled: Vec<f32>,
    /// Framer frame count when the current run started.
    run_start_frames: u64,
    running: bool,
}

/// Samples read from a device per `read` call (about 85 ms at 48 kHz).
const READ_CHUNK: usize = 8_192;

impl SenderCore {
    pub fn new(source: Box<dyn SenderSource>, framer: SenderFramer) -> Self {
        let rate = source.sample_rate();
        let resamplers = ((rate - AudioFormat::SAMPLE_RATE).abs() > 0.5)
            .then(|| [LinearResampler::new(rate), LinearResampler::new(rate)]);
        let free_running = source.is_free_running();
        assert!(
            !free_running || resamplers.is_none(),
            "a free-running source must produce 48 kHz"
        );
        let channel_capacity = READ_CHUNK / 2;
        let out_capacity = resamplers.as_ref().map_or(0, |r| r[0].max_output(channel_capacity));
        Self {
            source,
            framer,
            clock: SourceClock::new(0.0, free_running),
            resamplers,
            read_buffer: vec![0.0; READ_CHUNK],
            channel_in: [Vec::with_capacity(channel_capacity), Vec::with_capacity(channel_capacity)],
            channel_out: [vec![0.0; out_capacity], vec![0.0; out_capacity]],
            resampled: Vec::with_capacity(out_capacity * 2),
            run_start_frames: 0,
            running: false,
        }
    }

    pub fn counters(&self) -> FrameCounters {
        self.framer.counters()
    }

    pub fn source_diagnostics(&self) -> SourceDiagnostics {
        self.source.diagnostics()
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Whether audible audio went out within `seconds` (the status's
    /// `audioPlaying`, Swift: within 1.5 s).
    pub fn audible_within(&self, seconds: f64) -> bool {
        self.running && self.framer.audible_within((seconds / AudioFormat::FRAME_DURATION) as u64)
    }

    /// Whether the clock is currently filling for a starved device source.
    pub fn source_starved(&self, now: f64) -> bool {
        self.running && self.clock.is_starved(now)
    }

    /// Starts a streaming run at `now`: discontinuity, fresh Opus stream
    /// and packer, a fresh clock grid. Device samples queued before now are
    /// dropped (Swift resets the tap ring at `FrameConverter.start`).
    pub fn start_run(&mut self, now: f64) {
        self.discard_queued();
        self.framer.start_run();
        if let Some(resamplers) = &mut self.resamplers {
            for r in resamplers.iter_mut() {
                r.reset(None);
            }
        }
        self.run_start_frames = self.framer.counters().frames;
        self.clock.restart(now, 0);
        self.running = true;
    }

    /// Stops sending; the source keeps being drained by [`Self::idle`].
    pub fn stop_run(&mut self) {
        self.running = false;
    }

    /// Between runs: drain and drop what a device delivers, so a run never
    /// starts with stale audio.
    pub fn idle(&mut self) {
        if !self.source.is_free_running() {
            self.discard_queued();
        }
    }

    fn discard_queued(&mut self) {
        if self.source.is_free_running() {
            return;
        }
        while self.source.read(&mut self.read_buffer) > 0 {}
    }

    fn run_frames(&self) -> u64 {
        self.framer.counters().frames - self.run_start_frames
    }

    /// One drain pass at `now` (seconds, monotonic). Datagrams go to `sink`
    /// in send order. Does nothing between runs.
    pub fn tick(&mut self, now: f64, settings: SenderSettings, sink: &mut dyn FnMut(&[u8])) {
        self.tick_with_clock(&|| now, settings, sink);
    }

    /// One drain pass reading the time from `clock`: once at the start (to
    /// pace a free-running source) and, for a device, again after the ring
    /// is drained. Starvation is judged on that second reading, the moment
    /// the pass last saw the device's samples, so a pass that stalls after
    /// reading the time (preempted, blocked) is never mistaken for a silent
    /// device: the drain sends the stall's audio, and the next pass, finding
    /// the ring momentarily empty, owes no zero frames for it.
    pub fn tick_with_clock(&mut self, clock: &dyn Fn() -> f64, settings: SenderSettings, sink: &mut dyn FnMut(&[u8])) {
        if !self.running {
            self.idle();
            return;
        }
        let SenderSettings { gain, encoding, profile } = settings;
        if self.source.is_free_running() {
            let due = self.clock.frames_due(clock(), self.run_frames()) as usize;
            for _ in 0..due {
                let frame = &mut self.read_buffer[..FRAME_SAMPLE_COUNT];
                self.source.read(frame);
                self.framer.push(frame, gain, encoding, profile, sink);
            }
            return;
        }
        let mut delivered = false;
        loop {
            let got = self.source.read(&mut self.read_buffer);
            if got == 0 {
                break;
            }
            delivered = true;
            match &mut self.resamplers {
                None => self.framer.push(&self.read_buffer[..got], gain, encoding, profile, sink),
                Some(resamplers) => {
                    for (channel, input) in self.channel_in.iter_mut().enumerate() {
                        input.clear();
                        input.extend(self.read_buffer[..got].iter().skip(channel).step_by(2));
                    }
                    let mut produced = 0;
                    for ((resampler, input), output) in
                        resamplers.iter_mut().zip(&self.channel_in).zip(self.channel_out.iter_mut())
                    {
                        produced = resampler.process(input, output);
                    }
                    self.resampled.clear();
                    for i in 0..produced {
                        self.resampled.push(self.channel_out[0][i]);
                        self.resampled.push(self.channel_out[1][i]);
                    }
                    self.framer.push(&self.resampled, gain, encoding, profile, sink);
                }
            }
        }
        let seen = clock();
        if delivered {
            self.clock.source_delivered(seen, self.run_frames());
        }
        let due = self.clock.frames_due(seen, self.run_frames()) as usize;
        if due > 0 {
            self.framer.push_zero_frames(due, gain, encoding, profile, sink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge_core::{spsc_ring, AudioDatagram};
    use bridge_proto::quality::StreamQuality;

    fn pcm() -> SenderSettings {
        SenderSettings { encoding: StreamEncoding::lan(StreamQuality::Pcm), ..Default::default() }
    }

    fn primaries(datagrams: &[Vec<u8>]) -> Vec<bridge_core::AudioPacket> {
        datagrams
            .iter()
            .flat_map(|d| AudioDatagram::decode(d).unwrap().packets())
            .filter(|p| !p.is_redundant)
            .collect()
    }

    #[test]
    fn tone_is_paced_by_the_sender_clock() {
        let mut core = SenderCore::new(Box::new(ToneSource::new()), SenderFramer::with_start(1, 0, 0));
        let mut out = Vec::new();
        core.start_run(100.0);
        // 1 s in 2.5 ms passes, some passes late by 30 ms.
        let mut t = 100.0;
        for pass in 0..400 {
            t += if pass % 50 == 49 { 0.030 } else { 0.0025 };
            core.tick(t, pcm(), &mut |d| out.push(d.to_vec()));
        }
        let expected = ((t - 100.0) / 0.005 + 1e-6) as u64;
        assert_eq!(core.counters().frames, expected);
        let sequences: Vec<u32> = primaries(&out).iter().map(|p| p.sequence).collect();
        assert_eq!(sequences, (0..expected as u32).collect::<Vec<_>>());
        assert!(core.audible_within(1.5));
    }

    #[test]
    fn a_device_that_stops_delivering_is_filled_with_silence_on_the_grid() {
        let (mut producer, consumer) = spsc_ring(48_000);
        let mut core =
            SenderCore::new(Box::new(RingSource::new(consumer, 48_000.0)), SenderFramer::with_start(1, 0, 0));
        let mut out = Vec::new();
        core.start_run(0.0);
        let block = vec![0.5f32; 480 * 2]; // 10 ms callbacks
        let mut t = 0.0;
        // 1 s of normal callbacks.
        for i in 0..400 {
            t = i as f64 * 0.0025;
            if i % 4 == 0 {
                producer.write(&block);
            }
            core.tick(t, pcm(), &mut |d| out.push(d.to_vec()));
        }
        assert_eq!(core.counters().zero_frames, 0, "a live device paces the stream itself");
        let live_frames = core.counters().frames;
        assert_eq!(live_frames, 200);
        // The device goes quiet for 2 s (a loopback with nothing playing).
        for _ in 0..800 {
            t += 0.0025;
            core.tick(t, pcm(), &mut |d| out.push(d.to_vec()));
        }
        let filled = core.counters().zero_frames;
        // Everything after the stall timeout is filled, one frame per 5 ms.
        assert!((395..=401).contains(&filled), "filled {filled}");
        assert!(core.source_starved(t));
        // It comes back: no more filling.
        for i in 0..200 {
            t += 0.0025;
            if i % 4 == 0 {
                producer.write(&block);
            }
            core.tick(t, pcm(), &mut |d| out.push(d.to_vec()));
        }
        assert_eq!(core.counters().zero_frames, filled);
        let packets = primaries(&out);
        for pair in packets.windows(2) {
            assert_eq!(pair[1].sequence, pair[0].sequence.wrapping_add(1), "sequence hole");
        }
        assert_eq!(
            packets.iter().filter(|p| p.flags.contains(bridge_core::AudioPacketFlags::DISCONTINUITY)).count(),
            1,
            "a stall is not a new run"
        );
    }

    /// Shared test time in seconds (f64 bits), moved by the test and by
    /// [`StallingSource`].
    #[derive(Clone, Default)]
    struct TestClock(std::sync::Arc<std::sync::atomic::AtomicU64>);

    impl TestClock {
        fn set(&self, t: f64) {
            self.0.store(t.to_bits(), std::sync::atomic::Ordering::Relaxed);
        }
        fn now(&self) -> f64 {
            f64::from_bits(self.0.load(std::sync::atomic::Ordering::Relaxed))
        }
    }

    /// A ring source whose next `read` first lets `stall` seconds pass: the
    /// pipeline thread stalled inside the pass, after it started and before
    /// it reached the ring.
    struct StallingSource {
        ring: RingSource,
        clock: TestClock,
        stall: TestClock,
    }

    impl SenderSource for StallingSource {
        fn sample_rate(&self) -> f64 {
            self.ring.sample_rate()
        }
        fn is_free_running(&self) -> bool {
            false
        }
        fn read(&mut self, dst: &mut [f32]) -> usize {
            let stall = self.stall.now();
            if stall > 0.0 {
                self.clock.set(self.clock.now() + stall);
                self.stall.set(0.0);
            }
            self.ring.read(dst)
        }
    }

    /// The live-test regression: the pipeline thread stalls inside a pass
    /// (after the pass started, before it drained the ring), so the drain
    /// finds the whole stall's audio at once. The stall is the pipeline's,
    /// not the device's: the next pass, finding the ring momentarily empty,
    /// must not count the stall as source silence and back-fill it with
    /// zero frames on top of the audio already sent (before the fix: one
    /// zero frame per 5 ms of stall, 163 here).
    #[test]
    fn a_stall_inside_a_pass_is_not_filled_with_zero_frames() {
        let (mut producer, consumer) = spsc_ring(96_000);
        let (clock, stall) = (TestClock::default(), TestClock::default());
        let source = StallingSource { ring: RingSource::new(consumer, 48_000.0), clock: clock.clone(), stall: stall.clone() };
        let mut core = SenderCore::new(Box::new(source), SenderFramer::with_start(1, 0, 0));
        let block = vec![0.5f32; 480 * 2]; // 10 ms callbacks
        core.start_run(0.0);
        let pass = |core: &mut SenderCore, producer: &mut bridge_core::SpscProducer, i: usize| {
            clock.set(clock.now() + 0.0025);
            if i.is_multiple_of(4) {
                producer.write(&block);
            }
            core.tick_with_clock(&|| clock.now(), pcm(), &mut |_| {});
        };
        for i in 1..=400 {
            pass(&mut core, &mut producer, i);
        }
        assert_eq!(core.counters().zero_frames, 0);
        let before = core.counters().frames;
        for stall_ms in [60usize, 260, 480] {
            // The device keeps delivering through the stall; the stalled
            // pass drains it all.
            for _ in 0..stall_ms / 10 {
                producer.write(&block);
            }
            stall.set(stall_ms as f64 / 1000.0);
            pass(&mut core, &mut producer, 1);
            // Back to normal passes; the next callback is 10 ms away.
            for i in 1..=40 {
                pass(&mut core, &mut producer, i);
            }
        }
        assert_eq!(core.counters().zero_frames, 0, "a pipeline stall was filled with silence");
        // Every captured sample went out once, nothing more.
        let callbacks = (60 + 260 + 480) / 10 + 3 * 10;
        assert_eq!(core.counters().frames - before, callbacks as u64 * 2);
    }

    /// A pipeline stall between passes (a late wake-up) costs latency, not
    /// audio: the late pass sends the backlog and adds no zero frames.
    #[test]
    fn a_late_pass_sends_the_backlog_without_zero_frames() {
        let (mut producer, consumer) = spsc_ring(96_000);
        let mut core =
            SenderCore::new(Box::new(RingSource::new(consumer, 48_000.0)), SenderFramer::with_start(1, 0, 0));
        core.start_run(0.0);
        let block = vec![0.5f32; 480 * 2];
        producer.write(&block);
        core.tick(0.01, pcm(), &mut |_| {});
        for _ in 0..48 {
            producer.write(&block);
        }
        core.tick(0.49, pcm(), &mut |_| {});
        assert_eq!(core.counters().frames, 2 + 96);
        for i in 1..=8 {
            core.tick(0.49 + i as f64 * 0.0025, pcm(), &mut |_| {});
        }
        assert_eq!(core.counters().frames, 2 + 96, "nothing beyond the backlog");
        assert_eq!(core.counters().zero_frames, 0);
    }

    #[test]
    fn a_device_that_never_delivers_still_streams() {
        let (_producer, consumer) = spsc_ring(1024);
        let mut core =
            SenderCore::new(Box::new(RingSource::new(consumer, 48_000.0)), SenderFramer::with_start(1, 0, 0));
        core.start_run(5.0);
        let mut count = 0;
        for i in 1..=400 {
            core.tick(5.0 + i as f64 * 0.0025, pcm(), &mut |_| count += 1);
        }
        let frames = core.counters().frames;
        assert!((199..=200).contains(&frames), "frames {frames}");
        assert_eq!(core.counters().zero_frames, frames);
        assert!(count >= frames);
    }

    #[test]
    fn a_44_1_khz_device_is_resampled_to_48_khz() {
        let (mut producer, consumer) = spsc_ring(48_000);
        let mut core =
            SenderCore::new(Box::new(RingSource::new(consumer, 44_100.0)), SenderFramer::with_start(1, 0, 0));
        core.start_run(0.0);
        // 1 s at 44.1 kHz in 441-frame callbacks.
        let block = vec![0.1f32; 441 * 2];
        for i in 0..100 {
            producer.write(&block);
            core.tick(i as f64 * 0.01, pcm(), &mut |_| {});
        }
        let frames = core.counters().frames;
        assert!((199..=200).contains(&frames), "frames {frames}");
        assert_eq!(core.counters().zero_frames, 0);
    }

    #[test]
    fn between_runs_nothing_is_sent_and_stale_audio_is_dropped() {
        let (mut producer, consumer) = spsc_ring(48_000);
        let mut core =
            SenderCore::new(Box::new(RingSource::new(consumer, 48_000.0)), SenderFramer::with_start(1, 0, 0));
        producer.write(&vec![0.5f32; 4800]);
        let mut count = 0;
        core.tick(1.0, pcm(), &mut |_| count += 1);
        assert_eq!(count, 0);
        producer.write(&vec![0.5f32; 4800]);
        core.start_run(2.0);
        core.tick(2.001, pcm(), &mut |_| count += 1);
        assert_eq!(core.counters().frames, 0, "audio queued before the run is dropped");
    }
}
