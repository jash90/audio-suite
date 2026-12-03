//! EQ presets for the per-app stage.
//!
//! Every band uses a filter shape from the RBJ "Audio EQ Cookbook" as implemented in `crates/dsp`.
//! The frequencies, gains and Q values below were chosen for this project as round numbers
//! (see `docs/clean-room.md`, M7b). They are not copied from any other product.
//!
//! - Shelves use `Q = 1/sqrt(2)`, the cookbook's shelf slope `S = 1` (the steepest shelf
//!   without overshoot).
//! - One-octave peaking bands use `Q = sqrt(2)`. The cookbook's bandwidth relation gives
//!   `Q = 1 / (2 sinh(ln(2)/2 * BW))`, which is 1.4142 for `BW = 1` (checked in a test).

use dsp::{BiquadParams, FilterKind};
use std::f64::consts::{FRAC_1_SQRT_2, SQRT_2};

/// A named EQ setting for one app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum EqPreset {
    /// No filtering.
    #[default]
    Flat,
    /// Low shelf +6 dB at 110 Hz: more low end on small speakers.
    BassBoost,
    /// High pass at 120 Hz: removes rumble and the boom small speakers cannot play.
    BassCut,
    /// High shelf +5 dB at 6 kHz: more air and detail.
    TrebleBoost,
    /// High pass at 100 Hz plus a one-octave +4 dB peak at 3 kHz: speech clarity.
    Voice,
    /// Low shelf +5 dB at 100 Hz and high shelf +3 dB at 7 kHz: fuller sound at low volume.
    Loudness,
}

const fn band(kind: FilterKind, frequency_hz: f64, q: f64, gain_db: f64) -> BiquadParams {
    BiquadParams { kind, frequency_hz, q, gain_db }
}

const BASS_BOOST: [BiquadParams; 1] = [band(FilterKind::LowShelf, 110.0, FRAC_1_SQRT_2, 6.0)];
const BASS_CUT: [BiquadParams; 1] = [band(FilterKind::HighPass, 120.0, FRAC_1_SQRT_2, 0.0)];
const TREBLE_BOOST: [BiquadParams; 1] = [band(FilterKind::HighShelf, 6000.0, FRAC_1_SQRT_2, 5.0)];
const VOICE: [BiquadParams; 2] =
    [band(FilterKind::HighPass, 100.0, FRAC_1_SQRT_2, 0.0), band(FilterKind::Peaking, 3000.0, SQRT_2, 4.0)];
const LOUDNESS: [BiquadParams; 2] =
    [band(FilterKind::LowShelf, 100.0, FRAC_1_SQRT_2, 5.0), band(FilterKind::HighShelf, 7000.0, FRAC_1_SQRT_2, 3.0)];

/// The most bands any preset uses.
pub const MAX_PRESET_BANDS: usize = 2;

impl EqPreset {
    /// Every preset, in menu order.
    pub const ALL: [EqPreset; 6] = [
        EqPreset::Flat,
        EqPreset::BassBoost,
        EqPreset::BassCut,
        EqPreset::TrebleBoost,
        EqPreset::Voice,
        EqPreset::Loudness,
    ];

    /// Stable identifier (settings file, UI).
    pub fn id(self) -> &'static str {
        match self {
            EqPreset::Flat => "flat",
            EqPreset::BassBoost => "bass_boost",
            EqPreset::BassCut => "bass_cut",
            EqPreset::TrebleBoost => "treble_boost",
            EqPreset::Voice => "voice",
            EqPreset::Loudness => "loudness",
        }
    }

    /// Menu label.
    pub fn label(self) -> &'static str {
        match self {
            EqPreset::Flat => "Flat",
            EqPreset::BassBoost => "Bass boost",
            EqPreset::BassCut => "Bass cut",
            EqPreset::TrebleBoost => "Treble boost",
            EqPreset::Voice => "Voice",
            EqPreset::Loudness => "Loudness",
        }
    }

    /// The preset with identifier `id`.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    /// Compact code for the lock-free hand-over to the render thread.
    pub fn code(self) -> u8 {
        Self::ALL.iter().position(|p| *p == self).unwrap_or(0) as u8
    }

    /// The preset for [`EqPreset::code`]; unknown codes are [`EqPreset::Flat`].
    pub fn from_code(code: u8) -> Self {
        Self::ALL.get(usize::from(code)).copied().unwrap_or_default()
    }

    /// The bands, at most [`MAX_PRESET_BANDS`].
    pub fn bands(self) -> &'static [BiquadParams] {
        match self {
            EqPreset::Flat => &[],
            EqPreset::BassBoost => &BASS_BOOST,
            EqPreset::BassCut => &BASS_CUT,
            EqPreset::TrebleBoost => &TREBLE_BOOST,
            EqPreset::Voice => &VOICE,
            EqPreset::Loudness => &LOUDNESS,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsp::{q_from_bandwidth_octaves, q_from_shelf_slope, Equalizer, EqualizerConfig};

    #[test]
    fn ids_and_codes_round_trip() {
        for preset in EqPreset::ALL {
            assert_eq!(EqPreset::from_id(preset.id()), Some(preset));
            assert_eq!(EqPreset::from_code(preset.code()), preset);
            assert!(preset.bands().len() <= MAX_PRESET_BANDS);
        }
        assert_eq!(EqPreset::from_id("unknown"), None);
        assert_eq!(EqPreset::from_code(200), EqPreset::Flat);
    }

    #[test]
    fn q_values_follow_the_cookbook_relations() {
        assert!((q_from_bandwidth_octaves(1.0).unwrap() - SQRT_2).abs() < 1e-3);
        assert!((q_from_shelf_slope(6.0, 1.0).unwrap() - FRAC_1_SQRT_2).abs() < 1e-9);
    }

    /// Every preset is valid from 16 kHz (a Bluetooth headset in its call profile) to 192 kHz.
    #[test]
    fn presets_are_valid_at_common_sample_rates() {
        for rate in [16_000.0, 22_050.0, 44_100.0, 48_000.0, 96_000.0, 192_000.0] {
            for preset in EqPreset::ALL {
                for band in preset.bands() {
                    band.validate(rate).unwrap_or_else(|e| panic!("{} at {rate}: {e}", preset.id()));
                }
            }
        }
    }

    /// The presets do what their docs say (magnitude at a few probe frequencies).
    #[test]
    fn presets_shape_the_response_as_described() {
        let fs = 48_000.0;
        let db = |preset: EqPreset, f: f64| {
            let mut eq = Equalizer::new(fs, EqualizerConfig::default()).unwrap();
            for (i, b) in preset.bands().iter().enumerate() {
                eq.set_band(i, Some(*b)).unwrap();
            }
            eq.settle();
            20.0 * eq.magnitude(f).log10()
        };
        assert!(db(EqPreset::Flat, 1000.0).abs() < 1e-6);
        assert!(db(EqPreset::BassBoost, 30.0) > 5.5 && db(EqPreset::BassBoost, 5000.0).abs() < 0.2);
        assert!(db(EqPreset::BassCut, 30.0) < -20.0 && db(EqPreset::BassCut, 2000.0).abs() < 0.2);
        assert!(db(EqPreset::TrebleBoost, 15_000.0) > 4.0 && db(EqPreset::TrebleBoost, 200.0).abs() < 0.2);
        assert!((db(EqPreset::Voice, 3000.0) - 4.0).abs() < 0.2 && db(EqPreset::Voice, 40.0) < -10.0);
        assert!(db(EqPreset::Loudness, 40.0) > 4.0 && db(EqPreset::Loudness, 15_000.0) > 2.0);
        assert!(db(EqPreset::Loudness, 1000.0).abs() < 1.0);
    }
}
