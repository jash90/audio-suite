//! [`OutputSystem`] over Core Audio (`audio_io::macos_output`): the Swift
//! sender's `BridgeDevice` calls and its listeners on the default output,
//! the device list and the bridge's volume and mute.
//!
//! The bridge is resolved by UID on every [`OutputSystem::bridge_present`]
//! (the first read of each pass; its device id changes when coreaudiod
//! restarts, e.g. after a driver install) and the volume listeners follow
//! it; the volume and mute calls of the same pass reuse that id.

use std::sync::mpsc::{self, Receiver};

use audio_io::macos_output::{self as core_audio, OutputEvent, OutputWatcher};

use crate::output_restore::OutputDeviceInfo;
use crate::sender_output::{OutputSystem, BRIDGE_OUTPUT_UID};

pub struct CoreAudioOutputs {
    /// `None`: the listeners could not be registered; the 1 Hz pass still
    /// re-reads everything.
    watcher: Option<OutputWatcher>,
    events: Receiver<OutputEvent>,
    /// The bridge's device id at the last lookup.
    bridge: Option<u32>,
}

impl CoreAudioOutputs {
    pub fn new() -> Self {
        let (tx, events) = mpsc::channel();
        let mut outputs = Self { watcher: OutputWatcher::new(tx).ok(), events, bridge: None };
        outputs.bridge();
        outputs
    }

    /// The bridge's current device id; the volume listeners move to it.
    fn bridge(&mut self) -> Option<u32> {
        let id = core_audio::device_by_uid(BRIDGE_OUTPUT_UID);
        if let Some(watcher) = &mut self.watcher {
            watcher.watch_device(id);
        }
        self.bridge = id;
        id
    }

    /// The id from this pass's lookup (a stale one fails the call, and the
    /// next pass looks it up again).
    fn known_bridge(&mut self) -> Option<u32> {
        self.bridge.or_else(|| self.bridge())
    }
}

impl Default for CoreAudioOutputs {
    fn default() -> Self {
        Self::new()
    }
}

fn info(device: core_audio::CoreAudioDevice) -> OutputDeviceInfo {
    OutputDeviceInfo::new(device.uid, device.name, device.built_in)
}

impl OutputSystem for CoreAudioOutputs {
    fn bridge_present(&mut self) -> bool {
        self.bridge().is_some()
    }

    fn default_output(&mut self) -> Option<OutputDeviceInfo> {
        core_audio::default_output_device().and_then(core_audio::device_info).map(info)
    }

    fn output_devices(&mut self) -> Vec<OutputDeviceInfo> {
        core_audio::output_devices().into_iter().map(info).collect()
    }

    fn set_default_output(&mut self, uid: &str) -> bool {
        core_audio::output_devices()
            .into_iter()
            .find(|d| d.uid == uid)
            .is_some_and(|d| core_audio::set_default_output_device(d.id))
    }

    fn bridge_volume(&mut self) -> Option<f32> {
        self.known_bridge().and_then(core_audio::volume_scalar)
    }

    fn bridge_muted(&mut self) -> Option<bool> {
        self.known_bridge().and_then(core_audio::is_muted)
    }

    fn set_bridge_volume(&mut self, volume: f32) -> bool {
        self.known_bridge().is_some_and(|id| core_audio::set_volume_scalar(id, volume))
    }

    fn set_bridge_muted(&mut self, muted: bool) -> bool {
        self.known_bridge().is_some_and(|id| core_audio::set_muted(id, muted))
    }

    fn take_changes(&mut self) -> bool {
        let mut changed = false;
        while self.events.try_recv().is_ok() {
            changed = true;
        }
        changed
    }
}
