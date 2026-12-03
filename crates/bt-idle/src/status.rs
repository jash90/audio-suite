//! What a host shows about the idle countdown (the tray's menu line, a CLI log): a plain value
//! the listener loop publishes, with no platform code in it.

/// Where the countdown stands.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IdlePhase {
    /// The loop has not made its first pass yet.
    #[default]
    Starting,
    /// A Bluetooth output is playing: no countdown.
    Playing,
    /// Silence: the idle timer is running.
    Counting,
    /// The idle timer ran out: the pre-disconnect grace window (playback cancels it).
    Grace,
    /// No countdown: no monitored device is connected, or the loop waits for playback after its
    /// own disconnect.
    NoCountdown,
}

impl IdlePhase {
    /// Maps the controller's three flags (`is_audio_playing`, `in_grace_period`,
    /// `idle_started_at().is_some()`), in the order the controller checks them.
    pub fn from_flags(playing: bool, grace: bool, idle_started: bool) -> Self {
        match (playing, grace, idle_started) {
            (true, _, _) => Self::Playing,
            (false, true, _) => Self::Grace,
            (false, false, true) => Self::Counting,
            (false, false, false) => Self::NoCountdown,
        }
    }
}

/// One published snapshot of the listener.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct IdleStatus {
    pub phase: IdlePhase,
    /// Names of the monitored, connected Bluetooth audio devices (what the countdown will
    /// disconnect).
    pub devices: Vec<String>,
    /// Seconds until the disconnect (idle timer or grace window), while counting.
    pub remaining_seconds: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phase_follows_the_controller_flag_order() {
        assert_eq!(IdlePhase::from_flags(true, true, true), IdlePhase::Playing);
        assert_eq!(IdlePhase::from_flags(false, true, true), IdlePhase::Grace);
        assert_eq!(IdlePhase::from_flags(false, false, true), IdlePhase::Counting);
        assert_eq!(IdlePhase::from_flags(false, false, false), IdlePhase::NoCountdown);
    }
}
