//! What the window shows: plain serializable views built by
//! [`crate::app::AppCore::state`].

use bridge_core::JitterLatencyMode;
use bridge_proto::quality::StreamQuality;
use serde::Serialize;

use crate::settings::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum DeviceKind {
    Input,
    /// Captured as a loopback (macOS 14.6+ process tap).
    Output,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CaptureDevice {
    pub name: String,
    pub kind: DeviceKind,
    /// Mac Audio Bridge's virtual output ("iPhone (Mac Audio Bridge)"):
    /// the usual pick, apps play there and the sender captures it.
    pub bridge: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MacEntry {
    pub name: String,
    /// This computer's own sender (same source id).
    pub this_computer: bool,
}

/// One option of a picker.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Choice {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SenderView {
    pub running: bool,
    pub name: String,
    pub device: String,
    pub streaming_to: Option<String>,
    /// `connecting`, `alive`, `idle`, `noResponse` (bridge-proto raw values).
    pub link: Option<String>,
    pub quality: String,
    pub volume: f32,
    pub muted: bool,
    pub phones: Vec<String>,
    pub receivers: Vec<String>,
    /// The persisted receiver pick (`None`: automatic).
    pub selected_receiver: Option<String>,
    pub audio_playing: bool,
    pub packets_per_second: f64,
    pub kilobytes_per_second: f64,
    pub session_megabytes: f64,
    pub megabytes_per_hour: f64,
    pub warning: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiverView {
    pub running: bool,
    pub mac: Option<String>,
    pub connected: bool,
    pub streaming_here: bool,
    pub mac_playing: bool,
    pub receiving: bool,
    pub output_device: Option<String>,
    pub latency_ms: Option<f64>,
    pub latency: String,
    pub volume: f32,
    pub macs: Vec<MacEntry>,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiState {
    pub sender: SenderView,
    pub receiver: ReceiverView,
    pub settings: Settings,
    pub capture_devices: Vec<CaptureDevice>,
    pub qualities: Vec<Choice>,
    pub latencies: Vec<Choice>,
}

pub fn quality_choices() -> Vec<Choice> {
    StreamQuality::LAN_CHOICES
        .iter()
        .map(|q| Choice { value: q.raw_value().to_owned(), label: q.display_name() })
        .collect()
}

pub const LATENCIES: [JitterLatencyMode; 3] =
    [JitterLatencyMode::Low, JitterLatencyMode::Balanced, JitterLatencyMode::Safe];

pub fn latency_name(mode: JitterLatencyMode) -> &'static str {
    match mode {
        JitterLatencyMode::Low => "low",
        JitterLatencyMode::Balanced => "balanced",
        JitterLatencyMode::Safe => "safe",
    }
}

pub fn parse_latency(raw: &str) -> Option<JitterLatencyMode> {
    LATENCIES.into_iter().find(|m| latency_name(*m) == raw)
}

pub fn latency_choices() -> Vec<Choice> {
    let label = |mode| match mode {
        JitterLatencyMode::Low => "Low",
        JitterLatencyMode::Balanced => "Balanced",
        JitterLatencyMode::Safe => "Safe (Wi-Fi trouble)",
    };
    LATENCIES.iter().map(|m| Choice { value: latency_name(*m).to_owned(), label: label(*m).to_owned() }).collect()
}

/// Datagrams per second from two cumulative counts.
pub fn rate(previous: Option<(u64, f64)>, current: (u64, f64)) -> f64 {
    match previous {
        Some((count, at)) if current.1 > at && current.0 >= count => (current.0 - count) as f64 / (current.1 - at),
        _ => 0.0,
    }
}
