//! The Rust sender framer against the Swift Mac sender: the same scripted
//! input (callback sizes, gain, quality, profile, runs) must give the same
//! datagrams. Fixture: `tests/fixtures/swift_sender_golden.json`, written by
//! `tools/swift-golden generate-sender` (see `scripts/compat-check.sh`).
//!
//! PCM16 datagrams are compared byte for byte everywhere. Opus is
//! bit-exact only with the same libopus build on the same CPU family
//! (arm64 macOS, see docs/protocol.md section 8); elsewhere Opus datagrams
//! are compared by structure (header, entry offsets, sizes).

use bridge_core::{AudioCodec, AudioDatagram, StreamProfile};
use bridge_engine::sender_frames::SenderFramer;
use bridge_proto::quality::{StreamEncoding, StreamQuality};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    generator: String,
    #[serde(rename = "sourceID")]
    source_id: String,
    source_tag: u32,
    start_sequence: u32,
    start_sample_time: u64,
    steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Step {
    op: String,
    frames: usize,
    silent: bool,
    gain: f32,
    quality: String,
    frame_slots: usize,
    copy_bitrate: Option<u32>,
    profile: u8,
    datagrams: Vec<String>,
}

/// Rust copy of `SenderInput` in tools/swift-golden/Sources/SwiftGolden/Sender.swift.
struct SenderInput {
    state: u64,
    index: i64,
}

impl SenderInput {
    fn new() -> Self {
        Self { state: 0x5EED_0003, index: 0 }
    }

    fn lcg(&mut self) -> u64 {
        self.state = self.state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        self.state >> 33
    }

    fn next(&mut self, frames: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for _ in 0..frames {
            for (channel, period) in [(0i64, 109i64), (1, 173)] {
                let phase = (self.index + channel * 31) % period;
                let triangle =
                    (if phase < period / 2 { phase } else { period - phase }) * 24_000 / (period / 2) - 12_000;
                let noise = (self.lcg() % 4_001) as i64 - 2_000;
                out.push(f32::from(i16::try_from(triangle + noise).unwrap()) / 32_768.0);
            }
            self.index += 1;
        }
        out
    }
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap()).collect()
}

fn opus_bit_exact() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64"))
}

/// Same header and entry layout; payload bytes only for PCM16.
fn assert_same_shape(actual: &[u8], expected: &[u8], context: &str) {
    let a = AudioDatagram::decode(actual).unwrap();
    let e = AudioDatagram::decode(expected).unwrap();
    assert_eq!(
        (a.codec, a.flags, a.sequence, a.sample_time, a.source, a.primary_count, a.profile),
        (e.codec, e.flags, e.sequence, e.sample_time, e.source, e.primary_count, e.profile),
        "{context}"
    );
    let shape = |d: &AudioDatagram| {
        d.entries.iter().map(|x| (x.offset, x.payload.len(), x.frame_slots, x.low_rate)).collect::<Vec<_>>()
    };
    assert_eq!(shape(&a), shape(&e), "{context}");
    if a.codec == AudioCodec::Pcm16 {
        assert_eq!(actual, expected, "{context}");
    }
}

#[test]
fn rust_framer_sends_the_swift_senders_datagrams() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/swift_sender_golden.json"))
        .expect("fixture missing: run scripts/compat-check.sh");
    let golden: Golden = serde_json::from_str(&text).unwrap();
    assert_eq!(bridge_core::source_tag(&golden.source_id), golden.source_tag);
    let mut framer = SenderFramer::with_start(golden.source_tag, golden.start_sequence, golden.start_sample_time);
    let mut input = SenderInput::new();
    let (mut compared, mut opus, mut pcm, mut wan) = (0, 0, 0, 0);
    for (index, step) in golden.steps.iter().enumerate() {
        if step.op == "run" {
            framer.start_run();
            continue;
        }
        let samples = if step.silent { vec![0.0; step.frames * 2] } else { input.next(step.frames) };
        let quality = StreamQuality::from_raw_value(&step.quality).unwrap();
        let encoding = StreamEncoding::new(quality, step.frame_slots, step.copy_bitrate);
        let profile = if step.profile == 1 { StreamProfile::Wan } else { StreamProfile::Lan };
        let mut actual = Vec::new();
        framer.push(&samples, step.gain, encoding, profile, &mut |d| actual.push(d.to_vec()));
        assert_eq!(actual.len(), step.datagrams.len(), "step {index}: datagram count");
        for (n, (a, e)) in actual.iter().zip(&step.datagrams).enumerate() {
            let expected = unhex(e);
            let context = format!("step {index} datagram {n}");
            if opus_bit_exact() {
                assert_eq!(a, &expected, "{context}");
            } else {
                assert_same_shape(a, &expected, &context);
            }
            let decoded = AudioDatagram::decode(&expected).unwrap();
            match decoded.codec {
                AudioCodec::Opus => opus += 1,
                AudioCodec::Pcm16 => pcm += 1,
            }
            if decoded.profile == StreamProfile::Wan {
                wan += 1;
            }
            compared += 1;
        }
    }
    println!("{}: {compared} datagrams ({opus} Opus, {pcm} PCM16, {wan} WAN)", golden.generator);
    assert!(opus > 100 && pcm > 20 && wan > 5, "the trace lost coverage: {opus} / {pcm} / {wan}");
}
