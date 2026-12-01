//! Clean-room audio DSP for the suite (milestone M7a).
//!
//! Everything here is written from public sources only; see `docs/clean-room.md`.
//!
//! - [`Coefficients`] / [`BiquadParams`]: second-order filters from the RBJ "Audio EQ Cookbook"
//!   (W3C Working Group Note, 2021): peaking, low/high shelf, low/high pass.
//! - [`Equalizer`]: a cascade of up to [`MAX_BANDS`] biquads with smoothed coefficient updates.
//! - [`GainStage`]: a gain with one-pole smoothing (no zipper noise).
//! - [`Limiter`]: a stereo-linked lookahead peak limiter whose output never exceeds the threshold.
//!
//! Audio is interleaved stereo `f32` (`[l0, r0, l1, r1, ...]`). Filter state and gains are kept
//! in `f64`. All `process` calls are realtime-safe: they never allocate, lock, block or make
//! syscalls; every buffer is allocated in the constructor. The crate is deterministic (no clock,
//! no randomness, no I/O) and has no dependencies.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod biquad;
mod eq;
mod error;
mod gain;
mod limiter;

pub use biquad::{q_from_bandwidth_octaves, q_from_shelf_slope, BiquadParams, Coefficients, FilterKind};
pub use eq::{Equalizer, EqualizerConfig, ISO_266_OCTAVE_CENTERS_HZ, MAX_BANDS};
pub use error::DspError;
pub use gain::{GainConfig, GainStage};
pub use limiter::{Limiter, LimiterConfig};

/// Channels per frame in every `process` buffer (interleaved stereo).
pub const CHANNELS: usize = 2;

/// A realtime processor of interleaved stereo `f32` audio.
pub trait StereoProcessor {
    /// Processes `interleaved` in place. A trailing incomplete frame (odd length) is left
    /// untouched. Must not allocate, lock or block.
    fn process(&mut self, interleaved: &mut [f32]);
    /// Clears the internal signal state (filter memory, delay lines) without changing parameters.
    fn reset(&mut self);
}

/// Converts decibels to a linear amplitude factor: `10^(db / 20)`. `-inf` maps to `0.0`.
pub fn db_to_linear(db: f64) -> f64 {
    10f64.powf(db / 20.0)
}

/// Converts a linear amplitude factor to decibels: `20 * log10(linear)`. `0.0` maps to `-inf`.
pub fn linear_to_db(linear: f64) -> f64 {
    20.0 * linear.log10()
}

pub(crate) fn check_sample_rate(sample_rate: f64) -> Result<(), DspError> {
    if sample_rate.is_finite() && sample_rate > 0.0 {
        Ok(())
    } else {
        Err(DspError::InvalidSampleRate(sample_rate))
    }
}

/// One-pole smoothing coefficient for a time constant of `tau_s` seconds when stepped
/// `steps_per_second` times per second: the fraction of the remaining distance covered per step,
/// `1 - exp(-1 / (tau * rate))`. A zero time constant gives `1.0` (jump immediately).
pub(crate) fn one_pole_step(tau_s: f64, steps_per_second: f64) -> f64 {
    if tau_s <= 0.0 {
        1.0
    } else {
        1.0 - (-1.0 / (tau_s * steps_per_second)).exp()
    }
}
