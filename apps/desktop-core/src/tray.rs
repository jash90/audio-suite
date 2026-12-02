//! Which menu-bar icon the tray shows: idle, or a badged variant while the
//! app sends or receives. Pure state mapping, so it is tested without Tauri.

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
    /// Maps the two sides' running flags ([`crate::AppCore::activity`]).
    /// A side counts as soon as it is started, not only once audio flows,
    /// so the icon follows Start/Stop.
    pub fn from_activity((sending, receiving): (bool, bool)) -> Self {
        match (sending, receiving) {
            (false, false) => Self::Idle,
            (true, false) => Self::Sending,
            (false, true) => Self::Receiving,
            (true, true) => Self::Both,
        }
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

    #[test]
    fn follows_start_and_stop() {
        let cases = [
            ((false, false), TrayState::Idle),
            ((true, false), TrayState::Sending),
            ((false, true), TrayState::Receiving),
            ((true, true), TrayState::Both),
        ];
        for (activity, want) in cases {
            assert_eq!(TrayState::from_activity(activity), want);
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
        assert_eq!(TrayState::from_activity((true, false)), TrayState::Sending);
        assert_eq!(TrayState::from_activity((false, false)), TrayState::Idle);
    }
}
