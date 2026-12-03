//! The sender's link to the Mac's virtual output "iPhone (Mac Audio
//! Bridge)": port of the output side of the Swift Mac sender
//! (`SenderController.evaluate`, `useIPhoneAsOutput`,
//! `switchBackToPreviousOutput`, `restorePreviousOutput`, `observeOutput`,
//! `updateVolume`, and the output parts of `phoneConnect` /
//! `phoneRelease` / `handleOutputTransition` in `SenderController+Remote`).
//!
//! Two uses, both only while the capture device is the bridge output:
//! - Volume keys: the device's volume scalar and mute (output scope, what
//!   the Mac's volume keys and menu-bar slider change) are the stream gain,
//!   and the phone's / this computer's volume and mute write them.
//! - Following the default output ([`OutputLink::follow_default`]): stream
//!   while the bridge is the Mac's default output; a phone's `connect`
//!   switches the output to the bridge (remembering the previous one), a
//!   `disconnect` / `release` switches back (or, with nowhere to go, keeps
//!   it and pauses), and the user selecting the bridge on the Mac arms a
//!   `claim`.
//!
//! The OS goes through [`OutputSystem`] (Core Audio on macOS,
//! `sender_output_macos`; [`FakeOutputSystem`] in tests). [`OutputPort`] is
//! the state [`crate::sender_control::SenderController`] keeps on top of it.

use std::sync::{Arc, Mutex, MutexGuard};

use crate::output_restore::{OutputDeviceInfo, OutputRestoreModel, OutputTransition};

/// The bridge's Core Audio device UID (Swift `BridgeDevice.uid`).
pub const BRIDGE_OUTPUT_UID: &str = "dev.jash90.MacAudioBridge.Device";
/// The bridge output's device name.
pub const BRIDGE_OUTPUT_NAME: &str = "iPhone (Mac Audio Bridge)";

/// Swift: "The next 'became ours' transition is ours (phone connect), not a
/// user action: no claim until this uptime" (2 s).
pub const SUPPRESS_CLAIM_SECONDS: f64 = 2.0;
/// How long a default output this side just set wins over a read-back that
/// does not show it yet.
const EXPECTED_DEFAULT_SECONDS: f64 = 1.0;

/// Swift `failureMessage` of a failed switch.
pub const SWITCH_FAILED: &str = "Could not switch the output to iPhone (Mac Audio Bridge)";
/// Swift `problem(for:)` without the driver.
pub const DRIVER_MISSING: &str = "Driver not installed on this Mac";

/// The OS side: the default output device, the output devices, and the
/// bridge device's volume and mute. Reads take `&mut self` so an
/// implementation can re-resolve the bridge (its id changes when
/// coreaudiod restarts) and rebind listeners.
pub trait OutputSystem: Send {
    /// Whether the bridge output exists (the driver is installed).
    fn bridge_present(&mut self) -> bool;
    /// The current default output (`None`: none, or it cannot be read).
    fn default_output(&mut self) -> Option<OutputDeviceInfo>;
    /// Every device with output streams (candidates to restore).
    fn output_devices(&mut self) -> Vec<OutputDeviceInfo>;
    /// Makes the device with this UID the default output.
    fn set_default_output(&mut self, uid: &str) -> bool;
    /// The bridge's output volume scalar, 0 to 1.
    fn bridge_volume(&mut self) -> Option<f32>;
    fn bridge_muted(&mut self) -> Option<bool>;
    fn set_bridge_volume(&mut self, volume: f32) -> bool;
    fn set_bridge_muted(&mut self, muted: bool) -> bool;
    /// Whether something changed (a listener fired) since the last call.
    fn take_changes(&mut self) -> bool;
}

/// How a sender uses the bridge output, given at its start.
pub struct OutputLink {
    pub system: Box<dyn OutputSystem>,
    /// Stream only while the bridge is the default output, and switch the
    /// output on the phone's `connect` / `release` (the tray's automatic
    /// mode). `false`: volume and mute only (the bridge picked by hand).
    pub follow_default: bool,
    /// The output to switch back to, as persisted (Swift UserDefaults
    /// `rememberedOutputUID` / `rememberedOutputName`).
    pub remembered: Option<OutputDeviceInfo>,
}

impl std::fmt::Debug for OutputLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutputLink")
            .field("follow_default", &self.follow_default)
            .field("remembered", &self.remembered)
            .finish_non_exhaustive()
    }
}

/// The output side as the status shows it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct OutputState {
    /// Streaming follows the default output.
    pub follow_default: bool,
    pub driver_installed: bool,
    /// The bridge is the default output.
    pub output_is_ours: bool,
    /// The default output's name.
    pub default_output_name: Option<String>,
    /// What "Switch back" restores to (Swift `previousDeviceName`).
    pub remembered: Option<OutputDeviceInfo>,
    /// A failed switch (Swift `failureMessage`).
    pub problem: Option<String>,
}

/// What a switch to the bridge did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeSwitch {
    /// No bridge device (driver missing).
    NoDriver,
    /// The bridge already is the default output.
    AlreadyOurs,
    Switched,
    Failed,
}

/// The output state the controller keeps.
pub struct OutputPort {
    system: Box<dyn OutputSystem>,
    follow_default: bool,
    model: OutputRestoreModel,
    driver_installed: bool,
    output_is_ours: bool,
    default_output_name: Option<String>,
    volume: Option<f32>,
    muted: Option<bool>,
    suppress_claim_until: f64,
    /// A default output this side set, and until when it wins over a
    /// read-back that does not show it yet.
    expected_default: Option<(OutputDeviceInfo, f64)>,
    problem: Option<String>,
}

impl OutputPort {
    pub fn new(link: OutputLink) -> Self {
        Self {
            system: link.system,
            follow_default: link.follow_default,
            model: OutputRestoreModel::new(BRIDGE_OUTPUT_UID, link.remembered),
            driver_installed: false,
            output_is_ours: false,
            default_output_name: None,
            volume: None,
            muted: None,
            suppress_claim_until: f64::NEG_INFINITY,
            expected_default: None,
            problem: None,
        }
    }

    pub fn follows_default(&self) -> bool {
        self.follow_default
    }

    /// Streaming is allowed: always when only the volume is linked, else
    /// while the bridge is the default output.
    pub fn allows_streaming(&self) -> bool {
        !self.follow_default || self.output_is_ours
    }

    pub fn output_is_ours(&self) -> bool {
        self.output_is_ours
    }

    pub fn driver_installed(&self) -> bool {
        self.driver_installed
    }

    /// The device's volume, mute (`None`: not readable).
    pub fn device_volume(&self) -> (Option<f32>, Option<bool>) {
        (self.volume, self.muted)
    }

    /// A failed switch (Swift `failureMessage`).
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    pub fn claim_suppressed(&self, now: f64) -> bool {
        now < self.suppress_claim_until
    }

    pub fn take_changes(&mut self) -> bool {
        self.system.take_changes()
    }

    pub fn state(&self) -> OutputState {
        OutputState {
            follow_default: self.follow_default,
            driver_installed: self.driver_installed,
            output_is_ours: self.output_is_ours,
            default_output_name: self.default_output_name.clone(),
            remembered: self.model.remembered().cloned(),
            problem: self.problem.clone(),
        }
    }

    /// Swift `evaluate`'s read of the world: driver, default output (fed to
    /// the restore model), the bridge's volume and mute.
    pub fn observe(&mut self, now: f64) -> OutputTransition {
        self.driver_installed = self.system.bridge_present();
        let mut current = self.system.default_output();
        if let Some((expected, until)) = &self.expected_default {
            if current.as_ref().map(|d| &d.uid) == Some(&expected.uid) || now >= *until {
                self.expected_default = None;
            } else {
                current = Some(expected.clone());
            }
        }
        self.default_output_name = current.as_ref().map(|d| d.name.clone());
        if !self.driver_installed {
            self.output_is_ours = false;
            self.volume = None;
            self.muted = None;
            return OutputTransition::None;
        }
        self.output_is_ours = current.as_ref().is_some_and(|d| d.uid == BRIDGE_OUTPUT_UID);
        if self.output_is_ours {
            // Swift clears `failureMessage` once streaming starts.
            self.problem = None;
        }
        self.volume = self.system.bridge_volume().map(|v| v.clamp(0.0, 1.0));
        self.muted = self.system.bridge_muted();
        self.model.observe_default_output(current.as_ref())
    }

    /// Swift `useIPhoneAsOutput` / the switch in `phoneConnect`: remembers
    /// the current output, then makes the bridge the default.
    /// `suppress_claim`: the switch is this side's own (a phone's
    /// `connect`), so the next "became ours" sends no claim. The
    /// transition is the one of observing the current output.
    pub fn switch_to_bridge(&mut self, now: f64, suppress_claim: bool) -> (OutputTransition, BridgeSwitch) {
        if !self.system.bridge_present() {
            self.driver_installed = false;
            return (OutputTransition::None, BridgeSwitch::NoDriver);
        }
        let current = self.system.default_output();
        if current.as_ref().is_some_and(|d| d.uid == BRIDGE_OUTPUT_UID) {
            return (OutputTransition::None, BridgeSwitch::AlreadyOurs);
        }
        let transition = self.model.observe_default_output(current.as_ref());
        if suppress_claim {
            self.suppress_claim_until = now + SUPPRESS_CLAIM_SECONDS;
        }
        if self.system.set_default_output(BRIDGE_OUTPUT_UID) {
            let bridge = OutputDeviceInfo::new(BRIDGE_OUTPUT_UID, BRIDGE_OUTPUT_NAME, false);
            self.expected_default = Some((bridge, now + EXPECTED_DEFAULT_SECONDS));
            self.problem = None;
            (transition, BridgeSwitch::Switched)
        } else {
            self.problem = Some(SWITCH_FAILED.to_owned());
            (transition, BridgeSwitch::Failed)
        }
    }

    /// Swift `restorePreviousOutput`: switches the default output to the
    /// restore target; false when there is no other output device (or the
    /// switch failed).
    pub fn restore_previous(&mut self, now: f64) -> bool {
        let available = self.system.output_devices();
        let Some(target) = self.model.restore_target(&available).cloned() else { return false };
        if !self.system.set_default_output(&target.uid) {
            return false;
        }
        self.output_is_ours = false;
        self.default_output_name = Some(target.name.clone());
        self.expected_default = Some((target, now + EXPECTED_DEFAULT_SECONDS));
        true
    }

    /// Writes the bridge's volume and reads it back (Swift
    /// `setVolumeScalar` + `updateVolume`); `None` when the write failed.
    pub fn set_volume(&mut self, volume: f32) -> Option<f32> {
        if !self.system.set_bridge_volume(volume.clamp(0.0, 1.0)) {
            return None;
        }
        let read = self.system.bridge_volume().map(|v| v.clamp(0.0, 1.0)).unwrap_or(volume);
        self.volume = Some(read);
        Some(read)
    }

    /// Writes the bridge's mute and reads it back; `None` when the write
    /// failed.
    pub fn set_muted(&mut self, muted: bool) -> Option<bool> {
        if !self.system.set_bridge_muted(muted) {
            return None;
        }
        let read = self.system.bridge_muted().unwrap_or(muted);
        self.muted = Some(read);
        Some(read)
    }
}

// MARK: - Fake

/// What [`FakeOutputSystem`] simulates; tests change it through
/// [`FakeOutputSystem::state`].
#[derive(Clone, Debug)]
pub struct FakeOutputs {
    pub devices: Vec<OutputDeviceInfo>,
    /// UID of the default output.
    pub default_uid: Option<String>,
    pub volume: f32,
    pub muted: bool,
    /// Every `set_default_output` call (also refused ones).
    pub default_sets: Vec<String>,
    pub volume_sets: Vec<f32>,
    pub mute_sets: Vec<bool>,
    /// `set_default_output` fails while set.
    pub refuse_switch: bool,
    /// `set_default_output` succeeds but reads keep the old default until
    /// [`Self::settle`] (a Core Audio read-back that lags).
    pub lag_switches: bool,
    pub pending_switch: Option<String>,
    pub changed: bool,
}

impl FakeOutputs {
    pub fn bridge() -> OutputDeviceInfo {
        OutputDeviceInfo::new(BRIDGE_OUTPUT_UID, BRIDGE_OUTPUT_NAME, false)
    }

    pub fn speakers() -> OutputDeviceInfo {
        OutputDeviceInfo::new("BuiltInSpeakerDevice", "MacBook Pro Speakers", true)
    }

    /// The driver installed, the built-in speakers as the default output.
    pub fn with_speakers() -> Self {
        Self {
            devices: vec![Self::speakers(), Self::bridge()],
            default_uid: Some(Self::speakers().uid),
            volume: 0.5,
            muted: false,
            default_sets: Vec::new(),
            volume_sets: Vec::new(),
            mute_sets: Vec::new(),
            refuse_switch: false,
            lag_switches: false,
            pending_switch: None,
            changed: false,
        }
    }

    /// A lagging switch shows up in the reads.
    pub fn settle(&mut self) {
        if let Some(uid) = self.pending_switch.take() {
            self.default_uid = Some(uid);
        }
    }

    /// The user picks another output on the Mac (a listener fires).
    pub fn select(&mut self, uid: &str) {
        self.default_uid = Some(uid.to_owned());
        self.changed = true;
    }
}

/// An [`OutputSystem`] in memory: a switch takes effect at once. Cloning
/// shares the state.
#[derive(Clone, Debug)]
pub struct FakeOutputSystem {
    state: Arc<Mutex<FakeOutputs>>,
}

impl FakeOutputSystem {
    pub fn new(outputs: FakeOutputs) -> Self {
        Self { state: Arc::new(Mutex::new(outputs)) }
    }

    pub fn state(&self) -> MutexGuard<'_, FakeOutputs> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl OutputSystem for FakeOutputSystem {
    fn bridge_present(&mut self) -> bool {
        self.state().devices.iter().any(|d| d.uid == BRIDGE_OUTPUT_UID)
    }
    fn default_output(&mut self) -> Option<OutputDeviceInfo> {
        let state = self.state();
        let uid = state.default_uid.as_ref()?;
        state.devices.iter().find(|d| &d.uid == uid).cloned()
    }
    fn output_devices(&mut self) -> Vec<OutputDeviceInfo> {
        self.state().devices.clone()
    }
    fn set_default_output(&mut self, uid: &str) -> bool {
        let mut state = self.state();
        state.default_sets.push(uid.to_owned());
        if state.refuse_switch || !state.devices.iter().any(|d| d.uid == uid) {
            return false;
        }
        if state.lag_switches {
            state.pending_switch = Some(uid.to_owned());
        } else {
            state.default_uid = Some(uid.to_owned());
        }
        true
    }
    fn bridge_volume(&mut self) -> Option<f32> {
        let present = self.bridge_present();
        present.then(|| self.state().volume)
    }
    fn bridge_muted(&mut self) -> Option<bool> {
        let present = self.bridge_present();
        present.then(|| self.state().muted)
    }
    fn set_bridge_volume(&mut self, volume: f32) -> bool {
        if !self.bridge_present() {
            return false;
        }
        let mut state = self.state();
        state.volume_sets.push(volume);
        state.volume = volume;
        true
    }
    fn set_bridge_muted(&mut self, muted: bool) -> bool {
        if !self.bridge_present() {
            return false;
        }
        let mut state = self.state();
        state.mute_sets.push(muted);
        state.muted = muted;
        true
    }
    fn take_changes(&mut self) -> bool {
        std::mem::take(&mut self.state().changed)
    }
}

#[cfg(test)]
mod tests;
