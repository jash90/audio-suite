//! Media control through the real sender service on loopback: a fake
//! `MediaSystem` (never the system's player) reports what plays; a phone
//! (the M2 control client) gets `nowPlaying` after its status on hello and
//! on change, deduped, and its `media` commands reach the system.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use audio_io::SystemClock;
use bridge_engine::now_playing::{MediaSystem, NowPlayingEvent, NowPlayingSample};
use bridge_engine::sender_control::SenderIdentity;
use bridge_engine::sender_core::ToneSource;
use bridge_engine::sender_service::{SenderService, SenderServiceConfig};
use bridge_engine::{receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget};
use bridge_proto::control::ControlMessage;
use bridge_proto::media::{AdapterSnapshot, MediaCommand, NowPlayingInfo};
use discovery::BrowseEvent;

const DEADLINE: Duration = Duration::from_secs(30);

type Performed = Vec<(MediaCommand, Option<bool>)>;

#[derive(Clone, Default)]
struct FakeMedia {
    events: Arc<Mutex<Option<Sender<NowPlayingEvent>>>>,
    performed: Arc<Mutex<Performed>>,
}

impl MediaSystem for FakeMedia {
    fn start(&mut self, events: Sender<NowPlayingEvent>) {
        *self.events.lock().unwrap() = Some(events);
    }
    fn perform(&mut self, command: MediaCommand, is_playing: Option<bool>) {
        self.performed.lock().unwrap().push((command, is_playing));
    }
    fn can_control(&self) -> bool {
        true
    }
}

impl FakeMedia {
    /// `started`: Unix seconds the track started (the position then
    /// advances with the wall clock, as a real player's does).
    fn report(&self, title: &str, playing: bool, started: f64) {
        let snapshot = AdapterSnapshot {
            bundle_identifier: None,
            title: Some(title.into()),
            artist: Some("Artist".into()),
            album: None,
            is_playing: playing,
            duration: Some(180.0),
            elapsed_time: Some(0.0),
            timestamp: Some(started),
            artwork_base64: None,
        };
        let artwork = Some(vec![0xFF, 0xD8, 0xFF]);
        let sample =
            NowPlayingSample { snapshot: Some(snapshot), compact_artwork: artwork.clone(), artwork, app: Some("Player".into()) };
        let events = self.events.lock().unwrap().clone().expect("started");
        events.send(NowPlayingEvent::Sample(Box::new(sample))).unwrap();
    }
}

/// The next `nowPlaying` (skipping statuses), or `None` within `within`.
fn next_now_playing(events: &mpsc::Receiver<ControlEvent>, within: Duration) -> Option<Option<NowPlayingInfo>> {
    let start = Instant::now();
    while start.elapsed() < within {
        if let Ok(ControlEvent::Message(ControlMessage::NowPlaying(info))) = events.recv_timeout(Duration::from_millis(50)) {
            return Some(info);
        }
    }
    None
}

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn now_playing_reaches_the_phone_and_media_commands_reach_the_system() {
    let (_browse_tx, browse_rx) = mpsc::channel::<BrowseEvent>();
    let identity = SenderIdentity { source_id: "LOOPBACK-MEDIA".into(), name: "Loopback Sender".into(), output_device_name: None };
    let mut config = SenderServiceConfig::new(identity);
    config.control_port = 0;
    let media = FakeMedia::default();
    let service = SenderService::start_with_media(
        config,
        Box::new(ToneSource::new()),
        browse_rx,
        Arc::new(SystemClock::new()),
        Some(Box::new(media.clone())),
    )
    .unwrap();
    let control = SocketAddr::from((Ipv4Addr::LOCALHOST, service.control_port()));
    wait_for("the media system to start", || media.events.lock().unwrap().is_some());
    // Let the control thread run a few passes before the first observation
    // (they must not send anything on their own).
    std::thread::sleep(Duration::from_millis(100));
    let started = bridge_engine::unix_timestamp();
    media.report("First", true, started);

    let phone = || receiver_hello("PHONE-MEDIA", "Loopback Receiver M3M7", "other", false, Vec::new());
    let (client, events) = ControlClient::start(ControlClientConfig::new(ControlTarget::Address(control), phone())).unwrap();
    // The status comes first, then the current value.
    let start = Instant::now();
    let first = loop {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for the first messages");
        match events.recv_timeout(Duration::from_millis(100)) {
            Ok(ControlEvent::Message(ControlMessage::Status(_))) => {
                break next_now_playing(&events, DEADLINE).expect("nowPlaying after hello");
            }
            Ok(ControlEvent::Message(ControlMessage::NowPlaying(_))) => panic!("nowPlaying before the status"),
            _ => {}
        }
    };
    let first = first.expect("something plays");
    assert_eq!(first.title, "First");
    // A tray reads the same value from the status.
    wait_for("the media status", || {
        service.status().media.is_some_and(|m| m.can_control && m.now_playing.is_some_and(|n| n.title == "First"))
    });
    assert_eq!(first.app.as_deref(), Some("Player"));
    assert_eq!(first.artwork, Some(vec![0xFF, 0xD8, 0xFF]));
    assert!(first.can_control && first.is_playing);

    // The same observation again (the position merely advanced): deduped.
    media.report("First", true, started);
    assert_eq!(next_now_playing(&events, Duration::from_millis(1_500)), None);
    // A change: sent.
    media.report("Second", false, bridge_engine::unix_timestamp());
    let second = next_now_playing(&events, DEADLINE).expect("nowPlaying on change").expect("something plays");
    assert_eq!(second.title, "Second");
    assert!(!second.is_playing);

    // The phone's commands reach the system with the play state.
    client.media(MediaCommand::TogglePlayPause).unwrap();
    client.media(MediaCommand::NextTrack).unwrap();
    wait_for("both commands", || media.performed.lock().unwrap().len() == 2);
    assert_eq!(
        *media.performed.lock().unwrap(),
        vec![(MediaCommand::TogglePlayPause, Some(false)), (MediaCommand::NextTrack, Some(false))]
    );
    // Not a mute: the sender's own state is untouched.
    assert!(!service.status().muted);

    client.stop();
    service.stop();
}

#[test]
fn this_computers_buttons_reach_the_system_without_a_phone() {
    let (_browse_tx, browse_rx) = mpsc::channel::<BrowseEvent>();
    let identity =
        SenderIdentity { source_id: "LOOPBACK-LOCAL-MEDIA".into(), name: "Loopback Sender".into(), output_device_name: None };
    let mut config = SenderServiceConfig::new(identity);
    config.control_port = 0;
    let media = FakeMedia::default();
    let service = SenderService::start_with_media(
        config,
        Box::new(ToneSource::new()),
        browse_rx,
        Arc::new(SystemClock::new()),
        Some(Box::new(media.clone())),
    )
    .unwrap();
    wait_for("the media system to start", || media.events.lock().unwrap().is_some());
    media.report("Local", true, bridge_engine::unix_timestamp());
    wait_for("the media status", || service.status().media.is_some_and(|m| m.now_playing.is_some()));
    // No phone connected: the commands still reach the player, with the
    // play state.
    service.media(MediaCommand::Pause);
    service.media(MediaCommand::NextTrack);
    service.media(MediaCommand::PreviousTrack);
    wait_for("the three commands", || media.performed.lock().unwrap().len() == 3);
    assert_eq!(
        *media.performed.lock().unwrap(),
        vec![
            (MediaCommand::Pause, Some(true)),
            (MediaCommand::NextTrack, Some(true)),
            (MediaCommand::PreviousTrack, Some(true)),
        ]
    );
    service.stop();
}
