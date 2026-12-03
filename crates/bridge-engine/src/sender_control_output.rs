//! The output side of [`SenderController`] (a child module, so the
//! controller's state stays private): the bridge output's volume and mute
//! as the gain, and following the Mac's default output (Swift
//! `SenderController.evaluate` / `useIPhoneAsOutput` /
//! `switchBackToPreviousOutput` / `handleOutputTransition`, and the output
//! parts of `phoneConnect` / `phoneRelease`). See `sender_output`.

use super::{SenderCommand, SenderController};
use crate::output_restore::OutputTransition;
use crate::sender_output::{BridgeSwitch, OutputLink, OutputPort, OutputState};

impl SenderController {
    /// Links the bridge output (the capture device is the bridge). The
    /// first observation is never a transition (Swift: our device already
    /// being the default at launch is not an explicit action), and the
    /// bridge's volume and mute replace the gain.
    pub fn attach_output(&mut self, link: OutputLink, now: f64) -> Vec<SenderCommand> {
        self.output = Some(OutputPort::new(link));
        self.evaluate(now)
    }

    /// Unlinks the output: no more OS effects (used before the messages
    /// that arrive during a stop are replayed for the selection).
    pub fn detach_output(&mut self) {
        self.output = None;
    }

    /// The output side for the status (`None`: no output port).
    pub fn output_state(&self) -> Option<OutputState> {
        self.output.as_ref().map(OutputPort::state)
    }

    /// Whether the OS reported a change (default output, volume, mute,
    /// devices) since the last call; then call [`Self::output_changed`].
    pub fn take_output_changes(&mut self) -> bool {
        self.output.as_mut().is_some_and(OutputPort::take_changes)
    }

    /// A Core Audio listener fired: re-read the world (Swift: every
    /// listener calls `evaluate`).
    pub fn output_changed(&mut self, now: f64) -> Vec<SenderCommand> {
        self.evaluate(now)
    }

    /// Swift `useIPhoneAsOutput` ("Use iPhone as output"): remembers the
    /// current output and makes the bridge the default; an explicit action
    /// on this computer, so the phone streamed to gets a `claim`.
    pub fn use_bridge_output(&mut self, now: f64) -> Vec<SenderCommand> {
        if self.output.as_ref().is_some_and(OutputPort::follows_default) {
            self.switch_output_to_bridge(now, false);
        }
        self.evaluate(now)
    }

    /// Swift `switchBackToPreviousOutput` ("Switch back to …").
    pub fn switch_back_output(&mut self, now: f64) -> Vec<SenderCommand> {
        if let Some(port) = self.output.as_mut().filter(|p| p.follows_default()) {
            port.restore_previous(now);
        }
        self.evaluate(now)
    }

    pub(super) fn output_allows_streaming(&self) -> bool {
        self.output.as_ref().map_or(true, OutputPort::allows_streaming)
    }

    /// Swift `outputDeviceName` while following the default output (the
    /// phone shows "Output: …"); the capture source otherwise.
    pub(super) fn output_device_name(&self) -> Option<String> {
        match &self.output {
            Some(port) if port.follows_default() => port.state().default_output_name,
            _ => self.identity.output_device_name.clone(),
        }
    }

    /// Swift `evaluate`'s read of the world, then `updateVolume` and
    /// `handleOutputTransition`.
    pub(super) fn observe_output(&mut self, now: f64) {
        let Some(port) = self.output.as_mut() else { return };
        let transition = port.observe(now);
        let (volume, muted) = port.device_volume();
        if let Some(volume) = volume {
            self.volume = volume;
        }
        if let Some(muted) = muted {
            self.muted = muted;
        }
        self.handle_output_transition(transition, now);
    }

    /// Swift `handleOutputTransition`: the user selecting the bridge on the
    /// Mac arms a claim (not right after this side's own switch for a
    /// phone's `connect`); leaving it ends a release's pause and the claim.
    fn handle_output_transition(&mut self, transition: OutputTransition, now: f64) {
        let Some(port) = self.output.as_ref().filter(|p| p.follows_default()) else { return };
        match transition {
            OutputTransition::BecameOurs => {
                let suppressed = port.claim_suppressed(now);
                self.released_hold = false;
                self.used_by = None;
                if !suppressed {
                    self.claim.arm(now);
                }
            }
            OutputTransition::LeftOurs => {
                self.released_hold = false;
                self.claim.clear();
            }
            OutputTransition::None => {}
        }
    }

    fn switch_output_to_bridge(&mut self, now: f64, suppress_claim: bool) -> BridgeSwitch {
        let Some(port) = self.output.as_mut() else { return BridgeSwitch::NoDriver };
        let (transition, result) = port.switch_to_bridge(now, suppress_claim);
        self.handle_output_transition(transition, now);
        result
    }

    /// The output part of Swift `phoneConnect`: the phone's Connect makes
    /// the bridge the default output (remembering the previous one), and
    /// the phone already knows, so no claim goes back.
    pub(super) fn connect_output(&mut self, now: f64) {
        if self.output.as_ref().is_some_and(OutputPort::follows_default) {
            self.switch_output_to_bridge(now, true);
        }
    }

    /// The output part of Swift `phoneRelease`; true when the stream must
    /// pause (`releasedHold`): without a default output to follow always
    /// (nothing to restore), else when the bridge is the output and there
    /// is nowhere to switch back to.
    pub(super) fn release_output(&mut self, now: f64) -> bool {
        match self.output.as_mut() {
            Some(port) if port.follows_default() => port.output_is_ours() && !port.restore_previous(now),
            _ => true,
        }
    }

    /// The phone's or this computer's volume: written to the bridge and
    /// read back when linked (Swift `setVolumeScalar` + `updateVolume`), a
    /// software gain otherwise (or when the write fails).
    pub(super) fn apply_volume(&mut self, volume: f32) {
        let volume = volume.clamp(0.0, 1.0);
        self.volume = self.output.as_mut().and_then(|p| p.set_volume(volume)).unwrap_or(volume);
    }

    pub(super) fn apply_muted(&mut self, muted: bool) {
        self.muted = self.output.as_mut().and_then(|p| p.set_muted(muted)).unwrap_or(muted);
    }
}
