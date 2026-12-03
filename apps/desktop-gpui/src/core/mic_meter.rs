//! The Talk through iPhone level meter: whether it shows and what it reads.
//! The level is not in the snapshot (it changes ten times a second); the
//! meter form polls [`crate::core::backend::Backend::mic_level`] only while
//! [`meter_visible`] says so and the window is open.

use std::time::Duration;

use crate::core::view_model::Snapshot;

/// How often a shown meter reads the level.
pub const METER_POLL: Duration = Duration::from_millis(100);
/// The meter's range in dBFS (Swift `MicLevelBar`).
pub const METER_FLOOR_DB: f32 = -60.0;

/// Mic audio arrives from a phone: the meter shows.
pub fn meter_visible(snapshot: &Snapshot) -> bool {
    snapshot.ui.sender.running && snapshot.ui.mic.meter
}

#[derive(Clone, Debug, PartialEq)]
pub struct MeterVm {
    pub db: f32,
    /// 0 ..= 1, the bar's fill.
    pub fraction: f32,
    /// "−24 dB", the accessible value.
    pub text: String,
}

pub fn meter_vm(db: f32) -> MeterVm {
    let db = if db.is_finite() {
        db.clamp(METER_FLOOR_DB, 0.0).round()
    } else {
        METER_FLOOR_DB
    };
    MeterVm {
        db,
        fraction: (db - METER_FLOOR_DB) / -METER_FLOOR_DB,
        text: format!("{db:.0} dB").replace('-', "−"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::view_model::tests::rich_snapshot;

    #[test]
    fn the_meter_maps_dbfs_to_a_fill() {
        assert_eq!(meter_vm(-60.0).fraction, 0.0);
        assert_eq!(meter_vm(0.0).fraction, 1.0);
        assert_eq!(meter_vm(-30.4).fraction, 0.5);
        assert_eq!(meter_vm(-30.4).text, "−30 dB");
        assert_eq!(meter_vm(-90.0).db, -60.0);
        assert_eq!(meter_vm(f32::NAN).db, -60.0);
    }

    #[test]
    fn the_meter_shows_only_while_mic_audio_arrives() {
        let mut s = rich_snapshot();
        assert!(!meter_visible(&s));
        s.ui.mic.meter = true;
        assert!(meter_visible(&s));
        s.ui.sender.running = false;
        assert!(!meter_visible(&s), "nothing after the sender stops");
    }
}
