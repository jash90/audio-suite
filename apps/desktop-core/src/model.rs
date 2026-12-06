//! What the window shows: plain serializable views built by
//! [`crate::app::AppCore::state`].


use bridge_core::JitterLatencyMode;
use bridge_engine::sender_internet::TailscaleState;
use bridge_core::StreamProfile;
use bridge_proto::quality::{InternetQuality, StreamPath, StreamProfileExt, StreamQuality};
use serde::Serialize;

use crate::peers::PeerView;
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

impl CaptureDevice {
    /// The device's own name: an output pick of a two-way device
    /// (`audio_io::output_pick`) without its suffix.
    pub fn label(&self) -> &str {
        match self.kind {
            DeviceKind::Output => audio_io::output_pick_device(&self.name).unwrap_or(&self.name),
            DeviceKind::Input => &self.name,
        }
    }
}

/// A device as macOS Sound settings list it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SoundDevice {
    /// Core Audio UID: stable, and unique where names are not (two phones
    /// of one name each lend a microphone).
    pub uid: String,
    pub name: String,
}

/// This Mac's output and input as System Settings > Sound shows them: the
/// devices it offers in each direction and the selected (default) one.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SystemSoundView {
    pub outputs: Vec<SoundDevice>,
    pub inputs: Vec<SoundDevice>,
    /// The default output's UID.
    pub output: Option<String>,
    /// The default input's UID.
    pub input: Option<String>,
    /// The default output's volume, 0 to 1, as the volume keys set it
    /// (`None`: that output has no volume control, as a display over HDMI).
    pub output_volume: Option<f32>,
}

impl SystemSoundView {
    pub fn devices(&self, input: bool) -> &[SoundDevice] {
        if input { &self.inputs } else { &self.outputs }
    }

    pub fn selected(&self, input: bool) -> Option<&str> {
        if input { self.input.as_deref() } else { self.output.as_deref() }
    }

    /// The selected device's name.
    pub fn selected_name(&self, input: bool) -> Option<&str> {
        let uid = self.selected(input)?;
        self.devices(input).iter().find(|d| d.uid == uid).map(|d| d.name.as_str())
    }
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
    /// Audio frames per second the capture tap delivers (48 000 when it
    /// runs on time; 0 while nothing is captured).
    pub tap_frames_per_second: f64,
    pub kilobytes_per_second: f64,
    pub session_megabytes: f64,
    pub megabytes_per_hour: f64,
    pub warning: Option<String>,
    /// The "Stream when the Mac's output is iPhone (Mac Audio Bridge)"
    /// toggle applies here (macOS).
    pub follow_supported: bool,
    /// Automatic mode runs: the sender follows the Mac's default output
    /// (`None`: manual mode, the device picker and Start / Stop).
    pub follow: Option<FollowView>,
    /// Automatic mode is on but cannot run (no driver, or its start
    /// failed): why, and that manual mode is used meanwhile.
    pub follow_note: Option<String>,
    /// A privacy permission that keeps the stream from working (Local
    /// Network, System Audio Recording); see [`crate::permissions`].
    pub permission: Option<crate::permissions::PermissionView>,
}

/// Automatic mode on the Send tab (Swift menu: the output buttons, "iPhone
/// used by …").
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowView {
    pub driver_installed: bool,
    /// "iPhone (Mac Audio Bridge)" is the Mac's default output.
    pub output_is_ours: bool,
    /// The default output's name.
    pub output_name: Option<String>,
    /// What "Switch back to …" restores (`None`: the built-in output).
    pub previous_output: Option<String>,
    /// A phone released this Mac with nowhere to switch back to: paused
    /// until "Resume streaming to iPhone".
    pub released: bool,
    /// The Mac that took the phone over.
    pub used_by: Option<String>,
    /// A failed output switch.
    pub problem: Option<String>,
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

/// Internet mode on the Send tab (Swift: the Tailscale status line, the
/// stream path and the "Manual address").
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InternetView {
    /// `on`, `notRunning`, `notInstalled` or `unknown` (not polled yet, or
    /// the CLI gave no answer).
    pub tailscale: String,
    pub tailscale_label: String,
    /// Where the audio goes while streaming: `lan`, `tailnet` or
    /// `internet` (`None`: not streaming).
    pub path: Option<String>,
    pub path_label: Option<String>,
    /// The stream goes to the manual address.
    pub manual_in_use: bool,
    /// The saved manual address (`ip:port`).
    pub manual_address: Option<String>,
    /// The manual address is chosen (it wins over the receivers).
    pub use_manual_address: bool,
    /// Tailnet peers to pick the manual address from (empty without a
    /// running Tailscale).
    pub peers: Vec<PeerView>,
    /// The Internet quality ([`bridge_proto::quality::InternetQuality`] raw
    /// value): the running sender's (a phone may change it), else the saved
    /// one.
    pub internet_quality: String,
    pub internet_qualities: Vec<Choice>,
    /// The profile and what it encodes while streaming ("Internet profile ·
    /// Opus 96 kbit/s", with the quality note when the LAN pick is not used).
    pub profile_note: Option<String>,
}

/// "Disconnect idle Bluetooth headphones" in the window.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BluetoothIdleView {
    /// This platform has a listener (macOS).
    pub supported: bool,
    pub enabled: bool,
    pub minutes: f64,
    /// The status line (also the tray menu's).
    pub status: String,
    /// Why it could not start or stopped (`None`: fine).
    pub error: Option<String>,
}

/// What plays on this computer, as the phone sees it.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NowPlayingView {
    pub title: String,
    pub artist: Option<String>,
    pub app: Option<String>,
    pub playing: bool,
    /// Changes with the picture; the window fetches it with
    /// [`crate::app::AppCore::artwork`] (kept out of the 1 Hz state).
    pub artwork_key: Option<String>,
}

/// Media control on the Send tab.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaView {
    /// The setting (applies to the next start; a running sender restarts).
    pub enabled: bool,
    /// The phone's play / pause / next / previous reach this computer's
    /// player right now (`None`: not sending).
    pub forwarding: Option<bool>,
    pub note: Option<String>,
    pub now_playing: Option<NowPlayingView>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiState {
    pub sender: SenderView,
    pub internet: InternetView,
    pub media: MediaView,
    pub bluetooth_idle: BluetoothIdleView,
    /// The phone microphone ("Talk through iPhone").
    pub mic: crate::app::MicView,
    pub receiver: ReceiverView,
    pub settings: Settings,
    pub capture_devices: Vec<CaptureDevice>,
    /// The Mac's own output and input (`None`: not macOS).
    pub system_sound: Option<SystemSoundView>,
    pub qualities: Vec<Choice>,
    pub latencies: Vec<Choice>,
    /// Why the settings could not be written (`None`: saved). The change
    /// is in use anyway; the window shows this on its error line until a
    /// write succeeds.
    pub save_error: Option<String>,
    /// "Launch at login" is registered but macOS waits for the user to
    /// allow it in System Settings > General > Login Items.
    pub login_needs_approval: bool,
}

pub fn quality_choices() -> Vec<Choice> {
    StreamQuality::LAN_CHOICES
        .iter()
        .map(|q| Choice { value: q.raw_value().to_owned(), label: q.display_name() })
        .collect()
}

pub fn internet_quality_choices() -> Vec<Choice> {
    InternetQuality::ALL
        .iter()
        .map(|q| Choice {
            value: q.raw_value().to_owned(),
            label: format!("{} (≈ {} MB/h)", q.display_name(), q.expected_megabytes_per_hour()),
        })
        .collect()
}

/// What the stream encodes now: the profile, the effective quality and, on
/// the Internet profile, why the LAN pick is not used.
pub fn profile_note(profile: StreamProfile, lan: StreamQuality, internet: InternetQuality) -> String {
    let effective = profile.effective_quality(lan, internet).display_name();
    match profile.quality_note(lan, internet) {
        Some(note) => format!("{} · {effective} · {note}", profile.display_name()),
        None => format!("{} · {effective}", profile.display_name()),
    }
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

/// The Tailscale state as the Send tab shows it: `(state, label)`. Mapped
/// one by one: `Unknown` and `ProbeFailed` say nothing about Tailscale (the
/// engine still tries the tailnet then), so they are never "on".
pub fn tailscale_view(state: &TailscaleState) -> (&'static str, String) {
    match state {
        TailscaleState::Running => ("on", "Tailscale is on: the phone can be reached over the Internet.".into()),
        TailscaleState::NotRunning(reason) => {
            let reason = reason.trim();
            let detail = if reason.is_empty() { String::new() } else { format!(" ({reason})") };
            ("notRunning", format!("Tailscale is not running{detail}: Wi-Fi only."))
        }
        TailscaleState::NotInstalled => ("notInstalled", "Tailscale is not installed: Wi-Fi only.".into()),
        TailscaleState::Unknown => ("unknown", "Checking Tailscale ...".into()),
        TailscaleState::ProbeFailed => ("unknown", "Tailscale did not answer; trying again.".into()),
    }
}

/// `(kind, label)` of the path a stream takes.
pub fn path_view(path: StreamPath, manual: bool) -> (&'static str, String) {
    let (kind, label) = match path {
        StreamPath::Local => ("lan", "Wi-Fi (LAN)"),
        StreamPath::TailscaleDirect => ("tailnet", "Tailscale, direct"),
        StreamPath::TailscaleRelay => ("tailnet", "Tailscale, relayed"),
        StreamPath::Tailscale => ("tailnet", "Tailscale"),
        StreamPath::Internet => ("internet", "Internet"),
    };
    let label = if manual { format!("Manual address, {label}") } else { label.to_owned() };
    (kind, label)
}

pub use bridge_engine::now_playing::artwork_key;

/// A `data:` URL for a JPEG (the window's CSP allows `data:` images).
pub fn jpeg_data_url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(23 + bytes.len().div_ceil(3) * 4);
    out.push_str("data:image/jpeg;base64,");
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], chunk.get(1).copied().unwrap_or(0), chunk.get(2).copied().unwrap_or(0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_urls_are_standard_padded_base64() {
        let url = |bytes: &[u8]| jpeg_data_url(bytes).trim_start_matches("data:image/jpeg;base64,").to_owned();
        assert_eq!(url(b""), "");
        assert_eq!(url(b"f"), "Zg==");
        assert_eq!(url(b"fo"), "Zm8=");
        assert_eq!(url(b"foo"), "Zm9v");
        assert_eq!(url(b"foobar"), "Zm9vYmFy");
        assert_eq!(url(&[0xFF, 0xD8, 0xFF, 0xE0]), "/9j/4A==");
        assert!(jpeg_data_url(b"x").starts_with("data:image/jpeg;base64,"));
    }

    #[test]
    fn every_tailscale_state_has_its_own_label() {
        assert_eq!(tailscale_view(&TailscaleState::Running).0, "on");
        let (state, label) = tailscale_view(&TailscaleState::NotRunning("Stopped".into()));
        assert_eq!(state, "notRunning");
        assert!(label.contains("(Stopped)"), "{label}");
        assert_eq!(tailscale_view(&TailscaleState::NotRunning(" ".into())).1, "Tailscale is not running: Wi-Fi only.");
        assert_eq!(tailscale_view(&TailscaleState::NotInstalled).0, "notInstalled");
        // Neither is an answer about Tailscale: never shown as "on".
        assert_eq!(tailscale_view(&TailscaleState::Unknown).0, "unknown");
        assert_eq!(tailscale_view(&TailscaleState::ProbeFailed).0, "unknown");
        assert_ne!(tailscale_view(&TailscaleState::Unknown).1, tailscale_view(&TailscaleState::ProbeFailed).1);
    }

    #[test]
    fn paths_map_to_lan_tailnet_or_internet() {
        assert_eq!(path_view(StreamPath::Local, false), ("lan", "Wi-Fi (LAN)".into()));
        assert_eq!(path_view(StreamPath::TailscaleDirect, false).0, "tailnet");
        assert_eq!(path_view(StreamPath::TailscaleRelay, false).0, "tailnet");
        assert_eq!(path_view(StreamPath::Tailscale, false).0, "tailnet");
        assert_eq!(path_view(StreamPath::Internet, false).0, "internet");
        assert_eq!(path_view(StreamPath::TailscaleRelay, true).1, "Manual address, Tailscale, relayed");
    }

    #[test]
    fn the_artwork_key_follows_the_bytes() {
        assert_eq!(artwork_key(b"abc"), artwork_key(b"abc"));
        assert_ne!(artwork_key(b"abc"), artwork_key(b"abd"));
    }
}
