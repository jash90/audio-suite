//! A receiver session end to end on loopback, through the same API the
//! bindings expose: a fake Mac control server, a test-tone sender, an audio
//! thread calling the C render function every 5 ms, and a listener.
//!
//! Waits are "eventually within a deadline", never fixed sleeps: the test
//! host may be heavily loaded.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use suite_ffi::test_support::{inject_receive_failure, start_test_tone, FakeMac};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};

use bridge_core::{AudioCodec, AudioDatagram, AudioPacket};
use bridge_proto::keepalive::{KeepaliveFlags, ReceiverKeepalive};
use suite_ffi::{
    default_receiver_config, suite_ffi_render, Codec, GateMode, MediaCommand, Receiver, ReceiverConfig,
    ReceiverError, ReceiverEvent, ReceiverListener, SourceTarget, StreamProfile, StreamQuality,
};

const DEADLINE: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Events(Mutex<Vec<ReceiverEvent>>);

impl ReceiverListener for Events {
    fn on_event(&self, event: ReceiverEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Events {
    fn any(&self, f: impl Fn(&ReceiverEvent) -> bool) -> bool {
        self.0.lock().unwrap().iter().any(f)
    }
}

fn eventually(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn config(source: SourceTarget) -> ReceiverConfig {
    let mut config = default_receiver_config("rid-test".into(), "Test Phone AB12".into());
    config.udp_port = 0;
    config.ipv6 = false;
    config.source = source;
    config
}

/// Pulls the renderer like an audio device: 240 frames every 5 ms.
fn audio_thread(receiver: &Receiver, stop: Arc<AtomicBool>, peak: Arc<Mutex<f32>>) -> std::thread::JoinHandle<()> {
    let renderer = receiver.renderer();
    std::thread::spawn(move || {
        let handle = renderer.render_handle();
        let (mut left, mut right) = (vec![0.0f32; 240], vec![0.0f32; 240]);
        let start = Instant::now();
        let mut n = 0u32;
        while !stop.load(Ordering::Relaxed) {
            unsafe { suite_ffi_render(handle, left.as_mut_ptr(), right.as_mut_ptr(), 240) };
            let loudest = left.iter().chain(&right).fold(0.0f32, |m, s| m.max(s.abs()));
            let mut peak = peak.lock().unwrap();
            *peak = peak.max(loudest);
            drop(peak);
            n += 1;
            if let Some(wait) = (start + Duration::from_millis(5 * u64::from(n))).checked_duration_since(Instant::now())
            {
                std::thread::sleep(wait);
            }
        }
    })
}

#[test]
fn session_plays_a_stream_and_drives_the_fake_mac() {
    let mac = FakeMac::start("Test Mac".into());
    let events = Arc::new(Events::default());
    let mut config = config(SourceTarget::Host { host: "127.0.0.1".into(), port: mac.port() });
    config.connect_on_status = true;
    let receiver = Receiver::start(config, Some(events.clone() as Arc<dyn ReceiverListener>)).unwrap();
    assert_ne!(receiver.udp_port(), 0);

    eventually("control connected", || events.any(|e| matches!(e, ReceiverEvent::ControlConnected { .. })));
    eventually("status", || {
        events.any(|e| matches!(e, ReceiverEvent::SourceStatus { status } if status.name == "Test Mac"))
    });
    eventually("connect sent on status", || mac.received().contains(&"connect".to_owned()));
    assert!(receiver.is_control_connected());
    assert_eq!(receiver.source_status().map(|s| s.volume), Some(0.75));

    receiver.set_volume(0.5).unwrap();
    receiver.set_quality(StreamQuality::Opus96).unwrap();
    receiver.media(MediaCommand::TogglePlayPause).unwrap();
    eventually("control actions", || {
        let got = mac.received();
        ["setVolume", "setQuality", "media"].iter().all(|t| got.contains(&(*t).to_owned()))
    });

    let stop = Arc::new(AtomicBool::new(false));
    let peak = Arc::new(Mutex::new(0.0f32));
    receiver.renderer().set_output_latency(5.0, 3.0);
    let audio = audio_thread(&receiver, Arc::clone(&stop), Arc::clone(&peak));
    // 2 s: 1 s Opus, then PCM16.
    start_test_tone(receiver.udp_port(), 400, 200);
    eventually("sender adopted", || events.any(|e| matches!(e, ReceiverEvent::SenderChanged { address: Some(_) })));
    eventually("opus", || events.any(|e| matches!(e, ReceiverEvent::CodecChanged { codec: Codec::Opus, .. })));
    eventually("switch to pcm", || {
        events.any(|e| matches!(e, ReceiverEvent::CodecChanged { codec: Codec::Pcm16, frame_ms: 5, .. }))
    });
    eventually("all received", || receiver.stats().received >= 380);
    eventually("audible", || *peak.lock().unwrap() > 0.3);

    let stats = receiver.stats();
    assert!(stats.render_calls > 100, "render calls {}", stats.render_calls);
    eventually("frames played", || receiver.stats().played > 200);
    assert_eq!(stats.codec, Some(Codec::Pcm16));
    assert_eq!(stats.output_ms, 8.0);
    assert!(stats.control_connected);
    assert_eq!(stats.source_name.as_deref(), Some("Test Mac"));
    assert_eq!(stats.contended_renders, 0);

    let line: serde_json::Value = serde_json::from_str(&receiver.stats_json_line()).unwrap();
    for key in ["received", "played", "depthFrames", "latencyMode", "outputMs", "codec", "maxRenderMs", "renderCalls"] {
        assert!(line.get(key).is_some(), "stats line lacks {key}: {line}");
    }
    assert_eq!(line["engine"], "rust");
    assert_eq!(line["source"], "Test Mac");

    stop.store(true, Ordering::Relaxed);
    audio.join().unwrap();
    receiver.stop();
    eventually("disconnect on stop", || mac.received().contains(&"disconnect".to_owned()));
    assert_eq!(receiver.set_volume(0.1), Err(ReceiverError::Stopped));
    receiver.stop();
    mac.stop();
}

#[test]
fn without_a_mac_control_actions_fail_and_sources_switch() {
    let receiver = Receiver::start(config(SourceTarget::None), None).unwrap();
    assert_eq!(receiver.set_volume(0.5), Err(ReceiverError::NotConnected));
    assert_eq!(receiver.connect(), Err(ReceiverError::NotConnected));
    assert!(!receiver.is_control_connected());

    let mac = FakeMac::start("Second Mac".into());
    let target = SourceTarget::Host { host: "127.0.0.1".into(), port: mac.port() };
    receiver.set_source(target.clone()).unwrap();
    assert_eq!(receiver.source(), target);
    eventually("connected after set_source", || receiver.is_control_connected());
    eventually("hello", || mac.received().first().map(String::as_str) == Some("hello"));
    // A network change resends the hello on the live connection.
    receiver.update_hello("Test Phone AB12".into(), "cellular".into(), true, vec!["100.64.0.7".into()]);
    eventually("second hello", || mac.received().iter().filter(|t| *t == "hello").count() == 2);
    receiver.set_source(SourceTarget::None).unwrap();
    assert!(!receiver.is_control_connected());
    assert_eq!(receiver.media(MediaCommand::NextTrack), Err(ReceiverError::NotConnected));
    // No `connect` was sent, so switching away sends no `disconnect`.
    assert!(!mac.received().contains(&"disconnect".to_owned()));
    receiver.stop();
    assert_eq!(receiver.set_source(SourceTarget::None), Err(ReceiverError::Stopped));
    mac.stop();
}

/// The watchdog reports a stall when packets arrive and nothing renders;
/// the listener may stop the receiver from inside the callback.
#[test]
fn watchdog_reports_a_stall_and_stop_works_from_the_listener() {
    struct StopOnStall {
        receiver: Mutex<Option<Arc<Receiver>>>,
        stalled: AtomicBool,
    }
    impl ReceiverListener for StopOnStall {
        fn on_event(&self, event: ReceiverEvent) {
            if matches!(event, ReceiverEvent::AudioStalled { .. }) {
                self.stalled.store(true, Ordering::SeqCst);
                if let Some(receiver) = self.receiver.lock().unwrap().take() {
                    receiver.stop();
                }
            }
        }
    }
    let listener = Arc::new(StopOnStall { receiver: Mutex::new(None), stalled: AtomicBool::new(false) });
    let receiver =
        Receiver::start(config(SourceTarget::None), Some(listener.clone() as Arc<dyn ReceiverListener>)).unwrap();
    *listener.receiver.lock().unwrap() = Some(Arc::clone(&receiver));
    // 3 s of packets, no audio thread: render stopped.
    start_test_tone(receiver.udp_port(), 600, 600);
    eventually("stall reported", || listener.stalled.load(Ordering::SeqCst));
    eventually("stopped from the listener", || receiver.set_volume(1.0) == Err(ReceiverError::Stopped));
}

/// A fake Mac's audio socket: PCM16 datagrams carrying its source tag.
struct FakeStream {
    socket: UdpSocket,
    tag: u32,
    target: SocketAddr,
    sequence: u32,
}

impl FakeStream {
    fn new(tag: u32, port: u16) -> Self {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket.set_read_timeout(Some(Duration::from_millis(20))).unwrap();
        Self { socket, tag, target: SocketAddr::from((Ipv4Addr::LOCALHOST, port)), sequence: 0 }
    }

    fn send(&mut self, frames: u32) {
        for _ in 0..frames {
            let packet =
                AudioPacket::new(AudioCodec::Pcm16, self.sequence, u64::from(self.sequence) * 240, vec![0; 960]);
            self.socket.send_to(&AudioDatagram::with_primary(&packet, &[], self.tag).encoded(), self.target).unwrap();
            self.sequence += 1;
        }
    }

    /// Everything that came back (mic datagrams and keepalives).
    fn drain(&self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut bytes = [0u8; 256];
        while let Ok((length, _)) = self.socket.recv_from(&mut bytes) {
            out.push(bytes[..length].to_vec());
        }
        out
    }
}

/// M4.4: the session no longer pins the first Mac. The app's arbiter moves
/// the gate to the Mac the user picks while the first one still streams,
/// and reopens it when that Mac leaves, so a third stream is adopted (and
/// reported) again. The mic replies and the expensive-path keepalive flag
/// follow on the session's own socket.
#[test]
fn the_gate_follows_the_app_and_reopens() {
    let events = Arc::new(Events::default());
    let mut config = config(SourceTarget::None);
    config.watchdog = false;
    let receiver = Receiver::start(config, Some(events.clone() as Arc<dyn ReceiverListener>)).unwrap();
    let port = receiver.udp_port();
    let mut first = FakeStream::new(1, port);
    let mut second = FakeStream::new(2, port);
    let adopted = |tag: u32| events.0.lock().unwrap().iter().filter(|e| **e == ReceiverEvent::SourceAdopted { tag }).count();

    // The open gate adopts the first stream and locks onto it by itself.
    first.send(20);
    eventually("the first stream", || receiver.stats().received == 20);
    eventually("the adoption event", || adopted(1) == 1);
    second.send(10);
    eventually("the second stream dropped", || receiver.stats().foreign == 10);

    // The user picks the second Mac while the first one still streams.
    receiver.set_gate_mode(GateMode::Locked { tag: 2 });
    second.send(10);
    first.send(5);
    eventually("the second stream plays", || receiver.stats().received == 30);
    eventually("the first stream dropped", || receiver.stats().foreign == 15);
    assert_eq!(adopted(2), 0, "a stream the app let through is not an adoption");

    // The mic goes back on the flow of the Mac that asks, never elsewhere.
    assert!(receiver.send_mic(vec![b"mic-a".to_vec(), b"mic-b".to_vec()], 2));
    assert!(!receiver.send_mic(vec![b"mic-x".to_vec()], 99));
    let back = |stream: &FakeStream, wanted: usize| {
        let mut got = Vec::new();
        let start = Instant::now();
        while got.iter().filter(|d: &&Vec<u8>| d.starts_with(b"mic")).count() < wanted && start.elapsed() < DEADLINE {
            got.extend(stream.drain());
        }
        got
    };
    let at_second = back(&second, 2);
    assert_eq!(at_second.iter().filter(|d| d.starts_with(b"mic")).collect::<Vec<_>>(), [b"mic-a", b"mic-b"]);
    assert!(first.drain().iter().all(|d| !d.starts_with(b"mic")));
    assert_eq!(receiver.stream_profile(), StreamProfile::Lan);
    assert!(receiver.seconds_since_last_audio().is_some_and(|s| s < 10.0));

    // The second Mac leaves; the arbiter reopens, excluding it.
    receiver.set_gate_mode(GateMode::AdoptAny { excluding: vec![2] });
    second.send(5);
    first.send(10);
    eventually("the first stream adopted again", || adopted(1) == 2);
    eventually("the first stream plays again", || receiver.stats().received == 40);
    // Two sockets: the excluded stream may land after the first one's.
    eventually("the second stream dropped again", || receiver.stats().foreign == 20);

    // Cellular: the keepalives to the streaming Mac carry the flag.
    receiver.set_expensive_path(true);
    let start = Instant::now();
    let mut flagged = false;
    while !flagged && start.elapsed() < DEADLINE {
        first.send(1);
        flagged = first.drain().iter().any(|d| {
            ReceiverKeepalive::decode(d).is_some_and(|flags| flags.contains(KeepaliveFlags::EXPENSIVE_PATH))
        });
    }
    assert!(flagged, "no keepalive with the expensive-path flag");
    receiver.stop();
    assert!(!receiver.send_mic(vec![b"late".to_vec()], 1), "nothing is sent after stop");
}

/// A socket iOS reclaimed: the session notices the run of receive errors,
/// binds a new socket on the same port, reports it, and the gate and the
/// mic flow carry over.
#[test]
fn a_dead_socket_is_rebound_and_reported() {
    let events = Arc::new(Events::default());
    let mut config = config(SourceTarget::None);
    config.watchdog = false;
    let receiver = Receiver::start(config, Some(events.clone() as Arc<dyn ReceiverListener>)).unwrap();
    let port = receiver.udp_port();
    let mut mac = FakeStream::new(1, port);
    mac.send(5);
    eventually("the stream", || receiver.stats().received == 5);
    receiver.set_gate_mode(GateMode::Locked { tag: 1 });

    inject_receive_failure(receiver.clone());
    eventually("the rebind reported", || events.any(|e| *e == ReceiverEvent::SocketRebound { port }));
    assert_eq!(receiver.udp_port(), port);
    let mut other = FakeStream::new(2, port);
    mac.send(5);
    other.send(3);
    eventually("the stream plays again", || receiver.stats().received == 10);
    eventually("the gate kept its lock", || receiver.stats().foreign == 3);
    assert!(receiver.send_mic(vec![b"mic".to_vec()], 1));
    let start = Instant::now();
    let mut got = Vec::new();
    while !got.iter().any(|d: &Vec<u8>| d == b"mic") && start.elapsed() < DEADLINE {
        got.extend(mac.drain());
    }
    assert!(got.iter().any(|d| d == b"mic"), "the mic reply after the rebind");
    receiver.stop();
}
