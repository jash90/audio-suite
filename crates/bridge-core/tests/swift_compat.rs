//! Byte-for-byte compatibility with the Swift BridgeCore.
//!
//! `tests/fixtures/swift_golden.json` is produced by `tools/swift-golden`
//! from the Swift package in `apple/mac-audio-bridge` (`scripts/compat-check.sh`
//! regenerates it). Every check here replays the same inputs through the
//! Rust port and requires identical bytes and identical decisions.

use bridge_core::{
    source_tag, AudioCodec, AudioDatagram, AudioPacket, AudioPacketFlags, DatagramEntry, JitterBuffer,
    JitterBufferConfig, JitterLatencyMode, PlayoutSlot, RedundancyPacker, StreamProfile, TargetEstimator,
};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EntryJson {
    offset: u8,
    payload: String,
    frame_slots: usize,
    low_rate: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DatagramJson {
    name: String,
    codec: u8,
    flags: u8,
    sequence: u32,
    sample_time: u64,
    source: u32,
    primary_count: usize,
    profile: u8,
    entries: Vec<EntryJson>,
    hex: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FrameJson {
    codec: u8,
    flags: u8,
    sequence: u32,
    sample_time: u64,
    payload: String,
    frame_slots: usize,
    copy_payload: Option<String>,
    set_profile: Option<u8>,
}

#[derive(Deserialize)]
struct PackerStepJson {
    frame: FrameJson,
    output: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackerTraceJson {
    name: String,
    source_tag: u32,
    steps: Vec<PackerStepJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(Debug, PartialEq)]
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

fn config_json(c: &JitterBufferConfig) -> ConfigJson {
    ConfigJson {
        frame_duration_bits: c.frame_duration.to_bits(),
        min_target_frames: c.min_target_frames,
        max_target_frames: c.max_target_frames,
        jitter_multiplier_bits: c.jitter_multiplier.to_bits(),
        overflow_frames: c.overflow_frames,
        target_estimator: match c.target_estimator {
            TargetEstimator::Rfc3550 => "rfc3550".into(),
            TargetEstimator::DelayPercentile => "delayPercentile".into(),
        },
        delay_quantile_bits: c.delay_quantile.to_bits(),
        safety_margin_bits: c.safety_margin.to_bits(),
        delay_window_seconds_bits: c.delay_window_seconds.to_bits(),
        target_fall_hold_seconds_bits: c.target_fall_hold_seconds.to_bits(),
        target_fall_step_seconds_bits: c.target_fall_step_seconds.to_bits(),
        outage_threshold_seconds_bits: c.outage_threshold_seconds.to_bits(),
        outage_settle_seconds_bits: c.outage_settle_seconds.to_bits(),
        latency_trim_slack_frames: c.latency_trim_slack_frames,
        latency_trim_window_seconds_bits: c.latency_trim_window_seconds.to_bits(),
        loss_horizon_frames: c.loss_horizon_frames,
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct JitterEventJson {
    op: String,
    sequence: Option<u32>,
    sample_time: Option<u64>,
    arrival_bits: Option<u64>,
    redundant: Option<bool>,
    flags: Option<u8>,
    frame_slots: Option<usize>,
    low_rate: Option<bool>,
    payload: Option<String>,
    kind: Option<String>,
    result_sequence: Option<u32>,
    result_sample_time: Option<u64>,
    result_payload: Option<String>,
    recovered: Option<bool>,
    part: Option<usize>,
    result_frame_slots: Option<usize>,
    has_skipped: Option<bool>,
    skipped_payload: Option<String>,
    low_rate_copy: Option<bool>,
    result_flags: Option<u8>,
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JitterTraceJson {
    name: String,
    config: ConfigJson,
    events: Vec<JitterEventJson>,
    final_stats: StatsJson,
}

#[derive(Deserialize)]
struct SourceTagJson {
    id: String,
    tag: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Golden {
    datagrams: Vec<DatagramJson>,
    packer_traces: Vec<PackerTraceJson>,
    jitter_traces: Vec<JitterTraceJson>,
    source_tags: Vec<SourceTagJson>,
}

fn golden() -> Golden {
    let text = include_str!("fixtures/swift_golden.json");
    serde_json::from_str(text).expect("fixture parses")
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn codec(raw: u8) -> AudioCodec {
    AudioCodec::from_raw(raw).expect("known codec")
}

fn profile(raw: u8) -> StreamProfile {
    if raw == 1 {
        StreamProfile::Wan
    } else {
        StreamProfile::Lan
    }
}

fn datagram_from_fields(d: &DatagramJson) -> AudioDatagram {
    AudioDatagram {
        codec: codec(d.codec),
        flags: AudioPacketFlags(d.flags),
        sequence: d.sequence,
        sample_time: d.sample_time,
        source: d.source,
        primary_count: d.primary_count,
        profile: profile(d.profile),
        entries: d
            .entries
            .iter()
            .map(|e| DatagramEntry {
                offset: e.offset,
                payload: unhex(&e.payload),
                frame_slots: e.frame_slots,
                low_rate: e.low_rate,
            })
            .collect(),
    }
}

#[test]
fn datagrams_encode_and_decode_like_swift() {
    let golden = golden();
    assert!(!golden.datagrams.is_empty());
    for d in &golden.datagrams {
        let expected = datagram_from_fields(d);
        // Rust encodes the same fields to the bytes Swift produced...
        assert_eq!(hex(&expected.encoded()), d.hex, "encode {}", d.name);
        // ...and decodes Swift's bytes back to the same fields.
        let decoded = AudioDatagram::decode(&unhex(&d.hex)).unwrap_or_else(|e| panic!("decode {}: {e:?}", d.name));
        assert_eq!(decoded, expected, "decode {}", d.name);
    }
}

#[test]
fn redundancy_packer_matches_swift_trace() {
    let golden = golden();
    for trace in &golden.packer_traces {
        let mut packer = RedundancyPacker::default();
        packer.source_tag = trace.source_tag;
        for (index, step) in trace.steps.iter().enumerate() {
            let f = &step.frame;
            let mut out = Vec::new();
            if let Some(p) = f.set_profile {
                out.extend(packer.set_profile(profile(p)));
            }
            let mut frame = AudioPacket::new(codec(f.codec), f.sequence, f.sample_time, unhex(&f.payload))
                .with_flags(AudioPacketFlags(f.flags));
            frame.frame_slots = f.frame_slots;
            frame.copy_payload = f.copy_payload.as_deref().map(unhex);
            out.extend(packer.pack(frame));
            let out: Vec<String> = out.iter().map(|d| hex(d)).collect();
            assert_eq!(out, step.output, "{} step {index}", trace.name);
        }
    }
}

fn config_for(name: &str) -> JitterBufferConfig {
    match name {
        "lan-5ms-default" => JitterBufferConfig::default(),
        "lan-5ms-frame-count" => JitterBufferConfig {
            min_target_frames: 4,
            max_target_frames: 8,
            overflow_frames: 16,
            latency_trim_slack_frames: Some(2),
            ..JitterBufferConfig::default()
        },
        "balanced-5ms" => JitterBufferConfig::latency(JitterLatencyMode::Balanced),
        "low-20ms-wan" => JitterBufferConfig::latency(JitterLatencyMode::Low),
        "lossy-no-redundancy" => JitterBufferConfig::default(),
        other => panic!("unknown jitter trace {other}"),
    }
}

#[test]
fn jitter_buffer_replays_swift_traces_identically() {
    let golden = golden();
    assert_eq!(golden.jitter_traces.len(), 5);
    for trace in &golden.jitter_traces {
        let config = config_for(&trace.name);
        // The configuration presets themselves must agree, field by field.
        assert_eq!(config_json(&config), trace.config, "{} config", trace.name);

        let buffer = JitterBuffer::new(config);
        let mut payload = vec![0u8; JitterBuffer::MAX_FRAME_PAYLOAD_BYTES];
        let mut skipped = vec![0u8; JitterBuffer::MAX_FRAME_PAYLOAD_BYTES];
        for (index, e) in trace.events.iter().enumerate() {
            match e.op.as_str() {
                "insert" => {
                    let mut p = AudioPacket::new(
                        AudioCodec::Opus,
                        e.sequence.unwrap(),
                        e.sample_time.unwrap(),
                        unhex(e.payload.as_deref().unwrap()),
                    )
                    .with_flags(AudioPacketFlags(e.flags.unwrap()));
                    p.is_redundant = e.redundant.unwrap();
                    p.frame_slots = e.frame_slots.unwrap();
                    p.is_low_rate_copy = e.low_rate.unwrap();
                    buffer.insert(&p, f64::from_bits(e.arrival_bits.unwrap()));
                }
                "pop" => {
                    let at = || format!("{} event {index}", trace.name);
                    let slot = buffer.pop_into(&mut payload, &mut skipped);
                    match (e.kind.as_deref().unwrap(), slot) {
                        ("frame", PlayoutSlot::Frame(f)) => {
                            assert_eq!(f.sequence, e.result_sequence.unwrap(), "{} seq", at());
                            assert_eq!(f.sample_time, e.result_sample_time.unwrap(), "{} time", at());
                            assert_eq!(hex(&payload[..f.byte_count]), e.result_payload.as_deref().unwrap(), "{} payload", at());
                            assert_eq!(f.recovered, e.recovered.unwrap(), "{} recovered", at());
                            assert_eq!(f.part, e.part.unwrap(), "{} part", at());
                            assert_eq!(f.frame_slots, e.result_frame_slots.unwrap(), "{} slots", at());
                            assert_eq!(f.has_skipped, e.has_skipped.unwrap(), "{} has_skipped", at());
                            assert_eq!(
                                hex(&skipped[..f.skipped_byte_count]),
                                e.skipped_payload.as_deref().unwrap(),
                                "{} skipped",
                                at()
                            );
                            assert_eq!(f.low_rate_copy, e.low_rate_copy.unwrap(), "{} low_rate", at());
                            assert_eq!(f.flags.0, e.result_flags.unwrap(), "{} flags", at());
                        }
                        ("lost", PlayoutSlot::Lost { sequence }) => {
                            assert_eq!(sequence, e.result_sequence.unwrap(), "{} lost seq", at())
                        }
                        ("underrun", PlayoutSlot::Underrun) | ("buffering", PlayoutSlot::Buffering) => {}
                        (kind, slot) => panic!("{}: Swift popped {kind}, Rust popped {slot:?}", at()),
                    }
                }
                other => panic!("unknown op {other}"),
            }
        }
        let s = buffer.stats();
        let actual = StatsJson {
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
        };
        assert_eq!(actual, trace.final_stats, "{} final stats", trace.name);
    }
}

#[test]
fn source_tags_match_swift() {
    for t in golden().source_tags {
        assert_eq!(source_tag(&t.id), t.tag, "source tag of {:?}", t.id);
    }
}
