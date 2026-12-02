//! M3.5 / M3.6 state-machine tests of the sender's control logic.
//!
//! Arbitration: Rust senders ([`SenderController`]) driven by the real
//! phone-side arbiter ([`SourceArbiter`], the port of the iOS app's), with
//! every message routed in order as over the control connections. After
//! each action at most one sender streams to a phone, and the phone's
//! arbiter agrees on which one.
//!
//! Internet mode: the encoding, the status fields and `setInternetQuality`
//! follow the stream link, checked against the Swift golden fixture.

use std::collections::{BTreeMap, VecDeque};
use std::net::{Ipv4Addr, SocketAddr};

use bridge_core::StreamProfile;
use bridge_engine::sender_control::{SenderCommand, SenderController, SenderIdentity, SessionId};
use bridge_engine::sender_internet::{StreamLink, TailscaleState};
use bridge_proto::arbiter::{Effect, SourceArbiter};
use bridge_proto::control::{ControlMessage, PhoneHello, SourceStatus};
use bridge_proto::quality::{InternetQuality, StreamEncoding, StreamPath, StreamQuality};
use bridge_proto::selection::ReceiverTarget;
use bridge_proto::tailscale::TailscaleStatus;

struct Mac {
    id: String,
    name: String,
    controller: SenderController,
}

struct Phone {
    hello: PhoneHello,
    arbiter: SourceArbiter,
    /// Mac id → this phone's session id on that Mac.
    sessions: BTreeMap<String, SessionId>,
    /// Releases the phone sent, per Mac id.
    releases: BTreeMap<String, usize>,
}

/// Every message in flight, delivered in order.
enum Wire {
    ToPhone { mac: usize, session: SessionId, message: ControlMessage },
    ToMac { phone: usize, mac: String, message: ControlMessage },
}

struct World {
    macs: Vec<Mac>,
    phones: Vec<Phone>,
    now: f64,
    /// Every claim a Mac sent: (mac id, phone index), in order, with the
    /// index of the first streaming status that followed it.
    log: Vec<(String, usize, ControlMessage)>,
}

fn peer(phone: usize) -> SocketAddr {
    SocketAddr::from((Ipv4Addr::new(10, 0, 0, 20 + phone as u8), 50_000))
}

impl World {
    fn new(mac_names: &[&str], phone_receivers: &[&str]) -> Self {
        let macs = mac_names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                let id = format!("MAC-{i}");
                let identity = SenderIdentity { source_id: id.clone(), name: (*name).into(), output_device_name: None };
                Mac { id, name: (*name).into(), controller: SenderController::new(identity, None, StreamQuality::Opus96, 0.0) }
            })
            .collect();
        let phones = phone_receivers
            .iter()
            .enumerate()
            .map(|(i, receiver)| Phone {
                hello: PhoneHello::new(format!("PHONE-{i}"), format!("Phone {i}"), *receiver),
                arbiter: SourceArbiter::new(),
                sessions: BTreeMap::new(),
                releases: BTreeMap::new(),
            })
            .collect();
        World { macs, phones, now: 0.0, log: Vec::new() }
    }

    fn mac(&self, id: &str) -> usize {
        self.macs.iter().position(|m| m.id == id).expect("known mac")
    }

    /// Every Mac sees `receivers` on Bonjour.
    fn browse_all(&mut self, receivers: &[&str]) {
        let names: Vec<String> = receivers.iter().map(|s| s.to_string()).collect();
        for mac in 0..self.macs.len() {
            let commands = self.macs[mac].controller.receivers_changed(&names, self.now);
            self.run(mac, commands);
        }
    }

    /// Phone `phone` opens a control session to Mac `mac` and says hello.
    fn join(&mut self, phone: usize, mac: usize) {
        let session = phone as SessionId + 1;
        let (id, name) = (self.macs[mac].id.clone(), self.macs[mac].name.clone());
        self.phones[phone].sessions.insert(id.clone(), session);
        self.phones[phone].arbiter.source_seen(&id, &name);
        self.phones[phone].arbiter.control_connected(&id);
        self.macs[mac].controller.session_opened(session, peer(phone));
        let hello = ControlMessage::Hello(self.phones[phone].hello.clone());
        let commands = self.macs[mac].controller.handle(session, hello, self.now);
        self.run(mac, commands);
    }

    fn run(&mut self, mac: usize, commands: Vec<SenderCommand>) {
        let mut queue: VecDeque<Wire> = commands
            .into_iter()
            .filter_map(|c| match c {
                SenderCommand::Send(session, message) => Some(Wire::ToPhone { mac, session, message }),
                SenderCommand::Close(_) => None,
            })
            .collect();
        while let Some(wire) = queue.pop_front() {
            match wire {
                Wire::ToPhone { mac, session, message } => {
                    let mac_id = self.macs[mac].id.clone();
                    let Some(phone) = self.phones.iter().position(|p| p.sessions.get(&mac_id) == Some(&session)) else {
                        continue;
                    };
                    self.log.push((mac_id.clone(), phone, message.clone()));
                    let effects = match message {
                        ControlMessage::Status(status) => self.phones[phone].arbiter.status_received(&mac_id, status),
                        ControlMessage::Claim => self.phones[phone].arbiter.claim_received(&mac_id),
                        _ => Vec::new(),
                    };
                    queue.extend(self.route(phone, effects));
                }
                Wire::ToMac { phone, mac, message } => {
                    let index = self.mac(&mac);
                    let session = self.phones[phone].sessions[&mac];
                    let commands = self.macs[index].controller.handle(session, message, self.now);
                    queue.extend(commands.into_iter().filter_map(|c| match c {
                        SenderCommand::Send(session, message) => Some(Wire::ToPhone { mac: index, session, message }),
                        SenderCommand::Close(_) => None,
                    }));
                }
            }
        }
    }

    fn route(&mut self, phone: usize, effects: Vec<Effect>) -> Vec<Wire> {
        effects
            .into_iter()
            .map(|Effect::Send { to, message }| {
                if matches!(message, ControlMessage::Release { .. } | ControlMessage::Disconnect) {
                    *self.phones[phone].releases.entry(to.clone()).or_default() += 1;
                }
                Wire::ToMac { phone, mac: to, message }
            })
            .collect()
    }

    /// A user action on the phone.
    fn phone_action(&mut self, phone: usize, action: impl FnOnce(&mut SourceArbiter) -> Vec<Effect>) {
        let effects = action(&mut self.phones[phone].arbiter);
        let wires = self.route(phone, effects);
        for wire in wires {
            if let Wire::ToMac { phone, mac, message } = wire {
                let index = self.mac(&mac);
                let session = self.phones[phone].sessions[&mac];
                let commands = self.macs[index].controller.handle(session, message, self.now);
                self.run(index, commands);
            }
        }
    }

    fn connect(&mut self, phone: usize, mac: usize) {
        let id = self.macs[mac].id.clone();
        self.phone_action(phone, |a| a.user_connect(&id));
    }

    fn tick(&mut self, seconds: f64) {
        let end = self.now + seconds;
        while self.now < end {
            self.now += 0.5;
            for mac in 0..self.macs.len() {
                let commands = self.macs[mac].controller.tick(self.now);
                self.run(mac, commands);
            }
        }
    }

    /// The Macs streaming to `phone`'s receiver.
    fn streamers(&self, phone: usize) -> Vec<String> {
        let target = ReceiverTarget::Service(self.phones[phone].hello.receiver_service.clone());
        self.macs.iter().filter(|m| m.controller.stream_target() == Some(&target)).map(|m| m.id.clone()).collect()
    }

    /// At most one Mac streams to each phone, and the phone's arbiter has
    /// that one active (or none when none streams).
    fn assert_consistent(&self, when: &str) {
        for phone in 0..self.phones.len() {
            let streamers = self.streamers(phone);
            assert!(streamers.len() <= 1, "{when}: phone {phone} gets audio from {streamers:?}");
            assert_eq!(
                self.phones[phone].arbiter.active_id().map(str::to_owned),
                streamers.first().cloned(),
                "{when}: phone {phone}'s arbiter disagrees"
            );
        }
    }

    fn last_status(&self, mac: usize, phone: usize) -> SourceStatus {
        let id = &self.macs[mac].id;
        self.log
            .iter()
            .rev()
            .find_map(|(m, p, message)| match message {
                ControlMessage::Status(status) if m == id && *p == phone => Some(status.clone()),
                _ => None,
            })
            .expect("a status was sent")
    }
}

const RECEIVER_A: &str = "Test Phone A K7Q2";
const RECEIVER_B: &str = "Test Phone B M3X9";

#[test]
fn two_senders_take_a_phone_over_from_each_other() {
    let mut world = World::new(&["Desk", "Laptop"], &[RECEIVER_A]);
    world.browse_all(&[RECEIVER_A, RECEIVER_B]);
    world.join(0, 0);
    world.join(0, 1);
    world.assert_consistent("after hello");
    assert!(world.streamers(0).is_empty(), "two receivers visible: nothing automatic");

    world.connect(0, 0);
    world.tick(3.0);
    world.assert_consistent("connect Desk");
    assert_eq!(world.streamers(0), ["MAC-0"]);

    // The phone picks the other computer: Desk is released by name.
    world.connect(0, 1);
    world.tick(3.0);
    world.assert_consistent("connect Laptop");
    assert_eq!(world.streamers(0), ["MAC-1"]);
    let desk = world.last_status(0, 0);
    assert_eq!(desk.used_by.as_deref(), Some("Laptop"));
    assert!(!desk.streaming_to_you);
    assert_eq!(desk.streaming_to, None);
    assert_eq!(desk.problem, None, "a release is not a problem");
    assert!(world.macs[0].controller.is_released());

    // "Resume streaming" on Desk: it streams again and claims the phone,
    // which releases Laptop.
    let commands = world.macs[0].controller.resume_after_release(world.now);
    let claim_at = commands.iter().position(|c| matches!(c, SenderCommand::Send(_, ControlMessage::Claim)));
    let streaming_status_at = commands.iter().position(
        |c| matches!(c, SenderCommand::Send(_, ControlMessage::Status(s)) if s.streaming_to_you),
    );
    assert!(claim_at.is_some() && claim_at < streaming_status_at, "the claim precedes the streaming status");
    world.run(0, commands);
    world.tick(3.0);
    world.assert_consistent("resume Desk");
    assert_eq!(world.streamers(0), ["MAC-0"]);
    assert_eq!(world.last_status(1, 0).used_by.as_deref(), Some("Desk"));
    assert_eq!(world.last_status(0, 0).used_by, None);

    // Disconnect from the phone: nobody streams, no "used by".
    world.phone_action(0, |a| a.user_disconnect("MAC-0"));
    world.tick(3.0);
    world.assert_consistent("disconnect");
    assert!(world.streamers(0).is_empty());
    assert_eq!(world.last_status(0, 0).used_by, None);

    let claims = world.log.iter().filter(|(_, _, m)| *m == ControlMessage::Claim).count();
    assert_eq!(claims, 1, "only the explicit resume claims");
}

/// A sender started while the phone plays another one picks the only
/// visible receiver by itself; the phone releases it once, and the
/// heartbeats that follow do not trigger more releases.
#[test]
fn an_automatically_started_sender_is_released_once_and_never_claims() {
    let mut world = World::new(&["Desk", "Laptop"], &[RECEIVER_A]);
    let desk_names = vec![RECEIVER_A.to_string(), RECEIVER_B.to_string()];
    let commands = world.macs[0].controller.receivers_changed(&desk_names, 0.0);
    world.run(0, commands);
    world.join(0, 0);
    world.connect(0, 0);
    world.tick(2.0);
    assert_eq!(world.streamers(0), ["MAC-0"]);

    // Laptop sees only this receiver and starts on its own.
    let commands = world.macs[1].controller.receivers_changed(&[RECEIVER_A.to_string()], world.now);
    world.run(1, commands);
    assert_eq!(world.macs[1].controller.stream_target(), Some(&ReceiverTarget::Service(RECEIVER_A.into())));
    world.join(0, 1);
    world.tick(20.0);
    world.assert_consistent("after the automatic start");
    assert_eq!(world.streamers(0), ["MAC-0"]);
    assert_eq!(world.phones[0].releases.get("MAC-1"), Some(&1));
    assert_eq!(world.last_status(1, 0).used_by.as_deref(), Some("Desk"));
    assert!(world.log.iter().all(|(_, _, m)| *m != ControlMessage::Claim), "a start never claims");
}

/// One sender, two phones: the newest connect wins; the other phone hears
/// it stopped and cannot stop the stream to the first.
#[test]
fn two_phones_share_one_sender_newest_connect_wins() {
    let mut world = World::new(&["Desk"], &[RECEIVER_A, RECEIVER_B]);
    world.browse_all(&[RECEIVER_A, RECEIVER_B]);
    world.join(0, 0);
    world.join(1, 0);
    world.connect(0, 0);
    world.tick(2.0);
    world.assert_consistent("phone 0 connects");
    assert_eq!(world.streamers(0), ["MAC-0"]);

    world.connect(1, 0);
    world.tick(2.0);
    world.assert_consistent("phone 1 connects");
    assert_eq!(world.streamers(1), ["MAC-0"]);
    assert!(world.streamers(0).is_empty());
    let to_phone_0 = world.last_status(0, 0);
    assert!(!to_phone_0.streaming_to_you);
    assert_eq!(to_phone_0.streaming_to.as_deref(), Some(RECEIVER_B));
    assert_eq!(to_phone_0.used_by, None, "the same computer, not a takeover");

    // Phone 0 disconnects: the stream to phone 1 keeps going.
    world.phone_action(0, |a| a.user_disconnect("MAC-0"));
    world.tick(2.0);
    world.assert_consistent("phone 0 disconnects");
    assert_eq!(world.streamers(1), ["MAC-0"]);
    // A release by phone 1 stops it.
    world.phone_action(1, |a| a.user_disconnect("MAC-0"));
    world.tick(2.0);
    world.assert_consistent("phone 1 disconnects");
    assert!(world.streamers(1).is_empty());
}

// MARK: - Internet mode

fn golden_quality_notes() -> Vec<Option<String>> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../bridge-core/tests/fixtures/swift_golden.json");
    let golden: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let wan = golden["proto"]["profiles"].as_array().unwrap().iter().find(|p| p["profile"] == 1).unwrap().clone();
    wan["qualityNotes"].as_array().unwrap().iter().map(|n| n.as_str().map(str::to_owned)).collect()
}

fn statuses(commands: &[SenderCommand]) -> Vec<SourceStatus> {
    commands
        .iter()
        .filter_map(|c| match c {
            SenderCommand::Send(_, ControlMessage::Status(s)) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn the_wan_link_sets_encoding_status_and_internet_quality_like_swift() {
    let notes = golden_quality_notes();
    let rung = |q: InternetQuality| InternetQuality::ALL.iter().position(|r| *r == q).unwrap();
    let identity = SenderIdentity { source_id: "SRC-WAN".into(), name: "Desk".into(), output_device_name: None };
    let mut c = SenderController::new(identity, None, StreamQuality::Opus192, 0.0);
    let mut hello = PhoneHello::new("P1", "Phone", RECEIVER_A);
    hello.tailnet_addresses = Some(vec!["100.64.0.20".into(), "10.0.0.20".into()]);
    c.session_opened(1, SocketAddr::from((Ipv4Addr::new(100, 64, 0, 20), 50_000)));
    c.handle(1, ControlMessage::Hello(hello), 0.0);
    assert_eq!(c.tailnet_addresses_for(RECEIVER_A), ["100.64.0.20"]);

    // Bonjour cannot see the phone (cellular), but its tailnet addresses
    // are known: connect streams.
    c.handle(1, ControlMessage::Connect, 0.1);
    assert_eq!(c.stream_target(), Some(&ReceiverTarget::Service(RECEIVER_A.into())));
    assert_eq!(c.encoding(), StreamEncoding::lan(StreamQuality::Opus192), "LAN until the link is decided");

    let wan = StreamLink { profile: StreamProfile::Wan, path: StreamPath::TailscaleDirect };
    let s = statuses(&c.set_link(wan, 0.2));
    assert_eq!(s.len(), 1);
    assert_eq!(s[0].profile, Some(StreamProfile::Wan));
    assert_eq!(s[0].path, Some(StreamPath::TailscaleDirect));
    assert_eq!(s[0].quality, StreamQuality::Opus192, "the LAN pick is still reported");
    assert_eq!(s[0].quality_note, notes[rung(InternetQuality::Standard)]);
    assert_eq!(c.encoding(), StreamEncoding::wan(InternetQuality::Standard));
    assert!(c.set_link(wan, 0.3).is_empty(), "unchanged link: nothing to send");

    let s = statuses(&c.handle(1, ControlMessage::SetInternetQuality(InternetQuality::Saver), 0.4));
    assert_eq!(s[0].internet_quality, Some(InternetQuality::Saver));
    assert_eq!(s[0].quality_note, notes[rung(InternetQuality::Saver)]);
    assert_eq!(c.encoding(), StreamEncoding::wan(InternetQuality::Saver));
    // A LAN pick on WAN changes the stored pick, not the encoding.
    c.handle(1, ControlMessage::SetQuality(StreamQuality::Pcm), 0.5);
    assert_eq!(c.encoding(), StreamEncoding::wan(InternetQuality::Saver));

    // Back on the LAN: the pick, no note.
    let s = statuses(&c.set_link(StreamLink::default(), 0.6));
    assert_eq!(s[0].profile, Some(StreamProfile::Lan));
    assert_eq!(s[0].path, Some(StreamPath::Local));
    assert_eq!(s[0].quality_note, None);
    assert_eq!(c.encoding(), StreamEncoding::lan(StreamQuality::Pcm));
}

#[test]
fn own_tailnet_addresses_reach_every_phone_and_a_tailnet_host_target_counts_as_that_phone() {
    let identity = SenderIdentity { source_id: "SRC-TS".into(), name: "Desk".into(), output_device_name: None };
    let mut c = SenderController::new(identity, None, StreamQuality::Opus192, 0.0);
    let mut hello = PhoneHello::new("P1", "Phone", RECEIVER_A);
    hello.tailnet_addresses = Some(vec!["100.64.0.20".into()]);
    c.session_opened(1, SocketAddr::from((Ipv4Addr::new(10, 0, 0, 20), 50_000)));
    let s = statuses(&c.handle(1, ControlMessage::Hello(hello), 0.0));
    assert_eq!(s[0].tailnet_addresses, None);
    let json = br#"{"BackendState":"Running","Self":{"TailscaleIPs":["100.64.0.1"]},"Peer":{}}"#;
    let status = TailscaleStatus::parse(json).unwrap();
    let s = statuses(&c.set_tailscale(TailscaleState::Running, Some(status.clone()), 0.1));
    assert_eq!(s.len(), 1, "forced to every phone");
    assert_eq!(s[0].tailnet_addresses.as_deref(), Some(&["100.64.0.1".to_string()][..]));
    assert!(statuses(&c.set_tailscale(TailscaleState::Running, Some(status), 0.2)).is_empty());

    // A chosen host that is the phone's tailnet address: streaming to it,
    // and that phone's release stops the stream.
    let s = statuses(&c.choose_host(Some("100.64.0.20"), 0.3));
    assert_eq!(c.stream_target(), Some(&ReceiverTarget::Host("100.64.0.20".into())));
    assert!(s[0].streaming_to_you);
    c.handle(1, ControlMessage::Release { by_name: "Laptop".into() }, 0.4);
    assert_eq!(c.stream_target(), None);
    assert_eq!(c.used_by(), Some("Laptop"));
}

/// "Resume streaming" after a release while a host (a phone's tailnet
/// address) is chosen: that phone is claimed, before the status that
/// reports the stream, as for a receiver-service target.
#[test]
fn resuming_a_chosen_host_claims_the_phone_owning_it() {
    let identity = SenderIdentity { source_id: "SRC-HOST".into(), name: "Desk".into(), output_device_name: None };
    let mut c = SenderController::new(identity, None, StreamQuality::Opus192, 0.0);
    let mut hello = PhoneHello::new("P1", "Phone", RECEIVER_A);
    hello.tailnet_addresses = Some(vec!["100.64.0.20".into()]);
    c.session_opened(1, SocketAddr::from((Ipv4Addr::new(100, 64, 0, 20), 50_000)));
    c.handle(1, ControlMessage::Hello(hello), 0.0);
    c.choose_host(Some("100.64.0.20"), 0.1);
    c.handle(1, ControlMessage::Release { by_name: "Laptop".into() }, 0.2);
    assert_eq!(c.stream_target(), None);

    let commands = c.resume_after_release(0.3);
    assert_eq!(c.stream_target(), Some(&ReceiverTarget::Host("100.64.0.20".into())));
    let claim_at = commands.iter().position(|m| matches!(m, SenderCommand::Send(1, ControlMessage::Claim)));
    let streaming_at = commands
        .iter()
        .position(|m| matches!(m, SenderCommand::Send(1, ControlMessage::Status(s)) if s.streaming_to_you));
    assert!(claim_at.is_some() && claim_at < streaming_at, "the claim precedes the streaming status: {commands:?}");
    let later = c.tick(1.0);
    assert!(!later.iter().any(|m| matches!(m, SenderCommand::Send(_, ControlMessage::Claim))), "claimed once");
}
