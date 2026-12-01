//! Byte-for-byte compatibility of bridge-proto with the Swift BridgeCore.
//!
//! Reads the `proto` section of the shared fixture
//! `crates/bridge-core/tests/fixtures/swift_golden.json` (written by
//! `tools/swift-golden`, see `Proto.swift`; `scripts/compat-check.sh`
//! regenerates it) and replays it through the Rust port: keepalives, mic
//! datagrams and the mic packer, the quality ladders and profile presets,
//! the data-rate estimate and the control protocol.

mod common;

use bridge_core::{AudioCodec, AudioPacket, AudioPacketFlags, JitterBufferConfig, JitterLatencyMode, StreamProfile, TargetEstimator};
use bridge_proto::control::{ControlMessage, ControlProtocolError};
use bridge_proto::keepalive::ReceiverKeepalive;
use bridge_proto::mic::{MicDatagram, MicJitterConfig, MicPacker};
use bridge_proto::quality::{
    decide_profile, InternetQuality, StreamDataRate, StreamEncoding, StreamPath, StreamProfileExt, StreamQuality,
    TailscalePath,
};
use bridge_proto::trust::NetworkAddressKind;
use serde::Deserialize;

// MARK: - Fixture model (mirrors Proto.swift)

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EntryJson {
    offset: u8,
    payload: String,
    frame_slots: usize,
    low_rate: bool,
}

#[derive(Deserialize)]
struct KeepaliveJson {
    name: String,
    hex: String,
    flags: Option<u8>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MicDatagramJson {
    name: String,
    codec: u8,
    flags: u8,
    sequence: u32,
    sample_time: u64,
    samples_per_frame: usize,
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
}

#[derive(Deserialize)]
struct MicPackerStepJson {
    frame: FrameJson,
    muted: bool,
    output: Vec<String>,
}

#[derive(Deserialize)]
struct MicPackerTraceJson {
    name: String,
    profile: u8,
    steps: Vec<MicPackerStepJson>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamQualityJson {
    raw: String,
    codec: u8,
    opus_bitrate: Option<u32>,
    payload_bitrate: u32,
    display_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InternetQualityJson {
    raw: String,
    quality: String,
    display_name: String,
    expected_megabytes_per_hour: i64,
    menu_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EncodingJson {
    name: String,
    quality: String,
    frame_slots: usize,
    copy_bitrate: Option<u32>,
    display_name: String,
}

#[derive(Deserialize, Debug, PartialEq)]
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

#[derive(Deserialize)]
struct ProfileJitterJson {
    mode: String,
    config: ConfigJson,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfileJson {
    profile: u8,
    display_name: String,
    stats_name: String,
    keepalive_interval_bits: u64,
    liveness_timeout_bits: u64,
    jitter: Vec<ProfileJitterJson>,
    mic_jitter: ConfigJson,
    quality_notes: Vec<Option<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DataRateJson {
    encoding: String,
    profile: u8,
    path: String,
    datagrams_per_second_bits: u64,
    payload_bytes_per_second_bits: u64,
    wire_bytes_per_second_bits: u64,
    largest_datagram: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DecisionJson {
    remote_kind: Option<String>,
    target_is_host_name: bool,
    expensive: bool,
    profile: u8,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PathClassifyJson {
    remote_kind: Option<String>,
    tailscale_path: Option<String>,
    path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ControlJson {
    name: String,
    payload: String,
    has_float: bool,
}

#[derive(Deserialize)]
struct ControlRejectJson {
    name: String,
    payload: String,
    error: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProtoGolden {
    keepalives: Vec<KeepaliveJson>,
    mic_datagrams: Vec<MicDatagramJson>,
    mic_packer_traces: Vec<MicPackerTraceJson>,
    stream_qualities: Vec<StreamQualityJson>,
    internet_qualities: Vec<InternetQualityJson>,
    encodings: Vec<EncodingJson>,
    profiles: Vec<ProfileJson>,
    data_rates: Vec<DataRateJson>,
    decisions: Vec<DecisionJson>,
    path_classifications: Vec<PathClassifyJson>,
    control: Vec<ControlJson>,
    control_rejects: Vec<ControlRejectJson>,
    connect_frame: String,
}

#[derive(Deserialize)]
struct Golden {
    generator: String,
    proto: ProtoGolden,
}

fn golden() -> ProtoGolden {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../bridge-core/tests/fixtures/swift_golden.json");
    let text = std::fs::read_to_string(path).expect("fixture missing: run scripts/compat-check.sh");
    let golden: Golden = serde_json::from_str(&text).expect("fixture has no proto section");
    assert!(golden.generator.contains("tools/swift-golden"));
    golden.proto
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn profile(raw: u8) -> StreamProfile {
    if raw == 1 {
        StreamProfile::Wan
    } else {
        StreamProfile::Lan
    }
}

fn codec(raw: u8) -> AudioCodec {
    AudioCodec::from_raw(raw).unwrap()
}

fn kind(raw: Option<&str>) -> Option<NetworkAddressKind> {
    raw.map(|r| serde_json::from_value(serde_json::Value::String(r.into())).unwrap())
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

/// The encodings of Proto.swift `qualityData()`, by name.
fn encoding_by_name(name: &str) -> StreamEncoding {
    if let Some(raw) = name.strip_prefix("lan-") {
        return StreamEncoding::lan(StreamQuality::from_raw_value(raw).unwrap());
    }
    if let Some(raw) = name.strip_prefix("wan-") {
        return StreamEncoding::wan(InternetQuality::from_raw_value(raw).unwrap());
    }
    match name {
        "opus96-10ms" => StreamEncoding::new(StreamQuality::Opus96, 2, None),
        "pcm-forced-20ms" => StreamEncoding::new(StreamQuality::Pcm, 4, Some(24_000)),
        other => panic!("unknown encoding {other}"),
    }
}

// MARK: - Tests

#[test]
fn keepalives_match_swift() {
    let golden = golden();
    assert_eq!(golden.keepalives.len(), 6);
    for case in &golden.keepalives {
        let bytes = unhex(&case.hex);
        assert_eq!(ReceiverKeepalive::decode(&bytes).map(|f| f.0), case.flags, "{}", case.name);
        // Only the two encoder outputs re-encode to themselves; Swift's decoder
        // ignores bytes 5-15, so "other-bits" decodes but is not canonical.
        if let (Some(flags), "plain" | "expensive") = (case.flags, case.name.as_str()) {
            assert_eq!(hex(&ReceiverKeepalive::encode(bridge_proto::keepalive::KeepaliveFlags(flags))), case.hex);
        }
    }
}

#[test]
fn mic_datagrams_decode_and_reencode_identically() {
    let golden = golden();
    assert!(!golden.mic_datagrams.is_empty());
    for case in &golden.mic_datagrams {
        let d = MicDatagram::decode(&unhex(&case.hex)).unwrap_or_else(|e| panic!("{}: {e:?}", case.name));
        assert_eq!(d.codec, codec(case.codec), "{}", case.name);
        assert_eq!(d.flags.0, case.flags, "{}", case.name);
        assert_eq!(d.sequence, case.sequence, "{}", case.name);
        assert_eq!(d.sample_time, case.sample_time, "{}", case.name);
        assert_eq!(d.samples_per_frame, case.samples_per_frame, "{}", case.name);
        assert_eq!(d.primary_count, case.primary_count, "{}", case.name);
        assert_eq!(d.profile, profile(case.profile), "{}", case.name);
        assert_eq!(d.entries.len(), case.entries.len(), "{}", case.name);
        for (actual, expected) in d.entries.iter().zip(&case.entries) {
            assert_eq!(actual.offset, expected.offset, "{}", case.name);
            assert_eq!(hex(&actual.payload), expected.payload, "{}", case.name);
            assert_eq!(actual.frame_slots, expected.frame_slots, "{}", case.name);
            assert_eq!(actual.low_rate, expected.low_rate, "{}", case.name);
        }
        assert_eq!(hex(&d.encoded()), case.hex, "{}", case.name);
    }
}

#[test]
fn mic_packer_traces_are_byte_identical() {
    let golden = golden();
    assert_eq!(golden.mic_packer_traces.len(), 4);
    for trace in &golden.mic_packer_traces {
        let mut packer = MicPacker::new();
        packer.profile = profile(trace.profile);
        for (index, step) in trace.steps.iter().enumerate() {
            let f = &step.frame;
            let frame = AudioPacket::new(codec(f.codec), f.sequence, f.sample_time, unhex(&f.payload))
                .with_flags(AudioPacketFlags(f.flags));
            let out: Vec<String> = packer.pack(frame, step.muted).iter().map(|d| hex(d)).collect();
            assert_eq!(out, step.output, "{} step {index}", trace.name);
        }
    }
}

#[test]
fn quality_ladders_match_swift() {
    let golden = golden();
    let rust: Vec<&str> = StreamQuality::ALL.iter().map(|q| q.raw_value()).collect();
    let swift: Vec<&str> = golden.stream_qualities.iter().map(|q| q.raw.as_str()).collect();
    assert_eq!(rust, swift, "StreamQuality.allCases order");
    for case in &golden.stream_qualities {
        let q = StreamQuality::from_raw_value(&case.raw).unwrap();
        assert_eq!(q.codec() as u8, case.codec, "{}", case.raw);
        assert_eq!(q.opus_bitrate(), case.opus_bitrate, "{}", case.raw);
        assert_eq!(q.payload_bitrate(), case.payload_bitrate, "{}", case.raw);
        assert_eq!(q.display_name(), case.display_name, "{}", case.raw);
        assert_eq!(serde_json::to_string(&q).unwrap(), format!("\"{}\"", case.raw));
    }
    let rust: Vec<&str> = InternetQuality::ALL.iter().map(|q| q.raw_value()).collect();
    let swift: Vec<&str> = golden.internet_qualities.iter().map(|q| q.raw.as_str()).collect();
    assert_eq!(rust, swift, "InternetQuality.allCases order");
    for case in &golden.internet_qualities {
        let q = InternetQuality::from_raw_value(&case.raw).unwrap();
        assert_eq!(q.quality().raw_value(), case.quality);
        assert_eq!(q.display_name(), case.display_name);
        assert_eq!(q.expected_megabytes_per_hour(), case.expected_megabytes_per_hour, "{}", case.raw);
        assert_eq!(q.menu_name(), case.menu_name);
    }
    for case in &golden.encodings {
        let e = encoding_by_name(&case.name);
        assert_eq!(e.quality.raw_value(), case.quality, "{}", case.name);
        assert_eq!(e.frame_slots, case.frame_slots, "{}", case.name);
        assert_eq!(e.copy_bitrate, case.copy_bitrate, "{}", case.name);
        assert_eq!(e.display_name(), case.display_name, "{}", case.name);
    }
}

#[test]
fn profile_presets_match_swift() {
    let golden = golden();
    assert_eq!(golden.profiles.len(), 2);
    for case in &golden.profiles {
        let p = profile(case.profile);
        assert_eq!(p.display_name(), case.display_name);
        assert_eq!(p.stats_name(), case.stats_name);
        assert_eq!(p.keepalive_interval().to_bits(), case.keepalive_interval_bits);
        assert_eq!(p.liveness_timeout().to_bits(), case.liveness_timeout_bits);
        for jitter in &case.jitter {
            let mode = match jitter.mode.as_str() {
                "low" => JitterLatencyMode::Low,
                "balanced" => JitterLatencyMode::Balanced,
                "safe" => JitterLatencyMode::Safe,
                other => panic!("unknown mode {other}"),
            };
            assert_eq!(config_json(&p.jitter_config(mode)), jitter.config, "{p:?} {}", jitter.mode);
        }
        assert_eq!(config_json(&JitterBufferConfig::mic(p)), case.mic_jitter, "{p:?} mic");
        let notes: Vec<Option<String>> =
            InternetQuality::ALL.iter().map(|&i| p.quality_note(StreamQuality::Opus192, i)).collect();
        assert_eq!(notes, case.quality_notes, "{p:?}");
    }
}

#[test]
fn data_rate_estimates_are_bit_identical() {
    let golden = golden();
    assert_eq!(golden.data_rates.len(), 120);
    for case in &golden.data_rates {
        let path: StreamPath = serde_json::from_value(serde_json::Value::String(case.path.clone())).unwrap();
        let e = StreamDataRate::estimate(&encoding_by_name(&case.encoding), profile(case.profile), path);
        let what = format!("{} {} {}", case.encoding, case.profile, case.path);
        assert_eq!(e.datagrams_per_second.to_bits(), case.datagrams_per_second_bits, "{what}");
        assert_eq!(e.payload_bytes_per_second.to_bits(), case.payload_bytes_per_second_bits, "{what}");
        assert_eq!(e.wire_bytes_per_second.to_bits(), case.wire_bytes_per_second_bits, "{what}");
        assert_eq!(e.largest_datagram, case.largest_datagram, "{what}");
    }
}

#[test]
fn profile_decisions_and_path_classification_match_swift() {
    let golden = golden();
    for case in &golden.decisions {
        let decided = decide_profile(kind(case.remote_kind.as_deref()), case.target_is_host_name, case.expensive);
        assert_eq!(decided as u8, case.profile, "{:?} {} {}", case.remote_kind, case.target_is_host_name, case.expensive);
    }
    for case in &golden.path_classifications {
        let ts = case.tailscale_path.as_deref().map(|p| match p {
            "direct" => TailscalePath::Direct,
            "relay" => TailscalePath::Relay,
            "unknown" => TailscalePath::Unknown,
            other => panic!("unknown Tailscale path {other}"),
        });
        let path = StreamPath::classify(kind(case.remote_kind.as_deref()), ts);
        assert_eq!(path.raw_value(), case.path, "{:?} {:?}", case.remote_kind, case.tailscale_path);
    }
}

#[test]
fn control_messages_are_byte_identical_both_ways() {
    let golden = golden();
    let catalog = common::catalog::control_catalog();
    let names: Vec<&str> = catalog.iter().map(|(n, _)| n.as_str()).collect();
    let swift_names: Vec<&str> = golden.control.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, swift_names, "catalogs differ");
    let mut float_messages = 0;
    for ((name, message), swift) in catalog.iter().zip(&golden.control) {
        // Swift → Rust: Swift's bytes decode to the same message.
        let decoded = ControlMessage::decode(swift.payload.as_bytes()).unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert_eq!(&decoded, message, "{name}: decode");
        // Rust encodes the same bytes, floats included.
        assert_eq!(String::from_utf8(message.payload()).unwrap(), swift.payload, "{name}: bytes");
        float_messages += usize::from(swift.has_float);
    }
    assert_eq!(float_messages, 7);
    assert_eq!(hex(&ControlMessage::Connect.frame()), golden.connect_frame);
}

#[test]
fn control_rejections_match_swift() {
    let golden = golden();
    assert_eq!(golden.control_rejects.len(), 11);
    for case in &golden.control_rejects {
        let actual = match ControlMessage::decode(case.payload.as_bytes()) {
            Ok(_) => "accepted".to_string(),
            Err(ControlProtocolError::Malformed) => "malformed".to_string(),
            Err(ControlProtocolError::VersionMismatch(v)) => format!("versionMismatch:{v}"),
            Err(ControlProtocolError::FrameTooLarge(n)) => format!("frameTooLarge:{n}"),
            Err(ControlProtocolError::EmptyFrame) => "emptyFrame".to_string(),
        };
        assert_eq!(actual, case.error, "{}", case.name);
    }
}
