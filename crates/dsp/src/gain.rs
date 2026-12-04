//! A gain stage with per-sample one-pole smoothing.

use crate::{check_sample_rate, db_to_linear, one_pole_step, DspError, StereoProcessor, CHANNELS};

/// Once the smoothed gain is this close to its target (about -180 dB of full scale) it snaps
/// onto the target, so a settled stage applies exactly the requested factor.
const SNAP_DISTANCE: f64 = 1e-9;

/// Gain stage settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GainConfig {
    /// Time constant in seconds of the one-pole gain smoother. `0.0` disables smoothing.
    pub smoothing_time_s: f64,
}

impl Default for GainConfig {
    /// 10 ms. A one-pole smoother with time constant `tau` low-passes the gain trajectory at
    /// `1 / (2 pi tau)` = 15.9 Hz, so a gain change adds no modulation sidebands in the audible
    /// range above 20 Hz (no zipper noise), and it is 99 % complete after `4.6 tau` = 46 ms.
    fn default() -> Self {
        Self { smoothing_time_s: 0.010 }
    }
}

/// A stereo gain whose changes glide exponentially (monotonically, without overshoot) to the
/// new value. Both channels always get the same factor.
#[derive(Debug, Clone)]
pub struct GainStage {
    config: GainConfig,
    step: f64,
    current: f64,
    target: f64,
}

impl GainStage {
    /// A stage that starts at `gain_db` with no ramp. `gain_db` may be `-inf` (silence).
    pub fn new(sample_rate: f64, gain_db: f64, config: GainConfig) -> Result<Self, DspError> {
        check_sample_rate(sample_rate)?;
        let t = config.smoothing_time_s;
        if !(t.is_finite() && t >= 0.0) {
            return Err(DspError::InvalidTime(t));
        }
        let gain = gain_from_db(gain_db)?;
        Ok(Self { config, step: one_pole_step(t, sample_rate), current: gain, target: gain })
    }

    /// The configuration the stage was built with.
    pub fn config(&self) -> GainConfig {
        self.config
    }

    /// Sets the target gain in dB (`-inf` mutes). On error nothing changes.
    pub fn set_gain_db(&mut self, gain_db: f64) -> Result<(), DspError> {
        self.target = gain_from_db(gain_db)?;
        Ok(())
    }

    /// Sets the target as a linear factor (finite, `>= 0`). On error nothing changes.
    pub fn set_gain_linear(&mut self, gain: f64) -> Result<(), DspError> {
        if !(gain.is_finite() && gain >= 0.0) {
            return Err(DspError::InvalidGain(gain));
        }
        self.target = gain;
        Ok(())
    }

    /// The linear factor applied to the most recent frame.
    pub fn current_gain(&self) -> f64 {
        self.current
    }

    /// The linear factor the stage is moving toward.
    pub fn target_gain(&self) -> f64 {
        self.target
    }

    /// True when the current gain equals the target.
    pub fn is_settled(&self) -> bool {
        self.current == self.target
    }

    #[inline]
    fn next_gain(&mut self) -> f64 {
        if self.current != self.target {
            let next = self.current + (self.target - self.current) * self.step;
            self.current = if (self.target - next).abs() <= SNAP_DISTANCE { self.target } else { next };
        }
        self.current
    }
}

fn gain_from_db(gain_db: f64) -> Result<f64, DspError> {
    if gain_db.is_nan() || gain_db == f64::INFINITY {
        return Err(DspError::InvalidGain(gain_db));
    }
    let gain = db_to_linear(gain_db);
    if gain.is_finite() {
        Ok(gain)
    } else {
        Err(DspError::InvalidGain(gain_db))
    }
}

impl StereoProcessor for GainStage {
    fn process(&mut self, interleaved: &mut [f32]) {
        for frame in interleaved.as_chunks_mut::<CHANNELS>().0 {
            let gain = self.next_gain();
            for sample in frame {
                *sample = (f64::from(*sample) * gain) as f32;
            }
        }
    }

    /// Jumps to the target gain.
    fn reset(&mut self) {
        self.current = self.target;
    }
}
