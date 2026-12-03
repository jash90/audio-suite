//! The services beside the audio core: per-app audio and handoff between
//! Macs. Each has its own lock in `suite-desktop-core` (pairing and moving a
//! device block for seconds), so the backend runs them without holding the
//! core's lock, and "Stop sending and receiving" leaves them alone.

use suite_desktop_core::apps::{AppsPanel, AppsView};
use suite_desktop_core::handoff::{PeerPanel, PeersView};

use crate::core::apps_area::AppAction;
use crate::core::devices_area::HandoffAction;

/// Per-app volume and EQ.
pub trait AppsControl: Send + Sync {
    fn view(&self) -> AppsView;
    fn run(&self, action: &AppAction) -> Result<AppsView, String>;
    /// Releases every tap (quit).
    fn shutdown(&self);
}

impl AppsControl for AppsPanel {
    fn view(&self) -> AppsView {
        AppsPanel::view(self)
    }

    fn run(&self, action: &AppAction) -> Result<AppsView, String> {
        match action {
            AppAction::SetVolume { key, volume, .. } => self.set_volume(key, *volume),
            AppAction::SetMuted { key, muted, .. } => self.set_muted(key, *muted),
            AppAction::SetPreset { key, preset, .. } => self.set_preset(key, preset),
            AppAction::Reset { key, .. } => self.reset(key),
            AppAction::Retry => self.retry(),
        }
    }

    fn shutdown(&self) {
        AppsPanel::shutdown(self)
    }
}

/// Handoff of Bluetooth devices between the user's Macs.
pub trait HandoffControl: Send + Sync {
    fn view(&self) -> PeersView;
    fn run(&self, action: &HandoffAction) -> Result<PeersView, String>;
    /// Stops the node (quit); the saved switch stays.
    fn shutdown(&self);
}

impl HandoffControl for PeerPanel {
    fn view(&self) -> PeersView {
        PeerPanel::view(self)
    }

    fn run(&self, action: &HandoffAction) -> Result<PeersView, String> {
        match action {
            HandoffAction::SetEnabled(enabled) => self.set_enabled(*enabled),
            HandoffAction::StartPairing => self.start_pairing(),
            HandoffAction::CancelPairing => self.cancel_pairing(),
            HandoffAction::Join { code: Some(code), computer, .. } => self.join(code, computer.as_deref()),
            HandoffAction::Join { code: None, .. } => Err("Type the code shown on the other Mac.".into()),
            HandoffAction::Move { address, computer, plan, .. } => self.move_device(address, computer, plan),
            HandoffAction::Forget { computer, .. } => self.forget(computer),
            HandoffAction::Refresh => self.refresh(),
        }
    }

    fn shutdown(&self) {
        PeerPanel::shutdown(self)
    }
}

/// No handoff on this system (or not wired up).
pub struct NoHandoff;

pub const NO_HANDOFF: &str = "Handoff between Macs is not available here.";

impl HandoffControl for NoHandoff {
    fn view(&self) -> PeersView {
        PeersView { status: "Not available".into(), notice: Some(NO_HANDOFF.into()), ..PeersView::default() }
    }

    fn run(&self, _: &HandoffAction) -> Result<PeersView, String> {
        Err(NO_HANDOFF.into())
    }

    fn shutdown(&self) {}
}

/// The services a backend holds beside the core.
pub struct Services {
    pub apps: Box<dyn AppsControl>,
    pub handoff: Box<dyn HandoffControl>,
}

impl Default for Services {
    /// Neither: per-app audio unsupported, no handoff.
    fn default() -> Self {
        Self { apps: Box::new(AppsPanel::unsupported()), handoff: Box::new(NoHandoff) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_services_refuse_and_say_why() {
        let services = Services::default();
        assert!(!services.apps.view().supported);
        assert!(services.apps.run(&AppAction::Retry).is_err());
        assert_eq!(services.handoff.run(&HandoffAction::Refresh).unwrap_err(), NO_HANDOFF);
        assert!(!services.handoff.view().enabled);
        services.apps.shutdown();
        services.handoff.shutdown();
    }
}
