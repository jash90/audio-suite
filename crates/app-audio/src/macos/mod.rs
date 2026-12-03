//! The Core Audio backend (macOS 14.2+): reads process objects and devices, and creates
//! process taps ([`tap`]). Kept thin on purpose; every decision lives in [`crate::mixer`].
//!
//! Bindings: `objc2-core-audio` 0.3, the generated mirror of Apple's `AudioHardware.h`,
//! `AudioHardwareTapping.h` and `CATapDescription.h` (the same crate and version cpal already
//! links), so no hand-written `extern` blocks or struct layouts are needed. The IO callback
//! is a plain C function pointer (`AudioDeviceCreateIOProcID`), which avoids blocks and
//! dispatch queues.
//! Change detection is by polling from the mixer's worker rather than property listeners:
//! listeners call back on Core Audio's own threads, polling keeps all state on one thread.

mod hal;
mod tap;

pub use tap::CoreAudioTap;

use crate::channel::TapChannel;
use crate::mixer::{AudioSystem, TapRequest};
use crate::model::{AudioProcess, ObjectId, OutputDevice, SystemSnapshot};
use hal::{address, get_f64, get_ids, get_string, get_u32, GLOBAL, INPUT, OUTPUT};
use objc2_core_audio::{
    kAudioDevicePropertyDeviceUID, kAudioDevicePropertyNominalSampleRate, kAudioDevicePropertyStreams,
    kAudioHardwarePropertyDefaultOutputDevice,
    kAudioHardwarePropertyProcessObjectList, kAudioObjectPropertyName, kAudioObjectSystemObject,
    kAudioProcessPropertyBundleID, kAudioProcessPropertyDevices, kAudioProcessPropertyIsRunningOutput,
    kAudioProcessPropertyPID,
};
use std::sync::Arc;

const SYSTEM: ObjectId = kAudioObjectSystemObject as ObjectId;

/// The audio system of this Mac.
#[derive(Debug, Default)]
pub struct CoreAudioSystem {
    _private: (),
}

impl CoreAudioSystem {
    pub fn new() -> Self {
        Self::default()
    }
}

fn read_process(object_id: ObjectId) -> Option<AudioProcess> {
    let pid = get_u32(object_id, address(kAudioProcessPropertyPID, GLOBAL)).ok()? as i32;
    let bundle_id = get_string(object_id, address(kAudioProcessPropertyBundleID, GLOBAL));
    let running_output = get_u32(object_id, address(kAudioProcessPropertyIsRunningOutput, GLOBAL)).unwrap_or(0) != 0;
    let output_devices = get_ids(object_id, address(kAudioProcessPropertyDevices, OUTPUT)).unwrap_or_default();
    Some(AudioProcess { object_id, pid, bundle_id, executable: executable_path(pid), running_output, output_devices })
}

fn read_device(id: ObjectId) -> Option<OutputDevice> {
    let uid = get_string(id, address(kAudioDevicePropertyDeviceUID, GLOBAL))?;
    if uid.starts_with(tap::AGGREGATE_UID_PREFIX) {
        return None;
    }
    let name = get_string(id, address(kAudioObjectPropertyName, GLOBAL)).unwrap_or_else(|| uid.clone());
    let sample_rate = get_f64(id, address(kAudioDevicePropertyNominalSampleRate, GLOBAL)).unwrap_or(0.0);
    Some(OutputDevice { id, uid, name, sample_rate, input_streams: input_streams(id) })
}

/// How many input streams device `id` has itself (`kAudioDevicePropertyStreams`, input scope);
/// `None` when the read fails.
pub(crate) fn input_streams(id: ObjectId) -> Option<u32> {
    get_ids(id, address(kAudioDevicePropertyStreams, INPUT)).ok().map(|streams| streams.len() as u32)
}

/// The executable of `pid` (`proc_pidpath`), for the display name.
fn executable_path(pid: i32) -> Option<String> {
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: the buffer is writable for its full length, which is passed as the size.
    let written = unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if written <= 0 {
        return None;
    }
    buffer.truncate(written as usize);
    String::from_utf8(buffer).ok()
}

impl AudioSystem for CoreAudioSystem {
    type Tap = CoreAudioTap;

    fn snapshot(&mut self) -> Result<SystemSnapshot, String> {
        let objects = get_ids(SYSTEM, address(kAudioHardwarePropertyProcessObjectList, GLOBAL))
            .map_err(|status| format!("reading the audio process list failed ({})", hal::status_text(status)))?;
        let processes: Vec<AudioProcess> = objects.into_iter().filter_map(read_process).collect();
        let default_output = get_u32(SYSTEM, address(kAudioHardwarePropertyDefaultOutputDevice, GLOBAL))
            .ok()
            .filter(|id| *id != 0);
        let mut ids: Vec<ObjectId> =
            default_output.into_iter().chain(processes.iter().flat_map(|p| p.output_devices.iter().copied())).collect();
        ids.sort_unstable();
        ids.dedup();
        let devices = ids.into_iter().filter_map(read_device).collect();
        Ok(SystemSnapshot { processes, default_output, devices })
    }

    fn running_output(&mut self, process_object: ObjectId) -> Option<bool> {
        get_u32(process_object, address(kAudioProcessPropertyIsRunningOutput, GLOBAL)).ok().map(|v| v != 0)
    }

    fn create_tap(&mut self, request: &TapRequest, channel: Arc<TapChannel>) -> Result<CoreAudioTap, String> {
        CoreAudioTap::create(request, channel)
    }
}
