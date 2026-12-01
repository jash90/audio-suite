//! Quality ladders, stream encoding, transport profile decisions and the
//! data-rate estimate (Swift `OpusCodec.swift` `StreamQuality`,
//! `StreamProfile.swift`).
//!
//! `StreamProfile` itself lives in `bridge-core` (it is a datagram field);
//! the Swift methods on it are the [`StreamProfileExt`] trait here.

use bridge_core::{
    AudioCodec, AudioFormat, AudioPacket, DatagramLayout, JitterBufferConfig, JitterLatencyMode, RedundancyPacker,
    StreamProfile,
};
use serde::{Deserialize, Serialize};

use crate::trust::NetworkAddressKind;

/// Default sender liveness timeout in seconds (Swift
/// `ReceiverLiveness.defaultTimeout`): no keepalive for this long recreates
/// the connection.
pub const DEFAULT_LIVENESS_TIMEOUT: f64 = 3.0;

/// One codec setting the sender can encode. The LAN picker offers
/// [`StreamQuality::LAN_CHOICES`] (5 ms frames); the Internet profile encodes
/// the Opus rung of the [`InternetQuality`] ladder (20 ms frames).
///
/// Serialised as the Swift raw value ("opus192", …, "pcm").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StreamQuality {
    /// Opus, 192 kbit/s CBR (the LAN default).
    #[default]
    #[serde(rename = "opus192")]
    Opus192,
    /// Opus, 128 kbit/s CBR.
    #[serde(rename = "opus128")]
    Opus128,
    /// Opus, 96 kbit/s CBR.
    #[serde(rename = "opus96")]
    Opus96,
    /// Opus, 64 kbit/s CBR (Internet "Saver").
    #[serde(rename = "opus64")]
    Opus64,
    /// Opus, 48 kbit/s CBR (Internet "Floor"; only at 20 ms frames).
    #[serde(rename = "opus48")]
    Opus48,
    /// Uncompressed PCM16 (1536 kbit/s), the fallback.
    #[serde(rename = "pcm")]
    Pcm,
}

impl StreamQuality {
    /// Swift `allCases` order.
    pub const ALL: [StreamQuality; 6] = [
        StreamQuality::Opus192,
        StreamQuality::Opus128,
        StreamQuality::Opus96,
        StreamQuality::Opus64,
        StreamQuality::Opus48,
        StreamQuality::Pcm,
    ];

    /// What the LAN quality picker offers (Mac menu and phone).
    pub const LAN_CHOICES: [StreamQuality; 4] =
        [StreamQuality::Opus192, StreamQuality::Opus128, StreamQuality::Opus96, StreamQuality::Pcm];

    /// The Swift raw value.
    pub fn raw_value(self) -> &'static str {
        match self {
            StreamQuality::Opus192 => "opus192",
            StreamQuality::Opus128 => "opus128",
            StreamQuality::Opus96 => "opus96",
            StreamQuality::Opus64 => "opus64",
            StreamQuality::Opus48 => "opus48",
            StreamQuality::Pcm => "pcm",
        }
    }

    pub fn from_raw_value(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|q| q.raw_value() == raw)
    }

    pub fn codec(self) -> AudioCodec {
        match self {
            StreamQuality::Pcm => AudioCodec::Pcm16,
            _ => AudioCodec::Opus,
        }
    }

    /// Opus target bitrate in bit/s; `None` for PCM.
    pub fn opus_bitrate(self) -> Option<u32> {
        match self {
            StreamQuality::Opus192 => Some(192_000),
            StreamQuality::Opus128 => Some(128_000),
            StreamQuality::Opus96 => Some(96_000),
            StreamQuality::Opus64 => Some(64_000),
            StreamQuality::Opus48 => Some(48_000),
            StreamQuality::Pcm => None,
        }
    }

    /// Bit rate of the audio payload in bit/s (PCM16: 48 kHz × 2 × 16).
    pub fn payload_bitrate(self) -> u32 {
        self.opus_bitrate()
            .unwrap_or(AudioFormat::SAMPLE_RATE as u32 * AudioFormat::CHANNEL_COUNT as u32 * 16)
    }

    pub fn display_name(self) -> String {
        match self {
            StreamQuality::Pcm => "PCM (uncompressed)".to_string(),
            _ => format!("Opus {} kbit/s", self.opus_bitrate().unwrap_or(0) / 1000),
        }
    }

    /// Short codec name for the stats lines ("opus" / "pcm16").
    pub fn stats_name(codec: AudioCodec) -> &'static str {
        match codec {
            AudioCodec::Opus => "opus",
            AudioCodec::Pcm16 => "pcm16",
        }
    }

    /// What the receiver shows for a stream it plays. The sender encodes
    /// CBR, so payload bytes per frame pin the bitrate exactly.
    pub fn receiver_description(codec: AudioCodec, payload_bytes: usize, frame_slots: usize) -> String {
        match codec {
            AudioCodec::Opus => {
                let duration_ms = AudioFormat::FRAME_DURATION_MS * frame_slots.max(1);
                let bits_per_second = payload_bytes * 8 * 1000 / duration_ms;
                // Swift `Double.rounded()` rounds half away from zero, like `f64::round`.
                let name = format!("Opus {} kbit/s", (bits_per_second as f64 / 1000.0).round() as i64);
                if frame_slots > 1 {
                    format!("{name} · {duration_ms} ms")
                } else {
                    name
                }
            }
            AudioCodec::Pcm16 => "PCM (uncompressed)".to_string(),
        }
    }
}

/// The Internet profile's quality ladder. Every rung sends 20 ms Opus frames
/// with two 24 kbit/s copies.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InternetQuality {
    /// Opus 128, ≈ 101 MB/h over Tailscale.
    High,
    /// Opus 96, ≈ 87 MB/h (the default).
    #[default]
    Standard,
    /// Opus 64, ≈ 72 MB/h.
    Saver,
    /// Opus 48, ≈ 65 MB/h.
    Floor,
}

impl InternetQuality {
    /// Swift `allCases` order.
    pub const ALL: [InternetQuality; 4] =
        [InternetQuality::High, InternetQuality::Standard, InternetQuality::Saver, InternetQuality::Floor];

    pub fn raw_value(self) -> &'static str {
        match self {
            InternetQuality::High => "high",
            InternetQuality::Standard => "standard",
            InternetQuality::Saver => "saver",
            InternetQuality::Floor => "floor",
        }
    }

    pub fn from_raw_value(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|q| q.raw_value() == raw)
    }

    /// The Opus setting encoded at this rung.
    pub fn quality(self) -> StreamQuality {
        match self {
            InternetQuality::High => StreamQuality::Opus128,
            InternetQuality::Standard => StreamQuality::Opus96,
            InternetQuality::Saver => StreamQuality::Opus64,
            InternetQuality::Floor => StreamQuality::Opus48,
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            InternetQuality::High => "High",
            InternetQuality::Standard => "Standard",
            InternetQuality::Saver => "Saver",
            InternetQuality::Floor => "Floor",
        }
    }

    /// Expected data use over Tailscale (direct), whole MB per hour, from the
    /// real packer ([`StreamDataRate::estimate`]).
    pub fn expected_megabytes_per_hour(self) -> i64 {
        let estimate =
            StreamDataRate::estimate(&StreamEncoding::wan(self), StreamProfile::Wan, StreamPath::TailscaleDirect);
        estimate.megabytes_per_hour().round() as i64
    }

    /// "Standard — Opus 96 kbit/s · ≈ 87 MB/h".
    pub fn menu_name(self) -> String {
        format!(
            "{} — {} · ≈ {} MB/h",
            self.display_name(),
            self.quality().display_name(),
            self.expected_megabytes_per_hour()
        )
    }
}

/// What the sender encodes for one profile: the codec setting, the Opus
/// frame duration (in 5 ms slots) and the bitrate of the redundant copies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StreamEncoding {
    pub quality: StreamQuality,
    /// 5 ms slots per Opus frame (1, 2 or 4); PCM16 is always 1.
    pub frame_slots: usize,
    /// Bitrate of the second encoder whose packets fill the redundant copies;
    /// `None` = copies repeat the primary.
    pub copy_bitrate: Option<u32>,
}

impl StreamEncoding {
    /// 20 ms Opus frames on WAN.
    pub const WAN_FRAME_SLOTS: usize = 4;
    /// Bitrate of the WAN redundant copies.
    pub const WAN_COPY_BITRATE: u32 = 24_000;

    /// Panics unless `frame_slots` is 1, 2 or 4 (Swift `precondition`).
    pub fn new(quality: StreamQuality, frame_slots: usize, copy_bitrate: Option<u32>) -> Self {
        assert!([1, 2, 4].contains(&frame_slots), "frame duration must be 1, 2 or 4 slots");
        let opus = quality.codec() == AudioCodec::Opus;
        Self {
            quality,
            frame_slots: if opus { frame_slots } else { 1 },
            copy_bitrate: if opus { copy_bitrate } else { None },
        }
    }

    /// LAN: the pick at 5 ms, full-rate copies.
    pub fn lan(quality: StreamQuality) -> Self {
        Self::new(quality, 1, None)
    }

    /// WAN: the rung's Opus bitrate at 20 ms with 24 kbit/s copies.
    pub fn wan(quality: InternetQuality) -> Self {
        Self::new(quality.quality(), Self::WAN_FRAME_SLOTS, Some(Self::WAN_COPY_BITRATE))
    }

    /// "Opus 96 kbit/s · 20 ms".
    pub fn display_name(&self) -> String {
        if self.frame_slots > 1 {
            format!(
                "{} · {} ms",
                self.quality.display_name(),
                self.frame_slots * AudioFormat::FRAME_DURATION_MS
            )
        } else {
            self.quality.display_name()
        }
    }
}

/// Tailscale's path to a peer (Swift `TailscaleStatus.Path`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TailscalePath {
    Direct,
    Relay,
    /// No traffic recently: Tailscale has not picked a path yet.
    Unknown,
}

/// Where the audio actually travels, for the UI and the stats lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StreamPath {
    Local,
    TailscaleDirect,
    TailscaleRelay,
    /// Over the tailnet, direct vs relay not known (yet).
    Tailscale,
    Internet,
}

impl StreamPath {
    pub fn raw_value(self) -> &'static str {
        match self {
            StreamPath::Local => "local",
            StreamPath::TailscaleDirect => "tailscaleDirect",
            StreamPath::TailscaleRelay => "tailscaleRelay",
            StreamPath::Tailscale => "tailscale",
            StreamPath::Internet => "internet",
        }
    }

    pub fn display_name(self) -> &'static str {
        match self {
            StreamPath::Local => "Wi-Fi",
            StreamPath::TailscaleDirect => "Tailscale direct",
            StreamPath::TailscaleRelay => "Tailscale relay",
            StreamPath::Tailscale => "Tailscale",
            StreamPath::Internet => "Internet",
        }
    }

    pub fn is_tailscale(self) -> bool {
        matches!(self, StreamPath::TailscaleDirect | StreamPath::TailscaleRelay | StreamPath::Tailscale)
    }

    /// From the remote address's kind and, for a tailnet address, the
    /// Tailscale peer's path.
    pub fn classify(remote_kind: Option<NetworkAddressKind>, tailscale_path: Option<TailscalePath>) -> StreamPath {
        match remote_kind {
            Some(NetworkAddressKind::Tailnet) => match tailscale_path {
                Some(TailscalePath::Direct) => StreamPath::TailscaleDirect,
                Some(TailscalePath::Relay) => StreamPath::TailscaleRelay,
                Some(TailscalePath::Unknown) | None => StreamPath::Tailscale,
            },
            Some(NetworkAddressKind::Other) => StreamPath::Internet,
            Some(NetworkAddressKind::Lan) | Some(NetworkAddressKind::Loopback) | None => StreamPath::Local,
        }
    }
}

/// The Swift methods of `StreamProfile`.
pub trait StreamProfileExt {
    fn display_name(self) -> &'static str;
    /// Stats name ("lan" / "wan").
    fn stats_name(self) -> &'static str;
    /// Datagram layout for frames of `codec`.
    fn layout(self, codec: AudioCodec) -> DatagramLayout;
    /// What is encoded on this profile: the LAN pick on the LAN, the
    /// Internet quality's Opus rung on WAN.
    fn encoding(self, lan: StreamQuality, internet: InternetQuality) -> StreamEncoding;
    fn effective_quality(self, lan: StreamQuality, internet: InternetQuality) -> StreamQuality;
    /// Why the stream runs another quality than the LAN pick (`None` = it
    /// runs the pick).
    fn quality_note(self, lan: StreamQuality, internet: InternetQuality) -> Option<String>;
    /// Receiver keepalive cadence in seconds.
    fn keepalive_interval(self) -> f64;
    /// Sender liveness timeout in seconds.
    fn liveness_timeout(self) -> f64;
    /// Jitter-buffer configuration for a latency mode on this profile.
    fn jitter_config(self, mode: JitterLatencyMode) -> JitterBufferConfig;
}

impl StreamProfileExt for StreamProfile {
    fn display_name(self) -> &'static str {
        match self {
            StreamProfile::Lan => "Local network",
            StreamProfile::Wan => "Internet profile",
        }
    }

    fn stats_name(self) -> &'static str {
        match self {
            StreamProfile::Lan => "lan",
            StreamProfile::Wan => "wan",
        }
    }

    fn layout(self, codec: AudioCodec) -> DatagramLayout {
        match (self, codec) {
            (StreamProfile::Wan, AudioCodec::Opus) => DatagramLayout::wan(),
            _ => DatagramLayout::lan(),
        }
    }

    fn encoding(self, lan: StreamQuality, internet: InternetQuality) -> StreamEncoding {
        match self {
            StreamProfile::Lan => StreamEncoding::lan(lan),
            StreamProfile::Wan => StreamEncoding::wan(internet),
        }
    }

    fn effective_quality(self, lan: StreamQuality, internet: InternetQuality) -> StreamQuality {
        self.encoding(lan, internet).quality
    }

    fn quality_note(self, _lan: StreamQuality, internet: InternetQuality) -> Option<String> {
        if self != StreamProfile::Wan {
            return None;
        }
        Some(format!(
            "Over the Internet: {} — {}, ≈ {} MB/h",
            internet.display_name(),
            internet.quality().display_name(),
            internet.expected_megabytes_per_hour()
        ))
    }

    fn keepalive_interval(self) -> f64 {
        match self {
            StreamProfile::Lan => 0.020,
            StreamProfile::Wan => 0.200,
        }
    }

    fn liveness_timeout(self) -> f64 {
        match self {
            StreamProfile::Lan => DEFAULT_LIVENESS_TIMEOUT,
            StreamProfile::Wan => 5.0,
        }
    }

    fn jitter_config(self, mode: JitterLatencyMode) -> JitterBufferConfig {
        let mut config = JitterBufferConfig::latency(mode);
        if self != StreamProfile::Wan {
            return config;
        }
        let (min_ms, max_ms) = match mode {
            JitterLatencyMode::Low => {
                config.delay_window_seconds = 20.0;
                (120.0, 400.0)
            }
            JitterLatencyMode::Balanced => (140.0, 600.0),
            JitterLatencyMode::Safe => (200.0, 900.0),
        };
        config.min_target_frames = AudioFormat::frames(min_ms);
        config.max_target_frames = AudioFormat::frames(max_ms);
        config.overflow_frames = config.max_target_frames + AudioFormat::frames(60.0);
        // A datagram delivers 4 frames at once: the depth swings by 20 ms per
        // arrival, which must not look like excess latency to trim.
        config.latency_trim_slack_frames = Some(AudioFormat::frames(40.0));
        // A copy trails its frame by up to 8 slots and the copy's 20 ms frame
        // spans 4 more: only frames newer than that prove it lost.
        config.loss_horizon_frames = Some(DatagramLayout::wan().max_offset() + StreamEncoding::WAN_FRAME_SLOTS + 2);
        config
    }
}

/// The sender's decision. WAN when the phone reports an expensive (cellular)
/// path, when the resolved remote address is not on the LAN (tailnet or
/// public), or, before resolution, when the target is a host name.
pub fn decide_profile(
    remote_kind: Option<NetworkAddressKind>,
    target_is_host_name: bool,
    phone_on_expensive_path: bool,
) -> StreamProfile {
    if phone_on_expensive_path {
        return StreamProfile::Wan;
    }
    match remote_kind {
        Some(NetworkAddressKind::Tailnet) | Some(NetworkAddressKind::Other) => StreamProfile::Wan,
        Some(NetworkAddressKind::Lan) | Some(NetworkAddressKind::Loopback) => StreamProfile::Lan,
        None if target_is_host_name => StreamProfile::Wan,
        None => StreamProfile::Lan,
    }
}

/// `StreamProfile` as its raw `u8` (Swift `Codable` of a `UInt8` enum), for
/// `#[serde(with = "...")]` on `Option<StreamProfile>` fields.
pub mod optional_profile_serde {
    use bridge_core::StreamProfile;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &Option<StreamProfile>, serializer: S) -> Result<S::Ok, S::Error> {
        match value {
            Some(profile) => serializer.serialize_u8(*profile as u8),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<StreamProfile>, D::Error> {
        match Option::<u8>::deserialize(deserializer)? {
            None => Ok(None),
            Some(0) => Ok(Some(StreamProfile::Lan)),
            Some(1) => Ok(Some(StreamProfile::Wan)),
            Some(other) => Err(serde::de::Error::custom(format!("invalid stream profile {other}"))),
        }
    }
}

/// Bytes on the wire: the per-datagram header overhead on each path and the
/// steady-state rate of each profile.
pub struct StreamDataRate;

/// Steady-state rate of one encoding on one path.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DataRateEstimate {
    pub datagrams_per_second: f64,
    /// UDP payload bytes per second (what the app hands the socket).
    pub payload_bytes_per_second: f64,
    /// Including the per-datagram overhead of the path.
    pub wire_bytes_per_second: f64,
    pub largest_datagram: usize,
}

impl DataRateEstimate {
    pub fn megabytes_per_hour(&self) -> f64 {
        self.wire_bytes_per_second * 3600.0 / 1_000_000.0
    }

    pub fn kilobits_per_second(&self) -> f64 {
        self.wire_bytes_per_second * 8.0 / 1000.0
    }
}

impl StreamDataRate {
    /// IPv4 + UDP.
    pub const IP_UDP_BYTES: usize = 28;
    /// WireGuard data message: 16 B header + 16 B Poly1305 tag.
    pub const WIRE_GUARD_BYTES: usize = 32;
    /// DERP relays wrap WireGuard in TLS over TCP (an estimate).
    pub const DERP_BYTES: usize = 41;

    /// Header bytes per datagram on `path`, on top of the UDP payload.
    pub fn overhead_per_datagram(path: StreamPath) -> usize {
        match path {
            StreamPath::Local | StreamPath::Internet => Self::IP_UDP_BYTES,
            StreamPath::TailscaleDirect | StreamPath::Tailscale => {
                Self::IP_UDP_BYTES + Self::WIRE_GUARD_BYTES + Self::IP_UDP_BYTES
            }
            StreamPath::TailscaleRelay => {
                Self::IP_UDP_BYTES + Self::WIRE_GUARD_BYTES + Self::DERP_BYTES + Self::IP_UDP_BYTES
            }
        }
    }

    /// Steady-state rate of `encoding` sent under `profile` on `path`,
    /// measured by running the real packer over CBR-sized frames.
    pub fn estimate(encoding: &StreamEncoding, profile: StreamProfile, path: StreamPath) -> DataRateEstimate {
        let quality = encoding.quality;
        let slots = encoding.frame_slots;
        let frame_ms = AudioFormat::FRAME_DURATION_MS * slots;
        let payload = quality
            .opus_bitrate()
            .map(|bitrate| bitrate as usize / 8 * frame_ms / 1000)
            .unwrap_or(AudioFormat::PCM16_FRAME_BYTES);
        let copy_payload = encoding.copy_bitrate.map(|bitrate| vec![0u8; bitrate as usize / 8 * frame_ms / 1000]);
        let mut packer = RedundancyPacker::default();
        packer.profile = profile;
        let warm_up = 64;
        let measured = 400;
        let mut datagrams = 0usize;
        let mut bytes = 0usize;
        let mut largest = 0usize;
        for frame in 0..(warm_up + measured) {
            let sequence = frame * slots;
            let mut packet = AudioPacket::new(
                quality.codec(),
                sequence as u32,
                (sequence * AudioFormat::SAMPLES_PER_FRAME) as u64,
                vec![0u8; payload],
            );
            packet.frame_slots = slots;
            packet.copy_payload = copy_payload.clone();
            let out = packer.pack(packet);
            if frame < warm_up {
                continue;
            }
            datagrams += out.len();
            bytes += out.iter().map(Vec::len).sum::<usize>();
            largest = largest.max(out.iter().map(Vec::len).max().unwrap_or(0));
        }
        let seconds = (measured * slots) as f64 * AudioFormat::FRAME_DURATION;
        let per_second = datagrams as f64 / seconds;
        let payload_rate = bytes as f64 / seconds;
        DataRateEstimate {
            datagrams_per_second: per_second,
            payload_bytes_per_second: payload_rate,
            wire_bytes_per_second: payload_rate + per_second * Self::overhead_per_datagram(path) as f64,
            largest_datagram: largest,
        }
    }
}

/// Session byte counter with a rolling rate: feed it once per second with
/// the datagrams and payload bytes of that second.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataUsageMeter {
    total_bytes: usize,
    recent: Vec<usize>,
    window: usize,
}

impl Default for DataUsageMeter {
    fn default() -> Self {
        Self::new(Self::DEFAULT_WINDOW)
    }
}

impl DataUsageMeter {
    pub const DEFAULT_WINDOW: usize = 10;

    pub fn new(window: usize) -> Self {
        Self { total_bytes: 0, recent: Vec::new(), window: window.max(1) }
    }

    /// Wire bytes (payload + path overhead) since `reset`.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn reset(&mut self) {
        self.total_bytes = 0;
        self.recent.clear();
    }

    /// One second's traffic on `path`.
    pub fn record(&mut self, datagrams: usize, payload_bytes: usize, path: StreamPath) {
        let wire = payload_bytes + datagrams * StreamDataRate::overhead_per_datagram(path);
        self.total_bytes += wire;
        self.recent.push(wire);
        if self.recent.len() > self.window {
            let excess = self.recent.len() - self.window;
            self.recent.drain(..excess);
        }
    }

    /// ≈ MB per hour at the rate of the last `window` seconds, one decimal.
    pub fn megabytes_per_hour(&self) -> f64 {
        if self.recent.is_empty() {
            return 0.0;
        }
        let per_second = self.recent.iter().sum::<usize>() as f64 / self.recent.len() as f64;
        (per_second * 3600.0 / 1_000_000.0 * 10.0).round() / 10.0
    }

    pub fn total_megabytes(&self) -> f64 {
        (self.total_bytes as f64 / 1_000_000.0 * 10.0).round() / 10.0
    }
}

/// Receiver side: follows the profile marked in the datagrams, but only from
/// the newest datagram seen, so reordered stragglers of the previous profile
/// cannot flip it back and forth.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProfileFollower {
    profile: StreamProfile,
    newest_sequence: Option<u32>,
}

impl ProfileFollower {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn profile(&self) -> StreamProfile {
        self.profile
    }

    /// A new stream (another source, or a discontinuity): sequences restart.
    pub fn reset(&mut self) {
        self.newest_sequence = None;
    }

    /// Feeds one datagram's mark; returns the new profile when it changed.
    pub fn observe(&mut self, marked: StreamProfile, sequence: u32) -> Option<StreamProfile> {
        if let Some(newest) = self.newest_sequence {
            if !bridge_core::sequence_is_after(sequence, newest) {
                return None;
            }
        }
        self.newest_sequence = Some(sequence);
        if marked == self.profile {
            return None;
        }
        self.profile = marked;
        Some(marked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladders_match_swift() {
        assert_eq!(StreamQuality::default(), StreamQuality::Opus192);
        assert_eq!(InternetQuality::default(), InternetQuality::Standard);
        assert_eq!(StreamQuality::Pcm.payload_bitrate(), 1_536_000);
        assert_eq!(StreamQuality::Opus96.display_name(), "Opus 96 kbit/s");
        let wan = StreamEncoding::wan(InternetQuality::Floor);
        assert_eq!((wan.quality, wan.frame_slots, wan.copy_bitrate), (StreamQuality::Opus48, 4, Some(24_000)));
        let pcm = StreamEncoding::new(StreamQuality::Pcm, 4, Some(24_000));
        assert_eq!((pcm.frame_slots, pcm.copy_bitrate), (1, None));
        assert_eq!(wan.display_name(), "Opus 48 kbit/s · 20 ms");
    }

    #[test]
    fn expected_rates_match_the_swift_table() {
        // StreamProfile.swift doc table: 101 / 87 / 72 / 65 MB/h.
        let rates: Vec<i64> = InternetQuality::ALL.iter().map(|q| q.expected_megabytes_per_hour()).collect();
        assert_eq!(rates, [101, 87, 72, 65]);
        assert_eq!(InternetQuality::Standard.menu_name(), "Standard — Opus 96 kbit/s · ≈ 87 MB/h");
    }

    #[test]
    fn receiver_description() {
        assert_eq!(StreamQuality::receiver_description(AudioCodec::Opus, 120, 1), "Opus 192 kbit/s");
        assert_eq!(StreamQuality::receiver_description(AudioCodec::Opus, 240, 4), "Opus 96 kbit/s · 20 ms");
        assert_eq!(StreamQuality::receiver_description(AudioCodec::Pcm16, 960, 1), "PCM (uncompressed)");
    }

    #[test]
    fn profile_follower_ignores_stragglers() {
        let mut follower = ProfileFollower::new();
        assert_eq!(follower.observe(StreamProfile::Wan, 10), Some(StreamProfile::Wan));
        assert_eq!(follower.observe(StreamProfile::Lan, 9), None);
        assert_eq!(follower.profile(), StreamProfile::Wan);
        follower.reset();
        assert_eq!(follower.observe(StreamProfile::Lan, 1), Some(StreamProfile::Lan));
    }
}
