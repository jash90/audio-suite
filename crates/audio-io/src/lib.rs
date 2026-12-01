//! Audio device boundary of the suite.
//!
//! - [`AudioSink`]: an output device. Its realtime callback reads interleaved
//!   stereo `f32` samples from an [`SpscConsumer`] and never allocates or locks.
//! - [`AudioSource`]: an input device that writes into an [`SpscProducer`] (M3).
//! - [`Clock`]: monotonic seconds, injected so pipelines can run on a virtual clock.
//!
//! Backends live behind features (`cpal`), so the traits compile on every target.
//!
//! # Ring format contract
//!
//! The ring between the engine and a sink always carries interleaved
//! **stereo** `f32` frames (`L R L R ...`) at the **device sample rate**
//! reported by [`AudioSink::config`]. The sink maps stereo to the device's
//! channel count (see [`render`]), so producers never depend on the device
//! layout. A producer should write whole frames (an even number of samples).

pub mod render;

#[cfg(feature = "cpal")]
mod cpal_backend;
#[cfg(feature = "cpal")]
pub use cpal_backend::{default_output_device_name, output_device_names, CpalSink, CpalSource};

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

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
    /// Frames the ring could not supply; the callback wrote silence instead.
    pub underrun_frames: AtomicU64,
    /// Fatal backend errors (device lost, stream invalidated, host gone).
    /// Any increase means the stream is dead and must be rebuilt.
    pub errors: AtomicU64,
    /// Non-fatal glitches the backend reported (xruns). The stream keeps running.
    pub xruns: AtomicU64,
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

/// An output device.
pub trait AudioSink {
    /// Format of the device `start` will open (the current default when no
    /// device was named).
    fn config(&self) -> Result<DeviceConfig, AudioError>;
    /// Starts playback and returns the format actually opened.
    ///
    /// The callback reads interleaved **stereo** `f32` frames at the device
    /// sample rate from `ring` (whatever `channels` the device has), maps them
    /// to the device channels, writes silence for missing frames and counts
    /// them in [`StreamCounters::underrun_frames`]. Fatal backend errors are
    /// counted in [`StreamCounters::errors`].
    fn start(&mut self, ring: SpscConsumer, counters: Arc<StreamCounters>) -> Result<DeviceConfig, AudioError>;
    /// Stops playback and gives the ring back so a restart can reuse it.
    fn stop(&mut self) -> Option<SpscConsumer>;
}

/// An input device (used by the sender in M3). Same stereo ring contract as
/// [`AudioSink`], in the other direction.
pub trait AudioSource {
    fn config(&self) -> Result<DeviceConfig, AudioError>;
    fn start(&mut self, ring: SpscProducer, counters: Arc<StreamCounters>) -> Result<DeviceConfig, AudioError>;
    fn stop(&mut self) -> Option<SpscProducer>;
}
