//! Shared test helpers: signal generators, sine-amplitude measurement and the cookbook's analog
//! prototypes evaluated through the bilinear transform (an independent reference for |H|).
#![allow(dead_code)]

use dsp::FilterKind;
use std::f64::consts::PI;

pub const FS: f64 = 48_000.0;

/// Interleaved stereo sine: `freq_l` on the left, `freq_r` on the right, both at `amp`.
pub fn stereo_sine(freq_l: f64, freq_r: f64, amp: f64, fs: f64, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * 2);
    for n in 0..frames {
        let t = n as f64 / fs;
        out.push((amp * (2.0 * PI * freq_l * t).sin()) as f32);
        out.push((amp * (2.0 * PI * freq_r * t).sin()) as f32);
    }
    out
}

/// One channel (`0` = left) of an interleaved buffer.
pub fn channel(interleaved: &[f32], ch: usize) -> Vec<f64> {
    interleaved.iter().skip(ch).step_by(2).map(|&s| f64::from(s)).collect()
}

/// Amplitude of the `freq` component of `x` by projection onto sin and cos. Exact for a pure
/// sinusoid when `x` spans an integer number of cycles.
pub fn sine_amplitude(x: &[f64], freq: f64, fs: f64) -> f64 {
    let (mut s, mut c) = (0.0, 0.0);
    for (n, &v) in x.iter().enumerate() {
        let w = 2.0 * PI * freq * n as f64 / fs;
        s += v * w.sin();
        c += v * w.cos();
    }
    2.0 * s.hypot(c) / x.len() as f64
}

pub fn db(x: f64) -> f64 {
    20.0 * x.log10()
}

#[derive(Clone, Copy, Debug)]
pub struct C(pub f64, pub f64);

impl C {
    pub fn add(self, o: C) -> C {
        C(self.0 + o.0, self.1 + o.1)
    }
    pub fn mul(self, o: C) -> C {
        C(self.0 * o.0 - self.1 * o.1, self.0 * o.1 + self.1 * o.0)
    }
    pub fn scale(self, k: f64) -> C {
        C(self.0 * k, self.1 * k)
    }
    pub fn div(self, o: C) -> C {
        let d = o.0 * o.0 + o.1 * o.1;
        C((self.0 * o.0 + self.1 * o.1) / d, (self.1 * o.0 - self.0 * o.1) / d)
    }
    pub fn abs(self) -> f64 {
        self.0.hypot(self.1)
    }
}

/// The cookbook's analog prototype `H(s)` (normalised so that `s = j` is `f0`) for `kind`.
pub fn analog_prototype(kind: FilterKind, q: f64, gain_db: f64, s: C) -> C {
    let a = 10f64.powf(gain_db / 40.0);
    let one = C(1.0, 0.0);
    let s2 = s.mul(s);
    match kind {
        FilterKind::LowPass => one.div(s2.add(s.scale(1.0 / q)).add(one)),
        FilterKind::HighPass => s2.div(s2.add(s.scale(1.0 / q)).add(one)),
        FilterKind::Peaking => s2.add(s.scale(a / q)).add(one).div(s2.add(s.scale(1.0 / (a * q))).add(one)),
        FilterKind::LowShelf => {
            let k = a.sqrt() / q;
            s2.add(s.scale(k)).add(C(a, 0.0)).div(s2.scale(a).add(s.scale(k)).add(one)).scale(a)
        }
        FilterKind::HighShelf => {
            let k = a.sqrt() / q;
            s2.scale(a).add(s.scale(k)).add(one).div(s2.add(s.scale(k)).add(C(a, 0.0))).scale(a)
        }
    }
}

/// The digital response the cookbook's bilinear transform should produce: the analog prototype
/// at `s = j * tan(pi f / fs) / tan(pi f0 / fs)` (BLT prewarped so that `f0` maps to `s = j`).
pub fn blt_reference(kind: FilterKind, f0: f64, q: f64, gain_db: f64, f: f64, fs: f64) -> C {
    let omega = (PI * f / fs).tan() / (PI * f0 / fs).tan();
    analog_prototype(kind, q, gain_db, C(0.0, omega))
}

/// A small deterministic pseudo-random generator (64-bit LCG, Knuth's MMIX constants).
pub struct Lcg(pub u64);

impl Lcg {
    /// Uniform in `[-1, 1)`.
    pub fn next_bipolar(&mut self) -> f64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
    }
}
