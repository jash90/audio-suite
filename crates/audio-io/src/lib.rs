//! Audio device boundary of the suite.
//!
//! - [`AudioSink`]: an output device. Its realtime callback pulls interleaved
//!   stereo `f32` frames from a [`RenderSource`] (the receiver's playout
//!   reader, or a ring) and never allocates.
//! - [`AudioSource`]: an input device that writes into an [`SpscProducer`] (M3).
//! - [`Clock`]: monotonic seconds, injected so pipelines can run on a virtual clock.
//!
//! Backends live behind features (`cpal`), so the traits compile on every target.
//!
//! # Render contract
//!
//! A sink asks its [`RenderSource`] for interleaved **stereo** `f32` frames
//! (`L R L R ...`) at the **device sample rate**, inside the device callback,
//! exactly as many as the device wants. The sink maps stereo to the device's
//! channel count (see [`render`]), so sources never depend on the device
//! layout. Before the first callback of every stream the sink calls
//! [`RenderSource::prepare`] with the format it actually opened.
//!
//! The receiver plays this way because a desktop sink owns its callback: an
//! intermediate ring filled by another thread adds latency and underruns
//! whenever the OS wakes that thread late (M2). [`SpscConsumer`] still
//! implements [`RenderSource`] for producers that run on their own thread.

pub mod render;

/// Core Audio declarations shared by the output and mic modules.
#[cfg(target_os = "macos")]
mod macos_core_audio;
/// The default output, output devices, volume and mute from Core Audio
/// (the Mac Audio Bridge output's automatic mode and volume keys).
#[cfg(target_os = "macos")]
pub mod macos_output;
/// The HAL driver's phone-microphone devices (raw CoreAudio).
#[cfg(target_os = "macos")]
pub mod macos_mic;

#[cfg(feature = "cpal")]
mod cpal_backend;
#[cfg(feature = "cpal")]
pub use cpal_backend::{
    default_input_device_name, default_output_device_name, fallback_output_device_name, input_device_names,
    output_device_names, CpalSink, CpalSource, PREFERRED_BUFFER,
};

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub use bridge_core::spsc::{SpscConsumer, SpscProducer};

/// Monotonic time in seconds. Only differences are meaningful.
pub trait Clock: Send + Sync {
    fn now(&self) -> f64;
}

/// [`Clock`] backed by `std::time::Instant`.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock {
    origin: std::time::Instant,
}

impl SystemClock {
    pub fn new() -> Self {
        Self { origin: std::time::Instant::now() }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for SystemClock {
    fn now(&self) -> f64 {
        self.origin.elapsed().as_secs_f64()
    }
}

/// Format the device will run at, known before the stream starts so the
/// producer side can resample to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceConfig {
    pub name: String,
    pub sample_rate: u32,
    pub channels: u16,
}

/// Counters the realtime callback updates with relaxed atomics only.
#[derive(Debug, Default)]
pub struct StreamCounters {
    /// Callbacks served.
    pub callbacks: AtomicU64,
    /// Frames (per-channel samples) handed to the device.
    pub frames_played: AtomicU64,
    /// Frames the source could not supply; the callback wrote silence
    /// instead. The receiver's playout source always supplies every frame
    /// (gaps are concealed upstream), so there it stays 0 by construction.
    pub underrun_frames: AtomicU64,
    /// Fatal backend errors (device lost, stream invalidated, host gone).
    /// Any increase means the stream is dead and must be rebuilt.
    pub errors: AtomicU64,
    /// Non-fatal glitches the backend reported (xruns; on macOS the device's
    /// processor-overload notifications: a callback that did not finish in
    /// time, so the device played a gap). The stream keeps running.
    pub xruns: AtomicU64,
    /// Frames of the last callback (the device buffer).
    pub last_callback_frames: AtomicU64,
    /// Device output latency of the last callback in ns: from the callback to
    /// the moment its first frame is heard (device buffer + device latency +
    /// safety offset on macOS), as the backend reports it. 0 when unknown.
    pub output_latency_ns: AtomicU64,
    /// Longest callback (render time) and longest gap between the starts of
    /// two callbacks, in ns: since the last [`StreamCounters::take_timing`] …
    pub window_max_render_ns: AtomicU64,
    pub window_max_gap_ns: AtomicU64,
    /// … and since creation.
    pub max_render_ns: AtomicU64,
    pub max_gap_ns: AtomicU64,
    /// Start of the last callback, in ns since [`callback_epoch`] (0: none
    /// yet). The counters outlive a stream, so the first callback after a
    /// restart measures its gap from the old stream's last callback, and a
    /// stall that ends in a restart is counted as one gap.
    pub last_callback_start_ns: AtomicU64,
}

/// Process-wide origin of [`StreamCounters::last_callback_start_ns`].
fn callback_epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn nanos_since_epoch(at: Instant) -> u64 {
    // +1 keeps a callback at the epoch itself distinct from "none yet".
    at.saturating_duration_since(callback_epoch()).as_nanos() as u64 + 1
}

/// Callback timing of a window (see [`StreamCounters::take_timing`]).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CallbackTiming {
    pub max_render: Duration,
    pub max_gap: Duration,
}

impl StreamCounters {
    pub fn snapshot(&self) -> StreamCountersSnapshot {
        StreamCountersSnapshot {
            callbacks: self.callbacks.load(Ordering::Relaxed),
            frames_played: self.frames_played.load(Ordering::Relaxed),
            underrun_frames: self.underrun_frames.load(Ordering::Relaxed),
            errors: self.errors.load(Ordering::Relaxed),
            xruns: self.xruns.load(Ordering::Relaxed),
        }
    }

    /// Records one callback's render time and the gap since the previous
    /// callback started (realtime-safe: relaxed atomics).
    pub fn record_timing(&self, render: Duration, gap: Option<Duration>) {
        let render = render.as_nanos() as u64;
        self.window_max_render_ns.fetch_max(render, Ordering::Relaxed);
        self.max_render_ns.fetch_max(render, Ordering::Relaxed);
        if let Some(gap) = gap {
            let gap = gap.as_nanos() as u64;
            self.window_max_gap_ns.fetch_max(gap, Ordering::Relaxed);
            self.max_gap_ns.fetch_max(gap, Ordering::Relaxed);
        }
    }

    /// Marks the start of a callback at `started` and returns the gap since
    /// the previous callback start, across stream restarts (realtime-safe:
    /// one relaxed swap).
    pub fn mark_callback_start(&self, started: Instant) -> Option<Duration> {
        let now = nanos_since_epoch(started);
        let previous = self.last_callback_start_ns.swap(now, Ordering::Relaxed);
        (previous != 0).then(|| Duration::from_nanos(now.saturating_sub(previous)))
    }

    /// The window maxima since the previous call, and starts a new window.
    /// Meant for one reader (the stats log).
    pub fn take_timing(&self) -> CallbackTiming {
        self.take_timing_at(Instant::now())
    }

    /// [`StreamCounters::take_timing`] at `now`. The gap also covers the
    /// time since the last callback started, so a stream that has stopped
    /// calling back shows up while it is dead, not only once (if ever) the
    /// next callback arrives.
    pub fn take_timing_at(&self, now: Instant) -> CallbackTiming {
        let mut max_gap = self.window_max_gap_ns.swap(0, Ordering::Relaxed);
        let last = self.last_callback_start_ns.load(Ordering::Relaxed);
        if last != 0 {
            let silent = nanos_since_epoch(now).saturating_sub(last);
            max_gap = max_gap.max(silent);
            self.max_gap_ns.fetch_max(silent, Ordering::Relaxed);
        }
        CallbackTiming {
            max_render: Duration::from_nanos(self.window_max_render_ns.swap(0, Ordering::Relaxed)),
            max_gap: Duration::from_nanos(max_gap),
        }
    }

    /// The maxima since creation.
    pub fn timing(&self) -> CallbackTiming {
        CallbackTiming {
            max_render: Duration::from_nanos(self.max_render_ns.load(Ordering::Relaxed)),
            max_gap: Duration::from_nanos(self.max_gap_ns.load(Ordering::Relaxed)),
        }
    }

    /// The last reported device output latency, if the backend reports one.
    pub fn output_latency(&self) -> Option<Duration> {
        match self.output_latency_ns.load(Ordering::Relaxed) {
            0 => None,
            ns => Some(Duration::from_nanos(ns)),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamCountersSnapshot {
    pub callbacks: u64,
    pub frames_played: u64,
    pub underrun_frames: u64,
    pub errors: u64,
    pub xruns: u64,
}

#[derive(Debug)]
pub enum AudioError {
    NoDevice,
    Unsupported(String),
    Backend(String),
}

impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AudioError::NoDevice => write!(f, "no audio device"),
            AudioError::Unsupported(s) => write!(f, "unsupported: {s}"),
            AudioError::Backend(s) => write!(f, "audio backend: {s}"),
        }
    }
}

impl std::error::Error for AudioError {}

/// What a sink plays: interleaved stereo `f32` frames at the device rate,
/// produced inside the device callback (see the module docs).
pub trait RenderSource: Send {
    /// A stream at `config` is about to start (called by the sink on its
    /// control thread, before the first `render` of every stream). Not
    /// realtime; resets per-stream state such as resampler phase.
    fn prepare(&mut self, config: &DeviceConfig);

    /// Fills `out` (interleaved stereo, `out.len() / 2` frames) and returns
    /// the frames it supplied from the front of `out`; the sink silences the
    /// rest and counts them in [`StreamCounters::underrun_frames`].
    ///
    /// Realtime: no allocation, no syscalls, no blocking beyond short
    /// documented critical sections.
    fn render(&mut self, out: &mut [f32]) -> usize;
}

/// A ring filled by another thread: whole stereo frames, as many as are
/// buffered.
impl RenderSource for SpscConsumer {
    fn prepare(&mut self, _config: &DeviceConfig) {}

    fn render(&mut self, out: &mut [f32]) -> usize {
        // Read whole stereo frames only, so a half-written frame never
        // shifts left and right.
        let frames = (self.available_to_read() / 2).min(out.len() / 2);
        self.read(&mut out[..frames * 2]) / 2
    }
}

/// The driver's phone-microphone devices ("iPhone Mic (Mac Audio Bridge)",
/// "Mac Audio Bridge Mic Feed"). A sender must never capture them: they
/// carry the phone's own microphone, so capturing would send it back to
/// the phone, and having the mic open asks the phone for its mic.
pub fn is_bridge_mic_device(name: &str) -> bool {
    is_bridge_virtual_device(name) && name.contains("Mic")
}

/// Why a sender must not capture `name` (`default`: it is the system's
/// default input, not a pick), or `None` when it may.
pub fn capture_refusal(name: &str, default: bool) -> Option<String> {
    if !is_bridge_mic_device(name) {
        return None;
    }
    let what = if default { format!("The default input is \"{name}\"") } else { format!("\"{name}\"") };
    Some(format!("{what}: it carries the phone's own microphone and would send it back to the phone; pick another device to send"))
}

/// Appended to the name of a device that is both an input and an output
/// when it is picked as an output: [`CpalSource::named`] then captures what
/// plays there (a loopback) instead of its microphone side.
pub const OUTPUT_PICK_SUFFIX: &str = " (output)";

/// The capture pick for this device's output side (see [`OUTPUT_PICK_SUFFIX`]).
pub fn output_pick(name: &str) -> String {
    format!("{name}{OUTPUT_PICK_SUFFIX}")
}

/// The device an output pick names, or `None` for a plain name.
pub fn output_pick_device(pick: &str) -> Option<&str> {
    pick.strip_suffix(OUTPUT_PICK_SUFFIX)
}

/// Device names that belong to Mac Audio Bridge's own virtual audio driver
/// ("iPhone (Mac Audio Bridge)", "iPhone Mic (Mac Audio Bridge)",
/// "Mac Audio Bridge Mic Feed"). Whatever is played to them goes back into
/// the bridge, so a receiver must never play there: on the Mac that streams,
/// it would loop the stream into itself and nothing would be heard. (The
/// cpal sink also matches the driver's UID prefix.)
pub fn is_bridge_virtual_device(name: &str) -> bool {
    name.contains("Mac Audio Bridge")
}

/// An output device.
pub trait AudioSink {
    /// Format of the device `start` will open (the current default when no
    /// device was named).
    fn config(&self) -> Result<DeviceConfig, AudioError>;
    /// Starts playback from `source` and returns the format actually opened.
    ///
    /// Calls `source.prepare` with that format, then renders from it in the
    /// device callback: stereo is mapped to the device channels, frames the
    /// source does not supply are silence counted in
    /// [`StreamCounters::underrun_frames`], fatal backend errors are counted
    /// in [`StreamCounters::errors`]. A failed start keeps the source, so
    /// [`AudioSink::stop`] can still hand it back.
    fn start(&mut self, source: Box<dyn RenderSource>, counters: Arc<StreamCounters>)
        -> Result<DeviceConfig, AudioError>;
    /// Stops playback and gives the source back so a restart can reuse it.
    fn stop(&mut self) -> Option<Box<dyn RenderSource>>;
}

/// An input device (used by the sender in M3): its callback writes
/// interleaved stereo `f32` frames at the device rate into a ring that the
/// encoder thread drains.
pub trait AudioSource {
    fn config(&self) -> Result<DeviceConfig, AudioError>;
    fn start(&mut self, ring: SpscProducer, counters: Arc<StreamCounters>) -> Result<DeviceConfig, AudioError>;
    fn stop(&mut self) -> Option<SpscProducer>;
}
