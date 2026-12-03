//! Mac-side model of the default-output switch: port of BridgeCore's
//! `OutputRestoreModel.swift` (with its tests, `OutputRestoreModelTests`).
//!
//! It remembers the output used before "iPhone (Mac Audio Bridge)" (by
//! UID), detects the user selecting our device (a Mac-initiated takeover),
//! and picks what to restore on disconnect / release: the remembered device
//! if it still exists, else the built-in output, else any other output;
//! `None` when there is nothing but ours (the sender then pauses streaming
//! instead).

/// An output device as the Mac's output switch sees it (Swift
/// `OutputDeviceInfo`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputDeviceInfo {
    /// Core Audio device UID (stable across coreaudiod restarts, unlike the
    /// AudioObjectID).
    pub uid: String,
    pub name: String,
    /// Built-in speakers / headphone jack.
    pub is_built_in: bool,
}

impl OutputDeviceInfo {
    pub fn new(uid: impl Into<String>, name: impl Into<String>, is_built_in: bool) -> Self {
        Self { uid: uid.into(), name: name.into(), is_built_in }
    }
}

/// What one observation of the default output means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OutputTransition {
    None,
    /// The default output changed to our device.
    BecameOurs,
    /// The default output changed from our device to another one.
    LeftOurs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputRestoreModel {
    bridge_uid: String,
    remembered: Option<OutputDeviceInfo>,
    /// Default output at the last observation (`None` before the first
    /// one, or when there was none).
    last_default_uid: Option<String>,
    has_observed: bool,
}

impl OutputRestoreModel {
    /// A persisted bridge UID is never remembered as the device to restore.
    pub fn new(bridge_uid: impl Into<String>, remembered: Option<OutputDeviceInfo>) -> Self {
        let bridge_uid = bridge_uid.into();
        let remembered = remembered.filter(|device| device.uid != bridge_uid);
        Self { bridge_uid, remembered, last_default_uid: None, has_observed: false }
    }

    pub fn bridge_uid(&self) -> &str {
        &self.bridge_uid
    }

    pub fn remembered(&self) -> Option<&OutputDeviceInfo> {
        self.remembered.as_ref()
    }

    pub fn last_default_uid(&self) -> Option<&str> {
        self.last_default_uid.as_deref()
    }

    /// Feeds the current default output (`None`: none / unknown). The first
    /// observation is never a transition: our device already being the
    /// default at launch is not an explicit action.
    pub fn observe_default_output(&mut self, device: Option<&OutputDeviceInfo>) -> OutputTransition {
        let uid = device.map(|d| d.uid.clone());
        if let Some(device) = device.filter(|d| d.uid != self.bridge_uid) {
            self.remembered = Some(device.clone());
        }
        let transition = if !self.has_observed || uid == self.last_default_uid {
            OutputTransition::None
        } else if uid.as_deref() == Some(self.bridge_uid.as_str()) {
            OutputTransition::BecameOurs
        } else if self.last_default_uid.as_deref() == Some(self.bridge_uid.as_str()) {
            OutputTransition::LeftOurs
        } else {
            OutputTransition::None
        };
        self.last_default_uid = uid;
        self.has_observed = true;
        transition
    }

    /// The device to switch back to, among `available` output devices.
    pub fn restore_target<'a>(&self, available: &'a [OutputDeviceInfo]) -> Option<&'a OutputDeviceInfo> {
        let mut candidates = available.iter().filter(|d| d.uid != self.bridge_uid);
        if let Some(remembered) = &self.remembered {
            if let Some(found) = candidates.clone().find(|d| d.uid == remembered.uid) {
                return Some(found);
            }
        }
        if let Some(built_in) = candidates.clone().find(|d| d.is_built_in) {
            return Some(built_in);
        }
        candidates.next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bridge() -> OutputDeviceInfo {
        OutputDeviceInfo::new("dev.jash90.MacAudioBridge.Device", "iPhone (Mac Audio Bridge)", false)
    }
    fn speakers() -> OutputDeviceInfo {
        OutputDeviceInfo::new("BuiltInSpeakerDevice", "MacBook Pro Speakers", true)
    }
    fn airpods() -> OutputDeviceInfo {
        OutputDeviceInfo::new("AA-BB-CC:output", "AirPods", false)
    }
    fn display() -> OutputDeviceInfo {
        OutputDeviceInfo::new("Display:1", "LG UltraFine", false)
    }

    /// Swift "Remembers the last non-bridge output and restores it".
    #[test]
    fn remembers_and_restores() {
        let mut model = OutputRestoreModel::new(bridge().uid, None);
        assert_eq!(model.observe_default_output(Some(&airpods())), OutputTransition::None);
        assert_eq!(model.observe_default_output(Some(&bridge())), OutputTransition::BecameOurs);
        assert_eq!(model.remembered(), Some(&airpods()));
        assert_eq!(model.restore_target(&[speakers(), airpods(), bridge()]), Some(&airpods()));
        assert_eq!(model.observe_default_output(Some(&airpods())), OutputTransition::LeftOurs);
    }

    /// Swift "Remembered device gone: built-in, then any other output,
    /// then nothing".
    #[test]
    fn fallbacks() {
        let mut model = OutputRestoreModel::new(bridge().uid, None);
        model.observe_default_output(Some(&airpods()));
        model.observe_default_output(Some(&bridge()));
        assert_eq!(model.restore_target(&[display(), speakers(), bridge()]), Some(&speakers()));
        assert_eq!(model.restore_target(&[display(), bridge()]), Some(&display()));
        assert_eq!(model.restore_target(&[bridge()]), None);
        assert_eq!(model.restore_target(&[]), None);
    }

    /// Swift "Our device already default at launch is not a takeover".
    #[test]
    fn launch_is_not_a_transition() {
        let mut model = OutputRestoreModel::new(bridge().uid, Some(speakers()));
        assert_eq!(model.observe_default_output(Some(&bridge())), OutputTransition::None);
        assert_eq!(model.observe_default_output(Some(&bridge())), OutputTransition::None);
        assert_eq!(model.remembered(), Some(&speakers()));
        assert_eq!(model.observe_default_output(Some(&speakers())), OutputTransition::LeftOurs);
        assert_eq!(model.observe_default_output(Some(&bridge())), OutputTransition::BecameOurs);
    }

    /// Swift "A persisted bridge UID is never remembered as the device to
    /// restore".
    #[test]
    fn never_remembers_bridge() {
        let model = OutputRestoreModel::new(bridge().uid, Some(bridge()));
        assert_eq!(model.remembered(), None);
        assert_eq!(model.restore_target(&[bridge(), speakers()]), Some(&speakers()));
    }

    /// Swift "Switching between other outputs updates the remembered one
    /// without transitions".
    #[test]
    fn other_switches() {
        let mut model = OutputRestoreModel::new(bridge().uid, None);
        model.observe_default_output(Some(&speakers()));
        assert_eq!(model.observe_default_output(Some(&airpods())), OutputTransition::None);
        assert_eq!(model.remembered(), Some(&airpods()));
        assert_eq!(model.observe_default_output(None), OutputTransition::None);
        assert_eq!(model.observe_default_output(Some(&bridge())), OutputTransition::BecameOurs);
        assert_eq!(model.remembered(), Some(&airpods()));
    }
}
