//! The client against the Mac side as it is: a `Node` with fake devices
//! over loopback TCP (pairing with the code, sessions, list, release,
//! report, take-back, what happens when the link drops or the Mac forgot
//! the phone), and against a "Mac" driven by hand over the in-memory
//! transport (what the client sends, one request at a time; a Mac that
//! does not answer; the probe after the app came back).

use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::super::node::Node;
use super::super::transport::memory_pair;
use super::super::{BoxedEntropy, EntropyFactory};
use super::*;
use crate::connection::LocalPeer;
use crate::device::{DeviceAddress, DeviceControl, DeviceError, DeviceInfo, DeviceKind, FakeDevices};
use crate::entropy::TestEntropy;
use crate::handoff::phone;
use crate::handoff::Outcome;
use crate::message::PROTOCOL_VERSION;
use crate::net::node::HandoffState;
use crate::net::node::NodeConfig;
use crate::net::runner::Plan;
use crate::store::{MemoryKeyStore, PairingKey};
use crate::supervisor::LinkStatus;
use crate::DeviceIds;

const MAC: PeerId = PeerId([0x10; 16]);
const OTHER_MAC: PeerId = PeerId([0x20; 16]);
const PHONE: PeerId = PeerId([0x30; 16]);
const OTHER: PeerId = PeerId([0x40; 16]);
const PHONES: DeviceAddress = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x02]);
const SPEAKER: DeviceAddress = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x03]);
const KEY: [u8; 32] = [7; 32];
const WAIT: Duration = Duration::from_secs(10);

fn headphones(connected: bool) -> DeviceInfo {
    DeviceInfo { address: PHONES, name: "Test Headphones".into(), kind: DeviceKind::Audio, paired: true, connected }
}

fn speaker(connected: bool) -> DeviceInfo {
    DeviceInfo { address: SPEAKER, name: "Test Speaker".into(), kind: DeviceKind::Audio, paired: true, connected }
}

/// Polls `f` until it holds or `WAIT` passes.
fn eventually(what: &str, f: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn entropy(seed: u64) -> EntropyFactory {
    let counter = Arc::new(AtomicU64::new(seed));
    Arc::new(move || Box::new(TestEntropy::new(counter.fetch_add(1, Ordering::SeqCst))) as BoxedEntropy)
}

/// Records what the client tells its listener.
#[derive(Default)]
struct Recorder {
    events: Mutex<Vec<ClientEvent>>,
}

impl ClientListener for Recorder {
    fn on_event(&self, event: ClientEvent) {
        self.events.lock().unwrap().push(event);
    }
}

impl Recorder {
    fn all(&self) -> Vec<ClientEvent> {
        self.events.lock().unwrap().clone()
    }
    /// The first event `pick` accepts, waiting for it.
    fn wait(&self, what: &str, pick: impl Fn(&ClientEvent) -> bool) -> ClientEvent {
        eventually(what, || self.all().iter().any(&pick));
        self.all().into_iter().find(|e| pick(e)).unwrap()
    }
}

fn is_state(event: &ClientEvent, state: ConnectionState) -> bool {
    matches!(event, ClientEvent::State(s) if *s == state)
}

fn is_event(seen: &ClientEvent, id: HandoffId, event: DeviceEvent) -> bool {
    matches!(seen, ClientEvent::DeviceEvent { id: i, event: e, .. } if *i == id && *e == event)
}

/// A listener that calls the client from its own callback.
struct CallingBack {
    client: OnceLock<Client>,
    result: Mutex<Option<Result<(), ClientError>>>,
}

impl ClientListener for CallingBack {
    fn on_event(&self, _event: ClientEvent) {
        if let Some(client) = self.client.get() {
            let mut result = self.result.lock().unwrap();
            if result.is_none() {
                *result = Some(client.list_devices());
            }
        }
    }
}

struct MacSide {
    node: Node,
    devices: Arc<FakeDevices>,
    store: Arc<MemoryKeyStore>,
    address: SocketAddr,
}

impl MacSide {
    fn addr(&self) -> Vec<SocketAddr> {
        vec![self.address]
    }
    fn online(&self) -> bool {
        self.node.snapshot().peers.iter().any(|p| p.id == PHONE && p.link == LinkStatus::Online)
    }
    fn outcome(&self, id: HandoffId) -> Option<phone::Outcome> {
        self.node.snapshot().phone_handoffs.iter().find(|h| h.id == id).and_then(|h| h.outcome)
    }
}

/// A Mac's node on `listener` (a port chosen here, so a second node can
/// take the same port): `control` is its Bluetooth (the tests wrap
/// `devices` to slow or fail calls), `peers` the phones it knows.
fn mac_on(
    listener: TcpListener,
    id: PeerId,
    name: &str,
    control: Arc<dyn DeviceControl>,
    devices: Arc<FakeDevices>,
    peers: Vec<PeerRecord>,
    max_version: u8,
) -> MacSide {
    let address = listener.local_addr().unwrap();
    let store = Arc::new(MemoryKeyStore::new());
    for peer in peers {
        store.put_peer(&peer).unwrap();
    }
    let mut local = LocalPeer::new(id, name);
    local.max_version = max_version;
    let mut cfg = NodeConfig::new(store.clone(), control, local, entropy(u64::from(id.0[0]) * 1_000_000));
    // Fast retries and pings: a phone that did not answer them would lose
    // the link after three seconds.
    cfg.policy = ReconnectPolicy {
        first_retry_ms: 50,
        max_retry_ms: 400,
        higher_id_grace_ms: 300,
        ping_interval_ms: 300,
        dead_after_ms: 3_000,
    };
    cfg.phone_timings = phone::Timings { hold_off_ms: 800, poll_ms: 50 };
    cfg.refresh_ms = 200;
    cfg.tick_ms = 10;
    let node = Node::start(cfg, listener).unwrap();
    MacSide { node, devices, store, address }
}

fn plain(devices: Vec<DeviceInfo>) -> (Arc<dyn DeviceControl>, Arc<FakeDevices>) {
    let fake = Arc::new(FakeDevices::new(devices));
    (fake.clone(), fake)
}

fn mac(devices: Vec<DeviceInfo>) -> MacSide {
    let (control, fake) = plain(devices);
    mac_on(TcpListener::bind("127.0.0.1:0").unwrap(), MAC, "Laptop", control, fake, vec![], PROTOCOL_VERSION)
}

/// A phone that knows the Mac under `KEY`, and the Mac that knows the
/// phone (on `listener`, a port the test chose).
fn pre_paired_on(
    listener: TcpListener,
    devices: Vec<DeviceInfo>,
    max_version: u8,
) -> (MacSide, Arc<MemoryKeyStore>, PairingKey) {
    let key = PairingKey(KEY);
    let phone_record = PeerRecord { id: PHONE, name: "iPhone".into(), key: key.clone() };
    let (control, fake) = plain(devices);
    let side = mac_on(listener, MAC, "Laptop", control, fake, vec![phone_record], max_version);
    let store = Arc::new(MemoryKeyStore::new());
    store.put_peer(&PeerRecord { id: MAC, name: "Laptop".into(), key: key.clone() }).unwrap();
    (side, store, key)
}

fn pre_paired(devices: Vec<DeviceInfo>, max_version: u8) -> (MacSide, Arc<MemoryKeyStore>, PairingKey) {
    pre_paired_on(TcpListener::bind("127.0.0.1:0").unwrap(), devices, max_version)
}

fn phone_config(store: Arc<MemoryKeyStore>, seed: u64) -> ClientConfig {
    let mut cfg = ClientConfig::new(store, LocalPeer::new(PHONE, "iPhone"), entropy(seed));
    cfg.policy = ReconnectPolicy {
        first_retry_ms: 50,
        max_retry_ms: 400,
        higher_id_grace_ms: 0,
        ping_interval_ms: 300,
        dead_after_ms: 3_000,
    };
    cfg.connect_wait_ms = 3_000;
    cfg.answer_wait_ms = 5_000;
    cfg.probe_wait_ms = 600;
    cfg.tick_ms = 10;
    cfg
}

fn phone(store: Arc<MemoryKeyStore>, seed: u64) -> (Client, Arc<Recorder>) {
    let recorder = Arc::new(Recorder::default());
    let client = Client::start(phone_config(store, seed), Some(recorder.clone())).unwrap();
    (client, recorder)
}

/// A phone paired with nothing, and its store.
fn unpaired() -> (Client, Arc<Recorder>, Arc<MemoryKeyStore>) {
    let store = Arc::new(MemoryKeyStore::new());
    let (client, recorder) = phone(store.clone(), 1);
    (client, recorder, store)
}

fn id_of(key: &PairingKey, address: DeviceAddress) -> DeviceId {
    DeviceIds::new(key).id(address)
}

/// The test as the Mac, over the in-memory transport: reads what the
/// client sends and answers by hand.
struct RawMac {
    link: Link,
}

/// A phone with a session to a Mac the test drives. The phone is patient
/// (it does not ping or drop a link the test leaves unanswered), gives the
/// Mac a second to answer a request, and a call a minute to wait for its
/// answer.
fn raw_mac() -> (Client, Arc<Recorder>, RawMac, PairingKey) {
    raw_mac_with(60_000, 1_000)
}

fn raw_mac_with(patience_ms: u64, answer_wait_ms: u64) -> (Client, Arc<Recorder>, RawMac, PairingKey) {
    let key = PairingKey([9; 32]);
    let store = Arc::new(MemoryKeyStore::new());
    store.put_peer(&PeerRecord { id: MAC, name: "Laptop".into(), key: key.clone() }).unwrap();
    let mut cfg = phone_config(store, 77);
    cfg.policy = ReconnectPolicy {
        first_retry_ms: 50,
        max_retry_ms: 400,
        higher_id_grace_ms: 0,
        ping_interval_ms: 100_000,
        dead_after_ms: 300_000,
    };
    cfg.answer_wait_ms = answer_wait_ms;
    cfg.patience_ms = patience_ms;
    let recorder = Arc::new(Recorder::default());
    let client = Client::start(cfg, Some(recorder.clone())).unwrap();
    let (from_phone, to_mac) = memory_pair();
    let dialer = client.clone();
    let joining = std::thread::spawn(move || dialer.connect_over(Box::new(from_phone)));
    let known = vec![PeerRecord { id: PHONE, name: "iPhone".into(), key: key.clone() }];
    let mut link = Link::start(
        Box::new(to_mac),
        LocalPeer::new(MAC, "Laptop"),
        Mode::Responder { window: None, known },
        Box::new(TestEntropy::new(78)),
    )
    .unwrap();
    link.establish(WAIT).unwrap();
    joining.join().unwrap().unwrap();
    eventually("online", || client.snapshot().link == ConnectionState::Online { version: PROTOCOL_VERSION });
    (client, recorder, RawMac { link }, key)
}

impl RawMac {
    /// The next message of the client; `Ping`s are answered on the way.
    fn read(&mut self, timeout: Duration) -> Option<Message> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.next(deadline.saturating_duration_since(Instant::now())).ok()? {
                Some(Message::Ping { token }) => {
                    self.link.send(&Message::Pong { token }).unwrap();
                }
                other => return other,
            }
        }
    }

    /// The next message of the client, whatever it is.
    fn next(&mut self, timeout: Duration) -> Result<Option<Message>, String> {
        self.link.recv(timeout)
    }

    /// Whether the client's end closed (it sends `Bye`, then closes).
    fn closed(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            match self.link.recv(Duration::from_millis(50)) {
                Ok(Some(Message::Bye)) => return true,
                Ok(Some(_)) => continue,
                Ok(None) => continue,
                Err(_) => return true,
            }
        }
        false
    }
}

#[test]
fn pairs_with_the_code_and_keeps_the_pairing_link_as_the_first_session() {
    let mac = mac(vec![headphones(true)]);
    let (client, recorder, store) = unpaired();
    assert_eq!(
        client.snapshot(),
        ClientSnapshot {
            link: ConnectionState::NotPaired,
            mac: None,
            devices: vec![],
            devices_problem: None,
            last_error: None
        }
    );
    assert_eq!(client.list_devices(), Err(ClientError::NotPaired));
    recorder.wait("not paired", |e| is_state(e, ConnectionState::NotPaired));
    assert_eq!(recorder.all(), vec![ClientEvent::State(ConnectionState::NotPaired)]);

    let code = mac.node.open_pairing();
    let peer = client.pair(&mac.addr(), &code).unwrap();
    assert_eq!((peer.id, peer.name.as_str()), (MAC, "Laptop"));
    recorder.wait("online", |e| is_state(e, ConnectionState::Online { version: PROTOCOL_VERSION }));
    assert_eq!(client.snapshot().link, ConnectionState::Online { version: PROTOCOL_VERSION });
    assert_eq!(client.mac().as_ref().map(|m| m.id), Some(MAC));
    let saved = store.peers().unwrap();
    assert_eq!((saved.len(), saved[0].id), (1, MAC));
    // The key is the one the Mac saved.
    assert_eq!(saved[0].key, mac.store.peers().unwrap()[0].key);
    eventually("online on the Mac", || mac.online());
    assert!(mac.node.snapshot().pairing.is_none(), "the code is used up");
    client.shutdown();
    eventually("off the Mac", || !mac.online());
    assert_eq!(client.list_devices(), Err(ClientError::Stopped));
    mac.node.shutdown();
}

#[test]
fn a_wrong_code_is_refused_and_nothing_is_paired() {
    let mac = mac(vec![headphones(true)]);
    let (client, recorder, store) = unpaired();
    assert_eq!(client.pair(&mac.addr(), "12 34"), Err(ClientError::BadCodeText));
    mac.node.open_pairing();
    assert_eq!(client.pair(&mac.addr(), "000000"), Err(ClientError::Refused(Reason::BadCode)));
    assert!(store.peers().unwrap().is_empty());
    assert_eq!(client.snapshot().link, ConnectionState::NotPaired);
    assert!(recorder.all().iter().all(|e| is_state(e, ConnectionState::NotPaired)));
    // The window was open, the attempt burned its code: a second try finds none.
    assert_eq!(client.pair(&mac.addr(), "111111"), Err(ClientError::Refused(Reason::NotPairing)));
    // Without a window at all.
    mac.node.close_pairing();
    assert_eq!(client.pair(&mac.addr(), "222222"), Err(ClientError::Refused(Reason::NotPairing)));
    // Nothing there.
    let dead = vec![SocketAddr::from(([127, 0, 0, 1], 1))];
    assert!(matches!(client.pair(&dead, "333333"), Err(ClientError::Unreachable(_))));
    assert!(matches!(client.pair(&[], "444444"), Err(ClientError::Unreachable(_))));
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn a_paired_phone_opens_a_session_and_lists_the_devices_by_opaque_id() {
    let (mac, store, key) = pre_paired(vec![headphones(true), speaker(false)], PROTOCOL_VERSION);
    let (client, recorder) = phone(store, 2);
    assert_eq!(client.snapshot().link, ConnectionState::NotFound);
    client.set_addresses(mac.addr());
    let online = ConnectionState::Online { version: PROTOCOL_VERSION };
    recorder.wait("online", |e| is_state(e, online));
    assert_eq!(
        recorder.all(),
        vec![
            ClientEvent::State(ConnectionState::NotFound),
            ClientEvent::State(ConnectionState::Connecting),
            ClientEvent::State(online)
        ]
    );
    eventually("seen on the Mac", || mac.online());

    client.list_devices().unwrap();
    let ClientEvent::Devices { problem, devices } =
        recorder.wait("the list", |e| matches!(e, ClientEvent::Devices { .. }))
    else {
        panic!()
    };
    assert_eq!(problem, None);
    assert_eq!(
        devices,
        vec![
            DeviceEntry {
                id: id_of(&key, PHONES),
                name: "Test Headphones".into(),
                kind: DeviceKind::Audio,
                connected: true
            },
            DeviceEntry {
                id: id_of(&key, SPEAKER),
                name: "Test Speaker".into(),
                kind: DeviceKind::Audio,
                connected: false
            },
        ]
    );
    // No address in what the list prints.
    assert!(!format!("{devices:?}").contains("00:00:5e"), "{devices:?}");
    assert_eq!(client.snapshot().devices, devices);
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn a_release_reports_its_progress_and_the_got_report_ends_it_as_moved() {
    let (mac, store, key) = pre_paired(vec![headphones(true)], PROTOCOL_VERSION);
    let (client, recorder) = phone(store, 3);
    client.set_addresses(mac.addr());
    recorder.wait("online", |e| is_state(e, ConnectionState::Online { version: PROTOCOL_VERSION }));

    let device = id_of(&key, PHONES);
    let id = client.release(device).unwrap();
    recorder.wait("released", |e| is_event(e, id, DeviceEvent::Released));
    assert!(!mac.devices.is_connected(PHONES), "the Mac let go");
    assert_eq!(mac.outcome(id), None, "the hold-off runs until the phone reports");
    client.report(id, device, true).unwrap();
    eventually("moved", || mac.outcome(id) == Some(phone::Outcome::MovedToPeer));
    assert_eq!(
        recorder.all().iter().filter(|e| matches!(e, ClientEvent::DeviceEvent { .. })).count(),
        1,
        "nothing follows a got report"
    );
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn headphones_that_snap_back_are_kept_away_until_the_phone_has_them() {
    // The headphones page the Mac again 150 ms after the release; the Mac
    // sends them away once more, and the phone's report ends it.
    let fake = Arc::new(FakeDevices::new([headphones(true)]));
    let control = Arc::new(SnapBack { inner: fake.clone(), snaps: AtomicU64::new(0) });
    let phone_record = PeerRecord { id: PHONE, name: "iPhone".into(), key: PairingKey(KEY) };
    let mac = mac_on(
        TcpListener::bind("127.0.0.1:0").unwrap(),
        MAC,
        "Laptop",
        control,
        fake,
        vec![phone_record],
        PROTOCOL_VERSION,
    );
    let store = Arc::new(MemoryKeyStore::new());
    store.put_peer(&PeerRecord { id: MAC, name: "Laptop".into(), key: PairingKey(KEY) }).unwrap();
    let (client, recorder) = phone(store, 4);
    client.set_addresses(mac.addr());
    recorder.wait("online", |e| is_state(e, ConnectionState::Online { version: PROTOCOL_VERSION }));

    let device = id_of(&PairingKey(KEY), PHONES);
    let id = client.release(device).unwrap();
    recorder.wait("kept away", |e| is_event(e, id, DeviceEvent::KeptAway));
    eventually("disconnected again", || !mac.devices.is_connected(PHONES));
    client.report(id, device, true).unwrap();
    eventually("moved", || mac.outcome(id) == Some(phone::Outcome::MovedToPeer));
    let events: Vec<_> = recorder
        .all()
        .iter()
        .filter_map(|e| match e {
            ClientEvent::DeviceEvent { event, .. } => Some(*event),
            _ => None,
        })
        .collect();
    assert_eq!(events, vec![DeviceEvent::Released, DeviceEvent::KeptAway]);
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn a_release_the_phone_never_reports_ends_with_the_window() {
    let (mac, store, key) = pre_paired(vec![headphones(true)], PROTOCOL_VERSION);
    let (client, recorder) = phone(store, 5);
    client.set_addresses(mac.addr());
    recorder.wait("online", |e| is_state(e, ConnectionState::Online { version: PROTOCOL_VERSION }));
    let id = client.release(id_of(&key, PHONES)).unwrap();
    recorder.wait("the window over", |e| is_event(e, id, DeviceEvent::HoldOffEnded));
    eventually("released, not confirmed", || mac.outcome(id) == Some(phone::Outcome::Released));
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn a_give_up_report_puts_the_device_back_on_the_mac() {
    let (mac, store, key) = pre_paired(vec![headphones(true)], PROTOCOL_VERSION);
    let (client, recorder) = phone(store, 6);
    client.set_addresses(mac.addr());
    recorder.wait("online", |e| is_state(e, ConnectionState::Online { version: PROTOCOL_VERSION }));
    let device = id_of(&key, PHONES);
    let id = client.release(device).unwrap();
    recorder.wait("released", |e| is_event(e, id, DeviceEvent::Released));
    client.report(id, device, false).unwrap();
    recorder.wait("back on the Mac", |e| is_event(e, id, DeviceEvent::BackOnMac));
    assert!(mac.devices.is_connected(PHONES));
    eventually("back here", || mac.outcome(id) == Some(phone::Outcome::BackHere));
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn a_take_back_connects_the_device_on_the_mac() {
    let (mac, store, key) = pre_paired(vec![headphones(false)], PROTOCOL_VERSION);
    let (client, recorder) = phone(store, 7);
    client.set_addresses(mac.addr());
    recorder.wait("online", |e| is_state(e, ConnectionState::Online { version: PROTOCOL_VERSION }));
    let id = client.take_back(id_of(&key, PHONES)).unwrap();
    recorder.wait("connected", |e| is_event(e, id, DeviceEvent::Connected));
    assert!(mac.devices.is_connected(PHONES));
    // An id the Mac cannot name.
    let unknown = client.take_back(DeviceId([0xee; 16])).unwrap();
    let ClientEvent::DeviceEvent { event, reason, .. } =
        recorder.wait("unknown", |e| is_event(e, unknown, DeviceEvent::Failed))
    else {
        panic!()
    };
    assert_eq!((event, reason), (DeviceEvent::Failed, Some(Reason::UnknownDevice)));
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn the_phone_answers_the_mac_pings_and_questions() {
    let (mac, store, _key) = pre_paired(vec![headphones(true)], PROTOCOL_VERSION);
    let (client, recorder) = phone(store, 8);
    client.set_addresses(mac.addr());
    recorder.wait("online", |e| is_state(e, ConnectionState::Online { version: PROTOCOL_VERSION }));
    // The Mac pings after 300 ms of silence and drops a link after 3 s.
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(mac.online(), "the pings were answered");
    assert_eq!(client.snapshot().link, ConnectionState::Online { version: PROTOCOL_VERSION });
    // A Mac-to-Mac handoff toward the phone asks by id first: the phone
    // has no devices, so nothing is sent away and no address leaves.
    let handoff = mac.node.start_handoff(PHONE, PHONES, Plan::Give).unwrap();
    let done = mac.node.wait_handoff(handoff, WAIT).unwrap();
    assert_eq!(done.state, HandoffState::Done(Outcome::Refused(Reason::NotPaired)));
    assert!(mac.devices.is_connected(PHONES));
    assert!(recorder.all().iter().all(|e| !matches!(e, ClientEvent::DeviceEvent { .. } | ClientEvent::Devices { .. })));
    assert!(mac.devices.calls().is_empty(), "no Bluetooth call was made");
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn requests_go_out_one_at_a_time_with_fresh_ids() {
    let (client, _recorder, mut raw, key) = raw_mac();
    let headphones_id = id_of(&key, PHONES);
    let speaker_id = id_of(&key, SPEAKER);
    let first = client.release(headphones_id).unwrap();
    assert_eq!(raw.read(Duration::from_millis(500)), Some(Message::ReleaseToMe { id: first, device: headphones_id }));

    // The next request waits until the Mac answered the first.
    let dialer = client.clone();
    let second = std::thread::spawn(move || dialer.release(speaker_id));
    std::thread::sleep(Duration::from_millis(400));
    assert!(!second.is_finished(), "one request at a time");
    assert_eq!(raw.read(Duration::from_millis(200)), None, "nothing but the first was sent");

    raw.link
        .send(&Message::DeviceEvent { id: first, device: headphones_id, event: DeviceEvent::Released, reason: None })
        .unwrap();
    let second_id = second.join().unwrap().unwrap();
    assert_ne!(first, second_id, "a fresh id per request");
    assert_eq!(
        raw.read(Duration::from_millis(2_000)),
        Some(Message::ReleaseToMe { id: second_id, device: speaker_id })
    );

    // A report does not wait behind a request.
    let dialer = client.clone();
    let _third = std::thread::spawn(move || dialer.take_back(headphones_id));
    std::thread::sleep(Duration::from_millis(300));
    client.report(second_id, speaker_id, false).unwrap();
    let mut saw_report = false;
    let mut saw_third = None;
    let deadline = Instant::now() + Duration::from_secs(2);
    while saw_third.is_none() && Instant::now() < deadline {
        match raw.read(Duration::from_millis(200)) {
            Some(Message::ReleaseReport { id, device, got }) => {
                assert_eq!((id, device, got), (second_id, speaker_id, false));
                assert!(saw_third.is_none(), "the report went ahead of the waiting request");
                saw_report = true;
            }
            Some(Message::ConnectThere { id, device }) => saw_third = Some((id, device)),
            None => continue,
            other => panic!("unexpected: {other:?}"),
        }
    }
    assert!(saw_report);
    let (third_id, _) = saw_third.unwrap();
    assert_ne!(third_id, first);
    assert_ne!(third_id, second_id);
    client.shutdown();
}

#[test]
fn a_request_the_mac_does_not_answer_is_reported_and_its_late_answer_still_comes() {
    let (client, recorder, mut raw, key) = raw_mac();
    let device = id_of(&key, PHONES);
    client.list_devices().unwrap();
    assert_eq!(raw.read(Duration::from_millis(500)), Some(Message::DeviceList));
    recorder.wait("the list unanswered", |e| *e == ClientEvent::Unanswered(Request::List));
    // The Mac's answer, late, is still delivered.
    let devices =
        vec![DeviceEntry { id: device, name: "Test Headphones".into(), kind: DeviceKind::Audio, connected: true }];
    raw.link.send(&Message::Devices { problem: None, devices: devices.clone() }).unwrap();
    assert_eq!(
        recorder.wait("the late list", |e| matches!(e, ClientEvent::Devices { .. })),
        ClientEvent::Devices { problem: None, devices }
    );

    let id = client.release(device).unwrap();
    assert_eq!(raw.read(Duration::from_millis(500)), Some(Message::ReleaseToMe { id, device }));
    let unanswered = ClientEvent::Unanswered(Request::Release { id, device });
    assert_eq!(recorder.wait("the release unanswered", |e| *e == unanswered), unanswered);
    // It may still run on the Mac: its events follow.
    raw.link.send(&Message::DeviceEvent { id, device, event: DeviceEvent::Released, reason: None }).unwrap();
    recorder.wait("released after all", |e| is_event(e, id, DeviceEvent::Released));
    // A list the Mac could not read says so.
    raw.link.send(&Message::Devices { problem: Some(Reason::DeviceError), devices: vec![] }).unwrap();
    recorder.wait(
        "the problem",
        |e| matches!(e, ClientEvent::Devices { problem: Some(Reason::DeviceError), devices } if devices.is_empty()),
    );
    assert_eq!(client.snapshot().devices_problem, Some(Reason::DeviceError));
    client.shutdown();
}

#[test]
fn the_link_dropping_makes_the_client_dial_again() {
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))).unwrap();
    let (mac, store, key) = pre_paired_on(listener, vec![headphones(true)], PROTOCOL_VERSION);
    let (client, recorder) = phone(store, 9);
    client.set_addresses(mac.addr());
    let online = ConnectionState::Online { version: PROTOCOL_VERSION };
    recorder.wait("online", |e| is_state(e, online));
    let _ = listener;

    // The Mac app quits: its end of the link closes.
    mac.node.shutdown();
    eventually("connecting", || client.snapshot().link == ConnectionState::Connecting);
    // (the earlier `Connecting` of the first dial is in the events too)
    assert!(recorder.all().iter().any(|e| is_state(e, ConnectionState::Online { version: PROTOCOL_VERSION })));

    // A request meanwhile waits for the Mac; it fails once its wait is over.
    let failed = client.release(id_of(&key, PHONES));
    assert_eq!(failed, Err(ClientError::NotConnected));

    // The Mac app starts again on the same port: the client comes back.
    let (control, fake) = plain(vec![headphones(true)]);
    let again = mac_on(
        TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], port))).unwrap(),
        MAC,
        "Laptop",
        control,
        fake,
        vec![PeerRecord { id: PHONE, name: "iPhone".into(), key }],
        PROTOCOL_VERSION,
    );
    eventually("online again", || client.snapshot().link == online);
    eventually("seen again on the Mac", || {
        again.node.snapshot().peers.iter().any(|p| p.id == PHONE && p.link == LinkStatus::Online)
    });
    client.list_devices().unwrap();
    recorder.wait("the list", |e| matches!(e, ClientEvent::Devices { devices, .. } if devices.len() == 1));
    let states: Vec<_> = recorder
        .all()
        .iter()
        .filter_map(|e| match e {
            ClientEvent::State(s) => Some(*s),
            _ => None,
        })
        .collect();
    assert_eq!(
        states,
        vec![ConnectionState::NotFound, ConnectionState::Connecting, online, ConnectionState::Connecting, online],
        "one drop, one redial"
    );
    client.shutdown();
    again.node.shutdown();
}

#[test]
fn a_phone_the_mac_forgot_is_told_so_until_it_pairs_again() {
    let (mac, store, key) = pre_paired(vec![headphones(true)], PROTOCOL_VERSION);
    let (client, recorder) = phone(store.clone(), 10);
    client.set_addresses(mac.addr());
    recorder.wait("online", |e| is_state(e, ConnectionState::Online { version: PROTOCOL_VERSION }));
    mac.node.forget(PHONE).unwrap();
    recorder.wait("forgotten", |e| is_state(e, ConnectionState::Forgotten));
    assert_eq!(
        client.snapshot().mac.map(|m| m.id),
        Some(MAC),
        "the phone keeps its record until the user forgets the Mac"
    );
    assert_eq!(client.list_devices(), Err(ClientError::Refused(Reason::NotPaired)));
    assert_eq!(client.release(id_of(&key, PHONES)), Err(ClientError::Refused(Reason::NotPaired)));
    // The same addresses go and come again from discovery: nothing is dialed.
    let dials = || recorder.events.lock().unwrap().iter().filter(|e| is_state(e, ConnectionState::Connecting)).count();
    let before = dials();
    client.set_addresses(vec![]);
    client.set_addresses(mac.addr());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(client.snapshot().link, ConnectionState::Forgotten);
    assert_eq!(dials(), before, "the Mac that forgot the phone is not dialed again at the same address");

    // The Mac shows a code again: pairing replaces the stale record.
    let code = mac.node.open_pairing();
    client.pair(&mac.addr(), &code).unwrap();
    eventually("online again", || client.snapshot().link == ConnectionState::Online { version: PROTOCOL_VERSION });
    eventually("online on the Mac again", || mac.online());
    assert_eq!(store.peers().unwrap().len(), 1);
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn forget_closes_the_session_and_removes_the_pairing() {
    let (mac, store, key) = pre_paired(vec![headphones(true)], PROTOCOL_VERSION);
    let (client, recorder) = phone(store.clone(), 11);
    client.set_addresses(mac.addr());
    recorder.wait("online", |e| is_state(e, ConnectionState::Online { version: PROTOCOL_VERSION }));
    client.forget().unwrap();
    // Right after `forget` returns, a request sees "not paired" (not the
    // session that just ended, which would make it wait and fail later).
    let asked = Instant::now();
    assert_eq!(client.list_devices(), Err(ClientError::NotPaired));
    assert!(asked.elapsed() < Duration::from_millis(500), "refused at once");
    assert!(store.peers().unwrap().is_empty());
    assert_eq!(
        client.snapshot(),
        ClientSnapshot {
            link: ConnectionState::NotPaired,
            mac: None,
            devices: vec![],
            devices_problem: None,
            last_error: None
        }
    );
    recorder.wait("not paired", |e| is_state(e, ConnectionState::NotPaired));
    eventually("off the Mac", || !mac.online());
    assert_eq!(client.list_devices(), Err(ClientError::NotPaired));
    assert_eq!(mac.store.peers().unwrap().len(), 1, "the Mac keeps its record until it forgets the phone");
    let _ = key;
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn pairing_with_another_mac_replaces_the_first() {
    let first = mac(vec![headphones(true)]);
    let (second_control, second_fake) = plain(vec![speaker(true)]);
    let second = mac_on(
        TcpListener::bind("127.0.0.1:0").unwrap(),
        OTHER_MAC,
        "Studio",
        second_control,
        second_fake,
        vec![],
        PROTOCOL_VERSION,
    );
    let (client, recorder, store) = unpaired();
    client.pair(&first.addr(), &first.node.open_pairing()).unwrap();
    recorder.wait("online with the first", |e| is_state(e, ConnectionState::Online { version: PROTOCOL_VERSION }));
    client.pair(&second.addr(), &second.node.open_pairing()).unwrap();
    let peers = store.peers().unwrap();
    assert_eq!(peers.len(), 1);
    assert_eq!((peers[0].id, peers[0].name.as_str()), (OTHER_MAC, "Studio"));
    assert_eq!(client.mac().map(|m| m.name), Some("Studio".into()));
    eventually("off the first Mac", || first.node.snapshot().peers.iter().all(|p| p.link != LinkStatus::Online));
    eventually("on the second Mac", || {
        second.node.snapshot().peers.iter().any(|p| p.id == PHONE && p.link == LinkStatus::Online)
    });
    client.shutdown();
    first.node.shutdown();
    second.node.shutdown();
}

#[test]
fn a_version_1_mac_gets_no_request_of_the_phone_handoff() {
    let (mac, store, key) = pre_paired(vec![headphones(true)], 1);
    let (client, recorder) = phone(store, 12);
    client.set_addresses(mac.addr());
    recorder.wait("online at version 1", |e| is_state(e, ConnectionState::Online { version: 1 }));
    assert_eq!(client.list_devices(), Err(ClientError::NeedsUpdate { version: 1 }));
    assert_eq!(client.release(id_of(&key, PHONES)), Err(ClientError::NeedsUpdate { version: 1 }));
    assert_eq!(client.take_back(id_of(&key, PHONES)), Err(ClientError::NeedsUpdate { version: 1 }));
    assert_eq!(
        client.report(HandoffId([1; 16]), id_of(&key, PHONES), true),
        Err(ClientError::NeedsUpdate { version: 1 })
    );
    assert!(mac.online(), "the session itself is fine");
    assert!(mac.node.snapshot().phone_handoffs.is_empty());
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn a_request_without_a_session_fails_once_its_wait_is_over() {
    let (mac, store, key) = pre_paired(vec![headphones(true)], PROTOCOL_VERSION);
    let (client, recorder) = phone(store, 13);
    // No address known: nothing to dial.
    let started = Instant::now();
    assert_eq!(client.list_devices(), Err(ClientError::NotConnected));
    assert!(started.elapsed() >= Duration::from_millis(2_900), "it waited for a session first");
    // An address nobody answers.
    client.set_addresses(vec![SocketAddr::from(([127, 0, 0, 1], 1))]);
    assert_eq!(client.release(id_of(&key, PHONES)), Err(ClientError::NotConnected));
    recorder.wait("connecting", |e| is_state(e, ConnectionState::Connecting));
    // Once the Mac is there the same call goes through.
    client.set_addresses(mac.addr());
    client.list_devices().unwrap();
    recorder.wait("the list", |e| matches!(e, ClientEvent::Devices { .. }));
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn more_requests_than_the_queue_holds_are_busy() {
    let (client, _recorder, mut raw, key) = raw_mac();
    // The first request is sent and waits for its answer; the others wait
    // for their turn behind it.
    client.release(id_of(&key, PHONES)).unwrap();
    assert!(matches!(raw.read(Duration::from_millis(500)), Some(Message::ReleaseToMe { .. })));
    let mut waiting = Vec::new();
    for n in 0..MAX_QUEUED {
        let dialer = client.clone();
        let device = DeviceId([n as u8 + 1; 16]);
        waiting.push(std::thread::spawn(move || dialer.take_back(device)));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(client.release(id_of(&key, PHONES)), Err(ClientError::Busy));
    client.shutdown();
    for thread in waiting {
        assert_eq!(thread.join().unwrap(), Err(ClientError::Stopped));
    }
}

#[test]
fn wake_probes_the_link_and_drops_one_the_mac_does_not_answer() {
    let (client, _recorder, mut raw, _key) = raw_mac();
    // The Mac answers: the link stays.
    client.wake();
    let Message::Ping { token } = raw.next(Duration::from_millis(2_000)).unwrap().unwrap() else { panic!("no probe") };
    raw.link.send(&Message::Pong { token }).unwrap();
    std::thread::sleep(Duration::from_millis(1_200));
    assert_eq!(client.snapshot().link, ConnectionState::Online { version: PROTOCOL_VERSION });
    assert!(matches!(raw.next(Duration::from_millis(300)), Ok(None)), "the link is still up and quiet");

    // The Mac went away without closing (the app was suspended): the
    // probe gets no answer, the link is dropped and the client dials again
    // (here: nothing to dial, so the Mac is "not found").
    client.wake();
    let probe = raw.next(Duration::from_millis(2_000));
    assert!(matches!(&probe, Ok(Some(Message::Ping { .. }))), "no probe: {probe:?}; {:?}", client.snapshot());
    assert!(raw.closed(Duration::from_secs(3)), "the client closed its end");
    // Not the recorder: it holds the NotFound from before the session, and
    // the snapshot takes the error at the end of the worker's turn, a
    // moment after the link closed.
    eventually("not found, with the reason", || {
        let snapshot = client.snapshot();
        snapshot.link == ConnectionState::NotFound
            && snapshot.last_error.as_deref().is_some_and(|e| e.contains("no answer"))
    });
    client.shutdown();
}

#[test]
fn shutdown_fails_what_waits_and_blocks_nothing() {
    let (stopped, _recorder, _store) = unpaired();
    stopped.shutdown();
    assert_eq!(stopped.list_devices(), Err(ClientError::Stopped));
    assert!(matches!(stopped.forget(), Err(ClientError::Stopped)));
    assert!(matches!(stopped.pair(&[], "123456"), Err(ClientError::Stopped)));
    stopped.shutdown();

    // From the listener's callback the blocking calls do not wait for
    // themselves.
    let (mac, store, _key) = pre_paired(vec![headphones(true)], PROTOCOL_VERSION);
    let callback = Arc::new(CallingBack { client: OnceLock::new(), result: Mutex::new(None) });
    let client = Client::start(phone_config(store, 14), Some(callback.clone())).unwrap();
    let _ = callback.client.set(client.clone());
    client.set_addresses(mac.addr());
    eventually("called back", || callback.result.lock().unwrap().is_some());
    assert_eq!(callback.result.lock().unwrap().clone(), Some(Err(ClientError::OnEventThread)));
    client.shutdown();
    mac.node.shutdown();
}

/// Headphones that page the Mac again shortly after they were let go.
struct SnapBack {
    inner: Arc<FakeDevices>,
    snaps: AtomicU64,
}

impl DeviceControl for SnapBack {
    fn paired_devices(&self) -> Result<Vec<DeviceInfo>, DeviceError> {
        self.inner.paired_devices()
    }
    fn device(&self, address: DeviceAddress) -> Result<DeviceInfo, DeviceError> {
        self.inner.device(address)
    }
    fn connect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        self.inner.connect(address)
    }
    fn disconnect(&self, address: DeviceAddress) -> Result<(), DeviceError> {
        let result = self.inner.disconnect(address);
        if result.is_ok() && self.snaps.fetch_add(1, Ordering::SeqCst) == 0 {
            let inner = Arc::clone(&self.inner);
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(150));
                let _ = inner.connect(address);
            });
        }
        result
    }
}

/// A link's `close_error`: why a handshake ended, in its structured form.
#[test]
fn a_link_keeps_why_its_handshake_failed() {
    let (to_responder, to_initiator) = memory_pair();
    let shown = OneTimeCode::parse("123456").unwrap();
    let typed = OneTimeCode::parse("654321").unwrap();
    let mut initiator = Link::start(
        Box::new(to_initiator),
        LocalPeer::new(PHONE, "iPhone"),
        Mode::PairInitiator { code: typed.clone() },
        Box::new(TestEntropy::new(21)),
    )
    .unwrap();
    assert_eq!(initiator.close_error(), None, "open");
    let mut responder = Link::start(
        Box::new(to_responder),
        LocalPeer::new(MAC, "Laptop"),
        Mode::Responder { window: Some(crate::pairing::PairingWindow::open(shown, 0)), known: vec![] },
        Box::new(TestEntropy::new(22)),
    )
    .unwrap();
    // Both sides pump at once, as two threads would.
    let (error_tx, error_rx) = std::sync::mpsc::channel();
    let answering = std::thread::spawn(move || {
        let error = responder.establish(WAIT).unwrap_err();
        let close_error = responder.close_error().cloned();
        let _ = error_tx.send(close_error);
        error
    });
    // The Mac noticed first and aborted; the phone reports that.
    assert_eq!(initiator.establish(WAIT).unwrap_err(), "peer aborted: wrong pairing code");
    assert_eq!(initiator.close_error(), Some(&Error::Aborted(Reason::BadCode)), "the Mac refused the code");
    assert_eq!(answering.join().unwrap(), "pairing failed: wrong code");
    assert_eq!(error_rx.recv().unwrap(), Some(Error::BadCode));

    // A peer that answers with `Abort` is reported as such.
    let (to_responder, to_initiator) = memory_pair();
    let record = PeerRecord { id: MAC, name: "Laptop".into(), key: PairingKey(KEY) };
    let mut initiator = Link::start(
        Box::new(to_initiator),
        LocalPeer::new(PHONE, "iPhone"),
        Mode::SessionInitiator { expected: record },
        Box::new(TestEntropy::new(23)),
    )
    .unwrap();
    let mut responder = Link::start(
        Box::new(to_responder),
        LocalPeer::new(MAC, "Laptop"),
        Mode::Responder { window: None, known: vec![] },
        Box::new(TestEntropy::new(24)),
    )
    .unwrap();
    let (error_tx, error_rx) = std::sync::mpsc::channel();
    let answering = std::thread::spawn(move || {
        let error = responder.establish(WAIT).unwrap_err();
        let _ = error_tx.send(responder.close_error().cloned());
        error
    });
    // The Mac sends its `Hello`, then the `Abort`, and closes. Whether the
    // phone still reads the `Abort` or only sees the close is a race; it
    // knows who answered either way.
    let error = initiator.establish(WAIT).unwrap_err();
    assert_eq!(initiator.peer_id(), Some(MAC), "the Mac said who it is");
    match initiator.close_error() {
        Some(Error::Aborted(Reason::NotPaired)) => assert_eq!(error, "peer aborted: not paired"),
        None => assert!(error.starts_with("send:") || error == "the peer closed the connection", "{error}"),
        other => panic!("unexpected: {other:?}"),
    }
    assert!(answering.join().unwrap().contains("not paired"));
    assert_eq!(error_rx.recv().unwrap(), Some(Error::Refused(Reason::NotPaired)));
    // Closed here: no error.
    initiator.close();
    let (a, b) = memory_pair();
    let mut a = Link::start(
        Box::new(a),
        LocalPeer::new(PHONE, "iPhone"),
        Mode::PairInitiator { code: typed },
        Box::new(TestEntropy::new(25)),
    )
    .unwrap();
    let _ = b;
    a.close();
    assert_eq!(a.close_error(), None);
}

/// A Mac the test drives, which then goes silent; the phone also knows
/// where a real Mac listens, for the dial that follows the drop.
#[test]
fn a_silent_mac_is_pinged_then_dropped_and_dialled_again() {
    let (mac, store, key) = pre_paired(vec![headphones(true)], PROTOCOL_VERSION);
    let mut cfg = phone_config(store, 31);
    cfg.policy = ReconnectPolicy {
        first_retry_ms: 50,
        max_retry_ms: 400,
        higher_id_grace_ms: 0,
        ping_interval_ms: 300,
        dead_after_ms: 1_000,
    };
    cfg.answer_wait_ms = 1_000;
    let recorder = Arc::new(Recorder::default());
    let client = Client::start(cfg, Some(recorder.clone())).unwrap();
    let (from_phone, to_mac) = memory_pair();
    let dialer = client.clone();
    let joining = std::thread::spawn(move || dialer.connect_over(Box::new(from_phone)));
    let known = vec![PeerRecord { id: PHONE, name: "iPhone".into(), key: key.clone() }];
    let mut raw = Link::start(
        Box::new(to_mac),
        LocalPeer::new(MAC, "Laptop"),
        Mode::Responder { window: None, known },
        Box::new(TestEntropy::new(32)),
    )
    .unwrap();
    raw.establish(WAIT).unwrap();
    joining.join().unwrap().unwrap();
    let online = ConnectionState::Online { version: PROTOCOL_VERSION };
    eventually("online over the test's link", || client.snapshot().link == online);
    // Where the real Mac listens: the dial after the drop.
    client.set_addresses(mac.addr());

    // The Mac goes quiet (asleep, or gone without closing the socket):
    // nothing is heard, so after the ping interval the phone pings...
    let probe = raw.recv(Duration::from_secs(3));
    assert!(
        matches!(&probe, Ok(Some(Message::Ping { .. }))),
        "the phone pings a quiet link: {probe:?} {:?}",
        client.snapshot()
    );
    // ...and gets no answer: after the dead interval the link is dropped,
    // and the Mac's address is dialled again.
    let deadline = Instant::now() + Duration::from_secs(4);
    loop {
        match raw.recv(Duration::from_millis(100)) {
            Ok(Some(Message::Bye)) | Err(_) => break,
            Ok(Some(_)) => continue,
            Ok(None) => {}
        }
        assert!(Instant::now() < deadline, "the client did not close the silent link");
    }
    recorder.wait("connecting", |e| is_state(e, ConnectionState::Connecting));
    eventually("online on the Mac", || mac.online() && client.snapshot().link == online);
    // That link is alive: the Mac's pings are answered and it stays.
    std::thread::sleep(Duration::from_millis(1_500));
    assert!(client.snapshot().link == online && mac.online());
    client.shutdown();
    mac.node.shutdown();
}

#[test]
fn a_list_asked_while_one_waits_is_answered_with_that_one() {
    let (client, recorder, mut raw, _key) = raw_mac();
    client.list_devices().unwrap();
    assert_eq!(raw.read(Duration::from_millis(500)), Some(Message::DeviceList));
    // The screen refreshes while the Mac has not answered: no second list.
    client.list_devices().unwrap();
    assert_eq!(raw.read(Duration::from_millis(500)), None, "answered with the list that waits");
    // The Mac does not answer: the first is reported, and a later list goes out.
    recorder.wait("unanswered", |e| *e == ClientEvent::Unanswered(Request::List));
    client.list_devices().unwrap();
    assert_eq!(raw.read(Duration::from_millis(2_000)), Some(Message::DeviceList));
    client.shutdown();
}

#[test]
fn a_request_that_waits_too_long_is_taken_back_and_never_sent() {
    let (client, _recorder, mut raw, key) = raw_mac_with(600, 10_000);
    let headphones_id = id_of(&key, PHONES);
    let speaker_id = id_of(&key, SPEAKER);
    // The first request is sent and waits: the Mac does not answer it for
    // a long time, so the next one waits behind it.
    let first = client.release(headphones_id).unwrap();
    assert_eq!(raw.read(Duration::from_millis(500)), Some(Message::ReleaseToMe { id: first, device: headphones_id }));
    // Longer than a call's patience: the call takes its request back.
    let dialer = client.clone();
    let second = std::thread::spawn(move || dialer.take_back(speaker_id));
    assert_eq!(second.join().unwrap(), Err(ClientError::TimedOut));
    // Nothing was sent for it, and nothing is later, when the Mac answers the first.
    assert_eq!(raw.read(Duration::from_millis(800)), None);
    raw.link
        .send(&Message::DeviceEvent {
            id: first,
            device: headphones_id,
            event: DeviceEvent::Failed,
            reason: Some(Reason::Busy),
        })
        .unwrap();
    assert_eq!(raw.read(Duration::from_millis(800)), None, "the take-back was taken back, not sent");
    // A fresh one goes out.
    let third = client.take_back(speaker_id).unwrap();
    assert_eq!(raw.read(Duration::from_millis(800)), Some(Message::ConnectThere { id: third, device: speaker_id }));
    client.shutdown();
}

#[test]
fn a_dial_that_finishes_after_another_session_came_up_is_the_older_one() {
    assert!(!dial_is_stale(None, None), "nothing came up: the dial's session is the one");
    assert!(!dial_is_stale(Some(1), Some(1)), "the session of the dial's start is still the one");
    assert!(dial_is_stale(None, Some(1)), "a session came up after the dial began");
    assert!(dial_is_stale(Some(1), Some(2)), "a newer one replaced it meanwhile");
    assert!(!dial_is_stale(Some(1), None), "that one ended: the dial's session is welcome");
}

#[test]
fn what_counts_as_forgotten() {
    let refused = |reason: &str, error: Option<Error>, answered: Option<PeerId>| DialFailure {
        reason: reason.to_owned(),
        error,
        answered,
    };
    let aborted = || Some(Error::Aborted(Reason::NotPaired));
    assert!(is_forgotten(&refused("peer aborted: not paired", aborted(), Some(MAC)), MAC));
    // The `Abort` was lost in the close: each of these is the same Mac refusing.
    assert!(is_forgotten(&refused("send: Broken pipe", None, Some(MAC)), MAC));
    assert!(is_forgotten(&refused("the peer closed the connection", None, Some(MAC)), MAC));
    assert!(is_forgotten(&refused("receive: Connection reset by peer", None, Some(MAC)), MAC));
    // Not the Mac (another host at its address), or not a refusal.
    assert!(!is_forgotten(&refused("peer aborted: not paired", aborted(), Some(OTHER)), MAC));
    assert!(!is_forgotten(&refused("peer aborted: not paired", aborted(), None), MAC), "it never said who it is");
    assert!(!is_forgotten(&refused("handshake timed out", None, Some(MAC)), MAC), "slow, not forgetting");
    assert!(!is_forgotten(
        &refused("peer aborted: wrong pairing code", Some(Error::Aborted(Reason::BadCode)), Some(MAC)),
        MAC
    ));
    assert!(!is_forgotten(&refused("the peer is not the one expected", Some(Error::UnexpectedPeer), Some(MAC)), MAC));
}

#[test]
fn the_same_addresses_in_another_order_are_not_somewhere_else() {
    let a: SocketAddr = "192.0.2.1:7000".parse().unwrap();
    let b: SocketAddr = "[2001:db8::1]:7000".parse().unwrap();
    let c: SocketAddr = "192.0.2.2:7000".parse().unwrap();
    assert!(same_addresses(&[a, b], &[b, a]));
    assert!(same_addresses(&[a, a], &[a]));
    assert!(!same_addresses(&[a, b], &[a, c]));
    assert!(!same_addresses(&[a], &[a, c]));
}

#[test]
fn a_refusal_from_a_dial_older_than_the_session_does_not_forget_it() {
    let (mac, store, _key) = pre_paired(vec![headphones(true)], PROTOCOL_VERSION);
    let (client, recorder) = phone(store, 12);
    client.set_addresses(mac.addr());
    let online = ConnectionState::Online { version: PROTOCOL_VERSION };
    recorder.wait("online", |e| is_state(e, online));
    // A dial that began before this session (none existed then) comes back
    // refused, as one would that reached the Mac just before a pairing.
    client
        .inner
        .send(Command::Dialed {
            expected: MAC,
            outcome: Err(DialFailure {
                reason: "peer aborted: not paired".into(),
                error: Some(Error::Aborted(Reason::NotPaired)),
                answered: Some(MAC),
            }),
            session_at_start: None,
        })
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(client.snapshot().link, online, "the session that came up meanwhile stays");
    assert_eq!(client.snapshot().last_error, None);
    assert!(client.list_devices().is_ok(), "requests still go out");
    client.shutdown();
    mac.node.shutdown();
}
