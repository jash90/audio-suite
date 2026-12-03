//! The automatic mode's parts of the live engine (a child of `live`, so it
//! sees the worker's private types): whether the bridge output exists, the
//! Core Audio output link, and the capture that opens only while a run is
//! on (see the `live` module doc).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use audio_io::{AudioSource, CpalSource, SpscProducer, StreamCounters};
use bridge_core::spsc_ring;
use bridge_engine::sender_core::RingSource;
use bridge_engine::sender_output::{OutputLink, BRIDGE_OUTPUT_NAME};

use super::Capture;
use crate::engine::BridgeOutput;

/// Whether "iPhone (Mac Audio Bridge)" exists (a device lookup by UID).
pub(super) fn bridge_output() -> BridgeOutput {
    #[cfg(target_os = "macos")]
    {
        let uid = bridge_engine::sender_output::BRIDGE_OUTPUT_UID;
        if audio_io::macos_output::device_by_uid(uid).is_some() {
            BridgeOutput::Present
        } else {
            BridgeOutput::Missing
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        BridgeOutput::Unsupported
    }
}

/// Whether an app plays to the bridge output (`None`: no bridge output,
/// or not macOS).
pub(super) fn bridge_output_playing() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        let id = audio_io::macos_output::device_by_uid(bridge_engine::sender_output::BRIDGE_OUTPUT_UID)?;
        audio_io::macos_mic::is_running_somewhere(id)
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// The Core Audio output link for a sender capturing the bridge.
#[cfg(target_os = "macos")]
pub(super) fn output_link(follow_default: bool, remembered: Option<bridge_engine::output_restore::OutputDeviceInfo>) -> Option<OutputLink> {
    let system = Box::new(bridge_engine::sender_output_macos::CoreAudioOutputs::new());
    Some(OutputLink { system, follow_default, remembered })
}

#[cfg(not(target_os = "macos"))]
pub(super) fn output_link(_: bool, _: Option<bridge_engine::output_restore::OutputDeviceInfo>) -> Option<OutputLink> {
    None
}

/// The ring's producer while the stream is closed, the rate the ring was
/// made for, and whether a run wants the stream now (set by the run hook).
pub(super) struct LazyCapture {
    parked: Option<SpscProducer>,
    rate: u32,
    wanted: Arc<AtomicBool>,
    open: bool,
}

#[derive(Debug, PartialEq)]
pub(super) enum CaptureTrouble {
    /// Shown on the phone; the next run tries again.
    Failed(String),
    /// The ring cannot be fed as it is: restart the sender.
    Rebuild,
}

impl Capture {
    /// Opens or closes a lazy capture to match what the run wants.
    pub(super) fn sync(&mut self) -> Result<(), CaptureTrouble> {
        let (Some(lazy), Some((device, counters))) = (self.lazy.as_mut(), self.device.as_mut()) else { return Ok(()) };
        let wanted = lazy.wanted.load(Ordering::SeqCst);
        if wanted == lazy.open {
            return Ok(());
        }
        if !wanted {
            lazy.open = false;
            lazy.parked = device.stop();
            return if lazy.parked.is_some() { Ok(()) } else { Err(CaptureTrouble::Rebuild) };
        }
        let Some(producer) = lazy.parked.take() else { return Err(CaptureTrouble::Rebuild) };
        // Fresh counters per stream: an error of an earlier one (a
        // coreaudiod restart) is not this one's.
        *counters = Arc::new(StreamCounters::default());
        match device.start(producer, Arc::clone(counters)) {
            Ok(started) if started.sample_rate == lazy.rate => {
                lazy.open = true;
                Ok(())
            }
            Ok(_) => {
                lazy.parked = device.stop();
                Err(CaptureTrouble::Rebuild)
            }
            Err(error) => {
                // A failed start parks the ring in the device.
                lazy.parked = device.stop();
                if lazy.parked.is_none() {
                    return Err(CaptureTrouble::Rebuild);
                }
                Err(CaptureTrouble::Failed(format!("Could not start the audio capture of {BRIDGE_OUTPUT_NAME}: {error}")))
            }
        }
    }
}

/// Automatic mode: "iPhone (Mac Audio Bridge)" captured as a loopback, the
/// ring sized for its rate now (no stream opens: the sender's resampler is
/// fixed at its start), the stream itself opened by the run hook.
pub(super) fn prepare_bridge_capture(wanted: Arc<AtomicBool>) -> Result<Capture, String> {
    let device = CpalSource::named(BRIDGE_OUTPUT_NAME);
    let config = device.config().map_err(|e| format!("capture device \"{BRIDGE_OUTPUT_NAME}\": {e}"))?;
    let (producer, consumer) = spsc_ring(config.sample_rate as usize * 2);
    Ok(Capture {
        source: Some(Box::new(RingSource::new(consumer, f64::from(config.sample_rate)))),
        device: Some((Box::new(device), Arc::new(StreamCounters::default()))),
        label: config.name,
        lazy: Some(LazyCapture { parked: Some(producer), rate: config.sample_rate, wanted, open: false }),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use audio_io::{AudioError, DeviceConfig};

    use super::*;

    /// What the fake device did and will do.
    #[derive(Default)]
    struct Script {
        rate: u32,
        fail_start: bool,
        /// `stop` loses the ring (a stream that never hands it back).
        lose_on_stop: bool,
        running: Option<SpscProducer>,
        parked: Option<SpscProducer>,
        starts: usize,
        stops: usize,
    }

    /// An `AudioSource` that follows `CpalSource`'s contract: a failed
    /// start parks the ring, `stop` hands it back.
    struct FakeSource(Arc<Mutex<Script>>);

    impl AudioSource for FakeSource {
        fn config(&self) -> Result<DeviceConfig, AudioError> {
            Ok(DeviceConfig { name: BRIDGE_OUTPUT_NAME.into(), sample_rate: self.0.lock().unwrap().rate, channels: 2 })
        }
        fn start(&mut self, ring: SpscProducer, _: Arc<StreamCounters>) -> Result<DeviceConfig, AudioError> {
            let mut script = self.0.lock().unwrap();
            script.starts += 1;
            if script.fail_start {
                script.parked = Some(ring);
                return Err(AudioError::Backend("permission denied".into()));
            }
            script.running = Some(ring);
            Ok(DeviceConfig { name: BRIDGE_OUTPUT_NAME.into(), sample_rate: script.rate, channels: 2 })
        }
        fn stop(&mut self) -> Option<SpscProducer> {
            let mut script = self.0.lock().unwrap();
            script.stops += 1;
            let ring = script.running.take().or_else(|| script.parked.take());
            if script.lose_on_stop {
                None
            } else {
                ring
            }
        }
    }

    fn lazy_capture(rate: u32) -> (Capture, Arc<Mutex<Script>>, Arc<AtomicBool>) {
        let script = Arc::new(Mutex::new(Script { rate, ..Script::default() }));
        let wanted = Arc::new(AtomicBool::new(false));
        let (producer, consumer) = spsc_ring(1_024);
        let capture = Capture {
            source: Some(Box::new(RingSource::new(consumer, f64::from(rate)))),
            device: Some((Box::new(FakeSource(Arc::clone(&script))), Arc::new(StreamCounters::default()))),
            label: BRIDGE_OUTPUT_NAME.into(),
            lazy: Some(LazyCapture { parked: Some(producer), rate, wanted: Arc::clone(&wanted), open: false }),
        };
        (capture, script, wanted)
    }

    #[test]
    fn the_stream_opens_for_a_run_and_closes_after_it_on_the_same_ring() {
        let (mut capture, script, wanted) = lazy_capture(48_000);
        assert_eq!(capture.sync(), Ok(()));
        assert_eq!(script.lock().unwrap().starts, 0, "nothing opens before a run");
        wanted.store(true, Ordering::SeqCst);
        assert_eq!(capture.sync(), Ok(()));
        assert_eq!(capture.sync(), Ok(()), "idempotent");
        assert_eq!(script.lock().unwrap().starts, 1);
        // The ring the device writes is the sender's.
        script.lock().unwrap().running.as_mut().unwrap().write(&[0.5, 0.5]);
        let mut read = [0.0f32; 2];
        assert_eq!(capture.source.as_mut().unwrap().read(&mut read), 2);
        wanted.store(false, Ordering::SeqCst);
        assert_eq!(capture.sync(), Ok(()));
        assert!(capture.lazy.as_ref().unwrap().parked.is_some(), "the ring is parked for the next run");
        let first_counters = Arc::clone(&capture.device.as_ref().unwrap().1);
        first_counters.errors.fetch_add(1, Ordering::Relaxed);
        wanted.store(true, Ordering::SeqCst);
        assert_eq!(capture.sync(), Ok(()));
        assert_eq!(script.lock().unwrap().starts, 2);
        assert_eq!(capture.device.as_ref().unwrap().1.errors.load(Ordering::Relaxed), 0, "fresh counters per stream");
    }

    #[test]
    fn a_failed_start_keeps_the_ring_and_is_reported() {
        let (mut capture, script, wanted) = lazy_capture(48_000);
        script.lock().unwrap().fail_start = true;
        wanted.store(true, Ordering::SeqCst);
        let Err(CaptureTrouble::Failed(message)) = capture.sync() else { panic!("a failed start is reported") };
        assert!(message.contains("permission denied"), "{message}");
        assert!(capture.lazy.as_ref().unwrap().parked.is_some());
        // The next run tries again.
        script.lock().unwrap().fail_start = false;
        wanted.store(false, Ordering::SeqCst);
        assert_eq!(capture.sync(), Ok(()));
        wanted.store(true, Ordering::SeqCst);
        assert_eq!(capture.sync(), Ok(()));
        assert!(capture.lazy.as_ref().unwrap().open);
    }

    #[test]
    fn a_lost_ring_or_a_new_rate_asks_for_a_rebuild() {
        let (mut capture, script, wanted) = lazy_capture(48_000);
        wanted.store(true, Ordering::SeqCst);
        capture.sync().unwrap();
        script.lock().unwrap().lose_on_stop = true;
        wanted.store(false, Ordering::SeqCst);
        assert_eq!(capture.sync(), Err(CaptureTrouble::Rebuild));
        let (mut capture, script, wanted) = lazy_capture(48_000);
        script.lock().unwrap().rate = 44_100;
        wanted.store(true, Ordering::SeqCst);
        assert_eq!(capture.sync(), Err(CaptureTrouble::Rebuild), "the resampler was made for 48 kHz");
        assert!(capture.lazy.as_ref().unwrap().parked.is_some(), "closed again");
    }
}
