//! "Talk through iPhone" on the Send tab (Swift `MicMenuSection`): the
//! mic's status line and the level meter of what the call hears.

use bridge_engine::sender_mic::{MicReport, MicStatus};
use serde::Serialize;

/// The phone mic section. Shown while a sender with a mic system runs
/// (macOS).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MicView {
    pub available: bool,
    /// "Mic: off", "Mic: in use by a call — …", "Mic: <phone> sending", …
    pub text: String,
    /// `off`, `waiting`, `live`, `muted` or `error` (the dot's color).
    pub tone: String,
    /// Mic audio arrives: show the level meter (polled with `get_mic_level`).
    pub meter: bool,
    pub note: Option<String>,
}

/// The meter: RMS level in dBFS (−60…0) and the bar's fill (0…1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MicLevelView {
    pub db: f64,
    pub fraction: f64,
}

/// Swift `MicLevelBar`: RMS mapped to dBFS, −60 dB empty, 0 dB full.
pub fn mic_level_view(level: f32) -> MicLevelView {
    let db = if level > 0.0 { (20.0 * f64::from(level).log10()).max(-60.0) } else { -60.0 };
    MicLevelView { db: db.round(), fraction: ((db + 60.0) / 60.0).clamp(0.0, 1.0) }
}

/// The section from the sender's mic report (`None`: no sender, or one
/// without a mic system).
pub fn mic_view(report: Option<&MicReport>) -> MicView {
    let Some(report) = report else { return MicView::default() };
    let tone = match &report.status {
        MicStatus::DriverMissing => "error",
        MicStatus::Off => "off",
        MicStatus::InUse { .. } => "waiting",
        MicStatus::Live { muted: true, .. } => "muted",
        MicStatus::Live { muted: false, .. } => "live",
    };
    let note = if report.status == MicStatus::DriverMissing {
        Some("The installed driver has no iPhone Mic yet: install the updated driver (top of this tab).".to_owned())
    } else if let Some(error) = &report.feeder_error {
        Some(format!("The mic feed could not start: {error}."))
    } else if report.status == MicStatus::Off {
        Some("Pick \"iPhone Mic (Mac Audio Bridge)\" as the microphone in a call app; turn on Talk through iPhone on the phone.".to_owned())
    } else {
        None
    };
    MicView {
        available: true,
        text: report.status.text(),
        tone: tone.to_owned(),
        meter: matches!(report.status, MicStatus::Live { .. }),
        note,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(status: MicStatus) -> MicReport {
        MicReport { status, ..Default::default() }
    }

    #[test]
    fn each_status_has_its_line_tone_and_meter() {
        assert_eq!(mic_view(None), MicView::default());
        let cases = [
            (MicStatus::DriverMissing, "Mic: needs the updated driver", "error", false),
            (MicStatus::Off, "Mic: off", "off", false),
            (
                MicStatus::InUse { waiting_for: "stream to an iPhone to use its mic".into() },
                "Mic: in use by a call — stream to an iPhone to use its mic",
                "waiting",
                false,
            ),
            (
                MicStatus::InUse { waiting_for: "turn on Talk through iPhone on the phone".into() },
                "Mic: in use by a call — turn on Talk through iPhone on the phone",
                "waiting",
                false,
            ),
            (
                MicStatus::InUse { waiting_for: "waiting for the iPhone".into() },
                "Mic: in use by a call — waiting for the iPhone",
                "waiting",
                false,
            ),
            (MicStatus::Live { phone: "Kasia's iPhone".into(), muted: false }, "Mic: Kasia's iPhone sending", "live", true),
            (MicStatus::Live { phone: "Kasia's iPhone".into(), muted: true }, "Mic: Kasia's iPhone is muted", "muted", true),
        ];
        for (status, text, tone, meter) in cases {
            let view = mic_view(Some(&report(status)));
            assert!(view.available);
            assert_eq!((view.text.as_str(), view.tone.as_str(), view.meter), (text, tone, meter));
        }
    }

    #[test]
    fn notes_explain_the_driver_the_feeder_and_how_to_start() {
        let missing = mic_view(Some(&report(MicStatus::DriverMissing)));
        assert!(missing.note.unwrap().contains("install the updated driver"));
        let failed = MicReport {
            status: MicStatus::InUse { waiting_for: "waiting for the iPhone".into() },
            feeder_error: Some("the device dev.jash90.MacAudioBridge.MicFeed is missing (an older driver?)".into()),
            ..Default::default()
        };
        assert_eq!(
            mic_view(Some(&failed)).note.as_deref(),
            Some("The mic feed could not start: the device dev.jash90.MacAudioBridge.MicFeed is missing (an older driver?).")
        );
        assert!(mic_view(Some(&report(MicStatus::Off))).note.unwrap().contains("iPhone Mic (Mac Audio Bridge)"));
        let live = MicStatus::Live { phone: "P".into(), muted: false };
        assert_eq!(mic_view(Some(&report(live))).note, None);
    }

    #[test]
    fn the_meter_maps_rms_to_minus_sixty_to_zero_db() {
        assert_eq!(mic_level_view(0.0), MicLevelView { db: -60.0, fraction: 0.0 });
        assert_eq!(mic_level_view(1.0), MicLevelView { db: 0.0, fraction: 1.0 });
        let half = mic_level_view(0.1);
        assert_eq!(half.db, -20.0);
        assert!((half.fraction - 40.0 / 60.0).abs() < 1e-6);
        assert_eq!(mic_level_view(1e-6), MicLevelView { db: -60.0, fraction: 0.0 });
        assert_eq!(mic_level_view(2.0).fraction, 1.0);
    }
}
