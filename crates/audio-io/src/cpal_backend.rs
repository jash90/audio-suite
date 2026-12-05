//! cpal backend (feature `cpal`).

use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

use crate::render::{render_stereo, SCRATCH_FRAMES};
use crate::{
    is_bridge_virtual_device, AudioError, AudioSink, AudioSource, DeviceConfig, RenderSource, SpscProducer,
    StreamCounters,
};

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
/// notice a default-device change (the name is the identity it can compare),
/// so it must be the name a default-following sink reports once it opened
/// the device: that of the enumerated twin [`find_output`] pins. On ALSA the
/// two differ ("Default Audio Device" for the default handle, "Default ALSA
/// Output (currently PipeWire Media Server)" for the enumerated `default`
/// PCM), and comparing the handle's name made the supervisor restart the
/// sink on every poll. Enumerating costs ~8 ms on ALSA (70 PCMs) and runs
/// on the poll thread, once per poll.
pub fn default_output_device_name() -> Option<String> {
    let host = cpal::default_host();
    let default = host.default_output_device()?;
    let twin = host.output_devices().ok().and_then(|mut outputs| outputs.find(|d| *d == default));
    device_name(twin.as_ref().unwrap_or(&default))
}

/// The output a default-following sink opens while the system default is a
/// bridge virtual device and it has no previous output to keep.
pub fn fallback_output_device_name() -> Option<String> {
    let outputs: Vec<cpal::Device> = cpal::default_host().output_devices().ok()?.collect();
    fallback_output(&outputs).as_ref().and_then(device_name)
}

/// Which output a [`CpalSink`] opens.
enum Target {
    /// The system default output, unless it is a bridge virtual device.
    Default,
    /// The output with this name.
    Named(String),
}

/// The output device to open, always as a device pinned by its id: cpal's
/// own default-output stream (`host.default_output_device()`) follows the
/// system default by itself, which would reroute the stream into
/// "iPhone (Mac Audio Bridge)" the moment the Mac starts streaming, and at
/// a sample rate the source was not prepared for. Default changes are
/// followed by the engine's supervisor instead (a restart).
///
/// When the default is a bridge virtual device ([`is_bridge_virtual_device`]),
/// the sink keeps playing to `previous` (the output it last opened) if it is
/// still there, else to the most likely real speakers among the other
/// outputs ([`fallback_rank`]).
fn find_output(target: &Target, previous: Option<&str>) -> Result<cpal::Device, AudioError> {
    let host = cpal::default_host();
    let outputs: Vec<cpal::Device> = host.output_devices().map_err(backend)?.collect();
    let named = |wanted: &str| outputs.iter().find(|d| device_name(d).as_deref() == Some(wanted)).cloned();
    match target {
        Target::Named(wanted) => {
            let device = named(wanted).ok_or(AudioError::NoDevice)?;
            if is_bridge_device(&device) {
                return Err(AudioError::Unsupported(format!(
                    "\"{wanted}\" is Mac Audio Bridge's own virtual device: audio played there goes back \
                     into the bridge (a loop with no sound)"
                )));
            }
            Ok(device)
        }
        Target::Default => {
            let default = host.default_output_device().ok_or(AudioError::NoDevice)?;
            let default_name = device_name(&default).unwrap_or_default();
            if !is_bridge_device(&default) {
                // The enumerated twin of the default is pinned to its id;
                // the default handle itself (a self-rerouting stream) only
                // if the enumeration somehow lacks it.
                let pinned = outputs.iter().find(|d| **d == default).cloned().or_else(|| named(&default_name));
                return Ok(pinned.unwrap_or(default));
            }
            previous
                .filter(|name| !is_bridge_virtual_device(name))
                .and_then(named)
                .filter(|d| !is_bridge_device(d))
                .or_else(|| fallback_output(&outputs))
                .ok_or_else(|| {
                    AudioError::Unsupported(format!(
                        "the default output is \"{default_name}\" (Mac Audio Bridge's virtual device) and there \
                         is no other output to play to"
                    ))
                })
        }
    }
}

/// The backend's persistent device id (the CoreAudio UID on macOS, e.g.
/// "BuiltInSpeakerDevice").
fn device_uid(device: &cpal::Device) -> Option<String> {
    device.id().ok().map(|id| id.id().to_owned())
}

/// UID prefix of the Mac Audio Bridge driver's devices (`Driver.cpp`,
/// `MicDevices.hpp`: `.Device`, `.Mic`, `.MicFeed`).
const BRIDGE_UID_PREFIX: &str = "dev.jash90.MacAudioBridge.";

/// Whether `device` belongs to the Mac Audio Bridge driver, by name or UID.
fn is_bridge_device(device: &cpal::Device) -> bool {
    device_name(device).is_some_and(|n| is_bridge_virtual_device(&n))
        || device_uid(device).is_some_and(|uid| uid.starts_with(BRIDGE_UID_PREFIX))
}

/// Preference among fallback outputs (cpal reports no interface type on
/// macOS, so this goes by CoreAudio UID): built-in speakers or headphones
/// first, then USB and Bluetooth (UID a MAC address), then anything else
/// (displays, virtual and aggregate devices).
fn fallback_rank(device: &cpal::Device) -> u8 {
    let uid = device_uid(device).unwrap_or_default();
    let bluetooth = uid.len() >= 17 && uid.as_bytes()[2] == b'-' && uid.as_bytes()[5] == b'-';
    if uid.starts_with("BuiltIn") {
        0
    } else if uid.starts_with("AppleUSBAudioEngine") || bluetooth {
        1
    } else {
        2
    }
}

/// The output to play to while the default is a bridge device.
fn fallback_output(outputs: &[cpal::Device]) -> Option<cpal::Device> {
    outputs.iter().filter(|d| !is_bridge_device(d)).min_by_key(|d| fallback_rank(d)).cloned()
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

/// Owns the source inside the realtime callback and hands it back when cpal
/// drops the callback (on stream teardown, not on the realtime thread).
struct SourceSlot {
    source: Option<Box<dyn RenderSource>>,
    give_back: mpsc::Sender<Box<dyn RenderSource>>,
}

impl Drop for SourceSlot {
    fn drop(&mut self) {
        if let Some(source) = self.source.take() {
            let _ = self.give_back.send(source);
        }
    }
}

/// Device buffer the sink asks for by default: 5 ms, what the iOS receiver
/// asks of `AVAudioSession` (`setPreferredIOBufferDuration(0.005)`).
pub const PREFERRED_BUFFER: Duration = Duration::from_millis(5);

/// Output device through cpal. Opens the default output device (never a
/// bridge virtual device, see [`find_output`]), or the device whose name
/// equals the given one, with a device buffer near [`PREFERRED_BUFFER`].
pub struct CpalSink {
    target: Target,
    preferred_buffer: Option<Duration>,
    stream: Option<cpal::Stream>,
    source_back: Option<mpsc::Receiver<Box<dyn RenderSource>>>,
    /// Source kept when `start` failed before a stream owned it.
    parked: Option<Box<dyn RenderSource>>,
    /// Name of the output last opened (the fallback while the default is a
    /// bridge virtual device).
    last_opened: Option<String>,
}

impl CpalSink {
    fn with_target(target: Target) -> Self {
        Self {
            target,
            preferred_buffer: Some(PREFERRED_BUFFER),
            stream: None,
            source_back: None,
            parked: None,
            last_opened: None,
        }
    }

    /// Sink for the default output device (resolved at `config`/`start`).
    pub fn default_output() -> Self {
        Self::with_target(Target::Default)
    }

    /// Sink for the output device named `name` (see [`output_device_names`]).
    pub fn named(name: impl Into<String>) -> Self {
        Self::with_target(Target::Named(name.into()))
    }

    /// The device buffer to ask for (`None`: the backend's default). The
    /// request is clamped to the device's range; a device that refuses it
    /// is opened with its default buffer.
    pub fn with_preferred_buffer(mut self, buffer: Option<Duration>) -> Self {
        self.preferred_buffer = buffer;
        self
    }

    /// Whether a stream is open.
    pub fn is_running(&self) -> bool {
        self.stream.is_some()
    }

    fn resolve(&self) -> Result<(cpal::Device, cpal::SupportedStreamConfig), AudioError> {
        let device = find_output(&self.target, self.last_opened.as_deref())?;
        let supported = device.default_output_config().map_err(backend)?;
        Ok((device, supported))
    }

    /// The fixed buffer (frames) to request for `supported`, if any.
    fn fixed_buffer(&self, supported: &cpal::SupportedStreamConfig) -> Option<u32> {
        let wanted = self.preferred_buffer?;
        let frames = (wanted.as_secs_f64() * f64::from(supported.sample_rate())).ceil() as u32;
        match *supported.buffer_size() {
            cpal::SupportedBufferSize::Range { min, max } if min <= max => Some(frames.clamp(min, max)),
            _ => None,
        }
    }

    fn build<T>(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        source: Box<dyn RenderSource>,
        counters: Arc<StreamCounters>,
        give_back: mpsc::Sender<Box<dyn RenderSource>>,
    ) -> Result<cpal::Stream, cpal::Error>
    where
        T: SizedSample + FromSample<f32>,
    {
        let channels = config.channels as usize;
        let mut slot = SourceSlot { source: Some(source), give_back };
        let mut scratch = vec![0.0f32; SCRATCH_FRAMES * 2];
        let cb_counters = counters.clone();
        device.build_output_stream::<T, _, _>(
            config,
            move |out: &mut [T], info: &cpal::OutputCallbackInfo| {
                // `Instant::now` reads the monotonic clock without a syscall
                // on macOS, Linux (vDSO) and Windows (QPC).
                let started = Instant::now();
                let gap = cb_counters.mark_callback_start(started);
                if let Some(source) = slot.source.as_mut() {
                    render_stereo(out, channels, source.as_mut(), &mut scratch, &cb_counters, T::from_sample_);
                }
                let timestamp = info.timestamp();
                if let Some(latency) = timestamp.playback.checked_duration_since(timestamp.callback) {
                    cb_counters.output_latency_ns.store(latency.as_nanos() as u64, Ordering::Relaxed);
                }
                cb_counters.record_timing(started.elapsed(), gap);
            },
            make_error_callback(counters),
            None,
        )
    }

    fn build_any(
        device: &cpal::Device,
        format: SampleFormat,
        config: cpal::StreamConfig,
        source: Box<dyn RenderSource>,
        counters: Arc<StreamCounters>,
        give_back: mpsc::Sender<Box<dyn RenderSource>>,
    ) -> Result<cpal::Stream, AudioError> {
        let built = match format {
            SampleFormat::F32 => Self::build::<f32>(device, config, source, counters, give_back),
            SampleFormat::F64 => Self::build::<f64>(device, config, source, counters, give_back),
            SampleFormat::I16 => Self::build::<i16>(device, config, source, counters, give_back),
            SampleFormat::I32 => Self::build::<i32>(device, config, source, counters, give_back),
            SampleFormat::U16 => Self::build::<u16>(device, config, source, counters, give_back),
            SampleFormat::I8 => Self::build::<i8>(device, config, source, counters, give_back),
            SampleFormat::U8 => Self::build::<u8>(device, config, source, counters, give_back),
            other => {
                // Hand the source back through the channel like a failed build.
                drop(SourceSlot { source: Some(source), give_back });
                return Err(AudioError::Unsupported(format!("sample format {other:?}")));
            }
        };
        built.map_err(backend)
    }
}

impl AudioSink for CpalSink {
    fn config(&self) -> Result<DeviceConfig, AudioError> {
        let (device, supported) = self.resolve()?;
        Ok(DeviceConfig {
            name: device_name(&device).unwrap_or_default(),
            sample_rate: supported.sample_rate(),
            channels: supported.channels(),
        })
    }

    fn start(
        &mut self,
        mut source: Box<dyn RenderSource>,
        counters: Arc<StreamCounters>,
    ) -> Result<DeviceConfig, AudioError> {
        if self.stream.is_some() {
            self.parked = Some(source);
            return Err(AudioError::Backend("sink already started".into()));
        }
        // Every early failure parks the source so `stop` can hand it back.
        let (device, supported) = match self.resolve() {
            Ok(v) => v,
            Err(e) => {
                self.parked = Some(source);
                return Err(e);
            }
        };
        let format = supported.sample_format();
        let mut config = supported.config();
        let info = DeviceConfig {
            name: device_name(&device).unwrap_or_default(),
            sample_rate: config.sample_rate,
            channels: config.channels,
        };
        source.prepare(&info);
        let (tx, rx) = mpsc::channel();
        let fixed = self.fixed_buffer(&supported);
        if let Some(frames) = fixed {
            config.buffer_size = cpal::BufferSize::Fixed(frames);
        }
        let mut built = Self::build_any(&device, format, config, source, Arc::clone(&counters), tx.clone());
        if built.is_err() && fixed.is_some() {
            // The device refused the buffer size: cpal dropped the callback,
            // which sent the source back. Retry with the device default.
            if let Ok(source) = rx.recv_timeout(Duration::from_millis(500)) {
                config.buffer_size = cpal::BufferSize::Default;
                built = Self::build_any(&device, format, config, source, Arc::clone(&counters), tx.clone());
            }
        }
        // On a build error cpal drops the callback, which returns the source
        // through `rx`; keep it so `stop` can still hand it back.
        self.source_back = Some(rx);
        let stream = built?;
        stream.play().map_err(backend)?;
        self.stream = Some(stream);
        self.last_opened = Some(info.name.clone());
        Ok(info)
    }

    fn stop(&mut self) -> Option<Box<dyn RenderSource>> {
        drop(self.stream.take());
        if let Some(source) = self.parked.take() {
            return Some(source);
        }
        let rx = self.source_back.take()?;
        // Dropping the stream drops the callback, which sends the source back.
        rx.recv_timeout(Duration::from_secs(2)).ok()
    }
}

impl Drop for CpalSink {
    fn drop(&mut self) {
        drop(self.stream.take());
    }
}

/// Names of all input devices of the default host.
pub fn input_device_names() -> Result<Vec<String>, AudioError> {
    let host = cpal::default_host();
    Ok(host.input_devices().map_err(backend)?.filter_map(|d| device_name(&d)).collect())
}

/// Name of the default input device.
pub fn default_input_device_name() -> Option<String> {
    cpal::default_host().default_input_device().as_ref().and_then(device_name)
}

/// The capture device a [`CpalSource`] opens and how.
struct InputChoice {
    device: cpal::Device,
    supported: cpal::SupportedStreamConfig,
    /// An output device captured through cpal's loopback: on macOS 14.6+ a
    /// Core Audio process tap of everything that plays to that device, on
    /// Windows WASAPI loopback.
    loopback: bool,
}

/// The default input, or the input with this name, or else the output with
/// this name captured as a loopback (also for an output pick of a two-way
/// device, see [`crate::output_pick`]).
fn find_input(name: Option<&str>) -> Result<InputChoice, AudioError> {
    let host = cpal::default_host();
    let Some(wanted) = name else {
        let device = host.default_input_device().ok_or(AudioError::NoDevice)?;
        let supported = device.default_input_config().map_err(backend)?;
        return Ok(InputChoice { device, supported, loopback: false });
    };
    if let Some(device) = host.input_devices().map_err(backend)?.find(|d| device_name(d).as_deref() == Some(wanted)) {
        let supported = device.default_input_config().map_err(backend)?;
        return Ok(InputChoice { device, supported, loopback: false });
    }
    // An exact name first, then an output pick of a two-way device
    // (`crate::output_pick`), whose input side matched nothing above only
    // because the suffix is not part of its name.
    let outputs: Vec<cpal::Device> = host.output_devices().map_err(backend)?.collect();
    let named = |name: &str| outputs.iter().find(|d| device_name(d).as_deref() == Some(name)).cloned();
    let device =
        named(wanted).or_else(|| crate::output_pick_device(wanted).and_then(named)).ok_or(AudioError::NoDevice)?;
    let supported = device.default_output_config().map_err(backend)?;
    Ok(InputChoice { device, supported, loopback: true })
}

/// Owns the ring producer inside the capture callback and hands it back
/// when cpal drops the callback (stream teardown).
struct ProducerSlot {
    producer: Option<SpscProducer>,
    give_back: mpsc::Sender<SpscProducer>,
}

impl Drop for ProducerSlot {
    fn drop(&mut self) {
        if let Some(producer) = self.producer.take() {
            let _ = self.give_back.send(producer);
        }
    }
}

/// Interleaved stereo samples converted per step inside the callback.
const CAPTURE_SCRATCH_FRAMES: usize = 2_048;

/// Writes `data` (interleaved, `channels` per frame) into the ring as
/// stereo `f32`: mono is doubled, channels past the second are dropped.
/// Realtime: no allocation (the scratch is preallocated), no locks.
fn capture_stereo<T: Copy>(
    data: &[T],
    channels: usize,
    producer: &mut SpscProducer,
    scratch: &mut [f32],
    convert: impl Fn(T) -> f32,
) {
    if channels == 0 {
        return;
    }
    for block in data.chunks(CAPTURE_SCRATCH_FRAMES * channels) {
        let frames = block.len() / channels;
        for (frame, out) in block.chunks_exact(channels).zip(scratch.as_chunks_mut::<2>().0.iter_mut()) {
            let left = convert(frame[0]);
            out[0] = left;
            out[1] = if channels > 1 { convert(frame[1]) } else { left };
        }
        producer.write(&scratch[..frames * 2]);
    }
}

/// Input device through cpal: the callback writes interleaved stereo `f32`
/// at the device rate into the sender's ring. An output device name selects
/// a loopback capture of that output (see [`find_input`]).
pub struct CpalSource {
    device_name: Option<String>,
    stream: Option<cpal::Stream>,
    producer_back: Option<mpsc::Receiver<SpscProducer>>,
    parked: Option<SpscProducer>,
}

impl CpalSource {
    pub fn default_input() -> Self {
        Self { device_name: None, stream: None, producer_back: None, parked: None }
    }

    pub fn named(name: impl Into<String>) -> Self {
        Self { device_name: Some(name.into()), stream: None, producer_back: None, parked: None }
    }

    /// Whether the named device is an output captured as a loopback.
    pub fn is_loopback(&self) -> Result<bool, AudioError> {
        find_input(self.device_name.as_deref()).map(|c| c.loopback)
    }

    fn build<T>(
        device: &cpal::Device,
        config: cpal::StreamConfig,
        producer: SpscProducer,
        counters: Arc<StreamCounters>,
        give_back: mpsc::Sender<SpscProducer>,
    ) -> Result<cpal::Stream, cpal::Error>
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        let channels = usize::from(config.channels);
        let mut slot = ProducerSlot { producer: Some(producer), give_back };
        let mut scratch = vec![0.0f32; CAPTURE_SCRATCH_FRAMES * 2];
        let cb_counters = Arc::clone(&counters);
        device.build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let started = Instant::now();
                let gap = cb_counters.mark_callback_start(started);
                let frames = data.len() / channels.max(1);
                if let Some(producer) = slot.producer.as_mut() {
                    capture_stereo(data, channels, producer, &mut scratch, f32::from_sample_);
                }
                cb_counters.frames_played.fetch_add(frames as u64, Ordering::Relaxed);
                cb_counters.last_callback_frames.store(frames as u64, Ordering::Relaxed);
                cb_counters.record_timing(started.elapsed(), gap);
            },
            make_error_callback(counters),
            None,
        )
    }
}

impl AudioSource for CpalSource {
    fn config(&self) -> Result<DeviceConfig, AudioError> {
        let choice = find_input(self.device_name.as_deref())?;
        Ok(DeviceConfig {
            name: device_name(&choice.device).unwrap_or_default(),
            sample_rate: choice.supported.sample_rate(),
            channels: choice.supported.channels(),
        })
    }

    fn start(&mut self, ring: SpscProducer, counters: Arc<StreamCounters>) -> Result<DeviceConfig, AudioError> {
        if self.stream.is_some() {
            self.parked = Some(ring);
            return Err(AudioError::Backend("source already started".into()));
        }
        let choice = match find_input(self.device_name.as_deref()) {
            Ok(choice) => choice,
            Err(e) => {
                self.parked = Some(ring);
                return Err(e);
            }
        };
        let config = choice.supported.config();
        let info = DeviceConfig {
            name: device_name(&choice.device).unwrap_or_default(),
            sample_rate: config.sample_rate,
            channels: config.channels,
        };
        let (tx, rx) = mpsc::channel();
        let device = &choice.device;
        let built = match choice.supported.sample_format() {
            SampleFormat::F32 => Self::build::<f32>(device, config, ring, counters, tx),
            SampleFormat::F64 => Self::build::<f64>(device, config, ring, counters, tx),
            SampleFormat::I16 => Self::build::<i16>(device, config, ring, counters, tx),
            SampleFormat::I32 => Self::build::<i32>(device, config, ring, counters, tx),
            SampleFormat::U16 => Self::build::<u16>(device, config, ring, counters, tx),
            other => {
                self.parked = Some(ring);
                return Err(AudioError::Unsupported(format!("sample format {other:?}")));
            }
        };
        // On a build error cpal drops the callback, which sends the ring back.
        self.producer_back = Some(rx);
        let stream = built.map_err(backend)?;
        stream.play().map_err(backend)?;
        self.stream = Some(stream);
        Ok(info)
    }

    fn stop(&mut self) -> Option<SpscProducer> {
        drop(self.stream.take());
        if let Some(producer) = self.parked.take() {
            return Some(producer);
        }
        self.producer_back.take()?.recv_timeout(Duration::from_secs(2)).ok()
    }
}

impl Drop for CpalSource {
    fn drop(&mut self) {
        drop(self.stream.take());
    }
}

#[cfg(test)]
mod capture_tests {
    use super::capture_stereo;
    use bridge_core::spsc_ring;

    #[test]
    fn mono_is_doubled_and_extra_channels_are_dropped() {
        let (mut producer, mut consumer) = spsc_ring(64);
        let mut scratch = vec![0.0; 16];
        capture_stereo(&[0.1f32, 0.2], 1, &mut producer, &mut scratch, |v| v);
        capture_stereo(&[1i16, 2, 3, 4, 5, 6], 3, &mut producer, &mut scratch, f32::from);
        let mut out = [0.0f32; 8];
        assert_eq!(consumer.read(&mut out), 8);
        assert_eq!(out, [0.1, 0.1, 0.2, 0.2, 1.0, 2.0, 4.0, 5.0]);
    }
}
