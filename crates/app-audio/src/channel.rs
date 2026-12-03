//! The lock-free link between the control side (mixer) and one tap's render callback:
//! parameters in, counters out. Only atomics, so neither side ever blocks the other.

use crate::presets::EqPreset;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

/// Shared by the mixer and one tap's render callback.
#[derive(Debug)]
pub struct TapChannel {
    /// Target linear gain as `f32` bits.
    gain_bits: AtomicU32,
    /// [`EqPreset::code`].
    preset: AtomicU8,
    /// False: the callback writes silence (while the capture permission is being probed, the
    /// app still plays itself, so the stage must not double it).
    output_enabled: AtomicBool,
    callbacks: AtomicU64,
    frames: AtomicU64,
    nonzero_frames: AtomicU64,
}

/// What the render callback reported so far.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TapStats {
    /// Render callbacks run.
    pub callbacks: u64,
    /// Frames read from the tap.
    pub frames: u64,
    /// Frames of those in blocks that held any non-zero sample.
    pub nonzero_frames: u64,
}

impl TapChannel {
    pub fn new(gain: f32, preset: EqPreset, output_enabled: bool) -> Self {
        Self {
            gain_bits: AtomicU32::new(gain.to_bits()),
            preset: AtomicU8::new(preset.code()),
            output_enabled: AtomicBool::new(output_enabled),
            callbacks: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            nonzero_frames: AtomicU64::new(0),
        }
    }

    /// Sets the target gain (linear, `>= 0`; anything else is treated as 0) and the preset.
    pub fn set_params(&self, gain: f32, preset: EqPreset) {
        let gain = if gain.is_finite() && gain > 0.0 { gain } else { 0.0 };
        self.gain_bits.store(gain.to_bits(), Ordering::Relaxed);
        self.preset.store(preset.code(), Ordering::Relaxed);
    }

    pub fn set_output_enabled(&self, enabled: bool) {
        self.output_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain_bits.load(Ordering::Relaxed))
    }

    pub fn preset(&self) -> EqPreset {
        EqPreset::from_code(self.preset.load(Ordering::Relaxed))
    }

    pub fn output_enabled(&self) -> bool {
        self.output_enabled.load(Ordering::Relaxed)
    }

    /// Render side: one callback that read `frames` frames, `nonzero` of them in blocks with
    /// signal.
    pub fn record(&self, frames: u64, nonzero: u64) {
        self.callbacks.fetch_add(1, Ordering::Relaxed);
        self.frames.fetch_add(frames, Ordering::Relaxed);
        if nonzero > 0 {
            self.nonzero_frames.fetch_add(nonzero, Ordering::Relaxed);
        }
    }

    pub fn stats(&self) -> TapStats {
        TapStats {
            callbacks: self.callbacks.load(Ordering::Relaxed),
            frames: self.frames.load(Ordering::Relaxed),
            nonzero_frames: self.nonzero_frames.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_and_counters_round_trip() {
        let channel = TapChannel::new(0.5, EqPreset::Voice, false);
        assert_eq!(channel.gain(), 0.5);
        assert_eq!(channel.preset(), EqPreset::Voice);
        assert!(!channel.output_enabled());
        channel.set_params(f32::NAN, EqPreset::Flat);
        assert_eq!(channel.gain(), 0.0, "a bad gain is silence, never a blast");
        channel.set_params(-1.0, EqPreset::Flat);
        assert_eq!(channel.gain(), 0.0);
        channel.set_output_enabled(true);
        assert!(channel.output_enabled());
        channel.record(512, 0);
        channel.record(512, 256);
        assert_eq!(channel.stats(), TapStats { callbacks: 2, frames: 1024, nonzero_frames: 256 });
    }
}
