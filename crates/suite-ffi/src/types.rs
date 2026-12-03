//! Plain values crossing the FFI: configuration, enums mirrored from the
//! engine crates, the error type.
//!
//! The engine's own types are not exported directly: UniFFI needs its derive
//! on the type, and the engine crates stay free of binding concerns. Each
//! mirror converts both ways where both directions are used.

use std::net::IpAddr;

use bridge_core::StreamProfile as ProtoProfile;
use bridge_core::{AudioCodec, JitterLatencyMode, StallReason};
use bridge_engine::SendError;
use bridge_proto::control::{ControlProtocol, SourceStatus};
use bridge_proto::media::MediaCommand as ProtoMediaCommand;
use bridge_proto::quality::InternetQuality as ProtoInternetQuality;
use bridge_proto::quality::StreamPath as ProtoPath;
use bridge_proto::quality::StreamQuality as ProtoQuality;
use bridge_proto::selection::ReceiverService;
use bridge_proto::trust::NetworkAddressKind;

/// The jitter buffer's latency preset (Swift `JitterLatencyMode`).
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum LatencyMode {
    Low,
    Balanced,
    Safe,
}

impl From<LatencyMode> for JitterLatencyMode {
    fn from(mode: LatencyMode) -> Self {
        match mode {
            LatencyMode::Low => JitterLatencyMode::Low,
            LatencyMode::Balanced => JitterLatencyMode::Balanced,
            LatencyMode::Safe => JitterLatencyMode::Safe,
        }
    }
}

impl LatencyMode {
    /// The stats-line name (Swift `rawValue`).
    pub fn name(self) -> &'static str {
        match self {
            LatencyMode::Low => "low",
            LatencyMode::Balanced => "balanced",
            LatencyMode::Safe => "safe",
        }
    }
}

/// The Mac's LAN codec setting (Swift `StreamQuality`).
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamQuality {
    Opus192,
    Opus128,
    Opus96,
    Opus64,
    Opus48,
    Pcm,
}

impl From<StreamQuality> for ProtoQuality {
    fn from(quality: StreamQuality) -> Self {
        match quality {
            StreamQuality::Opus192 => ProtoQuality::Opus192,
            StreamQuality::Opus128 => ProtoQuality::Opus128,
            StreamQuality::Opus96 => ProtoQuality::Opus96,
            StreamQuality::Opus64 => ProtoQuality::Opus64,
            StreamQuality::Opus48 => ProtoQuality::Opus48,
            StreamQuality::Pcm => ProtoQuality::Pcm,
        }
    }
}

impl From<ProtoQuality> for StreamQuality {
    fn from(quality: ProtoQuality) -> Self {
        match quality {
            ProtoQuality::Opus192 => StreamQuality::Opus192,
            ProtoQuality::Opus128 => StreamQuality::Opus128,
            ProtoQuality::Opus96 => StreamQuality::Opus96,
            ProtoQuality::Opus64 => StreamQuality::Opus64,
            ProtoQuality::Opus48 => StreamQuality::Opus48,
            ProtoQuality::Pcm => StreamQuality::Pcm,
        }
    }
}

/// The Internet profile's quality ladder (control version 5).
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum InternetQuality {
    High,
    Standard,
    Saver,
    Floor,
}

impl From<InternetQuality> for ProtoInternetQuality {
    fn from(quality: InternetQuality) -> Self {
        match quality {
            InternetQuality::High => ProtoInternetQuality::High,
            InternetQuality::Standard => ProtoInternetQuality::Standard,
            InternetQuality::Saver => ProtoInternetQuality::Saver,
            InternetQuality::Floor => ProtoInternetQuality::Floor,
        }
    }
}

impl From<ProtoInternetQuality> for InternetQuality {
    fn from(quality: ProtoInternetQuality) -> Self {
        match quality {
            ProtoInternetQuality::High => InternetQuality::High,
            ProtoInternetQuality::Standard => InternetQuality::Standard,
            ProtoInternetQuality::Saver => InternetQuality::Saver,
            ProtoInternetQuality::Floor => InternetQuality::Floor,
        }
    }
}

/// A playback command for the Mac's Now Playing app (control version 2).
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaCommand {
    Play,
    Pause,
    TogglePlayPause,
    NextTrack,
    PreviousTrack,
}

impl From<MediaCommand> for ProtoMediaCommand {
    fn from(command: MediaCommand) -> Self {
        match command {
            MediaCommand::Play => ProtoMediaCommand::Play,
            MediaCommand::Pause => ProtoMediaCommand::Pause,
            MediaCommand::TogglePlayPause => ProtoMediaCommand::TogglePlayPause,
            MediaCommand::NextTrack => ProtoMediaCommand::NextTrack,
            MediaCommand::PreviousTrack => ProtoMediaCommand::PreviousTrack,
        }
    }
}

/// Codec of the stream being played.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Pcm16,
    Opus,
}

impl From<AudioCodec> for Codec {
    fn from(codec: AudioCodec) -> Self {
        match codec {
            AudioCodec::Pcm16 => Codec::Pcm16,
            AudioCodec::Opus => Codec::Opus,
        }
    }
}

impl Codec {
    /// The stats-line name (Swift `StreamQuality.statsName`).
    pub fn name(self) -> &'static str {
        match self {
            Codec::Pcm16 => "pcm16",
            Codec::Opus => "opus",
        }
    }
}

/// LAN (5 ms frames) or WAN (20 ms frames, Internet mode) stream profile.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamProfile {
    Lan,
    Wan,
}

impl From<ProtoProfile> for StreamProfile {
    fn from(profile: ProtoProfile) -> Self {
        match profile {
            ProtoProfile::Lan => StreamProfile::Lan,
            ProtoProfile::Wan => StreamProfile::Wan,
        }
    }
}

impl StreamProfile {
    pub fn name(self) -> &'static str {
        match self {
            StreamProfile::Lan => "lan",
            StreamProfile::Wan => "wan",
        }
    }
}

/// How the Mac's stream reaches this phone, as the Mac reports it.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamPath {
    Local,
    TailscaleDirect,
    TailscaleRelay,
    /// Over the tailnet, direct vs relay not known (yet).
    Tailscale,
    Internet,
}

impl From<ProtoPath> for StreamPath {
    fn from(path: ProtoPath) -> Self {
        match path {
            ProtoPath::Local => StreamPath::Local,
            ProtoPath::TailscaleDirect => StreamPath::TailscaleDirect,
            ProtoPath::TailscaleRelay => StreamPath::TailscaleRelay,
            ProtoPath::Tailscale => StreamPath::Tailscale,
            ProtoPath::Internet => StreamPath::Internet,
        }
    }
}

/// Which network an address belongs to, for the control trust rule and the
/// path readout.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetworkKind {
    Loopback,
    Lan,
    Tailnet,
    Other,
}

impl From<NetworkAddressKind> for NetworkKind {
    fn from(kind: NetworkAddressKind) -> Self {
        match kind {
            NetworkAddressKind::Loopback => NetworkKind::Loopback,
            NetworkAddressKind::Lan => NetworkKind::Lan,
            NetworkAddressKind::Tailnet => NetworkKind::Tailnet,
            NetworkAddressKind::Other => NetworkKind::Other,
        }
    }
}

/// Why the playout watchdog asks for an audio restart.
#[derive(uniffi::Enum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum StallKind {
    /// Packets arrive but the render callback is not called: the app's audio
    /// engine stopped (interruption, route change).
    RenderStopped,
    /// The render callback runs, but nothing playable reaches it.
    NothingPlayable,
}

impl From<StallReason> for StallKind {
    fn from(reason: StallReason) -> Self {
        match reason {
            StallReason::RenderStopped => StallKind::RenderStopped,
            StallReason::NothingPlayable => StallKind::NothingPlayable,
        }
    }
}

/// Which audio streams (source tags) the session lets through: the app's
/// source arbiter sets it (Swift `SourceArbiter.gateMode`), as it did for the
/// Swift `UDPReceiver`. A session starts with `AdoptAny` and no exclusions.
#[derive(uniffi::Enum, Clone, Debug, PartialEq, Eq)]
pub enum GateMode {
    /// Only this Mac's stream (the active source).
    Locked { tag: u32 },
    /// No Mac is active: adopt the first stream whose tag is not excluded
    /// (Macs the user released or disconnected), reported as
    /// [`crate::ReceiverEvent::SourceAdopted`].
    AdoptAny { excluding: Vec<u32> },
}

impl From<GateMode> for bridge_proto::arbiter::SourceGateMode {
    fn from(mode: GateMode) -> Self {
        match mode {
            GateMode::Locked { tag } => Self::Locked(tag),
            GateMode::AdoptAny { excluding } => Self::AdoptAny { excluding: excluding.into_iter().collect() },
        }
    }
}

/// Where the control connection goes.
///
/// Discovery stays on the platform: iOS browses with `NWBrowser` (raw
/// multicast sockets need Apple's multicast entitlement), Android with
/// `NsdManager` (multicast needs a `MulticastLock`). The app hands the
/// resolved Mac to [`crate::Receiver::set_source`].
#[derive(uniffi::Enum, Clone, Debug, PartialEq, Eq)]
pub enum SourceTarget {
    /// Playback only, no control connection (the app keeps its own control
    /// clients, or none is chosen yet).
    None,
    /// A Mac resolved by the platform browser (`_macaudiosrc._tcp`).
    /// `addresses` are IP literals; unparsable entries are skipped.
    Service { instance_name: String, host_name: String, addresses: Vec<String>, port: u16 },
    /// A typed or remembered host. `port` 0 means the Mac's fixed control
    /// port (49001).
    Host { host: String, port: u16 },
}

impl SourceTarget {
    pub(crate) fn to_control(&self) -> Option<bridge_engine::ControlTarget> {
        match self {
            SourceTarget::None => None,
            SourceTarget::Service { instance_name, host_name, addresses, port } => {
                Some(bridge_engine::ControlTarget::Service(discovery::ServiceInstance {
                    service_type: discovery::SOURCE_SERVICE_TYPE.to_owned(),
                    instance_name: instance_name.clone(),
                    host_name: host_name.clone(),
                    addresses: addresses
                        .iter()
                        .filter_map(|a| a.trim_matches(['[', ']']).parse::<IpAddr>().ok())
                        .collect(),
                    port: *port,
                    txt: Vec::new(),
                }))
            }
            SourceTarget::Host { host, port } => Some(bridge_engine::ControlTarget::Host {
                host: host.clone(),
                port: if *port == 0 { ControlProtocol::PREFERRED_PORT } else { *port },
            }),
        }
    }

    /// The name shown until the Mac's status names itself.
    pub(crate) fn display_name(&self) -> Option<String> {
        match self {
            SourceTarget::None => None,
            SourceTarget::Service { instance_name, .. } => Some(instance_name.clone()),
            SourceTarget::Host { host, .. } => Some(host.clone()),
        }
    }
}

/// Settings of a receiver session ([`crate::Receiver::start`]).
#[derive(uniffi::Record, Clone, Debug, PartialEq)]
pub struct ReceiverConfig {
    /// Stable per install (Swift `phoneID`), sent in the control hello.
    pub receiver_id: String,
    /// The `_macaudiobridge._udp` instance name the app registered (phone
    /// name and receiver service in the hello).
    pub advertised_name: String,
    /// "wifi", "wired", "cellular" or "other" (hello `network`).
    pub network: String,
    /// This phone's tailnet addresses, sent in the hello (Internet mode).
    pub tailnet_addresses: Vec<String>,
    pub latency: LatencyMode,
    /// Cellular / hotspot: keepalives and hello ask the Mac for the WAN
    /// profile.
    pub expensive_path: bool,
    /// First UDP port to try (49000 like the iOS app); 0 takes any free port.
    /// The bound port is [`crate::Receiver::udp_port`]; the app advertises it.
    pub udp_port: u16,
    /// Also listen on IPv6.
    pub ipv6: bool,
    pub source: SourceTarget,
    /// Send `connect` ("Use this Mac") after the Mac's first status, like the
    /// desktop `--source`. Off: hello only, the Mac's menu decides.
    pub connect_on_status: bool,
    /// Run the playout watchdog and report stalls as
    /// [`crate::ReceiverEvent::AudioStalled`]; the app restarts its audio
    /// engine in response.
    pub watchdog: bool,
}

/// The defaults the iOS app uses: Balanced, port 49000, IPv6, no control
/// target, watchdog on.
#[uniffi::export]
pub fn default_receiver_config(receiver_id: String, advertised_name: String) -> ReceiverConfig {
    ReceiverConfig {
        receiver_id,
        advertised_name,
        network: "wifi".to_owned(),
        tailnet_addresses: Vec::new(),
        latency: LatencyMode::Balanced,
        expensive_path: false,
        udp_port: ReceiverService::PREFERRED_PORT,
        ipv6: true,
        source: SourceTarget::None,
        connect_on_status: false,
        watchdog: true,
    }
}

/// The receiver's Bonjour instance name: "<device name> <suffix>", the
/// device part trimmed (Swift `ReceiverService.serviceName`).
#[uniffi::export]
pub fn receiver_service_name(device_name: String, suffix: String) -> String {
    ReceiverService::service_name(&device_name, &suffix)
}

/// Version of this crate, for the app's about screen and logs.
#[uniffi::export]
pub fn engine_version() -> String {
    env!("CARGO_PKG_VERSION").to_owned()
}

/// The Mac's last status, as the phone UI needs it.
#[derive(uniffi::Record, Clone, Debug, PartialEq)]
pub struct SourceInfo {
    pub name: String,
    pub source_id: String,
    pub audio_playing: bool,
    pub streaming_to_you: bool,
    /// Receiver the Mac streams to (any phone), `None` when not streaming.
    pub streaming_to: Option<String>,
    /// "iPhone (Mac Audio Bridge)" is the Mac's default output.
    pub output_is_ours: bool,
    pub output_device_name: Option<String>,
    pub problem: Option<String>,
    pub quality: StreamQuality,
    pub internet_quality: Option<InternetQuality>,
    pub profile: Option<StreamProfile>,
    /// Why the stream's quality differs from `quality` (WAN cap).
    pub quality_note: Option<String>,
    /// Path of the stream to this phone (the iOS path readout).
    pub path: Option<StreamPath>,
    /// Tag carried in this Mac's audio datagrams.
    pub source_tag: u32,
    /// Name of the Mac that took the phone over from this one.
    pub used_by: Option<String>,
    /// The Mac's tailnet addresses (IPv4 first), for the Internet path.
    pub tailnet_addresses: Vec<String>,
    /// About MB per hour at the current rate, and wire bytes sent in the
    /// current streaming session.
    pub megabytes_per_hour: Option<f64>,
    pub session_bytes: Option<i64>,
    pub driver_installed: bool,
    /// Virtual-device volume, 0...1.
    pub volume: f32,
    pub muted: bool,
    pub protocol_version: Option<i64>,
}

impl From<&SourceStatus> for SourceInfo {
    fn from(status: &SourceStatus) -> Self {
        Self {
            name: status.name.clone(),
            source_id: status.source_id.clone(),
            audio_playing: status.audio_playing,
            streaming_to_you: status.streaming_to_you,
            streaming_to: status.streaming_to.clone(),
            output_is_ours: status.output_is_ours,
            output_device_name: status.output_device_name.clone(),
            problem: status.problem.clone(),
            quality: status.quality.into(),
            internet_quality: status.internet_quality.map(Into::into),
            profile: status.profile.map(Into::into),
            quality_note: status.quality_note.clone(),
            path: status.path.map(Into::into),
            source_tag: status.source_tag,
            used_by: status.used_by.clone(),
            tailnet_addresses: status.tailnet_addresses.clone().unwrap_or_default(),
            megabytes_per_hour: status.megabytes_per_hour,
            session_bytes: status.session_bytes,
            driver_installed: status.driver_installed,
            volume: status.volume,
            muted: status.muted,
            protocol_version: status.protocol_version,
        }
    }
}

/// Errors of the session and its control actions.
#[derive(uniffi::Error, Clone, Debug, PartialEq)]
pub enum ReceiverError {
    /// No control connection is up (none configured, or still connecting).
    NotConnected,
    /// The Mac's control protocol is too old for this message.
    UnsupportedByPeer { required: i64, peer: Option<i64> },
    /// A socket or thread could not be created.
    Io { reason: String },
    /// The session was stopped.
    Stopped,
}

impl std::fmt::Display for ReceiverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReceiverError::NotConnected => write!(f, "no control connection to a Mac"),
            ReceiverError::UnsupportedByPeer { required, peer } => match peer {
                Some(peer) => write!(f, "the Mac speaks control version {peer}; version {required} is needed"),
                None => write!(f, "the Mac's control version is unknown; version {required} is needed"),
            },
            ReceiverError::Io { reason } => write!(f, "{reason}"),
            ReceiverError::Stopped => write!(f, "the receiver was stopped"),
        }
    }
}

impl std::error::Error for ReceiverError {}

impl From<SendError> for ReceiverError {
    fn from(error: SendError) -> Self {
        match error {
            SendError::NotConnected => ReceiverError::NotConnected,
            SendError::UnsupportedByPeer { required, peer } => ReceiverError::UnsupportedByPeer { required, peer },
            SendError::Io(kind) => ReceiverError::Io { reason: format!("control send: {kind:?}") },
        }
    }
}

impl From<std::io::Error> for ReceiverError {
    fn from(error: std::io::Error) -> Self {
        ReceiverError::Io { reason: error.to_string() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_target_defaults_to_the_control_port() {
        let target = SourceTarget::Host { host: "studio.local".into(), port: 0 };
        assert_eq!(
            target.to_control(),
            Some(bridge_engine::ControlTarget::Host { host: "studio.local".into(), port: 49_001 })
        );
        assert_eq!(SourceTarget::None.to_control(), None);
    }

    #[test]
    fn service_target_keeps_parsable_addresses() {
        let target = SourceTarget::Service {
            instance_name: "Studio".into(),
            host_name: "studio.local.".into(),
            addresses: vec!["192.168.1.20".into(), "[fe80::1]".into(), "not an ip".into()],
            port: 49_001,
        };
        let Some(bridge_engine::ControlTarget::Service(instance)) = target.to_control() else { panic!() };
        assert_eq!(instance.addresses.len(), 2);
        assert_eq!(instance.service_type, "_macaudiosrc._tcp");
        assert_eq!(target.display_name().as_deref(), Some("Studio"));
    }

    #[test]
    fn enums_round_trip_through_the_engine_types() {
        for quality in ProtoQuality::ALL {
            assert_eq!(ProtoQuality::from(StreamQuality::from(quality)), quality);
        }
        for quality in ProtoInternetQuality::ALL {
            assert_eq!(ProtoInternetQuality::from(InternetQuality::from(quality)), quality);
        }
        assert_eq!(JitterLatencyMode::from(LatencyMode::Safe), JitterLatencyMode::Safe);
        assert_eq!(LatencyMode::Low.name(), "low");
    }

    #[test]
    fn send_errors_map_to_receiver_errors() {
        assert_eq!(ReceiverError::from(SendError::NotConnected), ReceiverError::NotConnected);
        assert_eq!(
            ReceiverError::from(SendError::UnsupportedByPeer { required: 2, peer: Some(1) }),
            ReceiverError::UnsupportedByPeer { required: 2, peer: Some(1) }
        );
    }

    #[test]
    fn defaults_match_the_ios_app() {
        let config = default_receiver_config("rid".into(), "Phone AB12".into());
        assert_eq!(config.udp_port, 49_000);
        assert_eq!(config.latency, LatencyMode::Balanced);
        assert!(config.watchdog && config.ipv6 && !config.connect_on_status);
        assert_eq!(receiver_service_name("  Bart's iPhone ".into(), "7KQ2".into()), "Bart's iPhone 7KQ2");
    }
}
