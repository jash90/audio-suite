//! The mono resampler from 48 kHz to an output device rate (the receiver
//! direction; the mic direction is ported in bridge-proto's `mic_stream`
//! tests, which use the same type through `bridge_proto::mic`).

use bridge_core::sim::sine_max_step;
use bridge_core::LinearResampler;

/// Rust-only: 48 kHz → 44.1 kHz keeps the rate and the waveform, block by
/// block (5 ms playout slots), one instance per channel.
#[test]
fn resamples_48k_to_44k1_per_channel() {
    let mut left = LinearResampler::with_output_rate(48_000.0, 44_100.0);
    let mut right = LinearResampler::with_output_rate(48_000.0, 44_100.0);
    assert!(!left.is_passthrough());
    assert_eq!(left.output_rate(), 44_100.0);
    let mut out_left = Vec::new();
    let mut out_right = Vec::new();
    let mut scratch = vec![0f32; left.max_output(240)];
    let mut index = 0usize;
    for _ in 0..200 {
        // 1 s of 5 ms slots, deinterleaved.
        let block: Vec<f32> = (0..240)
            .map(|i| (0.5 * (2.0 * std::f64::consts::PI * 1000.0 * (index + i) as f64 / 48_000.0).sin()) as f32)
            .collect();
        index += 240;
        let n = left.process(&block, &mut scratch);
        out_left.extend_from_slice(&scratch[..n]);
        let inverted: Vec<f32> = block.iter().map(|v| -v).collect();
        let n = right.process(&inverted, &mut scratch);
        out_right.extend_from_slice(&scratch[..n]);
    }
    assert!((out_left.len() as i64 - 44_100).abs() <= 1, "{} samples", out_left.len());
    assert_eq!(out_left.len(), out_right.len());
    let mut error = 0f32;
    for (i, (l, r)) in out_left.iter().zip(&out_right).enumerate() {
        let ideal = (0.5 * (2.0 * std::f64::consts::PI * 1000.0 * i as f64 / 44_100.0).sin()) as f32;
        error = error.max((l - ideal).abs()).max((r + ideal).abs());
    }
    // Linear interpolation of a 1 kHz tone: error ≤ (π f / fs)² / 2 × 0.5 ≈ 1.3e-3.
    assert!(error < 2e-3, "error {error}");
    let worst = out_left.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0f32, f32::max);
    // The 44.1 kHz sine's own largest step (sine_max_step is at 48 kHz).
    assert!(worst <= sine_max_step(1000.0, 0.5) * 48_000.0 / 44_100.0 * 1.01);
}
