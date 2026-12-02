//! The Rust sender against the M2 receiver on loopback.
//!
//! Timing-independent by construction: the sender core runs on a manual
//! clock (virtual 5 ms frames), the datagrams cross a real UDP socket, and
//! the test waits on the receiver's counters (condition plus a generous
//! deadline), never on wall-clock rates. The service test (control plane)
//! runs on the system clock but asserts only on states reached, not on how
//! fast.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use audio_io::{Clock, SystemClock};
use bridge_core::{spsc_ring, AudioCodec, AudioDatagram, AudioPacket, JitterBuffer, JitterBufferConfig, JitterLatencyMode};
use bridge_engine::sender_control::{LocalCommand, SenderIdentity};
use bridge_engine::sender_core::{RingSource, SenderCore, SenderSettings, ToneSource};
use bridge_engine::sender_frames::SenderFramer;
use bridge_engine::sender_service::{SenderService, SenderServiceConfig};
use bridge_engine::udp_sender::UdpSender;
use bridge_engine::{
    receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget, UdpReceiver, UdpReceiverConfig,
};
use bridge_proto::control::ControlMessage;
use bridge_proto::keepalive::{KeepaliveFlags, ReceiverKeepalive};
use bridge_proto::quality::{StreamEncoding, StreamQuality};
use discovery::{BrowseEvent, ServiceInstance};

const DEADLINE: Duration = Duration::from_secs(30);

/// Waits until `condition` holds or the deadline passes.
fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn start_receiver() -> (Arc<JitterBuffer>, UdpReceiver) {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced)));
    let receiver = UdpReceiver::start(
        Arc::clone(&buffer),
        clock,
        UdpReceiverConfig { preferred_port: 0, ipv6: false, ..Default::default() },
    )
    .unwrap();
    (buffer, receiver)
}

/// A manual clock for the UDP sender's liveness bookkeeping.
struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> f64 {
        0.0
    }
}

#[test]
fn tone_stream_reaches_the_m2_receiver_complete_and_keepalives_return() {
    let (buffer, receiver) = start_receiver();
    let udp = UdpSender::start(Arc::new(FixedClock)).unwrap();
    udp.set_target(Some(SocketAddr::from((Ipv4Addr::LOCALHOST, receiver.port()))));
    let mut core = SenderCore::new(Box::new(ToneSource::new()), SenderFramer::new("LOOPBACK-SENDER"));
    let settings = SenderSettings { encoding: StreamEncoding::lan(StreamQuality::Opus192), ..Default::default() };
    core.start_run(0.0);
    // 4 s of audio in 100 ms batches; after each batch wait until the
    // receiver has it all, so the socket buffer never overflows.
    let mut t = 0.0;
    for batch in 1..=40 {
        for _ in 0..40 {
            t += 0.0025;
            core.tick(t, settings, &mut |d| udp.send(d));
        }
        let sent = core.counters().frames as usize;
        assert_eq!(sent, batch * 20);
        wait_for("the batch at the receiver", || buffer.stats().received >= sent);
    }
    wait_for("keepalives", || udp.received_counts().0 >= 3);
    let stats = buffer.stats();
    assert_eq!(stats.received, 800);
    assert_eq!(stats.duplicates, 0);
    assert_eq!(core.counters().zero_frames, 0);
    receiver.stop();
}

/// A fake receiver that keeps every datagram and answers with keepalives.
fn fake_receiver() -> (UdpSocket, SocketAddr) {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let address = socket.local_addr().unwrap();
    (socket, address)
}

fn drain(socket: &UdpSocket, expected_frames: usize) -> Vec<AudioPacket> {
    let mut primaries = Vec::new();
    let mut buffer = [0u8; 2048];
    let start = Instant::now();
    while primaries.len() < expected_frames {
        assert!(start.elapsed() < DEADLINE, "only {} of {expected_frames} frames arrived", primaries.len());
        let Ok((length, from)) = socket.recv_from(&mut buffer) else { continue };
        let datagram = AudioDatagram::decode(&buffer[..length]).unwrap();
        primaries.extend(datagram.packets().into_iter().filter(|p| !p.is_redundant));
        let _ = socket.send_to(&ReceiverKeepalive::encode(KeepaliveFlags::NONE), from);
    }
    primaries
}

#[test]
fn a_silent_device_still_gives_the_receiver_a_continuous_stream() {
    // The capture device delivers 0.5 s, stops for 3 s (a loopback capture
    // with nothing playing), then delivers again.
    let (socket, address) = fake_receiver();
    let udp = UdpSender::start(Arc::new(FixedClock)).unwrap();
    udp.set_target(Some(address));
    let (mut producer, consumer) = spsc_ring(96_000);
    let mut core = SenderCore::new(Box::new(RingSource::new(consumer, 48_000.0)), SenderFramer::new("SILENT-SENDER"));
    let settings = SenderSettings { encoding: StreamEncoding::lan(StreamQuality::Opus96), ..Default::default() };
    core.start_run(0.0);
    let callback = vec![0.3f32; 512 * 2];
    let mut t = 0.0;
    let mut callbacks = 0u64;
    let mut collected = Vec::new();
    for pass in 0..1_800 {
        t += 0.0025;
        let delivering = !(0.5..3.5).contains(&t);
        // A 512-frame callback every 10.67 ms, skipped while silent.
        let due = (t * 48_000.0 / 512.0) as u64;
        if due > callbacks {
            callbacks = due;
            if delivering {
                producer.write(&callback);
            }
        }
        core.tick(t, settings, &mut |d| udp.send(d));
        if pass % 40 == 39 {
            let expected = core.counters().frames as usize - collected.len();
            collected.extend(drain(&socket, expected));
        }
    }
    let counters = core.counters();
    assert!(counters.zero_frames > 550, "zero frames {}", counters.zero_frames);
    // 4.5 s at 5 ms per frame, give or take the partial callbacks.
    assert!((880..=905).contains(&counters.frames), "frames {}", counters.frames);
    assert_eq!(collected.len() as u64, counters.frames);
    for pair in collected.windows(2) {
        assert_eq!(pair[1].sequence, pair[0].sequence.wrapping_add(1), "a hole in the sequence");
        assert_eq!(pair[1].sample_time, pair[0].sample_time + 240);
    }
    assert!(collected.iter().all(|p| p.codec == AudioCodec::Opus));
    assert_eq!(collected.iter().filter(|p| p.flags.0 & 1 != 0).count(), 1, "one discontinuity, at the start");
    wait_for("keepalives", || udp.received_counts().0 > 0);
}

fn status_of(event: &ControlEvent) -> Option<&bridge_proto::control::SourceStatus> {
    match event {
        ControlEvent::Message(ControlMessage::Status(status)) => Some(status),
        _ => None,
    }
}

/// Reads control events until a status satisfies `condition`.
fn wait_for_status(
    events: &mpsc::Receiver<ControlEvent>,
    what: &str,
    condition: impl Fn(&bridge_proto::control::SourceStatus) -> bool,
) -> bridge_proto::control::SourceStatus {
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for status: {what}");
        if let Ok(event) = events.recv_timeout(Duration::from_millis(100)) {
            if let Some(status) = status_of(&event) {
                if condition(status) {
                    return status.clone();
                }
            }
        }
    }
}

#[test]
fn the_service_streams_to_a_receiver_that_connects_and_follows_its_commands() {
    let (buffer, receiver) = start_receiver();
    let receiver_name = "Loopback Receiver K7Q2";
    let (browse_tx, browse_rx) = mpsc::channel();
    browse_tx
        .send(BrowseEvent::Resolved(ServiceInstance {
            service_type: "_macaudiobridge._udp".into(),
            instance_name: receiver_name.into(),
            host_name: "localhost.".into(),
            addresses: vec![Ipv4Addr::LOCALHOST.into()],
            port: receiver.port(),
            txt: vec![("v".into(), "4".into())],
        }))
        .unwrap();
    // A second receiver, so nothing is picked automatically.
    browse_tx
        .send(BrowseEvent::Resolved(ServiceInstance {
            service_type: "_macaudiobridge._udp".into(),
            instance_name: "Someone Else 2222".into(),
            host_name: "other.".into(),
            addresses: vec![Ipv4Addr::new(192, 0, 2, 1).into()],
            port: 49_000,
            txt: vec![("v".into(), "4".into())],
        }))
        .unwrap();
    let identity = SenderIdentity {
        source_id: "LOOPBACK-SERVICE".into(),
        name: "Loopback Sender".into(),
        output_device_name: Some("Test tone".into()),
    };
    let mut config = SenderServiceConfig::new(identity);
    config.control_port = 0;
    config.quality = StreamQuality::Opus128;
    let service = SenderService::start(
        config,
        Box::new(ToneSource::new()),
        browse_rx,
        Arc::new(SystemClock::new()),
    )
    .unwrap();

    let hello = receiver_hello("RECEIVER-ID", receiver_name, "other", false, Vec::new());
    let target = ControlTarget::Address(SocketAddr::from((Ipv4Addr::LOCALHOST, service.control_port())));
    let (client, events) = ControlClient::start(ControlClientConfig::new(target, hello)).unwrap();
    let status = wait_for_status(&events, "first status", |_| true);
    assert_eq!(status.name, "Loopback Sender");
    assert_eq!(status.source_tag, bridge_core::source_tag("LOOPBACK-SERVICE"));
    assert!(!status.streaming_to_you);
    assert_eq!(status.quality, StreamQuality::Opus128);
    let selection = service.selection();
    assert_eq!((selection.receiver, selection.generation), (None, 0), "two receivers, none picked");

    client.connect().unwrap();
    wait_for_status(&events, "streaming to us", |s| s.streaming_to_you);
    // The phone's pick is in the selection a tray saves before the phone
    // hears back (not with the next once-a-second status).
    let selection = service.selection();
    assert_eq!(selection.receiver.as_deref(), Some(receiver_name));
    assert_eq!((selection.host, selection.generation, selection.pending), (None, 1, false));
    wait_for("audio at the receiver", || buffer.stats().received > 200);
    wait_for("audio playing", || service.status().audio_playing);

    client.set_quality(StreamQuality::Pcm).unwrap();
    wait_for_status(&events, "PCM", |s| s.quality == StreamQuality::Pcm);
    client.set_volume(0.5).unwrap();
    wait_for_status(&events, "volume", |s| s.volume == 0.5);
    let before = buffer.stats().received;
    wait_for("PCM audio at the receiver", || buffer.stats().received > before + 100);
    wait_for("keepalives counted", || service.status().keepalive_age.is_some());

    // A capture failure reaches the phone; the stream goes on.
    service.set_problem(Some("Capture failed".into()));
    let status = wait_for_status(&events, "problem", |s| s.problem.is_some());
    assert_eq!(status.problem.as_deref(), Some("Capture failed"));
    assert!(status.streaming_to_you);
    service.set_problem(None);
    wait_for_status(&events, "problem cleared", |s| s.problem.is_none());

    client.disconnect().unwrap();
    let status = wait_for_status(&events, "stopped", |s| !s.streaming_to_you);
    assert_eq!(status.problem, None);
    wait_for("the service to stop", || service.status().streaming_to.is_none());
    // The socket stops too (it kept the old address before).
    wait_for("no endpoint once stopped", || service.status().endpoint.is_none());
    assert_eq!(service.selection().receiver.as_deref(), Some(receiver_name), "paused, still the pick");

    client.stop();
    service.stop();
    receiver.stop();
}

/// The sockets the receivers of [`service_with_a_phone`] stand for
/// (loopback, ephemeral ports: the datagrams go nowhere else).
type Sinks = [UdpSocket; 2];

/// A service with two visible receivers (nothing picked automatically;
/// the start picks the other one) and a phone session whose receiver is
/// `phone_receiver`.
fn service_with_a_phone(phone_receiver: &str) -> (SenderService, ControlClient, mpsc::Receiver<ControlEvent>, Sinks) {
    let sinks: Sinks = [(); 2].map(|_| UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap());
    let (browse_tx, browse_rx) = mpsc::channel();
    for (name, sink) in [phone_receiver, "Someone Else 2222"].into_iter().zip(&sinks) {
        browse_tx
            .send(BrowseEvent::Resolved(ServiceInstance {
                service_type: "_macaudiobridge._udp".into(),
                instance_name: name.into(),
                host_name: "localhost.".into(),
                addresses: vec![Ipv4Addr::LOCALHOST.into()],
                port: sink.local_addr().unwrap().port(),
                txt: vec![("v".into(), "4".into())],
            }))
            .unwrap();
    }
    let identity = SenderIdentity { source_id: "LOOPBACK-STOP".into(), name: "Stop Test".into(), output_device_name: None };
    let mut config = SenderServiceConfig::new(identity);
    config.control_port = 0;
    config.stored_receiver = Some("Someone Else 2222".into());
    let service =
        SenderService::start(config, Box::new(ToneSource::new()), browse_rx, Arc::new(SystemClock::new())).unwrap();
    assert_eq!(service.selection().receiver.as_deref(), Some("Someone Else 2222"), "the start's pick at once");
    let hello = receiver_hello("STOP-PHONE", phone_receiver, "other", false, Vec::new());
    let target = ControlTarget::Address(SocketAddr::from((Ipv4Addr::LOCALHOST, service.control_port())));
    let (client, events) = ControlClient::start(ControlClientConfig::new(target, hello)).unwrap();
    wait_for_status(&events, "first status", |_| true);
    (service, client, events, sinks)
}

/// A tray stops (or quits, or restarts) right after a phone's Connect or
/// its own pick, long before the once-a-second status: the final
/// selection still has it.
#[test]
fn a_phone_connect_or_a_pick_right_before_the_stop_is_in_the_final_selection() {
    let phone_receiver = "Stop Phone K7Q2";
    let (service, client, events, _sinks) = service_with_a_phone(phone_receiver);
    client.connect().unwrap();
    wait_for_status(&events, "streaming to us", |s| s.streaming_to_you);
    let last = service.selection();
    let selection = service.stop();
    assert_eq!(selection.receiver.as_deref(), Some(phone_receiver));
    assert!(!selection.pending);
    assert_eq!(selection.generation, last.generation, "nothing changed at the stop");
    client.stop();

    // This computer's pick and chosen host, sent just before the stop.
    let (service, client, _events, _sinks) = service_with_a_phone(phone_receiver);
    service.command(LocalCommand::SelectReceiver(Some(phone_receiver.into())));
    let selection = service.stop();
    assert_eq!((selection.receiver.as_deref(), selection.pending), (Some(phone_receiver), false));
    client.stop();
    let (service, client, _events, sinks) = service_with_a_phone(phone_receiver);
    service.choose_host(Some(sinks[0].local_addr().unwrap()));
    let selection = service.stop();
    assert_eq!((selection.receiver, selection.host.as_deref(), selection.pending), (None, Some("127.0.0.1"), false));
    client.stop();
}

/// macOS gives `lo0` the link-local address fe80::1 (scope = lo0's index).
#[cfg(target_os = "macos")]
fn lo0_link_local(port: u16) -> Option<SocketAddr> {
    extern "C" {
        fn if_nametoindex(name: *const std::ffi::c_char) -> u32;
    }
    // SAFETY: a NUL-terminated interface name.
    let index = unsafe { if_nametoindex(c"lo0".as_ptr()) };
    (index != 0).then(|| SocketAddr::V6(std::net::SocketAddrV6::new("fe80::1".parse().unwrap(), port, 0, index)))
}

/// A phone whose control session arrives over link-local IPv6 (Bonjour
/// often resolves to `fe80::…%en0`): the audio must go to the same scoped
/// address. Dropping the scope id made every send fail.
#[cfg(target_os = "macos")]
#[test]
fn a_link_local_ipv6_session_gets_audio_on_the_scoped_address() {
    let Some(probe) = lo0_link_local(0) else { return };
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced)));
    let receiver = UdpReceiver::start(
        Arc::clone(&buffer),
        clock,
        UdpReceiverConfig { preferred_port: 0, ipv6: true, ..Default::default() },
    )
    .unwrap();
    let receiver_name = "Link Local Receiver M4W8";
    let (browse_tx, browse_rx) = mpsc::channel();
    // As browsed: the link-local address without a scope (unusable), so
    // the session's scoped address must win.
    browse_tx
        .send(BrowseEvent::Resolved(ServiceInstance {
            service_type: "_macaudiobridge._udp".into(),
            instance_name: receiver_name.into(),
            host_name: "phone.local.".into(),
            addresses: vec![probe.ip()],
            port: receiver.port(),
            txt: vec![("v".into(), "4".into())],
        }))
        .unwrap();
    let identity = SenderIdentity { source_id: "LINK-LOCAL".into(), name: "Link Local Sender".into(), output_device_name: None };
    let mut config = SenderServiceConfig::new(identity);
    config.control_port = 0;
    let service = SenderService::start(config, Box::new(ToneSource::new()), browse_rx, Arc::new(SystemClock::new())).unwrap();
    let control = lo0_link_local(service.control_port()).unwrap();
    let hello = receiver_hello("LINK-LOCAL-RECEIVER", receiver_name, "other", false, Vec::new());
    let (client, events) = ControlClient::start(ControlClientConfig::new(ControlTarget::Address(control), hello)).unwrap();
    wait_for_status(&events, "first status", |_| true);
    client.connect().unwrap();
    wait_for_status(&events, "streaming to us", |s| s.streaming_to_you);
    wait_for("audio at the receiver over fe80::1%lo0", || buffer.stats().received > 100);
    let SocketAddr::V6(scoped) = control else { unreachable!() };
    let expected = SocketAddr::V6(std::net::SocketAddrV6::new(*scoped.ip(), receiver.port(), 0, scoped.scope_id()));
    wait_for("the scoped endpoint in the status", || service.status().endpoint == Some(expected));
    wait_for("keepalives over link-local", || service.status().keepalive_age.is_some());
    assert_eq!(service.status().send_errors, 0);
    client.stop();
    service.stop();
    receiver.stop();
}

/// The live mute desync, over real TCP: mute, the phone's control session
/// drops, a new session says hello, unmute. The new session hears "muted"
/// at once, the unmute is applied and reported, and `sender-events.jsonl`
/// records each command with its value and session (plus a command sent
/// before hello and a frame that does not decode).
#[test]
fn unmute_after_a_control_reconnect_is_applied_and_logged() {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!(
        "sender-mute-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let events_path = dir.join("sender-events.jsonl");
    // No receiver is browsed: control plane only, nothing is streamed.
    let (_browse_tx, browse_rx) = mpsc::channel::<BrowseEvent>();
    let identity = SenderIdentity {
        source_id: "LOOPBACK-MUTE".into(),
        name: "Loopback Sender".into(),
        output_device_name: Some("Test tone".into()),
    };
    let mut config = SenderServiceConfig::new(identity);
    config.control_port = 0;
    config.events_path = Some(events_path.clone());
    let service =
        SenderService::start(config, Box::new(ToneSource::new()), browse_rx, Arc::new(SystemClock::new())).unwrap();
    let control = SocketAddr::from((Ipv4Addr::LOCALHOST, service.control_port()));
    let phone = || receiver_hello("PHONE-ID", "Loopback Receiver M3T1", "other", false, Vec::new());

    // A command before hello and a frame that does not decode.
    let mut raw = std::net::TcpStream::connect(control).unwrap();
    raw.write_all(&ControlMessage::SetMuted(false).frame()).unwrap();
    raw.write_all(&bridge_proto::framing::encode_frame(b"{\"v\":1,\"type\":\"setMuted\"}")).unwrap();
    raw.flush().unwrap();

    let (first, events) = ControlClient::start(ControlClientConfig::new(ControlTarget::Address(control), phone())).unwrap();
    wait_for_status(&events, "first status", |s| !s.muted);
    first.set_volume(0.8).unwrap();
    wait_for_status(&events, "volume", |s| s.volume == 0.8);
    first.set_muted(true).unwrap();
    wait_for_status(&events, "muted", |s| s.muted);
    wait_for("the service to mute", || service.status().muted);
    first.stop();
    drop(events);

    let (second, events) = ControlClient::start(ControlClientConfig::new(ControlTarget::Address(control), phone())).unwrap();
    let status = wait_for_status(&events, "first status after the reconnect", |_| true);
    assert!(status.muted, "the new session must hear the mute at once");
    second.set_muted(false).unwrap();
    let status = wait_for_status(&events, "unmuted", |s| !s.muted);
    assert_eq!(status.volume, 0.8);
    wait_for("the service to unmute", || !service.status().muted);
    assert_eq!(service.status().volume, 0.8);
    second.set_quality(StreamQuality::Opus128).unwrap();
    wait_for_status(&events, "quality", |s| s.quality == StreamQuality::Opus128);

    second.stop();
    drop(raw);
    service.stop();
    let lines: Vec<serde_json::Value> = std::fs::read_to_string(&events_path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let _ = std::fs::remove_dir_all(&dir);
    let find = |event: &str, value: serde_json::Value| {
        lines
            .iter()
            .find(|l| l["event"] == event && l["value"] == value)
            .unwrap_or_else(|| panic!("no {event} {value} in {lines:?}"))
    };
    let early = find("setMuted", false.into());
    assert_eq!(early["beforeHello"], true);
    assert!(lines.iter().any(|l| l["event"] == "malformedFrame" && l["session"] == early["session"]));
    let muted = find("setMuted", true.into());
    assert!(muted.get("beforeHello").is_none());
    let unmuted = lines
        .iter()
        .find(|l| l["event"] == "setMuted" && l["value"] == false && l.get("beforeHello").is_none())
        .expect("the unmute is logged");
    assert_ne!(unmuted["session"], muted["session"], "the unmute came on the new session");
    assert!(find("setVolume", serde_json::json!(0.8))["session"].is_u64());
    find("setQuality", serde_json::to_value(StreamQuality::Opus128).unwrap());
    // No names in the log.
    let text = serde_json::to_string(&lines).unwrap();
    assert!(!text.contains("Loopback Receiver") && !text.contains("Loopback Sender"));
}
