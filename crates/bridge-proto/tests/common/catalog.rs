//! The control-message catalog of `tools/swift-golden` (`controlCatalog()` in
//! Proto.swift), built by name on the Rust side. Shared by
//! `tests/swift_proto_compat.rs` and `examples/dump_rust_proto.rs`.

use bridge_core::{source_tag, StreamProfile};
use bridge_proto::control::{ControlMessage, MicState, PhoneHello, SourceStatus};
use bridge_proto::media::{MediaCommand, NowPlayingInfo};
use bridge_proto::quality::{InternetQuality, StreamPath, StreamQuality};

fn raw<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value).unwrap().as_str().unwrap().to_string()
}

/// `(name, message)` in the Swift catalog's order.
pub fn control_catalog() -> Vec<(String, ControlMessage)> {
    let mut full_hello = PhoneHello::new(
        "8F1E2D3C-0000-4000-8000-ABCDEFABCDEF",
        "Bartłomiej’s iPhone / Work",
        "Bartłomiej’s iPhone K7QZ",
    );
    full_hello.tailnet_addresses = Some(vec!["100.101.102.103".into(), "fd7a:115c:a1e0::1".into()]);
    full_hello.network = Some("cellular".into());
    full_hello.expensive_path = Some(true);
    let minimal_hello = PhoneHello::new("phone-1", "iPhone", "iPhone 2345");
    let mut v6_hello = minimal_hello.clone();
    v6_hello.protocol_version = Some(6);
    let full_status = SourceStatus {
        source_id: "mac-1".into(),
        name: "Studio Mac \"Ü\"".into(),
        source_tag: source_tag("mac-1"),
        driver_installed: true,
        output_is_ours: true,
        streaming_to_you: true,
        streaming_to: Some("iPhone 2345".into()),
        audio_playing: true,
        output_device_name: Some("iPhone (Mac Audio Bridge)".into()),
        volume: 0.7,
        muted: false,
        quality: StreamQuality::Opus128,
        used_by: Some("Other Mac".into()),
        problem: Some("Capture denied\nretry".into()),
        protocol_version: Some(5),
        tailnet_addresses: Some(vec!["100.64.0.1".into()]),
        path: Some(StreamPath::TailscaleDirect),
        profile: Some(StreamProfile::Wan),
        quality_note: Some("Over the Internet".into()),
        session_bytes: Some(123_456_789),
        megabytes_per_hour: Some(87.5),
        internet_quality: Some(InternetQuality::Saver),
    };
    let v1_status = SourceStatus {
        source_id: "mac-2".into(),
        name: "Old Mac".into(),
        source_tag: 1,
        volume: 1.0,
        muted: true,
        quality: StreamQuality::Pcm,
        protocol_version: None,
        ..SourceStatus::default()
    };
    let mut full_now_playing = NowPlayingInfo::new("Song / Title", true);
    full_now_playing.artist = Some("Artist".into());
    full_now_playing.album = Some("Album ł".into());
    full_now_playing.app = Some("com.apple.Music".into());
    full_now_playing.duration = Some(215.5);
    full_now_playing.elapsed = Some(12.25);
    full_now_playing.artwork = Some(vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]);
    full_now_playing.can_control = true;
    let mut minimal_now_playing = NowPlayingInfo::new("", false);
    minimal_now_playing.can_control = false;

    let mut list: Vec<(&str, ControlMessage)> = vec![
        ("hello-minimal", ControlMessage::Hello(minimal_hello)),
        ("hello-full", ControlMessage::Hello(full_hello)),
        ("hello-v6", ControlMessage::Hello(v6_hello)),
        ("connect", ControlMessage::Connect),
        ("disconnect", ControlMessage::Disconnect),
        ("release", ControlMessage::Release { by_name: "Studio Mac / Łódź".into() }),
        ("setVolume-0", ControlMessage::SetVolume(0.0)),
        ("setVolume-1", ControlMessage::SetVolume(1.0)),
        ("setVolume-0.7", ControlMessage::SetVolume(0.7)),
        ("setVolume-0.25", ControlMessage::SetVolume(0.25)),
        ("setMuted-true", ControlMessage::SetMuted(true)),
        ("setMuted-false", ControlMessage::SetMuted(false)),
        ("status-full", ControlMessage::Status(full_status)),
        ("status-v1", ControlMessage::Status(v1_status)),
        ("claim", ControlMessage::Claim),
        ("nowPlaying-null", ControlMessage::NowPlaying(None)),
        ("nowPlaying-full", ControlMessage::NowPlaying(Some(full_now_playing))),
        ("nowPlaying-minimal", ControlMessage::NowPlaying(Some(minimal_now_playing))),
        (
            "micState-full",
            ControlMessage::MicState(MicState::new(true, false, true, Some("Needs the app".into()))),
        ),
        ("micState-minimal", ControlMessage::MicState(MicState::new(false, false, false, None))),
        ("micStart", ControlMessage::MicStart),
        ("micStop", ControlMessage::MicStop),
    ];
    let mut out: Vec<(String, ControlMessage)> = list.drain(..).map(|(n, m)| (n.to_string(), m)).collect();
    for quality in StreamQuality::ALL {
        out.push((format!("setQuality-{}", quality.raw_value()), ControlMessage::SetQuality(quality)));
    }
    for quality in InternetQuality::ALL {
        out.push((format!("setInternetQuality-{}", quality.raw_value()), ControlMessage::SetInternetQuality(quality)));
    }
    for command in MediaCommand::ALL {
        out.push((format!("media-{}", raw(&command)), ControlMessage::Media(command)));
    }
    out
}
