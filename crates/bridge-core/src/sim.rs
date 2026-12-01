//! Simulation support for playout tests (feature `test-support`): a seeded
//! network in front of the real jitter buffer and playout reader, the
//! crackle metric, and the reusable lossy-network scenario.
//!
//! Ported from the harnesses of the Swift `RedundancyAndCrackleTests` and
//! `JitterBufferSimulationTests` (same RNG, same draw order, same thresholds
//! where Swift has them).
//!
//! # The reusable scenario
//!
//! [`LossScenario::lan_lossy`] is a LAN stream of PCM16 sine frames sent by
//! the production `RedundancyPacker` (each frame in its own datagram plus a
//! copy 3 frames later), over a network that drops 4 % of the datagrams
//! independently, delays each by 2–8 ms plus 0–10 ms of jitter, and holds
//! everything for 100–180 ms every 6–10 s (a Wi-Fi burst). Use it like this:
//!
//! ```text
//! let scenario = LossScenario::lan_lossy();
//! let schedule = scenario.schedule();           // datagrams + arrival times
//! // Either through the in-process pipeline …
//! let (_pipeline, metrics) = scenario.run(JitterBufferConfig::latency(JitterLatencyMode::Balanced));
//! // … or through your own receiver: deliver `schedule.arrivals`, collect
//! // the rendered output and the counters, then:
//! let metrics = PlayoutMetrics::measure(&output_after_warm_up, &delta_stats, &delta_concealment,
//!                                       schedule.unrecoverable, scenario.frequency);
//! metrics.check(&PlayoutThresholds::lan_lossy())?;
//! ```
//!
//! # The metric
//!
//! [`PlayoutMetrics`] counts, after the warm-up: dropouts (jitter-buffer
//! underruns), concealed 5 ms slots, slots lost for good, slots recovered
//! from redundant copies, and the crackle metric: the largest
//! sample-to-sample step of the output against the test sine's own largest
//! step (a click is a step beyond 1.2 × the sine's slope).

use crate::{
    AudioCodec, AudioDatagram, AudioFormat, AudioPacket, AudioPacketFlags, ConcealmentStats, JitterBuffer,
    JitterBufferConfig, JitterBufferStats, PcmFrameReader, PlayoutDecoder, RedundancyPacker,
};

/// Interleaved samples per 5 ms playout slot (240 frames × 2 channels).
pub const SLOT_SAMPLES: usize = AudioFormat::SAMPLES_PER_FRAME * AudioFormat::CHANNEL_COUNT;

/// SplitMix64: small, fast and fully deterministic (the Swift tests' RNG).
#[derive(Clone, Debug)]
pub struct SplitMix64 {
    pub state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `low..<high`.
    pub fn uniform(&mut self, low: f64, high: f64) -> f64 {
        low + (self.next_u64() >> 11) as f64 * f64::from_bits(0x3CA0_0000_0000_0000) * (high - low)
    }
}

/// Little-endian i16 payload bytes for interleaved `samples`.
pub fn pcm16_payload(samples: &[i16]) -> Vec<u8> {
    samples.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// Interleaved stereo i16 sine for slot `slot` (sample-time continuous), both
/// channels equal.
pub fn sine_slot(slot: usize, frequency: f64, amplitude: f64) -> Vec<i16> {
    let mut samples = vec![0i16; SLOT_SAMPLES];
    for frame in 0..AudioFormat::SAMPLES_PER_FRAME {
        let n = (slot * AudioFormat::SAMPLES_PER_FRAME + frame) as f64;
        let value = (amplitude * (2.0 * std::f64::consts::PI * frequency * n / AudioFormat::SAMPLE_RATE).sin()
            * 32767.0)
            .round() as i16;
        samples[2 * frame] = value;
        samples[2 * frame + 1] = value;
    }
    samples
}

/// i16 samples as the reader decodes them.
pub fn floats(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|&s| s as f32 / 32768.0).collect()
}

/// Largest sample-to-sample step on either channel of interleaved `output`.
pub fn max_step(output: &[f32]) -> f32 {
    let mut worst: f32 = 0.0;
    for index in 2..output.len() {
        worst = worst.max((output[index] - output[index - 2]).abs());
    }
    worst
}

/// Largest step of the pure sine itself (amplitude × 2 sin(π f / fs)).
pub fn sine_max_step(frequency: f64, amplitude: f64) -> f32 {
    (amplitude * 2.0 * (std::f64::consts::PI * frequency / AudioFormat::SAMPLE_RATE).sin()) as f32
}

/// Root mean square of `values` (0 when empty).
pub fn rms(values: &[f32]) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    (values.iter().fold(0f32, |sum, v| sum + v * v) / values.len() as f32).sqrt()
}

/// One datagram on the simulated wire.
#[derive(Clone, Debug)]
pub struct WireDatagram {
    pub frame: usize,
    /// The frame's own datagram (not a delayed copy).
    pub is_primary: bool,
    pub bytes: Vec<u8>,
    pub send_time: f64,
}

/// Packs `frame_count` PCM16 sine frames (0.5 amplitude) with the production
/// LAN packer: each frame alone, then again as a copy 3 frames later.
pub fn pcm_sine_datagrams(frame_count: usize, frequency: f64) -> Vec<WireDatagram> {
    let mut packer = RedundancyPacker::default();
    let mut datagrams = Vec::new();
    for frame in 0..frame_count {
        let packet = AudioPacket {
            codec: AudioCodec::Pcm16,
            flags: if frame == 0 { AudioPacketFlags::DISCONTINUITY } else { AudioPacketFlags::NONE },
            sequence: frame as u32,
            sample_time: (frame * AudioFormat::SAMPLES_PER_FRAME) as u64,
            payload: pcm16_payload(&sine_slot(frame, frequency, 0.5)),
            is_redundant: false,
            frame_slots: 1,
            copy_payload: None,
            is_low_rate_copy: false,
        };
        for (index, bytes) in packer.pack(packet).into_iter().enumerate() {
            datagrams.push(WireDatagram {
                frame,
                is_primary: index == 0,
                bytes,
                send_time: frame as f64 * AudioFormat::FRAME_DURATION,
            });
        }
    }
    datagrams
}

/// Output and counters of one pipeline run.
#[derive(Clone, Debug)]
pub struct PipelineResult {
    pub output: Vec<f32>,
    pub final_stats: JitterBufferStats,
    pub at_warm_up: JitterBufferStats,
    pub concealment: ConcealmentStats,
    pub concealment_at_warm_up: ConcealmentStats,
    /// First output sample after the warm-up.
    pub warm_up_sample: usize,
    pub max_target_after_warm_up: usize,
}

impl PipelineResult {
    /// Output after the warm-up.
    pub fn measured_output(&self) -> &[f32] {
        &self.output[self.warm_up_sample..]
    }

    /// Jitter-buffer counters accumulated after the warm-up (gauges such as
    /// depth and target are the final values).
    pub fn stats_after_warm_up(&self) -> JitterBufferStats {
        let (f, w) = (&self.final_stats, &self.at_warm_up);
        JitterBufferStats {
            received: f.received - w.received,
            redundant_received: f.redundant_received - w.redundant_received,
            played: f.played - w.played,
            recovered: f.recovered - w.recovered,
            low_rate_recovered: f.low_rate_recovered - w.low_rate_recovered,
            lost: f.lost - w.lost,
            late: f.late - w.late,
            redundant_late: f.redundant_late - w.redundant_late,
            duplicates: f.duplicates - w.duplicates,
            overflow_dropped: f.overflow_dropped - w.overflow_dropped,
            trimmed: f.trimmed - w.trimmed,
            underruns: f.underruns - w.underruns,
            underrun_frames: f.underrun_frames - w.underrun_frames,
            wait_frames: f.wait_frames - w.wait_frames,
            rebuffers: f.rebuffers - w.rebuffers,
            buffering_pops: f.buffering_pops - w.buffering_pops,
            ..f.clone()
        }
    }

    /// Reader counters accumulated after the warm-up.
    pub fn concealment_after_warm_up(&self) -> ConcealmentStats {
        let (f, w) = (&self.concealment, &self.concealment_at_warm_up);
        ConcealmentStats {
            concealed_frames: f.concealed_frames - w.concealed_frames,
            concealments: f.concealments - w.concealments,
            fade_outs: f.fade_outs - w.fade_outs,
            fade_ins: f.fade_ins - w.fade_ins,
            crossfades: f.crossfades - w.crossfades,
            opus_plc_frames: f.opus_plc_frames - w.opus_plc_frames,
            decode_errors: f.decode_errors - w.decode_errors,
        }
    }
}

/// Delivers `arrivals` (datagram, arrival time in seconds) into a jitter
/// buffer and renders one 5 ms slot per tick through a `PcmFrameReader`
/// (Swift `runPipeline`). Arrivals are sorted stably by time.
pub fn run_pipeline(
    arrivals: &[(Vec<u8>, f64)],
    ticks: usize,
    warm_up_ticks: usize,
    config: JitterBufferConfig,
    decoder: Option<Box<dyn PlayoutDecoder>>,
) -> PipelineResult {
    let buffer = JitterBuffer::new(config);
    let mut reader = PcmFrameReader::new(|p: &mut [u8], s: &mut [u8]| buffer.pop_into(p, s), decoder);
    let mut sorted: Vec<&(Vec<u8>, f64)> = arrivals.iter().collect();
    sorted.sort_by(|a, b| a.1.total_cmp(&b.1));
    let mut next = 0;
    let mut output = vec![0f32; ticks * SLOT_SAMPLES];
    let mut at_warm_up = JitterBufferStats::default();
    let mut concealment_at_warm_up = ConcealmentStats::default();
    let mut max_target = 0;
    for tick in 0..ticks {
        let now = tick as f64 * AudioFormat::FRAME_DURATION;
        while next < sorted.len() && sorted[next].1 <= now {
            if let Ok(datagram) = AudioDatagram::decode(&sorted[next].0) {
                for packet in datagram.packets() {
                    buffer.insert(&packet, sorted[next].1);
                }
            }
            next += 1;
        }
        if tick == warm_up_ticks {
            at_warm_up = buffer.stats();
            concealment_at_warm_up = reader.stats();
        }
        reader.read(&mut output[tick * SLOT_SAMPLES..(tick + 1) * SLOT_SAMPLES]);
        if tick >= warm_up_ticks {
            max_target = max_target.max(buffer.stats().target_frames);
        }
    }
    let concealment = reader.stats();
    PipelineResult {
        output,
        final_stats: buffer.stats(),
        at_warm_up,
        concealment,
        concealment_at_warm_up,
        warm_up_sample: warm_up_ticks * SLOT_SAMPLES,
        max_target_after_warm_up: max_target,
    }
}

/// Arrival schedule of a scenario.
#[derive(Clone, Debug)]
pub struct ScenarioSchedule {
    /// Datagram bytes and arrival time (seconds from the first send), in
    /// send order (not sorted by arrival).
    pub arrivals: Vec<(Vec<u8>, f64)>,
    /// Wi-Fi bursts (start, end) in seconds.
    pub bursts: Vec<(f64, f64)>,
    /// Frames after the warm-up whose primary and copy were both dropped:
    /// no single-copy scheme can recover them, so `lost` may reach this.
    pub unrecoverable: usize,
}

/// A LAN PCM16 stream with redundancy over a lossy, jittery, bursty network
/// (see the module docs). All fields are public so a test can vary them;
/// `lan_lossy` and `field_replay` are the documented presets.
#[derive(Clone, Debug, PartialEq)]
pub struct LossScenario {
    pub seconds: f64,
    pub warm_up_seconds: f64,
    pub seed: u64,
    /// Probability that a datagram is dropped (independently).
    pub loss_rate: f64,
    /// Base one-way delay range in seconds.
    pub base_delay: (f64, f64),
    /// Extra uniform jitter on top of the base delay, in seconds.
    pub jitter: f64,
    /// Burst length range and spacing range in seconds (`None`: no bursts).
    pub burst_length: Option<(f64, f64)>,
    pub burst_spacing: (f64, f64),
    /// Test sine frequency (Hz).
    pub frequency: f64,
}

impl LossScenario {
    /// The reusable lossy-LAN scenario: 60 s (10 s warm-up), 4 % independent
    /// datagram loss, 2–8 ms delay + 0–10 ms jitter, 100–180 ms bursts every
    /// 6–10 s, 1 kHz sine, PCM16 with one delayed copy per frame. Thresholds:
    /// [`PlayoutThresholds::lan_lossy`].
    pub fn lan_lossy() -> Self {
        Self {
            seconds: 60.0,
            warm_up_seconds: 10.0,
            seed: 0x4C05_5E5D,
            loss_rate: 0.04,
            base_delay: (0.002, 0.008),
            jitter: 0.010,
            burst_length: Some((0.100, 0.180)),
            burst_spacing: (6.0, 10.0),
            frequency: 1000.0,
        }
    }

    /// The Swift field replay ("iPhone, 5 GHz"): 120 s (20 s warm-up),
    /// 1 % loss, 2–8 ms delay, 100–180 ms bursts every 6–10 s.
    pub fn field_replay(seed: u64) -> Self {
        Self {
            seconds: 120.0,
            warm_up_seconds: 20.0,
            seed,
            loss_rate: 0.01,
            base_delay: (0.002, 0.008),
            jitter: 0.0,
            burst_length: Some((0.100, 0.180)),
            burst_spacing: (6.0, 10.0),
            frequency: 1000.0,
        }
    }

    pub fn ticks(&self) -> usize {
        (self.seconds / AudioFormat::FRAME_DURATION) as usize
    }

    pub fn warm_up_ticks(&self) -> usize {
        (self.warm_up_seconds / AudioFormat::FRAME_DURATION) as usize
    }

    /// The datagrams and their arrival times. Same draw order as the Swift
    /// field replay: burst schedule first, then per datagram the base delay,
    /// the loss draw, (the jitter draw,) and the burst release offset.
    pub fn schedule(&self) -> ScenarioSchedule {
        let mut random = SplitMix64::new(self.seed);
        let frame_count = self.ticks();
        let mut bursts = Vec::new();
        if let Some((short, long)) = self.burst_length {
            let mut t = random.uniform(2.0, 6.0);
            while t < self.seconds {
                bursts.push((t, t + random.uniform(short, long)));
                t += random.uniform(self.burst_spacing.0, self.burst_spacing.1);
            }
        }
        let mut arrivals = Vec::new();
        let mut survived = vec![0usize; frame_count];
        for datagram in pcm_sine_datagrams(frame_count, self.frequency) {
            let base = random.uniform(self.base_delay.0, self.base_delay.1);
            if random.uniform(0.0, 1.0) < self.loss_rate {
                continue;
            }
            let jitter = if self.jitter > 0.0 { random.uniform(0.0, self.jitter) } else { 0.0 };
            survived[if datagram.is_primary { datagram.frame } else { datagram.frame - 3 }] += 1;
            let mut arrival = datagram.send_time + base + jitter;
            if let Some(&(_, end)) =
                bursts.iter().find(|&&(start, end)| start <= datagram.send_time && datagram.send_time < end)
            {
                arrival = arrival.max(end + random.uniform(0.0, 0.002));
            }
            arrivals.push((datagram.bytes, arrival));
        }
        let first_measured = self.warm_up_ticks();
        let unrecoverable = (first_measured..frame_count.saturating_sub(3)).filter(|&f| survived[f] == 0).count();
        ScenarioSchedule { arrivals, bursts, unrecoverable }
    }

    /// Runs the schedule through the in-process pipeline (jitter buffer +
    /// reader, no Opus) and measures it.
    pub fn run(&self, config: JitterBufferConfig) -> (PipelineResult, PlayoutMetrics) {
        let schedule = self.schedule();
        let result = run_pipeline(&schedule.arrivals, self.ticks(), self.warm_up_ticks(), config, None);
        let metrics = PlayoutMetrics::measure(
            result.measured_output(),
            &result.stats_after_warm_up(),
            &result.concealment_after_warm_up(),
            schedule.unrecoverable,
            self.frequency,
        );
        (result, metrics)
    }
}

/// The playout quality of one run, after the warm-up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayoutMetrics {
    /// Jitter-buffer underruns: the buffer ran dry while playing.
    pub dropouts: usize,
    /// 5 ms slots the reader synthesized (losses, underrun waits).
    pub concealed_frames: usize,
    /// Slots the jitter buffer gave up on (neither primary nor copy came).
    pub lost: usize,
    /// Slots played from a redundant copy.
    pub recovered: usize,
    /// Frames whose every copy the network dropped (from the schedule).
    pub unrecoverable: usize,
    /// Reader concealments that faded all the way to silence.
    pub fade_outs: usize,
    /// Largest sample-to-sample step of the output.
    pub max_step: f32,
    /// Largest step of the 0.5-amplitude test sine itself.
    pub sine_max_step: f32,
}

impl PlayoutMetrics {
    /// Measures a run from its output and its counters, both restricted to
    /// the measured window (after the warm-up).
    pub fn measure(
        output: &[f32],
        stats: &JitterBufferStats,
        concealment: &ConcealmentStats,
        unrecoverable: usize,
        frequency: f64,
    ) -> Self {
        Self {
            dropouts: stats.underruns,
            concealed_frames: concealment.concealed_frames,
            lost: stats.lost,
            recovered: stats.recovered,
            unrecoverable,
            fade_outs: concealment.fade_outs,
            max_step: max_step(output),
            sine_max_step: sine_max_step(frequency, 0.5),
        }
    }

    /// The crackle metric: the output's largest step relative to the sine's.
    pub fn step_ratio(&self) -> f32 {
        self.max_step / self.sine_max_step
    }

    /// `Ok` when every threshold holds, otherwise which ones failed.
    pub fn check(&self, limits: &PlayoutThresholds) -> Result<(), String> {
        let mut failures = Vec::new();
        if self.dropouts > limits.max_dropouts {
            failures.push(format!("dropouts {} > {}", self.dropouts, limits.max_dropouts));
        }
        if self.lost > self.unrecoverable + limits.max_extra_lost {
            failures.push(format!("lost {} > unrecoverable {} + {}", self.lost, self.unrecoverable, limits.max_extra_lost));
        }
        let extra_concealed = self.concealed_frames.saturating_sub(self.lost);
        if extra_concealed > limits.max_concealed_beyond_lost {
            failures.push(format!(
                "concealed beyond lost {} > {}",
                extra_concealed, limits.max_concealed_beyond_lost
            ));
        }
        if self.recovered < limits.min_recovered {
            failures.push(format!("recovered {} < {}", self.recovered, limits.min_recovered));
        }
        if self.step_ratio() > limits.max_step_ratio {
            failures.push(format!("step ratio {:.3} > {}", self.step_ratio(), limits.max_step_ratio));
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(failures.join(", "))
        }
    }
}

/// Acceptance limits for `PlayoutMetrics::check`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayoutThresholds {
    pub max_dropouts: usize,
    /// Slots lost beyond the schedule's unrecoverable frames.
    pub max_extra_lost: usize,
    /// Concealed slots not explained by lost ones (underrun waits).
    pub max_concealed_beyond_lost: usize,
    pub min_recovered: usize,
    /// Largest output step / the sine's own largest step.
    pub max_step_ratio: f32,
}

impl PlayoutThresholds {
    /// The Swift field-replay acceptance (balanced mode): at most one
    /// underrun, nothing lost beyond the double losses, at most 40 ms of
    /// concealment beyond them, more than 100 recoveries, no click.
    pub fn field_replay() -> Self {
        Self {
            max_dropouts: 1,
            max_extra_lost: 0,
            max_concealed_beyond_lost: AudioFormat::frames(40.0),
            min_recovered: 101,
            max_step_ratio: 1.2,
        }
    }

    /// Limits for `LossScenario::lan_lossy` in balanced mode. Rust-derived
    /// (no Swift test runs 4 % loss): the same no-gap / no-click bar as the
    /// field replay, with every frame that kept a copy played. Measured with
    /// the in-process pipeline: 1 dropout, 17 lost = 17 unrecoverable, 24
    /// concealed, 364 recovered, step ratio 0.998.
    pub fn lan_lossy() -> Self {
        Self {
            max_dropouts: 1,
            max_extra_lost: 0,
            max_concealed_beyond_lost: AudioFormat::frames(40.0),
            min_recovered: 300,
            max_step_ratio: 1.2,
        }
    }
}
