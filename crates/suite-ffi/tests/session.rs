//! A receiver session end to end on loopback, through the same API the
//! bindings expose: a fake Mac control server, a test-tone sender, an audio
//! thread calling the C render function every 5 ms, and a listener.
//!
//! Waits are "eventually within a deadline", never fixed sleeps: the test
//! host may be heavily loaded.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use suite_ffi::test_support::{start_test_tone, FakeMac};
use suite_ffi::{
    default_receiver_config, suite_ffi_render, Codec, MediaCommand, Receiver, ReceiverConfig, ReceiverError,
    ReceiverEvent, ReceiverListener, SourceTarget, StreamQuality,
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
