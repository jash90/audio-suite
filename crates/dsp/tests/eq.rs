//! Equaliser cascade, presets and coefficient updates while running.

mod common;

use std::f64::consts::FRAC_1_SQRT_2;

use common::*;
use dsp::{
    q_from_bandwidth_octaves, BiquadParams, Coefficients, DspError, Equalizer, EqualizerConfig, FilterKind, StereoProcessor,
    ISO_266_OCTAVE_CENTERS_HZ, MAX_BANDS,
};

fn eq() -> Equalizer {
    Equalizer::new(FS, EqualizerConfig::default()).unwrap()
}

fn peak(frequency_hz: f64, q: f64, gain_db: f64) -> BiquadParams {
    BiquadParams { kind: FilterKind::Peaking, frequency_hz, q, gain_db }
}

#[test]
fn equalizer_without_bands_is_bit_exact() {
    let input = stereo_sine(440.0, 3000.0, 0.8, FS, 4800);
    let mut buf = input.clone();
    eq().process(&mut buf);
    assert_eq!(buf, input);
}

#[test]
fn cascade_magnitude_is_the_product_of_the_bands_and_matches_measurement() {
    let mut e = eq();
    e.set_band(0, Some(peak(100.0, 1.0, 6.0))).unwrap();
    e.set_band(5, Some(BiquadParams { kind: FilterKind::HighShelf, frequency_hz: 5000.0, q: FRAC_1_SQRT_2, gain_db: -8.0 }))
        .unwrap();
    e.set_band(MAX_BANDS - 1, Some(BiquadParams { kind: FilterKind::HighPass, frequency_hz: 30.0, q: FRAC_1_SQRT_2, gain_db: 0.0 }))
        .unwrap();
    e.settle();
    let settle = 24_000;
    let window = 48_000;
    let mut buf = stereo_sine(100.0, 8000.0, 0.5, FS, settle + window);
    e.process(&mut buf);
    for (ch, f) in [(0, 100.0), (1, 8000.0)] {
        let measured = sine_amplitude(&channel(&buf, ch)[settle..], f, FS) / 0.5;
        let want = e.magnitude(f);
        assert!((db(measured) - db(want)).abs() < 0.01, "f={f}: {} vs {} dB", db(measured), db(want));
    }
}

#[test]
fn iso_octave_preset_has_ten_flat_bands() {
    let q = q_from_bandwidth_octaves(1.0).unwrap();
    let e = Equalizer::with_peaking_bands(FS, &ISO_266_OCTAVE_CENTERS_HZ, q, EqualizerConfig::default()).unwrap();
    assert!(e.is_settled());
    for (i, &f) in ISO_266_OCTAVE_CENTERS_HZ.iter().enumerate() {
        assert_eq!(e.band(i).map(|b| b.frequency_hz), Some(f));
    }
    assert_eq!(e.band(10), None);
    for f in [20.0, 31.5, 1000.0, 16_000.0, 23_000.0] {
        assert!((e.magnitude(f) - 1.0).abs() < 1e-12);
    }
    // 16 kHz is not below Nyquist at 22.05 kHz: rejected, not silently dropped.
    let low = Equalizer::with_peaking_bands(22_050.0, &ISO_266_OCTAVE_CENTERS_HZ, q, EqualizerConfig::default());
    assert!(matches!(low, Err(DspError::InvalidFrequency { .. })));
    let too_many = [1000.0; MAX_BANDS + 1];
    assert!(Equalizer::with_peaking_bands(FS, &too_many, q, EqualizerConfig::default()).is_err());
}

/// Largest absolute difference between consecutive samples of one channel.
fn max_step(x: &[f64]) -> f64 {
    x.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f64::max)
}

#[test]
fn worst_case_coefficient_jump_is_stable_and_has_no_step() {
    let mut e = eq();
    e.set_band(0, Some(peak(60.0, 0.4, -24.0))).unwrap();
    e.settle();
    let frames = 48_000;
    let input = stereo_sine(200.0, 200.0, 0.25, FS, frames);
    let mut out = Vec::with_capacity(input.len());
    let mut min_margin = f64::INFINITY;
    for (n, frame) in input.as_chunks::<2>().0.iter().enumerate() {
        if n == 12_000 {
            // Opposite corner of the parameter space, applied mid-stream.
            e.set_band(0, Some(peak(15_000.0, 12.0, 24.0))).unwrap();
        }
        let mut f = [frame[0], frame[1]];
        e.process(&mut f);
        out.extend_from_slice(&f);
        let c = e.current_coefficients(0).unwrap();
        assert!(c.is_stable(), "frame {n}: {c:?}");
        min_margin = min_margin.min(1.0 - c.a2.abs()).min(1.0 + c.a2 - c.a1.abs());
    }
    assert!(min_margin > 0.0);
    assert!(e.is_settled(), "not settled after 750 ms: {:?} vs {:?}", e.current_coefficients(0), e.target_coefficients(0));
    assert_eq!(e.current_coefficients(0), e.target_coefficients(0));
    let left = channel(&out, 0);
    let after = max_step(&left[36_000..]);
    let transition = max_step(&left[12_000..24_000]);
    // Reference: the same filter with the coefficients swapped instantly (a plain DF1).
    let old = Coefficients::from_params(&peak(60.0, 0.4, -24.0), FS).unwrap();
    let new = Coefficients::from_params(&peak(15_000.0, 12.0, 24.0), FS).unwrap();
    let mut hard = Vec::with_capacity(frames);
    let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
    for (n, &x) in channel(&input, 0).iter().enumerate() {
        let c = if n < 12_000 { old } else { new };
        let y = c.b0 * x + c.b1 * x1 + c.b2 * x2 - c.a1 * y1 - c.a2 * y2;
        (x2, x1, y2, y1) = (x1, x, y1, y);
        hard.push(y);
    }
    let hard_step = max_step(&hard[12_000..24_000]);
    eprintln!("max step: smoothed {transition}, instant swap {hard_step}, steady after {after}");
    // The instant swap clicks; the smoothed transition stays near the steady-state slope of the
    // 200 Hz output (2 pi 200 / 48000 * amplitude per sample).
    assert!(hard_step > 3.0 * after, "reference should click: {hard_step} vs {after}");
    assert!(transition <= 1.25 * after, "step {transition} vs steady {after}");
}

#[test]
fn band_turned_off_fades_out_then_passes_bit_exact() {
    let mut e = eq();
    e.set_band(2, Some(peak(1000.0, 2.0, 9.0))).unwrap();
    let mut warm = stereo_sine(1000.0, 1000.0, 0.3, FS, 24_000);
    e.process(&mut warm);
    e.set_band(2, None).unwrap();
    assert_eq!(e.band(2), None);
    let mut fade = stereo_sine(1000.0, 1000.0, 0.3, FS, 24_000);
    e.process(&mut fade);
    assert!(e.is_settled());
    let input = stereo_sine(500.0, 700.0, 0.3, FS, 4_800);
    let mut buf = input.clone();
    e.process(&mut buf);
    assert_eq!(buf, input);
}

#[test]
fn rejected_setter_changes_nothing() {
    let mut e = eq();
    let good = peak(800.0, 1.0, 4.0);
    e.set_band(3, Some(good)).unwrap();
    let target = e.target_coefficients(3);
    assert!(e.set_band(3, Some(peak(30_000.0, 1.0, 4.0))).is_err());
    assert!(e.set_band(3, Some(peak(800.0, 0.0, 4.0))).is_err());
    assert!(matches!(e.set_band(MAX_BANDS, Some(good)), Err(DspError::BandIndexOutOfRange(_))));
    assert_eq!(e.band(3), Some(good));
    assert_eq!(e.target_coefficients(3), target);
    assert!(Equalizer::new(FS, EqualizerConfig { smoothing_time_s: -1.0 }).is_err());
    assert!(Equalizer::new(0.0, EqualizerConfig::default()).is_err());
}

fn run_in_blocks(block: usize) -> Vec<f32> {
    let mut e = eq();
    e.set_band(0, Some(peak(300.0, 1.0, -6.0))).unwrap();
    let mut buf = stereo_sine(300.0, 4000.0, 0.4, FS, 9_000);
    let change_at = 4_321;
    let (head, tail) = buf.split_at_mut(change_at * 2);
    for chunk in head.chunks_mut(block * 2) {
        e.process(chunk);
    }
    e.set_band(0, Some(peak(4000.0, 3.0, 10.0))).unwrap();
    e.set_band(1, Some(BiquadParams { kind: FilterKind::LowShelf, frequency_hz: 150.0, q: FRAC_1_SQRT_2, gain_db: 5.0 })).unwrap();
    for chunk in tail.chunks_mut(block * 2) {
        e.process(chunk);
    }
    buf
}

#[test]
fn output_does_not_depend_on_block_size() {
    let reference = run_in_blocks(1);
    for block in [7, 32, 512] {
        assert_eq!(run_in_blocks(block), reference, "block {block}");
    }
}

#[test]
fn channels_are_filtered_independently() {
    let mut e = eq();
    e.set_band(0, Some(peak(1000.0, 1.0, 12.0))).unwrap();
    let mut buf: Vec<f32> = stereo_sine(1000.0, 1000.0, 0.5, FS, 4_800);
    for frame in buf.as_chunks_mut::<2>().0 {
        frame[1] = 0.0;
    }
    e.process(&mut buf);
    assert!(channel(&buf, 1).iter().all(|&s| s == 0.0));
    assert!(channel(&buf, 0).iter().any(|&s| s.abs() > 0.5));
}

#[test]
fn odd_trailing_sample_is_left_alone() {
    let mut e = eq();
    e.set_band(0, Some(peak(1000.0, 1.0, 12.0))).unwrap();
    let mut buf = vec![0.5f32; 7];
    e.process(&mut buf);
    assert_eq!(buf[6], 0.5);
}

#[test]
fn kind_change_and_pass_filters_fade_through_stable_coefficients() {
    let mut e = eq();
    e.set_band(0, Some(peak(2000.0, 4.0, 15.0))).unwrap();
    e.set_band(1, Some(BiquadParams { kind: FilterKind::HighPass, frequency_hz: 80.0, q: FRAC_1_SQRT_2, gain_db: 0.0 }))
        .unwrap();
    let input = stereo_sine(1000.0, 50.0, 0.3, FS, 72_000);
    let mut out = Vec::with_capacity(input.len());
    for (n, frame) in input.as_chunks::<2>().0.iter().enumerate() {
        match n {
            24_000 => {
                e.set_band(0, Some(BiquadParams { kind: FilterKind::LowPass, frequency_hz: 500.0, q: 2.0, gain_db: 0.0 }))
                    .unwrap();
                e.set_band(1, None).unwrap();
            }
            48_000 => assert!(e.is_settled(), "not settled 500 ms after the change"),
            _ => {}
        }
        let mut f = [frame[0], frame[1]];
        e.process(&mut f);
        out.extend_from_slice(&f);
        for band in 0..2 {
            assert!(e.current_coefficients(band).unwrap().is_stable(), "frame {n} band {band}");
        }
    }
    assert_eq!(e.band(1), None);
    assert_eq!(e.current_coefficients(1), Some(Coefficients::IDENTITY));
    // Settled: 50 Hz on the right sees only the new low pass now that the high pass is gone.
    let right = channel(&out, 1);
    let measured = sine_amplitude(&right[48_000..], 50.0, FS) / 0.3;
    assert!((db(measured) - db(e.magnitude(50.0))).abs() < 0.01, "{measured} vs {}", e.magnitude(50.0));
}

#[test]
fn pass_filter_turned_back_on_mid_fade_does_not_jump() {
    let hp = BiquadParams { kind: FilterKind::HighPass, frequency_hz: 2000.0, q: FRAC_1_SQRT_2, gain_db: 0.0 };
    let mut e = eq();
    e.set_band(0, Some(hp)).unwrap();
    e.settle();
    // A 200 Hz tone far below the corner: about -40 dB with the filter, 0 dB without it.
    let input = stereo_sine(200.0, 200.0, 0.25, FS, 48_000);
    let mut out = Vec::with_capacity(input.len());
    for (n, frame) in input.as_chunks::<2>().0.iter().enumerate() {
        match n {
            12_000 => e.set_band(0, None).unwrap(),
            12_240 => e.set_band(0, Some(hp)).unwrap(), // 5 ms later, mid-fade
            _ => {}
        }
        let mut f = [frame[0], frame[1]];
        e.process(&mut f);
        out.extend_from_slice(&f);
    }
    let left = channel(&out, 0);
    // Steady slope of the unfiltered tone: 2 pi 200 / 48000 * 0.25.
    let unfiltered_slope = 2.0 * std::f64::consts::PI * 200.0 / FS * 0.25;
    let transition = max_step(&left[12_000..24_000]);
    assert!(transition <= 1.25 * unfiltered_slope, "step {transition} vs {unfiltered_slope}");
    // The re-enable glides back over tens of ms instead of snapping within one sub-block.
    let rms = |x: &[f64]| (x.iter().map(|v| v * v).sum::<f64>() / x.len() as f64).sqrt();
    let early = rms(&left[12_240 + 240..12_240 + 480]);
    let settled = rms(&left[36_000..]);
    assert!(early > 3.0 * settled, "re-enable snapped: early rms {early}, settled rms {settled}");
}
