//! The receiver's playout pipeline: jitter buffer → `PcmFrameReader` →
//! (48 kHz → device rate) → stereo ring → output device, plus the sink
//! supervision of Swift `PlaybackController.supervise()`.
//!
//! iOS reads the playout reader inside the render callback. A desktop sink
//! (cpal) owns its callback, so here a [`PlayoutPump`] pulls the reader in
//! 5 ms units on an ordinary thread and writes into the SPSC ring the sink's
//! callback reads. The ring adds latency iOS does not have, so the pump keeps
//! it small and follows the device clock instead of a timer:
//!
//! - the pump produces only while the ring holds less than its target,
//!   `callback + max(lead_units × 5 ms, wake slack + 5 ms)` frames at the
//!   device rate, where `callback` is the largest device callback seen
//!   (from [`StreamCounters`]) and `wake slack` the largest observed gap
//!   between pump wakes (2 ms on macOS, up to a scheduler tick elsewhere);
//! - the thread wakes every ~2 ms and tops the ring up. The reader is
//!   therefore drained at exactly the device's rate: a device that runs a
//!   few hundred ppm off the sender only moves the jitter-buffer depth,
//!   which the buffer's latency trim and target estimator already handle.
//!
//! [`PlayoutPump`] and [`SinkSupervisor`] are steppable structs without
//! threads or clocks of their own, so tests drive them on a virtual clock;
//! [`ReceiverPlayout`] is the thin thread around them.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use audio_io::{AudioError, AudioSink, Clock, DeviceConfig, StreamCounters};
use bridge_core::{
    spsc_ring, AudioCodec, AudioFormat, JitterBuffer, LinearResampler, PcmFrameReader, PlaybackWatchdog,
    PlaybackWatchdogConfig, PlayoutDecoder, PlayoutReaderShared, PlayoutSlot, SpscConsumer, SpscProducer, StallReason,
    WatchdogVerdict,
};
use serde_json::Value;

use crate::stats::StatsLine;

/// Sample frames of one pump unit at 48 kHz (5 ms).
pub const UNIT_FRAMES: usize = AudioFormat::SAMPLES_PER_FRAME;
const UNIT_SAMPLES: usize = UNIT_FRAMES * AudioFormat::CHANNEL_COUNT;
const SOURCE_RATE: f64 = AudioFormat::SAMPLE_RATE;
/// Highest device rate the pump's preallocated buffers cover.
pub const MAX_DEVICE_RATE: u32 = 384_000;
/// Most 5 ms units one `step` loop of the thread produces before sleeping.
const MAX_UNITS_PER_WAKE: usize = 64;

/// Settings of a [`PlayoutPump`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PumpConfig {
    /// 5 ms units kept in the ring on top of one device callback.
    pub lead_units: usize,
    /// Device callback size (frames) assumed until one has been observed.
    pub callback_frames_hint: usize,
    /// Ring capacity in samples (a bound, not the latency).
    pub ring_capacity_samples: usize,
}

impl Default for PumpConfig {
    fn default() -> Self {
        Self { lead_units: 2, callback_frames_hint: 1024, ring_capacity_samples: 1 << 16 }
    }
}

/// Readouts of a pump, shared with other threads (relaxed atomics).
#[derive(Debug)]
pub struct PumpShared {
    ring_fill_frames: AtomicUsize,
    target_frames: AtomicUsize,
    callback_frames: AtomicUsize,
    device_rate: AtomicU32,
    units: AtomicU64,
    gain_bits: AtomicU32,
}

impl Default for PumpShared {
    fn default() -> Self {
        Self {
            ring_fill_frames: AtomicUsize::new(0),
            target_frames: AtomicUsize::new(0),
            callback_frames: AtomicUsize::new(0),
            device_rate: AtomicU32::new(AudioFormat::SAMPLE_RATE as u32),
            units: AtomicU64::new(0),
            gain_bits: AtomicU32::new(1.0f32.to_bits()),
        }
    }
}

impl PumpShared {
    fn frames_to_ms(&self, frames: usize) -> f64 {
        frames as f64 * 1000.0 / f64::from(self.device_rate().max(1))
    }

    /// Stereo frames in the ring after the pump's last look.
    pub fn ring_fill_frames(&self) -> usize {
        self.ring_fill_frames.load(Ordering::Relaxed)
    }

    /// The ring fill in milliseconds at the device rate: the latency the
    /// ring adds on top of the jitter buffer and the device.
    pub fn ring_fill_ms(&self) -> f64 {
        self.frames_to_ms(self.ring_fill_frames())
    }

    /// Fill the pump tops the ring up to, in milliseconds.
    pub fn target_ms(&self) -> f64 {
        self.frames_to_ms(self.target_frames.load(Ordering::Relaxed))
    }

    /// Device callback size the target is built on (frames).
    pub fn callback_frames(&self) -> usize {
        self.callback_frames.load(Ordering::Relaxed)
    }

    pub fn device_rate(&self) -> u32 {
        self.device_rate.load(Ordering::Relaxed)
    }

    /// 5 ms units pulled from the reader since creation.
    pub fn units_produced(&self) -> u64 {
        self.units.load(Ordering::Relaxed)
    }

    /// Local playback gain (0…1), applied before the ring.
    pub fn set_gain(&self, gain: f32) {
        self.gain_bits.store(gain.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }
}

/// Pulls the playout reader in 5 ms units, resamples 48 kHz to the device
/// rate when they differ, and writes interleaved stereo into the ring the
/// sink reads, keeping the ring near its target fill (see the module docs).
///
/// `step` allocates nothing, takes no locks of its own (the reader's source,
/// `JitterBuffer::pop_into`, takes the buffer's short lock) and makes no
/// syscalls; every buffer is sized at construction for rates up to
/// [`MAX_DEVICE_RATE`].
pub struct PlayoutPump<S> {
    reader: PcmFrameReader<S>,
    producer: SpscProducer,
    counters: Arc<StreamCounters>,
    shared: Arc<PumpShared>,
    config: PumpConfig,
    device_rate: u32,
    /// Device frames one 5 ms unit becomes (rounded up).
    unit_device_frames: usize,
    left: LinearResampler,
    right: LinearResampler,
    slot: Box<[f32]>,
    left_in: Box<[f32]>,
    right_in: Box<[f32]>,
    left_out: Box<[f32]>,
    right_out: Box<[f32]>,
    out: Box<[f32]>,
    observed_callback_frames: Option<usize>,
    last_callbacks: u64,
    last_frames_played: u64,
    wake_slack_frames: usize,
}

fn max_unit_output_frames() -> usize {
    LinearResampler::with_output_rate(SOURCE_RATE, f64::from(MAX_DEVICE_RATE)).max_output(UNIT_FRAMES)
}

impl<S> PlayoutPump<S>
where
    S: FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot,
{
    /// A pump reading slots from `source` (normally
    /// `JitterBuffer::pop_into`) into `producer` for a device at
    /// `device_rate`. `counters` are the sink's: the pump reads the callback
    /// size from them.
    pub fn new(
        source: S,
        decoder: Option<Box<dyn PlayoutDecoder>>,
        producer: SpscProducer,
        counters: Arc<StreamCounters>,
        device_rate: u32,
        config: PumpConfig,
    ) -> Self {
        let max_out = max_unit_output_frames();
        let zeros = |n: usize| vec![0f32; n].into_boxed_slice();
        let mut pump = Self {
            reader: PcmFrameReader::new(source, decoder),
            producer,
            counters,
            shared: Arc::new(PumpShared::default()),
            config,
            device_rate: 0,
            unit_device_frames: UNIT_FRAMES,
            left: LinearResampler::new(SOURCE_RATE),
            right: LinearResampler::new(SOURCE_RATE),
            slot: zeros(UNIT_SAMPLES),
            left_in: zeros(UNIT_FRAMES),
            right_in: zeros(UNIT_FRAMES),
            left_out: zeros(max_out),
            right_out: zeros(max_out),
            out: zeros(max_out * 2),
            observed_callback_frames: None,
            last_callbacks: 0,
            last_frames_played: 0,
            wake_slack_frames: 0,
        };
        pump.set_device_rate(device_rate);
        pump
    }

    /// Switches to a device running at `rate` (clamped to
    /// 8 kHz…[`MAX_DEVICE_RATE`]): new resamplers and a fresh callback-size
    /// estimate. Samples already in the ring keep the old rate; a restart
    /// resets the ring before calling this.
    pub fn set_device_rate(&mut self, rate: u32) {
        let rate = rate.clamp(8_000, MAX_DEVICE_RATE);
        self.device_rate = rate;
        self.left = LinearResampler::with_output_rate(SOURCE_RATE, f64::from(rate));
        self.right = LinearResampler::with_output_rate(SOURCE_RATE, f64::from(rate));
        self.unit_device_frames = (UNIT_FRAMES as u64 * u64::from(rate)).div_ceil(SOURCE_RATE as u64) as usize;
        self.observed_callback_frames = None;
        self.last_callbacks = self.counters.callbacks.load(Ordering::Relaxed);
        self.last_frames_played = self.counters.frames_played.load(Ordering::Relaxed);
        self.shared.device_rate.store(rate, Ordering::Relaxed);
        self.publish();
    }

    pub fn device_rate(&self) -> u32 {
        self.device_rate
    }

    /// Readouts for other threads.
    pub fn shared(&self) -> Arc<PumpShared> {
        Arc::clone(&self.shared)
    }

    /// The reader's concealment counters and stream readout.
    pub fn reader_shared(&self) -> Arc<PlayoutReaderShared> {
        self.reader.shared()
    }

    /// Largest gap between two pump wakes the target must cover (frames at
    /// the device rate). Set by the thread from measured wake times.
    pub fn set_wake_slack_frames(&mut self, frames: usize) {
        self.wake_slack_frames = frames;
    }

    /// The device callback size the target is built on.
    pub fn callback_frames(&self) -> usize {
        self.observed_callback_frames.unwrap_or(self.config.callback_frames_hint)
    }

    /// The fill (stereo frames at the device rate) the pump tops up to.
    pub fn target_frames(&self) -> usize {
        let lead =
            (self.config.lead_units * self.unit_device_frames).max(self.wake_slack_frames + self.unit_device_frames);
        self.callback_frames() + lead
    }

    /// Stereo frames in the ring.
    pub fn ring_fill_frames(&self) -> usize {
        self.producer.available_to_read() / 2
    }

    fn publish(&self) {
        self.shared.ring_fill_frames.store(self.ring_fill_frames(), Ordering::Relaxed);
        self.shared.target_frames.store(self.target_frames(), Ordering::Relaxed);
        self.shared.callback_frames.store(self.callback_frames(), Ordering::Relaxed);
    }

    /// Learns the device callback size from the sink's counters (average
    /// frames per callback since the last look; the largest seen wins).
    fn observe_callbacks(&mut self) {
        let callbacks = self.counters.callbacks.load(Ordering::Relaxed);
        let frames = self.counters.frames_played.load(Ordering::Relaxed);
        if callbacks > self.last_callbacks && frames >= self.last_frames_played {
            let per_callback = (frames - self.last_frames_played).div_ceil(callbacks - self.last_callbacks) as usize;
            if per_callback > 0 {
                self.observed_callback_frames = Some(self.observed_callback_frames.unwrap_or(0).max(per_callback));
            }
        }
        self.last_callbacks = callbacks;
        self.last_frames_played = frames;
    }

    /// Produces one 5 ms unit when the ring is below its target; returns
    /// whether it did. Call repeatedly until it returns false.
    pub fn step(&mut self) -> bool {
        self.observe_callbacks();
        let fill = self.ring_fill_frames();
        let room_needed = (self.unit_device_frames + 2) * 2;
        if fill >= self.target_frames() || self.producer.available_to_write() < room_needed {
            self.publish();
            return false;
        }
        self.reader.read(&mut self.slot);
        let gain = self.shared.gain();
        if gain != 1.0 {
            for sample in self.slot.iter_mut() {
                *sample *= gain;
            }
        }
        let frames = if self.left.is_passthrough() {
            self.out[..UNIT_SAMPLES].copy_from_slice(&self.slot);
            UNIT_FRAMES
        } else {
            for (i, pair) in self.slot.chunks_exact(2).enumerate() {
                self.left_in[i] = pair[0];
                self.right_in[i] = pair[1];
            }
            let l = self.left.process(&self.left_in, &mut self.left_out);
            let r = self.right.process(&self.right_in, &mut self.right_out);
            let n = l.min(r);
            for i in 0..n {
                self.out[2 * i] = self.left_out[i];
                self.out[2 * i + 1] = self.right_out[i];
            }
            n
        };
        self.producer.write(&self.out[..frames * 2]);
        self.shared.units.fetch_add(1, Ordering::Relaxed);
        self.publish();
        true
    }

    /// Steps until the ring reaches its target; returns the units produced.
    pub fn prime(&mut self) -> usize {
        let mut units = 0;
        while self.step() {
            units += 1;
        }
        units
    }

    /// Re-arms the reader for a fresh run (Swift `RenderContext.restart`):
    /// the in-flight frame and the concealment state are dropped, the next
    /// audio fades in.
    pub fn reset_reader(&mut self) {
        self.reader.reset();
        self.left.reset(None);
        self.right.reset(None);
    }

    /// Replaces the ring (when a sink lost the old one) and returns the new
    /// consumer. Allocates; not for the step path.
    pub fn replace_ring(&mut self) -> SpscConsumer {
        let (producer, consumer) = spsc_ring(self.config.ring_capacity_samples);
        self.producer = producer;
        self.publish();
        consumer
    }
}

/// Why the supervisor restarted the sink.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestartReason {
    /// Packets arrive but nothing is played (Swift watchdog).
    Watchdog(StallReason),
    /// The backend reported a fatal stream error (`StreamCounters::errors`).
    DeviceError,
    /// The system default output changed (only when following the default).
    DefaultDeviceChanged,
    /// The last start failed; retrying.
    StartFailed,
}

impl RestartReason {
    pub fn describe(self) -> &'static str {
        match self {
            RestartReason::Watchdog(StallReason::RenderStopped) => "watchdog: render callback stopped",
            RestartReason::Watchdog(StallReason::NothingPlayable) => "watchdog: rendering but nothing playable",
            RestartReason::DeviceError => "device error",
            RestartReason::DefaultDeviceChanged => "default output changed",
            RestartReason::StartFailed => "retrying a failed start",
        }
    }
}

/// Settings of a [`SinkSupervisor`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SupervisorConfig {
    pub watchdog: PlaybackWatchdogConfig,
    /// Restart when the system default output changes (only when no device
    /// was named).
    pub follow_default_device: bool,
    /// Spacing of error / failed-start restarts; doubles while the device
    /// does not call back between restarts, up to `max_retry_seconds`.
    pub initial_retry_seconds: f64,
    pub max_retry_seconds: f64,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            watchdog: PlaybackWatchdogConfig::default(),
            follow_default_device: false,
            initial_retry_seconds: 1.0,
            max_retry_seconds: 30.0,
        }
    }
}

/// Owns the output sink and restarts it (stop → start with the same ring)
/// when the [`PlaybackWatchdog`] reports a stall, when the stream reports a
/// fatal error, or when the default output changes. Pure decisions over an
/// injected time (`now`, seconds) like the watchdog itself; the caller
/// drives it every ~250 ms.
pub struct SinkSupervisor<K> {
    sink: K,
    counters: Arc<StreamCounters>,
    watchdog: PlaybackWatchdog,
    config: SupervisorConfig,
    running: Option<DeviceConfig>,
    /// Ring kept when `config()` failed before the sink took it.
    spare: Option<SpscConsumer>,
    last_errors: u64,
    last_default: Option<String>,
    last_render_calls: u64,
    retry_delay: f64,
    next_attempt_at: f64,
    restarts: usize,
    last_reason: Option<RestartReason>,
}

impl<K: AudioSink> SinkSupervisor<K> {
    pub fn new(sink: K, counters: Arc<StreamCounters>, config: SupervisorConfig) -> Self {
        Self {
            sink,
            counters,
            watchdog: PlaybackWatchdog::new(config.watchdog),
            config,
            running: None,
            spare: None,
            last_errors: 0,
            last_default: None,
            last_render_calls: 0,
            retry_delay: config.initial_retry_seconds,
            next_attempt_at: f64::NEG_INFINITY,
            restarts: 0,
            last_reason: None,
        }
    }

    pub fn sink(&self) -> &K {
        &self.sink
    }

    pub fn sink_mut(&mut self) -> &mut K {
        &mut self.sink
    }

    /// The format of the running stream; `None` while the sink is down.
    pub fn running(&self) -> Option<&DeviceConfig> {
        self.running.as_ref()
    }

    /// Restarts so far (not counting the first start).
    pub fn restarts(&self) -> usize {
        self.restarts
    }

    pub fn last_reason(&self) -> Option<RestartReason> {
        self.last_reason
    }

    /// First start: matches the pump to the device rate, primes the ring and
    /// starts the sink. On failure the supervisor keeps the ring and
    /// `evaluate` asks for a retry after the backoff.
    pub fn start<S>(
        &mut self,
        now: f64,
        ring: SpscConsumer,
        pump: &mut PlayoutPump<S>,
    ) -> Result<DeviceConfig, AudioError>
    where
        S: FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot,
    {
        let result = self.launch(ring, pump);
        if result.is_err() {
            self.schedule_retry(now);
        }
        result
    }

    fn launch<S>(&mut self, mut ring: SpscConsumer, pump: &mut PlayoutPump<S>) -> Result<DeviceConfig, AudioError>
    where
        S: FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot,
    {
        self.running = None;
        ring.reset();
        let config = match self.sink.config() {
            Ok(config) => config,
            Err(error) => {
                self.spare = Some(ring);
                return Err(error);
            }
        };
        if config.sample_rate != pump.device_rate() {
            pump.set_device_rate(config.sample_rate);
        }
        pump.reset_reader();
        pump.prime();
        match self.sink.start(ring, Arc::clone(&self.counters)) {
            Ok(opened) => {
                if opened.sample_rate != pump.device_rate() {
                    // The device opened at another rate than it reported: the
                    // primed units are off-rate for a few ms, the rest is not.
                    pump.set_device_rate(opened.sample_rate);
                }
                self.last_errors = self.counters.errors.load(Ordering::Relaxed);
                if self.config.follow_default_device {
                    self.last_default = Some(opened.name.clone());
                }
                self.running = Some(opened.clone());
                Ok(opened)
            }
            Err(error) => {
                // The sink parked the ring; `stop` hands it back.
                Err(error)
            }
        }
    }

    fn schedule_retry(&mut self, now: f64) {
        self.next_attempt_at = now + self.retry_delay;
        self.retry_delay = (self.retry_delay * 2.0).min(self.config.max_retry_seconds);
    }

    /// One supervision tick with the jitter buffer's cumulative `received` /
    /// `played` and the current default output name (`None`: unknown or not
    /// followed). Returns why the sink should restart, if it should.
    pub fn evaluate(
        &mut self,
        now: f64,
        received: usize,
        played: usize,
        default_device: Option<&str>,
    ) -> Option<RestartReason> {
        // Progress resets the retry spacing: the device is calling back
        // (priming after a restart moves `played` without any device).
        let render_calls = self.counters.callbacks.load(Ordering::Relaxed);
        if render_calls > self.last_render_calls && self.running.is_some() {
            self.retry_delay = self.config.initial_retry_seconds;
        }
        self.last_render_calls = render_calls;
        let gate_open = now >= self.next_attempt_at;
        if self.running.is_none() {
            return gate_open.then_some(RestartReason::StartFailed);
        }
        if self.counters.errors.load(Ordering::Relaxed) > self.last_errors {
            return gate_open.then_some(RestartReason::DeviceError);
        }
        if self.config.follow_default_device {
            if let Some(name) = default_device {
                if self.last_default.as_deref() != Some(name) {
                    let changed = self.last_default.is_some();
                    self.last_default = Some(name.to_owned());
                    if changed {
                        return Some(RestartReason::DefaultDeviceChanged);
                    }
                }
            }
        }
        match self.watchdog.evaluate(now, received, played, render_calls as usize) {
            WatchdogVerdict::Restart(cause) => Some(RestartReason::Watchdog(cause)),
            _ => None,
        }
    }

    /// Restarts the sink: stop, reset the ring, re-read the device format,
    /// re-arm the reader, prime, start. The ring is the same one unless the
    /// sink lost it (then the pump gets a new one).
    pub fn restart<S>(
        &mut self,
        now: f64,
        reason: RestartReason,
        pump: &mut PlayoutPump<S>,
    ) -> Result<DeviceConfig, AudioError>
    where
        S: FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot,
    {
        self.restarts += 1;
        self.last_reason = Some(reason);
        self.watchdog.record_restart(now);
        let from_sink = self.sink.stop();
        let ring = match self.spare.take().or(from_sink) {
            Some(ring) => ring,
            None => pump.replace_ring(),
        };
        let result = self.launch(ring, pump);
        // One backoff step per attempt; a default-output switch that worked
        // is not a failure to space out.
        if result.is_err() || reason != RestartReason::DefaultDeviceChanged {
            self.schedule_retry(now);
        }
        result
    }

    /// Stops the sink and returns the ring.
    pub fn stop(&mut self) -> Option<SpscConsumer> {
        self.running = None;
        let from_sink = self.sink.stop();
        self.spare.take().or(from_sink)
    }
}

/// Settings of [`ReceiverPlayout`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayoutOptions {
    pub pump: PumpConfig,
    pub supervisor: SupervisorConfig,
    /// How often the pump thread wakes to top the ring up.
    pub pump_interval: Duration,
    /// How often the supervisor runs (Swift: 250 ms).
    pub supervise_interval: Duration,
    /// How often the default output name is polled (when followed).
    pub default_device_poll: Duration,
}

impl Default for PlayoutOptions {
    fn default() -> Self {
        Self {
            pump: PumpConfig::default(),
            supervisor: SupervisorConfig::default(),
            pump_interval: Duration::from_millis(2),
            supervise_interval: Duration::from_millis(250),
            default_device_poll: Duration::from_secs(1),
        }
    }
}

/// Returns the current default output name (e.g.
/// `audio_io::default_output_device_name`).
pub type DefaultDeviceProbe = Box<dyn Fn() -> Option<String> + Send>;

/// Sink state for status lines.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayoutStatus {
    /// The running device; `None` while it is down.
    pub device: Option<DeviceConfig>,
    pub restarts: usize,
    pub last_restart: Option<RestartReason>,
    /// The last start / restart error.
    pub last_error: Option<String>,
}

/// The playout thread: a [`PlayoutPump`] stepped every ~2 ms and a
/// [`SinkSupervisor`] every 250 ms, on one thread that also owns the sink
/// (created there, so the sink type need not be `Send`). A second small
/// thread polls the default output name so that a slow device query never
/// delays the pump.
pub struct ReceiverPlayout {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    watcher: Option<JoinHandle<()>>,
    pump: Arc<PumpShared>,
    reader: Arc<PlayoutReaderShared>,
    counters: Arc<StreamCounters>,
    status: Arc<Mutex<PlayoutStatus>>,
}

/// Largest wake gap over the current and the previous 5 s window.
struct WakeGaps {
    window_start: Instant,
    current: Duration,
    previous: Duration,
}

impl WakeGaps {
    fn record(&mut self, now: Instant, gap: Duration) -> Duration {
        if now.duration_since(self.window_start) >= Duration::from_secs(5) {
            self.previous = self.current;
            self.current = Duration::ZERO;
            self.window_start = now;
        }
        self.current = self.current.max(gap);
        self.current.max(self.previous)
    }
}

impl ReceiverPlayout {
    /// Starts the playout thread for `jitter_buffer`. `make_sink` runs on
    /// that thread. With `default_device`, the supervisor follows the system
    /// default output (pass it only when no device was named). Returns once
    /// the sink has started, or its start error.
    pub fn start<K, F>(
        jitter_buffer: Arc<JitterBuffer>,
        decoder: Option<Box<dyn PlayoutDecoder>>,
        make_sink: F,
        default_device: Option<DefaultDeviceProbe>,
        clock: Arc<dyn Clock>,
        options: PlayoutOptions,
    ) -> Result<Self, AudioError>
    where
        K: AudioSink + 'static,
        F: FnOnce() -> K + Send + 'static,
    {
        let stop = Arc::new(AtomicBool::new(false));
        let counters = Arc::new(StreamCounters::default());
        let status = Arc::new(Mutex::new(PlayoutStatus::default()));
        let default_name: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let mut supervisor_config = options.supervisor;
        supervisor_config.follow_default_device = default_device.is_some();

        let watcher = match default_device {
            Some(probe) => {
                *default_name.lock().unwrap_or_else(|e| e.into_inner()) = probe();
                let (stop, name) = (Arc::clone(&stop), Arc::clone(&default_name));
                let poll = options.default_device_poll;
                Some(
                    std::thread::Builder::new()
                        .name("default-output-watch".into())
                        .spawn(move || {
                            let tick = Duration::from_millis(100).min(poll);
                            let mut waited = Duration::ZERO;
                            while !stop.load(Ordering::Relaxed) {
                                std::thread::sleep(tick);
                                waited += tick;
                                if waited >= poll {
                                    waited = Duration::ZERO;
                                    let current = probe();
                                    *name.lock().unwrap_or_else(|e| e.into_inner()) = current;
                                }
                            }
                        })
                        .map_err(|e| AudioError::Backend(e.to_string()))?,
                )
            }
            None => None,
        };

        type Started = Result<(Arc<PumpShared>, Arc<PlayoutReaderShared>), AudioError>;
        let (started_tx, started_rx) = mpsc::channel::<Started>();
        let thread = {
            let (stop, counters, status, default_name) =
                (Arc::clone(&stop), Arc::clone(&counters), Arc::clone(&status), Arc::clone(&default_name));
            std::thread::Builder::new()
                .name("playout".into())
                .spawn(move || {
                    let sink = make_sink();
                    let (producer, consumer) = spsc_ring(options.pump.ring_capacity_samples);
                    let rate = sink.config().map(|c| c.sample_rate).unwrap_or(AudioFormat::SAMPLE_RATE as u32);
                    let buffer = Arc::clone(&jitter_buffer);
                    let source = move |payload: &mut [u8], skipped: &mut [u8]| buffer.pop_into(payload, skipped);
                    let mut pump =
                        PlayoutPump::new(source, decoder, producer, Arc::clone(&counters), rate, options.pump);
                    let mut supervisor = SinkSupervisor::new(sink, counters, supervisor_config);
                    match supervisor.start(clock.now(), consumer, &mut pump) {
                        Ok(device) => {
                            status.lock().unwrap_or_else(|e| e.into_inner()).device = Some(device);
                            let _ = started_tx.send(Ok((pump.shared(), pump.reader_shared())));
                        }
                        Err(error) => {
                            supervisor.stop();
                            let _ = started_tx.send(Err(error));
                            return;
                        }
                    }
                    let mut next_supervise = Instant::now() + options.supervise_interval;
                    let mut last_wake = Instant::now();
                    let mut gaps =
                        WakeGaps { window_start: last_wake, current: Duration::ZERO, previous: Duration::ZERO };
                    while !stop.load(Ordering::Relaxed) {
                        let woke = Instant::now();
                        let slack = gaps.record(woke, woke.duration_since(last_wake));
                        last_wake = woke;
                        let slack_frames = (slack.as_secs_f64() * f64::from(pump.device_rate())).ceil() as usize;
                        pump.set_wake_slack_frames(slack_frames);
                        let mut units = 0;
                        while units < MAX_UNITS_PER_WAKE && pump.step() {
                            units += 1;
                        }
                        if woke >= next_supervise {
                            next_supervise = woke + options.supervise_interval;
                            let stats = jitter_buffer.stats();
                            let default = default_name.lock().unwrap_or_else(|e| e.into_inner()).clone();
                            let now = clock.now();
                            if let Some(reason) =
                                supervisor.evaluate(now, stats.received, stats.played, default.as_deref())
                            {
                                let result = supervisor.restart(now, reason, &mut pump);
                                let mut status = status.lock().unwrap_or_else(|e| e.into_inner());
                                status.restarts = supervisor.restarts();
                                status.last_restart = Some(reason);
                                match result {
                                    Ok(device) => {
                                        status.device = Some(device);
                                        status.last_error = None;
                                    }
                                    Err(error) => {
                                        status.device = None;
                                        status.last_error = Some(error.to_string());
                                    }
                                }
                                // A restart blocks for a while; not a wake gap.
                                last_wake = Instant::now();
                            }
                        }
                        std::thread::sleep(options.pump_interval);
                    }
                    supervisor.stop();
                })
                .map_err(|e| AudioError::Backend(e.to_string()))?
        };

        let joined = |stop: &AtomicBool, thread: JoinHandle<()>, watcher: Option<JoinHandle<()>>| {
            stop.store(true, Ordering::Relaxed);
            let _ = thread.join();
            if let Some(watcher) = watcher {
                let _ = watcher.join();
            }
        };
        match started_rx.recv() {
            Ok(Ok((pump, reader))) => Ok(Self { stop, thread: Some(thread), watcher, pump, reader, counters, status }),
            Ok(Err(error)) => {
                joined(&stop, thread, watcher);
                Err(error)
            }
            Err(_) => {
                joined(&stop, thread, watcher);
                Err(AudioError::Backend("playout thread ended before the sink started".into()))
            }
        }
    }

    /// Ring fill, target, device rate and callback size.
    pub fn pump(&self) -> &Arc<PumpShared> {
        &self.pump
    }

    /// Concealment counters and the stream being played.
    pub fn reader(&self) -> &Arc<PlayoutReaderShared> {
        &self.reader
    }

    /// The sink's callback counters (underruns, errors, xruns), cumulative
    /// across restarts.
    pub fn counters(&self) -> &Arc<StreamCounters> {
        &self.counters
    }

    pub fn status(&self) -> PlayoutStatus {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Local playback gain (0…1).
    pub fn set_gain(&self, gain: f32) {
        self.pump.set_gain(gain);
    }

    /// Adds the playout fields to a stats line (`extra`). Keys follow the
    /// Swift `StatsLine` where iOS has the same field (`engineRunning`,
    /// `engineRestarts`, `sessionSampleRate`, `ioBufferMs`, the concealment
    /// counters, `codec`); the ring and device-callback fields are
    /// desktop-only (`ringMs`, `ringTargetMs`, `outputDevice`,
    /// `deviceUnderrunFrames`, `deviceErrors`, `deviceXruns`).
    pub fn add_stats(&self, line: &mut StatsLine) {
        let extra: &mut BTreeMap<String, Value> = &mut line.extra;
        let mut put = |key: &str, value: Value| {
            extra.insert(key.to_owned(), value);
        };
        let tenths = |ms: f64| Value::from((ms * 10.0).round() / 10.0);
        let device = self.counters.snapshot();
        let concealment = self.reader.stats();
        let status = self.status();
        let rate = f64::from(self.pump.device_rate().max(1));
        put("engineRunning", Value::from(status.device.is_some()));
        put("engineRestarts", Value::from(status.restarts));
        put("outputDevice", Value::from(status.device.as_ref().map_or("", |d| d.name.as_str())));
        put("sessionSampleRate", Value::from(rate));
        put("ioBufferMs", tenths(self.pump.callback_frames() as f64 * 1000.0 / rate));
        put("ringMs", tenths(self.pump.ring_fill_ms()));
        put("ringTargetMs", tenths(self.pump.target_ms()));
        put("deviceUnderrunFrames", Value::from(device.underrun_frames));
        put("deviceErrors", Value::from(device.errors));
        put("deviceXruns", Value::from(device.xruns));
        put("concealedFrames", Value::from(concealment.concealed_frames));
        put("concealments", Value::from(concealment.concealments));
        put("fadeOuts", Value::from(concealment.fade_outs));
        put("fadeIns", Value::from(concealment.fade_ins));
        put("crossfades", Value::from(concealment.crossfades));
        put("opusPlcFrames", Value::from(concealment.opus_plc_frames));
        put("decodeErrors", Value::from(concealment.decode_errors));
        if let Some(stream) = self.reader.stream() {
            let codec = match stream.codec {
                AudioCodec::Pcm16 => "pcm16",
                AudioCodec::Opus => "opus",
            };
            put("codec", Value::from(codec));
            put("codecFrameMs", Value::from(stream.frame_slots * AudioFormat::FRAME_DURATION_MS));
        }
    }

    /// Stops the threads and the sink.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Some(watcher) = self.watcher.take() {
            let _ = watcher.join();
        }
    }
}

impl Drop for ReceiverPlayout {
    fn drop(&mut self) {
        self.shutdown();
    }
}
