//! The sender service with the bridge output linked
//! (`SenderHooks::output`) over the fake output system, and the run hook
//! the tray opens its capture with: a phone on a loopback control
//! connection, a receiver socket that only sinks the audio.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use audio_io::SystemClock;
use bridge_engine::output_restore::OutputDeviceInfo;
use bridge_engine::sender_control::SenderIdentity;
use bridge_engine::sender_core::ToneSource;
use bridge_engine::sender_output::{FakeOutputSystem, FakeOutputs, OutputLink, BRIDGE_OUTPUT_UID};
use bridge_engine::sender_service::{SenderHooks, SenderService, SenderServiceConfig};
use bridge_engine::{receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget};
use bridge_proto::control::{ControlMessage, SourceStatus};
use discovery::{BrowseEvent, ServiceInstance};

const DEADLINE: Duration = Duration::from_secs(30);

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn wait_for_status(events: &mpsc::Receiver<ControlEvent>, what: &str, condition: impl Fn(&SourceStatus) -> bool) -> SourceStatus {
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for status: {what}");
        if let Ok(ControlEvent::Message(ControlMessage::Status(status))) = events.recv_timeout(Duration::from_millis(100)) {
            if condition(&status) {
                return status;
            }
        }
    }
}

struct Setup {
    service: SenderService,
    client: ControlClient,
    events: mpsc::Receiver<ControlEvent>,
    fake: FakeOutputSystem,
    runs: Arc<Mutex<Vec<bool>>>,
    _sink: UdpSocket,
}

/// A follow-mode service (speakers + bridge, speakers the default) with
/// the phone's receiver visible and the phone's control session open.
fn follow_service() -> Setup {
    let receiver = "Follow Phone K7Q2";
    let sink = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let (browse_tx, browse_rx) = mpsc::channel();
    browse_tx
        .send(BrowseEvent::Resolved(ServiceInstance {
            service_type: "_macaudiobridge._udp".into(),
            instance_name: receiver.into(),
            host_name: "localhost.".into(),
            addresses: vec![Ipv4Addr::LOCALHOST.into()],
            port: sink.local_addr().unwrap().port(),
            txt: vec![("v".into(), "4".into())],
        }))
        .unwrap();
    let identity = SenderIdentity { source_id: "FOLLOW-TEST".into(), name: "Follow Test".into(), output_device_name: None };
    let mut config = SenderServiceConfig::new(identity);
    config.control_port = 0;
    // A start volume never overrides the bridge's own.
    config.volume = 1.0;
    let fake = FakeOutputSystem::new(FakeOutputs::with_speakers());
    let runs = Arc::new(Mutex::new(Vec::new()));
    let hooks = SenderHooks {
        output: Some(OutputLink {
            system: Box::new(fake.clone()),
            follow_default: true,
            remembered: Some(OutputDeviceInfo::new("Gone:1", "Old Headphones", false)),
        }),
        on_run: Some(Box::new({
            let runs = Arc::clone(&runs);
            move |running| runs.lock().unwrap().push(running)
        })),
    };
    let service = SenderService::start_with_hooks(
        config,
        Box::new(ToneSource::new()),
        browse_rx,
        Arc::new(SystemClock::new()),
        None,
        hooks,
    )
    .unwrap();
    let output = service.status().output.expect("the output side from the start");
    assert!(output.driver_installed && !output.output_is_ours);
    let hello = receiver_hello("FOLLOW-PHONE", receiver, "other", false, Vec::new());
    let target = ControlTarget::Address(SocketAddr::from((Ipv4Addr::LOCALHOST, service.control_port())));
    let (client, events) = ControlClient::start(ControlClientConfig::new(target, hello)).unwrap();
    wait_for_status(&events, "first status", |_| true);
    Setup { service, client, events, fake, runs, _sink: sink }
}

#[test]
fn the_service_streams_while_the_bridge_is_the_default_output_and_opens_the_capture_only_then() {
    let Setup { service, client, events, fake, runs, _sink } = follow_service();
    let status = wait_for_status(&events, "not ours", |s| !s.output_is_ours);
    assert!(!status.streaming_to_you, "the receiver is visible, the Mac plays on its speakers");
    assert_eq!(status.volume, 0.5, "the bridge's volume");
    assert!(runs.lock().unwrap().is_empty(), "no capture open while not streaming");
    let output = service.status().output;
    assert!(output.is_some_and(|o| o.follow_default && !o.output_is_ours));

    // The user picks the bridge in System Settings (a listener fires).
    fake.state().select(BRIDGE_OUTPUT_UID);
    let mut claimed = false;
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < DEADLINE, "no claim and stream");
        match events.recv_timeout(Duration::from_millis(100)) {
            Ok(ControlEvent::Message(ControlMessage::Claim)) => claimed = true,
            Ok(ControlEvent::Message(ControlMessage::Status(s))) if s.streaming_to_you => break,
            _ => {}
        }
    }
    assert!(claimed, "the claim comes before the status that reports streaming");
    wait_for("the run hook", || runs.lock().unwrap().as_slice() == [true]);

    // The volume keys on the Mac.
    fake.state().volume = 0.3;
    fake.state().changed = true;
    wait_for_status(&events, "volume from the keys", |s| (s.volume - 0.3).abs() < 1e-6);
    // The phone's slider writes the bridge.
    client.set_volume(0.7).unwrap();
    wait_for_status(&events, "volume from the phone", |s| (s.volume - 0.7).abs() < 1e-6);
    assert_eq!(fake.state().volume, 0.7);

    // Disconnect switches back to the built-in output (the remembered one
    // is gone) and closes the capture.
    client.disconnect().unwrap();
    wait_for_status(&events, "stopped", |s| !s.streaming_to_you && !s.output_is_ours);
    assert_eq!(fake.state().default_uid, Some(FakeOutputs::speakers().uid));
    wait_for("the run hook again", || runs.lock().unwrap().as_slice() == [true, false]);

    // "Use iPhone as output" from the tray.
    service.use_bridge_output();
    wait_for_status(&events, "streaming again", |s| s.streaming_to_you);
    service.switch_back_output();
    wait_for_status(&events, "switched back", |s| !s.streaming_to_you);
    assert_eq!(fake.state().default_uid, Some(FakeOutputs::speakers().uid));
    client.stop();
    service.stop();
}

#[test]
fn a_switch_back_asked_for_right_before_the_stop_still_restores_the_output() {
    let Setup { service, client, events, fake, _sink, .. } = follow_service();
    service.use_bridge_output();
    wait_for_status(&events, "streaming", |s| s.streaming_to_you);
    assert_eq!(fake.state().default_uid.as_deref(), Some(BRIDGE_OUTPUT_UID));
    // The tray turns automatic mode off: switch back, then stop at once.
    service.switch_back_output();
    service.stop();
    assert_ne!(fake.state().default_uid.as_deref(), Some(BRIDGE_OUTPUT_UID), "the Mac got its output back");
    client.stop();
}
