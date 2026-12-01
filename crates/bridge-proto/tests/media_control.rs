//! Port of Swift `MediaControlTests.swift`.

use bridge_core::source_tag;
use bridge_proto::arbiter::SourceArbiter;
use bridge_proto::control::{
    ControlMessage, ControlProtocol, ControlProtocolError, PhoneHello, SourceStatus,
};
use bridge_proto::framing::ControlFrameDecoder;
use bridge_proto::media::{
    parse_iso8601, MediaCommand, MediaControlRouter, MediaRemoteAdapterStream, MediaRoute,
    NowPlayingInfo, NowPlayingThrottle, ThrottleDecision,
};
use bridge_proto::quality::StreamQuality;

const ID_A: &str = "AAAAAAAA-0000-0000-0000-000000000001";

fn track() -> NowPlayingInfo {
    NowPlayingInfo {
        album: Some("Café Belga".into()),
        app: Some("Spotify".into()),
        artist: Some("Taco Hemingway".into()),
        artwork: Some(vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3]),
        can_control: true,
        duration: Some(201.5),
        elapsed: Some(12.0),
        is_playing: true,
        title: "Tamagotchi".into(),
    }
}

/// `ControlProtocolTests.allMessages`.
fn version_1_messages() -> Vec<ControlMessage> {
    use bridge_proto::control::PhoneHello;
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
        ControlMessage::Status(control_tests_status()),
        ControlMessage::Claim,
    ]
}

/// `ControlProtocolTests.status`.
fn control_tests_status() -> SourceStatus {
    let id = "8D1F0C2E-3A4B-4C5D-9E6F-7A8B9C0D1E2F";
    SourceStatus {
        source_id: id.into(),
        name: "Studio Mac".into(),
        source_tag: source_tag(id),
        driver_installed: true,
        output_is_ours: true,
        streaming_to_you: true,
        streaming_to: Some("iPhone 7KQ2".into()),
        audio_playing: true,
        output_device_name: Some("iPhone (Mac Audio Bridge)".into()),
        volume: 0.75,
        muted: false,
        quality: StreamQuality::Opus128,
        ..Default::default()
    }
}

// MARK: - Protocol

/// "media and nowPlaying survive a frame round trip"
#[test]
fn round_trips() {
    let mut messages: Vec<ControlMessage> = MediaCommand::ALL
        .iter()
        .map(|c| ControlMessage::Media(*c))
        .collect();
    messages.push(ControlMessage::NowPlaying(Some(track())));
    messages.push(ControlMessage::NowPlaying(Some(NowPlayingInfo {
        can_control: false,
        ..NowPlayingInfo::new("Live", false)
    })));
    messages.push(ControlMessage::NowPlaying(None));
    for message in messages {
        let mut decoder = ControlFrameDecoder::new();
        let payloads = decoder.append(&message.frame()).unwrap();
        assert_eq!(payloads.len(), 1);
        assert_eq!(ControlMessage::decode(&payloads[0]).unwrap(), message);
    }
}

/// "Version 1 messages keep v:1 on the wire, the new ones carry v:2"
#[test]
fn per_message_version() {
    assert_eq!(ControlProtocol::VERSION, 6);
    for message in version_1_messages() {
        assert_eq!(message.required_version(), 1);
        let probe: serde_json::Value = serde_json::from_slice(&message.payload()).unwrap();
        assert_eq!(probe["v"].as_i64(), Some(1));
    }
    let media =
        String::from_utf8(ControlMessage::Media(MediaCommand::TogglePlayPause).payload()).unwrap();
    assert_eq!(media, r#"{"media":"togglePlayPause","type":"media","v":2}"#);
    assert_eq!(
        String::from_utf8(ControlMessage::NowPlaying(None).payload()).unwrap(),
        r#"{"type":"nowPlaying","v":2}"#
    );
}

/// "A version 1 status (no protocolVersion) still decodes; a new status reports the current version"
#[test]
fn status_protocol_version() {
    let old = SourceStatus {
        protocol_version: None,
        ..control_tests_status()
    };
    let old_payload = ControlMessage::Status(old).payload();
    assert!(!String::from_utf8(old_payload.clone())
        .unwrap()
        .contains("protocolVersion"));
    let ControlMessage::Status(decoded_old) = ControlMessage::decode(&old_payload).unwrap() else {
        panic!("not a status");
    };
    assert_eq!(decoded_old.protocol_version, None);
    assert_eq!(
        control_tests_status().protocol_version,
        Some(ControlProtocol::VERSION)
    );
}

/// "Malformed media frames are rejected"
#[test]
fn malformed() {
    for text in [
        r#"{"v":2,"type":"media"}"#,
        r#"{"v":2,"type":"media","media":"rewind"}"#,
        r#"{"v":2,"type":"nowPlaying","nowPlaying":{"title":"x"}}"#,
    ] {
        assert_eq!(
            ControlMessage::decode(text.as_bytes()),
            Err(ControlProtocolError::Malformed),
            "{text}"
        );
    }
}

/// "A frame with the largest artwork fits the frame limit"
#[test]
fn artwork_fits() {
    let info = NowPlayingInfo {
        artwork: Some(vec![0xAB; NowPlayingInfo::MAX_ARTWORK_BYTES]),
        ..track()
    };
    assert!(
        ControlMessage::NowPlaying(Some(info)).payload().len() < ControlProtocol::MAX_FRAME_BYTES
    );
}

// MARK: - Artwork capability (ArtworkTests.swift)

fn hello(version: Option<i64>, expensive: Option<bool>) -> PhoneHello {
    PhoneHello {
        expensive_path: expensive,
        protocol_version: version,
        ..PhoneHello::new("P1", "iPhone", "iPhone")
    }
}

/// "Only a version 6 phone on an inexpensive path gets the large artwork budget"
#[test]
fn artwork_limit() {
    let (small, large) = (NowPlayingInfo::MAX_ARTWORK_BYTES, NowPlayingInfo::LARGE_ARTWORK_BYTES);
    assert_eq!(ControlProtocol::LARGE_ARTWORK_VERSION, 6);
    assert_eq!(small, 24 * 1024);
    assert_eq!(large, 40 * 1024);
    assert_eq!(NowPlayingInfo::artwork_limit(None), small);
    assert_eq!(NowPlayingInfo::artwork_limit(Some(&hello(None, None))), small);
    assert_eq!(NowPlayingInfo::artwork_limit(Some(&hello(Some(5), None))), small);
    assert_eq!(NowPlayingInfo::artwork_limit(Some(&hello(Some(6), None))), large);
    assert_eq!(NowPlayingInfo::artwork_limit(Some(&hello(Some(6), Some(false)))), large);
    assert_eq!(NowPlayingInfo::artwork_limit(Some(&hello(Some(6), Some(true)))), small);
}

/// "Each phone gets the artwork its budget allows: large, compact or none"
#[test]
fn outgoing_artwork() {
    let large = vec![1u8; 30 * 1024];
    let compact = vec![2u8; 20 * 1024];
    let info = NowPlayingInfo { artwork: Some(large.clone()), ..track() };
    let pick = |limit: usize, compact: Option<&[u8]>| info.outgoing(limit, compact).artwork;
    assert_eq!(pick(NowPlayingInfo::LARGE_ARTWORK_BYTES, Some(&compact)), Some(large.clone()));
    assert_eq!(pick(NowPlayingInfo::MAX_ARTWORK_BYTES, Some(&compact)), Some(compact.clone()));
    assert_eq!(pick(NowPlayingInfo::MAX_ARTWORK_BYTES, None), None);
    assert_eq!(pick(10 * 1024, Some(&compact)), None);
    let small = NowPlayingInfo { artwork: Some(compact.clone()), ..track() };
    assert_eq!(small.outgoing(NowPlayingInfo::MAX_ARTWORK_BYTES, Some(&compact)), small);
}

/// "Artwork that would push the frame past maxFrameBytes falls back to compact, then to none"
#[test]
fn outgoing_frame_guard() {
    let compact = vec![2u8; 8 * 1024];
    let mut info = NowPlayingInfo {
        artwork: Some(vec![1u8; NowPlayingInfo::LARGE_ARTWORK_BYTES]),
        title: "t".repeat(12 * 1024),
        ..track()
    };
    let fallback = info.outgoing(NowPlayingInfo::LARGE_ARTWORK_BYTES, Some(&compact));
    assert_eq!(fallback.artwork, Some(compact.clone()));
    assert!(ControlMessage::NowPlaying(Some(fallback)).payload().len() <= ControlProtocol::MAX_FRAME_BYTES);
    info.title = "t".repeat(60 * 1024);
    assert_eq!(info.outgoing(NowPlayingInfo::LARGE_ARTWORK_BYTES, Some(&compact)).artwork, None);
}

/// "A frame with the largest large artwork (random bytes, so escaped slashes) and long texts fits"
#[test]
fn large_artwork_fits() {
    // Deterministic pseudo-random bytes: base64 then holds about 1/64 "/".
    let mut state = 1u64;
    let artwork: Vec<u8> = (0..NowPlayingInfo::LARGE_ARTWORK_BYTES)
        .map(|_| {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (state >> 56) as u8
        })
        .collect();
    let info = NowPlayingInfo {
        artwork: Some(artwork),
        title: "Ż".repeat(512),
        artist: Some("a/b".repeat(300)),
        album: Some("c".repeat(1024)),
        app: Some("Google Chrome".into()),
        ..track()
    };
    let payload = ControlMessage::NowPlaying(Some(info.clone())).payload();
    assert!(payload.len() <= ControlProtocol::MAX_FRAME_BYTES - 4 * 1024, "{}", payload.len());
    assert_eq!(info.outgoing(NowPlayingInfo::LARGE_ARTWORK_BYTES, None).artwork, info.artwork);
}

/// "hello carries the phone's version and keeps v:1; a hello without it still decodes"
#[test]
fn hello_protocol_version() {
    let message = ControlMessage::Hello(hello(Some(ControlProtocol::VERSION), None));
    let payload = message.payload();
    let json: serde_json::Value = serde_json::from_slice(&payload).unwrap();
    assert_eq!(json["v"].as_i64(), Some(1));
    assert_eq!(json["hello"]["protocolVersion"].as_i64(), Some(6));
    assert_eq!(ControlMessage::decode(&payload), Ok(message));
    let old = br#"{"hello":{"phoneID":"P1","phoneName":"iPhone","receiverService":"iPhone"},"type":"hello","v":1}"#;
    let Ok(ControlMessage::Hello(decoded)) = ControlMessage::decode(old) else {
        panic!("not a hello");
    };
    assert_eq!(decoded.protocol_version, None);
    assert_eq!(NowPlayingInfo::artwork_limit(Some(&decoded)), NowPlayingInfo::MAX_ARTWORK_BYTES);
}

// MARK: - Routing

/// `SourceArbiterTests.status(id, name, streaming: false)`.
fn arbiter_status(id: &str, name: &str) -> SourceStatus {
    SourceStatus {
        source_id: id.into(),
        name: name.into(),
        source_tag: source_tag(id),
        driver_installed: true,
        output_is_ours: false,
        streaming_to_you: false,
        streaming_to: None,
        audio_playing: false,
        output_device_name: Some("Speakers".into()),
        volume: 1.0,
        muted: false,
        quality: StreamQuality::Opus192,
        ..Default::default()
    }
}

fn connected_arbiter(protocol_version: Option<i64>, muted: bool) -> SourceArbiter {
    let mut arbiter = SourceArbiter::new();
    arbiter.source_seen(ID_A, "Mac A");
    arbiter.control_connected(ID_A);
    let status = SourceStatus {
        protocol_version,
        muted,
        ..arbiter_status(ID_A, "Mac A")
    };
    let _ = arbiter.status_received(ID_A, status);
    let _ = arbiter.user_connect(ID_A);
    arbiter
}

/// "Remote commands go to the active Mac when it reported what plays"
#[test]
fn routes_to_active_mac() {
    let arbiter = connected_arbiter(Some(2), false);
    let mut router = MediaControlRouter::new();
    router.now_playing_received(ID_A, Some(track()));
    for command in MediaCommand::ALL {
        assert_eq!(
            router.route(command, arbiter.active()),
            MediaRoute::Mac {
                id: ID_A.into(),
                command
            }
        );
    }
}

/// "Nothing active: no route"
#[test]
fn no_active() {
    let mut router = MediaControlRouter::new();
    router.now_playing_received(ID_A, Some(track()));
    assert_eq!(
        router.route(MediaCommand::TogglePlayPause, None),
        MediaRoute::None
    );
    assert!(!router.can_control(None));
}

/// "Fallback to mute when nothing is known, the Mac is version 1, or it cannot control"
#[test]
fn local_fallback() {
    let muted = |muted: bool| MediaRoute::SetMuted {
        id: ID_A.into(),
        muted,
    };
    // Nothing reported yet.
    let arbiter = connected_arbiter(Some(2), true);
    let mut router = MediaControlRouter::new();
    assert_eq!(
        router.route(MediaCommand::Play, arbiter.active()),
        muted(false)
    );
    assert_eq!(
        router.route(MediaCommand::Pause, arbiter.active()),
        muted(true)
    );
    assert_eq!(
        router.route(MediaCommand::TogglePlayPause, arbiter.active()),
        muted(false)
    );
    assert_eq!(
        router.route(MediaCommand::NextTrack, arbiter.active()),
        MediaRoute::None
    );
    assert_eq!(
        router.route(MediaCommand::PreviousTrack, arbiter.active()),
        MediaRoute::None
    );
    // Mac says nothing plays.
    router.now_playing_received(ID_A, None);
    assert_eq!(
        router.route(MediaCommand::TogglePlayPause, arbiter.active()),
        muted(false)
    );
    // The Mac lacks the permission.
    router.now_playing_received(
        ID_A,
        Some(NowPlayingInfo {
            can_control: false,
            ..track()
        }),
    );
    assert_eq!(
        router.route(MediaCommand::Pause, arbiter.active()),
        muted(true)
    );
    // A version 1 Mac never gets `media` (it would close the connection).
    let old = connected_arbiter(None, false);
    router.now_playing_received(ID_A, Some(track()));
    assert_eq!(
        router.route(MediaCommand::TogglePlayPause, old.active()),
        muted(true)
    );
    assert!(!router.can_control(old.active()));
}

/// "A lost control connection forgets what the Mac reported"
#[test]
fn forget_on_disconnect() {
    let mut arbiter = connected_arbiter(Some(2), false);
    let mut router = MediaControlRouter::new();
    router.now_playing_received(ID_A, Some(track()));
    assert!(router.can_control(arbiter.active()));
    router.forget(ID_A);
    assert!(router.now_playing().is_empty());
    assert_eq!(
        router.route(MediaCommand::Pause, arbiter.active()),
        MediaRoute::SetMuted {
            id: ID_A.into(),
            muted: true
        }
    );
    // Connection down but still listed and active: commands cannot reach it.
    router.now_playing_received(ID_A, Some(track()));
    arbiter.control_disconnected(ID_A);
    assert!(!router.can_control(arbiter.active()));
}

// MARK: - Throttling

/// "First value and real changes go out at once; an unchanged one does not"
#[test]
fn throttle_sends_changes() {
    let mut throttle = NowPlayingThrottle::new(0.5, 2.0);
    assert_eq!(throttle.current(), None);
    assert_eq!(throttle.offer(None, 0.0), ThrottleDecision::Send(None));
    assert_eq!(throttle.offer(None, 1.0), ThrottleDecision::Unchanged);
    assert_eq!(
        throttle.offer(Some(track()), 2.0),
        ThrottleDecision::Send(Some(track()))
    );
    assert_eq!(
        throttle.offer(Some(track()), 3.0),
        ThrottleDecision::Unchanged
    );
    let paused = NowPlayingInfo {
        is_playing: false,
        ..track()
    };
    assert_eq!(
        throttle.offer(Some(paused.clone()), 4.0),
        ThrottleDecision::Send(Some(paused.clone()))
    );
    assert_eq!(throttle.current(), Some(Some(paused)));
}

/// "A burst collapses into its last value, sent when the interval is over"
#[test]
fn throttle_burst() {
    let mut throttle = NowPlayingThrottle::new(0.5, 2.0);
    assert_eq!(
        throttle.offer(Some(track()), 10.0),
        ThrottleDecision::Send(Some(track()))
    );
    let next = NowPlayingInfo {
        title: "Next".into(),
        ..track()
    };
    let third = NowPlayingInfo {
        title: "Third".into(),
        ..track()
    };
    assert_eq!(
        throttle.offer(Some(next), 10.1),
        ThrottleDecision::Deferred { until: 10.5 }
    );
    assert_eq!(
        throttle.offer(Some(third.clone()), 10.2),
        ThrottleDecision::Deferred { until: 10.5 }
    );
    assert_eq!(throttle.current(), Some(Some(third.clone())));
    assert_eq!(throttle.due(10.3), None);
    assert_eq!(throttle.due(10.5), Some(Some(third.clone())));
    assert_eq!(throttle.due(11.0), None);
    // Back to the value already sent before the deferred one is due: nothing pending.
    assert_eq!(
        throttle.offer(Some(track()), 11.1),
        ThrottleDecision::Send(Some(track()))
    );
    assert_eq!(
        throttle.offer(Some(third), 11.2),
        ThrottleDecision::Deferred { until: 11.6 }
    );
    assert_eq!(
        throttle.offer(Some(track()), 11.3),
        ThrottleDecision::Unchanged
    );
    assert_eq!(throttle.due(12.0), None);
}

/// "The position advancing while playing is not a change; a seek is"
#[test]
fn throttle_position() {
    let mut throttle = NowPlayingThrottle::new(0.5, 2.0);
    assert_eq!(
        throttle.offer(Some(track()), 100.0),
        ThrottleDecision::Send(Some(track()))
    ); // elapsed 12
    let mut later = NowPlayingInfo {
        elapsed: Some(22.0),
        ..track()
    };
    assert_eq!(
        throttle.offer(Some(later.clone()), 110.0),
        ThrottleDecision::Unchanged
    );
    later.elapsed = Some(60.0);
    assert_eq!(
        throttle.offer(Some(later.clone()), 111.0),
        ThrottleDecision::Send(Some(later.clone()))
    );
    // Paused: the position must stay put.
    let mut paused = NowPlayingInfo {
        is_playing: false,
        ..later
    };
    assert_eq!(
        throttle.offer(Some(paused.clone()), 112.0),
        ThrottleDecision::Send(Some(paused.clone()))
    );
    paused.elapsed = Some(61.0);
    assert_eq!(
        throttle.offer(Some(paused.clone()), 120.0),
        ThrottleDecision::Unchanged
    );
    paused.elapsed = Some(64.0);
    assert_eq!(
        throttle.offer(Some(paused.clone()), 121.0),
        ThrottleDecision::Send(Some(paused))
    );
}

// MARK: - mediaremote-adapter stream

/// "Full and diff payloads merge; null removes a key; no title = nothing playing"
#[test]
fn adapter_stream() {
    let mut stream = MediaRemoteAdapterStream::new();
    assert_eq!(
        stream.consume(br#"{"type":"data","diff":false,"payload":{}}"#),
        Ok(None)
    );
    let full = concat!(
        r#"{"type":"data","diff":false,"payload":{"artist":"GLOBUZZ","title":"Episode 4","#,
        r#""elapsedTime":124.5,"bundleIdentifier":"com.google.Chrome","playing":true,"#,
        r#""duration":1343.4,"playbackRate":1,"album":"","timestamp":"2026-11-01T10:02:12Z","#,
        r#""artworkData":"/9j/AA==","artworkMimeType":"image/jpeg"}}"#
    );
    let snapshot = stream.consume(full.as_bytes()).unwrap().unwrap();
    assert_eq!(snapshot.title.as_deref(), Some("Episode 4"));
    assert_eq!(snapshot.artist.as_deref(), Some("GLOBUZZ"));
    assert_eq!(snapshot.album, None); // empty string = none
    assert_eq!(
        snapshot.bundle_identifier.as_deref(),
        Some("com.google.Chrome")
    );
    assert!(snapshot.is_playing);
    assert_eq!(snapshot.duration, Some(1343.4));
    assert_eq!(snapshot.artwork_base64.as_deref(), Some("/9j/AA=="));
    let stamp = snapshot.timestamp.unwrap();
    assert_eq!(snapshot.elapsed(stamp + 10.0), Some(134.5));

    let pause = r#"{"type":"data","diff":true,"payload":{"playing":false,"artworkData":null}}"#;
    let paused = stream.consume(pause.as_bytes()).unwrap().unwrap();
    assert!(!paused.is_playing);
    assert_eq!(paused.title.as_deref(), Some("Episode 4"));
    assert_eq!(paused.artwork_base64, None);
    assert_eq!(paused.elapsed(stamp + 10.0), Some(124.5)); // not extrapolated

    let gone = r#"{"type":"data","diff":true,"payload":{"title":null}}"#;
    assert_eq!(stream.consume(gone.as_bytes()), Ok(None));
    assert_eq!(
        stream
            .consume(full.as_bytes())
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Episode 4")
    );
    assert_eq!(
        stream.consume(br#"{"type":"data","diff":false,"payload":{}}"#),
        Ok(None)
    );
}

/// "Lines that are not adapter data messages throw and leave the state alone"
#[test]
fn adapter_garbage() {
    let mut stream = MediaRemoteAdapterStream::new();
    let _ = stream.consume(br#"{"type":"data","diff":false,"payload":{"title":"A","playing":1}}"#);
    for text in [
        "not json",
        r#"{"type":"error"}"#,
        r#"{"type":"data","payload":{}}"#,
    ] {
        assert_eq!(
            stream.consume(text.as_bytes()),
            Err(ControlProtocolError::Malformed),
            "{text}"
        );
    }
    assert_eq!(stream.snapshot().unwrap().title.as_deref(), Some("A"));
    assert!(stream.snapshot().unwrap().is_playing); // numeric playing flag
}

// MARK: - Additional

#[test]
fn iso8601_timestamps() {
    assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0.0));
    assert_eq!(parse_iso8601("2026-11-01T10:02:12Z"), Some(1_793_527_332.0));
    assert_eq!(
        parse_iso8601("2026-11-01T11:02:12+01:00"),
        Some(1_793_527_332.0)
    );
    assert_eq!(
        parse_iso8601("2026-11-01T10:02:12.250Z"),
        Some(1_793_527_332.25)
    );
    assert_eq!(parse_iso8601("2024-02-29T00:00:00Z"), Some(1_709_164_800.0));
    for bad in [
        "",
        "2026-11-01",
        "2026-13-01T00:00:00Z",
        "2025-02-29T00:00:00Z",
        "2026-11-01T10:02:12",
        "2026-11-01T10:02:12Zx",
    ] {
        assert_eq!(parse_iso8601(bad), None, "{bad}");
    }
}

#[test]
fn adapter_rejects_non_object_lines() {
    let mut stream = MediaRemoteAdapterStream::new();
    assert_eq!(
        stream.consume(br#"["data",false,{}]"#),
        Err(ControlProtocolError::Malformed)
    );
    assert_eq!(
        stream.consume(br#"{"type":"data","diff":false,"payload":[]}"#),
        Err(ControlProtocolError::Malformed)
    );
}

#[test]
fn artwork_base64_is_strict() {
    let base = r#"{"v":2,"type":"nowPlaying","nowPlaying":{"canControl":true,"isPlaying":true,"title":"t","artwork":"#;
    let decode = |artwork: &str| ControlMessage::decode(format!("{base}{artwork}}}}}").as_bytes());
    let ControlMessage::NowPlaying(Some(info)) = decode(r#""AQID""#).unwrap() else {
        panic!()
    };
    assert_eq!(info.artwork, Some(vec![1, 2, 3]));
    let ControlMessage::NowPlaying(Some(info)) = decode(r#""AQ==""#).unwrap() else {
        panic!()
    };
    assert_eq!(info.artwork, Some(vec![1]));
    for bad in [r#""AQ""#, r#""AQ=""#, r#""A Q==""#, r#""AQ==AQ==""#, "1"] {
        assert_eq!(decode(bad), Err(ControlProtocolError::Malformed), "{bad}");
    }
}
