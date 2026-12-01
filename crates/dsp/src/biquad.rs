//! Second-order sections from the RBJ "Audio EQ Cookbook"
//! (W3C Working Group Note 08 June 2021, <https://www.w3.org/TR/audio-eq-cookbook/>, section 2
//! "Biquad Filter Formulae"). Coefficients are computed in `f64` and normalised so that `a0 = 1`.

use crate::{check_sample_rate, DspError};
use std::f64::consts::{LN_2, PI};

/// The cookbook filter shapes implemented here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterKind {
    /// `peakingEQ`: `gain_db` at `frequency_hz`, 0 dB far from it.
    Peaking,
    /// `lowShelf`: `gain_db` below the shelf, 0 dB above; `gain_db / 2` at `frequency_hz`.
    LowShelf,
    /// `highShelf`: 0 dB below the shelf, `gain_db` above; `gain_db / 2` at `frequency_hz`.
    HighShelf,
    /// `LPF`: second-order low pass, magnitude `Q` at `frequency_hz`. `gain_db` is ignored.
    LowPass,
    /// `HPF`: second-order high pass, magnitude `Q` at `frequency_hz`. `gain_db` is ignored.
    HighPass,
}

/// User parameters of one biquad (cookbook "user defined parameters", `Q` case).
///
/// For shelves, `q` is the cookbook's shelf `Q`; use [`q_from_shelf_slope`] to set it from the
/// shelf slope `S` instead. `S = 1` (steepest monotonic shelf) is exactly `Q = 1/sqrt(2)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BiquadParams {
    /// Filter shape.
    pub kind: FilterKind,
    /// Centre, corner or shelf-midpoint frequency `f0` in Hz; must be in `(0, sample_rate / 2)`.
    pub frequency_hz: f64,
    /// Quality factor; finite and `> 0`.
    pub q: f64,
    /// `dBgain` for peaking and shelf filters; must be finite. Ignored by low and high pass.
    pub gain_db: f64,
}

/// Neutral default `Q`: `1/sqrt(2)`. It makes the low and high pass maximally flat
/// (Butterworth) and equals shelf slope `S = 1` for the shelves.
pub(crate) const NEUTRAL_Q: f64 = std::f64::consts::FRAC_1_SQRT_2;

impl Default for BiquadParams {
    /// A 0 dB peaking filter at 1 kHz with `Q = 1/sqrt(2)`. With `A = 1` the cookbook numerator
    /// equals the denominator, so `H(z) = 1` (a "wire", up to `f64` rounding) whatever `f0` and
    /// `Q` are.
    fn default() -> Self {
        Self { kind: FilterKind::Peaking, frequency_hz: 1000.0, q: NEUTRAL_Q, gain_db: 0.0 }
    }
}

impl BiquadParams {
    /// Checks the parameters against `sample_rate` without computing coefficients.
    pub fn validate(&self, sample_rate: f64) -> Result<(), DspError> {
        check_sample_rate(sample_rate)?;
        let f0 = self.frequency_hz;
        if !(f0.is_finite() && f0 > 0.0 && f0 < sample_rate / 2.0) {
            return Err(DspError::InvalidFrequency { frequency_hz: f0, sample_rate });
        }
        if !(self.q.is_finite() && self.q > 0.0) {
            return Err(DspError::InvalidQ(self.q));
        }
        let uses_gain = matches!(self.kind, FilterKind::Peaking | FilterKind::LowShelf | FilterKind::HighShelf);
        if uses_gain && !self.gain_db.is_finite() {
            return Err(DspError::InvalidGain(self.gain_db));
        }
        Ok(())
    }
}

/// Normalised biquad coefficients: `H(z) = (b0 + b1 z^-1 + b2 z^-2) / (1 + a1 z^-1 + a2 z^-2)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Coefficients {
    /// Feed-forward coefficient for `x[n]`.
    pub b0: f64,
    /// Feed-forward coefficient for `x[n-1]`.
    pub b1: f64,
    /// Feed-forward coefficient for `x[n-2]`.
    pub b2: f64,
    /// Feedback coefficient for `y[n-1]` (sign as in the denominator).
    pub a1: f64,
    /// Feedback coefficient for `y[n-2]` (sign as in the denominator).
    pub a2: f64,
}

impl Coefficients {
    /// The identity filter `H(z) = 1`.
    pub const IDENTITY: Self = Self { b0: 1.0, b1: 0.0, b2: 0.0, a1: 0.0, a2: 0.0 };

    /// Cookbook coefficients for `params` at `sample_rate`, divided by `a0`.
    pub fn from_params(params: &BiquadParams, sample_rate: f64) -> Result<Self, DspError> {
        params.validate(sample_rate)?;
        let w0 = 2.0 * PI * params.frequency_hz / sample_rate;
        let (sin_w0, cos_w0) = w0.sin_cos();
        let alpha = sin_w0 / (2.0 * params.q);
        // A = 10^(dBgain / 40), so A^2 is the linear gain.
        let a = 10f64.powf(params.gain_db / 40.0);
        let (b0, b1, b2, a0, a1, a2) = match params.kind {
            FilterKind::LowPass => {
                let b1 = 1.0 - cos_w0;
                (b1 / 2.0, b1, b1 / 2.0, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha)
            }
            FilterKind::HighPass => {
                let b0 = (1.0 + cos_w0) / 2.0;
                (b0, -(1.0 + cos_w0), b0, 1.0 + alpha, -2.0 * cos_w0, 1.0 - alpha)
            }
            FilterKind::Peaking => (
                1.0 + alpha * a,
                -2.0 * cos_w0,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos_w0,
                1.0 - alpha / a,
            ),
            FilterKind::LowShelf => {
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
            FilterKind::HighShelf => {
                let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                    (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
                )
            }
        };
        Ok(Self { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0 })
    }

    /// The frequency response `H(e^jw)` at `frequency_hz`, as `(re, im)`.
    pub fn response(&self, frequency_hz: f64, sample_rate: f64) -> (f64, f64) {
        let w = 2.0 * PI * frequency_hz / sample_rate;
        // z^-1 = e^-jw, z^-2 = e^-2jw.
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        let num = (self.b0 + self.b1 * c1 + self.b2 * c2, -(self.b1 * s1 + self.b2 * s2));
        let den = (1.0 + self.a1 * c1 + self.a2 * c2, -(self.a1 * s1 + self.a2 * s2));
        let den_sq = den.0 * den.0 + den.1 * den.1;
        (
            (num.0 * den.0 + num.1 * den.1) / den_sq,
            (num.1 * den.0 - num.0 * den.1) / den_sq,
        )
    }

    /// `|H(e^jw)|` at `frequency_hz`.
    pub fn magnitude(&self, frequency_hz: f64, sample_rate: f64) -> f64 {
        let (re, im) = self.response(frequency_hz, sample_rate);
        re.hypot(im)
    }

    /// True when both poles are strictly inside the unit circle: `|a2| < 1` and `|a1| < 1 + a2`
    /// (the second-order stability triangle). The triangle is convex, so any convex combination
    /// of stable coefficient sets is stable too; [`crate::Equalizer`] relies on that while it
    /// interpolates between coefficient sets.
    pub fn is_stable(&self) -> bool {
        self.a2.abs() < 1.0 && self.a1.abs() < 1.0 + self.a2
    }

    /// `self + (target - self) * t`, element-wise.
    pub(crate) fn lerp(&self, target: &Self, t: f64) -> Self {
        Self {
            b0: self.b0 + (target.b0 - self.b0) * t,
            b1: self.b1 + (target.b1 - self.b1) * t,
            b2: self.b2 + (target.b2 - self.b2) * t,
            a1: self.a1 + (target.a1 - self.a1) * t,
            a2: self.a2 + (target.a2 - self.a2) * t,
        }
    }

    /// The largest element-wise absolute difference to `other`.
    pub(crate) fn max_abs_diff(&self, other: &Self) -> f64 {
        (self.b0 - other.b0)
            .abs()
            .max((self.b1 - other.b1).abs())
            .max((self.b2 - other.b2).abs())
            .max((self.a1 - other.a1).abs())
            .max((self.a2 - other.a2).abs())
    }
}

/// `Q` for a bandwidth of `octaves`, from the cookbook's analog-prototype relation
/// `1/Q = 2 sinh(ln(2)/2 * BW)`. One octave gives `Q = sqrt(2)` (to rounding).
pub fn q_from_bandwidth_octaves(octaves: f64) -> Result<f64, DspError> {
    if !(octaves.is_finite() && octaves > 0.0) {
        return Err(DspError::InvalidQ(octaves));
    }
    Ok(1.0 / (2.0 * (LN_2 / 2.0 * octaves).sinh()))
}

/// Shelf `Q` for shelf slope `slope` (`S`) and `gain_db`, from the cookbook relation
/// `1/Q = sqrt((A + 1/A)(1/S - 1) + 2)`. `S = 1` gives `Q = 1/sqrt(2)` for any gain. Slopes so
/// steep that the square root has no real value are rejected.
pub fn q_from_shelf_slope(gain_db: f64, slope: f64) -> Result<f64, DspError> {
    if !gain_db.is_finite() {
        return Err(DspError::InvalidGain(gain_db));
    }
    if !(slope.is_finite() && slope > 0.0) {
        return Err(DspError::InvalidQ(slope));
    }
    let a = 10f64.powf(gain_db / 40.0);
    let inv_q_sq = (a + 1.0 / a) * (1.0 / slope - 1.0) + 2.0;
    if inv_q_sq > 0.0 {
        Ok(1.0 / inv_q_sq.sqrt())
    } else {
        Err(DspError::InvalidQ(slope))
    }
}

/// Direct Form 1 state of one channel: the last two inputs and outputs. The cookbook names
/// DF1 "the most straight forward implementation"; because the state holds only past signal
/// values (not intermediate sums), coefficients can change between samples without the
/// state becoming inconsistent.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Df1State {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

/// State magnitudes below this (about -500 dB) are flushed to zero so a decaying tail never
/// runs into subnormal arithmetic.
const FLUSH_BELOW: f64 = 1e-25;

impl Df1State {
    pub(crate) const ZERO: Self = Self { x1: 0.0, x2: 0.0, y1: 0.0, y2: 0.0 };

    #[inline]
    pub(crate) fn tick(&mut self, c: &Coefficients, x: f64) -> f64 {
        let y = c.b0 * x + c.b1 * self.x1 + c.b2 * self.x2 - c.a1 * self.y1 - c.a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }

    pub(crate) fn flush_tiny(&mut self) {
        for v in [&mut self.x1, &mut self.x2, &mut self.y1, &mut self.y2] {
            if v.abs() < FLUSH_BELOW {
                *v = 0.0;
            }
        }
    }
}
