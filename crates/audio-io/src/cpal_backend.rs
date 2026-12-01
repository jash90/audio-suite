//! cpal backend (feature `cpal`).

use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

use crate::render::{render_stereo, SCRATCH_FRAMES};
use crate::{AudioError, AudioSink, AudioSource, DeviceConfig, SpscConsumer, SpscProducer, StreamCounters};

fn backend(e: cpal::Error) -> AudioError {
    match e.kind() {
        cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::HostUnavailable => AudioError::NoDevice,
        cpal::ErrorKind::UnsupportedConfig | cpal::ErrorKind::UnsupportedOperation => {
            AudioError::Unsupported(e.to_string())
        }
        _ => AudioError::Backend(e.to_string()),
    }
}

fn device_name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_string())
}

/// Names of all output devices of the default host.
pub fn output_device_names() -> Result<Vec<String>, AudioError> {
    let host = cpal::default_host();
    Ok(host.output_devices().map_err(backend)?.filter_map(|d| device_name(&d)).collect())
}

/// Name of the current default output device. The engine polls this to
/// notice a default-device change (the name is the identity it can compare).
pub fn default_output_device_name() -> Option<String> {
    cpal::default_host().default_output_device().as_ref().and_then(device_name)
}

fn find_output(name: Option<&str>) -> Result<cpal::Device, AudioError> {
    let host = cpal::default_host();
    match name {
        None => host.default_output_device().ok_or(AudioError::NoDevice),
        Some(wanted) => host
            .output_devices()
            .map_err(backend)?
            .find(|d| device_name(d).as_deref() == Some(wanted))
            .ok_or(AudioError::NoDevice),
    }
}

/// Error callback: fatal errors go to `errors`, xruns to `xruns`. A
/// `DeviceChanged` means the backend already rerouted a default-device
/// stream, which keeps running, so it is not counted as fatal.
fn make_error_callback(counters: Arc<StreamCounters>) -> impl FnMut(cpal::Error) + Send + 'static {
    move |e: cpal::Error| match e.kind() {
        cpal::ErrorKind::Xrun => {
            counters.xruns.fetch_add(1, Ordering::Relaxed);
        }
        cpal::ErrorKind::DeviceChanged => {}
        _ => {
            counters.errors.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Owns the ring inside the realtime callback and hands it back when cpal
/// drops the callback (on stream teardown, not on the realtime thread).
struct RingSlot {
    ring: Option<SpscConsumer>,
    give_back: mpsc::Sender<SpscConsumer>,
}

impl Drop for RingSlot {
    fn drop(&mut self) {
        if let Some(ring) = self.ring.take() {
            let _ = self.give_back.send(ring);
        }
    }
}

/// Output device through cpal. Opens the default output device, or the
/// device whose name equals the given one.
pub struct CpalSink {
    device_name: Option<String>,
    stream: Option<cpal::Stream>,
    ring_back: Option<mpsc::Receiver<SpscConsumer>>,
    /// Ring kept when `start` failed before a stream owned it.
    parked: Option<SpscConsumer>,
}

impl CpalSink {
    /// Sink for the default output device (resolved at `config`/`start`).
    pub fn default_output() -> Self {
        Self { device_name: None, stream: None, ring_back: None, parked: None }
    }

    /// Sink for the output device named `name` (see [`output_device_names`]).
    pub fn named(name: impl Into<String>) -> Self {
        Self { device_name: Some(name.into()), stream: None, ring_back: None, parked: None }
    }

    /// Whether a stream is open.
    pub fn is_running(&self) -> bool {
        self.stream.is_some()
    }

    fn build<T>(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        ring: SpscConsumer,
        counters: Arc<StreamCounters>,
        give_back: mpsc::Sender<SpscConsumer>,
    ) -> Result<cpal::Stream, cpal::Error>
    where
        T: SizedSample + FromSample<f32>,
    {
        let channels = config.channels as usize;
        let mut slot = RingSlot { ring: Some(ring), give_back };
        let mut scratch = vec![0.0f32; SCRATCH_FRAMES * 2];
        let cb_counters = counters.clone();
        device.build_output_stream::<T, _, _>(
            config,
            move |out: &mut [T], _info: &cpal::OutputCallbackInfo| {
                if let Some(ring) = slot.ring.as_mut() {
                    render_stereo(out, channels, ring, &mut scratch, &cb_counters, T::from_sample_);
                }
            },
            make_error_callback(counters),
            None,
        )
    }
}

impl AudioSink for CpalSink {
    fn config(&self) -> Result<DeviceConfig, AudioError> {
        let device = find_output(self.device_name.as_deref())?;
        let supported = device.default_output_config().map_err(backend)?;
        Ok(DeviceConfig {
            name: device_name(&device).unwrap_or_default(),
            sample_rate: supported.sample_rate(),
            channels: supported.channels(),
        })
    }

    fn start(&mut self, ring: SpscConsumer, counters: Arc<StreamCounters>) -> Result<DeviceConfig, AudioError> {
        if self.stream.is_some() {
            return Err(AudioError::Backend("sink already started".into()));
        }
        // Every early failure parks the ring so `stop` can hand it back.
        let opened = find_output(self.device_name.as_deref())
            .and_then(|d| d.default_output_config().map_err(backend).map(|c| (d, c)));
        let (device, supported) = match opened {
            Ok(v) => v,
            Err(e) => {
                self.parked = Some(ring);
                return Err(e);
            }
        };
        let format = supported.sample_format();
        let config = supported.config();
        let info = DeviceConfig {
            name: device_name(&device).unwrap_or_default(),
            sample_rate: config.sample_rate,
            channels: config.channels,
        };
        let (tx, rx) = mpsc::channel();
        let built = match format {
            SampleFormat::F32 => Self::build::<f32>(&device, config, ring, counters, tx),
            SampleFormat::F64 => Self::build::<f64>(&device, config, ring, counters, tx),
            SampleFormat::I16 => Self::build::<i16>(&device, config, ring, counters, tx),
            SampleFormat::I32 => Self::build::<i32>(&device, config, ring, counters, tx),
            SampleFormat::U16 => Self::build::<u16>(&device, config, ring, counters, tx),
            SampleFormat::I8 => Self::build::<i8>(&device, config, ring, counters, tx),
            SampleFormat::U8 => Self::build::<u8>(&device, config, ring, counters, tx),
            other => {
                self.parked = Some(ring);
                return Err(AudioError::Unsupported(format!("sample format {other:?}")));
            }
        };
        // On a build error cpal drops the callback, which returns the ring
        // through `rx`; keep it so `stop` can still hand it back.
        self.ring_back = Some(rx);
        let stream = built.map_err(backend)?;
        stream.play().map_err(backend)?;
        self.stream = Some(stream);
        Ok(info)
    }

    fn stop(&mut self) -> Option<SpscConsumer> {
        drop(self.stream.take());
        if let Some(ring) = self.parked.take() {
            return Some(ring);
        }
        let rx = self.ring_back.take()?;
        // Dropping the stream drops the callback, which sends the ring back.
        rx.recv_timeout(Duration::from_secs(2)).ok()
    }
}

impl Drop for CpalSink {
    fn drop(&mut self) {
        drop(self.stream.take());
    }
}

/// Input device through cpal.
///
/// TODO(M3): capture is not implemented yet. `config` reports the default
/// input device; `start` returns [`AudioError::Unsupported`].
pub struct CpalSource {
    device_name: Option<String>,
}

impl CpalSource {
    pub fn default_input() -> Self {
        Self { device_name: None }
    }

    pub fn named(name: impl Into<String>) -> Self {
        Self { device_name: Some(name.into()) }
    }
}

impl AudioSource for CpalSource {
    fn config(&self) -> Result<DeviceConfig, AudioError> {
        let host = cpal::default_host();
        let device = match self.device_name.as_deref() {
            None => host.default_input_device().ok_or(AudioError::NoDevice)?,
            Some(wanted) => host
                .input_devices()
                .map_err(backend)?
                .find(|d| device_name(d).as_deref() == Some(wanted))
                .ok_or(AudioError::NoDevice)?,
        };
        let supported = device.default_input_config().map_err(backend)?;
        Ok(DeviceConfig {
            name: device_name(&device).unwrap_or_default(),
            sample_rate: supported.sample_rate(),
            channels: supported.channels(),
        })
    }

    fn start(&mut self, _ring: SpscProducer, _counters: Arc<StreamCounters>) -> Result<DeviceConfig, AudioError> {
        Err(AudioError::Unsupported("cpal capture lands in M3".into()))
    }

    fn stop(&mut self) -> Option<SpscProducer> {
        None
    }
}
