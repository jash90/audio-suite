//! Remote control between the iPhone (client) and each Mac (server), ported
//! from Swift `ControlProtocol.swift`.
//!
//! Every frame is a big-endian `u32` length (1...[`ControlProtocol::MAX_FRAME_BYTES`])
//! followed by a UTF-8 JSON envelope `{"type":"...","v":1,...}` (see
//! [`crate::framing`]). The envelope's `v` is the version that *introduced*
//! the message ([`ControlMessage::required_version`]), so a version 1 Mac
//! keeps working with a newer phone. A payload outside
//! `MINIMUM_VERSION..=VERSION` is rejected with
//! [`ControlProtocolError::VersionMismatch`]; any other bad payload is
//! [`ControlProtocolError::Malformed`] and is skipped (the length prefix keeps
//! the stream in step).
//!
//! The JSON matches Swift's `JSONEncoder` with `outputFormatting =
//! [.sortedKeys]` and default strategies: keys sorted, `nil` optionals
//! omitted, `/` escaped as `\/`, non-ASCII written as raw UTF-8, `Data` as
//! padded standard base64, floats as Swift's `description` with a trailing
//! `.0` removed, and a non-finite float failing the whole encoding (Swift
//! `payload()` then returns empty data). See [`swift_json`].
//!
//! `SourceTag` is [`bridge_core::source_tag`]; `LocalNetworkAddress` lives in
//! [`crate::trust`].

use bridge_core::StreamProfile;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::framing::encode_frame;
use crate::media::{MediaCommand, NowPlayingInfo};
use crate::quality::{InternetQuality, StreamPath, StreamProfileExt, StreamQuality};

/// Constants of the control protocol (Swift `enum ControlProtocol`).
pub struct ControlProtocol;

impl ControlProtocol {
    pub const SERVICE_TYPE: &'static str = "_macaudiosrc._tcp";
    pub const DOMAIN: &'static str = "local.";
    /// TXT key of the protocol version.
    pub const VERSION_KEY: &'static str = "v";
    /// TXT key of the Mac's persisted source UUID.
    pub const ID_KEY: &'static str = "id";
    /// Bonjour TXT version (2: the control listener prefers `PREFERRED_PORT`
    /// and speaks Internet mode).
    pub const TXT_VERSION: &'static str = "2";
    /// Newest envelope version this build speaks (6: the phone's version in
    /// hello and the larger artwork).
    pub const VERSION: i64 = 6;
    /// Oldest envelope version still accepted.
    pub const MINIMUM_VERSION: i64 = 1;
    /// First version with playback control (`media` / `nowPlaying`).
    pub const MEDIA_VERSION: i64 = 2;
    /// First version with the phone microphone.
    pub const MIC_VERSION: i64 = 4;
    /// First version with the Internet quality ladder.
    pub const INTERNET_QUALITY_VERSION: i64 = 5;
    /// First version that takes artwork up to
    /// [`NowPlayingInfo::LARGE_ARTWORK_BYTES`]: the Mac sends it only to a
    /// phone whose hello reports at least this (older phones keep getting
    /// [`NowPlayingInfo::MAX_ARTWORK_BYTES`]).
    pub const LARGE_ARTWORK_VERSION: i64 = 6;
    /// TCP port the Mac's control listener binds first.
    pub const PREFERRED_PORT: u16 = 49_001;
    pub const LENGTH_PREFIX_BYTES: usize = 4;
    /// Largest accepted payload; real frames are a few hundred bytes.
    pub const MAX_FRAME_BYTES: usize = 64 * 1024;

    /// Whether a discovered source speaks our protocol. A missing version is
    /// accepted: the TXT record can arrive after the service itself.
    pub fn is_compatible(txt_version: Option<&str>) -> bool {
        match txt_version {
            None => true,
            Some(version) => version == Self::TXT_VERSION,
        }
    }
}

/// Swift `ControlProtocolError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ControlProtocolError {
    /// The length prefix exceeds `MAX_FRAME_BYTES` (fatal).
    FrameTooLarge(usize),
    /// A zero-length frame (fatal).
    EmptyFrame,
    /// The envelope's version is outside `MINIMUM_VERSION..=VERSION`.
    VersionMismatch(i64),
    /// Not a JSON envelope, an unknown type, or a missing field.
    Malformed,
}

impl std::fmt::Display for ControlProtocolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::FrameTooLarge(length) => write!(f, "control frame too large ({length} bytes)"),
            Self::EmptyFrame => write!(f, "empty control frame"),
            Self::VersionMismatch(version) => {
                write!(f, "unsupported control protocol version {version}")
            }
            Self::Malformed => write!(f, "malformed control message"),
        }
    }
}

impl std::error::Error for ControlProtocolError {}

// Field order of every wire struct below is the sorted key order Swift's
// `.sortedKeys` produces (serde serialises in declaration order).

/// The phone introduces itself right after connecting.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PhoneHello {
    /// The phone's path is expensive (cellular, personal hotspot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expensive_path: Option<bool>,
    /// The phone's current network ("wifi", "cellular", "wired", "other").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
    /// Stable per install.
    #[serde(rename = "phoneID")]
    pub phone_id: String,
    /// Shown in the Mac's menu.
    pub phone_name: String,
    /// The phone's [`ControlProtocol::VERSION`] (version 6; absent from older
    /// phones). Optional, so hello keeps `v: 1` and older Macs ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<i64>,
    /// The phone's `_macaudiobridge._udp` service name.
    pub receiver_service: String,
    /// The phone's tailnet addresses (IPv4 first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet_addresses: Option<Vec<String>>,
}

impl PhoneHello {
    /// Swift `init` with the optional fields left at `nil`.
    pub fn new(
        phone_id: impl Into<String>,
        phone_name: impl Into<String>,
        receiver_service: impl Into<String>,
    ) -> Self {
        Self {
            expensive_path: None,
            network: None,
            phone_id: phone_id.into(),
            phone_name: phone_name.into(),
            protocol_version: None,
            receiver_service: receiver_service.into(),
            tailnet_addresses: None,
        }
    }
}

/// What a Mac reports to each connected phone.
///
/// `Default` mirrors the Swift initialiser's defaults where it has them
/// (`protocol_version = Some(VERSION)`, every other optional `None`); the
/// required fields default to empty / `false` / `0`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceStatus {
    /// Something is playing.
    pub audio_playing: bool,
    pub driver_installed: bool,
    /// The Mac's Internet quality (version 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub internet_quality: Option<InternetQuality>,
    /// ≈ MB per hour at the current rate.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "swift_json::optional_f64"
    )]
    pub megabytes_per_hour: Option<f64>,
    pub muted: bool,
    /// The Mac's computer name.
    pub name: String,
    /// Name of the current default output device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_device_name: Option<String>,
    /// "iPhone (Mac Audio Bridge)" is the default output.
    pub output_is_ours: bool,
    /// Path of the audio stream to this phone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<StreamPath>,
    /// Problem worth showing on the phone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Profile of that stream.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::quality::optional_profile_serde"
    )]
    pub profile: Option<StreamProfile>,
    /// The Mac's `ControlProtocol::VERSION` (absent from version 1 Macs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<i64>,
    pub quality: StreamQuality,
    /// Why the stream's quality differs from `quality` (WAN cap).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_note: Option<String>,
    /// Wire bytes sent to this phone in the current streaming session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_bytes: Option<i64>,
    #[serde(rename = "sourceID")]
    pub source_id: String,
    /// Tag carried in this Mac's audio datagrams.
    pub source_tag: u32,
    /// Receiver streamed to (any phone), `None` when not streaming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streaming_to: Option<String>,
    /// Streaming to the phone this status is sent to.
    pub streaming_to_you: bool,
    /// The Mac's tailnet addresses (IPv4 first).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tailnet_addresses: Option<Vec<String>>,
    /// Name of the Mac that took the phone over from this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub used_by: Option<String>,
    /// Virtual-device volume, 0...1 (Swift `Float`).
    #[serde(with = "swift_json::f32_value")]
    pub volume: f32,
}

impl Default for SourceStatus {
    fn default() -> Self {
        Self {
            audio_playing: false,
            driver_installed: false,
            internet_quality: None,
            megabytes_per_hour: None,
            muted: false,
            name: String::new(),
            output_device_name: None,
            output_is_ours: false,
            path: None,
            problem: None,
            profile: None,
            protocol_version: Some(ControlProtocol::VERSION),
            quality: StreamQuality::default(),
            quality_note: None,
            session_bytes: None,
            source_id: String::new(),
            source_tag: 0,
            streaming_to: None,
            streaming_to_you: false,
            tailnet_addresses: None,
            used_by: None,
            volume: 0.0,
        }
    }
}

impl SourceStatus {
    /// What the stream to this phone actually encodes: the LAN pick, or the
    /// Internet quality's rung on the Internet profile.
    pub fn effective_quality(&self) -> StreamQuality {
        self.profile
            .unwrap_or(StreamProfile::Lan)
            .effective_quality(self.quality, self.internet_quality.unwrap_or_default())
    }
}

/// The phone's microphone, as it reports it to the Mac (version 4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MicState {
    /// "Talk through iPhone" is on and capture runs.
    pub armed: bool,
    /// The phone's mute: frames carry silence.
    pub muted: bool,
    /// Why the mic cannot run, shown in the Mac menu.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// Mic datagrams are going to this Mac.
    pub sending: bool,
}

impl MicState {
    pub fn new(armed: bool, sending: bool, muted: bool, problem: Option<String>) -> Self {
        Self {
            armed,
            muted,
            problem,
            sending,
        }
    }
}

/// One control message (Swift `enum ControlMessage`).
#[allow(clippy::large_enum_variant)] // Mirrors the Swift enum; messages are short-lived.
#[derive(Clone, Debug, PartialEq)]
pub enum ControlMessage {
    // Phone → Mac
    Hello(PhoneHello),
    /// "Use this Mac".
    Connect,
    /// Stop streaming to this phone and restore the remembered output.
    Disconnect,
    /// Like `Disconnect`, because another Mac (named) took the phone over.
    Release {
        by_name: String,
    },
    SetVolume(f32),
    SetMuted(bool),
    SetQuality(StreamQuality),
    /// Version 5: the Internet profile's quality.
    SetInternetQuality(InternetQuality),
    /// Version 2: a playback command for the Mac's Now Playing app.
    Media(MediaCommand),
    /// Version 4: the phone's microphone state.
    MicState(MicState),
    // Mac → phone
    Status(SourceStatus),
    /// The Mac's user just selected our output.
    Claim,
    /// Version 2: what plays on the Mac (`None`: nothing).
    NowPlaying(Option<NowPlayingInfo>),
    /// Version 4: send mic audio on the stream's UDP flow.
    MicStart,
    /// Version 4: stop sending mic audio.
    MicStop,
}

/// The envelope; one optional field per payload kind (keys in sorted order).
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Envelope {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hello: Option<PhoneHello>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    internet_quality: Option<InternetQuality>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    media: Option<MediaCommand>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mic: Option<MicState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    muted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    now_playing: Option<NowPlayingInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quality: Option<StreamQuality>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    status: Option<SourceStatus>,
    #[serde(rename = "type")]
    kind: String,
    v: i64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "swift_json::optional_f32"
    )]
    volume: Option<f32>,
}

impl Envelope {
    fn new(v: i64, kind: &str) -> Self {
        Self {
            by_name: None,
            hello: None,
            internet_quality: None,
            media: None,
            mic: None,
            muted: None,
            now_playing: None,
            quality: None,
            status: None,
            kind: kind.to_owned(),
            v,
            volume: None,
        }
    }
}

impl ControlMessage {
    /// The envelope version that introduced this message.
    pub fn required_version(&self) -> i64 {
        match self {
            Self::Media(_) | Self::NowPlaying(_) => ControlProtocol::MEDIA_VERSION,
            Self::MicState(_) | Self::MicStart | Self::MicStop => ControlProtocol::MIC_VERSION,
            Self::SetInternetQuality(_) => ControlProtocol::INTERNET_QUALITY_VERSION,
            _ => 1,
        }
    }

    /// The envelope `type` string.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Hello(_) => "hello",
            Self::Connect => "connect",
            Self::Disconnect => "disconnect",
            Self::Release { .. } => "release",
            Self::SetVolume(_) => "setVolume",
            Self::SetMuted(_) => "setMuted",
            Self::SetQuality(_) => "setQuality",
            Self::SetInternetQuality(_) => "setInternetQuality",
            Self::Status(_) => "status",
            Self::Claim => "claim",
            Self::Media(_) => "media",
            Self::NowPlaying(_) => "nowPlaying",
            Self::MicState(_) => "micState",
            Self::MicStart => "micStart",
            Self::MicStop => "micStop",
        }
    }

    /// The JSON payload of one frame (no length prefix). Empty when encoding
    /// fails, which (as in Swift) only happens for a non-finite float.
    pub fn payload(&self) -> Vec<u8> {
        let mut envelope = Envelope::new(self.required_version(), self.type_name());
        match self {
            Self::Hello(hello) => envelope.hello = Some(hello.clone()),
            Self::Release { by_name } => envelope.by_name = Some(by_name.clone()),
            Self::SetVolume(volume) => envelope.volume = Some(*volume),
            Self::SetMuted(muted) => envelope.muted = Some(*muted),
            Self::SetQuality(quality) => envelope.quality = Some(*quality),
            Self::SetInternetQuality(quality) => envelope.internet_quality = Some(*quality),
            Self::Status(status) => envelope.status = Some(status.clone()),
            Self::Media(command) => envelope.media = Some(*command),
            Self::NowPlaying(info) => envelope.now_playing = info.clone(),
            Self::MicState(state) => envelope.mic = Some(state.clone()),
            Self::Connect | Self::Disconnect | Self::Claim | Self::MicStart | Self::MicStop => {}
        }
        swift_json::to_vec(&envelope).unwrap_or_default()
    }

    /// One complete wire frame: length prefix + payload.
    pub fn frame(&self) -> Vec<u8> {
        encode_frame(&self.payload())
    }

    /// Decodes one frame payload (as produced by
    /// [`crate::framing::ControlFrameDecoder`]).
    pub fn decode(payload: &[u8]) -> Result<ControlMessage, ControlProtocolError> {
        use ControlProtocolError::Malformed;
        let value: Value = serde_json::from_slice(payload).map_err(|_| Malformed)?;
        // Version first, so a newer envelope reports a mismatch, not malformed.
        let object = value.as_object().ok_or(Malformed)?;
        let version = object.get("v").and_then(Value::as_i64).ok_or(Malformed)?;
        if !(ControlProtocol::MINIMUM_VERSION..=ControlProtocol::VERSION).contains(&version) {
            return Err(ControlProtocolError::VersionMismatch(version));
        }
        if !swift_json::keyed_shapes_ok(object) {
            return Err(Malformed);
        }
        let envelope: Envelope = serde_json::from_value(value).map_err(|_| Malformed)?;
        let v = envelope.v;
        match envelope.kind.as_str() {
            "hello" => envelope.hello.map(Self::Hello).ok_or(Malformed),
            "connect" => Ok(Self::Connect),
            "disconnect" => Ok(Self::Disconnect),
            "release" => envelope
                .by_name
                .map(|by_name| Self::Release { by_name })
                .ok_or(Malformed),
            "setVolume" => match envelope.volume {
                Some(volume) if volume.is_finite() => Ok(Self::SetVolume(volume.clamp(0.0, 1.0))),
                _ => Err(Malformed),
            },
            "setMuted" => envelope.muted.map(Self::SetMuted).ok_or(Malformed),
            "setQuality" => envelope.quality.map(Self::SetQuality).ok_or(Malformed),
            "setInternetQuality" => match envelope.internet_quality {
                Some(quality) if v >= ControlProtocol::INTERNET_QUALITY_VERSION => {
                    Ok(Self::SetInternetQuality(quality))
                }
                _ => Err(Malformed),
            },
            "status" => envelope.status.map(Self::Status).ok_or(Malformed),
            "claim" => Ok(Self::Claim),
            "media" => envelope.media.map(Self::Media).ok_or(Malformed),
            "nowPlaying" => Ok(Self::NowPlaying(envelope.now_playing)),
            "micState" => match envelope.mic {
                Some(state) if v >= ControlProtocol::MIC_VERSION => Ok(Self::MicState(state)),
                _ => Err(Malformed),
            },
            "micStart" if v >= ControlProtocol::MIC_VERSION => Ok(Self::MicStart),
            "micStop" if v >= ControlProtocol::MIC_VERSION => Ok(Self::MicStop),
            _ => Err(Malformed),
        }
    }
}

/// JSON in the exact shape of Swift's `JSONEncoder` / `JSONDecoder`.
pub(crate) mod swift_json {
    use serde::de::Error as _;
    use serde::ser::Error as _;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use serde_json::{Map, Value};
    use std::io;

    /// Serialises `value` like Swift `JSONEncoder` with `.sortedKeys` (the
    /// caller declares struct fields in sorted key order).
    pub fn to_vec<T: Serialize>(value: &T) -> Result<Vec<u8>, serde_json::Error> {
        let mut out = Vec::with_capacity(128);
        let mut serializer = serde_json::Serializer::with_formatter(&mut out, SwiftFormatter);
        value.serialize(&mut serializer)?;
        Ok(out)
    }

    /// serde_json's compact output, plus `/` → `\/` and Swift float text.
    struct SwiftFormatter;

    impl serde_json::ser::Formatter for SwiftFormatter {
        fn write_string_fragment<W: ?Sized + io::Write>(
            &mut self,
            writer: &mut W,
            fragment: &str,
        ) -> io::Result<()> {
            let mut rest = fragment;
            while let Some(index) = rest.find('/') {
                writer.write_all(&rest.as_bytes()[..index])?;
                writer.write_all(b"\\/")?;
                rest = &rest[index + 1..];
            }
            writer.write_all(rest.as_bytes())
        }

        fn write_f32<W: ?Sized + io::Write>(
            &mut self,
            writer: &mut W,
            value: f32,
        ) -> io::Result<()> {
            writer.write_all(
                swift_number_text(
                    &format!("{value:e}"),
                    f64::from(value).abs() > SWIFT_F32_EXPONENTIAL_ABOVE,
                )
                .as_bytes(),
            )
        }

        fn write_f64<W: ?Sized + io::Write>(
            &mut self,
            writer: &mut W,
            value: f64,
        ) -> io::Result<()> {
            writer.write_all(
                swift_number_text(
                    &format!("{value:e}"),
                    value.abs() > SWIFT_F64_EXPONENTIAL_ABOVE,
                )
                .as_bytes(),
            )
        }
    }

    /// Swift `Float.description` switches to exponential above 2^25.
    const SWIFT_F32_EXPONENTIAL_ABOVE: f64 = 33_554_432.0;
    /// Swift `Double.description` switches to exponential above 2^54.
    const SWIFT_F64_EXPONENTIAL_ABOVE: f64 = 18_014_398_509_481_984.0;

    /// Swift `description` of a finite float given its shortest round-trip
    /// digits in Rust `{:e}` form ("-1.25e-3"), with `JSONEncoder`'s removal
    /// of a trailing ".0". Exponential when the decimal exponent is below -4
    /// or the magnitude is above the type's threshold: "1e-05", "1.5e+20".
    pub fn swift_number_text(scientific: &str, huge: bool) -> String {
        let (negative, unsigned) = match scientific.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, scientific),
        };
        let (mantissa, exponent) = unsigned.split_once('e').unwrap_or((unsigned, "0"));
        let exponent: i32 = exponent.parse().unwrap_or(0);
        let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
        let mut out = String::new();
        if negative {
            out.push('-');
        }
        if digits.bytes().all(|b| b == b'0') {
            out.push('0');
            return out;
        }
        if exponent < -4 || huge {
            out.push_str(&digits[..1]);
            if digits.len() > 1 {
                out.push('.');
                out.push_str(&digits[1..]);
            }
            out.push('e');
            out.push(if exponent < 0 { '-' } else { '+' });
            out.push_str(&format!("{:02}", exponent.unsigned_abs()));
        } else if exponent >= 0 {
            let integer_digits = exponent as usize + 1;
            if digits.len() <= integer_digits {
                out.push_str(&digits);
                out.extend(std::iter::repeat_n('0', integer_digits - digits.len()));
            } else {
                out.push_str(&digits[..integer_digits]);
                out.push('.');
                out.push_str(&digits[integer_digits..]);
            }
        } else {
            out.push_str("0.");
            out.extend(std::iter::repeat_n('0', (-exponent - 1) as usize));
            out.push_str(&digits);
        }
        out
    }

    /// Swift's keyed decoding never accepts an array for a struct, nor a
    /// one-key object for a `String` raw-value enum; serde does. Checks the
    /// envelope's nested values have the JSON type Swift requires.
    pub fn keyed_shapes_ok(envelope: &Map<String, Value>) -> bool {
        let object_or_null = |key: &str, map: &Map<String, Value>| {
            map.get(key)
                .is_none_or(|value| value.is_object() || value.is_null())
        };
        let string_or_null = |key: &str, map: &Map<String, Value>| {
            map.get(key)
                .is_none_or(|value| value.is_string() || value.is_null())
        };
        let nested_ok = ["hello", "status", "nowPlaying", "mic"]
            .iter()
            .all(|key| object_or_null(key, envelope));
        let enums_ok = ["quality", "internetQuality", "media"]
            .iter()
            .all(|key| string_or_null(key, envelope));
        let status_ok = match envelope.get("status").and_then(Value::as_object) {
            Some(status) => ["quality", "internetQuality", "path"]
                .iter()
                .all(|key| string_or_null(key, status)),
            None => true,
        };
        nested_ok && enums_ok && status_ok
    }

    fn finite_f32<E: serde::de::Error>(value: f64) -> Result<f32, E> {
        // Swift's `Float` decoding rejects a number outside Float's range
        // instead of rounding it to infinity.
        let narrowed = value as f32;
        if narrowed.is_finite() {
            Ok(narrowed)
        } else {
            Err(E::custom("number does not fit in Float"))
        }
    }

    /// A Swift `Float` field: shortest `f32` text, never non-finite.
    pub mod f32_value {
        use super::*;

        pub fn serialize<S: Serializer>(value: &f32, serializer: S) -> Result<S::Ok, S::Error> {
            if !value.is_finite() {
                return Err(S::Error::custom("non-finite Float"));
            }
            serializer.serialize_f32(*value)
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f32, D::Error> {
            finite_f32(f64::deserialize(deserializer)?)
        }
    }

    /// A Swift `Float?` field.
    pub mod optional_f32 {
        use super::*;

        pub fn serialize<S: Serializer>(
            value: &Option<f32>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match value {
                Some(value) => f32_value::serialize(value, serializer),
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<f32>, D::Error> {
            Option::<f64>::deserialize(deserializer)?
                .map(finite_f32)
                .transpose()
        }
    }

    /// A Swift `Double?` field: never non-finite.
    pub mod optional_f64 {
        use super::*;

        pub fn serialize<S: Serializer>(
            value: &Option<f64>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match value {
                Some(value) if !value.is_finite() => Err(S::Error::custom("non-finite Double")),
                Some(value) => serializer.serialize_f64(*value),
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<f64>, D::Error> {
            Option::<f64>::deserialize(deserializer)
        }
    }

    /// A Swift `Data?` field: padded standard base64 (Swift's default
    /// `.base64` strategy; decoding uses `Data(base64Encoded:)`, which
    /// rejects missing padding and whitespace).
    pub mod optional_base64 {
        use super::*;

        const ALPHABET: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

        pub fn encode(bytes: &[u8]) -> String {
            let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
            for chunk in bytes.chunks(3) {
                let b = [
                    chunk[0],
                    *chunk.get(1).unwrap_or(&0),
                    *chunk.get(2).unwrap_or(&0),
                ];
                let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
                for i in 0..4 {
                    if i <= chunk.len() {
                        out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
                    } else {
                        out.push('=');
                    }
                }
            }
            out
        }

        pub fn decode(text: &str) -> Option<Vec<u8>> {
            let bytes = text.as_bytes();
            if !bytes.len().is_multiple_of(4) {
                return None;
            }
            let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
            let quads = bytes.len() / 4;
            for (index, quad) in bytes.chunks(4).enumerate() {
                let last = index + 1 == quads;
                let padding = quad.iter().rev().take_while(|&&b| b == b'=').count();
                if padding > 2 || (padding > 0 && !last) {
                    return None;
                }
                let mut n = 0u32;
                for &b in &quad[..4 - padding] {
                    let sextet = ALPHABET.iter().position(|&a| a == b)? as u32;
                    n = n << 6 | sextet;
                }
                n <<= 6 * padding as u32;
                let decoded = [(n >> 16) as u8, (n >> 8) as u8, n as u8];
                out.extend_from_slice(&decoded[..3 - padding]);
            }
            Some(out)
        }

        pub fn serialize<S: Serializer>(
            value: &Option<Vec<u8>>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match value {
                Some(bytes) => serializer.serialize_str(&encode(bytes)),
                None => serializer.serialize_none(),
            }
        }

        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<Vec<u8>>, D::Error> {
            match Option::<String>::deserialize(deserializer)? {
                None => Ok(None),
                Some(text) => decode(&text)
                    .map(Some)
                    .ok_or_else(|| D::Error::custom("invalid base64")),
            }
        }
    }
}
