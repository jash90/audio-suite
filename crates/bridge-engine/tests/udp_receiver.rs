//! Loopback tests of the UDP receiver with a fake sender socket.

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use audio_io::SystemClock;
use bridge_core::{AudioCodec, AudioDatagram, AudioPacket, JitterBuffer, StreamProfile};
use bridge_engine::voice_socket::expected_voice_marking;
use bridge_engine::{UdpReceiver, UdpReceiverConfig};
use bridge_proto::arbiter::SourceGateMode;
use bridge_proto::keepalive::{KeepaliveFlags, ReceiverKeepalive};

const TAG: u32 = 0x1234_5678;

fn datagram(sequence: u32, profile: StreamProfile, tag: u32) -> Vec<u8> {
    let packet = AudioPacket::new(AudioCodec::Opus, sequence, u64::from(sequence) * 240, vec![0xA5; 120]);
    let mut datagram = AudioDatagram::with_primary(&packet, &[], tag);
    datagram.profile = profile;
    datagram.encoded()
}

fn config() -> UdpReceiverConfig {
    UdpReceiverConfig { preferred_port: 0, ..Default::default() }
}

fn start(config: UdpReceiverConfig) -> (UdpReceiver, Arc<JitterBuffer>) {
    let buffer = Arc::new(JitterBuffer::default());
    let receiver = UdpReceiver::start(Arc::clone(&buffer), Arc::new(SystemClock::new()), config).unwrap();
    (receiver, buffer)
}

/// Sends `count` datagrams 5 ms apart, then collects keepalives for `listen`.
fn stream_and_collect_keepalives(
    sender: &UdpSocket,
    target: SocketAddr,
    first: u32,
    count: u32,
    profile: StreamProfile,
    listen: Duration,
) -> Vec<(Instant, KeepaliveFlags)> {
    sender.set_read_timeout(Some(Duration::from_millis(5))).unwrap();
    let mut keepalives = Vec::new();
    let mut buffer = [0u8; 64];
    let mut collect = |keepalives: &mut Vec<(Instant, KeepaliveFlags)>| {
        while let Ok((length, _)) = sender.recv_from(&mut buffer) {
            if let Some(flags) = ReceiverKeepalive::decode(&buffer[..length]) {
                keepalives.push((Instant::now(), flags));
            }
        }
    };
    for sequence in first..first + count {
        sender.send_to(&datagram(sequence, profile, TAG), target).unwrap();
        collect(&mut keepalives);
    }
    let deadline = Instant::now() + listen;
    while Instant::now() < deadline {
        collect(&mut keepalives);
    }
    keepalives
}

fn wait_for(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn round_trip(sender: UdpSocket, target: SocketAddr) {
    let (receiver, buffer) = start(UdpReceiverConfig { expensive_path: true, ..config() });
    let target = SocketAddr::new(target.ip(), receiver.port());
    let mut keepalives =
        stream_and_collect_keepalives(&sender, target, 100, 40, StreamProfile::Lan, Duration::from_millis(200));
    // A loaded runner can starve the keepalive thread for part of the window
    // above, so keep listening (up to 3 s) until the expected count arrives
    // rather than asserting on wall-clock cadence.
    let give_up = Instant::now() + Duration::from_secs(3);
    while keepalives.len() < 5 && Instant::now() < give_up {
        keepalives.extend(stream_and_collect_keepalives(
            &sender,
            target,
            0,
            0,
            StreamProfile::Lan,
            Duration::from_millis(100),
        ));
    }
    wait_for(|| buffer.stats().received == 40);
    assert_eq!(receiver.counters().datagrams, 40);
    assert_eq!(receiver.current_sender(), Some(sender.local_addr().unwrap()));
    // Nominal 20 ms cadence: five keepalives is about 0.1 s of a healthy runner.
    assert!(keepalives.len() >= 5, "only {} keepalives", keepalives.len());
    assert!(keepalives.iter().all(|(_, flags)| flags.contains(KeepaliveFlags::EXPENSIVE_PATH)));
    // The keepalive thread may have sent one more after listening ended.
    assert!(receiver.counters().keepalives_sent as usize >= keepalives.len());
    receiver.stop();
}

#[test]
fn ipv4_datagrams_reach_the_jitter_buffer_and_keepalives_come_back() {
    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    round_trip(sender, SocketAddr::from((Ipv4Addr::LOCALHOST, 0)));
}

#[test]
fn ipv6_datagrams_reach_the_jitter_buffer_and_keepalives_come_back() {
    let Ok(sender) = UdpSocket::bind((Ipv6Addr::LOCALHOST, 0)) else {
        eprintln!("no IPv6 loopback on this host; skipped");
        return;
    };
    round_trip(sender, SocketAddr::from((Ipv6Addr::LOCALHOST, 0)));
}

#[test]
fn keepalives_stop_when_the_stream_stops() {
    let (receiver, _buffer) = start(config());
    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, receiver.port()));
    stream_and_collect_keepalives(&sender, target, 0, 5, StreamProfile::Lan, Duration::from_millis(1200));
    // More than the 1 s activity window after the last packet: silence.
    let late = stream_and_collect_keepalives(&sender, target, 0, 0, StreamProfile::Lan, Duration::from_millis(300));
    assert!(late.is_empty(), "{} keepalives after the stream stopped", late.len());
}

#[test]
fn wan_profile_is_followed_and_slows_keepalives_to_200_ms() {
    let (receiver, _buffer) = start(config());
    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, receiver.port()));
    // Streams for ~0.6 s so the keepalive thread picks up the new interval.
    let keepalives =
        stream_and_collect_keepalives(&sender, target, 0, 120, StreamProfile::Wan, Duration::from_millis(400));
    assert_eq!(receiver.profile(), StreamProfile::Wan);
    let tail: Vec<Instant> = keepalives.iter().skip(2).map(|(at, _)| *at).collect();
    assert!(tail.len() >= 2, "only {} keepalives", keepalives.len());
    for pair in tail.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(gap >= Duration::from_millis(150), "keepalive gap {gap:?}");
    }
}

#[test]
fn mic_datagrams_keepalives_and_garbage_are_not_buffered() {
    let (receiver, buffer) = start(config());
    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, receiver.port()));
    let mut mic = datagram(1, StreamProfile::Lan, TAG);
    mic[4] = 5;
    sender.send_to(&mic, target).unwrap();
    sender.send_to(&ReceiverKeepalive::encode(KeepaliveFlags::NONE), target).unwrap();
    sender.send_to(b"hello", target).unwrap();
    // PCM16 with a payload that is not 960 bytes.
    let pcm = AudioPacket::new(AudioCodec::Pcm16, 2, 480, vec![0; 100]);
    sender.send_to(&AudioDatagram::with_primary(&pcm, &[], TAG).encoded(), target).unwrap();
    wait_for(|| {
        let c = receiver.counters();
        c.ignored == 2 && c.malformed == 2
    });
    assert_eq!(buffer.stats().received, 0);
    assert_eq!(receiver.counters().datagrams, 0);
}

#[test]
fn a_locked_gate_drops_other_sources() {
    let adopted = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = Arc::clone(&adopted);
    let (receiver, buffer) = start(UdpReceiverConfig {
        gate_mode: SourceGateMode::AdoptAny { excluding: BTreeSet::from([7]) },
        on_source_adopted: Some(Box::new(move |tag| seen.lock().unwrap().push(tag))),
        ..config()
    });
    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, receiver.port()));
    sender.send_to(&datagram(1, StreamProfile::Lan, 7), target).unwrap();
    sender.send_to(&datagram(1, StreamProfile::Lan, TAG), target).unwrap();
    sender.send_to(&datagram(2, StreamProfile::Lan, 9), target).unwrap();
    wait_for(|| receiver.counters().foreign == 2);
    assert_eq!(buffer.stats().received, 1);
    assert_eq!(*adopted.lock().unwrap(), [TAG]);
    receiver.set_gate_mode(SourceGateMode::Locked(9));
    sender.send_to(&datagram(3, StreamProfile::Lan, 9), target).unwrap();
    wait_for(|| receiver.counters().datagrams == 2);
}

#[test]
fn a_taken_preferred_port_falls_back_to_an_ephemeral_one() {
    let blocker = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let taken = blocker.local_addr().unwrap().port();
    let (receiver, buffer) = start(UdpReceiverConfig { preferred_port: taken, ..config() });
    assert_ne!(receiver.port(), taken);
    assert!(receiver.local_addresses().iter().all(|a| a.port() == receiver.port()));
    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    sender.send_to(&datagram(1, StreamProfile::Lan, TAG), (Ipv4Addr::LOCALHOST, receiver.port())).unwrap();
    wait_for(|| buffer.stats().received == 1);
}

#[test]
fn replies_go_back_on_the_flow_of_the_source_tag() {
    let (receiver, buffer) = start(UdpReceiverConfig { keepalives: false, ..config() });
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, receiver.port()));
    let first = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let second = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    // Nothing streams yet: no flow to reply on.
    assert!(!receiver.send_to_source(&[b"mic".to_vec()], TAG));

    first.send_to(&datagram(1, StreamProfile::Lan, TAG), target).unwrap();
    wait_for(|| buffer.stats().received == 1);
    receiver.set_gate_mode(SourceGateMode::Locked(9));
    second.send_to(&datagram(1, StreamProfile::Lan, 9), target).unwrap();
    wait_for(|| buffer.stats().received == 2);

    let received = |socket: &UdpSocket| {
        socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut bytes = [0u8; 64];
        let (length, from) = socket.recv_from(&mut bytes).unwrap();
        assert_eq!(from.port(), receiver.port());
        bytes[..length].to_vec()
    };
    assert!(receiver.send_to_source(&[b"to-first".to_vec()], TAG));
    assert!(receiver.send_to_source(&[b"to-second-a".to_vec(), b"to-second-b".to_vec()], 9));
    // The mic leaves with the voice service class of the receive socket.
    assert_eq!(receiver.reply_voice_marking(TAG), Some(expected_voice_marking()));
    assert_eq!(receiver.reply_voice_marking(77), None);
    assert_eq!(received(&first), b"to-first");
    assert_eq!(received(&second), b"to-second-a");
    assert_eq!(received(&second), b"to-second-b");
    // A tag no flow carries: dropped.
    assert!(!receiver.send_to_source(&[b"lost".to_vec()], 77));
    first.set_read_timeout(Some(Duration::from_millis(100))).unwrap();
    let mut bytes = [0u8; 64];
    assert!(first.recv_from(&mut bytes).is_err(), "nothing else reaches the first flow");
}

#[test]
fn a_dead_socket_is_reported_and_rebound_on_the_same_port() {
    let (mut receiver, buffer) = start(UdpReceiverConfig { keepalives: false, ..config() });
    let port = receiver.port();
    let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let target = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    sender.send_to(&datagram(1, StreamProfile::Lan, TAG), target).unwrap();
    wait_for(|| buffer.stats().received == 1);
    receiver.set_gate_mode(SourceGateMode::Locked(TAG));
    assert!(!receiver.receive_failed());

    // Every receive fails, as on a socket iOS reclaimed: reported, and
    // nothing more is received.
    receiver.inject_receive_failure();
    wait_for(|| receiver.receive_failed());
    sender.send_to(&datagram(2, StreamProfile::Lan, TAG), target).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(buffer.stats().received, 1);

    // The rebind takes the same port and keeps the gate and the counters.
    receiver.rebind().unwrap();
    assert_eq!(receiver.port(), port);
    // The new sockets carry the voice service class too.
    assert!(receiver.voice_markings().iter().all(|m| *m == expected_voice_marking()));
    assert!(!receiver.receive_failed());
    sender.send_to(&datagram(3, StreamProfile::Lan, TAG), target).unwrap();
    sender.send_to(&datagram(4, StreamProfile::Lan, 9), target).unwrap();
    wait_for(|| buffer.stats().received == 2);
    wait_for(|| receiver.counters().foreign == 1);
    // The mic still goes back on the sender's flow.
    assert!(receiver.send_to_source(&[b"mic".to_vec()], TAG));
    sender.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    let mut bytes = [0u8; 64];
    let (length, from) = sender.recv_from(&mut bytes).unwrap();
    assert_eq!((&bytes[..length], from.port()), (&b"mic"[..], port));
    assert_eq!(receiver.reply_voice_marking(TAG), Some(expected_voice_marking()));
}

#[test]
fn both_receive_sockets_carry_the_voice_service_class() {
    // The Swift listener's `.interactiveVoice`: DSCP EF, and on Apple
    // platforms SO_NET_SERVICE_TYPE = NET_SERVICE_TYPE_VO.
    let (receiver, _) = start(UdpReceiverConfig { ipv6: true, ..config() });
    let markings = receiver.voice_markings();
    assert!(!markings.is_empty());
    assert_eq!(markings.len(), receiver.local_addresses().len());
    for marking in markings {
        assert_eq!(marking, expected_voice_marking());
    }
}
