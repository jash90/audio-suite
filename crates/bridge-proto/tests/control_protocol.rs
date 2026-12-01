//! Port of Swift `ControlProtocolTests.swift`, the control parts of
//! `MicStreamTests.swift` / `InternetModeTests.swift`, and golden payloads
//! of every message type as Swift's `JSONEncoder` writes them.

use bridge_core::{source_tag, StreamProfile};
use bridge_proto::control::{
    ControlMessage, ControlProtocol, ControlProtocolError, MicState, PhoneHello, SourceStatus,
};
use bridge_proto::framing::{encode_frame, ControlFrameDecoder};
use bridge_proto::media::{MediaCommand, NowPlayingInfo};
use bridge_proto::quality::{InternetQuality, StreamPath, StreamQuality};

const STATUS_ID: &str = "8D1F0C2E-3A4B-4C5D-9E6F-7A8B9C0D1E2F";

fn status() -> SourceStatus {
    SourceStatus {
        source_id: STATUS_ID.into(),
        name: "Studio Mac".into(),
        source_tag: source_tag(STATUS_ID),
        driver_installed: true,
        output_is_ours: true,
        streaming_to_you: true,
        streaming_to: Some("iPhone 7KQ2".into()),
        audio_playing: true,
        output_device_name: Some("iPhone (Mac Audio Bridge)".into()),
        volume: 0.75,
        muted: false,
        quality: StreamQuality::Opus128,
        used_by: None,
        problem: None,
        ..Default::default()
    }
}

fn all_messages() -> Vec<ControlMessage> {
    vec![
        ControlMessage::Hello(PhoneHello::new("P1", "iPhone 7KQ2", "iPhone 7KQ2")),
        ControlMessage::Connect,
        ControlMessage::Disconnect,
        ControlMessage::Release {
            by_name: "Office Mac".into(),
        },
        ControlMessage::SetVolume(0.5),
        ControlMessage::SetMuted(true),
        ControlMessage::SetQuality(StreamQuality::Pcm),
        ControlMessage::Status(status()),
        ControlMessage::Claim,
    ]
}

fn decode_str(text: &str) -> Result<ControlMessage, ControlProtocolError> {
    ControlMessage::decode(text.as_bytes())
}

fn envelope_version(message: &ControlMessage) -> i64 {
    let value: serde_json::Value = serde_json::from_slice(&message.payload()).unwrap();
    value["v"].as_i64().unwrap()
}

// MARK: - ControlProtocolTests.swift

/// "Every message survives a frame round trip"
#[test]
fn round_trips() {
    for message in all_messages() {
        let mut decoder = ControlFrameDecoder::new();
        let payloads = decoder.append(&message.frame()).unwrap();
        assert_eq!(payloads.len(), 1);
        assert_eq!(ControlMessage::decode(&payloads[0]).unwrap(), message);
        assert_eq!(decoder.pending_bytes(), 0);
    }
}

/// "Frames split at every byte boundary and concatenated frames decode in order"
#[test]
fn stream_reassembly() {
    let stream: Vec<u8> = all_messages()
        .iter()
        .flat_map(ControlMessage::frame)
        .collect();
    for chunk_size in [1, 3, 7, 64, stream.len()] {
        let mut decoder = ControlFrameDecoder::new();
        let mut decoded = Vec::new();
        for chunk in stream.chunks(chunk_size) {
            for payload in decoder.append(chunk).unwrap() {
                decoded.push(ControlMessage::decode(&payload).unwrap());
            }
        }
        assert_eq!(decoded, all_messages());
    }
}

/// "The frame header is a big-endian payload length"
#[test]
fn length_prefix() {
    let frame = ControlMessage::Connect.frame();
    let payload = ControlMessage::Connect.payload();
    assert_eq!(frame.len(), 4 + payload.len());
    assert_eq!(
        frame[..4],
        [
            0,
            0,
            (payload.len() >> 8) as u8,
            (payload.len() & 0xFF) as u8
        ]
    );
    assert_eq!(
        String::from_utf8(payload).unwrap(),
        r#"{"type":"connect","v":1}"#
    );
    assert_eq!(encode_frame(b"abc"), [0, 0, 0, 3, b'a', b'b', b'c']);
}

/// "A different envelope version is reported as a version mismatch"
#[test]
fn version_mismatch() {
    assert_eq!(ControlProtocol::VERSION, 6);
    for version in [0, 7] {
        let payload = format!(r#"{{"v":{version},"type":"connect"}}"#);
        assert_eq!(
            decode_str(&payload),
            Err(ControlProtocolError::VersionMismatch(version))
        );
    }
    // Every version in MINIMUM_VERSION..=VERSION is accepted.
    for version in ControlProtocol::MINIMUM_VERSION..=ControlProtocol::VERSION {
        let payload = format!(r#"{{"v":{version},"type":"connect"}}"#);
        assert_eq!(decode_str(&payload), Ok(ControlMessage::Connect));
    }
    assert_eq!(
        decode_str(r#"{"v":7,"type":"connect"}"#),
        Err(ControlProtocolError::VersionMismatch(7))
    );
    // Even when the rest of a newer envelope is unknown to us.
    assert_eq!(
        decode_str(r#"{"v":9,"type":"teleport","where":"moon"}"#),
        Err(ControlProtocolError::VersionMismatch(9))
    );
}

/// "Malformed payloads are rejected without killing the stream"
#[test]
fn malformed_payloads() {
    let bad = [
        "not json",
        r#"{"type":"connect"}"#,                            // no version
        r#"{"v":2}"#,                                       // no type
        r#"{"v":2,"type":"teleport"}"#,                     // unknown type
        r#"{"v":2,"type":"release"}"#,                      // missing field
        r#"{"v":2,"type":"setVolume","volume":"loud"}"#,    // wrong type
        r#"{"v":2,"type":"setQuality","quality":"mp3"}"#,   // unknown quality
        r#"{"v":2,"type":"status","status":{"name":"x"}}"#, // incomplete status
    ];
    for text in bad {
        assert_eq!(
            decode_str(text),
            Err(ControlProtocolError::Malformed),
            "{text}"
        );
    }
    // A malformed frame between two good ones: the good ones still decode.
    let mut stream = ControlMessage::Connect.frame();
    let junk = b"garbage";
    stream.extend_from_slice(&[0, 0, 0, junk.len() as u8]);
    stream.extend_from_slice(junk);
    stream.extend_from_slice(&ControlMessage::Claim.frame());
    let mut decoder = ControlFrameDecoder::new();
    let payloads = decoder.append(&stream).unwrap();
    assert_eq!(payloads.len(), 3);
    assert_eq!(
        ControlMessage::decode(&payloads[0]),
        Ok(ControlMessage::Connect)
    );
    assert_eq!(
        ControlMessage::decode(&payloads[1]),
        Err(ControlProtocolError::Malformed)
    );
    assert_eq!(
        ControlMessage::decode(&payloads[2]),
        Ok(ControlMessage::Claim)
    );
}

/// "Oversized and empty frames are fatal"
#[test]
fn fatal_frames() {
    let mut decoder = ControlFrameDecoder::new();
    assert_eq!(
        decoder.append(&[1, 0, 0, 0]),
        Err(ControlProtocolError::FrameTooLarge(0x0100_0000))
    );
    let mut empty = ControlFrameDecoder::new();
    assert_eq!(
        empty.append(&[0, 0, 0, 0]),
        Err(ControlProtocolError::EmptyFrame)
    );
}

/// "Volume is clamped to 0...1"
#[test]
fn volume_clamped() {
    assert_eq!(
        decode_str(r#"{"v":2,"type":"setVolume","volume":3}"#),
        Ok(ControlMessage::SetVolume(1.0))
    );
    assert_eq!(
        decode_str(r#"{"v":2,"type":"setVolume","volume":-1}"#),
        Ok(ControlMessage::SetVolume(0.0))
    );
}

/// "Source tags are stable, case-insensitive and never zero"
#[test]
fn source_tags() {
    assert_eq!(source_tag(STATUS_ID), source_tag(&STATUS_ID.to_lowercase()));
    assert_ne!(source_tag(STATUS_ID), source_tag("another"));
    assert_ne!(source_tag(""), 0);
}

/// "TXT version compatibility"
#[test]
fn txt_compatibility() {
    assert!(ControlProtocol::is_compatible(None));
    assert!(ControlProtocol::is_compatible(Some("2")));
    assert!(!ControlProtocol::is_compatible(Some("1")));
}

/// "Audio datagrams carry the source tag"
#[test]
fn datagram_source_tag() {
    use bridge_core::{AudioCodec, AudioDatagram, AudioPacket, AudioPacketFlags, RedundancyPacker};
    let mut packer = RedundancyPacker::default();
    packer.source_tag = 0xCAFE_F00D;
    let frame = AudioPacket::new(AudioCodec::Opus, 7, 7 * 240, vec![1; 120])
        .with_flags(AudioPacketFlags::DISCONTINUITY);
    let datagrams = packer.pack(frame);
    assert_eq!(datagrams.len(), 1);
    let decoded = AudioDatagram::decode(&datagrams[0]).unwrap();
    assert_eq!(decoded.source, 0xCAFE_F00D);
    assert!(decoded.has_primary());
    assert_eq!(datagrams[0].len(), AudioDatagram::HEADER_SIZE + 3 + 120);
}

// MARK: - MicStreamTests.swift (MicControlTests)

/// "micStart / micStop / micState round trip as version 4"
#[test]
fn mic_round_trips() {
    let messages = [
        ControlMessage::MicStart,
        ControlMessage::MicStop,
        ControlMessage::MicState(MicState::new(true, false, false, None)),
        ControlMessage::MicState(MicState::new(
            false,
            false,
            true,
            Some("Microphone access is off".into()),
        )),
    ];
    for message in messages {
        assert_eq!(message.required_version(), ControlProtocol::MIC_VERSION);
        let mut decoder = ControlFrameDecoder::new();
        let payloads = decoder.append(&message.frame()).unwrap();
        assert_eq!(ControlMessage::decode(&payloads[0]).unwrap(), message);
        assert_eq!(envelope_version(&message), 4);
    }
    assert_eq!(
        String::from_utf8(ControlMessage::MicStart.payload()).unwrap(),
        r#"{"type":"micStart","v":4}"#
    );
}

/// "Version gating: v4 is the mic version; a mic message under an older envelope is malformed"
#[test]
fn mic_version_gating() {
    assert_eq!(ControlProtocol::VERSION, 6);
    assert_eq!(ControlProtocol::MIC_VERSION, 4);
    assert_eq!(ControlProtocol::MEDIA_VERSION, 2);
    for text in [
        r#"{"v":3,"type":"micStart"}"#,
        r#"{"v":3,"type":"micState","mic":{"armed":true,"sending":true,"muted":false}}"#,
        r#"{"v":4,"type":"micState"}"#,
    ] {
        assert_eq!(
            decode_str(text),
            Err(ControlProtocolError::Malformed),
            "{text}"
        );
    }
    assert_eq!(
        decode_str(r#"{"v":7,"type":"micStart"}"#),
        Err(ControlProtocolError::VersionMismatch(7))
    );
    // Older messages keep their envelope versions.
    assert_eq!(ControlMessage::Connect.required_version(), 1);
    assert_eq!(
        ControlMessage::Media(MediaCommand::TogglePlayPause).required_version(),
        2
    );
}

// MARK: - InternetModeTests.swift

/// "Hello and status carry the tailnet fields; a v2 envelope without them still decodes"
#[test]
fn internet_fields_round_trip() {
    let hello = PhoneHello {
        tailnet_addresses: Some(vec!["100.90.20.2".into()]),
        network: Some("cellular".into()),
        expensive_path: Some(true),
        ..PhoneHello::new("P", "iPhone 7KQ2", "iPhone 7KQ2")
    };
    let message = ControlMessage::Hello(hello);
    assert_eq!(ControlMessage::decode(&message.payload()), Ok(message));
    let status = SourceStatus {
        source_id: "S".into(),
        name: "MacBook".into(),
        source_tag: 7,
        driver_installed: true,
        output_is_ours: true,
        streaming_to_you: true,
        streaming_to: Some("iPhone 7KQ2".into()),
        audio_playing: true,
        output_device_name: None,
        volume: 0.5,
        muted: false,
        quality: StreamQuality::Opus192,
        used_by: None,
        problem: None,
        tailnet_addresses: Some(vec!["100.90.10.1".into()]),
        path: Some(StreamPath::TailscaleRelay),
        profile: Some(StreamProfile::Wan),
        quality_note: Some("x".into()),
        session_bytes: Some(12_345),
        megabytes_per_hour: Some(199.4),
        ..Default::default()
    };
    let message = ControlMessage::Status(status);
    assert_eq!(ControlMessage::decode(&message.payload()), Ok(message));
    let bare =
        r#"{"v":2,"type":"hello","hello":{"phoneID":"P","phoneName":"n","receiverService":"r"}}"#;
    assert_eq!(
        decode_str(bare),
        Ok(ControlMessage::Hello(PhoneHello::new("P", "n", "r")))
    );
}

// MARK: - Golden payloads (Swift JSONEncoder, .sortedKeys)
//
// The strings are Swift's real output (crates/bridge-core/tests/fixtures/
// swift_golden.json, `proto.control`). Every one must match byte for byte,
// float-carrying ones included, and decode back to the message.

fn full_status() -> SourceStatus {
    SourceStatus {
        audio_playing: true,
        driver_installed: true,
        internet_quality: Some(InternetQuality::Saver),
        megabytes_per_hour: Some(87.5),
        muted: false,
        name: "Studio Mac \"Ü\"".into(),
        output_device_name: Some("iPhone (Mac Audio Bridge)".into()),
        output_is_ours: true,
        path: Some(StreamPath::TailscaleDirect),
        problem: Some("Capture denied\nretry".into()),
        profile: Some(StreamProfile::Wan),
        protocol_version: Some(5),
        quality: StreamQuality::Opus128,
        quality_note: Some("Over the Internet".into()),
        session_bytes: Some(123_456_789),
        source_id: "mac-1".into(),
        source_tag: source_tag("mac-1"),
        streaming_to: Some("iPhone 2345".into()),
        streaming_to_you: true,
        tailnet_addresses: Some(vec!["100.64.0.1".into()]),
        used_by: Some("Other Mac".into()),
        volume: 0.7,
    }
}

fn goldens() -> Vec<(ControlMessage, &'static str)> {
    let full_hello = PhoneHello {
        expensive_path: Some(true),
        network: Some("cellular".into()),
        phone_id: "8F1E2D3C-0000-4000-8000-ABCDEFABCDEF".into(),
        phone_name: "Bartłomiej’s iPhone / Work".into(),
        protocol_version: None,
        receiver_service: "Bartłomiej’s iPhone K7QZ".into(),
        tailnet_addresses: Some(vec!["100.101.102.103".into(), "fd7a:115c:a1e0::1".into()]),
    };
    let v1_status = SourceStatus {
        muted: true,
        name: "Old Mac".into(),
        protocol_version: None,
        quality: StreamQuality::Pcm,
        source_id: "mac-2".into(),
        source_tag: 1,
        volume: 1.0,
        ..Default::default()
    };
    let full_track = NowPlayingInfo {
        album: Some("Album ł".into()),
        app: Some("com.apple.Music".into()),
        artist: Some("Artist".into()),
        artwork: Some(vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]),
        can_control: true,
        duration: Some(215.5),
        elapsed: Some(12.25),
        is_playing: true,
        title: "Song / Title".into(),
    };
    let minimal_track = NowPlayingInfo {
        can_control: false,
        ..NowPlayingInfo::new("", false)
    };
    use ControlMessage as M;
    vec![
        (
            M::Hello(PhoneHello::new("phone-1", "iPhone", "iPhone 2345")),
            r#"{"hello":{"phoneID":"phone-1","phoneName":"iPhone","receiverService":"iPhone 2345"},"type":"hello","v":1}"#,
        ),
        (
            M::Hello(full_hello),
            r#"{"hello":{"expensivePath":true,"network":"cellular","phoneID":"8F1E2D3C-0000-4000-8000-ABCDEFABCDEF","phoneName":"Bartłomiej’s iPhone \/ Work","receiverService":"Bartłomiej’s iPhone K7QZ","tailnetAddresses":["100.101.102.103","fd7a:115c:a1e0::1"]},"type":"hello","v":1}"#,
        ),
        (
            M::Hello(PhoneHello {
                protocol_version: Some(6),
                ..PhoneHello::new("phone-1", "iPhone", "iPhone 2345")
            }),
            r#"{"hello":{"phoneID":"phone-1","phoneName":"iPhone","protocolVersion":6,"receiverService":"iPhone 2345"},"type":"hello","v":1}"#,
        ),
        (M::Connect, r#"{"type":"connect","v":1}"#),
        (M::Disconnect, r#"{"type":"disconnect","v":1}"#),
        (
            M::Release {
                by_name: "Studio Mac / Łódź".into(),
            },
            r#"{"byName":"Studio Mac \/ Łódź","type":"release","v":1}"#,
        ),
        (
            M::SetVolume(0.0),
            r#"{"type":"setVolume","v":1,"volume":0}"#,
        ),
        (
            M::SetVolume(1.0),
            r#"{"type":"setVolume","v":1,"volume":1}"#,
        ),
        (
            M::SetVolume(0.7),
            r#"{"type":"setVolume","v":1,"volume":0.7}"#,
        ),
        (
            M::SetVolume(0.25),
            r#"{"type":"setVolume","v":1,"volume":0.25}"#,
        ),
        (
            M::SetMuted(true),
            r#"{"muted":true,"type":"setMuted","v":1}"#,
        ),
        (
            M::SetMuted(false),
            r#"{"muted":false,"type":"setMuted","v":1}"#,
        ),
        (
            M::Status(full_status()),
            r#"{"status":{"audioPlaying":true,"driverInstalled":true,"internetQuality":"saver","megabytesPerHour":87.5,"muted":false,"name":"Studio Mac \"Ü\"","outputDeviceName":"iPhone (Mac Audio Bridge)","outputIsOurs":true,"path":"tailscaleDirect","problem":"Capture denied\nretry","profile":1,"protocolVersion":5,"quality":"opus128","qualityNote":"Over the Internet","sessionBytes":123456789,"sourceID":"mac-1","sourceTag":2479955882,"streamingTo":"iPhone 2345","streamingToYou":true,"tailnetAddresses":["100.64.0.1"],"usedBy":"Other Mac","volume":0.7},"type":"status","v":1}"#,
        ),
        (
            M::Status(v1_status),
            r#"{"status":{"audioPlaying":false,"driverInstalled":false,"muted":true,"name":"Old Mac","outputIsOurs":false,"quality":"pcm","sourceID":"mac-2","sourceTag":1,"streamingToYou":false,"volume":1},"type":"status","v":1}"#,
        ),
        (M::Claim, r#"{"type":"claim","v":1}"#),
        (M::NowPlaying(None), r#"{"type":"nowPlaying","v":2}"#),
        (
            M::NowPlaying(Some(full_track)),
            r#"{"nowPlaying":{"album":"Album ł","app":"com.apple.Music","artist":"Artist","artwork":"\/9j\/4AAQ","canControl":true,"duration":215.5,"elapsed":12.25,"isPlaying":true,"title":"Song \/ Title"},"type":"nowPlaying","v":2}"#,
        ),
        (
            M::NowPlaying(Some(minimal_track)),
            r#"{"nowPlaying":{"canControl":false,"isPlaying":false,"title":""},"type":"nowPlaying","v":2}"#,
        ),
        (
            M::MicState(MicState::new(
                true,
                false,
                true,
                Some("Needs the app".into()),
            )),
            r#"{"mic":{"armed":true,"muted":true,"problem":"Needs the app","sending":false},"type":"micState","v":4}"#,
        ),
        (
            M::MicState(MicState::new(false, false, false, None)),
            r#"{"mic":{"armed":false,"muted":false,"sending":false},"type":"micState","v":4}"#,
        ),
        (M::MicStart, r#"{"type":"micStart","v":4}"#),
        (M::MicStop, r#"{"type":"micStop","v":4}"#),
        (
            M::SetQuality(StreamQuality::Opus192),
            r#"{"quality":"opus192","type":"setQuality","v":1}"#,
        ),
        (
            M::SetQuality(StreamQuality::Opus128),
            r#"{"quality":"opus128","type":"setQuality","v":1}"#,
        ),
        (
            M::SetQuality(StreamQuality::Opus96),
            r#"{"quality":"opus96","type":"setQuality","v":1}"#,
        ),
        (
            M::SetQuality(StreamQuality::Opus64),
            r#"{"quality":"opus64","type":"setQuality","v":1}"#,
        ),
        (
            M::SetQuality(StreamQuality::Opus48),
            r#"{"quality":"opus48","type":"setQuality","v":1}"#,
        ),
        (
            M::SetQuality(StreamQuality::Pcm),
            r#"{"quality":"pcm","type":"setQuality","v":1}"#,
        ),
        (
            M::SetInternetQuality(InternetQuality::High),
            r#"{"internetQuality":"high","type":"setInternetQuality","v":5}"#,
        ),
        (
            M::SetInternetQuality(InternetQuality::Standard),
            r#"{"internetQuality":"standard","type":"setInternetQuality","v":5}"#,
        ),
        (
            M::SetInternetQuality(InternetQuality::Saver),
            r#"{"internetQuality":"saver","type":"setInternetQuality","v":5}"#,
        ),
        (
            M::SetInternetQuality(InternetQuality::Floor),
            r#"{"internetQuality":"floor","type":"setInternetQuality","v":5}"#,
        ),
        (
            M::Media(MediaCommand::Play),
            r#"{"media":"play","type":"media","v":2}"#,
        ),
        (
            M::Media(MediaCommand::Pause),
            r#"{"media":"pause","type":"media","v":2}"#,
        ),
        (
            M::Media(MediaCommand::TogglePlayPause),
            r#"{"media":"togglePlayPause","type":"media","v":2}"#,
        ),
        (
            M::Media(MediaCommand::NextTrack),
            r#"{"media":"nextTrack","type":"media","v":2}"#,
        ),
        (
            M::Media(MediaCommand::PreviousTrack),
            r#"{"media":"previousTrack","type":"media","v":2}"#,
        ),
    ]
}

#[test]
fn golden_payloads_match_swift_bytes_and_decode_back() {
    let goldens = goldens();
    assert_eq!(goldens.len(), 37);
    let mut types: Vec<&str> = goldens
        .iter()
        .map(|(message, _)| message.type_name())
        .collect();
    types.dedup();
    types.sort_unstable();
    types.dedup();
    assert_eq!(types.len(), 15, "every message type has a golden");
    for (message, expected) in goldens {
        assert_eq!(String::from_utf8(message.payload()).unwrap(), expected);
        assert_eq!(decode_str(expected), Ok(message));
    }
}

#[test]
fn golden_status_source_tag_is_the_fnv_of_its_id() {
    assert_eq!(source_tag("mac-1"), 2_479_955_882);
}

// MARK: - Edge cases of the Swift encoder / decoder

#[test]
fn swift_float_text() {
    let payload =
        |volume: f32| String::from_utf8(ControlMessage::SetVolume(volume).payload()).unwrap();
    assert_eq!(payload(0.1), r#"{"type":"setVolume","v":1,"volume":0.1}"#);
    assert_eq!(payload(-0.0), r#"{"type":"setVolume","v":1,"volume":-0}"#);
    assert_eq!(
        payload(0.0001),
        r#"{"type":"setVolume","v":1,"volume":0.0001}"#
    );
    assert_eq!(
        payload(0.00001),
        r#"{"type":"setVolume","v":1,"volume":1e-05}"#
    );
    assert_eq!(
        payload(1.5e30),
        r#"{"type":"setVolume","v":1,"volume":1.5e+30}"#
    );
    assert_eq!(payload(123.0), r#"{"type":"setVolume","v":1,"volume":123}"#);
    // Exponential floats still decode.
    assert_eq!(
        decode_str(r#"{"type":"setVolume","v":1,"volume":1e-05}"#),
        Ok(ControlMessage::SetVolume(0.00001))
    );
}

#[test]
fn non_finite_floats_fail_the_encoding_like_swift() {
    assert!(ControlMessage::SetVolume(f32::NAN).payload().is_empty());
    assert_eq!(
        ControlMessage::SetVolume(f32::INFINITY).frame(),
        [0, 0, 0, 0]
    );
    let status = SourceStatus {
        megabytes_per_hour: Some(f64::NAN),
        ..full_status()
    };
    assert!(ControlMessage::Status(status).payload().is_empty());
}

#[test]
fn swift_keyed_decoding_rejects_arrays_and_wrapped_enums() {
    for text in [
        r#"[1,"connect"]"#,
        r#"{"v":1,"type":"hello","hello":["P","n","r"]}"#,
        r#"{"v":1,"type":"setQuality","quality":{"pcm":null}}"#,
        r#"{"v":2,"type":"media","media":{"play":null}}"#,
        r#"{"v":1,"type":"setVolume","volume":1e39}"#,
        r#"{"v":1,"type":"connect","quality":"mp3"}"#, // an unrelated field must still decode
        r#"{"v":1.5,"type":"connect"}"#,
    ] {
        assert_eq!(
            decode_str(text),
            Err(ControlProtocolError::Malformed),
            "{text}"
        );
    }
    // Unknown keys and explicit nulls are fine.
    assert_eq!(
        decode_str(r#"{"v":1,"type":"connect","extra":[1],"hello":null}"#),
        Ok(ControlMessage::Connect)
    );
    assert_eq!(
        decode_str(r#"{"v":2,"type":"nowPlaying","nowPlaying":null}"#),
        Ok(ControlMessage::NowPlaying(None))
    );
}

#[test]
fn set_internet_quality_needs_version_5() {
    assert_eq!(
        decode_str(r#"{"v":4,"type":"setInternetQuality","internetQuality":"high"}"#),
        Err(ControlProtocolError::Malformed)
    );
    assert_eq!(
        decode_str(r#"{"v":5,"type":"setInternetQuality"}"#),
        Err(ControlProtocolError::Malformed)
    );
}

#[test]
fn effective_quality_follows_the_profile() {
    let lan = SourceStatus {
        quality: StreamQuality::Pcm,
        ..Default::default()
    };
    assert_eq!(lan.effective_quality(), StreamQuality::Pcm);
    let wan = SourceStatus {
        profile: Some(StreamProfile::Wan),
        ..lan.clone()
    };
    assert_eq!(wan.effective_quality(), InternetQuality::Standard.quality());
    let saver = SourceStatus {
        internet_quality: Some(InternetQuality::Saver),
        ..wan
    };
    assert_eq!(saver.effective_quality(), StreamQuality::Opus64);
}

#[test]
fn constants() {
    assert_eq!(ControlProtocol::PREFERRED_PORT, 49_001);
    assert_eq!(ControlProtocol::MAX_FRAME_BYTES, 65_536);
    assert_eq!(ControlProtocol::TXT_VERSION, "2");
    assert_eq!(ControlProtocol::INTERNET_QUALITY_VERSION, 5);
    assert_eq!(ControlProtocol::SERVICE_TYPE, "_macaudiosrc._tcp");
    // The largest legal frame passes, one byte more is fatal.
    let mut decoder = ControlFrameDecoder::new();
    let mut frame = vec![0, 1, 0, 0];
    frame.extend(std::iter::repeat(b'x').take(65_536));
    assert_eq!(decoder.append(&frame).unwrap().len(), 1);
    assert_eq!(
        decoder.append(&[0, 1, 0, 1]),
        Err(ControlProtocolError::FrameTooLarge(65_537))
    );
}
