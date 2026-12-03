//! The receiver's playout pipeline: jitter buffer → `PcmFrameReader` (Opus
//! decode, concealment) → (48 kHz → device rate) → output device, all inside
//! the device callback, plus the sink supervision of Swift
//! `PlaybackController.supervise()`.
//!
//! Like iOS (`AudioOutput.swift`, which reads `PCMFrameReader` in the render
//! block of an `AVAudioSourceNode`), the device callback pulls the reader
//! directly through [`PlayoutRenderer`], an [`audio_io::RenderSource`]. There
//! is no ring and no thread in between, so nothing adds latency beyond the
//! jitter buffer and the device buffer, and an OS that wakes some thread
//! late cannot starve the device:
//!
//! - at 48 kHz the reader fills the device buffer directly;
//! - at another device rate the renderer reads exactly the input frames one
//!   callback needs (`LinearResampler::input_needed`) and carries at most a
//!   couple of surplus frames (upsampling) to the next callback;
//! - the reader is drained at exactly the device's rate: a device a few
//!   hundred ppm off the sender only moves the jitter-buffer depth, which the
//!   buffer's latency trim and target estimator already handle.
//!
//! The only synchronization the callback meets is the jitter buffer's state
//! lock (a slot copy, once per 5 ms of audio), shared with the UDP thread's
//! `insert`. Opus decoding runs after the lock is released. The desktop
//! source, [`jitter_source`], waits for that lock (`JitterBuffer::pop_into`)
//! and [`PlayoutShared`] records the longest wait; the iOS renderer uses
//! [`try_jitter_source`], which never waits and conceals the slot instead.
//!
//! [`PlayoutRenderer`] and [`SinkSupervisor`] own no threads or clocks, so
//! tests drive them on a virtual clock; [`ReceiverPlayout`] is the thin thread
//! around the supervisor.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use audio_io::{AudioError, AudioSink, Clock, DeviceConfig, RenderSource, StreamCounters};
use bridge_core::{
    AudioCodec, AudioFormat, JitterBuffer, LinearResampler, PcmFrameReader, PlaybackWatchdog, PlaybackWatchdogConfig,
    PlayoutDecoder, PlayoutReaderShared, PlayoutSlot, StallReason, WatchdogVerdict,
};
use serde_json::Value;

use crate::stats::StatsLine;

const SOURCE_RATE: f64 = AudioFormat::SAMPLE_RATE;
/// Highest device rate the renderer's preallocated buffers cover.
pub const MAX_DEVICE_RATE: u32 = 384_000;
/// Lowest device rate the renderer resamples to.
pub const MIN_DEVICE_RATE: u32 = 8_000;
/// Most 48 kHz input frames one resampling step reads (larger callbacks
/// loop).
const MAX_CHUNK_INPUT_FRAMES: usize = 1024;

/// Readouts of a renderer, shared with other threads (relaxed atomics).
#[derive(Debug)]
pub struct PlayoutShared {
    device_rate: AtomicU32,
    gain_bits: AtomicU32,
    carry_frames: AtomicUsize,
    /// Longest `JitterBuffer::pop_into` (lock wait + slot copy) in ns: since
    /// the last `take_max_pop`, and since creation.
    window_max_pop_ns: AtomicU64,
    max_pop_ns: AtomicU64,
    pops: AtomicU64,
    /// Slots [`try_jitter_source`] concealed because the buffer was locked.
    contended_pops: AtomicU64,
    /// Late frames of those slots it dropped at the next pop.
    caught_up_pops: AtomicU64,
}

impl Default for PlayoutShared {
    fn default() -> Self {
        Self {
            device_rate: AtomicU32::new(AudioFormat::SAMPLE_RATE as u32),
            gain_bits: AtomicU32::new(1.0f32.to_bits()),
            carry_frames: AtomicUsize::new(0),
            window_max_pop_ns: AtomicU64::new(0),
            max_pop_ns: AtomicU64::new(0),
            pops: AtomicU64::new(0),
            contended_pops: AtomicU64::new(0),
            caught_up_pops: AtomicU64::new(0),
        }
    }
}

impl PlayoutShared {
    /// The device rate the renderer was last prepared for.
    pub fn device_rate(&self) -> u32 {
        self.device_rate.load(Ordering::Relaxed)
    }

    /// Resampled frames carried to the next callback (at most a few, only
    /// when upsampling): latency on top of the jitter buffer and the device.
    pub fn carry_frames(&self) -> usize {
        self.carry_frames.load(Ordering::Relaxed)
    }

    /// Local playback gain (0…1), applied in the callback.
    pub fn set_gain(&self, gain: f32) {
        self.gain_bits.store(gain.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }

    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }

    /// Jitter-buffer pops served since creation.
    pub fn pops(&self) -> u64 {
        self.pops.load(Ordering::Relaxed)
    }

    fn record_pop(&self, elapsed: Duration) {
        let ns = elapsed.as_nanos() as u64;
        self.window_max_pop_ns.fetch_max(ns, Ordering::Relaxed);
        self.max_pop_ns.fetch_max(ns, Ordering::Relaxed);
        self.pops.fetch_add(1, Ordering::Relaxed);
    }

    /// Slots [`try_jitter_source`] found the jitter buffer locked for and
    /// concealed instead of waiting.
    pub fn contended_pops(&self) -> u64 {
        self.contended_pops.load(Ordering::Relaxed)
    }

    /// Frames of contended slots dropped at the next pop so the missed slot
    /// adds no latency.
    pub fn caught_up_pops(&self) -> u64 {
        self.caught_up_pops.load(Ordering::Relaxed)
    }

    /// Longest pop (lock wait + slot copy) since the previous call; starts a
    /// new window. Meant for one reader (the stats log).
    pub fn take_max_pop(&self) -> Duration {
        Duration::from_nanos(self.window_max_pop_ns.swap(0, Ordering::Relaxed))
    }

    /// Longest pop since creation.
    pub fn max_pop(&self) -> Duration {
        Duration::from_nanos(self.max_pop_ns.load(Ordering::Relaxed))
    }
}

/// The reader's slot source over `buffer`: `JitterBuffer::pop_into`, timed
/// into `shared` (`Instant::now` is a clock read without a syscall on the
/// desktop targets).
pub fn jitter_source(
    buffer: Arc<JitterBuffer>,
    shared: Arc<PlayoutShared>,
) -> impl FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot + Send + 'static {
    move |payload: &mut [u8], skipped: &mut [u8]| {
        let started = Instant::now();
        let slot = buffer.pop_into(payload, skipped);
        shared.record_pop(started.elapsed());
        slot
    }
}

/// Tries of the jitter buffer's lock per slot in [`try_jitter_source`]
/// before it gives up: under 10 µs of spinning on Apple silicon, enough to
/// ride out an `insert` (a slot copy) without ever blocking or making a
/// syscall. Against a network thread inserting in a tight loop plus a stats
/// reader, one try gave up on 3-22 % of slots, 64 tries on 0.2-0.5 % and
/// 256 on 0-0.4 % (suite-ffi
/// `render_never_waits_while_other_threads_hammer_the_buffer`, release).
pub const TRY_POP_ATTEMPTS: u32 = 256;

/// The reader's slot source for a callback that must never wait (iOS):
/// `JitterBuffer::try_pop_into`, retried [`TRY_POP_ATTEMPTS`] times with a
/// spin hint in between. When the lock stays taken (an `insert` or `stats`
/// on a preempted thread) it returns [`PlayoutSlot::Underrun`], so the
/// reader conceals that one 5 ms slot (a short fade, or silence when nothing
/// played yet), and counts it in [`PlayoutShared::contended_pops`]. The
/// missed slot's frame is dropped at the next successful pop when the buffer
/// is above its target ([`PlayoutShared::caught_up_pops`]), so a missed pop
/// costs no lasting latency. The first slot of a 20 ms Opus frame is kept
/// (the reader decodes the frame from it); a later part goes instead.
pub fn try_jitter_source(
    buffer: Arc<JitterBuffer>,
    shared: Arc<PlayoutShared>,
) -> impl FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot + Send + 'static {
    let mut missed = 0usize;
    move |payload: &mut [u8], skipped: &mut [u8]| {
        let started = Instant::now();
        for attempt in 0..TRY_POP_ATTEMPTS {
            if let Some((slot, catch_up)) = buffer.try_pop_into(payload, skipped, missed) {
                // Owed only when a 20 ms frame's first slot had to play;
                // anything else is moot (the buffer is at or below target).
                missed = catch_up.owed;
                shared.caught_up_pops.fetch_add(catch_up.dropped as u64, Ordering::Relaxed);
                shared.record_pop(started.elapsed());
                return slot;
            }
            if attempt + 1 < TRY_POP_ATTEMPTS {
                std::hint::spin_loop();
            }
        }
        missed = missed.saturating_add(1);
        shared.contended_pops.fetch_add(1, Ordering::Relaxed);
        PlayoutSlot::Underrun
    }
}

/// The device callback's playout: pulls the playout reader, resamples 48 kHz
/// to the device rate when they differ, applies the local gain, and fills the
/// device buffer (see the module docs).
///
/// `render` allocates nothing, takes no locks of its own (the reader's
/// source, `JitterBuffer::pop_into`, takes the buffer's short lock) and makes
/// no syscalls; every buffer is sized at construction for rates up to
/// [`MAX_DEVICE_RATE`].
pub struct PlayoutRenderer<S> {
    reader: PcmFrameReader<S>,
    shared: Arc<PlayoutShared>,
    device_rate: u32,
    left: LinearResampler,
    right: LinearResampler,
    input: Box<[f32]>,
    left_in: Box<[f32]>,
    right_in: Box<[f32]>,
    left_out: Box<[f32]>,
    right_out: Box<[f32]>,
    /// Interleaved resampled frames produced beyond the last callback.
    carry: Box<[f32]>,
    carry_frames: usize,
}

fn max_chunk_output_frames() -> usize {
    LinearResampler::with_output_rate(SOURCE_RATE, f64::from(MAX_DEVICE_RATE)).max_output(MAX_CHUNK_INPUT_FRAMES)
}

impl<S> PlayoutRenderer<S>
where
    S: FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot,
{
    /// A renderer reading slots from `source` (normally [`jitter_source`]),
    /// reporting into `shared` and the reader readouts `reader_shared`, for a
    /// device at 48 kHz until [`RenderSource::prepare`] says otherwise.
    pub fn new(
        source: S,
        decoder: Option<Box<dyn PlayoutDecoder>>,
        shared: Arc<PlayoutShared>,
        reader_shared: Arc<PlayoutReaderShared>,
    ) -> Self {
        let max_out = max_chunk_output_frames();
        let zeros = |n: usize| vec![0f32; n].into_boxed_slice();
        let mut renderer = Self {
            reader: PcmFrameReader::with_shared(source, decoder, reader_shared),
            shared,
            device_rate: 0,
            left: LinearResampler::new(SOURCE_RATE),
            right: LinearResampler::new(SOURCE_RATE),
            input: zeros(MAX_CHUNK_INPUT_FRAMES * 2),
            left_in: zeros(MAX_CHUNK_INPUT_FRAMES),
            right_in: zeros(MAX_CHUNK_INPUT_FRAMES),
            left_out: zeros(max_out),
            right_out: zeros(max_out),
            carry: zeros(max_out * 2),
            carry_frames: 0,
        };
        renderer.set_device_rate(AudioFormat::SAMPLE_RATE as u32);
        renderer
    }

    /// Switches to a device running at `rate` (clamped to
    /// [`MIN_DEVICE_RATE`]…[`MAX_DEVICE_RATE`]): new resamplers, no carry.
    pub fn set_device_rate(&mut self, rate: u32) {
        let rate = rate.clamp(MIN_DEVICE_RATE, MAX_DEVICE_RATE);
        self.device_rate = rate;
        self.left = LinearResampler::with_output_rate(SOURCE_RATE, f64::from(rate));
        self.right = LinearResampler::with_output_rate(SOURCE_RATE, f64::from(rate));
        self.carry_frames = 0;
        self.shared.device_rate.store(rate, Ordering::Relaxed);
        self.shared.carry_frames.store(0, Ordering::Relaxed);
    }

    pub fn device_rate(&self) -> u32 {
        self.device_rate
    }

    pub fn shared(&self) -> Arc<PlayoutShared> {
        Arc::clone(&self.shared)
    }

    /// The reader's concealment counters and stream readout.
    pub fn reader_shared(&self) -> Arc<PlayoutReaderShared> {
        self.reader.shared()
    }

    /// Resampled frames carried to the next callback.
    pub fn carry_frames(&self) -> usize {
        self.carry_frames
    }

    /// Re-arms the reader for a fresh run (Swift `RenderContext.restart`):
    /// the in-flight frame and the concealment state are dropped, the next
    /// audio fades in.
    pub fn reset_reader(&mut self) {
        self.reader.reset();
        self.left.reset(None);
        self.right.reset(None);
        self.carry_frames = 0;
        self.shared.carry_frames.store(0, Ordering::Relaxed);
    }

    /// Fills `out` (interleaved stereo at the device rate) completely.
    pub fn fill(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        let mut written = 0;
        if self.carry_frames > 0 {
            let take = self.carry_frames.min(frames);
            out[..take * 2].copy_from_slice(&self.carry[..take * 2]);
            self.carry.copy_within(take * 2..self.carry_frames * 2, 0);
            self.carry_frames -= take;
            written = take;
        }
        if self.left.is_passthrough() {
            self.reader.read(&mut out[written * 2..frames * 2]);
        } else {
            while written < frames {
                let wanted = frames - written;
                let input = self.left.input_needed(wanted).clamp(1, MAX_CHUNK_INPUT_FRAMES);
                self.reader.read(&mut self.input[..input * 2]);
                for (i, pair) in self.input[..input * 2].as_chunks::<2>().0.iter().enumerate() {
                    self.left_in[i] = pair[0];
                    self.right_in[i] = pair[1];
                }
                // `left_out` holds `max_output` of the chunk, so `process`
                // always consumes the whole input.
                let l = self.left.process(&self.left_in[..input], &mut self.left_out);
                let r = self.right.process(&self.right_in[..input], &mut self.right_out);
                let produced = l.min(r);
                let used = produced.min(wanted);
                for i in 0..used {
                    out[2 * (written + i)] = self.left_out[i];
                    out[2 * (written + i) + 1] = self.right_out[i];
                }
                for i in used..produced {
                    let k = self.carry_frames;
                    self.carry[2 * k] = self.left_out[i];
                    self.carry[2 * k + 1] = self.right_out[i];
                    self.carry_frames += 1;
                }
                written += used;
            }
        }
        let gain = self.shared.gain();
        if gain != 1.0 {
            for sample in out[..frames * 2].iter_mut() {
                *sample *= gain;
            }
        }
        self.shared.carry_frames.store(self.carry_frames, Ordering::Relaxed);
    }
}

impl<S> RenderSource for PlayoutRenderer<S>
where
    S: FnMut(&mut [u8], &mut [u8]) -> PlayoutSlot + Send,
{
    /// A new stream: matches the device rate and re-arms the reader.
    fn prepare(&mut self, config: &DeviceConfig) {
        if config.sample_rate != self.device_rate {
            self.set_device_rate(config.sample_rate);
        }
        self.reset_reader();
    }

    fn render(&mut self, out: &mut [f32]) -> usize {
        self.fill(out);
        out.len() / 2
    }
}

/// Builds a fresh render source when a sink lost the previous one.
pub type SourceFactory = Box<dyn FnMut() -> Box<dyn RenderSource> + Send>;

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
    /// was named). A switch to a bridge virtual device
    /// (`audio_io::is_bridge_virtual_device`) is not followed: the sink keeps
    /// its output.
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

/// Owns the output sink and restarts it (stop → start with the same render
/// source) when the [`PlaybackWatchdog`] reports a stall, when the stream
/// reports a fatal error, or when the default output changes. Pure decisions
/// over an injected time (`now`, seconds) like the watchdog itself; the
/// caller drives it every ~250 ms.
pub struct SinkSupervisor<K> {
    sink: K,
    counters: Arc<StreamCounters>,
    watchdog: PlaybackWatchdog,
    config: SupervisorConfig,
    rebuild: SourceFactory,
    running: Option<DeviceConfig>,
    last_errors: u64,
    last_default: Option<String>,
    last_render_calls: u64,
    retry_delay: f64,
    next_attempt_at: f64,
    restarts: usize,
    rebuilt_sources: usize,
    last_reason: Option<RestartReason>,
}

impl<K: AudioSink> SinkSupervisor<K> {
    /// `rebuild` makes a new render source in the rare case the sink does not
    /// hand the old one back.
    pub fn new(sink: K, counters: Arc<StreamCounters>, config: SupervisorConfig, rebuild: SourceFactory) -> Self {
        Self {
            sink,
            counters,
            watchdog: PlaybackWatchdog::new(config.watchdog),
            config,
            rebuild,
            running: None,
            last_errors: 0,
            last_default: None,
            last_render_calls: 0,
            retry_delay: config.initial_retry_seconds,
            next_attempt_at: f64::NEG_INFINITY,
            restarts: 0,
            rebuilt_sources: 0,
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

    /// Render sources rebuilt because the sink lost one.
    pub fn rebuilt_sources(&self) -> usize {
        self.rebuilt_sources
    }

    pub fn last_reason(&self) -> Option<RestartReason> {
        self.last_reason
    }

    /// First start: hands `source` to the sink, which prepares it for the
    /// device format and starts rendering. On failure the sink keeps the
    /// source and `evaluate` asks for a retry after the backoff.
    pub fn start(&mut self, now: f64, source: Box<dyn RenderSource>) -> Result<DeviceConfig, AudioError> {
        let result = self.launch(source);
        if result.is_err() {
            self.schedule_retry(now);
        }
        result
    }

    fn launch(&mut self, source: Box<dyn RenderSource>) -> Result<DeviceConfig, AudioError> {
        self.running = None;
        // On failure the sink parked the source; `stop` hands it back.
        let opened = self.sink.start(source, Arc::clone(&self.counters))?;
        self.last_errors = self.counters.errors.load(Ordering::Relaxed);
        if self.config.follow_default_device {
            self.last_default = Some(opened.name.clone());
        }
        self.running = Some(opened.clone());
        Ok(opened)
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
        // Progress resets the retry spacing: the device is calling back.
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
            if let Some(name) = default_device.filter(|name| !audio_io::is_bridge_virtual_device(name)) {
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

    /// Restarts the sink: stop, take the render source back (or rebuild it),
    /// start again; the sink re-prepares it for the device format.
    pub fn restart(&mut self, now: f64, reason: RestartReason) -> Result<DeviceConfig, AudioError> {
        self.restarts += 1;
        self.last_reason = Some(reason);
        self.watchdog.record_restart(now);
        let source = match self.sink.stop() {
            Some(source) => source,
            None => {
                self.rebuilt_sources += 1;
                (self.rebuild)()
            }
        };
        let result = self.launch(source);
        // One backoff step per attempt; a default-output switch that worked
        // is not a failure to space out.
        if result.is_err() || reason != RestartReason::DefaultDeviceChanged {
            self.schedule_retry(now);
        }
        result
    }

    /// Stops the sink and returns the render source.
    pub fn stop(&mut self) -> Option<Box<dyn RenderSource>> {
        self.running = None;
        self.sink.stop()
    }
}

/// Settings of [`ReceiverPlayout`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayoutOptions {
    pub supervisor: SupervisorConfig,
    /// How often the supervisor runs (Swift: 250 ms).
    pub supervise_interval: Duration,
    /// How often the default output name is polled (when followed).
    pub default_device_poll: Duration,
}

impl Default for PlayoutOptions {
    fn default() -> Self {
        Self {
            supervisor: SupervisorConfig::default(),
            supervise_interval: Duration::from_millis(250),
            default_device_poll: Duration::from_secs(1),
        }
    }
}

/// Returns the current default output name (e.g.
/// `audio_io::default_output_device_name`).
pub type DefaultDeviceProbe = Box<dyn Fn() -> Option<String> + Send>;

/// Makes the reader's Opus decoder (e.g. `OpusPlayoutDecoder::boxed`).
pub type DecoderFactory = Box<dyn Fn() -> Option<Box<dyn PlayoutDecoder>> + Send>;

/// Sink state for status lines.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayoutStatus {
    /// The running device; `None` while it is down.
    pub device: Option<DeviceConfig>,
    pub restarts: usize,
    pub last_restart: Option<RestartReason>,
    /// How long the last restart took (stop + start), in ms.
    pub last_restart_ms: Option<f64>,
    /// The last start / restart error.
    pub last_error: Option<String>,
}

/// End-to-end playout latency in the terms of the iOS receiver
/// (`ReceiverModel.refreshStats`): `buffer` is the jitter-buffer depth plus
/// the partially played frame, `output` what the device adds (on iOS
/// `outputLatency + ioBufferDuration`; here the backend's
/// callback-to-playback time, or the device buffer when it reports none),
/// plus `carry`, the resampler surplus iOS does not have.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PlayoutLatency {
    pub buffer_ms: f64,
    pub io_buffer_ms: f64,
    pub output_ms: f64,
    pub carry_ms: f64,
}

impl PlayoutLatency {
    pub fn total_ms(&self) -> f64 {
        self.buffer_ms + self.output_ms + self.carry_ms
    }
}

/// The playout thread: owns the sink (created there, so the sink type need
/// not be `Send`) and runs the [`SinkSupervisor`] every 250 ms; the device
/// callback renders on its own. A second small thread polls the default
/// output name so that a slow device query never delays the supervisor.
pub struct ReceiverPlayout {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    watcher: Option<JoinHandle<()>>,
    playout: Arc<PlayoutShared>,
    reader: Arc<PlayoutReaderShared>,
    counters: Arc<StreamCounters>,
    status: Arc<Mutex<PlayoutStatus>>,
}

impl ReceiverPlayout {
    /// Starts the playout thread for `jitter_buffer`. `make_sink` runs on
    /// that thread. With `default_device`, the supervisor follows the system
    /// default output (pass it only when no device was named). Returns once
    /// the sink has started, or its start error.
    pub fn start<K, F>(
        jitter_buffer: Arc<JitterBuffer>,
        make_decoder: DecoderFactory,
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
        let playout = Arc::new(PlayoutShared::default());
        let reader = Arc::new(PlayoutReaderShared::default());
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

        let (started_tx, started_rx) = mpsc::channel::<Result<(), AudioError>>();
        let thread = {
            let (stop, counters, status, default_name, playout, reader) = (
                Arc::clone(&stop),
                Arc::clone(&counters),
                Arc::clone(&status),
                Arc::clone(&default_name),
                Arc::clone(&playout),
                Arc::clone(&reader),
            );
            std::thread::Builder::new()
                .name("playout".into())
                .spawn(move || {
                    let sink = make_sink();
                    // The first lock of a std Mutex may allocate (macOS);
                    // take the jitter buffer's here, not in the callback.
                    let _ = jitter_buffer.stats();
                    let make_source = {
                        let buffer = Arc::clone(&jitter_buffer);
                        move || -> Box<dyn RenderSource> {
                            let source = jitter_source(Arc::clone(&buffer), Arc::clone(&playout));
                            Box::new(PlayoutRenderer::new(
                                source,
                                make_decoder(),
                                Arc::clone(&playout),
                                Arc::clone(&reader),
                            ))
                        }
                    };
                    let first = make_source();
                    let mut supervisor = SinkSupervisor::new(sink, counters, supervisor_config, Box::new(make_source));
                    match supervisor.start(clock.now(), first) {
                        Ok(device) => {
                            status.lock().unwrap_or_else(|e| e.into_inner()).device = Some(device);
                            let _ = started_tx.send(Ok(()));
                        }
                        Err(error) => {
                            supervisor.stop();
                            let _ = started_tx.send(Err(error));
                            return;
                        }
                    }
                    let tick = Duration::from_millis(50).min(options.supervise_interval);
                    let mut next_supervise = Instant::now() + options.supervise_interval;
                    while !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(tick);
                        let woke = Instant::now();
                        if woke < next_supervise {
                            continue;
                        }
                        next_supervise = woke + options.supervise_interval;
                        let stats = jitter_buffer.stats();
                        let default = default_name.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        let now = clock.now();
                        if let Some(reason) = supervisor.evaluate(now, stats.received, stats.played, default.as_deref())
                        {
                            let began = Instant::now();
                            let result = supervisor.restart(now, reason);
                            let took_ms = began.elapsed().as_secs_f64() * 1000.0;
                            let mut status = status.lock().unwrap_or_else(|e| e.into_inner());
                            status.restarts = supervisor.restarts();
                            status.last_restart = Some(reason);
                            status.last_restart_ms = Some(took_ms);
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
                        }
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
            Ok(Ok(())) => Ok(Self { stop, thread: Some(thread), watcher, playout, reader, counters, status }),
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

    /// Device rate, gain, resampler carry and jitter-buffer pop timing.
    pub fn playout(&self) -> &Arc<PlayoutShared> {
        &self.playout
    }

    /// Concealment counters and the stream being played.
    pub fn reader(&self) -> &Arc<PlayoutReaderShared> {
        &self.reader
    }

    /// The sink's callback counters (underruns, errors, xruns, timing),
    /// cumulative across restarts.
    pub fn counters(&self) -> &Arc<StreamCounters> {
        &self.counters
    }

    pub fn status(&self) -> PlayoutStatus {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Local playback gain (0…1).
    pub fn set_gain(&self, gain: f32) {
        self.playout.set_gain(gain);
    }

    /// The latency terms for a jitter-buffer depth of `depth_frames`.
    pub fn latency(&self, depth_frames: usize) -> PlayoutLatency {
        let rate = f64::from(self.playout.device_rate().max(1));
        let frame_ms = AudioFormat::FRAME_DURATION_MS as f64;
        let io_buffer_ms = self.counters.last_callback_frames.load(Ordering::Relaxed) as f64 * 1000.0 / rate;
        PlayoutLatency {
            buffer_ms: (depth_frames as f64 + self.reader.partially_played_frames()) * frame_ms,
            io_buffer_ms,
            output_ms: self.counters.output_latency().map_or(io_buffer_ms, |d| d.as_secs_f64() * 1000.0),
            carry_ms: self.playout.carry_frames() as f64 * 1000.0 / rate,
        }
    }

    /// Adds the playout fields to a stats line (`extra`) and starts new
    /// timing windows. Keys follow the Swift `StatsLine` where iOS has the
    /// same field (`engineRunning`, `engineRestarts`, `sessionSampleRate`,
    /// `ioBufferMs`, `outputMs`, the concealment counters, `codec`); the
    /// rest are desktop-only: `bufferMs` / `totalLatencyMs` (the iOS UI's
    /// buffer and total readouts), `carryMs`, `outputDevice`,
    /// `deviceUnderrunFrames`, `deviceErrors`, `deviceXruns`, and the
    /// per-line maxima `maxRenderMs` (callback duration), `maxCallbackGapMs`
    /// (between callback starts, across restarts, and including the time
    /// since the last callback, so a dead stream shows) and `maxPopUs`
    /// (jitter-buffer lock + copy), and `lastRestart` / `lastRestartMs`
    /// (why the sink last restarted and how long stop + start took).
    pub fn add_stats(&self, line: &mut StatsLine) {
        let latency = self.latency(line.depth_frames);
        let timing = self.counters.take_timing();
        let max_pop = self.playout.take_max_pop();
        let extra: &mut BTreeMap<String, Value> = &mut line.extra;
        let mut put = |key: &str, value: Value| {
            extra.insert(key.to_owned(), value);
        };
        let tenths = |ms: f64| Value::from((ms * 10.0).round() / 10.0);
        let hundredths = |ms: f64| Value::from((ms * 100.0).round() / 100.0);
        let device = self.counters.snapshot();
        let concealment = self.reader.stats();
        let status = self.status();
        put("engineRunning", Value::from(status.device.is_some()));
        put("engineRestarts", Value::from(status.restarts));
        put("lastRestart", Value::from(status.last_restart.map_or("", RestartReason::describe)));
        put("lastRestartMs", status.last_restart_ms.map_or(Value::Null, tenths));
        put("outputDevice", Value::from(status.device.as_ref().map_or("", |d| d.name.as_str())));
        put("sessionSampleRate", Value::from(f64::from(self.playout.device_rate())));
        put("ioBufferMs", tenths(latency.io_buffer_ms));
        put("outputMs", tenths(latency.output_ms));
        put("bufferMs", tenths(latency.buffer_ms));
        put("carryMs", hundredths(latency.carry_ms));
        put("totalLatencyMs", tenths(latency.total_ms()));
        put("deviceUnderrunFrames", Value::from(device.underrun_frames));
        put("deviceErrors", Value::from(device.errors));
        put("deviceXruns", Value::from(device.xruns));
        put("maxRenderMs", hundredths(timing.max_render.as_secs_f64() * 1000.0));
        put("maxCallbackGapMs", hundredths(timing.max_gap.as_secs_f64() * 1000.0));
        put("maxPopUs", Value::from((max_pop.as_secs_f64() * 1e6).round()));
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
            put("payloadBytes", Value::from(stream.payload_bytes));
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
