//! A cascaded multi-band parametric equaliser built from [`crate::Coefficients`].

use crate::biquad::Df1State;
use crate::{check_sample_rate, one_pole_step, BiquadParams, Coefficients, DspError, FilterKind, StereoProcessor, CHANNELS};

/// Number of band slots in an [`Equalizer`]; storage is a fixed array, so nothing is allocated.
pub const MAX_BANDS: usize = 16;

/// Nominal octave-band centre frequencies of the ISO 266 preferred-frequency series
/// (31.5 Hz to 16 kHz). Meant for [`Equalizer::with_peaking_bands`]; any other list works too.
pub const ISO_266_OCTAVE_CENTERS_HZ: [f64; 10] =
    [31.5, 63.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0, 16000.0];

/// Coefficients move toward their targets once per this many frames and are linearly
/// interpolated per frame in between.
const SUB_BLOCK_FRAMES: usize = 32;

/// When every coefficient is this close to its target the smoother snaps onto the target.
const SNAP_DISTANCE: f64 = 1e-9;

/// Equaliser settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EqualizerConfig {
    /// Time constant in seconds of the one-pole smoother that moves coefficients to a new
    /// setting. `0.0` applies changes at the next sub-block (32 frames) with per-frame
    /// interpolation across it.
    pub smoothing_time_s: f64,
}

impl Default for EqualizerConfig {
    /// 10 ms. A one-pole smoother with time constant `tau` has its -3 dB point at
    /// `1 / (2 pi tau)`, which is 15.9 Hz for 10 ms: the parameter movement is band-limited to
    /// below the 20 Hz lower edge of the audible range, yet a change is 99 % done in 46 ms.
    fn default() -> Self {
        Self { smoothing_time_s: 0.010 }
    }
}

impl EqualizerConfig {
    fn validate(&self) -> Result<(), DspError> {
        let t = self.smoothing_time_s;
        if t.is_finite() && t >= 0.0 {
            Ok(())
        } else {
            Err(DspError::InvalidTime(t))
        }
    }
}

/// Parameter-space snap distances: natural log of frequency and Q, and dB of gain.
const SNAP_LOG: f64 = 1e-9;
const SNAP_DB: f64 = 1e-7;

fn has_gain(kind: FilterKind) -> bool {
    matches!(kind, FilterKind::Peaking | FilterKind::LowShelf | FilterKind::HighShelf)
}

/// One one-pole step from `cur` toward `goal` (same kind): frequency and Q move on a log scale,
/// gain in dB. Snaps onto `goal` once every distance is negligible.
fn smooth_params(cur: &BiquadParams, goal: &BiquadParams, step: f64) -> BiquadParams {
    let log_step = |a: f64, b: f64| {
        let (la, lb) = (a.ln(), b.ln());
        if (lb - la).abs() < SNAP_LOG {
            b
        } else {
            (la + (lb - la) * step).exp()
        }
    };
    let gain_db = if (goal.gain_db - cur.gain_db).abs() < SNAP_DB {
        goal.gain_db
    } else {
        cur.gain_db + (goal.gain_db - cur.gain_db) * step
    };
    BiquadParams {
        kind: goal.kind,
        frequency_hz: log_step(cur.frequency_hz, goal.frequency_hz),
        q: log_step(cur.q, goal.q),
        gain_db,
    }
}

#[derive(Debug, Clone, Copy)]
struct Band {
    /// The setting the user asked for; `None` means the slot is off or fading out.
    params: Option<BiquadParams>,
    /// The parameter-space position of the smoother (parameter mode), or `None` while the band
    /// moves in coefficient space (coefficient mode).
    smoothed: Option<BiquadParams>,
    /// Coefficients of `params` (identity when off); the coefficient-mode goal.
    target: Coefficients,
    /// Coefficients at the start of the current sub-block.
    from: Coefficients,
    /// Coefficients at the end of the current sub-block.
    to: Coefficients,
    /// False when the slot is off and fully faded out; it is then skipped.
    active: bool,
    state: [Df1State; CHANNELS],
}

impl Band {
    const OFF: Self = Self {
        params: None,
        smoothed: None,
        target: Coefficients::IDENTITY,
        from: Coefficients::IDENTITY,
        to: Coefficients::IDENTITY,
        active: false,
        state: [Df1State::ZERO; CHANNELS],
    };

    fn deactivate(&mut self) {
        *self = Self::OFF;
    }

    /// The parameter-space goal: the requested setting, or, for a peaking or shelf band being
    /// turned off, the same filter at 0 dB (a wire). `None` when only coefficient mode applies.
    fn parameter_goal(&self) -> Option<BiquadParams> {
        let cur = self.smoothed?;
        match self.params {
            Some(goal) if goal.kind == cur.kind => Some(goal),
            None if has_gain(cur.kind) => Some(BiquadParams { gain_db: 0.0, ..cur }),
            _ => None,
        }
    }

    /// Starts a new sub-block: moves one smoothing step toward the setting.
    fn advance(&mut self, step: f64, sample_rate: f64) {
        self.from = self.to;
        if let Some(goal) = self.parameter_goal() {
            // Parameter mode: every intermediate filter is a real cookbook filter between the
            // old and the new setting, so a sweep never boosts more than its endpoints.
            let cur = self.smoothed.unwrap_or(goal);
            let next = smooth_params(&cur, &goal, step);
            if let Ok(c) = Coefficients::from_params(&next, sample_rate) {
                self.smoothed = Some(next);
                self.to = c;
                if self.params.is_none() && next.gain_db == 0.0 {
                    // Faded to a wire: skip the band from now on.
                    self.deactivate();
                }
                return;
            }
            self.smoothed = None;
        }
        // Coefficient mode (kind change, low/high pass turned on or off): convex steps toward
        // the target coefficients. The parameter position is unknown until the target is
        // reached, so a setting that changes back mid-fade also continues from here.
        self.smoothed = None;
        let next = self.from.lerp(&self.target, step);
        self.to = if next.max_abs_diff(&self.target) < SNAP_DISTANCE { self.target } else { next };
        if self.to == self.target {
            self.smoothed = self.params;
            if self.params.is_none() && self.from == Coefficients::IDENTITY {
                self.deactivate();
            }
        }
    }

    /// Coefficients for the frame at `phase` (0-based) of the current sub-block.
    #[inline]
    fn coefficients_at(&self, phase: usize) -> Coefficients {
        if self.from == self.to {
            self.to
        } else {
            self.from.lerp(&self.to, (phase + 1) as f64 / SUB_BLOCK_FRAMES as f64)
        }
    }

    /// True when the band applies exactly its setting (or is off and skipped).
    fn is_settled(&self) -> bool {
        !self.active || (self.from == self.target && self.to == self.target && self.smoothed == self.params)
    }
}

/// Up to [`MAX_BANDS`] biquads in series, processing interleaved stereo with independent
/// filter state per channel.
///
/// Changing a band never jumps. Once per 32-frame sub-block the smoother takes a one-pole step
/// toward the new setting, and the coefficients are linearly interpolated per frame in between:
///
/// - Same filter kind: the step is taken in parameter space (log frequency, log Q, dB gain) and
///   the coefficients are recomputed, so every intermediate filter is a cookbook filter between
///   the old and the new setting. A peaking or shelf band turned on rises from 0 dB, and one
///   turned off falls back to 0 dB before it is skipped.
/// - Kind change, or a low/high pass turned on or off: the step is taken in coefficient space,
///   from the old coefficients (identity when off) to the new ones.
///
/// Both paths only ever form convex combinations of stable coefficient sets, and the
/// second-order stability region (`|a2| < 1`, `|a1| < 1 + a2`) is convex, so every filter used
/// for a frame is stable.
#[derive(Debug, Clone)]
pub struct Equalizer {
    sample_rate: f64,
    config: EqualizerConfig,
    /// Smoothing step per sub-block, from `config.smoothing_time_s`.
    step: f64,
    /// Frame position inside the current sub-block.
    phase: usize,
    bands: [Band; MAX_BANDS],
}

impl Equalizer {
    /// An equaliser with all bands off; it passes audio through unchanged.
    pub fn new(sample_rate: f64, config: EqualizerConfig) -> Result<Self, DspError> {
        check_sample_rate(sample_rate)?;
        config.validate()?;
        let step = one_pole_step(config.smoothing_time_s, sample_rate / SUB_BLOCK_FRAMES as f64);
        Ok(Self { sample_rate, config, step, phase: 0, bands: [Band::OFF; MAX_BANDS] })
    }

    /// An equaliser with one peaking band per entry of `centers_hz` (slots `0..len`), all at
    /// `q` and 0 dB, already settled. For a one-octave graphic equaliser pass
    /// [`ISO_266_OCTAVE_CENTERS_HZ`] (dropping centres at or above Nyquist for low sample rates)
    /// and `q_from_bandwidth_octaves(1.0)`.
    pub fn with_peaking_bands(
        sample_rate: f64,
        centers_hz: &[f64],
        q: f64,
        config: EqualizerConfig,
    ) -> Result<Self, DspError> {
        let mut eq = Self::new(sample_rate, config)?;
        if centers_hz.len() > MAX_BANDS {
            return Err(DspError::BandIndexOutOfRange(centers_hz.len() - 1));
        }
        for (index, &frequency_hz) in centers_hz.iter().enumerate() {
            let params = BiquadParams { frequency_hz, q, ..BiquadParams::default() };
            eq.set_band(index, Some(params))?;
        }
        eq.settle();
        Ok(eq)
    }

    /// The sample rate the equaliser was built for.
    pub fn sample_rate(&self) -> f64 {
        self.sample_rate
    }

    /// The configuration the equaliser was built with.
    pub fn config(&self) -> EqualizerConfig {
        self.config
    }

    /// Sets (`Some`) or turns off (`None`) band `index`. The change is smoothed while audio
    /// runs. On error nothing changes. Never allocates.
    pub fn set_band(&mut self, index: usize, params: Option<BiquadParams>) -> Result<(), DspError> {
        if index >= MAX_BANDS {
            return Err(DspError::BandIndexOutOfRange(index));
        }
        let target = match &params {
            Some(p) => Coefficients::from_params(p, self.sample_rate)?,
            None => Coefficients::IDENTITY,
        };
        let band = &mut self.bands[index];
        band.params = params;
        band.target = target;
        if let (Some(p), false) = (params, band.active) {
            // Fade in with clean state: a peaking or shelf band rises from 0 dB (a wire) in
            // parameter space, a low or high pass moves from the identity filter.
            band.active = true;
            band.from = Coefficients::IDENTITY;
            band.to = Coefficients::IDENTITY;
            band.state = [Df1State::default(); CHANNELS];
            band.smoothed = has_gain(p.kind).then_some(BiquadParams { gain_db: 0.0, ..p });
        }
        Ok(())
    }

    /// Turns every band off (smoothly).
    pub fn clear_bands(&mut self) {
        for band in &mut self.bands {
            band.params = None;
            band.target = Coefficients::IDENTITY;
        }
    }

    /// The setting of band `index` (`None` when off or out of range).
    pub fn band(&self, index: usize) -> Option<BiquadParams> {
        self.bands.get(index).and_then(|b| b.params)
    }

    /// The coefficients band `index` used for the most recent frame (identity when off).
    pub fn current_coefficients(&self, index: usize) -> Option<Coefficients> {
        let band = self.bands.get(index)?;
        Some(match self.phase {
            0 => band.to,
            phase => band.coefficients_at(phase - 1),
        })
    }

    /// The coefficients band `index` is moving toward (identity when off).
    pub fn target_coefficients(&self, index: usize) -> Option<Coefficients> {
        self.bands.get(index).map(|b| b.target)
    }

    /// True when every band has reached its target.
    pub fn is_settled(&self) -> bool {
        self.bands.iter().all(Band::is_settled)
    }

    /// Jumps every band to its target without smoothing (use while audio is stopped).
    pub fn settle(&mut self) {
        for band in &mut self.bands {
            if band.params.is_none() {
                band.deactivate();
            } else {
                band.from = band.target;
                band.to = band.target;
                band.smoothed = band.params;
            }
        }
    }

    /// `|H|` of the target cascade at `frequency_hz` (the settled response).
    pub fn magnitude(&self, frequency_hz: f64) -> f64 {
        self.bands
            .iter()
            .filter(|b| b.params.is_some())
            .map(|b| b.target.magnitude(frequency_hz, self.sample_rate))
            .product()
    }
}

impl StereoProcessor for Equalizer {
    fn process(&mut self, interleaved: &mut [f32]) {
        for frame in interleaved.as_chunks_mut::<CHANNELS>().0 {
            if self.phase == 0 {
                for band in self.bands.iter_mut().filter(|b| b.active) {
                    band.advance(self.step, self.sample_rate);
                }
            }
            let mut samples = [f64::from(frame[0]), f64::from(frame[1])];
            for band in self.bands.iter_mut().filter(|b| b.active) {
                let c = band.coefficients_at(self.phase);
                for (state, sample) in band.state.iter_mut().zip(samples.iter_mut()) {
                    *sample = state.tick(&c, *sample);
                }
            }
            frame[0] = samples[0] as f32;
            frame[1] = samples[1] as f32;
            self.phase += 1;
            if self.phase == SUB_BLOCK_FRAMES {
                self.phase = 0;
                for band in self.bands.iter_mut().filter(|b| b.active) {
                    band.state.iter_mut().for_each(Df1State::flush_tiny);
                }
            }
        }
    }

    fn reset(&mut self) {
        self.settle();
        self.phase = 0;
        for band in &mut self.bands {
            band.state = [Df1State::default(); CHANNELS];
        }
    }
}
