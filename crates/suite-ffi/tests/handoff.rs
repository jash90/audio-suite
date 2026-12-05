//! The phone handoff through the same API the bindings expose: a
//! `HandoffClient` against the Mac side as it is (a `peer_link` node with
//! fake devices) over loopback TCP. Pairing with the code, the device list
//! by opaque id, a release with its events and the phone's report, a
//! take-back, what the browser hands in, and the refusals.
//!
//! Waits are "eventually within a deadline", never fixed sleeps: the test
//! host may be heavily loaded. Nothing here needs a keychain (an in-memory
//! key store stands in), Bluetooth or an audio session.

use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use peer_link::connection::LocalPeer;
use peer_link::device::{DeviceAddress, DeviceInfo, DeviceKind, FakeDevices};
use peer_link::net::{BoxedEntropy, ClientConfig, EntropyFactory, Node, NodeConfig};
use peer_link::supervisor::{LinkStatus, ReconnectPolicy};
use peer_link::{DeviceId, KeyStore, MemoryKeyStore, PeerId, PeerRecord};
use suite_ffi::handoff::HandoffClient;
use suite_ffi::{
    handoff_peers, HandoffConnection, HandoffDeviceEvent, HandoffDeviceKind, HandoffError, HandoffEvent,
    HandoffFoundMac, HandoffListener, HandoffPeer, HandoffReason, HandoffTxtEntry,
};

const MAC: PeerId = PeerId([0x10; 16]);
const PHONE: PeerId = PeerId([0x30; 16]);
const OTHER_MAC: PeerId = PeerId([0x20; 16]);
const PHONES: DeviceAddress = DeviceAddress([0x00, 0x00, 0x5e, 0x00, 0x53, 0x02]);
const DEADLINE: Duration = Duration::from_secs(20);

fn eventually(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < DEADLINE, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// The OS RNG, as the app's client has it: a fresh source per use, so
/// every request gets its own id.
fn entropy() -> EntropyFactory {
    Arc::new(|| Box::new(peer_link::OsEntropy) as BoxedEntropy)
}

#[derive(Default)]
struct Events(Mutex<Vec<HandoffEvent>>);

impl HandoffListener for Events {
    fn on_event(&self, event: HandoffEvent) {
        self.0.lock().unwrap().push(event);
    }
}

impl Events {
    fn all(&self) -> Vec<HandoffEvent> {
        self.0.lock().unwrap().clone()
    }
    fn wait(&self, what: &str, f: impl Fn(&HandoffEvent) -> bool) -> HandoffEvent {
        eventually(what, || self.all().iter().any(&f));
        self.all().into_iter().find(f).unwrap()
    }
}

struct MacSide {
    node: Node,
    devices: Arc<FakeDevices>,
    address: SocketAddr,
}

impl MacSide {
    fn online(&self) -> bool {
        self.node.snapshot().peers.iter().any(|p| p.id == PHONE && p.link == LinkStatus::Online)
    }
    /// What the browser would hand in for this Mac, read as the bindings
    /// read it.
    fn peer(&self, pairing: bool) -> HandoffPeer {
        let mut txt = vec![
            HandoffTxtEntry { key: "v".into(), value: "2".into() },
            HandoffTxtEntry { key: "id".into(), value: self.node.id().to_hex() },
        ];
        if pairing {
            txt.push(HandoffTxtEntry { key: "pair".into(), value: "1".into() });
        }
        let found = HandoffFoundMac {
            instance_name: "Laptop".into(),
            txt,
            addresses: vec![self.address.ip().to_string()],
            port: self.address.port(),
        };
        let mut peers = handoff_peers(vec![found]);
        assert_eq!(peers.len(), 1);
        peers.remove(0)
    }
}

/// A Mac's node with the headphones and, with `knows_phone`, this phone
/// in its key store.
fn mac_side(id: PeerId, knows_phone: bool, connected: bool, max_version: u8) -> MacSide {
    let devices = Arc::new(FakeDevices::new([DeviceInfo {
        address: PHONES,
        name: "Test Headphones".into(),
        kind: DeviceKind::Audio,
        paired: true,
        connected,
    }]));
    let store = Arc::new(MemoryKeyStore::new());
    if knows_phone {
        store
            .put_peer(&PeerRecord { id: PHONE, name: "iPhone".into(), key: peer_link::store::PairingKey([7; 32]) })
            .unwrap();
    }
    let mut local = LocalPeer::new(id, "Laptop");
    local.max_version = max_version;
    let mut cfg = NodeConfig::new(store, devices.clone(), local, entropy());
    cfg.policy = ReconnectPolicy {
        first_retry_ms: 50,
        max_retry_ms: 400,
        higher_id_grace_ms: 300,
        ping_interval_ms: 300,
        dead_after_ms: 3_000,
    };
    cfg.phone_timings = peer_link::handoff::phone::Timings { hold_off_ms: 800, poll_ms: 50 };
    cfg.refresh_ms = 200;
    cfg.tick_ms = 10;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let node = Node::start(cfg, listener).unwrap();
    MacSide { node, devices, address }
}

fn phone_config(store: Arc<MemoryKeyStore>) -> ClientConfig {
    let mut cfg = ClientConfig::new(store, LocalPeer::new(PHONE, "iPhone"), entropy());
    cfg.policy = ReconnectPolicy {
        first_retry_ms: 50,
        max_retry_ms: 400,
        higher_id_grace_ms: 0,
        ping_interval_ms: 300,
        dead_after_ms: 3_000,
    };
    cfg.connect_wait_ms = 3_000;
    cfg.answer_wait_ms = 5_000;
    cfg.tick_ms = 10;
    cfg
}

/// A phone that knows no Mac.
fn unpaired_phone() -> (HandoffClient, Arc<Events>) {
    let events = Arc::new(Events::default());
    let client = HandoffClient::with_config(phone_config(Arc::new(MemoryKeyStore::new())), events.clone()).unwrap();
    (client, events)
}

/// A phone that knows the Mac under the key the Mac knows it by.
fn paired_phone() -> (HandoffClient, Arc<Events>) {
    let store = Arc::new(MemoryKeyStore::new());
    store.put_peer(&PeerRecord { id: MAC, name: "Laptop".into(), key: peer_link::store::PairingKey([7; 32]) }).unwrap();
    let events = Arc::new(Events::default());
    let client = HandoffClient::with_config(phone_config(store), events.clone()).unwrap();
    (client, events)
}

fn online() -> HandoffConnection {
    HandoffConnection::Online { version: 2 }
}

fn is_connection(event: &HandoffEvent, state: HandoffConnection) -> bool {
    matches!(event, HandoffEvent::Connection { state: s } if *s == state)
}

fn is_device_event(seen: &HandoffEvent, request: &str, event: HandoffDeviceEvent) -> bool {
    matches!(seen, HandoffEvent::DeviceEvent { request: r, event: e, .. } if r == request && *e == event)
}

#[test]
fn pair_list_release_report_and_take_back_through_the_bindings() {
    let mac = mac_side(MAC, false, true, 2);
    let (client, events) = unpaired_phone();
    assert_eq!(client.mac(), None);
    assert_eq!(client.snapshot().connection, HandoffConnection::NotPaired);
    assert_eq!(client.list(), Err(HandoffError::NotPaired));
    events.wait("not paired", |e| is_connection(e, HandoffConnection::NotPaired));

    // The browser finds the Mac; it shows no code yet.
    client.set_peers(vec![mac.peer(false)]);
    assert_eq!(client.snapshot().connection, HandoffConnection::NotPaired, "found, but nothing is paired");
    let wrong = client.pair(mac.peer(false), "123456".into());
    assert_eq!(wrong, Err(HandoffError::Refused { reason: HandoffReason::NotPairing }));
    assert_eq!(client.pair(mac.peer(false), "12 34".into()), Err(HandoffError::BadCodeText));

    // The Mac shows its code.
    let code = mac.node.open_pairing();
    let paired = client.pair(mac.peer(true), code).unwrap();
    assert_eq!((paired.id.as_str(), paired.name.as_str()), (MAC.to_hex().as_str(), "Laptop"));
    assert_eq!(client.mac(), Some(paired));
    events.wait("online", |e| is_connection(e, online()));
    eventually("online on the Mac", || mac.online());

    // The list, by opaque id: audio devices, and nothing that looks like an address.
    client.list().unwrap();
    let HandoffEvent::Devices { problem, devices } =
        events.wait("the list", |e| matches!(e, HandoffEvent::Devices { .. }))
    else {
        panic!()
    };
    assert_eq!(problem, None);
    assert_eq!(devices.len(), 1);
    let device = &devices[0];
    assert_eq!((device.name.as_str(), device.kind), ("Test Headphones", HandoffDeviceKind::Audio));
    assert!(device.connected);
    assert_eq!(device.id.len(), 32);
    assert!(!device.id.contains(':'));
    assert_eq!(client.snapshot().devices, devices.clone());

    // Move to iPhone: the Mac lets go.
    let request = client.release(device.id.clone()).unwrap();
    assert_eq!(request.len(), 32);
    let released = events.wait("released", |e| is_device_event(e, &request, HandoffDeviceEvent::Released));
    assert!(matches!(released, HandoffEvent::DeviceEvent { device: d, reason: None, .. } if *d == device.id));
    assert!(!mac.devices.is_connected(PHONES));
    assert!(client.snapshot().devices[0].connected, "the snapshot is the last list, not live");

    // The headphones are the route: the phone reports it.
    client.report(request.clone(), device.id.clone(), true).unwrap();
    eventually("moved on the Mac", || {
        mac.node
            .snapshot()
            .phone_handoffs
            .iter()
            .any(|h| h.outcome == Some(peer_link::handoff::phone::Outcome::MovedToPeer))
    });

    // A fresh list shows it gone from the Mac.
    client.list().unwrap();
    let HandoffEvent::Devices { devices, .. } = events.wait(
        "the second list",
        |e| matches!(e, HandoffEvent::Devices { devices, .. } if devices.iter().all(|d| !d.connected)),
    ) else {
        panic!()
    };
    assert_eq!(devices.len(), 1);

    // Back on the Mac.
    let back = client.take_back(device.id.clone()).unwrap();
    assert_ne!(back, request);
    events.wait("connected there", |e| is_device_event(e, &back, HandoffDeviceEvent::Connected));
    assert!(mac.devices.is_connected(PHONES));

    // The user forgets the Mac here.
    client.forget().unwrap();
    assert_eq!(client.mac(), None);
    events.wait("not paired again", |e| is_connection(e, HandoffConnection::NotPaired));
    assert_eq!(client.list(), Err(HandoffError::NotPaired));
    eventually("off the Mac", || !mac.online());
    client.stop();
    client.stop();
    assert_eq!(client.list(), Err(HandoffError::Stopped));
    mac.node.shutdown();
}

#[test]
fn a_give_up_report_puts_the_headphones_back_on_the_mac() {
    let mac = mac_side(MAC, true, true, 2);
    let (client, events) = paired_phone();
    client.set_peers(vec![mac.peer(false)]);
    events.wait("online", |e| is_connection(e, online()));
    client.list().unwrap();
    let HandoffEvent::Devices { devices, .. } = events.wait("the list", |e| matches!(e, HandoffEvent::Devices { .. }))
    else {
        panic!()
    };
    let device = &devices[0];
    let request = client.release(device.id.clone()).unwrap();
    events.wait("released", |e| is_device_event(e, &request, HandoffDeviceEvent::Released));
    // The user gives up before the headphones came.
    client.report(request.clone(), device.id.clone(), false).unwrap();
    events.wait("back on the Mac", |e| is_device_event(e, &request, HandoffDeviceEvent::BackOnMac));
    assert!(mac.devices.is_connected(PHONES));
    // Reports and requests name ids that must parse.
    assert_eq!(client.report("zz".into(), device.id.clone(), true), Err(HandoffError::BadId));
    assert_eq!(client.release("abc".into()), Err(HandoffError::BadId));
    client.stop();
    mac.node.shutdown();
}

#[test]
fn a_request_the_mac_refuses_names_the_reason() {
    let mac = mac_side(MAC, true, false, 2);
    let (client, events) = paired_phone();
    client.set_peers(vec![mac.peer(false)]);
    events.wait("online", |e| is_connection(e, online()));
    // Not connected on the Mac: nothing to let go.
    let request = client.release(DeviceId::derive(&peer_link::store::PairingKey([7; 32]), PHONES).to_hex()).unwrap();
    let refused = events.wait("refused", |e| is_device_event(e, &request, HandoffDeviceEvent::Failed));
    assert!(matches!(refused, HandoffEvent::DeviceEvent { reason: Some(HandoffReason::NotHolder), .. }));
    // A device the Mac does not know.
    let unknown = client.take_back(DeviceId([0xee; 16]).to_hex()).unwrap();
    let refused = events.wait("unknown", |e| is_device_event(e, &unknown, HandoffDeviceEvent::Failed));
    assert!(matches!(refused, HandoffEvent::DeviceEvent { reason: Some(HandoffReason::UnknownDevice), .. }));
    client.stop();
    mac.node.shutdown();
}

#[test]
fn set_peers_dials_the_paired_mac_and_no_other() {
    let mac = mac_side(MAC, true, true, 2);
    let other = mac_side(OTHER_MAC, false, true, 2);
    let (client, events) = paired_phone();
    assert_eq!(client.snapshot().connection, HandoffConnection::NotFound);
    // Another Mac is found: not ours, nothing is dialed.
    client.set_peers(vec![other.peer(false)]);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(client.snapshot().connection, HandoffConnection::NotFound);
    assert!(!other.online());
    // Ours: dialed.
    client.set_peers(vec![other.peer(false), mac.peer(false)]);
    events.wait("online", |e| is_connection(e, online()));
    assert!(mac.online() && !other.online());
    // It goes off the air: once the link drops only the other Mac is
    // found, and that is not ours: nothing to dial.
    mac.node.shutdown();
    client.set_peers(vec![other.peer(false)]);
    eventually("not found", || client.snapshot().connection == HandoffConnection::NotFound);
    assert!(!other.online(), "the other Mac is never dialed");
    client.stop();
    other.node.shutdown();
}

#[test]
fn a_mac_that_speaks_version_1_needs_an_update() {
    let mac = mac_side(MAC, true, true, 1);
    let (client, events) = paired_phone();
    client.set_peers(vec![mac.peer(false)]);
    events.wait("online at version 1", |e| is_connection(e, HandoffConnection::Online { version: 1 }));
    assert_eq!(client.list(), Err(HandoffError::NeedsUpdate { version: 1 }));
    assert_eq!(client.release(DeviceId([1; 16]).to_hex()), Err(HandoffError::NeedsUpdate { version: 1 }));
    assert!(mac.online(), "the session itself is fine");
    client.stop();
    mac.node.shutdown();
}

#[test]
fn a_forgotten_phone_is_told_and_a_rejected_pairing_names_the_reason() {
    let mac = mac_side(MAC, true, true, 2);
    let (client, events) = paired_phone();
    client.set_peers(vec![mac.peer(false)]);
    events.wait("online", |e| is_connection(e, online()));
    mac.node.forget(PHONE).unwrap();
    events.wait("forgotten", |e| is_connection(e, HandoffConnection::Forgotten));
    assert_eq!(client.list(), Err(HandoffError::Refused { reason: HandoffReason::NotPaired }));
    // A Mac that is not there.
    let ghost = HandoffPeer {
        id: PeerId([0x99; 16]).to_hex(),
        name: "Ghost".into(),
        version: 2,
        pairing: true,
        addresses: vec!["127.0.0.1".into()],
        port: 1,
    };
    assert!(matches!(client.pair(ghost, "123456".into()), Err(HandoffError::Unreachable { .. })));
    let nowhere = HandoffPeer {
        id: PeerId([0x99; 16]).to_hex(),
        name: "Ghost".into(),
        version: 2,
        pairing: true,
        addresses: vec![],
        port: 1,
    };
    assert!(matches!(client.pair(nowhere, "123456".into()), Err(HandoffError::Unreachable { .. })));
    // Pairing again replaces the stale key.
    let code = mac.node.open_pairing();
    client.pair(mac.peer(true), code).unwrap();
    events.wait("online again", |e| is_connection(e, online()));
    client.stop();
    mac.node.shutdown();
}
