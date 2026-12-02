//! Which menu-bar icon the tray shows: idle, or a badged variant while the
//! app sends or receives. Pure state mapping, so it is tested without Tauri.

use crate::model::{ReceiverView, SenderView, UiState};

/// What the tray icon reports.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrayState {
    /// Nothing runs: the plain template icon.
    Idle,
    /// The sender runs (waiting for a phone, or streaming).
    Sending,
    /// The receiver runs (connecting, or playing).
    Receiving,
    /// Both run.
    Both,
}

impl TrayState {
    /// Maps the two sides' running flags. A side counts as soon as it is
    /// started, not only once audio flows, so the icon follows Start/Stop.
    pub fn from_views(sender: &SenderView, receiver: &ReceiverView) -> Self {
        match (sender.running, receiver.running) {
            (false, false) => Self::Idle,
            (true, false) => Self::Sending,
            (false, true) => Self::Receiving,
            (true, true) => Self::Both,
        }
    }

    pub fn from_activity((sending, receiving): (bool, bool)) -> Self {
        match (sending, receiving) {
            (false, false) => Self::Idle,
            (true, false) => Self::Sending,
            (false, true) => Self::Receiving,
            (true, true) => Self::Both,
        }
    }

    pub fn from_state(state: &UiState) -> Self {
        Self::from_views(&state.sender, &state.receiver)
    }

    /// True for every state that uses the badged icon.
    pub fn is_active(self) -> bool {
        self != Self::Idle
    }

    pub fn tooltip(self) -> &'static str {
        match self {
            Self::Idle => "Audio Suite",
            Self::Sending => "Audio Suite: sending",
            Self::Receiving => "Audio Suite: receiving",
            Self::Both => "Audio Suite: sending and receiving",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn views(sending: bool, receiving: bool) -> (SenderView, ReceiverView) {
        (
            SenderView { running: sending, ..SenderView::default() },
            ReceiverView { running: receiving, ..ReceiverView::default() },
        )
    }

    #[test]
    fn follows_start_and_stop() {
        let cases = [
            (false, false, TrayState::Idle),
            (true, false, TrayState::Sending),
            (false, true, TrayState::Receiving),
            (true, true, TrayState::Both),
        ];
        for (sending, receiving, want) in cases {
            let (s, r) = views(sending, receiving);
            assert_eq!(TrayState::from_views(&s, &r), want);
        }
    }

    #[test]
    fn only_idle_uses_the_plain_icon() {
        assert!(!TrayState::Idle.is_active());
        for state in [TrayState::Sending, TrayState::Receiving, TrayState::Both] {
            assert!(state.is_active());
            assert_ne!(state.tooltip(), TrayState::Idle.tooltip());
        }
    }

    #[test]
    fn returns_to_idle_after_stop() {
        let (mut s, r) = views(true, false);
        assert_eq!(TrayState::from_views(&s, &r), TrayState::Sending);
        s.running = false;
        assert_eq!(TrayState::from_views(&s, &r), TrayState::Idle);
    }
}
