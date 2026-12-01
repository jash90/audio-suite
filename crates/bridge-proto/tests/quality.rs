//! Port of the quality / profile / data-rate parts of the Swift
//! `InternetModeTests.swift` (`ProfileFollower`, `StreamProfile.decide`,
//! `WANProfileTests`).

use bridge_core::{
    AudioCodec, AudioDatagram, AudioFormat, AudioPacket, AudioPacketError, AudioPacketFlags, DatagramEntry,
    JitterBuffer, JitterBufferConfig, JitterBufferOutput, JitterLatencyMode, RedundancyPacker, StreamProfile,
};
use bridge_proto::quality::{
    decide_profile, DataUsageMeter, InternetQuality, ProfileFollower, StreamDataRate, StreamEncoding, StreamPath,
    StreamProfileExt, StreamQuality,
};
use bridge_proto::trust::NetworkAddressKind;

const ALL_PROFILES: [StreamProfile; 2] = [StreamProfile::Lan, StreamProfile::Wan];

/// Swift: "The receiver follows the profile of the newest datagram only".
#[test]
fn profile_follower() {
    let mut follower = ProfileFollower::new();
    assert_eq!(follower.observe(StreamProfile::Lan, 10), None);
    assert_eq!(follower.observe(StreamProfile::Wan, 14), Some(StreamProfile::Wan));
    assert_eq!(follower.observe(StreamProfile::Lan, 12), None); // straggler of the old path
    assert_eq!(follower.observe(StreamProfile::Wan, 18), None);
    assert_eq!(follower.observe(StreamProfile::Lan, 19), Some(StreamProfile::Lan));
    follower.reset();
    assert_eq!(follower.observe(StreamProfile::Wan, 3), Some(StreamProfile::Wan)); // new stream: sequences restart
}

/// Swift: "The sender picks WAN for tailnet/public paths, host names and expensive phones".
#[test]
fn profile_decision() {
    use NetworkAddressKind::*;
    assert_eq!(decide_profile(Some(Lan), false, false), StreamProfile::Lan);
    assert_eq!(decide_profile(Some(Tailnet), false, false), StreamProfile::Wan);
    assert_eq!(decide_profile(Some(Other), false, false), StreamProfile::Wan);
    assert_eq!(decide_profile(Some(Lan), false, true), StreamProfile::Wan);
    assert_eq!(decide_profile(None, true, false), StreamProfile::Wan);
    assert_eq!(decide_profile(None, false, false), StreamProfile::Lan);
    // A resolved LAN address beats the host-name guess.
    assert_eq!(decide_profile(Some(Lan), true, false), StreamProfile::Lan);
}

/// Swift: "PCM is never encoded on WAN: the Internet quality applies whatever the LAN pick".
#[test]
fn pcm_refused() {
    for lan in StreamQuality::ALL {
        for internet in InternetQuality::ALL {
            let encoding = StreamProfile::Wan.encoding(lan, internet);
            assert_eq!(encoding.quality.codec(), AudioCodec::Opus);
            assert_eq!(encoding.quality, internet.quality());
        }
        assert_eq!(StreamProfile::Lan.effective_quality(lan, InternetQuality::Floor), lan);
    }
    assert_eq!(StreamProfile::Lan.quality_note(StreamQuality::Pcm, InternetQuality::Standard), None);
    assert!(StreamProfile::Wan
        .quality_note(StreamQuality::Pcm, InternetQuality::High)
        .is_some_and(|note| note.contains("High")));
}

/// Swift: "Every datagram stays ≤ 1200 B at every profile × quality × frame duration, PCM frames included".
#[test]
fn datagram_budget() {
    let mut encodings: Vec<StreamEncoding> = StreamQuality::ALL.into_iter().map(StreamEncoding::lan).collect();
    encodings.extend(InternetQuality::ALL.into_iter().map(StreamEncoding::wan));
    // Full-rate copies of 20 ms frames, the largest Opus layout possible.
    encodings.push(StreamEncoding::new(StreamQuality::Opus192, 4, None));
    for profile in ALL_PROFILES {
        for encoding in &encodings {
            let estimate = StreamDataRate::estimate(encoding, profile, StreamPath::TailscaleRelay);
            assert!(
                estimate.largest_datagram <= AudioFormat::MAX_DATAGRAM_BYTES,
                "{profile:?} {}: {} B",
                encoding.display_name(),
                estimate.largest_datagram
            );
        }
    }
}

/// Swift: "WAN layout: one 20 ms frame per datagram + low-rate copies of the previous two; wire round trip".
#[test]
fn wan_layout() {
    let mut packer = RedundancyPacker::default();
    packer.profile = StreamProfile::Wan;
    let mut datagrams = Vec::new();
    for group in 0..10u8 {
        let sequence = group as u32 * 4;
        let mut packet = AudioPacket::new(AudioCodec::Opus, sequence, sequence as u64 * 240, vec![group; 240]);
        if group == 0 {
            packet = packet.with_flags(AudioPacketFlags::DISCONTINUITY);
        }
        packet.frame_slots = 4;
        packet.copy_payload = Some(vec![100 + group; 60]);
        let out = packer.pack(packet);
        assert_eq!(out.len(), 1);
        datagrams.extend(out.iter().map(|d| AudioDatagram::decode(d).unwrap()));
    }
    let first = &datagrams[0];
    assert!(first.profile == StreamProfile::Wan && first.primary_count == 1);
    assert_eq!(first.flags, AudioPacketFlags::DISCONTINUITY);
    assert_eq!(first.packets().iter().map(|p| p.sequence).collect::<Vec<_>>(), [0]);
    let steady = &datagrams[9];
    assert_eq!(steady.entries.iter().map(|e| e.offset).collect::<Vec<_>>(), [0, 4, 8]);
    assert_eq!(steady.entries.iter().map(|e| e.frame_slots).collect::<Vec<_>>(), [4, 4, 4]);
    assert_eq!(steady.entries.iter().map(|e| e.low_rate).collect::<Vec<_>>(), [false, true, true]);
    let packets = steady.packets();
    assert_eq!(packets.iter().map(|p| p.sequence).collect::<Vec<_>>(), [36, 32, 28]);
    assert_eq!(packets.iter().map(|p| p.sample_time).collect::<Vec<_>>(), [8640, 7680, 6720]);
    assert_eq!(packets.iter().map(|p| p.is_redundant).collect::<Vec<_>>(), [false, true, true]);
    assert_eq!(packets.iter().map(|p| p.is_low_rate_copy).collect::<Vec<_>>(), [false, true, true]);
    assert_eq!(packets[0].payload, vec![9; 240]);
    assert_eq!(packets[1].payload, vec![108; 60]);
    assert_eq!(packets[2].payload, vec![107; 60]);
    assert_eq!(steady.encoded().len(), 24 + 3 + 240 + 2 * (3 + 60));
}

/// Swift: "Wire v6: frame duration and low-rate bits; reserved bits and 40 ms
/// frames rejected; v4 and the mic's v5 refused". The last Swift line (a
/// playback datagram is not a mic datagram) lives in `tests/mic_stream.rs`.
#[test]
fn wire_version_six() {
    let datagram = AudioDatagram {
        codec: AudioCodec::Opus,
        flags: AudioPacketFlags::NONE,
        sequence: 100,
        sample_time: 24_000,
        source: 7,
        primary_count: 1,
        profile: StreamProfile::Wan,
        entries: vec![
            DatagramEntry { offset: 0, payload: vec![0; 160], frame_slots: 4, low_rate: false },
            DatagramEntry { offset: 2, payload: vec![0; 30], frame_slots: 2, low_rate: true },
            DatagramEntry::new(5, vec![0; 40]),
        ],
    };
    let mut bytes = datagram.encoded();
    assert_eq!(bytes[4], 6);
    assert_eq!(AudioDatagram::decode(&bytes).unwrap(), datagram);
    assert!(bytes[25] == 0x40 && bytes[26] == 160); // slots code 2 → bits 13–14
    let mut reserved = bytes.clone();
    reserved[25] |= 0x08;
    assert_eq!(AudioDatagram::decode(&reserved), Err(AudioPacketError::MalformedEntries));
    let mut forty_ms = bytes.clone();
    forty_ms[25] |= 0x60;
    assert_eq!(AudioDatagram::decode(&forty_ms), Err(AudioPacketError::MalformedEntries));
    bytes[4] = 4;
    assert_eq!(AudioDatagram::decode(&bytes), Err(AudioPacketError::UnsupportedVersion(4)));
    bytes[4] = 5;
    assert_eq!(AudioDatagram::decode(&bytes), Err(AudioPacketError::UnsupportedVersion(5)));
}

/// Swift: "A profile switch keeps sequences continuous across 5 ms and 20 ms frames".
#[test]
fn profile_switch_flushes() {
    let mut packer = RedundancyPacker::default();
    let mut sequences = Vec::new();
    let mut record = |out: Vec<Vec<u8>>| {
        for data in out {
            let datagram = AudioDatagram::decode(&data).unwrap();
            sequences.extend(datagram.packets().iter().filter(|p| !p.is_redundant).map(|p| p.sequence));
        }
    };
    for frame in 0..4 {
        record(packer.pack(AudioPacket::new(AudioCodec::Opus, frame, 0, vec![0; 120])));
    }
    record(packer.set_profile(StreamProfile::Wan));
    assert_eq!(packer.pending_count(), 0);
    for group in 0..3 {
        let mut packet = AudioPacket::new(AudioCodec::Opus, 4 + 4 * group, 0, vec![0; 240]);
        packet.frame_slots = 4;
        packet.copy_payload = Some(vec![0; 60]);
        record(packer.pack(packet));
    }
    // The remainder of a group cut short, then LAN again, then PCM.
    record(packer.pack(AudioPacket::new(AudioCodec::Opus, 16, 0, vec![0; 60])));
    record(packer.set_profile(StreamProfile::Lan));
    record(packer.pack(AudioPacket::new(AudioCodec::Opus, 17, 0, vec![0; 120])));
    record(packer.pack(AudioPacket::new(AudioCodec::Pcm16, 18, 0, vec![0; 960])));
    assert_eq!(sequences, [0, 1, 2, 3, 4, 8, 12, 16, 17, 18]);
}

/// Swift: "Data rate per profile (wire bytes incl. IP/UDP/WireGuard headers)".
#[test]
fn data_rate() {
    let rate = |encoding: StreamEncoding, profile, path| StreamDataRate::estimate(&encoding, profile, path);
    use StreamProfile::{Lan, Wan};
    let pcm_lan = rate(StreamEncoding::lan(StreamQuality::Pcm), Lan, StreamPath::Local);
    let opus192_lan = rate(StreamEncoding::lan(StreamQuality::Opus192), Lan, StreamPath::Local);
    let opus128_lan = rate(StreamEncoding::lan(StreamQuality::Opus128), Lan, StreamPath::Local);
    let opus96_lan = rate(StreamEncoding::lan(StreamQuality::Opus96), Lan, StreamPath::Local);
    let opus192_tailscale = rate(StreamEncoding::lan(StreamQuality::Opus192), Lan, StreamPath::TailscaleDirect);
    let wan = rate(StreamEncoding::wan(InternetQuality::Standard), Wan, StreamPath::TailscaleDirect);
    let wan_relay = rate(StreamEncoding::wan(InternetQuality::Standard), Wan, StreamPath::TailscaleRelay);
    let high = rate(StreamEncoding::wan(InternetQuality::High), Wan, StreamPath::TailscaleDirect);
    for estimate in [&pcm_lan, &opus192_lan, &opus128_lan, &opus96_lan, &opus192_tailscale, &wan, &wan_relay, &high] {
        assert!(estimate.largest_datagram <= AudioFormat::MAX_DATAGRAM_BYTES);
    }
    assert_eq!(wan.datagrams_per_second, 50.0);
    assert!(wan.megabytes_per_hour() <= 90.0);
    assert!(high.megabytes_per_hour() <= 102.0);
    assert!(pcm_lan.megabytes_per_hour() > 1400.0);
    // The study's LAN numbers: Opus 192 480 MB/h, Opus 96 264 MB/h.
    assert!((opus192_lan.megabytes_per_hour() - 480.0).abs() < 2.0);
    assert!((opus96_lan.megabytes_per_hour() - 264.0).abs() < 2.0);
    // WAN Standard is less than a fifth of LAN Opus 192 over the same tunnel.
    assert!(wan.megabytes_per_hour() < opus192_tailscale.megabytes_per_hour() / 5.0);
}

/// Swift: "Data usage meter: session total and rolling MB/h".
#[test]
fn usage_meter() {
    let mut meter = DataUsageMeter::new(10);
    for _ in 0..20 {
        meter.record(50, 51_000, StreamPath::TailscaleDirect);
    }
    assert_eq!(meter.total_bytes(), 20 * (51_000 + 50 * 88));
    assert_eq!(meter.megabytes_per_hour(), 199.4);
    meter.reset();
    assert!(meter.total_bytes() == 0 && meter.megabytes_per_hour() == 0.0);
}

/// Swift: "Retune swaps the WAN floor in place: no reset, no dropped audio either way".
#[test]
fn retune_in_place() {
    let buffer = JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced));
    let mut sequence: u32 = 0;
    let mut time = 0.0;
    let mut feed = |count: usize, time: &mut f64| {
        for _ in 0..count {
            buffer.insert(&AudioPacket::new(AudioCodec::Opus, sequence, sequence as u64 * 240, vec![0; 80]), *time);
            sequence = sequence.wrapping_add(1);
            *time += AudioFormat::FRAME_DURATION;
        }
    };
    feed(20, &mut time);
    for _ in 0..10 {
        let _ = buffer.pop();
    }
    let before = buffer.stats();
    buffer.retune(StreamProfile::Wan.jitter_config(JitterLatencyMode::Balanced));
    let after = buffer.stats();
    assert_eq!(after.target_frames, AudioFormat::frames(140.0));
    assert_eq!(after.depth_frames, before.depth_frames);
    assert_eq!(buffer.config().loss_horizon_frames, Some(14));
    // Fill deep (as a WAN stall would), then back to LAN: nothing is dropped
    // at once, the target clamps to the LAN ceiling.
    feed(100, &mut time);
    buffer.retune(StreamProfile::Lan.jitter_config(JitterLatencyMode::Balanced));
    feed(1, &mut time);
    let after = buffer.stats();
    assert_eq!(after.overflow_dropped, 0);
    assert!(after.target_frames <= AudioFormat::frames(300.0));
    assert_eq!(after.rebuffers, 0);
    assert!(matches!(buffer.pop(), JitterBufferOutput::Packet(_)), "playout must continue across the retune");
}
