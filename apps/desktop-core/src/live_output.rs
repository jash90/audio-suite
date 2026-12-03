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
        device: Some((device, Arc::new(StreamCounters::default()))),
        label: config.name,
        lazy: Some(LazyCapture { parked: Some(producer), rate: config.sample_rate, wanted, open: false }),
    })
}
