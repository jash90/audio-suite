//! M3.5 / M3.6 on loopback: real sender services, the M2 receiver, real
//! control connections. Ports are all picked by the system (control port
//! 0, receiver port 0); no discovery, no Tailscale CLI.
//!
//! A tailnet address cannot be faked on loopback, so the WAN profile is
//! reached the other way Swift reaches it: the receiver says its path is
//! expensive (keepalive flag, or the hello).

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use audio_io::{Clock, SystemClock};
use bridge_core::{JitterBuffer, JitterBufferConfig, JitterLatencyMode, StreamProfile};
use bridge_engine::sender_control::SenderIdentity;
use bridge_engine::sender_core::ToneSource;
use bridge_engine::sender_service::{SenderService, SenderServiceConfig};
use bridge_engine::{
    receiver_hello, ControlClient, ControlClientConfig, ControlEvent, ControlTarget, UdpReceiver, UdpReceiverConfig,
};
use bridge_proto::arbiter::{Effect, SourceArbiter};
use bridge_proto::control::{ControlMessage, SourceStatus};
use bridge_proto::quality::{InternetQuality, StreamPath};
use discovery::{BrowseEvent, ServiceInstance};

const DEADLINE: Duration = Duration::from_secs(40);
const RECEIVER: &str = "Loopback Receiver K7Q2";

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let start = Instant::now();
    while !condition() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn start_receiver(expensive: bool) -> (Arc<JitterBuffer>, UdpReceiver) {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced)));
    let config = UdpReceiverConfig { preferred_port: 0, ipv6: false, expensive_path: expensive, ..Default::default() };
    let receiver = UdpReceiver::start(Arc::clone(&buffer), clock, config).unwrap();
    (buffer, receiver)
}

fn browse_to(receiver_port: u16) -> Receiver<BrowseEvent> {
    let (tx, rx) = mpsc::channel();
    for (name, address, port) in
        [(RECEIVER, Ipv4Addr::LOCALHOST, receiver_port), ("Someone Else 2222", Ipv4Addr::new(192, 0, 2, 1), 9)]
    {
        tx.send(BrowseEvent::Resolved(ServiceInstance {
            service_type: "_macaudiobridge._udp".into(),
            instance_name: name.into(),
            host_name: "localhost.".into(),
            addresses: vec![address.into()],
            port,
            txt: vec![("v".into(), "4".into())],
        }))
        .unwrap();
    }
    rx
}

fn start_service(id: &str, name: &str, receiver_port: u16) -> SenderService {
    let identity = SenderIdentity { source_id: id.into(), name: name.into(), output_device_name: Some("Test tone".into()) };
    let mut config = SenderServiceConfig::new(identity);
    config.control_port = 0;
    SenderService::start(config, Box::new(ToneSource::new()), browse_to(receiver_port), Arc::new(SystemClock::new()))
        .unwrap()
}

fn control_address(service: &SenderService) -> ControlTarget {
    ControlTarget::Address(SocketAddr::from((Ipv4Addr::LOCALHOST, service.control_port())))
}

fn wait_for_status(events: &Receiver<ControlEvent>, what: &str, condition: impl Fn(&SourceStatus) -> bool) -> SourceStatus {
    let start = Instant::now();
    loop {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for status: {what}");
        if let Ok(ControlEvent::Message(ControlMessage::Status(status))) = events.recv_timeout(Duration::from_millis(50)) {
            if condition(&status) {
                return status;
            }
        }
    }
}

#[test]
fn an_expensive_receiver_gets_the_wan_profile_and_the_internet_quality() {
    let (buffer, receiver) = start_receiver(true);
    let service = start_service("LOOPBACK-WAN", "Loopback Sender", receiver.port());
    let hello = receiver_hello("RECEIVER-ID", RECEIVER, "cellular", false, Vec::new());
    let (client, events) = ControlClient::start(ControlClientConfig::new(control_address(&service), hello)).unwrap();
    wait_for_status(&events, "first status", |_| true);
    client.connect().unwrap();

    // The keepalives carry the expensive flag: WAN, 20 ms frames.
    let status = wait_for_status(&events, "WAN", |s| s.profile == Some(StreamProfile::Wan));
    assert!(status.streaming_to_you);
    assert_eq!(status.path, Some(StreamPath::Local), "loopback is not the Internet");
    assert_eq!(status.internet_quality, Some(InternetQuality::Standard));
    assert!(status.quality_note.as_deref().is_some_and(|n| n.contains("Standard")));
    wait_for("WAN datagrams at the receiver", || receiver.profile() == StreamProfile::Wan);
    let before = buffer.stats().received;
    wait_for("audio on WAN", || buffer.stats().received > before + 100);
    wait_for("the CLI status", || service.status().profile == StreamProfile::Wan);
    // The WAN liveness timeout (5 s) holds with 200 ms keepalives: no
    // reconnects over a few seconds.
    let reconnects = service.status().reconnects;

    client.set_internet_quality(InternetQuality::Saver).unwrap();
    let status = wait_for_status(&events, "Saver", |s| s.internet_quality == Some(InternetQuality::Saver));
    assert!(status.quality_note.as_deref().is_some_and(|n| n.contains("Saver")));
    let before = buffer.stats().received;
    wait_for("audio after the rung change", || buffer.stats().received > before + 100);

    // Back on Wi-Fi: no expensive flag, back to the LAN pick.
    receiver.set_expensive_path(false);
    let status = wait_for_status(&events, "LAN", |s| s.profile == Some(StreamProfile::Lan));
    assert_eq!(status.quality_note, None);
    wait_for("LAN datagrams at the receiver", || receiver.profile() == StreamProfile::Lan);
    let before = buffer.stats().received;
    wait_for("audio on LAN", || buffer.stats().received > before + 200);
    assert_eq!(service.status().reconnects, reconnects, "a profile change is not a reconnect");

    client.stop();
    service.stop();
    receiver.stop();
}

#[test]
fn an_expensive_hello_alone_selects_the_wan_profile() {
    let (_buffer, receiver) = start_receiver(false);
    let service = start_service("LOOPBACK-WAN-HELLO", "Loopback Sender", receiver.port());
    let hello = receiver_hello("RECEIVER-ID", RECEIVER, "cellular", true, Vec::new());
    let (client, events) = ControlClient::start(ControlClientConfig::new(control_address(&service), hello)).unwrap();
    wait_for_status(&events, "first status", |_| true);
    client.connect().unwrap();
    wait_for_status(&events, "WAN", |s| s.streaming_to_you && s.profile == Some(StreamProfile::Wan));
    wait_for("WAN datagrams at the receiver", || receiver.profile() == StreamProfile::Wan);
    client.stop();
    service.stop();
    receiver.stop();
}

/// The phone side of the competition: two control clients (one per
/// sender) and the real arbiter; the receiver's gate follows the arbiter.
struct PhoneSide {
    arbiter: SourceArbiter,
    clients: Vec<(String, ControlClient, Receiver<ControlEvent>)>,
    last: Vec<Option<SourceStatus>>,
}

impl PhoneSide {
    fn execute(&self, effects: Vec<Effect>) {
        for Effect::Send { to, message } in effects {
            let (_, client, _) = self.clients.iter().find(|(id, _, _)| *id == to).expect("known source");
            client.send(message).unwrap();
        }
    }

    /// Feeds every pending event to the arbiter and carries out its effects.
    fn pump(&mut self, receiver: &UdpReceiver) {
        for index in 0..self.clients.len() {
            loop {
                let event = self.clients[index].2.try_recv();
                let Ok(event) = event else { break };
                let id = self.clients[index].0.clone();
                let effects = match event {
                    ControlEvent::Message(ControlMessage::Status(status)) => {
                        self.last[index] = Some(status.clone());
                        self.arbiter.status_received(&id, status)
                    }
                    ControlEvent::Message(ControlMessage::Claim) => self.arbiter.claim_received(&id),
                    _ => Vec::new(),
                };
                self.execute(effects);
            }
        }
        receiver.set_gate_mode(self.arbiter.gate_mode());
    }

    fn settle(&mut self, receiver: &UdpReceiver, what: &str, mut condition: impl FnMut(&Self) -> bool) {
        let start = Instant::now();
        loop {
            self.pump(receiver);
            if condition(self) {
                return;
            }
            assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn streaming(&self, index: usize) -> bool {
        self.last[index].as_ref().is_some_and(|s| s.streaming_to_you)
    }
}

#[test]
fn two_senders_compete_for_one_phone_over_real_connections() {
    let (buffer, receiver) = start_receiver(false);
    let desk = start_service("LOOPBACK-DESK", "Desk", receiver.port());
    let laptop = start_service("LOOPBACK-LAPTOP", "Laptop", receiver.port());
    let mut phone = PhoneSide { arbiter: SourceArbiter::new(), clients: Vec::new(), last: vec![None, None] };
    for (id, name, service) in [("LOOPBACK-DESK", "Desk", &desk), ("LOOPBACK-LAPTOP", "Laptop", &laptop)] {
        let hello = receiver_hello("PHONE-ID", RECEIVER, "wifi", false, Vec::new());
        let (client, events) = ControlClient::start(ControlClientConfig::new(control_address(service), hello)).unwrap();
        phone.arbiter.source_seen(id, name);
        phone.clients.push((id.to_owned(), client, events));
    }
    phone.settle(&receiver, "both connected", |p| p.last.iter().all(Option::is_some));
    for (id, _, _) in &phone.clients {
        phone.arbiter.control_connected(id);
    }

    let effects = phone.arbiter.user_connect("LOOPBACK-DESK");
    phone.execute(effects);
    phone.settle(&receiver, "Desk streams", |p| p.streaming(0));
    let before = buffer.stats().received;
    phone.settle(&receiver, "Desk audio", |_| buffer.stats().received > before + 100);

    let effects = phone.arbiter.user_connect("LOOPBACK-LAPTOP");
    phone.execute(effects);
    phone.settle(&receiver, "Laptop takes over", |p| {
        p.streaming(1) && !p.streaming(0) && p.last[0].as_ref().is_some_and(|s| s.used_by.as_deref() == Some("Laptop"))
    });
    // The service status is refreshed once per second.
    wait_for("Desk paused, used by Laptop", || {
        let status = desk.status();
        status.streaming_to.is_none() && status.released && status.used_by.as_deref() == Some("Laptop")
    });
    let before = buffer.stats().received;
    phone.settle(&receiver, "Laptop audio through the gate", |_| buffer.stats().received > before + 100);

    // Resume on Desk: claim, the phone releases Laptop.
    desk.resume_after_release();
    phone.settle(&receiver, "Desk claims back", |p| {
        p.streaming(0) && !p.streaming(1) && p.last[1].as_ref().is_some_and(|s| s.used_by.as_deref() == Some("Desk"))
    });
    assert_eq!(phone.arbiter.active_id(), Some("LOOPBACK-DESK"));
    wait_for("Laptop paused", || laptop.status().released && laptop.status().streaming_to.is_none());
    let before = buffer.stats().received;
    phone.settle(&receiver, "Desk audio again", |_| buffer.stats().received > before + 100);

    for (_, client, _) in phone.clients {
        client.stop();
    }
    desk.stop();
    laptop.stop();
    receiver.stop();
}

/// Failover and recovery through the service's liveness check: the
/// receiver goes away (keepalives stop), the sender reconnects; a receiver
/// back on the same port gets audio and keepalives flow again.
#[test]
fn a_receiver_that_disappears_and_returns_is_reconnected() {
    let (_buffer, receiver) = start_receiver(false);
    let port = receiver.port();
    let service = start_service("LOOPBACK-RECOVER", "Loopback Sender", port);
    let hello = receiver_hello("RECEIVER-ID", RECEIVER, "wifi", false, Vec::new());
    let (client, events) = ControlClient::start(ControlClientConfig::new(control_address(&service), hello)).unwrap();
    wait_for_status(&events, "first status", |_| true);
    client.connect().unwrap();
    wait_for_status(&events, "streaming", |s| s.streaming_to_you);
    wait_for("keepalives", || service.status().keepalive_age.is_some_and(|age| age < 1.0));
    let reconnects = service.status().reconnects;

    receiver.stop();
    wait_for("a liveness reconnect", || service.status().reconnects > reconnects);
    assert!(service.status().streaming_to.is_some(), "still streaming to the receiver");

    let clock: Arc<dyn Clock> = Arc::new(SystemClock::new());
    let buffer = Arc::new(JitterBuffer::new(JitterBufferConfig::latency(JitterLatencyMode::Balanced)));
    let config = UdpReceiverConfig { preferred_port: port, ipv6: false, ..Default::default() };
    let back = UdpReceiver::start(Arc::clone(&buffer), clock, config).unwrap();
    assert_eq!(back.port(), port, "the port could be bound again");
    wait_for("audio at the returned receiver", || buffer.stats().received > 100);
    wait_for("keepalives again", || service.status().keepalive_age.is_some_and(|age| age < 1.0));
    let settled = service.status().reconnects;
    std::thread::sleep(Duration::from_secs(4));
    assert_eq!(service.status().reconnects, settled, "no reconnects while keepalives flow");

    client.stop();
    service.stop();
    back.stop();
}

/// A chosen address (a tray's "Manual address") with the receiver's own
/// port: streamed to at start without any Bonjour receiver, dropped and
/// chosen again at run time.
#[test]
fn a_chosen_host_and_port_is_streamed_to_without_discovery() {
    let (buffer, receiver) = start_receiver(false);
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, receiver.port()));
    let identity =
        SenderIdentity { source_id: "LOOPBACK-HOST".into(), name: "Loopback Sender".into(), output_device_name: None };
    let mut config = SenderServiceConfig::new(identity);
    config.control_port = 0;
    config.stored_host = Some(address);
    let (_browse_tx, browse_rx) = mpsc::channel::<BrowseEvent>();
    let service =
        SenderService::start(config, Box::new(ToneSource::new()), browse_rx, Arc::new(SystemClock::new())).unwrap();

    wait_for("streaming to the address", || service.status().streaming_to.as_deref() == Some("127.0.0.1"));
    let status = service.status();
    assert!(status.host_target);
    assert_eq!(status.endpoint, Some(address), "the chosen port, not the preferred one");
    assert_eq!(status.media, None, "started without a media system");
    let before = buffer.stats().received;
    wait_for("audio at the receiver", || buffer.stats().received > before + 100);

    // Back to the receivers: none visible, so nothing streams.
    service.choose_host(None);
    wait_for("stopped", || service.status().streaming_to.is_none());
    assert!(!service.status().host_target);
    // Chosen again at run time.
    service.choose_host(Some(address));
    wait_for("streaming again", || service.status().host_target && service.status().endpoint == Some(address));

    service.stop();
    receiver.stop();
}
