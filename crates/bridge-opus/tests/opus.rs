//! The Rust build of libopus behaves like the Swift one.

use bridge_opus::{Decoder, Encoder, FRAME_SAMPLES};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OpusJson {
    bitrate: i32,
    frames: usize,
    pcm_bits: Vec<u32>,
    packets: Vec<String>,
    decoded_bits: Vec<u32>,
}

#[derive(Deserialize)]
struct Golden {
    opus: OpusJson,
}

fn golden() -> OpusJson {
    let text = include_str!("../../bridge-core/tests/fixtures/swift_golden.json");
    serde_json::from_str::<Golden>(text).expect("fixture parses").opus
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn version_is_the_vendored_one() {
    assert_eq!(bridge_opus::version(), "libopus 1.5.2");
}

#[test]
fn cbr_frame_size_follows_bitrate() {
    // Hard CBR: bitrate / 1600 bytes per 5 ms frame (same as the Swift
    // OpusCodecTests), and RESTRICTED_LOWDELAY look-ahead is 2.5 ms.
    for (bitrate, bytes) in [(192_000, 120), (128_000, 80), (96_000, 60), (64_000, 40), (48_000, 30)] {
        let mut encoder = Encoder::new(bitrate).unwrap();
        let pcm: Vec<f32> = (0..FRAME_SAMPLES * 2).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect();
        for _ in 0..4 {
            assert_eq!(encoder.encode(&pcm).unwrap().len(), bytes, "bitrate {bitrate}");
        }
        assert_eq!(encoder.lookahead(), 120);
    }
}

#[test]
fn round_trip_and_concealment() {
    let mut encoder = Encoder::new(192_000).unwrap();
    let mut decoder = Decoder::new().unwrap();
    let mut out = vec![0f32; FRAME_SAMPLES * 2];
    let mut energy = 0f32;
    for f in 0..40 {
        let pcm: Vec<f32> = (0..FRAME_SAMPLES)
            .flat_map(|i| {
                let t = (f * FRAME_SAMPLES + i) as f32 / 48_000.0;
                let s = (2.0 * std::f32::consts::PI * 1_000.0 * t).sin() * 0.5;
                [s, s]
            })
            .collect();
        let packet = encoder.encode(&pcm).unwrap().to_vec();
        assert_eq!(decoder.decode(&packet, &mut out).unwrap(), FRAME_SAMPLES);
        if f >= 10 {
            energy += out.iter().map(|s| s * s).sum::<f32>();
        }
    }
    // A 0.5-amplitude sine has mean square 0.125.
    let mean_square = energy / (30 * FRAME_SAMPLES * 2) as f32;
    assert!((mean_square - 0.125).abs() < 0.02, "mean square {mean_square}");
    assert_eq!(decoder.conceal(&mut out).unwrap(), FRAME_SAMPLES);
}

/// libopus float code is deterministic for one compiler and CPU, not across
/// them. The fixture comes from Apple clang on arm64 macOS, so bit equality
/// is required there; elsewhere packets must have the CBR size and decoded
/// PCM must stay within a small tolerance of Swift's.
///
/// Bit equality is also skipped on CI (different Xcode/clang float code
/// generation), where the tolerance below applies instead.
fn bit_exact() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64")) && std::env::var_os("CI").is_none()
}

/// Largest |Rust - Swift| decoded sample difference tolerated where bit
/// equality is not required. Full scale is 1.0. CI measured about 1.5e-5
/// (below one 16-bit LSB = 3.05e-5); 1e-4 leaves ~6x headroom and sits 80 dB
/// below full scale. The value is the same in bridge-core/tests/swift_playout.rs.
const MAX_ABS_DIFF: f32 = 1e-4;

#[test]
fn encodes_and_decodes_like_swift() {
    let g = golden();
    let pcm: Vec<f32> = g.pcm_bits.iter().map(|b| f32::from_bits(*b)).collect();
    let mut encoder = Encoder::new(g.bitrate).unwrap();
    let mut decoder = Decoder::new().unwrap();
    let n = FRAME_SAMPLES * 2;
    let mut decoded = vec![0f32; g.frames * n];
    for f in 0..g.frames {
        let packet = encoder.encode(&pcm[f * n..(f + 1) * n]).unwrap().to_vec();
        let swift_packet = unhex(&g.packets[f]);
        assert_eq!(packet.len(), swift_packet.len(), "frame {f}: CBR size");
        if bit_exact() {
            assert_eq!(hex(&packet), g.packets[f], "frame {f}: Rust packet differs from Swift");
        }
        // Decode Swift's packet (not ours) to test the decoder on its own.
        assert_eq!(decoder.decode(&swift_packet, &mut decoded[f * n..(f + 1) * n]).unwrap(), FRAME_SAMPLES);
    }
    let expected: Vec<f32> = g.decoded_bits.iter().map(|b| f32::from_bits(*b)).collect();
    let max_diff = decoded.iter().zip(&expected).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
    assert_eq!(decoded.len(), expected.len(), "decoded sample count");
    eprintln!(
        "opus: {} samples, max |Rust - Swift| = {max_diff:e} (bit-exact required: {})",
        decoded.len(),
        bit_exact()
    );
    if bit_exact() {
        let identical = decoded.iter().zip(&expected).all(|(a, b)| a.to_bits() == b.to_bits());
        assert!(identical, "decoded PCM differs from Swift, max |diff| = {max_diff}");
    } else {
        assert!(max_diff <= MAX_ABS_DIFF, "decoded PCM drifts from Swift: max |diff| = {max_diff:e} > {MAX_ABS_DIFF:e}");
    }
}
