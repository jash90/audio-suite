//! Cookbook biquads against analytic values: the analog prototypes through the bilinear
//! transform, closed-form points (f0, DC, Nyquist, shelf midpoint) and measured sine response.

mod common;

use std::f64::consts::FRAC_1_SQRT_2;

use common::*;
use dsp::{
    q_from_bandwidth_octaves, q_from_shelf_slope, BiquadParams, Coefficients, DspError, Equalizer, EqualizerConfig,
    FilterKind, StereoProcessor,
};

const KINDS: [FilterKind; 5] =
    [FilterKind::Peaking, FilterKind::LowShelf, FilterKind::HighShelf, FilterKind::LowPass, FilterKind::HighPass];

fn params(kind: FilterKind, frequency_hz: f64, q: f64, gain_db: f64) -> BiquadParams {
    BiquadParams { kind, frequency_hz, q, gain_db }
}

fn log_grid(lo: f64, hi: f64, points: usize) -> impl Iterator<Item = f64> {
    (0..points).map(move |i| lo * (hi / lo).powf(i as f64 / (points - 1) as f64))
}

#[test]
fn coefficients_equal_the_analog_prototype_through_the_bilinear_transform() {
    let mut checked = 0;
    for fs in [44_100.0, 48_000.0, 96_000.0] {
        for kind in KINDS {
            for f0 in [40.0, 1000.0, 12_000.0] {
                for q in [0.3, FRAC_1_SQRT_2, 2.0, 8.0] {
                    for gain_db in [-15.0, 6.0] {
                        let c = Coefficients::from_params(&params(kind, f0, q, gain_db), fs).unwrap();
                        for f in log_grid(10.0, 0.49 * fs, 60) {
                            let (re, im) = c.response(f, fs);
                            let want = blt_reference(kind, f0, q, gain_db, f, fs);
                            let err = C(re - want.0, im - want.1).abs();
                            // Relative to |H|, with an absolute floor for deep stop bands.
                            assert!(
                                err <= 1e-9 * want.abs().max(1e-3),
                                "{kind:?} fs={fs} f0={f0} q={q} g={gain_db} f={f}: H=({re},{im}) want {want:?}"
                            );
                            checked += 1;
                        }
                    }
                }
            }
        }
    }
    assert_eq!(checked, 3 * 5 * 3 * 4 * 2 * 60);
}

#[test]
fn closed_form_points() {
    let fs = FS;
    let nyquist = fs / 2.0;
    for f0 in [50.0, 1000.0, 9000.0] {
        for q in [0.5, FRAC_1_SQRT_2, 4.0] {
            for gain_db in [-18.0, -3.0, 3.0, 12.0] {
                let g = 10f64.powf(gain_db / 20.0);
                let half = 10f64.powf(gain_db / 40.0);
                let mag = |kind| {
                    let c = Coefficients::from_params(&params(kind, f0, q, gain_db), fs).unwrap();
                    (c.magnitude(0.0, fs), c.magnitude(f0, fs), c.magnitude(nyquist, fs))
                };
                let close = |got: f64, want: f64, what: &str| {
                    assert!((got - want).abs() <= 1e-9 * want.max(1.0), "{what}: {got} vs {want} (f0={f0} q={q} g={gain_db})");
                };
                // Peaking: dBgain at f0, unity at DC and Nyquist.
                let (dc, at_f0, ny) = mag(FilterKind::Peaking);
                close(dc, 1.0, "peak DC");
                close(at_f0, g, "peak f0");
                close(ny, 1.0, "peak Nyquist");
                // Low shelf: dBgain at DC (asymptote), dBgain/2 at f0, unity at Nyquist.
                let (dc, at_f0, ny) = mag(FilterKind::LowShelf);
                close(dc, g, "low shelf DC");
                close(at_f0, half, "low shelf f0");
                close(ny, 1.0, "low shelf Nyquist");
                // High shelf: unity at DC, dBgain/2 at f0, dBgain at Nyquist (asymptote).
                let (dc, at_f0, ny) = mag(FilterKind::HighShelf);
                close(dc, 1.0, "high shelf DC");
                close(at_f0, half, "high shelf f0");
                close(ny, g, "high shelf Nyquist");
                // Low and high pass: |H(f0)| = Q, unity in the pass band edge, zero at the other.
                let (dc, at_f0, ny) = mag(FilterKind::LowPass);
                close(dc, 1.0, "LPF DC");
                close(at_f0, q, "LPF f0");
                assert!(ny < 1e-12, "LPF Nyquist {ny}");
                let (dc, at_f0, ny) = mag(FilterKind::HighPass);
                assert!(dc < 1e-12, "HPF DC {dc}");
                close(at_f0, q, "HPF f0");
                close(ny, 1.0, "HPF Nyquist");
            }
        }
    }
}

/// Runs one settled band over a stereo signal and returns the processed buffer.
fn run_band(p: BiquadParams, input: &[f32]) -> Vec<f32> {
    let mut eq = Equalizer::new(FS, EqualizerConfig::default()).unwrap();
    eq.set_band(0, Some(p)).unwrap();
    eq.settle();
    let mut buf = input.to_vec();
    eq.process(&mut buf);
    buf
}

#[test]
fn measured_sine_response_matches_the_transfer_function() {
    // Settle 1 s (the slowest case, 40 Hz at Q = 8, has a pole time constant of
    // Q / (pi f0) = 64 ms), then measure over 1 s = an integer number of cycles of every
    // integer test frequency.
    let settle = FS as usize;
    let window = FS as usize;
    let cases = [
        params(FilterKind::Peaking, 40.0, 8.0, 12.0),
        params(FilterKind::Peaking, 1000.0, 1.4, -9.0),
        params(FilterKind::LowShelf, 200.0, FRAC_1_SQRT_2, 6.0),
        params(FilterKind::HighShelf, 6000.0, FRAC_1_SQRT_2, -10.0),
        params(FilterKind::LowPass, 2000.0, FRAC_1_SQRT_2, 0.0),
        params(FilterKind::HighPass, 120.0, 2.0, 0.0),
    ];
    let probes = [(40.0, 3000.0), (100.0, 12_000.0), (1000.0, 20_000.0), (200.0, 6000.0), (2000.0, 120.0)];
    let mut worst_db: f64 = 0.0;
    for p in cases {
        let c = Coefficients::from_params(&p, FS).unwrap();
        for (fl, fr) in probes {
            let out = run_band(p, &stereo_sine(fl, fr, 0.5, FS, settle + window));
            for (ch, f) in [(0, fl), (1, fr)] {
                let measured = sine_amplitude(&channel(&out, ch)[settle..], f, FS) / 0.5;
                let want = blt_reference(p.kind, p.frequency_hz, p.q, p.gain_db, f, FS).abs();
                assert!((c.magnitude(f, FS) - want).abs() <= 1e-9 * want.max(1e-3));
                if want > 1e-3 {
                    let err = (db(measured) - db(want)).abs();
                    worst_db = worst_db.max(err);
                    assert!(err < 0.01, "{p:?} f={f}: measured {} dB, want {} dB", db(measured), db(want));
                } else {
                    assert!((measured - want).abs() < 1e-5, "{p:?} f={f}: measured {measured}, want {want}");
                }
            }
        }
    }
    assert!(worst_db < 0.01);
}

#[test]
fn measured_dc_and_nyquist_gain() {
    let frames = 48_000;
    let dc: Vec<f32> = vec![0.25; frames * 2];
    // Nyquist: +a, -a alternating on both channels.
    let nyq: Vec<f32> = (0..frames * 2).map(|i| if (i / 2) % 2 == 0 { 0.25 } else { -0.25 }).collect();
    for kind in KINDS {
        let p = params(kind, 1500.0, 0.9, 9.0);
        let c = Coefficients::from_params(&p, FS).unwrap();
        let out_dc = run_band(p, &dc);
        let got_dc = f64::from(out_dc[frames * 2 - 2]) / 0.25;
        assert!((got_dc - c.magnitude(0.0, FS)).abs() < 1e-5, "{kind:?} DC {got_dc}");
        let out_ny = run_band(p, &nyq);
        let got_ny = f64::from(out_ny[frames * 2 - 2].abs()) / 0.25;
        assert!((got_ny - c.magnitude(FS / 2.0, FS)).abs() < 1e-5, "{kind:?} Nyquist {got_ny}");
    }
}

#[test]
fn boost_followed_by_equal_cut_is_a_wire() {
    for kind in [FilterKind::Peaking, FilterKind::LowShelf, FilterKind::HighShelf] {
        let boost = Coefficients::from_params(&params(kind, 700.0, 1.3, 10.0), FS).unwrap();
        let cut = Coefficients::from_params(&params(kind, 700.0, 1.3, -10.0), FS).unwrap();
        for f in log_grid(5.0, 23_900.0, 200) {
            let m = boost.magnitude(f, FS) * cut.magnitude(f, FS);
            assert!((m - 1.0).abs() < 1e-12, "{kind:?} f={f}: {m}");
        }
    }
}

#[test]
fn neutral_default_is_a_wire_and_stays_stable() {
    let c = Coefficients::from_params(&BiquadParams::default(), FS).unwrap();
    assert_eq!((c.b0, c.b1, c.b2), (1.0, c.a1, c.a2));
    assert!(c.is_stable());
}

#[test]
fn every_filter_on_a_parameter_grid_is_stable() {
    let mut count = 0;
    for kind in KINDS {
        for f0 in log_grid(5.0, 0.499 * FS, 40) {
            for q in log_grid(0.05, 50.0, 15) {
                for gain_db in [-30.0, -6.0, 0.0, 6.0, 30.0] {
                    let c = Coefficients::from_params(&params(kind, f0, q, gain_db), FS).unwrap();
                    assert!(c.is_stable(), "{kind:?} f0={f0} q={q} g={gain_db}: {c:?}");
                    count += 1;
                }
            }
        }
    }
    assert_eq!(count, 5 * 40 * 15 * 5);
}

#[test]
fn q_helpers_follow_the_cookbook_relations() {
    assert!((q_from_bandwidth_octaves(1.0).unwrap() - std::f64::consts::SQRT_2).abs() < 1e-12);
    // Two octaves: 1/Q = 2 sinh(ln 2) = 2 * (2 - 1/2) / 2 = 1.5.
    assert!((q_from_bandwidth_octaves(2.0).unwrap() - 1.0 / 1.5).abs() < 1e-12);
    for g in [-12.0, 0.0, 9.0] {
        assert!((q_from_shelf_slope(g, 1.0).unwrap() - FRAC_1_SQRT_2).abs() < 1e-12);
    }
    assert!(q_from_shelf_slope(24.0, 4.0).is_err());
    assert!(q_from_bandwidth_octaves(0.0).is_err());
}

#[test]
fn invalid_parameters_are_rejected() {
    let ok = params(FilterKind::Peaking, 1000.0, 1.0, 3.0);
    assert!(matches!(Coefficients::from_params(&ok, 0.0), Err(DspError::InvalidSampleRate(_))));
    assert!(matches!(Coefficients::from_params(&ok, f64::NAN), Err(DspError::InvalidSampleRate(_))));
    for f in [0.0, -5.0, FS / 2.0, 30_000.0, f64::NAN] {
        let p = BiquadParams { frequency_hz: f, ..ok };
        assert!(matches!(Coefficients::from_params(&p, FS), Err(DspError::InvalidFrequency { .. })), "{f}");
    }
    for q in [0.0, -1.0, f64::INFINITY, f64::NAN] {
        let p = BiquadParams { q, ..ok };
        assert!(matches!(Coefficients::from_params(&p, FS), Err(DspError::InvalidQ(_))), "{q}");
    }
    for g in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let p = BiquadParams { gain_db: g, ..ok };
        assert!(matches!(Coefficients::from_params(&p, FS), Err(DspError::InvalidGain(_))), "{g}");
        // Low and high pass ignore the gain.
        let lp = BiquadParams { kind: FilterKind::LowPass, gain_db: g, ..ok };
        assert!(Coefficients::from_params(&lp, FS).is_ok());
    }
}
