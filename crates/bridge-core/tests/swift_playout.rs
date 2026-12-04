//! The playout reader against the Swift `PCMFrameReader` (Swift → Rust).
//!
//! The fixture's `playout` section (tools/swift-golden, `Playout.swift`)
//! records, per scenario, every datagram inserted into the jitter buffer
//! and every read the render callback made, plus the samples Swift's reader
//! produced. This test replays the same events through the Rust jitter
//! buffer and reader and compares the samples, the reader's counters, the
//! jitter-buffer counters and the stream readout.
//!
//! Exactness follows the `opus` section (bridge-opus/tests/opus.rs): libopus
//! float code is deterministic for one compiler and CPU only, and the fixture
//! comes from Apple clang on arm64 macOS, so samples must be bit-identical
//! there and within a small tolerance elsewhere.

mod support;

use bridge_core::{
    AudioDatagram, JitterBuffer, JitterBufferConfig, JitterBufferStats, PcmFrameReader, TargetEstimator,
};
use serde::Deserialize;
use support::{base64_decode, OpusPlayoutDecoder};

/// Bit equality is required only on the machine class the fixture came from
/// (arm64 macOS) and never on CI, whose Xcode/clang builds libopus with
/// different float code generation.
fn bit_exact() -> bool {
    cfg!(all(target_os = "macos", target_arch = "aarch64")) && std::env::var_os("CI").is_none()
}

/// Largest |Rust - Swift| sample difference tolerated where bit equality is
/// not required. Full scale is 1.0. CI measured about 1.5e-5 (a few float
/// ulps of libopus' decoder, below one 16-bit LSB = 3.05e-5); 1e-4 leaves
/// ~6x headroom for toolchain variation while staying 80 dB below full
/// scale, so a real decoder, PLC or crossfade regression still fails. The
/// value is the same in bridge-opus/tests/opus.rs.
const MAX_ABS_DIFF: f32 = 1e-4;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigJson {
    frame_duration_bits: u64,
    min_target_frames: usize,
    max_target_frames: usize,
    jitter_multiplier_bits: u64,
    overflow_frames: usize,
    target_estimator: String,
    delay_quantile_bits: u64,
    safety_margin_bits: u64,
    delay_window_seconds_bits: u64,
    target_fall_hold_seconds_bits: u64,
    target_fall_step_seconds_bits: u64,
    outage_threshold_seconds_bits: u64,
    outage_settle_seconds_bits: u64,
    latency_trim_slack_frames: Option<usize>,
    latency_trim_window_seconds_bits: u64,
    loss_horizon_frames: Option<usize>,
}

impl ConfigJson {
    fn config(&self) -> JitterBufferConfig {
        JitterBufferConfig {
            frame_duration: f64::from_bits(self.frame_duration_bits),
            min_target_frames: self.min_target_frames,
            max_target_frames: self.max_target_frames,
            jitter_multiplier: f64::from_bits(self.jitter_multiplier_bits),
            overflow_frames: self.overflow_frames,
            target_estimator: match self.target_estimator.as_str() {
                "rfc3550" => TargetEstimator::Rfc3550,
                _ => TargetEstimator::DelayPercentile,
            },
            delay_quantile: f64::from_bits(self.delay_quantile_bits),
            safety_margin: f64::from_bits(self.safety_margin_bits),
            delay_window_seconds: f64::from_bits(self.delay_window_seconds_bits),
            target_fall_hold_seconds: f64::from_bits(self.target_fall_hold_seconds_bits),
            target_fall_step_seconds: f64::from_bits(self.target_fall_step_seconds_bits),
            outage_threshold_seconds: f64::from_bits(self.outage_threshold_seconds_bits),
            outage_settle_seconds: f64::from_bits(self.outage_settle_seconds_bits),
            latency_trim_slack_frames: self.latency_trim_slack_frames,
            latency_trim_window_seconds: f64::from_bits(self.latency_trim_window_seconds_bits),
            loss_horizon_frames: self.loss_horizon_frames,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EventJson {
    op: String,
    datagram: Option<String>,
    arrival_bits: Option<u64>,
    count: Option<usize>,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct ConcealmentJson {
    concealed_frames: usize,
    concealments: usize,
    fade_outs: usize,
    fade_ins: usize,
    crossfades: usize,
    opus_plc_frames: usize,
    decode_errors: usize,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct StreamJson {
    codec: u8,
    payload_bytes: usize,
    frame_slots: usize,
}

#[derive(Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct StatsJson {
    received: usize,
    redundant_received: usize,
    played: usize,
    recovered: usize,
    low_rate_recovered: usize,
    lost: usize,
    late: usize,
    redundant_late: usize,
    duplicates: usize,
    overflow_dropped: usize,
    trimmed: usize,
    underruns: usize,
    underrun_frames: usize,
    wait_frames: usize,
    rebuffers: usize,
    buffering_pops: usize,
    depth_frames: usize,
    target_frames: usize,
}

fn stats_json(s: &JitterBufferStats) -> StatsJson {
    StatsJson {
        received: s.received,
        redundant_received: s.redundant_received,
        played: s.played,
        recovered: s.recovered,
        low_rate_recovered: s.low_rate_recovered,
        lost: s.lost,
        late: s.late,
        redundant_late: s.redundant_late,
        duplicates: s.duplicates,
        overflow_dropped: s.overflow_dropped,
        trimmed: s.trimmed,
        underruns: s.underruns,
        underrun_frames: s.underrun_frames,
        wait_frames: s.wait_frames,
        rebuffers: s.rebuffers,
        buffering_pops: s.buffering_pops,
        depth_frames: s.depth_frames,
        target_frames: s.target_frames,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScenarioJson {
    name: String,
    config: ConfigJson,
    events: Vec<EventJson>,
    output: String,
    output_samples: usize,
    final_stats: StatsJson,
    concealment: ConcealmentJson,
    stream: Option<StreamJson>,
    partially_played_bits: u64,
}

#[derive(Deserialize)]
struct Golden {
    playout: Vec<ScenarioJson>,
}

fn scenarios() -> Vec<ScenarioJson> {
    let text = include_str!("fixtures/swift_golden.json");
    serde_json::from_str::<Golden>(text).expect("fixture parses").playout
}

fn replay(scenario: &ScenarioJson) {
    let name = &scenario.name;
    let buffer = JitterBuffer::new(scenario.config.config());
    let mut reader =
        PcmFrameReader::new(|p: &mut [u8], s: &mut [u8]| buffer.pop_into(p, s), OpusPlayoutDecoder::boxed());
    let mut output = Vec::with_capacity(scenario.output_samples);
    let mut chunk = vec![0f32; 4096];
    for event in &scenario.events {
        match event.op.as_str() {
            "insert" => {
                let bytes = base64_decode(event.datagram.as_deref().unwrap());
                let arrival = f64::from_bits(event.arrival_bits.unwrap());
                let datagram = AudioDatagram::decode(&bytes).expect("Swift datagram decodes");
                for packet in datagram.packets() {
                    buffer.insert(&packet, arrival);
                }
            }
            "read" => {
                let count = event.count.unwrap();
                chunk[..count].fill(f32::NAN);
                reader.read(&mut chunk[..count]);
                output.extend_from_slice(&chunk[..count]);
            }
            op => panic!("{name}: unknown op {op}"),
        }
    }

    let expected: Vec<f32> = base64_decode(&scenario.output)
        .as_chunks::<4>().0.iter()
        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .collect();
    assert_eq!(expected.len(), scenario.output_samples, "{name}: fixture length");
    assert_eq!(output.len(), expected.len(), "{name}: samples read");
    let first_difference = output.iter().zip(&expected).position(|(a, b)| a.to_bits() != b.to_bits());
    let max_diff = output.iter().zip(&expected).map(|(a, b)| (a - b).abs()).fold(0f32, f32::max);
    eprintln!(
        "swift_playout {name}: {} samples, max |Rust - Swift| = {max_diff:e} (bit-exact required: {})",
        output.len(),
        bit_exact()
    );
    if bit_exact() {
        assert!(
            first_difference.is_none(),
            "{name}: Rust output differs from Swift from sample {:?} (slot {:?}), max |diff| = {max_diff}",
            first_difference,
            first_difference.map(|i| i / 480)
        );
    } else {
        assert!(
            max_diff <= MAX_ABS_DIFF,
            "{name}: output drifts from Swift: max |diff| = {max_diff:e} > {MAX_ABS_DIFF:e}"
        );
    }

    let s = reader.stats();
    let concealment = ConcealmentJson {
        concealed_frames: s.concealed_frames,
        concealments: s.concealments,
        fade_outs: s.fade_outs,
        fade_ins: s.fade_ins,
        crossfades: s.crossfades,
        opus_plc_frames: s.opus_plc_frames,
        decode_errors: s.decode_errors,
    };
    assert_eq!(concealment, scenario.concealment, "{name}: concealment stats");
    assert_eq!(stats_json(&buffer.stats()), scenario.final_stats, "{name}: jitter-buffer stats");
    let stream = reader.stream().map(|st| StreamJson {
        codec: st.codec as u8,
        payload_bytes: st.payload_bytes,
        frame_slots: st.frame_slots,
    });
    assert_eq!(stream, scenario.stream, "{name}: stream readout");
    assert_eq!(
        reader.partially_played_frames().to_bits(),
        scenario.partially_played_bits,
        "{name}: partially played frames"
    );
}

#[test]
fn playout_matches_swift_reader() {
    let all = scenarios();
    let names: Vec<&str> = all.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["pcm-lan-5ms", "opus-lan-5ms", "opus-wan-20ms"]);
    // PCM first: it needs no libopus, so a failure there is the reader port.
    for scenario in &all {
        replay(scenario);
    }
    // Every path the scenarios claim to cover was hit (the generator checks
    // this too).
    assert!(all.iter().any(|s| s.concealment.opus_plc_frames > 0 && s.concealment.fade_outs > 0));
    assert!(all.iter().any(|s| s.final_stats.trimmed > 0 && s.concealment.crossfades > 0));
    assert!(all.iter().any(|s| s.stream.as_ref().is_some_and(|st| st.frame_slots == 4)));
}
