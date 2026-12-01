//! Fakes shared by the pipeline tests: a virtual clock and output devices
//! that follow the `AudioSink` contract (stereo ring, counters, ring custody).
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use audio_io::render::render_stereo;
use audio_io::{AudioError, AudioSink, Clock, DeviceConfig, SpscConsumer, StreamCounters};

/// A clock the test advances by hand.
#[derive(Default)]
pub struct ManualClock(AtomicU64);

impl ManualClock {
    pub fn set(&self, seconds: f64) {
        self.0.store(seconds.to_bits(), Ordering::Relaxed);
    }
}

impl Clock for ManualClock {
    fn now(&self) -> f64 {
        f64::from_bits(self.0.load(Ordering::Relaxed))
    }
}

/// State of a [`FakeSink`], shared with the test that plays the device.
pub struct FakeDeviceState {
    pub name: String,
    pub rate: u32,
    pub ring: Option<SpscConsumer>,
    pub counters: Option<Arc<StreamCounters>>,
    pub starts: usize,
    pub stops: usize,
    /// The next this many `start`s fail (and park the ring, like `CpalSink`).
    pub fail_starts: usize,
    parked: Option<SpscConsumer>,
    /// Rendered device output (interleaved stereo) when `capture` is set.
    pub output: Vec<f32>,
    pub capture: bool,
    scratch: Vec<f32>,
    buffer: Vec<f32>,
}

/// A device driven by the test: `render` is one device callback.
#[derive(Clone)]
pub struct FakeDevice(pub Arc<Mutex<FakeDeviceState>>);

impl FakeDevice {
    pub fn new(name: &str, rate: u32) -> Self {
        Self(Arc::new(Mutex::new(FakeDeviceState {
            name: name.to_owned(),
            rate,
            ring: None,
            counters: None,
            starts: 0,
            stops: 0,
            fail_starts: 0,
            parked: None,
            output: Vec::new(),
            capture: false,
            scratch: vec![0.0; 8192],
            buffer: Vec::new(),
        })))
    }

    pub fn state(&self) -> std::sync::MutexGuard<'_, FakeDeviceState> {
        self.0.lock().unwrap()
    }

    pub fn sink(&self) -> FakeSink {
        FakeSink(self.clone())
    }

    /// One device callback of `frames` stereo frames; false when stopped.
    pub fn render(&self, frames: usize) -> bool {
        let mut guard = self.state();
        let state = &mut *guard;
        let (Some(ring), Some(counters)) = (state.ring.as_mut(), state.counters.as_ref()) else {
            return false;
        };
        state.buffer.resize(frames * 2, 0.0);
        render_stereo(&mut state.buffer, 2, ring, &mut state.scratch, counters, |x| x);
        if state.capture {
            state.output.extend_from_slice(&state.buffer);
        }
        true
    }
}

/// The `AudioSink` side of a [`FakeDevice`].
pub struct FakeSink(pub FakeDevice);

impl AudioSink for FakeSink {
    fn config(&self) -> Result<DeviceConfig, AudioError> {
        let state = self.0.state();
        Ok(DeviceConfig { name: state.name.clone(), sample_rate: state.rate, channels: 2 })
    }

    fn start(&mut self, ring: SpscConsumer, counters: Arc<StreamCounters>) -> Result<DeviceConfig, AudioError> {
        let mut state = self.0.state();
        if state.ring.is_some() {
            return Err(AudioError::Backend("already started".into()));
        }
        if state.fail_starts > 0 {
            state.fail_starts -= 1;
            state.parked = Some(ring);
            return Err(AudioError::NoDevice);
        }
        state.starts += 1;
        state.ring = Some(ring);
        state.counters = Some(counters);
        Ok(DeviceConfig { name: state.name.clone(), sample_rate: state.rate, channels: 2 })
    }

    fn stop(&mut self) -> Option<SpscConsumer> {
        let mut state = self.0.state();
        state.counters = None;
        if let Some(ring) = state.ring.take() {
            state.stops += 1;
            return Some(ring);
        }
        state.parked.take()
    }
}

/// Peak and energy a [`ThreadedSink`] saw.
#[derive(Default)]
pub struct Meter {
    pub peak_bits: AtomicU64,
    pub frames: AtomicU64,
    pub loud_frames: AtomicU64,
}

impl Meter {
    pub fn peak(&self) -> f64 {
        f64::from_bits(self.peak_bits.load(Ordering::Relaxed))
    }
}

/// A device on its own thread: one `callback_frames` callback per
/// callback period of wall time, like a real backend.
pub struct ThreadedSink {
    rate: u32,
    callback_frames: usize,
    meter: Arc<Meter>,
    running: Option<(Arc<AtomicBool>, JoinHandle<SpscConsumer>)>,
}

impl ThreadedSink {
    pub fn new(rate: u32, callback_frames: usize, meter: Arc<Meter>) -> Self {
        Self { rate, callback_frames, meter, running: None }
    }
}

impl AudioSink for ThreadedSink {
    fn config(&self) -> Result<DeviceConfig, AudioError> {
        Ok(DeviceConfig { name: "threaded fake".into(), sample_rate: self.rate, channels: 2 })
    }

    fn start(&mut self, mut ring: SpscConsumer, counters: Arc<StreamCounters>) -> Result<DeviceConfig, AudioError> {
        let stop = Arc::new(AtomicBool::new(false));
        let (flag, meter, frames) = (Arc::clone(&stop), Arc::clone(&self.meter), self.callback_frames);
        let period = Duration::from_secs_f64(frames as f64 / f64::from(self.rate));
        let thread = std::thread::spawn(move || {
            let mut out = vec![0.0f32; frames * 2];
            let mut scratch = vec![0.0f32; frames * 2];
            let mut next = Instant::now();
            while !flag.load(Ordering::Relaxed) {
                render_stereo(&mut out, 2, &mut ring, &mut scratch, &counters, |x| x);
                let mut peak = meter.peak();
                for pair in out.chunks_exact(2) {
                    let level = f64::from(pair[0].abs().max(pair[1].abs()));
                    peak = peak.max(level);
                    if level > 0.05 {
                        meter.loud_frames.fetch_add(1, Ordering::Relaxed);
                    }
                }
                meter.peak_bits.store(peak.to_bits(), Ordering::Relaxed);
                meter.frames.fetch_add(frames as u64, Ordering::Relaxed);
                next += period;
                if let Some(wait) = next.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
            ring
        });
        self.running = Some((stop, thread));
        self.config()
    }

    fn stop(&mut self) -> Option<SpscConsumer> {
        let (stop, thread) = self.running.take()?;
        stop.store(true, Ordering::Relaxed);
        thread.join().ok()
    }
}
