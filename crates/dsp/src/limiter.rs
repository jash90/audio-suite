//! A stereo-linked lookahead peak limiter.
//!
//! Design (feed-forward, sample-peak based):
//!
//! 1. For each input frame the required gain is `g_req = min(1, T / peak)`, where `peak` is the
//!    larger absolute sample of the two channels and `T` the linear threshold.
//! 2. Release: `e[n] = min(g_req[n], 1 - (1 - e[n-1]) * c)` with `c = exp(-1 / (release * fs))`.
//!    The envelope drops instantly and recovers exponentially; `e <= g_req` always.
//! 3. Attack: a sliding minimum of `e` over the last `W = lookahead + 1` frames, followed by a
//!    moving average (boxcar) over the same `W` frames. The audio is delayed by `W - 1` frames.
//!    Every value inside the average window is a minimum over a window that contains the
//!    delayed frame's own `e`, so the averaged gain is `<= g_req` of the frame it is applied to:
//!    the gain ramps down linearly over the lookahead and reaches the needed value exactly when
//!    the peak leaves the delay line. The gain changes by at most `1 / W` per frame.
//! 4. A guard takes `min(gain, T / peak)` of the delayed frame with the current threshold. With
//!    a constant threshold it changes the gain only by floating-point rounding; it matters when
//!    the threshold is lowered while louder audio is already inside the lookahead (that audio
//!    then gets a gain step instead of a ramp). [`Limiter::overshoot_corrections`] counts frames
//!    where it changed the gain by more than rounding.
//!
//! As a result, with a finite input the output never exceeds the `f32` threshold
//! ([`Limiter::threshold_linear`]) in absolute value.

use crate::{check_sample_rate, db_to_linear, DspError, StereoProcessor, CHANNELS};

/// Longest accepted lookahead; it bounds the memory allocated by the constructor.
const MAX_LOOKAHEAD_S: f64 = 1.0;

/// Limiter settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterConfig {
    /// Ceiling for sample peaks in dBFS (`0.0` = full scale, `1.0` in `f32`). Must be finite.
    pub threshold_db: f64,
    /// Lookahead (= attack ramp length = added latency) in seconds, `0.0..=1.0`.
    pub lookahead_s: f64,
    /// Release time constant in seconds (time to recover 63 % of a gain reduction), `>= 0`.
    pub release_s: f64,
}

impl Default for LimiterConfig {
    /// Neutral defaults, derived rather than copied (see `docs/clean-room.md`):
    /// - `threshold_db = 0.0`: only samples that would exceed digital full scale (and clip in a
    ///   fixed-point conversion) are touched; anything quieter passes bit-exactly.
    /// - `lookahead_s = 0.005`: the attack ramp lasts at least one full period of every
    ///   frequency above 200 Hz, so the gain ramp is not a step on those waveforms, while the
    ///   added latency (240 frames at 48 kHz) stays small next to a network jitter buffer.
    /// - `release_s = 0.050`: the recovery is band-limited to `1 / (2 pi 0.05)` = 3.2 Hz,
    ///   well below the audible range, and 99 % complete after 230 ms.
    fn default() -> Self {
        Self { threshold_db: 0.0, lookahead_s: 0.005, release_s: 0.050 }
    }
}

/// See the module documentation for the design.
#[derive(Debug, Clone)]
pub struct Limiter {
    config: LimiterConfig,
    threshold: f32,
    release_coeff: f64,
    /// Window length `W` in frames (lookahead + 1).
    window: usize,
    /// Ring position shared by the delay line, the peaks and the boxcar values.
    pos: usize,
    /// Delayed interleaved frames (`W` frames).
    delay: Box<[f32]>,
    /// Peak magnitude of each delayed frame.
    peaks: Box<[f32]>,
    /// Release envelope `e[n-1]`.
    envelope: f64,
    /// Monotonic deque for the sliding minimum: values and frame indices, ring of `W` slots.
    min_values: Box<[f64]>,
    min_frames: Box<[u64]>,
    min_head: usize,
    min_len: usize,
    /// Boxcar ring of sliding-minimum values and their running sum.
    box_values: Box<[f64]>,
    box_sum: f64,
    frame: u64,
    last_gain: f64,
    corrections: u64,
}

impl Limiter {
    /// Allocates all buffers for the configured lookahead.
    pub fn new(sample_rate: f64, config: LimiterConfig) -> Result<Self, DspError> {
        check_sample_rate(sample_rate)?;
        let threshold = threshold_from_db(config.threshold_db)?;
        let look = config.lookahead_s;
        if !(look.is_finite() && (0.0..=MAX_LOOKAHEAD_S).contains(&look)) {
            return Err(DspError::InvalidTime(look));
        }
        let release = config.release_s;
        if !(release.is_finite() && release >= 0.0) {
            return Err(DspError::InvalidTime(release));
        }
        let release_coeff = if release == 0.0 { 0.0 } else { (-1.0 / (release * sample_rate)).exp() };
        let window = (look * sample_rate).round() as usize + 1;
        let mut limiter = Self {
            config,
            threshold,
            release_coeff,
            window,
            pos: 0,
            delay: vec![0.0; window * CHANNELS].into_boxed_slice(),
            peaks: vec![0.0; window].into_boxed_slice(),
            envelope: 1.0,
            min_values: vec![1.0; window].into_boxed_slice(),
            min_frames: vec![0; window].into_boxed_slice(),
            min_head: 0,
            min_len: 0,
            box_values: vec![1.0; window].into_boxed_slice(),
            box_sum: window as f64,
            frame: 0,
            last_gain: 1.0,
            corrections: 0,
        };
        limiter.reset();
        Ok(limiter)
    }

    /// The configuration, with the threshold last set through [`Limiter::set_threshold_db`].
    pub fn config(&self) -> LimiterConfig {
        self.config
    }

    /// Added latency in frames: the output is the input delayed by this much (lookahead).
    pub fn latency_frames(&self) -> usize {
        self.window - 1
    }

    /// The linear ceiling as `f32`; no output sample's magnitude exceeds it.
    pub fn threshold_linear(&self) -> f32 {
        self.threshold
    }

    /// Changes the threshold while running. On error nothing changes. Never allocates.
    pub fn set_threshold_db(&mut self, threshold_db: f64) -> Result<(), DspError> {
        self.threshold = threshold_from_db(threshold_db)?;
        self.config.threshold_db = threshold_db;
        Ok(())
    }

    /// The gain applied to the most recent output frame.
    pub fn last_gain(&self) -> f64 {
        self.last_gain
    }

    /// Frames where the guard (step 4 of the design) lowered the gain by more than rounding.
    pub fn overshoot_corrections(&self) -> u64 {
        self.corrections
    }

    #[inline]
    fn required_gain(&self, peak: f32) -> f64 {
        if peak > self.threshold {
            f64::from(self.threshold) / f64::from(peak)
        } else {
            1.0
        }
    }

    /// Pushes `value` for frame `frame` and returns the minimum over the last `W` frames.
    #[inline]
    fn sliding_min(&mut self, value: f64, frame: u64) -> f64 {
        let w = self.window;
        // Expire entries older than the window first, so at most W - 1 remain before the push
        // and the ring of W slots never overflows (a rising envelope keeps every entry).
        while self.min_len > 0 && frame - self.min_frames[self.min_head] >= w as u64 {
            self.min_head = (self.min_head + 1) % w;
            self.min_len -= 1;
        }
        while self.min_len > 0 && self.min_values[(self.min_head + self.min_len - 1) % w] >= value {
            self.min_len -= 1;
        }
        let back = (self.min_head + self.min_len) % w;
        self.min_values[back] = value;
        self.min_frames[back] = frame;
        self.min_len += 1;
        self.min_values[self.min_head]
    }
}

fn threshold_from_db(threshold_db: f64) -> Result<f32, DspError> {
    let linear = db_to_linear(threshold_db) as f32;
    if threshold_db.is_finite() && linear.is_finite() && linear > 0.0 {
        Ok(linear)
    } else {
        Err(DspError::InvalidGain(threshold_db))
    }
}

impl StereoProcessor for Limiter {
    fn process(&mut self, interleaved: &mut [f32]) {
        let w = self.window;
        for frame in interleaved.as_chunks_mut::<CHANNELS>().0 {
            let peak = frame[0].abs().max(frame[1].abs());
            let required = self.required_gain(peak);
            let released = 1.0 - (1.0 - self.envelope) * self.release_coeff;
            self.envelope = required.min(released);
            let held = self.sliding_min(self.envelope, self.frame);
            self.box_sum += held - self.box_values[self.pos];
            self.box_values[self.pos] = held;
            let smoothed = (self.box_sum / w as f64).min(1.0);

            // Write the new frame, then read the oldest one (W - 1 frames ago).
            let write = self.pos * CHANNELS;
            self.delay[write..write + CHANNELS].copy_from_slice(frame);
            self.peaks[self.pos] = peak;
            let read_slot = (self.pos + 1) % w;
            let guard = self.required_gain(self.peaks[read_slot]);
            if guard < smoothed * (1.0 - 1e-9) {
                self.corrections += 1;
            }
            let gain = smoothed.min(guard);
            let read = read_slot * CHANNELS;
            for (out, delayed) in frame.iter_mut().zip(&self.delay[read..read + CHANNELS]) {
                *out = (f64::from(*delayed) * gain) as f32;
            }
            self.last_gain = gain;

            self.frame += 1;
            self.pos = read_slot;
            if self.pos == 0 {
                // Re-sum once per window so rounding in the running sum cannot accumulate.
                self.box_sum = self.box_values.iter().sum();
            }
        }
    }

    /// Clears the delay line and gain state (the output restarts with `latency_frames` zeros).
    fn reset(&mut self) {
        self.pos = 0;
        self.delay.fill(0.0);
        self.peaks.fill(0.0);
        self.envelope = 1.0;
        self.min_head = 0;
        self.min_len = 0;
        self.box_values.fill(1.0);
        self.box_sum = self.window as f64;
        self.frame = 0;
        self.last_gain = 1.0;
        self.corrections = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The monotonic deque against a brute-force minimum, on rising, falling and
    /// pseudo-random sequences (a rising run is what once overflowed the ring).
    #[test]
    fn sliding_min_matches_brute_force() {
        for lookahead_frames in [0usize, 1, 2, 5, 31] {
            let config = LimiterConfig { lookahead_s: lookahead_frames as f64 / 1000.0, ..LimiterConfig::default() };
            let mut lim = Limiter::new(1000.0, config).unwrap();
            let w = lim.window;
            assert_eq!(w, lookahead_frames + 1);
            let mut seed = 12345u64;
            let values: Vec<f64> = (0..2000)
                .map(|n| match (n / 200) % 3 {
                    0 => n as f64,
                    1 => -(n as f64),
                    _ => {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 40) as f64
                    }
                })
                .collect();
            for (n, &v) in values.iter().enumerate() {
                let got = lim.sliding_min(v, n as u64);
                let want = values[n.saturating_sub(w - 1)..=n].iter().copied().fold(f64::INFINITY, f64::min);
                assert_eq!(got, want, "w={w} n={n}");
            }
        }
    }
}
